//! Installing GE-Proton from its GitHub releases into Steam's
//! `compatibilitytools.d`, with progress and a sha512 check.
//!
//! kettle does this itself (rather than letting umu fetch it on first launch) so the
//! ~600 MB download shows a real progress bar.

use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::time::Duration;

use futures::stream::BoxStream;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha512};

use crate::cache::JsonCache;
use crate::http::HttpError;

const RELEASES_URL: &str = "https://api.github.com/repos/GloriousEggroll/proton-ge-custom/releases/latest";
/// GitHub allows 60 unauthenticated requests an hour; one every 6 h is plenty.
const RELEASE_TTL: Duration = Duration::from_secs(6 * 3600);

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct Release {
    /// e.g. `GE-Proton11-17`; also the folder name inside the tarball.
    pub tag: String,
    pub tarball_name: String,
    pub tarball_url: String,
    pub size: u64,
    pub checksum_url: String,
}

#[derive(Deserialize)]
struct GhRelease {
    tag_name: String,
    assets: Vec<GhAsset>,
}

#[derive(Deserialize)]
struct GhAsset {
    name: String,
    size: u64,
    browser_download_url: String,
}

/// Pick the x86_64 tarball and its checksum from a GitHub release.
pub fn parse_release(body: &str) -> Result<Release, String> {
    let r: GhRelease = serde_json::from_str(body).map_err(|e| e.to_string())?;
    let is_tarball = |n: &str| n.ends_with(".tar.gz") && !n.contains("aarch64");
    let tar = r.assets.iter().find(|a| is_tarball(&a.name)).ok_or("release has no x86_64 tarball")?;
    let stem = tar.name.trim_end_matches(".tar.gz");
    let sum = r
        .assets
        .iter()
        .find(|a| a.name == format!("{stem}.sha512sum"))
        .ok_or("release has no sha512sum")?;
    for url in [&tar.browser_download_url, &sum.browser_download_url] {
        if !url.starts_with("https://github.com/") {
            return Err(format!("unexpected download URL {url}"));
        }
    }
    Ok(Release {
        tag: r.tag_name,
        tarball_name: tar.name.clone(),
        tarball_url: tar.browser_download_url.clone(),
        size: tar.size,
        checksum_url: sum.browser_download_url.clone(),
    })
}

/// Latest GE-Proton release (cached for 6 h).
pub async fn latest_release(http: &reqwest::Client, cache: Option<&JsonCache>) -> Result<Release, String> {
    if let Some(c) = cache
        && let Some(r) = c.get::<Release>("ge-proton", "latest", RELEASE_TTL).await
    {
        return Ok(r);
    }
    let body = http
        .get(RELEASES_URL)
        .header("Accept", "application/vnd.github+json")
        .send()
        .await
        .and_then(|r| r.error_for_status())
        .map_err(|e| HttpError::from(e).to_string())?
        .text()
        .await
        .map_err(|e| e.to_string())?;
    let r = parse_release(&body)?;
    if let Some(c) = cache {
        let _ = c.put("ge-proton", "latest", &r).await;
    }
    Ok(r)
}

/// GE-Proton builds in `compat_dir`, newest first.
pub fn installed(compat_dir: &Path) -> Vec<(String, PathBuf)> {
    let mut out: Vec<(String, PathBuf)> = std::fs::read_dir(compat_dir)
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|e| {
            let name = e.file_name().to_str()?.to_string();
            (name.starts_with("GE-Proton") && e.path().join("proton").is_file()).then(|| (name, e.path()))
        })
        .collect();
    out.sort_by_key(|b| std::cmp::Reverse(version_key(&b.0)));
    out
}

/// `GE-Proton11-17` → `[11, 17]` for ordering.
pub fn version_key(name: &str) -> Vec<u32> {
    name.trim_start_matches("GE-Proton").split(['-', '.']).filter_map(|p| p.parse().ok()).collect()
}

#[derive(Debug, Clone, PartialEq)]
pub enum InstallEvent {
    Downloading { done: u64, total: u64 },
    Verifying,
    Extracting { fraction: f32 },
    Done(PathBuf),
    Failed(String),
}

/// Download, verify and extract `release` into `compat_dir`. `scratch` keeps the
/// partial download so an interrupted install resumes. Dropping the stream cancels.
pub fn install(
    http: reqwest::Client,
    release: Release,
    compat_dir: PathBuf,
    scratch: PathBuf,
) -> BoxStream<'static, InstallEvent> {
    let (tx, rx) = futures::channel::mpsc::unbounded();
    let task = tokio::spawn(async move {
        let res = run_install(&http, &release, &compat_dir, &scratch, &tx).await;
        let _ = tx.unbounded_send(match res {
            Ok(p) => InstallEvent::Done(p),
            Err(e) => InstallEvent::Failed(e),
        });
    });
    // Abort the download when the subscription goes away.
    let guard = AbortOnDrop(task);
    Box::pin(futures::StreamExt::map(rx, move |e| {
        let _ = &guard;
        e
    }))
}

