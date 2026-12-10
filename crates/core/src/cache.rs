//! On-disk caches: JSON with per-entry TTLs (file mtime is the timestamp), and cover
//! art with an LRU size cap (mtime is bumped on every hit).

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, SystemTime};

use serde::Serialize;
use serde::de::DeserializeOwned;

pub const PROTONDB_TTL: Duration = Duration::from_secs(24 * 3600);
pub const DECK_TTL: Duration = Duration::from_secs(24 * 3600);
pub const APPDETAILS_TTL: Duration = Duration::from_secs(6 * 3600);
pub const FEATURED_TTL: Duration = Duration::from_secs(3600);
pub const SEARCH_TTL: Duration = Duration::from_secs(3600);

#[derive(Debug, Clone)]
pub struct JsonCache {
    root: PathBuf,
}

impl JsonCache {
    pub fn new(root: impl Into<PathBuf>) -> Self {
        Self { root: root.into() }
    }

    fn path(&self, namespace: &str, key: &str) -> PathBuf {
        let safe: String = key
            .chars()
            .map(|c| if c.is_ascii_alphanumeric() || c == '-' || c == '_' { c } else { '_' })
            .collect();
        self.root.join(namespace).join(format!("{safe}.json"))
    }

    /// Return a cached value if present, parseable and younger than `ttl`.
    pub async fn get<T: DeserializeOwned>(&self, namespace: &str, key: &str, ttl: Duration) -> Option<T> {
        let path = self.path(namespace, key);
        if !is_fresh(&path, ttl).await {
            return None;
        }
        let bytes = tokio::fs::read(&path).await.ok()?;
        serde_json::from_slice(&bytes).ok()
    }

    /// Store a value. Errors are logged and otherwise ignored: the cache is best-effort.
    pub async fn put<T: Serialize>(&self, namespace: &str, key: &str, value: &T) {
        let path = self.path(namespace, key);
        let result = async {
            if let Some(dir) = path.parent() {
                tokio::fs::create_dir_all(dir).await?;
            }
            let bytes = serde_json::to_vec(value).map_err(std::io::Error::other)?;
            let tmp = path.with_extension("json.tmp");
            tokio::fs::write(&tmp, bytes).await?;
            tokio::fs::rename(&tmp, &path).await
        }
        .await;
        if let Err(e) = result {
            tracing::warn!("cache write to {} failed: {e}", path.display());
        }
    }
}

async fn is_fresh(path: &Path, ttl: Duration) -> bool {
    let Ok(meta) = tokio::fs::metadata(path).await else {
        return false;
    };
    let Ok(modified) = meta.modified() else {
        return false;
    };
    SystemTime::now()
        .duration_since(modified)
        .map(|age| age < ttl)
        .unwrap_or(true)
}

pub const DEFAULT_IMAGE_CACHE_CAP: u64 = 300 * 1024 * 1024;
/// How long to remember that an app has no cover art.
const MISSING_IMAGE_TTL: Duration = Duration::from_secs(7 * 24 * 3600);
pub const CDN_BASE: &str = "https://cdn.cloudflare.steamstatic.com";

/// A decoded, downscaled image ready for the UI (RGBA8).
#[derive(Clone)]
pub struct Rgba {
    pub width: u32,
    pub height: u32,
    pub pixels: Vec<u8>,
}

impl std::fmt::Debug for Rgba {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Rgba({}x{})", self.width, self.height)
    }
}

#[derive(Debug, thiserror::Error)]
pub enum ImageError {
    #[error("download failed: {0}")]
    Http(String),
    #[error("could not decode image: {0}")]
    Decode(String),
}

/// Which store art to fetch.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Art {
    /// Portrait library cover (600x900), falling back to the header.
    Cover,
    /// Landscape header capsule (460x215).
    Header,
}

/// Store art from the CDN, cached on disk (LRU, size-capped).
#[derive(Debug, Clone)]
pub struct ImageCache {
    dir: PathBuf,
    cap_bytes: u64,
    base: String,
    http: reqwest::Client,
    /// Limit concurrent CDN downloads.
    permits: Arc<tokio::sync::Semaphore>,
    /// Serializes eviction scans.
    evicting: Arc<tokio::sync::Mutex<()>>,
}

impl ImageCache {
    pub fn new(dir: impl Into<PathBuf>, cap_bytes: u64, http: reqwest::Client) -> Self {
        Self::with_base(dir, cap_bytes, http, CDN_BASE)
    }

