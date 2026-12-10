//! Reader for Steam's binary app info cache (`<steam>/appcache/appinfo.vdf`).
//!
//! Provides launch entries (executable, arguments), install folder names, build IDs
//! and depot metadata for apps the local Steam client knows about.
//!
//! Layout (versions 27–29, little-endian):
//! ```text
//! u32 magic (0x07564427 v27 / 0x07564428 v28 / 0x07564429 v29), u32 universe
//! v29: i64 offset of the key string table
//! repeated until appid == 0:
//!   u32 appid, u32 size (bytes that follow for this app)
//!   u32 info_state, u32 last_updated, u64 pics_token, [20] text sha1, u32 change_number
//!   v28+: [20] binary sha1
//!   binary KeyValues: u8 type, key, value…; type 8 ends a map
//!     keys are NUL-terminated strings, or (v29) u32 indexes into the string table
//! v29 string table: u32 count, then NUL-terminated strings
//! ```

use std::collections::HashMap;
use std::path::Path;

use crate::steam::library::TargetOs;

const MAGIC_V27: u32 = 0x0756_4427;
const MAGIC_V28: u32 = 0x0756_4428;
const MAGIC_V29: u32 = 0x0756_4429;

#[derive(Debug, thiserror::Error)]
pub enum AppInfoError {
    #[error("unsupported appinfo.vdf version (magic {0:#x})")]
    UnsupportedVersion(u32),
    #[error("appinfo.vdf is truncated or corrupt at byte {0}")]
    Corrupt(usize),
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),
}

/// A binary KeyValues value.
#[derive(Debug, Clone, PartialEq)]
pub enum Kv {
    Map(Vec<(String, Kv)>),
    Str(String),
    Int(i64),
    Float(f32),
}

impl Kv {
    pub fn get(&self, key: &str) -> Option<&Kv> {
        match self {
            // Keys are case-insensitive in practice ("LaunchMenu" vs "launchmenu").
            Kv::Map(entries) => entries.iter().find(|(k, _)| k.eq_ignore_ascii_case(key)).map(|(_, v)| v),
            _ => None,
        }
    }

    pub fn path(&self, keys: &[&str]) -> Option<&Kv> {
        keys.iter().try_fold(self, |kv, k| kv.get(k))
    }

    pub fn as_str(&self) -> Option<&str> {
        match self {
            Kv::Str(s) => Some(s),
            _ => None,
        }
    }

    /// Numbers are stored as either ints or strings depending on the field.
    pub fn as_u64(&self) -> Option<u64> {
        match self {
            Kv::Int(i) => u64::try_from(*i).ok(),
            Kv::Str(s) => s.trim().parse().ok(),
            _ => None,
        }
    }

