//! Playing games and per-game launch settings; importing games Steam installed.

use std::collections::HashMap;
use std::fmt;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use iced::widget::{button, column, container, pick_list, progress_bar, row, text, text_input, toggler};
use iced::{Alignment, Element, Font, Length, Subscription, Task};
use kettle_core::launch::ge_proton::{self, InstallEvent, Release};
use kettle_core::launch::proton::ProtonInstall;
use kettle_core::launch::detect::SteamNeeds;
use kettle_core::launch::{self, GameLaunch, LaunchMode, LaunchOptions, Via, detect, steamworks};
use kettle_core::steam::acf::{self, AppManifest, SteamState};
use kettle_core::steam::appinfo::AppInfo;
use kettle_core::steam::library::{InstalledGame, LibraryFolder, TargetOs, unix_now};

use crate::widgets::{self, ERROR, MUTED};
use crate::{App, Message};

/// How long to wait for a Steam-launched game's processes to appear.
const STEAM_START_TIMEOUT: Duration = Duration::from_secs(180);
/// A game started without Steam that quits sooner than this probably needs Steam.
const PROBE_QUICK_EXIT: Duration = Duration::from_secs(12);
/// Running this long without Steam counts as "works without Steam".
const PROBE_OK_AFTER: Duration = Duration::from_secs(20);
/// After a quick exit, wait this long for the game to come back through Steam on its
/// own (games that relaunch themselves via Steam) before kettle asks Steam.
const FALLBACK_GRACE: Duration = Duration::from_secs(8);

#[derive(Debug, Clone)]
pub enum Msg {
    Play(u32),
    SteamworksChecked { appid: u32, needs: SteamNeeds, then_play: bool },
    /// Start once without Steam and report whether the game needs it.
    TestDirect(u32),
    /// Grace period after a quick exit has passed; launch through Steam if needed.
    FallbackToSteam(u32),
    GlobalMode(ModeChoice),
    /// A directly started game's launcher process ended.
    Exited(u32, Result<Option<i32>, String>),
    /// A Steam launch was handed to the client.
    HandedToSteam(u32, Result<(), String>),
    /// Periodic check: are processes with `SteamAppId=<appid>` alive?
    Watch { appid: u32, alive: bool, shaders: bool, setup: u64 },
    Stop(u32),
    Mode(u32, ModeChoice),
    Proton(u32, ProtonChoice),
    DefaultProton(ProtonChoice),
    InstallGe,
    CancelGe,
    NativeDirect(u32, bool),
    OptionsInput(String),
    SaveOptions(u32),
    FindExecutables(u32),
    Executables(u32, Vec<PathBuf>),
    ChooseExecutable(u32, Option<String>),
    OpenPrefix(u32),
    AskResetPrefix(bool),
    ResetPrefix(u32),
    PrefixReset(u32, Result<(), String>),
    OpenLog(u32),
}

pub struct Running {
    pub via: Via,
    started_at: Instant,
    /// When the game's own processes were first seen (play time counts from here).
    seen_at: Option<Instant>,
    started_unix: u64,
    /// Bytes umu has downloaded for its runtime (first direct launch only).
    pub setup_bytes: u64,
    /// kettle started the Steam client for this game; shut it down afterwards.
    started_steam: bool,
    seen: bool,
    misses: u8,
    /// Steam is compiling the game's shaders (before the first launch).
    pub shaders: bool,
    /// Checking whether the game runs without Steam.
    probe: Option<Probe>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Probe {
    /// Automatic mode's first try: fall back to Steam on a quick exit.
    Auto,
    /// The "Test without Steam" button: only report.
    Manual,
}

/// Why a game starts the way it does (shown under the Play button).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Why {
    Chosen,
    NoSteamApi,
    SteamDrm,
    /// Never tried yet: starts without Steam, switching over if needed.
    Trying,
    Learned,
}

impl Running {
    fn new(via: Via, started_steam: bool) -> Self {
        Running {
            via,
            started_at: Instant::now(),
            seen_at: None,
            started_unix: unix_now(),
            setup_bytes: 0,
            started_steam,
            seen: false,
            misses: 0,
            shaders: false,
            probe: None,
        }
    }
}

/// GE-Proton: the latest release and a running install.
#[derive(Default)]
pub struct GeState {
    pub latest: Option<Release>,
    pub install: Option<GeInstall>,
    /// Games to launch once GE-Proton is installed.
    pub launch_after: Vec<u32>,
    pub error: Option<String>,
    seq: u64,
}

pub struct GeInstall {
    pub release: Release,
    pub last: Option<InstallEvent>,
    seq: u64,
}

impl GeInstall {
    /// Label and overall fraction (download is 90% of the work).
    pub fn status(&self) -> (String, f32) {
        match &self.last {
            None => (format!("{} · starting…", self.release.tag), 0.0),
            Some(InstallEvent::Downloading { done, total }) => {
                let f = *done as f32 / (*total).max(1) as f32;
                (
                    format!("{} · {} / {}", self.release.tag, widgets::fmt_bytes(*done), widgets::fmt_bytes(*total)),
                    f * 0.9,
                )
            }
            Some(InstallEvent::Verifying) => (format!("{} · verifying…", self.release.tag), 0.9),
            Some(InstallEvent::Extracting { fraction }) => (format!("{} · unpacking…", self.release.tag), 0.9 + fraction * 0.1),
            Some(InstallEvent::Done(_)) | Some(InstallEvent::Failed(_)) => (self.release.tag.clone(), 1.0),
        }
    }
}

/// Per-game settings form (for the selected game).
#[derive(Default)]
pub struct Form {
    appid: Option<u32>,
    options_input: String,
    options_error: Option<String>,
    candidates: Option<Vec<PathBuf>>,
    confirm_reset: bool,
    saved: bool,
}

/// A launch-mode choice; `mode: None` = the global default (per game).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModeChoice {
    pub mode: Option<LaunchMode>,
    label: String,
}

pub fn mode_name(m: LaunchMode) -> &'static str {
    match m {
        LaunchMode::Auto => "Automatic",
        LaunchMode::Direct => "kettle, without Steam",
        LaunchMode::Steam => "Through Steam",
    }
}

impl ModeChoice {
    fn of(m: LaunchMode) -> Self {
        ModeChoice { mode: Some(m), label: mode_name(m).into() }
    }
}

impl fmt::Display for ModeChoice {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.label)
    }
}