struct AbortOnDrop(tokio::task::JoinHandle<()>);
impl Drop for AbortOnDrop {
    fn drop(&mut self) {
        self.0.abort();
    }
}

type Tx = futures::channel::mpsc::UnboundedSender<InstallEvent>;

async fn run_install(
    http: &reqwest::Client,
    release: &Release,
    compat_dir: &Path,
    scratch: &Path,
    tx: &Tx,
) -> Result<PathBuf, String> {
    let err = |e: &dyn std::fmt::Display| e.to_string();
    tokio::fs::create_dir_all(scratch).await.map_err(|e| err(&e))?;
    tokio::fs::create_dir_all(compat_dir).await.map_err(|e| err(&e))?;

    // Expected digest.
    let sums = http
        .get(&release.checksum_url)
        .send()
        .await
        .and_then(|r| r.error_for_status())
        .map_err(|e| err(&e))?
        .text()
        .await
        .map_err(|e| err(&e))?;
    let expected = parse_checksum(&sums, &release.tarball_name).ok_or("checksum file doesn't list the tarball")?;

    // Download (resuming a previous partial file).
    let part = scratch.join(format!("{}.part", release.tarball_name));
    let mut done = tokio::fs::metadata(&part).await.map(|m| m.len()).unwrap_or(0);
    if done > release.size {
        done = 0;
    }
    let mut req = http.get(&release.tarball_url).timeout(Duration::from_secs(3600));
    if done > 0 {
        req = req.header("Range", format!("bytes={done}-"));
    }
    let mut resp = req.send().await.and_then(|r| r.error_for_status()).map_err(|e| err(&e))?;
    if done > 0 && resp.status() != reqwest::StatusCode::PARTIAL_CONTENT {
        done = 0; // Server ignored the range: start over.
    }
    let mut file = std::fs::OpenOptions::new()
        .create(true)
        .write(true)
        .append(done > 0)
        .truncate(done == 0)
        .open(&part)
        .map_err(|e| err(&e))?;
    let mut last = 0;
    while let Some(chunk) = resp.chunk().await.map_err(|e| err(&e))? {
        file.write_all(&chunk).map_err(|e| err(&e))?;
        done += chunk.len() as u64;
        if done - last > 1 << 20 || done == release.size {
            last = done;
            let _ = tx.unbounded_send(InstallEvent::Downloading { done, total: release.size });
        }
    }
    file.sync_all().map_err(|e| err(&e))?;
    drop(file);

    let _ = tx.unbounded_send(InstallEvent::Verifying);
    let part2 = part.clone();
    let digest = tokio::task::spawn_blocking(move || sha512_file(&part2)).await.map_err(|e| err(&e))?.map_err(|e| err(&e))?;
    if !digest.eq_ignore_ascii_case(&expected) {
        let _ = std::fs::remove_file(&part);
        return Err("download was corrupted (checksum mismatch); try again".into());
    }

    let (compat, tag, tx2) = (compat_dir.to_path_buf(), release.tag.clone(), tx.clone());
    let path = tokio::task::spawn_blocking(move || extract(&part, &compat, &tag, &tx2))
        .await
        .map_err(|e| err(&e))??;
    Ok(path)
}

pub fn parse_checksum(sums: &str, file: &str) -> Option<String> {
    sums.lines().find_map(|l| {
        let mut parts = l.split_whitespace();
        let (hash, name) = (parts.next()?, parts.next()?);
        (name.trim_start_matches('*') == file && hash.len() == 128).then(|| hash.to_string())
    })
}

fn sha512_file(path: &Path) -> std::io::Result<String> {
    let mut f = std::fs::File::open(path)?;
    let mut h = Sha512::new();
    let mut buf = vec![0u8; 1 << 20];
    loop {
        let n = f.read(&mut buf)?;
        if n == 0 {
            break;
        }
        h.update(&buf[..n]);
    }
    Ok(h.finalize().iter().map(|b| format!("{b:02x}")).collect())
}

/// Counts compressed bytes read, for extraction progress.
struct Counting<R> {
    inner: R,
    read: u64,
    total: u64,
    last: u64,
    tx: Tx,
}

impl<R: Read> Read for Counting<R> {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        let n = self.inner.read(buf)?;
        self.read += n as u64;
        if self.read - self.last > 4 << 20 {
            self.last = self.read;
            let fraction = self.read as f32 / self.total.max(1) as f32;
            let _ = self.tx.unbounded_send(InstallEvent::Extracting { fraction });
        }
        Ok(n)
    }
}

