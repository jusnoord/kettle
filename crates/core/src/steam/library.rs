//! Installed games: kettle's install database and Steam-style library folders.
//!
//! Games are installed into `<library>/steamapps/common/<dir>`, the layout the official
//! client uses. Writing `appmanifest_<appid>.acf` files (so Steam recognizes installs)
//! comes with the Steamworks launch path in phase 3.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::config::write_json_atomic;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum TargetOs {
    Linux,
    Windows,
}

impl TargetOs {
    pub fn as_arg(self) -> &'static str {
        match self {
            TargetOs::Linux => "linux",
            TargetOs::Windows => "windows",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct DepotManifest {
    pub depot: u32,
    #[serde(with = "u64_string")]
    pub manifest: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct InstalledGame {
    pub appid: u32,
    pub name: String,
    pub os: TargetOs,
    pub dir: PathBuf,
    /// False while the first download is running or after it was cancelled/failed.
    pub complete: bool,
    #[serde(default)]
    pub depots: Vec<DepotManifest>,
    /// Unix time of the last successful install/update/verify.
    #[serde(default)]
    pub updated_at: Option<u64>,
    /// Size on disk of the selected depots, from the last install plan.
    #[serde(default)]
    pub disk_bytes: Option<u64>,
    /// Installed by the official client (found through its app manifests).
    #[serde(default)]
    pub from_steam: bool,
}

/// `~/.local/share/kettle/installed.json`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct InstalledDb {
    #[serde(default)]
    pub games: BTreeMap<u32, InstalledGame>,
}

impl InstalledDb {
    pub fn load(path: &Path) -> Self {
        match std::fs::read(path) {
            Ok(bytes) => serde_json::from_slice(&bytes).unwrap_or_else(|e| {
                tracing::error!("installed-games database {} is invalid: {e}", path.display());
                Self::default()
            }),
            Err(_) => Self::default(),
        }
    }

    /// Save (small local file: written synchronously so saves stay ordered).
    pub fn save(&self, path: &Path) -> std::io::Result<()> {
        write_json_atomic(path, self)
    }
}

#[derive(Debug, thiserror::Error)]
pub enum LibraryError {
    #[error("refusing to delete {0}: it is not a game folder inside the library")]
    UnsafePath(PathBuf),
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),
}

/// A Steam-style library root.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct LibraryFolder {
    pub root: PathBuf,
}

impl LibraryFolder {
    pub fn new(root: impl Into<PathBuf>) -> Self {
        Self { root: root.into() }
    }

    pub fn common_dir(&self) -> PathBuf {
        self.root.join("steamapps").join("common")
    }

    /// Install directory for a game, named after it like Steam does.
    /// The library a game folder belongs to (`<root>/steamapps/common/<dir>` → `<root>`).
    pub fn containing(dir: &Path) -> Option<Self> {
        let common = dir.parent()?;
        let steamapps = common.parent()?;
        let root = steamapps.parent()?;
        (common.file_name()? == "common" && steamapps.file_name()? == "steamapps").then(|| Self::new(root))
    }

    pub fn install_dir_for(&self, appid: u32, name: &str) -> PathBuf {
        self.common_dir().join(sanitize_dir_name(appid, name))
    }

    /// Delete an install directory. Only directories directly inside
    /// `<root>/steamapps/common` are accepted, after resolving symlinks.
    pub async fn remove_install(&self, dir: &Path) -> Result<(), LibraryError> {
        let common = match tokio::fs::canonicalize(self.common_dir()).await {
            Ok(p) => p,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                return Err(LibraryError::UnsafePath(dir.to_path_buf()));
            }
            Err(e) => return Err(e.into()),
        };
        let target = match tokio::fs::canonicalize(dir).await {
            Ok(p) => p,
            // Already gone: nothing to delete.
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
            Err(e) => return Err(e.into()),
        };
        if target.parent() != Some(common.as_path()) {
            return Err(LibraryError::UnsafePath(dir.to_path_buf()));
        }
        tokio::fs::remove_dir_all(&target).await?;
        Ok(())
    }
}

/// Make a game name usable as a single directory name.
pub fn sanitize_dir_name(appid: u32, name: &str) -> String {
    let cleaned: String = name
        .chars()
        .map(|c| match c {
            '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|' => ' ',
            c if c.is_control() => ' ',
            c => c,
        })
        .collect();
    // Drop words made only of dots ("..", "."), then collapse whitespace.
    let cleaned = cleaned
        .split_whitespace()
        .filter(|w| !w.chars().all(|c| c == '.'))
        .collect::<Vec<_>>()
        .join(" ");
    if cleaned.is_empty() {
        format!("app_{appid}")
    } else {
        cleaned
    }
}

