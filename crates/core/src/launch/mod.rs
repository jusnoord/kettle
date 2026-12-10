//! Launching games.
//!
//! - Native Linux builds: in the Steam Linux Runtime via `umu-run` with
//!   `UMU_NO_PROTON=1` (needed on NixOS, where game binaries can't find their
//!   libraries), or executed directly.
//! - Windows builds: `umu-run` with the chosen Proton and a per-game prefix.
//! - Games that need the Steam client: `steam -silent -applaunch <appid>`; Steam is
//!   shut down again afterwards if kettle started it.

pub mod detect;
pub mod ge_proton;
pub mod options;
pub mod proton;
pub mod steamworks;

use std::path::{Path, PathBuf};
use std::process::Stdio;

use serde::{Deserialize, Serialize};

pub use self::options::LaunchOptions;

/// Default `PROTONPATH`: umu downloads and updates the latest GE-Proton.
pub const DEFAULT_PROTON: &str = "GE-Proton";

/// How a game is started: a global default plus an optional per-game choice.
/// `Auto` starts games without Steam unless they're SteamStub-wrapped, and falls
/// back to Steam (remembering it) when a game quits right away.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum LaunchMode {
    Auto,
    /// kettle starts the game (Proton or native) itself.
    Direct,
    /// Through the official client.
    #[default]
    Steam,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Via {
    /// Native binary executed directly.
    Native,
    /// Native binary inside the Steam Linux Runtime (umu, no Proton).
    Runtime,
    Proton,
    Steam,
}

/// A fully resolved command line.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LaunchSpec {
    pub via: Via,
    pub program: String,
    pub args: Vec<String>,
    pub env: Vec<(String, String)>,
    pub cwd: PathBuf,
}

/// What to run for one game.
#[derive(Debug, Clone)]
pub struct GameLaunch<'a> {
    pub appid: u32,
    pub dir: &'a Path,
    /// Relative to `dir`, as in appinfo (may use backslashes).
    pub executable: &'a str,
    /// Base arguments from appinfo (or the user's override).
    pub arguments: &'a str,
    pub workingdir: Option<&'a str>,
    pub options: &'a LaunchOptions,
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum LaunchError {
    #[error("{0}")]
    Options(#[from] options::OptionsError),
    #[error("executable not found: {0}")]
    MissingExecutable(PathBuf),
    #[error("could not start {0}: {1}")]
    Spawn(String, String),
}

fn normalize(rel: &str) -> PathBuf {
    PathBuf::from(rel.replace('\\', "/").trim_start_matches("./"))
}

impl GameLaunch<'_> {
    pub fn exe_path(&self) -> PathBuf {
        self.dir.join(normalize(self.executable))
    }

    fn cwd(&self) -> PathBuf {
        match self.workingdir.filter(|w| !w.trim().is_empty()) {
            Some(w) => self.dir.join(normalize(w)),
            None => self.exe_path().parent().map_or_else(|| self.dir.to_path_buf(), Path::to_path_buf),
        }
    }

    fn game_args(&self) -> Result<Vec<String>, LaunchError> {
        let mut args = options::split_words(self.arguments)?;
        args.extend(self.options.args.iter().cloned());
        Ok(args)
    }

    /// `[wrapper…] program args…` as one spec.
    fn wrap(&self, via: Via, program: String, mut args: Vec<String>, env: Vec<(String, String)>) -> LaunchSpec {
        let mut env = env;
        // User variables last so they can override ours.
        env.extend(self.options.env.iter().cloned());
        let (program, args) = match self.options.wrapper.split_first() {
            Some((w, rest)) => {
                let mut all: Vec<String> = rest.to_vec();
                all.push(program);
                all.append(&mut args);
                (w.clone(), all)
            }
            None => (program, args),
        };
        LaunchSpec { via, program, args, env, cwd: self.cwd() }
    }

    fn ids(&self) -> Vec<(String, String)> {
        let id = self.appid.to_string();
        vec![("SteamAppId".into(), id.clone()), ("SteamGameId".into(), id)]
    }

    /// Native Linux build. `container`: run inside the Steam Linux Runtime via umu.
    pub fn native(&self, container: bool, prefix: &Path) -> Result<LaunchSpec, LaunchError> {
        let exe = self.exe_path();
        let mut args = self.game_args()?;
        if !container {
            return Ok(self.wrap(Via::Native, exe.display().to_string(), args, self.ids()));
        }
        let mut env = vec![
            ("UMU_NO_PROTON".into(), "1".into()),
            ("GAMEID".into(), format!("umu-{}", self.appid)),
            ("WINEPREFIX".into(), prefix.display().to_string()),
        ];
        env.extend(self.ids());
        let mut all = vec![exe.display().to_string()];
        all.append(&mut args);
        Ok(self.wrap(Via::Runtime, "umu-run".into(), all, env))
    }

    /// Windows build through umu + Proton. `proton` is a path or an umu codename.
    pub fn proton(&self, proton: &str, prefix: &Path) -> Result<LaunchSpec, LaunchError> {
        let mut all = vec![self.exe_path().display().to_string()];
        all.extend(self.game_args()?);
        let env = vec![
            ("GAMEID".into(), format!("umu-{}", self.appid)),
            ("WINEPREFIX".into(), prefix.display().to_string()),
            ("PROTONPATH".into(), proton.to_string()),
        ];
        Ok(self.wrap(Via::Proton, "umu-run".into(), all, env))
    }
}