    pub fn with_base(dir: impl Into<PathBuf>, cap_bytes: u64, http: reqwest::Client, base: impl Into<String>) -> Self {
        Self {
            dir: dir.into(),
            cap_bytes,
            base: base.into(),
            http,
            permits: Arc::new(tokio::sync::Semaphore::new(6)),
            evicting: Arc::new(tokio::sync::Mutex::new(())),
        }
    }

    /// Cover for an app, scaled to fit within `max_w` x `max_h`. `Ok(None)` if the app
    /// has no art on the CDN.
    pub async fn cover(&self, appid: u32, max_w: u32, max_h: u32) -> Result<Option<Rgba>, ImageError> {
        self.art(appid, Art::Cover, max_w, max_h).await
    }

    /// Store art of the given kind, scaled to fit within `max_w` x `max_h`.
    pub async fn art(&self, appid: u32, kind: Art, max_w: u32, max_h: u32) -> Result<Option<Rgba>, ImageError> {
        let Some(bytes) = self.art_bytes(appid, kind).await? else {
            return Ok(None);
        };
        tokio::task::spawn_blocking(move || decode_scaled(&bytes, max_w, max_h))
            .await
            .map_err(|e| ImageError::Decode(e.to_string()))?
            .map(Some)
    }

    /// Art from a known URL (hashed store asset paths), cached under the same name as
    /// [`ImageCache::art`] so later lookups hit the cache.
    pub async fn art_from_url(
        &self,
        appid: u32,
        kind: Art,
        url: &str,
        max_w: u32,
        max_h: u32,
    ) -> Result<Option<Rgba>, ImageError> {
        let suffix = match kind {
            Art::Cover => "",
            Art::Header => "_header",
        };
        let file = self.dir.join(format!("{appid}{suffix}.jpg"));
        let bytes = match tokio::fs::read(&file).await {
            Ok(b) => {
                touch(&file);
                b
            }
            Err(_) => {
                if !url.starts_with("https://") {
                    return Ok(None);
                }
                let _permit = self.permits.acquire().await.map_err(|e| ImageError::Http(e.to_string()))?;
                let resp = self.http.get(url).send().await.map_err(|e| ImageError::Http(e.to_string()))?;
                if !resp.status().is_success() {
                    return Ok(None);
                }
                let b = resp.bytes().await.map_err(|e| ImageError::Http(e.to_string()))?.to_vec();
                self.store(&file, &b).await;
                let _ = tokio::fs::remove_file(self.dir.join(format!("{appid}{suffix}.missing"))).await;
                b
            }
        };
        tokio::task::spawn_blocking(move || decode_scaled(&bytes, max_w, max_h))
            .await
            .map_err(|e| ImageError::Decode(e.to_string()))?
            .map(Some)
    }

    async fn art_bytes(&self, appid: u32, kind: Art) -> Result<Option<Vec<u8>>, ImageError> {
        let suffix = match kind {
            Art::Cover => "",
            Art::Header => "_header",
        };
        let file = self.dir.join(format!("{appid}{suffix}.jpg"));
        let missing = self.dir.join(format!("{appid}{suffix}.missing"));
        if let Ok(bytes) = tokio::fs::read(&file).await {
            touch(&file);
            return Ok(Some(bytes));
        }
        if is_fresh(&missing, MISSING_IMAGE_TTL).await {
            return Ok(None);
        }

        let _permit = self.permits.acquire().await.map_err(|e| ImageError::Http(e.to_string()))?;
        let names: &[&str] = match kind {
            Art::Cover => &["library_600x900.jpg", "header.jpg"],
            Art::Header => &["header.jpg"],
        };
        for name in names {
            let url = format!("{}/steam/apps/{appid}/{name}", self.base);
            let resp = self
                .http
                .get(&url)
                .send()
                .await
                .map_err(|e| ImageError::Http(e.to_string()))?;
            match resp.status().as_u16() {
                200 => {
                    let bytes = resp.bytes().await.map_err(|e| ImageError::Http(e.to_string()))?.to_vec();
                    self.store(&file, &bytes).await;
                    return Ok(Some(bytes));
                }
                404 | 403 => continue,
                s => return Err(ImageError::Http(format!("HTTP {s}"))),
            }
        }
        let _ = tokio::fs::create_dir_all(&self.dir).await;
        let _ = tokio::fs::write(&missing, b"").await;
        Ok(None)
    }