const MODES: [LaunchMode; 3] = [LaunchMode::Steam, LaunchMode::Auto, LaunchMode::Direct];

/// `None` = the global default.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProtonChoice {
    pub label: String,
    pub value: Option<String>,
}

impl fmt::Display for ProtonChoice {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.label)
    }
}

pub fn proton_label(value: &str) -> String {
    if value == launch::DEFAULT_PROTON {
        "GE-Proton (latest)".into()
    } else {
        std::path::Path::new(value)
            .file_name()
            .map_or_else(|| value.to_string(), |n| n.to_string_lossy().into_owned())
    }
}

impl App {
    /// What "follow Steam" means: Steam's default Proton, or GE-Proton without one.
    pub fn steam_default_proton(&self) -> String {
        self.steam
            .default_proton
            .as_ref()
            .map_or_else(|| launch::DEFAULT_PROTON.to_string(), |p| p.path.display().to_string())
    }

    /// The global default `PROTONPATH` (the user's choice or Steam's).
    pub fn global_proton(&self) -> String {
        self.settings.default_proton.clone().unwrap_or_else(|| self.steam_default_proton())
    }

    pub fn proton_for(&self, appid: u32) -> String {
        self.settings.proton_for(appid, &self.steam_default_proton())
    }

    /// Proton options. `with_default`: first entry is "the global default" (per game).
    /// Otherwise the first entry is "same as Steam" (for the global setting).
    pub fn proton_choices(&self, with_default: bool) -> Vec<ProtonChoice> {
        let mut out = Vec::new();
        if with_default {
            out.push(ProtonChoice { label: format!("Default · {}", proton_label(&self.global_proton())), value: None });
        } else {
            let label = match &self.steam.default_proton {
                Some(p) => format!("Same as Steam · {}", p.name),
                None => "Same as Steam · none installed, uses GE-Proton".into(),
            };
            out.push(ProtonChoice { label, value: None });
        }
        out.push(ProtonChoice { label: proton_label(launch::DEFAULT_PROTON), value: Some(launch::DEFAULT_PROTON.into()) });
        out.extend(self.steam.protons.iter().map(|p| ProtonChoice {
            label: p.name.clone(),
            value: Some(p.path.display().to_string()),
        }));
        out
    }

    fn appinfo(&self, appid: u32) -> Option<&AppInfo> {
        self.appinfo.as_ref()?.get(&appid)
    }

    fn is_steam_library(&self, dir: &std::path::Path) -> Option<PathBuf> {
        let lib = LibraryFolder::containing(dir)?;
        let root = std::fs::canonicalize(&lib.root).unwrap_or(lib.root);
        self.steam.libraries.contains(&root).then_some(root)
    }

    // ---- Steam import & manifests ---------------------------------------------

    pub fn steam_scanned(&mut self, state: SteamState) -> Task<Message> {
        self.steam = state;
        self.merge_steam_installs();
        self.request_visible()
    }

    pub fn appinfo_loaded(&mut self, result: Result<Option<HashMap<u32, AppInfo>>, String>) -> Task<Message> {
        match result {
            Ok(Some(apps)) => {
                tracing::info!("loaded appinfo for {} apps", apps.len());
                self.appinfo = Some(Arc::new(apps));
                self.merge_steam_installs();
            }
            Ok(None) => tracing::info!("no local Steam install; launch info comes from the executable picker"),
            Err(e) => tracing::warn!("could not read appinfo.vdf: {e}"),
        }
        Task::none()
    }

    /// Show games the official client installed as installed in kettle.
    fn merge_steam_installs(&mut self) {
        if self.steam.root.is_none() {
            return;
        }
        let mut changed = false;
        let present: Vec<u32> = self.steam.apps.iter().map(|a| a.appid).collect();
        let before = self.installed.games.len();
        self.installed.games.retain(|id, g| !g.from_steam || present.contains(id));
        changed |= before != self.installed.games.len();

        for app in &self.steam.apps {
            if !app.fully_installed || self.installed.games.get(&app.appid).is_some_and(|g| !g.from_steam) {
                continue;
            }
            let info = self.appinfo.as_ref().and_then(|a| a.get(&app.appid));
            let is_game = match info {
                Some(i) => i.is_game(),
                None => {
                    let n = app.name.to_lowercase();
                    !(n.starts_with("proton") || n.starts_with("steam linux runtime") || n.starts_with("steamworks"))
                }
            };
            if !is_game || app.appid == kettle_core::backends::STEAMWORKS_REDIST_APP {
                continue;
            }
            let os = steam_install_os(&app.depots, info);
            let game = InstalledGame {
                appid: app.appid,
                name: app.name.clone(),
                os,
                dir: app.dir.clone(),
                complete: true,
                depots: app.depots.clone(),
                updated_at: None,
                disk_bytes: Some(app.size_on_disk),
                from_steam: true,
            };
            if self.installed.games.get(&app.appid) != Some(&game) {
                self.installed.games.insert(app.appid, game);
                changed = true;
            }
        }
        if changed {
            self.save_installed();
        }
    }

    /// After a successful download into a Steam library, write the app manifest so
    /// the official client sees the game.
    pub fn write_manifest(&mut self, appid: u32, depots: &[(u32, u64)]) {
        // Also for games Steam installed: after a kettle update the files match the
        // new manifests, and Steam's old record would make it download them again.
        let Some(g) = self.installed.games.get(&appid) else { return };
        let Some(library) = self.is_steam_library(&g.dir) else { return };
        let info = self.appinfo(appid);
        let buildid = info.and_then(|i| i.buildid).unwrap_or_else(|| {
            tracing::warn!(appid, "no build ID in appinfo; Steam may want to update this game");
            0
        });
        let sizes: HashMap<u32, u64> = depots.iter().copied().collect();
        let manifest = AppManifest {
            appid,
            name: g.name.clone(),
            installdir: g.dir.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default(),
            buildid,
            size_on_disk: sizes.values().sum(),
            last_owner: self.settings.steam_id,
            depots: g.depots.iter().map(|d| (d.depot, d.manifest, sizes.get(&d.depot).copied().unwrap_or(0))).collect(),
            shared_depots: info
                .map(|i| {
                    i.depots
                        .iter()
                        .filter_map(|d| Some((d.depot, d.from_app?)))
                        .filter(|(_, app)| *app == kettle_core::backends::STEAMWORKS_REDIST_APP)
                        .collect()
                })
                .unwrap_or_default(),
            last_updated: unix_now(),
        };
        match manifest.write(&library) {
            Ok(path) => tracing::info!(appid, "wrote {}", path.display()),
            Err(e) => self.notice = Some(format!("Could not write Steam's app manifest: {e}")),
        }
    }