/// Through the official client. Only extra arguments can be passed this way; Steam
/// applies its own per-game launch options and compatibility tool.
pub fn via_steam(appid: u32, options: &LaunchOptions) -> LaunchSpec {
    let mut args = vec!["-silent".to_string(), "-applaunch".to_string(), appid.to_string()];
    args.extend(options.args.iter().cloned());
    LaunchSpec { via: Via::Steam, program: "steam".into(), args, env: Vec::new(), cwd: std::env::temp_dir() }
}

impl LaunchSpec {
    /// Start the command in its own process group, with output appended to `log`.
    pub fn spawn(&self, log: &Path) -> Result<tokio::process::Child, LaunchError> {
        if matches!(self.via, Via::Native | Via::Runtime | Via::Proton) {
            // The program itself for direct runs; umu-run's first argument otherwise.
            let exe = if self.via == Via::Native && self.args.is_empty() {
                PathBuf::from(&self.program)
            } else {
                self.args
                    .iter()
                    .chain(std::iter::once(&self.program))
                    .map(PathBuf::from)
                    .find(|p| p.is_absolute())
                    .unwrap_or_default()
            };
            if exe.is_absolute() && !exe.exists() {
                return Err(LaunchError::MissingExecutable(exe));
            }
        }
        let spawn_err = |e: std::io::Error| LaunchError::Spawn(self.program.clone(), e.to_string());
        if let Some(dir) = log.parent() {
            std::fs::create_dir_all(dir).map_err(spawn_err)?;
        }
        let out = std::fs::OpenOptions::new().create(true).append(true).open(log).map_err(spawn_err)?;
        let err = out.try_clone().map_err(spawn_err)?;
        let mut cmd = tokio::process::Command::new(&self.program);
        cmd.args(&self.args)
            .envs(self.env.iter().map(|(k, v)| (k, v)))
            .current_dir(&self.cwd)
            .stdin(Stdio::null())
            .stdout(out)
            .stderr(err)
            .process_group(0);
        tracing::info!(via = ?self.via, program = %self.program, "launching");
        cmd.spawn().map_err(spawn_err)
    }
}

/// `true` on NixOS, where native game binaries need a runtime container.
pub fn is_nixos() -> bool {
    Path::new("/etc/NIXOS").exists()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn game<'a>(options: &'a LaunchOptions) -> GameLaunch<'a> {
        GameLaunch {
            appid: 427520,
            dir: Path::new("/lib/steamapps/common/Factorio"),
            executable: "bin\\x64\\factorio.exe",
            arguments: "--fullscreen \"two words\"",
            workingdir: None,
            options,
        }
    }

    #[test]
    fn proton_command() {
        let o = LaunchOptions::parse("DXVK_HUD=1 gamemoderun %command% -dx11").unwrap();
        let s = game(&o).proton("GE-Proton", Path::new("/pfx/427520")).unwrap();
        assert_eq!(s.via, Via::Proton);
        assert_eq!(s.program, "gamemoderun");
        assert_eq!(
            s.args,
            ["umu-run", "/lib/steamapps/common/Factorio/bin/x64/factorio.exe", "--fullscreen", "two words", "-dx11"]
        );
        assert!(s.env.contains(&("GAMEID".into(), "umu-427520".into())));
        assert!(s.env.contains(&("PROTONPATH".into(), "GE-Proton".into())));
        assert_eq!(s.env.last(), Some(&("DXVK_HUD".into(), "1".into())), "user env comes last");
        assert_eq!(s.cwd, PathBuf::from("/lib/steamapps/common/Factorio/bin/x64"));
    }

    #[test]
    fn native_commands() {
        let o = LaunchOptions::default();
        let mut g = game(&o);
        g.executable = "./bin/x64/factorio";
        g.arguments = "";
        g.workingdir = Some("bin");
        let direct = g.native(false, Path::new("/pfx")).unwrap();
        assert_eq!((direct.via, direct.program.as_str()), (Via::Native, "/lib/steamapps/common/Factorio/bin/x64/factorio"));
        assert_eq!(direct.cwd, PathBuf::from("/lib/steamapps/common/Factorio/bin"));
        let rt = g.native(true, Path::new("/pfx")).unwrap();
        assert_eq!(rt.program, "umu-run");
        assert_eq!(rt.args, ["/lib/steamapps/common/Factorio/bin/x64/factorio"]);
        assert!(rt.env.contains(&("UMU_NO_PROTON".into(), "1".into())));
    }

    #[test]
    fn steam_command() {
        let o = LaunchOptions::parse("FOO=1 %command% -novid").unwrap();
        let s = via_steam(381210, &o);
        assert_eq!((s.program.as_str(), s.args.as_slice()), ("steam", &["-silent", "-applaunch", "381210", "-novid"].map(String::from)[..]));
    }

    #[test]
    fn missing_executable_is_reported() {
        let o = LaunchOptions::default();
        let s = game(&o).proton("GE-Proton", Path::new("/pfx")).unwrap();
        let log = std::env::temp_dir().join(format!("kettle-launch-{}.log", std::process::id()));
        assert!(matches!(s.spawn(&log), Err(LaunchError::MissingExecutable(_))));
    }
}
