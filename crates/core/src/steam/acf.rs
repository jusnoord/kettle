//! The official client's on-disk state: Steam root, library folders
//! (`libraryfolders.vdf`) and app manifests (`appmanifest_<appid>.acf`).
//!
//! kettle writes an app manifest for every game it installs into a Steam library, so
//! the official client treats the game as installed (needed to launch Steamworks
//! games through it), and reads existing manifests to show games Steam installed.

use std::collections::HashMap;
use std::fmt::Write as _;
use std::path::{Path, PathBuf};

use serde::Deserialize;

use crate::steam::library::DepotManifest;

/// `StateFlags` value for a fully installed app.
pub const STATE_FULLY_INSTALLED: u32 = 4;

/// The Steam installation directory (`~/.steam/root` or `~/.local/share/Steam`).
pub fn steam_root() -> Option<PathBuf> {
    let home = PathBuf::from(std::env::var_os("HOME")?);
    [home.join(".steam/root"), home.join(".local/share/Steam"), home.join(".steam/steam")]
        .into_iter()
        .filter_map(|p| std::fs::canonicalize(p).ok())
        .find(|p| p.join("steamapps").is_dir())
}

#[derive(Deserialize)]
struct LibraryFolderEntry {
    path: PathBuf,
}

/// Library roots listed in `libraryfolders.vdf` (the Steam root itself is always first).
pub fn library_folders(steam_root: &Path) -> Vec<PathBuf> {
    let mut out = vec![steam_root.to_path_buf()];
    let file = steam_root.join("steamapps/libraryfolders.vdf");
    let Ok(text) = std::fs::read_to_string(&file) else {
        return out;
    };
    match parse_library_folders(&text) {
        Ok(paths) => {
            for p in paths {
                let canonical = std::fs::canonicalize(&p).unwrap_or(p);
                if !out.contains(&canonical) {
                    out.push(canonical);
                }
            }
        }
        Err(e) => tracing::warn!("could not parse {}: {e}", file.display()),
    }
    out
}

pub fn parse_library_folders(text: &str) -> Result<Vec<PathBuf>, String> {
    let map: HashMap<String, LibraryFolderEntry> = keyvalues_serde::from_str(text).map_err(|e| e.to_string())?;
    let mut entries: Vec<(u32, PathBuf)> =
        map.into_iter().filter_map(|(k, v)| Some((k.parse().ok()?, v.path))).collect();
    entries.sort();
    Ok(entries.into_iter().map(|(_, p)| p).collect())
}

#[derive(Debug, Deserialize)]
struct AcfDepot {
    manifest: u64,
}

#[derive(Debug, Deserialize)]
struct AcfAppState {
    appid: u32,
    #[serde(default)]
    name: String,
    installdir: String,
    #[serde(rename = "StateFlags", default)]
    state_flags: u32,
    #[serde(rename = "SizeOnDisk", default)]
    size_on_disk: u64,
    #[serde(default)]
    buildid: u64,
    #[serde(rename = "InstalledDepots", default)]
    installed_depots: HashMap<String, AcfDepot>,
}

/// An installed app as recorded in a library's `appmanifest_<appid>.acf`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InstalledApp {
    pub appid: u32,
    pub name: String,
    pub dir: PathBuf,
    pub size_on_disk: u64,
    pub buildid: u64,
    pub depots: Vec<DepotManifest>,
    pub fully_installed: bool,
}

pub fn parse_app_manifest(text: &str, library: &Path) -> Result<InstalledApp, String> {
    let a: AcfAppState = keyvalues_serde::from_str(text).map_err(|e| e.to_string())?;
    let mut depots: Vec<DepotManifest> = a
        .installed_depots
        .iter()
        .filter_map(|(k, d)| Some(DepotManifest { depot: k.parse().ok()?, manifest: d.manifest }))
        .collect();
    depots.sort_by_key(|d| d.depot);
    Ok(InstalledApp {
        appid: a.appid,
        name: a.name,
        dir: library.join("steamapps/common").join(&a.installdir),
        size_on_disk: a.size_on_disk,
        buildid: a.buildid,
        depots,
        fully_installed: a.state_flags & STATE_FULLY_INSTALLED != 0,
    })
}

/// All apps recorded in a library's manifests (unreadable files are skipped).
pub fn scan_library(library: &Path) -> Vec<InstalledApp> {
    let Ok(entries) = std::fs::read_dir(library.join("steamapps")) else {
        return Vec::new();
    };
    entries
        .filter_map(|e| e.ok())
        .filter(|e| {
            let n = e.file_name();
            let n = n.to_string_lossy();
            n.starts_with("appmanifest_") && n.ends_with(".acf")
        })
        .filter_map(|e| {
            let text = std::fs::read_to_string(e.path()).ok()?;
            parse_app_manifest(&text, library)
                .map_err(|err| tracing::debug!("skipping {}: {err}", e.path().display()))
                .ok()
        })
        .collect()
}