    pub fn entries(&self) -> &[(String, Kv)] {
        match self {
            Kv::Map(e) => e,
            _ => &[],
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LaunchEntry {
    pub executable: String,
    pub arguments: String,
    pub workingdir: Option<String>,
    pub description: Option<String>,
    /// e.g. "default", "option1", "server", "editor"; empty if unset.
    pub kind: String,
    pub oslist: Vec<String>,
    pub betakey: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DepotInfo {
    pub depot: u32,
    pub oslist: Vec<String>,
    /// Set for depots shared from another app (e.g. 228980 redistributables).
    pub from_app: Option<u32>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AppInfo {
    pub appid: u32,
    pub name: String,
    /// "Game", "Tool", "Application", "DLC", "Config"… (case varies).
    pub kind: String,
    pub installdir: Option<String>,
    /// Build ID of the public branch.
    pub buildid: Option<u64>,
    pub launch: Vec<LaunchEntry>,
    pub depots: Vec<DepotInfo>,
}

fn oslist(kv: Option<&Kv>) -> Vec<String> {
    kv.and_then(Kv::as_str)
        .map(|s| s.split(',').map(|o| o.trim().to_lowercase()).filter(|o| !o.is_empty()).collect())
        .unwrap_or_default()
}

impl AppInfo {
    fn from_kv(appid: u32, root: &Kv) -> Self {
        let info = root.get("appinfo").unwrap_or(root);
        let common = info.get("common");
        let config = info.get("config");
        let launch = config
            .and_then(|c| c.get("launch"))
            .map(|l| {
                l.entries()
                    .iter()
                    .filter_map(|(_, e)| {
                        Some(LaunchEntry {
                            executable: e.get("executable")?.as_str()?.to_string(),
                            arguments: e.get("arguments").and_then(Kv::as_str).unwrap_or_default().to_string(),
                            workingdir: e.get("workingdir").and_then(Kv::as_str).map(str::to_string),
                            description: e.get("description").and_then(Kv::as_str).map(str::to_string),
                            kind: e.get("type").and_then(Kv::as_str).unwrap_or_default().to_lowercase(),
                            oslist: oslist(e.path(&["config", "oslist"])),
                            betakey: e.path(&["config", "betakey"]).and_then(Kv::as_str).map(str::to_string),
                        })
                    })
                    .collect()
            })
            .unwrap_or_default();
        let depots_kv = info.get("depots");
        let depots = depots_kv
            .map(|d| {
                d.entries()
                    .iter()
                    .filter_map(|(k, v)| {
                        let depot = k.parse().ok()?;
                        Some(DepotInfo {
                            depot,
                            oslist: oslist(v.path(&["config", "oslist"])),
                            from_app: v.get("depotfromapp").and_then(Kv::as_u64).and_then(|a| u32::try_from(a).ok()),
                        })
                    })
                    .collect()
            })
            .unwrap_or_default();
        AppInfo {
            appid,
            name: common.and_then(|c| c.get("name")).and_then(Kv::as_str).unwrap_or_default().to_string(),
            kind: common.and_then(|c| c.get("type")).and_then(Kv::as_str).unwrap_or_default().to_string(),
            installdir: config.and_then(|c| c.get("installdir")).and_then(Kv::as_str).map(str::to_string),
            buildid: depots_kv.and_then(|d| d.path(&["branches", "public", "buildid"])).and_then(Kv::as_u64),
            launch,
            depots,
        }
    }

    pub fn is_game(&self) -> bool {
        self.kind.eq_ignore_ascii_case("game") || self.kind.eq_ignore_ascii_case("demo")
    }

    /// The launch entry Steam would use by default for `os`, ignoring beta-only
    /// entries. Entries without an OS list count for any OS, but a Windows `.exe`
    /// is never chosen for Linux and vice versa.
    pub fn launch_for(&self, os: TargetOs) -> Option<&LaunchEntry> {
        let os_name = os.as_arg();
        let fits = |e: &&LaunchEntry| {
            let is_exe = e.executable.to_ascii_lowercase().ends_with(".exe");
            e.betakey.is_none()
                && (e.oslist.iter().any(|o| o == os_name) || (e.oslist.is_empty() && is_exe == (os == TargetOs::Windows)))
        };
        let rank = |e: &LaunchEntry| match e.kind.as_str() {
            "default" | "" => 0,
            "option1" | "option2" | "option3" => 1,
            _ => 2, // server, editor, config, vr…
        };
        self.launch.iter().filter(fits).min_by_key(|e| (rank(e), e.oslist.is_empty()))
    }
}

struct Reader<'a> {
    buf: &'a [u8],
    pos: usize,
}

impl<'a> Reader<'a> {
    fn take(&mut self, n: usize) -> Result<&'a [u8], AppInfoError> {
        let end = self.pos.checked_add(n).filter(|&e| e <= self.buf.len()).ok_or(AppInfoError::Corrupt(self.pos))?;
        let s = &self.buf[self.pos..end];
        self.pos = end;
        Ok(s)
    }
    fn u8(&mut self) -> Result<u8, AppInfoError> {
        Ok(self.take(1)?[0])
    }
    fn u32(&mut self) -> Result<u32, AppInfoError> {
        Ok(u32::from_le_bytes(self.take(4)?.try_into().expect("4 bytes")))
    }
    fn u64(&mut self) -> Result<u64, AppInfoError> {
        Ok(u64::from_le_bytes(self.take(8)?.try_into().expect("8 bytes")))
    }
    fn cstr(&mut self) -> Result<String, AppInfoError> {
        let rest = &self.buf[self.pos..];
        let len = rest.iter().position(|&b| b == 0).ok_or(AppInfoError::Corrupt(self.pos))?;
        let s = String::from_utf8_lossy(&rest[..len]).into_owned();
        self.pos += len + 1;
        Ok(s)
    }
}

/// Parse a binary KeyValues map body (until the end marker or end of input).
pub fn parse_kv(buf: &[u8], strings: Option<&[String]>) -> Result<Kv, AppInfoError> {
    let mut r = Reader { buf, pos: 0 };
    parse_map(&mut r, strings, 0)
}

fn parse_map(r: &mut Reader<'_>, strings: Option<&[String]>, depth: usize) -> Result<Kv, AppInfoError> {
    if depth > 64 {
        return Err(AppInfoError::Corrupt(r.pos));
    }
    let mut entries = Vec::new();
    while r.pos < r.buf.len() {
        let ty = r.u8()?;
        if ty == 0x08 || ty == 0x0B {
            break;
        }
        let key = match strings {
            Some(table) => {
                let i = r.u32()? as usize;
                table.get(i).cloned().ok_or(AppInfoError::Corrupt(r.pos))?
            }
            None => r.cstr()?,
        };
        let value = match ty {
            0x00 => parse_map(r, strings, depth + 1)?,
            0x01 => Kv::Str(r.cstr()?),
            0x02 | 0x04 | 0x06 => Kv::Int(i64::from(r.u32()? as i32)),
            0x03 => Kv::Float(f32::from_le_bytes(r.take(4)?.try_into().expect("4 bytes"))),
            0x07 => Kv::Int(r.u64()? as i64),
            0x0A => Kv::Int(r.u64()? as i64),
            // 0x05 (wide string) does not occur in appinfo; anything else is corruption.
            _ => return Err(AppInfoError::Corrupt(r.pos)),
        };
        entries.push((key, value));
    }
    Ok(Kv::Map(entries))
}

/// Parse a whole appinfo.vdf into per-app summaries. Apps whose KeyValues fail to
/// parse are skipped (logged) rather than failing the whole file.
pub fn parse(buf: &[u8]) -> Result<HashMap<u32, AppInfo>, AppInfoError> {
    let mut r = Reader { buf, pos: 0 };
    let magic = r.u32()?;
    let _universe = r.u32()?;
    let (header_len, strings) = match magic {
        MAGIC_V29 => {
            let offset = r.u64()? as usize;
            let mut t = Reader { buf, pos: offset };
            let count = t.u32()? as usize;
            let mut strings = Vec::with_capacity(count.min(1 << 20));
            for _ in 0..count {
                strings.push(t.cstr()?);
            }
            (60, Some(strings))
        }
        MAGIC_V28 => (60, None),
        MAGIC_V27 => (40, None),
        other => return Err(AppInfoError::UnsupportedVersion(other)),
    };

    let mut apps = HashMap::new();
    loop {
        let appid = r.u32()?;
        if appid == 0 {
            break;
        }
        let size = r.u32()? as usize;
        let body = r.take(size)?;
        let Some(kv_bytes) = body.get(header_len..) else {
            return Err(AppInfoError::Corrupt(r.pos));
        };
        match parse_kv(kv_bytes, strings.as_deref()) {
            Ok(kv) => {
                apps.insert(appid, AppInfo::from_kv(appid, &kv));
            }
            Err(e) => tracing::warn!("skipping unreadable appinfo entry {appid}: {e}"),
        }
    }
    Ok(apps)
}

pub fn load(path: &Path) -> Result<HashMap<u32, AppInfo>, AppInfoError> {
    parse(&std::fs::read(path)?)
}

/// Load the local Steam client's appinfo cache off the async threads.
/// `Ok(None)` when there is no Steam install.
pub async fn load_local() -> Result<Option<HashMap<u32, AppInfo>>, String> {
    tokio::task::spawn_blocking(|| {
        let Some(root) = crate::steam::acf::steam_root() else {
            return Ok(None);
        };
        let path = root.join("appcache/appinfo.vdf");
        if !path.exists() {
            return Ok(None);
        }
        load(&path).map(Some).map_err(|e| e.to_string())
    })
    .await
    .map_err(|e| e.to_string())?
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// Minimal v29 writer for tests.
    pub struct Writer {
        strings: Vec<String>,
        body: Vec<u8>,
    }

    pub enum W<'a> {
        Map(&'a str, Vec<W<'a>>),
        Str(&'a str, &'a str),
        Int(&'a str, u32),
    }

    impl Writer {
        pub fn new() -> Self {
            Self { strings: Vec::new(), body: Vec::new() }
        }

        fn key(&mut self, out: &mut Vec<u8>, k: &str) {
            let i = self.strings.iter().position(|s| s == k).unwrap_or_else(|| {
                self.strings.push(k.to_string());
                self.strings.len() - 1
            });
            out.extend((i as u32).to_le_bytes());
        }

        fn kv(&mut self, out: &mut Vec<u8>, node: &W<'_>) {
            match node {
                W::Map(k, children) => {
                    out.push(0);
                    self.key(out, k);
                    for c in children {
                        self.kv(out, c);
                    }
                    out.push(8);
                }
                W::Str(k, v) => {
                    out.push(1);
                    self.key(out, k);
                    out.extend(v.as_bytes());
                    out.push(0);
                }
                W::Int(k, v) => {
                    out.push(2);
                    self.key(out, k);
                    out.extend(v.to_le_bytes());
                }
            }
        }

        pub fn app(&mut self, appid: u32, root: W<'_>) {
            let mut kv = Vec::new();
            self.kv(&mut kv, &root);
            kv.push(8);
            self.body.extend(appid.to_le_bytes());
            self.body.extend(((60 + kv.len()) as u32).to_le_bytes());
            self.body.extend([0u8; 60]);
            self.body.extend(kv);
        }

        pub fn finish(self) -> Vec<u8> {
            let mut out = Vec::new();
            out.extend(MAGIC_V29.to_le_bytes());
            out.extend(1u32.to_le_bytes());
            let table_offset = 16 + self.body.len() + 4;
            out.extend((table_offset as u64).to_le_bytes());
            out.extend(self.body);
            out.extend(0u32.to_le_bytes());
            out.extend((self.strings.len() as u32).to_le_bytes());
            for s in self.strings {
                out.extend(s.as_bytes());
                out.push(0);
            }
            out
        }
    }

    pub fn sample() -> Vec<u8> {
        use W::*;
        let mut w = Writer::new();
        w.app(
            1509960,
            Map(
                "appinfo",
                vec![
                    Map("common", vec![Str("name", "PICO PARK"), Str("type", "Game")]),
                    Map(
                        "config",
                        vec![
                            Str("installdir", "PICO PARK"),
                            Map(
                                "launch",
                                vec![
                                    Map(
                                        "0",
                                        vec![
                                            Str("executable", "PICO PARK.exe"),
                                            Str("type", "default"),
                                            Map("config", vec![Str("oslist", "windows")]),
                                        ],
                                    ),
                                    Map(
                                        "1",
                                        vec![
                                            Str("executable", "beta.exe"),
                                            Map("config", vec![Str("oslist", "windows"), Str("betakey", "beta")]),
                                        ],
                                    ),
                                ],
                            ),
                        ],
                    ),
                    Map(
                        "depots",
                        vec![
                            Map("1509961", vec![Map("config", vec![Str("oslist", "windows")])]),
                            Map("228988", vec![Str("depotfromapp", "228980")]),
                            Map("branches", vec![Map("public", vec![Str("buildid", "20412345")])]),
                        ],
                    ),
                ],
            ),
        );
        w.app(
            413150,
            Map(
                "appinfo",
                vec![
                    Map("common", vec![Str("name", "Stardew Valley"), Str("type", "game")]),
                    Map(
                        "config",
                        vec![
                            Str("installdir", "Stardew Valley"),
                            Map(
                                "launch",
                                vec![
                                    Map(
                                        "0",
                                        vec![
                                            Str("executable", "Stardew Valley.exe"),
                                            Map("config", vec![Str("oslist", "windows")]),
                                        ],
                                    ),
                                    Map(
                                        "1",
                                        vec![
                                            Str("executable", "StardewValley"),
                                            Str("arguments", "--no-intro"),
                                            Str("workingdir", "."),
                                            Map("config", vec![Str("oslist", "linux")]),
                                        ],
                                    ),
                                ],
                            ),
                        ],
                    ),
                    Map("depots", vec![Map("branches", vec![Map("public", vec![Int("buildid", 99)])])]),
                ],
            ),
        );
        w.finish()
    }

    #[test]
    fn parses_v29() {
        let apps = parse(&sample()).unwrap();
        assert_eq!(apps.len(), 2);
        let pico = &apps[&1509960];
        assert_eq!(pico.name, "PICO PARK");
        assert!(pico.is_game());
        assert_eq!(pico.installdir.as_deref(), Some("PICO PARK"));
        assert_eq!(pico.buildid, Some(20412345));
        assert_eq!(pico.depots.iter().find(|d| d.depot == 228988).unwrap().from_app, Some(228980));
        assert_eq!(pico.launch_for(TargetOs::Windows).unwrap().executable, "PICO PARK.exe");
        assert_eq!(pico.launch_for(TargetOs::Linux), None, "never pick an .exe for Linux");

        let sdv = &apps[&413150];
        assert_eq!(sdv.buildid, Some(99), "buildid may be stored as an int");
        let linux = sdv.launch_for(TargetOs::Linux).unwrap();
        assert_eq!((linux.executable.as_str(), linux.arguments.as_str()), ("StardewValley", "--no-intro"));
        assert_eq!(sdv.launch_for(TargetOs::Windows).unwrap().executable, "Stardew Valley.exe");
    }

    #[test]
    fn rejects_garbage() {
        assert!(matches!(parse(b"\x00\x00\x00\x00\x01\x00\x00\x00"), Err(AppInfoError::UnsupportedVersion(0))));
        let mut truncated = sample();
        truncated.truncate(40);
        assert!(parse(&truncated).is_err());
    }

    /// Reads the real local cache when present: cargo test -- --ignored appinfo_real
    #[test]
    #[ignore]
    fn appinfo_real() {
        let path = std::env::var("KETTLE_APPINFO").unwrap_or_else(|_| {
            format!("{}/.local/share/Steam/appcache/appinfo.vdf", std::env::var("HOME").unwrap())
        });
        let apps = load(Path::new(&path)).unwrap();
        let games = apps.values().filter(|a| a.is_game()).count();
        let with_launch = apps.values().filter(|a| a.is_game() && !a.launch.is_empty()).count();
        eprintln!("{} apps, {games} games, {with_launch} games with launch entries", apps.len());
        for id in [1509960u32, 413150, 427520] {
            if let Some(a) = apps.get(&id) {
                eprintln!(
                    "{id} {:?} dir={:?} build={:?} win={:?} linux={:?}",
                    a.name,
                    a.installdir,
                    a.buildid,
                    a.launch_for(TargetOs::Windows).map(|l| &l.executable),
                    a.launch_for(TargetOs::Linux).map(|l| (&l.executable, &l.arguments))
                );
            }
        }
        assert!(games > 0);
    }
}