    pub fn remove_manifest(&self, appid: u32, dir: &std::path::Path) {
        if let Some(library) = self.is_steam_library(dir)
            && let Err(e) = acf::remove_app_manifest(&library, appid)
        {
            tracing::warn!(appid, "could not remove app manifest: {e}");
        }
    }

    // ---- GE-Proton -------------------------------------------------------------------

    pub fn compat_dir(&self) -> PathBuf {
        let root = self.steam.root.clone().unwrap_or_else(|| {
            directories::BaseDirs::new().map_or_else(|| PathBuf::from("."), |d| d.data_dir().join("Steam"))
        });
        root.join("compatibilitytools.d")
    }

    /// Installed GE-Proton builds, newest first.
    pub fn ge_installed(&self) -> Vec<(String, PathBuf)> {
        ge_proton::installed(&self.compat_dir())
    }

    /// `PROTONPATH` for a setting value; `None` when GE-Proton must be installed first.
    fn resolve_proton(&self, value: &str) -> Option<String> {
        if value == launch::DEFAULT_PROTON {
            self.ge_installed().first().map(|(_, p)| p.display().to_string())
        } else {
            Some(value.to_string())
        }
    }

    pub fn check_ge_release(&self) -> Task<Message> {
        let (http, cache) = (self.http.clone(), self.json_cache.clone());
        Task::perform(async move { ge_proton::latest_release(&http, Some(&cache)).await }, Message::GeRelease)
    }

    pub fn ge_release(&mut self, r: Result<Release, String>) -> Task<Message> {
        match r {
            Ok(rel) => {
                self.ge.latest = Some(rel);
                if !self.ge.launch_after.is_empty() && self.ge.install.is_none() {
                    return self.start_ge_install();
                }
            }
            Err(e) => {
                tracing::warn!("GE-Proton release check failed: {e}");
                if !self.ge.launch_after.is_empty() {
                    for appid in std::mem::take(&mut self.ge.launch_after) {
                        self.job_errors.insert(appid, format!("Couldn't look up GE-Proton: {e}"));
                    }
                }
            }
        }
        Task::none()
    }

    /// Install the latest GE-Proton (looks it up first if needed).
    pub fn start_ge_install(&mut self) -> Task<Message> {
        if self.ge.install.is_some() {
            return Task::none();
        }
        self.ge.error = None;
        let Some(release) = self.ge.latest.clone() else {
            return self.check_ge_release();
        };
        self.ge.seq += 1;
        self.ge.install = Some(GeInstall { release, last: None, seq: self.ge.seq });
        Task::none()
    }

    pub fn cancel_ge_install(&mut self) {
        self.ge.install = None;
        self.ge.launch_after.clear();
    }

    pub fn subscription_ge(&self) -> Subscription<Message> {
        let Some(inst) = &self.ge.install else { return Subscription::none() };
        let data = (inst.release.clone(), self.compat_dir(), self.paths.cache_dir.join("ge-proton"), inst.seq);
        Subscription::run_with(data, |(release, compat, scratch, _)| {
            ge_proton::install(kettle_core::http::client(), release.clone(), compat.clone(), scratch.clone())
        })
        .map(Message::GeEvent)
    }

    pub fn ge_event(&mut self, e: InstallEvent) -> Task<Message> {
        let Some(inst) = &mut self.ge.install else { return Task::none() };
        match e {
            InstallEvent::Done(path) => {
                tracing::info!("installed {}", path.display());
                let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
                self.ge.install = None;
                if !self.steam.protons.iter().any(|p| p.path == path) {
                    self.steam.protons.push(ProtonInstall { name, path });
                    self.steam.protons.sort_by(|a, b| a.name.cmp(&b.name));
                }
                let games = std::mem::take(&mut self.ge.launch_after);
                return Task::batch(games.into_iter().map(|appid| self.play(appid)));
            }
            InstallEvent::Failed(err) => {
                tracing::warn!("GE-Proton install failed: {err}");
                self.ge.install = None;
                for appid in std::mem::take(&mut self.ge.launch_after) {
                    self.job_errors.insert(appid, format!("GE-Proton install failed: {err}"));
                }
                self.ge.error = Some(err);
            }
            other => inst.last = Some(other),
        }
        Task::none()
    }

    // ---- launching ----------------------------------------------------------------

    pub fn subscription_running(&self) -> Subscription<Message> {
        let cache_home = self.paths.cache_dir.parent().map(PathBuf::from).unwrap_or_default();
        Subscription::batch(self.running.iter().map(|(&appid, r)| {
            let watch_setup = r.via != Via::Steam;
            Subscription::run_with((appid, watch_setup, cache_home.clone()), |(appid, watch_setup, cache_home)| {
                let (appid, watch_setup, cache_home) = (*appid, *watch_setup, cache_home.clone());
                iced::futures::stream::unfold(true, move |first| {
                    let cache_home = cache_home.clone();
                    async move {
                        if !first {
                            tokio_sleep(Duration::from_secs(2)).await;
                        }
                        let (alive, shaders, setup) = blocking(move || {
                            let alive = !steamworks::game_pids(appid).is_empty();
                            let shaders = !alive && !watch_setup && steamworks::shaders_compiling(appid);
                            let setup = if watch_setup && !alive { ge_proton::umu_download_bytes(&cache_home) } else { 0 };
                            (alive, shaders, setup)
                        })
                        .await
                        .unwrap_or((false, false, 0));
                        Some((Message::Game(Msg::Watch { appid, alive, shaders, setup }), false))
                    }
                })
            })
        }))
    }

    /// Record a finished session in the play history.
    fn session_ended(&mut self, appid: u32, r: &Running) {
        if let Some(seen) = r.seen_at {
            self.playtime.record(appid, r.started_unix, seen.elapsed().as_secs(), r.via == Via::Steam);
            self.save_playtime();
        }
    }