/// What kettle knows when writing a manifest for a game it installed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AppManifest {
    pub appid: u32,
    pub name: String,
    pub installdir: String,
    pub buildid: u64,
    pub size_on_disk: u64,
    pub last_owner: Option<u64>,
    /// `(depot, manifest, size)`.
    pub depots: Vec<(u32, u64, u64)>,
    /// `(depot, app)` for shared depots that were not installed (redistributables).
    pub shared_depots: Vec<(u32, u32)>,
    pub last_updated: u64,
}

fn quote(s: &str) -> String {
    format!("\"{}\"", s.replace('\\', "\\\\").replace('"', "\\\""))
}

impl AppManifest {
    /// Render in the official client's format.
    pub fn render(&self) -> String {
        let mut o = String::new();
        let kv = |o: &mut String, indent: usize, k: &str, v: &str| {
            let _ = writeln!(o, "{}{}\t\t{}", "\t".repeat(indent), quote(k), quote(v));
        };
        o.push_str("\"AppState\"\n{\n");
        kv(&mut o, 1, "appid", &self.appid.to_string());
        kv(&mut o, 1, "Universe", "1");
        kv(&mut o, 1, "name", &self.name);
        kv(&mut o, 1, "StateFlags", &STATE_FULLY_INSTALLED.to_string());
        kv(&mut o, 1, "installdir", &self.installdir);
        kv(&mut o, 1, "LastUpdated", &self.last_updated.to_string());
        kv(&mut o, 1, "LastPlayed", "0");
        kv(&mut o, 1, "SizeOnDisk", &self.size_on_disk.to_string());
        kv(&mut o, 1, "StagingSize", "0");
        kv(&mut o, 1, "buildid", &self.buildid.to_string());
        kv(&mut o, 1, "LastOwner", &self.last_owner.unwrap_or(0).to_string());
        kv(&mut o, 1, "DownloadType", "1");
        kv(&mut o, 1, "UpdateResult", "0");
        for k in ["BytesToDownload", "BytesDownloaded", "BytesToStage", "BytesStaged"] {
            kv(&mut o, 1, k, "0");
        }
        kv(&mut o, 1, "TargetBuildID", &self.buildid.to_string());
        kv(&mut o, 1, "AutoUpdateBehavior", "0");
        kv(&mut o, 1, "AllowOtherDownloadsWhileRunning", "0");
        kv(&mut o, 1, "ScheduledAutoUpdate", "0");
        o.push_str("\t\"InstalledDepots\"\n\t{\n");
        for (depot, manifest, size) in &self.depots {
            let _ = writeln!(o, "\t\t{}\n\t\t{{", quote(&depot.to_string()));
            kv(&mut o, 3, "manifest", &manifest.to_string());
            kv(&mut o, 3, "size", &size.to_string());
            o.push_str("\t\t}\n");
        }
        o.push_str("\t}\n");
        if !self.shared_depots.is_empty() {
            o.push_str("\t\"SharedDepots\"\n\t{\n");
            for (depot, app) in &self.shared_depots {
                kv(&mut o, 2, &depot.to_string(), &app.to_string());
            }
            o.push_str("\t}\n");
        }
        o.push_str("\t\"UserConfig\"\n\t{\n");
        kv(&mut o, 2, "language", "english");
        o.push_str("\t}\n\t\"MountedConfig\"\n\t{\n");
        kv(&mut o, 2, "language", "english");
        o.push_str("\t}\n}\n");
        o
    }

    pub fn path(&self, library: &Path) -> PathBuf {
        library.join("steamapps").join(format!("appmanifest_{}.acf", self.appid))
    }

    /// Write atomically into `<library>/steamapps/`.
    pub fn write(&self, library: &Path) -> std::io::Result<PathBuf> {
        let path = self.path(library);
        let tmp = path.with_extension("acf.tmp");
        std::fs::write(&tmp, self.render())?;
        std::fs::rename(&tmp, &path)?;
        Ok(path)
    }
}

