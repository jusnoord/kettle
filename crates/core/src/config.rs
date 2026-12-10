//! XDG paths: ~/.config/kettle, ~/.cache/kettle, ~/.local/share/kettle.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::launch::LaunchMode;

#[derive(Debug, Clone)]
pub struct Paths {
    pub config_dir: PathBuf,
    pub cache_dir: PathBuf,
    pub data_dir: PathBuf,
}

impl Paths {
    /// Resolve the standard XDG directories. Returns `None` if no home directory is known.
    pub fn from_xdg() -> Option<Self> {
        let dirs = directories::ProjectDirs::from("", "", "kettle")?;
        Some(Self {
            config_dir: dirs.config_dir().to_path_buf(),
            cache_dir: dirs.cache_dir().to_path_buf(),
            data_dir: dirs.data_dir().to_path_buf(),
        })
    }

    pub fn settings_file(&self) -> PathBuf {
        self.config_dir.join("settings.json")
    }

    pub fn playtime_file(&self) -> PathBuf {
        self.data_dir.join("playtime.json")
    }

    pub fn installed_db_file(&self) -> PathBuf {
        self.data_dir.join("installed.json")
    }

    /// Steam's own library when Steam is installed (so the client sees kettle's
    /// installs), otherwise `~/.local/share/kettle/library`.
    pub fn default_library_dir(&self) -> PathBuf {
        crate::steam::acf::steam_root().unwrap_or_else(|| self.data_dir.join("library"))
    }

    /// Wine prefix for a game.
    pub fn prefix_dir(&self, appid: u32) -> PathBuf {
        self.prefixes_dir().join(appid.to_string())
    }

    pub fn prefixes_dir(&self) -> PathBuf {
        self.data_dir.join("prefixes")
    }

    /// Output of the last launches of a game.
    pub fn game_log(&self, appid: u32) -> PathBuf {
        self.cache_dir.join("logs").join(format!("{appid}.log"))
    }
}

/// Per-game launch settings.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct GameSettings {
    /// `None` uses the global default.
    pub mode: Option<LaunchMode>,
    /// `PROTONPATH` (umu codename like "GE-Proton", or a Proton directory).
    /// `None` uses the global default.
    pub proton: Option<String>,
    /// Steam-style launch options (`VAR=1 %command% -arg`).
    pub launch_options: String,
    /// Executable relative to the install folder, overriding appinfo.
    pub executable: Option<String>,
    /// Run native games directly instead of in the Steam Linux Runtime.
    pub native_direct: bool,
}

impl GameSettings {
    pub fn is_default(&self) -> bool {
        *self == Self::default()
    }
}

/// User settings, stored as JSON in `~/.config/kettle/settings.json`.
/// Holds no secrets: the Web API key lives in the system keyring and the Steam
/// login token in DepotDownloader's own `-remember-password` store.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    /// Steam account name used for `-username <name> -remember-password`.
    pub account_name: Option<String>,
    /// SteamID64 of the account, for the owned-games Web API call.
    #[serde(with = "opt_u64_string")]
    pub steam_id: Option<u64>,
    /// Steam-style library root (games go in `<root>/steamapps/common/<dir>`).
    pub library_dir: Option<PathBuf>,
    /// Override for the DepotDownloader executable (default: `DepotDownloader` on PATH).
    pub depotdownloader: Option<PathBuf>,
    /// Default `PROTONPATH` for Windows games. `None` follows Steam's own default
    /// Proton (or GE-Proton when Steam has none).
    pub default_proton: Option<String>,
    pub games: BTreeMap<u32, GameSettings>,
    /// How games start unless a game says otherwise.
    pub default_mode: LaunchMode,
    /// What Automatic learned per game (Direct worked / needed Steam).
    pub auto_learned: BTreeMap<u32, LaunchMode>,
    /// The one-time warning about Automatic's possible double launch was shown.
    pub auto_warned: bool,
    /// Pinned games, shown first in the library.
    pub pinned: BTreeSet<u32>,
}

impl Settings {
    /// Load settings; a missing or unreadable file gives defaults (logged).
    pub fn load(path: &Path) -> Self {
        match std::fs::read(path) {
            Ok(bytes) => serde_json::from_slice(&bytes).unwrap_or_else(|e| {
                tracing::warn!("ignoring invalid settings file {}: {e}", path.display());
                Self::default()
            }),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Self::default(),
            Err(e) => {
                tracing::warn!("could not read settings file {}: {e}", path.display());
                Self::default()
            }
        }
    }

    /// Save (small local file: written synchronously so saves stay ordered).
    pub fn save(&self, path: &Path) -> std::io::Result<()> {
        write_json_atomic(path, self)
    }