    pub fn update_game(&mut self, msg: Msg) -> Task<Message> {
        let g = |m: Msg| Message::Game(m);
        match msg {
            Msg::Play(appid) => return self.play(appid),
            Msg::SteamworksChecked { appid, needs, then_play } => {
                self.steamworks.insert(appid, needs);
                if then_play {
                    return self.play(appid);
                }
            }
            Msg::TestDirect(appid) => return self.play_with(appid, Some(LaunchMode::Direct), Some(Probe::Manual)),
            Msg::FallbackToSteam(appid) => {
                let Some(r) = self.running.get(&appid) else { return Task::none() };
                if r.seen {
                    // The game already came back through Steam by itself.
                    return Task::none();
                }
                self.running.remove(&appid);
                return self.play_with(appid, Some(LaunchMode::Steam), None);
            }
            Msg::GlobalMode(choice) => {
                if let Some(m) = choice.mode {
                    self.settings.default_mode = m;
                    self.save_settings();
                }
            }
            Msg::Exited(appid, result) => {
                if let Some(r) = self.running.remove(&appid) {
                    // Runtime setup can take long; count from when the game appeared.
                    let ran_for = r.seen_at.map_or(r.started_at.elapsed(), |s| s.elapsed());
                    if let Some(probe) = r.probe
                        && ran_for < PROBE_QUICK_EXIT
                    {
                        self.session_ended(appid, &r);
                        return self.probe_failed(appid, probe);
                    }
                    let quick = r.started_at.elapsed() < Duration::from_secs(10);
                    match result {
                        Ok(Some(0)) | Ok(None) => {}
                        Ok(Some(code)) if quick => {
                            self.job_errors.insert(appid, format!("The game exited right away (code {code}). Check the log."));
                        }
                        Ok(Some(_)) => {}
                        Err(e) => {
                            self.job_errors.insert(appid, e);
                        }
                    }
                    self.session_ended(appid, &r);
                }
            }
            Msg::HandedToSteam(appid, result) => {
                if let Err(e) = result {
                    self.running.remove(&appid);
                    self.job_errors.insert(appid, e);
                }
            }
            Msg::Watch { appid, alive, shaders, setup } => {
                let Some(r) = self.running.get_mut(&appid) else { return Task::none() };
                r.shaders = shaders;
                r.setup_bytes = setup;
                if (shaders || setup > 0) && !r.seen {
                    // Shader compilation / runtime download can take a while; the timeout starts after.
                    r.started_at = Instant::now();
                }
                let mut first_seen = false;
                if alive {
                    first_seen = r.seen_at.is_none();
                    r.seen = true;
                    r.seen_at.get_or_insert_with(Instant::now);
                    r.misses = 0;
                } else if r.seen {
                    r.misses += 1;
                } else if r.via == Via::Steam && r.started_at.elapsed() > STEAM_START_TIMEOUT {
                    r.misses = u8::MAX;
                    self.job_errors.insert(appid, "Steam didn't start the game. Is it installed in Steam's library?".into());
                }
                let ended = r.via == Via::Steam && r.misses >= 2;
                let probe_ok = r.probe.is_some() && r.seen_at.is_some_and(|t| t.elapsed() > PROBE_OK_AFTER);
                if probe_ok {
                    r.probe = None;
                }
                if first_seen {
                    self.playtime.started(appid, unix_now());
                    self.save_playtime();
                }
                if probe_ok {
                    self.settings.auto_learned.insert(appid, LaunchMode::Direct);
                    self.save_settings();
                    self.notice = Some(format!(
                        "{} runs without Steam. Automatic will keep starting it directly.",
                        self.game_display_name(appid)
                    ));
                }
                if ended {
                    let r = self.running.remove(&appid).expect("present");
                    self.session_ended(appid, &r);
                    let steam_games_left = self.running.values().any(|o| o.via == Via::Steam);
                    if r.started_steam && !steam_games_left {
                        tracing::info!("game ended; shutting down the Steam client kettle started");
                        steamworks::shutdown_steam();
                    }
                }
            }
            Msg::Stop(appid) => {
                if self.ge.launch_after.contains(&appid) {
                    self.ge.launch_after.retain(|&a| a != appid);
                    return Task::none();
                }
                // Still waiting for Steam: just stop waiting.
                if self.running.get(&appid).is_some_and(|r| r.via == Via::Steam && !r.seen) {
                    self.running.remove(&appid);
                    return Task::none();
                }
                // Both umu and Steam tag every game process with SteamAppId.
                steamworks::terminate(&steamworks::game_pids(appid));
            }
            Msg::Mode(appid, choice) => self.edit_game(appid, |s| s.mode = choice.mode),
            Msg::Proton(appid, choice) => self.edit_game(appid, |s| s.proton = choice.value),
            Msg::DefaultProton(choice) => {
                self.settings.default_proton = choice.value;
                self.save_settings();
            }
            Msg::InstallGe => return self.start_ge_install(),
            Msg::CancelGe => self.cancel_ge_install(),
            Msg::NativeDirect(appid, v) => self.edit_game(appid, |s| s.native_direct = v),
            Msg::OptionsInput(v) => {
                self.game_form.options_error = LaunchOptions::parse(&v).err().map(|e| e.to_string());
                self.game_form.options_input = v;
            }
            Msg::SaveOptions(appid) => {
                if self.game_form.options_error.is_none() {
                    let v = self.game_form.options_input.trim().to_string();
                    self.edit_game(appid, |s| s.launch_options = v);
                    self.game_form.saved = true;
                }
            }
            Msg::FindExecutables(appid) => {
                let Some(game) = self.installed.games.get(&appid) else { return Task::none() };
                let (dir, os) = (game.dir.clone(), game.os);
                return Task::perform(
                    async move { blocking(move || detect::executable_candidates(&dir, os)).await.unwrap_or_default() },
                    move |c| g(Msg::Executables(appid, c)),
                );
            }
            Msg::Executables(appid, c) => {
                if self.game_form.appid == Some(appid) {
                    self.game_form.candidates = Some(c);
                }
            }
            Msg::ChooseExecutable(appid, exe) => {
                self.game_form.candidates = None;
                self.edit_game(appid, |s| s.executable = exe);
            }
            Msg::OpenPrefix(appid) => {
                let dir = self.paths.prefix_dir(appid);
                let _ = std::fs::create_dir_all(&dir);
                xdg_open(&dir.display().to_string());
            }
            Msg::AskResetPrefix(v) => self.game_form.confirm_reset = v,
            Msg::ResetPrefix(appid) => {
                self.game_form.confirm_reset = false;
                if self.running.contains_key(&appid) {
                    return Task::none();
                }
                let dir = self.paths.prefix_dir(appid);
                return Task::perform(
                    async move {
                        match tokio_remove_dir(&dir).await {
                            Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e.to_string()),
                            _ => Ok(()),
                        }
                    },
                    move |r| g(Msg::PrefixReset(appid, r)),
                );
            }
            Msg::PrefixReset(appid, r) => match r {
                Ok(()) => self.notice = Some("Prefix reset. It is recreated on the next launch.".into()),
                Err(e) => {
                    self.job_errors.insert(appid, format!("Could not reset the prefix: {e}"));
                }
            },
            Msg::OpenLog(appid) => {
                let log = self.paths.game_log(appid);
                if log.exists() {
                    xdg_open(&log.display().to_string());
                } else {
                    self.notice = Some("No log yet: kettle hasn't started this game itself.".into());
                }
            }
        }
        Task::none()
    }

    fn edit_game(&mut self, appid: u32, f: impl FnOnce(&mut kettle_core::config::GameSettings)) {
        let mut s = self.settings.game(appid);
        f(&mut s);
        self.settings.set_game(appid, s);
        self.save_settings();
    }

    /// Prepare the per-game form when a game is selected.
    pub fn select_game(&mut self, appid: u32) -> Task<Message> {
        if self.game_form.appid != Some(appid) {
            self.game_form = Form {
                appid: Some(appid),
                options_input: self.settings.game(appid).launch_options,
                ..Form::default()
            };
        }
        let header = self.fetch_header(appid).unwrap_or_else(Task::none);
        Task::batch([header, self.check_steamworks(appid, false)])
    }

    fn check_steamworks(&mut self, appid: u32, then_play: bool) -> Task<Message> {
        let Some(game) = self.installed.games.get(&appid).filter(|g| g.complete) else { return Task::none() };
        if self.steamworks.contains_key(&appid) && !then_play {
            return Task::none();
        }
        let dir = game.dir.clone();
        // SteamStub only exists for Windows executables.
        let exe = (game.os == TargetOs::Windows)
            .then(|| self.launch_executable(appid, game.os))
            .flatten()
            .map(|e| dir.join(e.replace('\\', "/")));
        Task::perform(
            async move {
                blocking(move || SteamNeeds {
                    steam_api: detect::uses_steamworks(&dir),
                    drm: exe.is_some_and(|e| detect::has_steamstub(&e)),
                })
                .await
                .unwrap_or_default()
            },
            move |needs| Message::Game(Msg::SteamworksChecked { appid, needs, then_play }),
        )
    }

    /// Executable (relative to the install folder) kettle would start.
    fn launch_executable(&self, appid: u32, os: TargetOs) -> Option<String> {
        self.settings
            .game(appid)
            .executable
            .or_else(|| self.appinfo(appid).and_then(|i| i.launch_for(os)).map(|l| l.executable.clone()))
    }

    /// The launch mode that will actually be used, and why. `None` until the install
    /// has been inspected.
    pub fn effective_mode(&self, appid: u32) -> Option<(LaunchMode, Why)> {
        match self.settings.mode_for(appid) {
            LaunchMode::Auto => {
                if let Some(&m) = self.settings.auto_learned.get(&appid) {
                    return Some((m, Why::Learned));
                }
                let needs = self.steamworks.get(&appid)?;
                Some(if !needs.steam_api {
                    (LaunchMode::Direct, Why::NoSteamApi)
                } else if needs.drm {
                    (LaunchMode::Steam, Why::SteamDrm)
                } else {
                    (LaunchMode::Direct, Why::Trying)
                })
            }
            m => Some((m, Why::Chosen)),
        }
    }

    fn game_display_name(&self, appid: u32) -> String {
        self.installed.games.get(&appid).map_or_else(|| format!("App {appid}"), |g| g.name.clone())
    }

    /// A start without Steam ended right away.
    fn probe_failed(&mut self, appid: u32, probe: Probe) -> Task<Message> {
        let name = self.game_display_name(appid);
        self.settings.auto_learned.insert(appid, LaunchMode::Steam);
        self.save_settings();
        match probe {
            Probe::Manual => {
                self.notice = Some(format!(
                    "{name} closed right away without Steam, so it probably needs Steam. Automatic will use Steam for it."
                ));
                Task::none()
            }
            Probe::Auto => {
                self.notice = Some(format!(
                    "{name} needs Steam. Starting it through Steam; Automatic will use Steam for it from now on."
                ));
                // Some games relaunch themselves through Steam when they exit: wait a
                // moment so kettle doesn't start a second copy.
                let started_steam = !steamworks::steam_running();
                self.running.insert(appid, Running::new(Via::Steam, started_steam));
                Task::perform(tokio_sleep(FALLBACK_GRACE), move |_| Message::Game(Msg::FallbackToSteam(appid)))
            }
        }
    }

    pub fn play(&mut self, appid: u32) -> Task<Message> {
        self.play_with(appid, None, None)
    }

    /// Start a game. `force` overrides the launch mode; `probe` checks whether it runs
    /// without Steam.
    fn play_with(&mut self, appid: u32, force: Option<LaunchMode>, mut probe: Option<Probe>) -> Task<Message> {
        if self.running.contains_key(&appid) || self.is_busy(appid) || self.ge.launch_after.contains(&appid) {
            return Task::none();
        }
        let Some(game) = self.installed.games.get(&appid).filter(|g| g.complete).cloned() else {
            return Task::none();
        };
        self.job_errors.remove(&appid);
        let mode = match force {
            Some(m) => m,
            None => {
                let Some((mode, why)) = self.effective_mode(appid) else {
                    return self.check_steamworks(appid, true);
                };
                if why == Why::Trying {
                    probe = Some(Probe::Auto);
                    if !self.settings.auto_warned {
                        self.settings.auto_warned = true;
                        self.save_settings();
                        self.notice = Some(
                            "Automatic is trying this game without Steam first. If it needs Steam it will close, and \
                             kettle starts it through Steam instead. A game that reopens itself through Steam can \
                             briefly launch twice. kettle waits a few seconds to avoid that."
                                .into(),
                        );
                    }
                }
                mode
            }
        };
        let gs = self.settings.game(appid);
        let options = match LaunchOptions::parse(&gs.launch_options) {
            Ok(o) => o,
            Err(e) => {
                self.job_errors.insert(appid, e.to_string());
                return Task::none();
            }
        };
        let log = self.paths.game_log(appid);

        if mode == LaunchMode::Steam {
            if !game.from_steam && self.is_steam_library(&game.dir).is_none() {
                self.job_errors.insert(
                    appid,
                    "Steam can't see this install (it is outside Steam's library). Set the launch mode to kettle, \
                     or reinstall it into Steam's library."
                        .into(),
                );
                return Task::none();
            }
            let started_steam = !steamworks::steam_running();
            let spec = launch::via_steam(appid, &options);
            self.running.insert(appid, Running::new(Via::Steam, started_steam));
            return Task::perform(
                async move {
                    let mut child = spec.spawn(&log).map_err(|e| e.to_string())?;
                    // `steam` either forwards to the running client and exits, or *is* the
                    // client: reap it in the background either way.
                    tokio_spawn(async move {
                        let _ = child.wait().await;
                    });
                    Ok(())
                },
                move |r| Message::Game(Msg::HandedToSteam(appid, r)),
            );
        }

        let proton = match game.os {
            TargetOs::Windows => match self.resolve_proton(&self.proton_for(appid)) {
                Some(p) => Some(p),
                None if force.is_some() => {
                    self.job_errors.insert(appid, "Install GE-Proton first (Settings → Proton), then test again.".into());
                    return self.start_ge_install();
                }
                None => {
                    // First Windows game: install GE-Proton, then launch.
                    self.ge.launch_after.push(appid);
                    return self.start_ge_install();
                }
            },
            TargetOs::Linux => None,
        };

        let (exe, args, workdir) = match gs.executable.clone() {
            Some(exe) => (exe, String::new(), None),
            None => match self.appinfo(appid).and_then(|i| i.launch_for(game.os)) {
                Some(l) => (l.executable.clone(), l.arguments.clone(), l.workingdir.clone()),
                None => {
                    self.job_errors.insert(appid, "kettle doesn't know which file starts this game. Pick it below.".into());
                    self.library_open_launch_settings();
                    return self.update_game(Msg::FindExecutables(appid));
                }
            },
        };
        let prefix = self.paths.prefix_dir(appid);
        let gl = GameLaunch {
            appid,
            dir: &game.dir,
            executable: &exe,
            arguments: &args,
            workingdir: workdir.as_deref(),
            options: &options,
        };
        let spec = match (game.os, proton) {
            (TargetOs::Windows, Some(p)) => gl.proton(&p, &prefix),
            _ => gl.native(launch::is_nixos() && !gs.native_direct, &prefix),
        };
        let spec = match spec {
            Ok(s) => s,
            Err(e) => {
                self.job_errors.insert(appid, e.to_string());
                return Task::none();
            }
        };
        let mut r = Running::new(spec.via, false);
        r.probe = probe;
        if spec.via == Via::Native {
            r.seen = true;
            r.seen_at = Some(Instant::now());
            self.playtime.started(appid, unix_now());
            self.save_playtime();
        }
        self.running.insert(appid, r);
        Task::perform(
            async move {
                let mut child = spec.spawn(&log).map_err(|e| e.to_string())?;
                let status = child.wait().await.map_err(|e| e.to_string())?;
                Ok(status.code())
            },
            move |r| Message::Game(Msg::Exited(appid, r)),
        )
    }

    // ---- view -------------------------------------------------------------------------

    /// Big Play/Stop button plus how the game will start.
    pub fn view_play(&self, appid: u32) -> Element<'_, Message> {
        let g = |m: Msg| Message::Game(m);
        let Some(game) = self.installed.games.get(&appid).filter(|g| g.complete) else {
            return column![].into();
        };
        let running = self.running.get(&appid);
        let waiting_ge = self.ge.launch_after.contains(&appid);
        let (label, color) = match running {
            _ if waiting_ge => ("Installing GE-Proton…".to_string(), widgets::BUSY),
            Some(r) if r.shaders => ("Compiling shaders…".to_string(), widgets::BUSY),
            Some(r) if r.setup_bytes > 0 && !r.seen => {
                (format!("Setting up runtime · {}", widgets::fmt_bytes(r.setup_bytes)), widgets::BUSY)
            }
            Some(r) if r.via == Via::Steam && !r.seen => ("Starting Steam…".to_string(), widgets::BUSY),
            Some(r) if !r.seen => ("Starting…".to_string(), widgets::BUSY),
            Some(_) => ("Stop".to_string(), widgets::STOP),
            None => ("Play".to_string(), widgets::PLAY),
        };
        let msg = if running.is_some() || waiting_ge { g(Msg::Stop(appid)) } else { g(Msg::Play(appid)) };
        let bold = Font { weight: iced::font::Weight::Bold, ..Font::DEFAULT };
        let play = button(text(label).size(17).font(bold).width(Length::Fill).center())
            .padding([11, 16])
            .width(Length::Fill)
            .style(widgets::solid(color))
            .on_press_maybe((!self.is_busy(appid)).then_some(msg));

        let proton_line = |app: &Self| {
            let v = app.proton_for(appid);
            if v == launch::DEFAULT_PROTON {
                match app.ge_installed().first() {
                    Some((name, _)) => name.clone(),
                    None => "GE-Proton (installed on first launch, ~600 MB)".into(),
                }
            } else {
                proton_label(&v)
            }
        };
        let how = match self.effective_mode(appid) {
            None => "Checking how this game starts…".to_string(),
            Some((LaunchMode::Steam, why)) => match why {
                Why::SteamDrm => "Through Steam · Automatic: the game uses Steam DRM".into(),
                Why::Learned => "Through Steam · Automatic: it needed Steam last time".into(),
                _ => "Starts through the Steam client".into(),
            },
            Some((_, why)) => {
                let base = match game.os {
                    TargetOs::Windows => format!("Without Steam · {}", proton_line(self)),
                    TargetOs::Linux if launch::is_nixos() && !self.settings.game(appid).native_direct => {
                        "Without Steam · native, in the Steam Linux Runtime".into()
                    }
                    TargetOs::Linux => "Without Steam · native".into(),
                };
                match why {
                    Why::NoSteamApi => format!("{base}\nAutomatic: the game doesn't use Steam"),
                    Why::Trying => format!("{base}\nAutomatic: first try; switches to Steam if the game needs it"),
                    Why::Learned => format!("{base}\nAutomatic: it ran fine without Steam before"),
                    _ => base,
                }
            }
        };
        let how = match running {
            Some(r) if r.shaders => "Steam is processing Vulkan shaders before the first launch. \
                                     You can skip this in Steam's window; the game then stutters a bit at first."
                .to_string(),
            Some(r) if r.setup_bytes > 0 && !r.seen => {
                "umu is downloading the Steam Linux Runtime (first launch only).".to_string()
            }
            Some(r) if r.via == Via::Steam && !r.seen => "Waiting for Steam to start the game. Click to stop waiting.".to_string(),
            Some(r) if r.probe == Some(Probe::Manual) => "Testing without Steam: kettle reports the result in about 20 seconds.".to_string(),
            _ => how,
        };
        let mut col = column![play].spacing(6);
        if waiting_ge && let Some(inst) = &self.ge.install {
            let (l, f) = inst.status();
            col = col.push(progress_bar(0.0..=1.0, f).girth(4).style(widgets::progress));
            col = col.push(text(l).size(11).color(MUTED));
        }
        col.push(text(how).size(12).color(MUTED)).into()
    }

    /// Launch settings for an installed game.
    pub fn view_game_settings(&self, appid: u32) -> Element<'_, Message> {
        let g = |m: Msg| Message::Game(m);
        let Some(game) = self.installed.games.get(&appid).filter(|g| g.complete) else {
            return column![].into();
        };
        let gs = self.settings.game(appid);
        let small = |t: String| text(t).size(11).color(MUTED);
        let field = |t: &'static str| text(t).size(12).color(widgets::TEXT);
        let btn = |t: &'static str| button(text(t).size(12)).padding([5, 10]).style(widgets::ghost);

        let mut modes = vec![ModeChoice {
            mode: None,
            label: format!("Default · {}", mode_name(self.settings.default_mode)),
        }];
        modes.extend(MODES.map(ModeChoice::of));
        let selected = modes.iter().find(|c| c.mode == gs.mode).cloned();
        let mut col = column![
            field("Start with"),
            pick_list(modes, selected, move |m| g(Msg::Mode(appid, m))).text_size(13).width(Length::Fill),
        ]
        .spacing(6);
        let needs = self.steamworks.get(&appid).copied().unwrap_or_default();
        if needs.steam_api && !self.running.contains_key(&appid) {
            let hint = if needs.drm {
                "This game uses Steam DRM; it can't start without Steam."
            } else {
                "Uses Steam features. Many such games still run without Steam (no achievements)."
            };
            col = col.push(
                row![
                    text(hint).size(11).color(MUTED).width(Length::Fill),
                    button(text("Test without Steam").size(12))
                        .padding([5, 10])
                        .style(widgets::ghost)
                        .on_press_maybe((!needs.drm).then_some(g(Msg::TestDirect(appid)))),
                ]
                .spacing(8)
                .align_y(Alignment::Center),
            );
        }

        if game.os == TargetOs::Windows {
            let choices = self.proton_choices(true);
            let selected = choices.iter().find(|c| c.value == gs.proton).cloned();
            col = col.push(space_v(4.0)).push(field("Proton"));
            col = col.push(
                pick_list(choices, selected, move |c| g(Msg::Proton(appid, c))).text_size(13).width(Length::Fill),
            );
            if self.effective_mode(appid).is_some_and(|(m, _)| m == LaunchMode::Steam) {
                col = col.push(small("Games started through Steam use the Proton chosen in Steam.".into()));
            }
        } else if launch::is_nixos() {
            col = col.push(
                toggler(gs.native_direct)
                    .label("Run directly (outside the Steam Linux Runtime)")
                    .text_size(12)
                    .on_toggle(move |v| g(Msg::NativeDirect(appid, v))),
            );
        }

        col = col.push(space_v(4.0)).push(field("Launch options"));
        let changed = self.game_form.options_input.trim() != gs.launch_options;
        col = col.push(
            row![
                text_input("PROTON_USE_WINED3D=1 %command% -dx11", &self.game_form.options_input)
                    .on_input(|v| Message::Game(Msg::OptionsInput(v)))
                    .on_submit(g(Msg::SaveOptions(appid)))
                    .size(13)
                    .padding([6, 8])
                    .style(widgets::input),
                button(text("Save").size(12))
                    .padding([6, 10])
                    .style(widgets::solid(widgets::ACCENT))
                    .on_press_maybe((changed && self.game_form.options_error.is_none()).then_some(g(Msg::SaveOptions(appid)))),
            ]
            .spacing(6),
        );
        match &self.game_form.options_error {
            Some(e) => col = col.push(text(e).size(11).color(ERROR)),
            None if self.game_form.saved && !changed => col = col.push(text("Saved.").size(11).color(widgets::OK)),
            None => col = col.push(small("Paste fixes from ProtonDB. Variables before %command% are environment.".into())),
        }

        // Executable
        let exe_label = match (&gs.executable, self.appinfo(appid).and_then(|i| i.launch_for(game.os))) {
            (Some(e), _) => format!("{e} (chosen by you)"),
            (None, Some(l)) => format!("{} (from Steam)", l.executable.replace('\\', "/")),
            (None, None) => "unknown, pick one".into(),
        };
        col = col.push(space_v(4.0)).push(field("Executable"));
        col = col.push(
            row![
                text(exe_label).size(12).color(MUTED).width(Length::Fill),
                btn("Change…").on_press(g(Msg::FindExecutables(appid))),
            ]
            .spacing(6)
            .align_y(Alignment::Center),
        );
        if let Some(cands) = self.game_form.candidates.as_ref().filter(|_| self.game_form.appid == Some(appid)) {
            let mut list = column![].spacing(2);
            if gs.executable.is_some() {
                list = list.push(
                    button(text("Use Steam's default").size(12))
                        .style(widgets::link)
                        .on_press(g(Msg::ChooseExecutable(appid, None))),
                );
            }
            if cands.is_empty() {
                list = list.push(small("No executables found in the install folder.".into()));
            }
            for c in cands {
                let rel = c.display().to_string();
                list = list.push(
                    button(text(rel.clone()).size(12))
                        .style(widgets::link)
                        .width(Length::Fill)
                        .on_press(g(Msg::ChooseExecutable(appid, Some(rel)))),
                );
            }
            col = col.push(container(list).padding(6).width(Length::Fill).style(widgets::boxed));
        }

        // Prefix & log
        let mut tools = row![btn("Open log").on_press(g(Msg::OpenLog(appid)))].spacing(6);
        if game.os == TargetOs::Windows {
            tools = tools.push(btn("Open prefix").on_press(g(Msg::OpenPrefix(appid))));
            tools = tools.push(
                button(text("Reset prefix").size(12))
                    .padding([5, 10])
                    .style(widgets::ghost_danger)
                    .on_press(g(Msg::AskResetPrefix(true))),
            );
        }
        col = col.push(space_v(4.0)).push(tools);
        if self.game_form.confirm_reset {
            col = col.push(
                container(
                    column![
                        text("Delete this game's Wine prefix? Saves may live there.").size(12),
                        row![
                            button(text("Reset").size(12)).style(widgets::solid(widgets::STOP)).on_press(g(Msg::ResetPrefix(appid))),
                            btn("Keep").on_press(g(Msg::AskResetPrefix(false))),
                        ]
                        .spacing(6),
                    ]
                    .spacing(6),
                )
                .padding(10)
                .style(widgets::boxed),
            );
        }
        col.into()
    }

    /// The global "start games with" choice, for the Settings tab.
    pub fn view_launch_defaults(&self) -> Element<'_, Message> {
        let choices: Vec<ModeChoice> = MODES.map(ModeChoice::of).to_vec();
        let selected = ModeChoice::of(self.settings.default_mode);
        let explain = match self.settings.default_mode {
            LaunchMode::Steam => "Every game starts through the Steam client, like in Steam. Most compatible; Steam stays running while you play.",
            LaunchMode::Auto => "Games start without Steam unless they use Steam DRM. A game that closes right away is started through Steam instead, and kettle remembers that.",
            LaunchMode::Direct => "kettle starts every game itself. No Steam running, but games that need Steam won't start.",
        };
        column![
            row![
                text("Start games with").size(14).width(Length::Fill),
                pick_list(choices, Some(selected), |c| Message::Game(Msg::GlobalMode(c)))
                    .text_size(13)
                    .width(Length::Fixed(260.0)),
            ]
            .align_y(Alignment::Center),
            text(explain).size(12).color(MUTED),
            text("Each game can override this under Launch settings.").size(11).color(widgets::FAINT),
        ]
        .spacing(8)
        .into()
    }

    /// GE-Proton status and the default Proton, for the Settings tab.
    pub fn view_proton_settings(&self) -> Element<'_, Message> {
        let g = |m: Msg| Message::Game(m);
        let installed = self.ge_installed();
        let mut col = column![].spacing(8);

        let choices = self.proton_choices(false);
        let selected = choices.iter().find(|c| c.value == self.settings.default_proton).cloned();
        col = col.push(
            row![
                text("Default for Windows games").size(14).width(Length::Fill),
                pick_list(choices, selected, move |c| g(Msg::DefaultProton(c))).text_size(13).width(Length::Fixed(260.0)),
            ]
            .align_y(Alignment::Center),
        );

        let status: Element<'_, Message> = if let Some(inst) = &self.ge.install {
            let (l, f) = inst.status();
            column![
                row![
                    text(format!("Installing {l}")).size(13).width(Length::Fill),
                    button(text("Cancel").size(12)).style(widgets::ghost).padding([4, 10]).on_press(g(Msg::CancelGe)),
                ]
                .align_y(Alignment::Center),
                progress_bar(0.0..=1.0, f).girth(6).style(widgets::progress),
            ]
            .spacing(6)
            .into()
        } else {
            let newest = installed.first().map(|(n, _)| n.as_str());
            let latest = self.ge.latest.as_ref();
            let (line, action): (String, Option<&str>) = match (newest, latest) {
                (None, Some(l)) => (format!("Not installed. Latest is {} ({}).", l.tag, widgets::fmt_bytes(l.size)), Some("Install")),
                (None, None) => ("Not installed.".into(), Some("Install")),
                (Some(n), Some(l)) if ge_proton::version_key(&l.tag) > ge_proton::version_key(n) => {
                    (format!("{n} installed. {} is available.", l.tag), Some("Update"))
                }
                (Some(n), _) => (format!("{n} installed (latest)."), None),
            };
            let mut r = row![text(line).size(13).color(MUTED).width(Length::Fill)].align_y(Alignment::Center);
            if let Some(a) = action {
                r = r.push(button(text(a).size(12)).padding([5, 12]).style(widgets::solid(widgets::ACCENT)).on_press(g(Msg::InstallGe)));
            }
            r.into()
        };
        col = col.push(row![text("GE-Proton").size(14).width(Length::Fixed(110.0)), status].align_y(Alignment::Center));
        if let Some(e) = &self.ge.error {
            col = col.push(text(format!("Last install failed: {e}")).size(12).color(ERROR));
        }
        col = col.push(
            text(format!("Installed to {}", self.compat_dir().display())).size(11).color(widgets::FAINT),
        );
        col.into()
    }
}