/// Free space for unprivileged users on the filesystem holding `path` (or its nearest
/// existing ancestor).
pub fn free_space(path: &Path) -> Option<u64> {
    let existing = path.ancestors().find(|p| p.exists())?;
    let st = rustix::fs::statvfs(existing).ok()?;
    Some(st.f_bavail.saturating_mul(st.f_frsize))
}

pub fn unix_now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

mod u64_string {
    use serde::{Deserialize, Deserializer, Serializer};

    pub fn serialize<S: Serializer>(v: &u64, s: S) -> Result<S::Ok, S::Error> {
        s.serialize_str(&v.to_string())
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<u64, D::Error> {
        String::deserialize(d)?.parse().map_err(serde::de::Error::custom)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sanitizes_names() {
        assert_eq!(sanitize_dir_name(1, "Hades"), "Hades");
        assert_eq!(sanitize_dir_name(1, "Half-Life 2: Episode One"), "Half-Life 2 Episode One");
        assert_eq!(sanitize_dir_name(1, "../../etc"), "etc");
        assert_eq!(sanitize_dir_name(7, ".."), "app_7");
        assert_eq!(sanitize_dir_name(7, "  /\\  "), "app_7");
        assert_eq!(sanitize_dir_name(7, "a\nb\tc"), "a b c");
    }

    #[tokio::test]
    async fn remove_install_only_inside_common() {
        let root = std::env::temp_dir().join(format!("kettle-lib-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let lib = LibraryFolder::new(&root);
        let game = lib.install_dir_for(1, "Game");
        std::fs::create_dir_all(game.join("sub")).unwrap();
        std::fs::write(game.join("sub/file"), b"x").unwrap();
        let outside = root.join("outside");
        std::fs::create_dir_all(&outside).unwrap();

        // The common dir itself, the library root and paths outside are refused.
        assert!(matches!(lib.remove_install(&lib.common_dir()).await, Err(LibraryError::UnsafePath(_))));
        assert!(matches!(lib.remove_install(&root).await, Err(LibraryError::UnsafePath(_))));
        assert!(matches!(lib.remove_install(&outside).await, Err(LibraryError::UnsafePath(_))));
        assert!(matches!(
            lib.remove_install(&game.join("sub")).await,
            Err(LibraryError::UnsafePath(_))
        ));
        assert!(matches!(
            lib.remove_install(&lib.common_dir().join("Game/../../..")).await,
            Err(LibraryError::UnsafePath(_))
        ));
        // A symlink inside common that points outside is resolved and refused.
        let link = lib.common_dir().join("Link");
        std::os::unix::fs::symlink(&outside, &link).unwrap();
        assert!(matches!(lib.remove_install(&link).await, Err(LibraryError::UnsafePath(_))));
        assert!(outside.exists());

        lib.remove_install(&game).await.unwrap();
        assert!(!game.exists());
        // Removing again is fine.
        lib.remove_install(&game).await.unwrap();
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn containing_library() {
        let lib = LibraryFolder::new("/games");
        let dir = lib.install_dir_for(1, "Hades");
        assert_eq!(LibraryFolder::containing(&dir), Some(lib));
        assert_eq!(LibraryFolder::containing("/games/other/Hades".as_ref()), None);
        assert_eq!(LibraryFolder::containing("/".as_ref()), None);
    }

    #[test]
    fn free_space_of_missing_dir_uses_ancestor() {
        let p = std::env::temp_dir().join("kettle-no-such-dir/a/b");
        assert!(free_space(&p).is_some_and(|b| b > 0));
    }

    #[test]
    fn db_roundtrip() {
        let mut db = InstalledDb::default();
        db.games.insert(
            1007,
            InstalledGame {
                appid: 1007,
                name: "SDK".into(),
                os: TargetOs::Windows,
                dir: "/x".into(),
                complete: true,
                depots: vec![DepotManifest { depot: 1004, manifest: 7604377918839582995 }],
                updated_at: Some(1),
                disk_bytes: Some(2),
                from_steam: false,
            },
        );
        let json = serde_json::to_string(&db).unwrap();
        assert!(json.contains("\"7604377918839582995\""));
        assert_eq!(serde_json::from_str::<InstalledDb>(&json).unwrap(), db);
    }
}