    pub fn library_dir(&self, paths: &Paths) -> PathBuf {
        self.library_dir.clone().unwrap_or_else(|| paths.default_library_dir())
    }

    /// The launch mode chosen for a game (its own, or the global default).
    pub fn mode_for(&self, appid: u32) -> LaunchMode {
        self.game(appid).mode.unwrap_or(self.default_mode)
    }

    pub fn game(&self, appid: u32) -> GameSettings {
        self.games.get(&appid).cloned().unwrap_or_default()
    }

    /// Store per-game settings (dropping entries that are all defaults).
    pub fn set_game(&mut self, appid: u32, g: GameSettings) {
        if g.is_default() {
            self.games.remove(&appid);
        } else {
            self.games.insert(appid, g);
        }
    }

    /// `PROTONPATH` for a game: its own choice, else the global default, else
    /// `fallback` (the Proton Steam uses, or GE-Proton without Steam).
    pub fn proton_for(&self, appid: u32, fallback: &str) -> String {
        self.game(appid).proton.or_else(|| self.default_proton.clone()).unwrap_or_else(|| fallback.to_string())
    }

    pub fn depotdownloader(&self) -> PathBuf {
        self.depotdownloader.clone().unwrap_or_else(|| PathBuf::from("DepotDownloader"))
    }
}

/// Write JSON to a temp file and rename it over `path`.
pub fn write_json_atomic<T: Serialize>(path: &Path, value: &T) -> std::io::Result<()> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let bytes = serde_json::to_vec_pretty(value).map_err(std::io::Error::other)?;
    let tmp = path.with_extension("json.tmp");
    std::fs::write(&tmp, bytes)?;
    std::fs::rename(&tmp, path)
}

/// SteamIDs exceed JavaScript's safe integer range; store them as strings.
mod opt_u64_string {
    use serde::{Deserialize, Deserializer, Serializer};

    pub fn serialize<S: Serializer>(v: &Option<u64>, s: S) -> Result<S::Ok, S::Error> {
        match v {
            Some(n) => s.serialize_str(&n.to_string()),
            None => s.serialize_none(),
        }
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<Option<u64>, D::Error> {
        let v: Option<String> = Option::deserialize(d)?;
        v.map(|s| s.parse().map_err(serde::de::Error::custom)).transpose()
    }
}

/// Two-letter store country code guessed from a POSIX locale such as `en_US.UTF-8`.
/// Falls back to "us".
pub fn country_code_from_locale(locale: Option<&str>) -> String {
    locale
        .and_then(|l| l.split(['.', '@']).next())
        .and_then(|l| l.split_once('_'))
        .map(|(_, cc)| cc.to_ascii_lowercase())
        .filter(|cc| cc.len() == 2 && cc.chars().all(|c| c.is_ascii_alphabetic()))
        .unwrap_or_else(|| "us".to_string())
}

/// Store country code from `LC_ALL` / `LC_MONETARY` / `LANG`.
pub fn country_code() -> String {
    let locale = ["LC_ALL", "LC_MONETARY", "LANG"]
        .iter()
        .find_map(|k| std::env::var(k).ok().filter(|v| !v.is_empty()));
    country_code_from_locale(locale.as_deref())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn country_from_locale() {
        assert_eq!(country_code_from_locale(Some("en_US.UTF-8")), "us");
        assert_eq!(country_code_from_locale(Some("nl_NL.UTF-8@euro")), "nl");
        assert_eq!(country_code_from_locale(Some("de_DE")), "de");
        assert_eq!(country_code_from_locale(Some("C.UTF-8")), "us");
        assert_eq!(country_code_from_locale(Some("POSIX")), "us");
        assert_eq!(country_code_from_locale(None), "us");
    }

    #[test]
    fn settings_roundtrip() {
        let s = Settings {
            account_name: Some("someone".into()),
            steam_id: Some(76561197960287930),
            library_dir: None,
            depotdownloader: None,
            default_proton: None,
            games: BTreeMap::from([(
                10,
                GameSettings { launch_options: "PROTON_USE_WINED3D=1 %command%".into(), ..Default::default() },
            )]),
            pinned: BTreeSet::from([10, 20]),
            default_mode: LaunchMode::Auto,
            auto_learned: BTreeMap::from([(30, LaunchMode::Steam)]),
            auto_warned: true,
        };
        let json = serde_json::to_string(&s).unwrap();
        assert!(json.contains("\"76561197960287930\""));
        assert_eq!(serde_json::from_str::<Settings>(&json).unwrap(), s);
        // Unknown/missing fields are tolerated.
        assert_eq!(serde_json::from_str::<Settings>("{}").unwrap(), Settings::default());
    }
}