/// Extract into a hidden temporary folder, then rename into place.
fn extract(tarball: &Path, compat_dir: &Path, tag: &str, tx: &Tx) -> Result<PathBuf, String> {
    let err = |e: &dyn std::fmt::Display| format!("extracting: {e}");
    let staging = compat_dir.join(format!(".kettle-{tag}"));
    let _ = std::fs::remove_dir_all(&staging);
    std::fs::create_dir_all(&staging).map_err(|e| err(&e))?;
    let file = std::fs::File::open(tarball).map_err(|e| err(&e))?;
    let total = file.metadata().map(|m| m.len()).unwrap_or(1);
    let reader = Counting { inner: std::io::BufReader::new(file), read: 0, total, last: 0, tx: tx.clone() };
    let mut archive = tar::Archive::new(flate2::read::GzDecoder::new(reader));
    archive.set_preserve_permissions(true);
    // `unpack` refuses paths escaping the destination.
    archive.unpack(&staging).map_err(|e| err(&e))?;

    // The tarball holds one top-level folder (normally named like the tag).
    let mut tops = std::fs::read_dir(&staging).map_err(|e| err(&e))?.flatten().filter(|e| e.path().is_dir());
    let top = match (tops.next(), tops.next()) {
        (Some(t), None) => t.path(),
        _ => return Err("unexpected archive layout".into()),
    };
    let name = top.file_name().map(|n| n.to_owned()).ok_or("bad folder name")?;
    let dest = compat_dir.join(&name);
    if dest.exists() {
        std::fs::remove_dir_all(&dest).map_err(|e| err(&e))?;
    }
    std::fs::rename(&top, &dest).map_err(|e| err(&e))?;
    let _ = std::fs::remove_dir_all(&staging);
    let _ = std::fs::remove_file(tarball);
    if !dest.join("proton").is_file() {
        return Err("archive didn't contain a Proton build".into());
    }
    Ok(dest)
}

/// Bytes umu has downloaded so far for its runtime (it writes `*.parts` files into a
/// temporary folder under `/tmp` or `~/.cache/umu`).
pub fn umu_download_bytes(cache_home: &Path) -> u64 {
    let mut dirs = vec![std::env::temp_dir()];
    dirs.push(cache_home.join("umu"));
    let mut total = 0;
    for d in dirs {
        let Ok(entries) = std::fs::read_dir(&d) else { continue };
        for e in entries.flatten() {
            let p = e.path();
            let check = |f: &Path| {
                f.file_name().and_then(|n| n.to_str()).is_some_and(|n| n.starts_with("SteamLinuxRuntime") && n.ends_with(".parts"))
            };
            if check(&p) {
                total += e.metadata().map(|m| m.len()).unwrap_or(0);
            } else if p.is_dir() && e.file_name().to_string_lossy().contains("tmp") {
                for f in std::fs::read_dir(&p).into_iter().flatten().flatten() {
                    if check(&f.path()) {
                        total += f.metadata().map(|m| m.len()).unwrap_or(0);
                    }
                }
            }
        }
    }
    total
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_release() {
        let body = std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/ge_proton_latest.json")).unwrap();
        let r = parse_release(&body).unwrap();
        assert_eq!(r.tag, "GE-Proton11-17");
        assert_eq!(r.tarball_name, "GE-Proton11-17-x86_64.tar.gz");
        assert!(r.checksum_url.ends_with("GE-Proton11-17-x86_64.sha512sum"));
        assert_eq!(r.size, 598770705);
    }

    #[test]
    fn checksum_and_versions() {
        let h = "a".repeat(128);
        assert_eq!(parse_checksum(&format!("{h}  GE-Proton11-17-x86_64.tar.gz\n"), "GE-Proton11-17-x86_64.tar.gz"), Some(h));
        assert_eq!(parse_checksum("abc  x.tar.gz", "x.tar.gz"), None);
        assert!(version_key("GE-Proton11-17") > version_key("GE-Proton11-9"));
        assert!(version_key("GE-Proton11-1") > version_key("GE-Proton9-27"));
    }

    #[test]
    fn extracts_into_place() {
        let root = std::env::temp_dir().join(format!("kettle-ge-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        // Build a small GE-Proton-like tarball.
        let tarball = root.join("GE-Proton1-1-x86_64.tar.gz");
        {
            let gz = flate2::write::GzEncoder::new(std::fs::File::create(&tarball).unwrap(), flate2::Compression::fast());
            let mut b = tar::Builder::new(gz);
            let mut h = tar::Header::new_gnu();
            h.set_size(3);
            h.set_mode(0o755);
            h.set_cksum();
            b.append_data(&mut h, "GE-Proton1-1/proton", &b"#!/"[..]).unwrap();
            b.into_inner().unwrap().finish().unwrap();
        }
        let compat = root.join("compatibilitytools.d");
        let (tx, _rx) = futures::channel::mpsc::unbounded();
        let dest = extract(&tarball, &compat, "GE-Proton1-1", &tx).unwrap();
        assert_eq!(dest, compat.join("GE-Proton1-1"));
        assert_eq!(installed(&compat).len(), 1);
        assert!(!tarball.exists());
        let _ = std::fs::remove_dir_all(&root);
    }
}