    async fn store(&self, file: &Path, bytes: &[u8]) {
        let result = async {
            tokio::fs::create_dir_all(&self.dir).await?;
            let tmp = file.with_extension("jpg.tmp");
            tokio::fs::write(&tmp, bytes).await?;
            tokio::fs::rename(&tmp, file).await
        }
        .await;
        if let Err(e) = result {
            tracing::warn!("image cache write failed: {e}");
            return;
        }
        if let Ok(_guard) = self.evicting.try_lock() {
            let (dir, cap) = (self.dir.clone(), self.cap_bytes);
            let _ = tokio::task::spawn_blocking(move || evict_lru(&dir, cap)).await;
        }
    }
}

/// Bump mtime so the file counts as recently used.
fn touch(path: &Path) {
    if let Ok(f) = std::fs::File::options().append(true).open(path) {
        let _ = f.set_modified(SystemTime::now());
    }
}

/// Delete least-recently-used files until the directory is under 90% of `cap`.
/// Returns the number of files removed.
pub fn evict_lru(dir: &Path, cap: u64) -> usize {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return 0;
    };
    let mut files: Vec<(SystemTime, u64, PathBuf)> = entries
        .filter_map(|e| e.ok())
        .filter_map(|e| {
            let meta = e.metadata().ok()?;
            meta.is_file().then(|| (meta.modified().unwrap_or(SystemTime::UNIX_EPOCH), meta.len(), e.path()))
        })
        .collect();
    let mut total: u64 = files.iter().map(|f| f.1).sum();
    if total <= cap {
        return 0;
    }
    files.sort_by_key(|f| f.0);
    let target = cap / 10 * 9;
    let mut removed = 0;
    for (_, len, path) in files {
        if total <= target {
            break;
        }
        if std::fs::remove_file(&path).is_ok() {
            total -= len;
            removed += 1;
        }
    }
    removed
}

fn decode_scaled(bytes: &[u8], max_w: u32, max_h: u32) -> Result<Rgba, ImageError> {
    let img = image::load_from_memory(bytes).map_err(|e| ImageError::Decode(e.to_string()))?;
    let img = if img.width() > max_w || img.height() > max_h {
        img.resize(max_w, max_h, image::imageops::FilterType::Triangle)
    } else {
        img
    };
    let rgba = img.into_rgba8();
    Ok(Rgba { width: rgba.width(), height: rgba.height(), pixels: rgba.into_raw() })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lru_eviction_removes_oldest_first() {
        let dir = tmpdir("lru");
        std::fs::create_dir_all(&dir).unwrap();
        let now = SystemTime::now();
        for i in 0..10u64 {
            let p = dir.join(format!("{i}.jpg"));
            std::fs::write(&p, vec![0u8; 100]).unwrap();
            let f = std::fs::File::options().append(true).open(&p).unwrap();
            f.set_modified(now - Duration::from_secs(1000 - i * 10)).unwrap();
        }
        assert_eq!(evict_lru(&dir, 2000), 0);
        // 1000 bytes, cap 500 -> keep at most 450: the 6 oldest go.
        assert_eq!(evict_lru(&dir, 500), 6);
        for i in 0..6 {
            assert!(!dir.join(format!("{i}.jpg")).exists());
        }
        for i in 6..10 {
            assert!(dir.join(format!("{i}.jpg")).exists());
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn decodes_and_scales() {
        let mut png = Vec::new();
        image::RgbaImage::new(600, 900)
            .write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png)
            .unwrap();
        let out = decode_scaled(&png, 200, 300).unwrap();
        assert_eq!((out.width, out.height), (200, 300));
        assert_eq!(out.pixels.len(), 200 * 300 * 4);
        assert!(decode_scaled(b"nope", 10, 10).is_err());
    }

    fn tmpdir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("kettle-cache-test-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        dir
    }

    #[tokio::test]
    async fn roundtrip_and_ttl() {
        let dir = tmpdir("roundtrip");
        let cache = JsonCache::new(&dir);
        assert_eq!(cache.get::<u32>("ns", "k", PROTONDB_TTL).await, None);
        cache.put("ns", "k/../x", &42u32).await;
        assert_eq!(cache.get::<u32>("ns", "k/../x", PROTONDB_TTL).await, Some(42));
        assert_eq!(cache.get::<u32>("ns", "k/../x", Duration::ZERO).await, None);
        // The key is sanitized and stays inside the namespace directory.
        assert!(dir.join("ns").join("k____x.json").exists());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