fn space_v<'a>(h: f32) -> Element<'a, Message> {
    iced::widget::space().height(h).into()
}

/// Which build Steam installed: from the installed depots' OS lists in appinfo.
fn steam_install_os(depots: &[kettle_core::steam::library::DepotManifest], info: Option<&AppInfo>) -> TargetOs {
    let Some(info) = info else { return TargetOs::Windows };
    let oses: Vec<&String> = depots
        .iter()
        .filter_map(|d| info.depots.iter().find(|i| i.depot == d.depot))
        .flat_map(|i| i.oslist.iter())
        .collect();
    if oses.iter().any(|o| *o == "windows") {
        TargetOs::Windows
    } else if oses.iter().any(|o| *o == "linux") || info.launch_for(TargetOs::Windows).is_none() {
        TargetOs::Linux
    } else {
        TargetOs::Windows
    }
}

fn xdg_open(target: &str) {
    if let Ok(mut child) = std::process::Command::new("xdg-open").arg(target).spawn() {
        std::thread::spawn(move || child.wait());
    }
}

// Small async helpers (iced runs tasks on tokio).
async fn blocking<T: Send + 'static>(f: impl FnOnce() -> T + Send + 'static) -> Option<T> {
    tokio::task::spawn_blocking(f).await.ok()
}

async fn tokio_sleep(d: Duration) {
    tokio::time::sleep(d).await;
}

fn tokio_spawn(f: impl std::future::Future<Output = ()> + Send + 'static) {
    tokio::spawn(f);
}

async fn tokio_remove_dir(dir: &std::path::Path) -> std::io::Result<()> {
    tokio::fs::remove_dir_all(dir).await
}