/// Remove a manifest kettle wrote (or Steam wrote) for an uninstalled game.
pub fn remove_app_manifest(library: &Path, appid: u32) -> std::io::Result<()> {
    match std::fs::remove_file(library.join("steamapps").join(format!("appmanifest_{appid}.acf"))) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e),
        _ => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const LIBRARYFOLDERS: &str = r#""libraryfolders"
{
	"0"
	{
		"path"		"/home/user/.local/share/Steam"
		"label"		""
		"contentid"		"6208890369752348778"
		"totalsize"		"0"
		"apps"
		{
			"228980"		"128713194"
		}
	}
	"1"
	{
		"path"		"/mnt/games/SteamLibrary"
		"label"		""
		"apps"
		{
		}
	}
}
"#;

    /// Copied from a real Steam install (app 1070560), with `SharedDepots` and a
    /// `UserConfig` from another real manifest.
    const REAL_ACF: &str = r#""AppState"
{
	"appid"		"1070560"
	"Universe"		"1"
	"name"		"Steam Linux Runtime 1.0 (scout)"
	"StateFlags"		"4"
	"installdir"		"SteamLinuxRuntime"
	"LastUpdated"		"1794103635"
	"LastPlayed"		"0"
	"SizeOnDisk"		"223012461"
	"StagingSize"		"0"
	"buildid"		"26115262"
	"LastOwner"		"76561197960287930"
	"DownloadType"		"4"
	"UpdateResult"		"0"
	"BytesToDownload"		"957685"
	"BytesDownloaded"		"0"
	"BytesToStage"		"0"
	"BytesStaged"		"0"
	"TargetBuildID"		"26115262"
	"AutoUpdateBehavior"		"0"
	"AllowOtherDownloadsWhileRunning"		"0"
	"ScheduledAutoUpdate"		"1794647168"
	"InstalledDepots"
	{
		"1070561"
		{
			"manifest"		"8475493586714137016"
			"size"		"223012461"
		}
	}
	"SharedDepots"
	{
		"228989"		"228980"
	}
	"UserConfig"
	{
		"language"		"english"
	}
	"MountedConfig"
	{
	}
}
"#;

    #[test]
    fn parses_library_folders() {
        assert_eq!(
            parse_library_folders(LIBRARYFOLDERS).unwrap(),
            vec![PathBuf::from("/home/user/.local/share/Steam"), PathBuf::from("/mnt/games/SteamLibrary")]
        );
    }

    #[test]
    fn reads_real_manifest() {
        let app = parse_app_manifest(REAL_ACF, Path::new("/lib")).unwrap();
        assert_eq!(app.appid, 1070560);
        assert_eq!(app.dir, PathBuf::from("/lib/steamapps/common/SteamLinuxRuntime"));
        assert_eq!(app.buildid, 26115262);
        assert_eq!(app.size_on_disk, 223012461);
        assert!(app.fully_installed);
        assert_eq!(app.depots, vec![DepotManifest { depot: 1070561, manifest: 8475493586714137016 }]);
    }

    #[test]
    fn written_manifest_round_trips() {
        let m = AppManifest {
            appid: 1509960,
            name: "PICO PARK \"Deluxe\"".into(),
            installdir: "PICO_PARK_ONLINE".into(),
            buildid: 26070852,
            size_on_disk: 80044324,
            last_owner: Some(76561197960287930),
            depots: vec![(1509961, 247408282787103397, 80044324)],
            shared_depots: vec![(228988, 228980), (228990, 228980)],
            last_updated: 1_800_000_000,
        };
        let text = m.render();
        assert!(text.contains("\t\"SharedDepots\"\n\t{\n\t\t\"228988\"\t\t\"228980\"\n"));
        let back = parse_app_manifest(&text, Path::new("/lib")).unwrap();
        assert_eq!(back.appid, 1509960);
        assert_eq!(back.name, "PICO PARK \"Deluxe\"");
        assert_eq!(back.buildid, 26070852);
        assert_eq!(back.depots, vec![DepotManifest { depot: 1509961, manifest: 247408282787103397 }]);
        assert!(back.fully_installed);

        let dir = std::env::temp_dir().join(format!("kettle-acf-{}", std::process::id()));
        std::fs::create_dir_all(dir.join("steamapps")).unwrap();
        let path = m.write(&dir).unwrap();
        assert_eq!(scan_library(&dir).len(), 1);
        remove_app_manifest(&dir, 1509960).unwrap();
        assert!(!path.exists());
        remove_app_manifest(&dir, 1509960).unwrap();
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Reads the real local Steam install: cargo test -- --ignored steam_real
    #[test]
    #[ignore]
    fn steam_real() {
        let root = steam_root().expect("no Steam install");
        for lib in library_folders(&root) {
            for app in scan_library(&lib) {
                eprintln!("{} {:?} installed={} {}", app.appid, app.name, app.fully_installed, app.dir.display());
            }
        }
    }
}

/// The local Steam install as kettle sees it.
#[derive(Debug, Clone, Default)]
pub struct SteamState {
    pub root: Option<PathBuf>,
    pub libraries: Vec<PathBuf>,
    pub apps: Vec<InstalledApp>,
    pub protons: Vec<crate::launch::proton::ProtonInstall>,
    /// The Proton Steam itself would use by default.
    pub default_proton: Option<crate::launch::proton::ProtonInstall>,
}

/// Scan Steam's libraries, installed apps and Proton builds off the async threads.
pub async fn scan_steam() -> SteamState {
    tokio::task::spawn_blocking(|| {
        let Some(root) = steam_root() else {
            return SteamState::default();
        };
        let libraries = library_folders(&root);
        let apps = libraries.iter().flat_map(|l| scan_library(l)).collect();
        let protons = crate::launch::proton::installed(Some(&root), &libraries);
        let default_proton = crate::launch::proton::steam_default(&root, &protons);
        SteamState { root: Some(root), libraries, apps, protons, default_proton }
    })
    .await
    .unwrap_or_default()
}
