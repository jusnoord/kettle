//! kettle GUI: library (owned + installed games), store search, login, settings.

mod game;
mod library;
mod login;
mod search;
mod settings;
mod storefront;
mod widgets;

use std::collections::{HashMap, HashSet, VecDeque};
use std::path::PathBuf;
use std::sync::Arc;

use iced::widget::{button, column, container, image, progress_bar, row, space, text, text_input};
use iced::{Alignment, Border, Element, Font, Length, Subscription, Task};
use kettle_core::backends::depotdownloader::DepotDownloader;
use kettle_core::backends::{Downloader, InstallPlan, Job, JobError, JobEvent, JobKind, PlanRequest, Progress};
use kettle_core::cache::{Art, DEFAULT_IMAGE_CACHE_CAP, ImageCache, JsonCache, Rgba};
use kettle_core::config::{self, Paths, Settings};
use kettle_core::http;
use kettle_core::launch::ge_proton;
use kettle_core::playtime::PlayDb;
use kettle_core::steam::acf::SteamState;
use kettle_core::steam::appinfo::AppInfo;
use kettle_core::steam::auth::{self, LoginEvent};
use kettle_core::steam::library::{InstalledDb, InstalledGame, LibraryFolder, TargetOs, free_space, unix_now};
use kettle_core::steam::protondb::{ProtonDbClient, Summary};
use kettle_core::steam::store::{AppDetails, StoreClient};
use kettle_core::steam::storefront::StorefrontClient;
use kettle_core::steam::webapi::{OwnedGame, WebApiClient};

fn main() -> iced::Result {
    // Vulkan only: wgpu otherwise also initializes OpenGL, which loads Mesa's GL
    // driver and LLVM (~40 MB) for nothing. Without Vulkan, iced falls back to its
    // software renderer.
    if std::env::var_os("WGPU_BACKEND").is_none() {
        // SAFETY: still single-threaded; nothing else reads the environment yet.
        unsafe { std::env::set_var("WGPU_BACKEND", "vulkan") };
    }
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env().unwrap_or_else(|_| "kettle=info,warn".into()),
        )
        .init();

    iced::application(App::new, App::update, App::view)
        .title("kettle")
        .theme(|_: &App| widgets::theme())
        .window_size((1150.0, 780.0))
        .subscription(App::subscription)
        .run()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tab {
    Library,
    /// Store home page and search results.
    Search,
    Wishlist,
    Settings,
    Login,
}

#[derive(Debug, Clone)]
pub enum Badge {
    Loading,
    Found(Summary),
    NoReports,
    Failed,
}

pub enum Cover {
    Loading,
    Ready(image::Handle),
    Missing,
}

/// The owned-games list from the Web API.
pub enum Owned {
    /// No API key or SteamID yet.
    NotConfigured,
    Loading,
    Loaded(Vec<OwnedGame>),
    Failed(String),
}

pub enum ApiKey {
    Loading,
    Missing,
    Present(String),
    Unavailable(String),
}

pub struct ActiveJob {
    pub job: Job,
    pub name: String,
    pub progress: Option<Progress>,
    /// Total download size from the plan, if known.
    pub download_bytes: Option<u64>,
    /// Distinguishes re-runs of the same job in the subscription identity.
    pub seq: u64,
}

pub struct QueuedJob {
    pub job: Job,
    pub name: String,
    pub download_bytes: Option<u64>,
}

/// Where a game will go and what it needs, before the download starts.
#[derive(Debug, Clone)]
pub struct Target {
    pub appid: u32,
    pub name: String,
    pub kind: JobKind,
    pub os: TargetOs,
    pub dir: PathBuf,
}

/// A planned fresh install waiting for the user to confirm the size.
pub struct PendingInstall {
    pub target: Target,
    pub plan: InstallPlan,
    pub free_bytes: Option<u64>,
}

#[derive(Debug, Clone)]
pub enum Message {
    Tab(Tab),
    Search(search::Msg),
    Library(library::Msg),
    Settings(settings::Msg),
    Login(login::Msg),
    LoginEvent(LoginEvent),
    ProtonDb(u32, Result<Option<Summary>, String>),
    CoverLoaded(u32, Result<Option<Rgba>, String>),
    HeaderLoaded(u32, Result<Option<Rgba>, String>),
    /// Search from the top bar.
    TopSearch,
    ApiKeyLoaded(Result<Option<String>, String>),
    RefreshOwned,
    OwnedLoaded { from_cache: bool, result: Result<Vec<OwnedGame>, String> },
    InstallResolved { appid: u32, name: String, details: Result<Option<AppDetails>, String> },
    Planned(Target, Result<(InstallPlan, Option<u64>), JobError>),
    ConfirmInstall(u32),
    DiscardInstall(u32),
    Job(JobEvent),
    Uninstalled(u32, Result<(), String>),
    Opened(Result<(), String>),
    Game(game::Msg),
    GeRelease(Result<ge_proton::Release, String>),
    GeEvent(ge_proton::InstallEvent),
    Store(storefront::Msg),
    SteamScanned(SteamState),
    AppInfoLoaded(Result<Option<HashMap<u32, AppInfo>>, String>),
}

pub struct App {
    pub paths: Paths,
    pub settings: Settings,
    pub cc: String,
    pub store: StoreClient,
    pub protondb: ProtonDbClient,
    pub webapi: WebApiClient,
    pub images: ImageCache,
    pub json_cache: JsonCache,
    pub tab: Tab,
    pub notice: Option<String>,

    pub search: search::State,
    pub badges: HashMap<u32, Badge>,

    pub api_key: ApiKey,
    pub owned: Owned,
    pub installed: InstalledDb,
    pub library: library::State,
    pub covers: HashMap<u32, Cover>,

    pub queue: VecDeque<QueuedJob>,
    pub active: Option<ActiveJob>,
    pub job_seq: u64,
    /// Requests waiting for store details (to pick Linux or Windows) or a depot plan.
    pub resolving: HashSet<u32>,
    pub pending: HashMap<u32, PendingInstall>,
    pub job_errors: HashMap<u32, String>,

    pub settings_form: settings::Form,
    pub login: login::State,

    /// The local Steam install (libraries, installed apps, Proton builds).
    pub steam: SteamState,
    /// Launch info from Steam's appinfo cache.
    pub appinfo: Option<Arc<HashMap<u32, AppInfo>>>,
    pub running: HashMap<u32, game::Running>,
    /// Whether an install ships the Steamworks API (cached per session).
    pub steamworks: HashMap<u32, kettle_core::launch::detect::SteamNeeds>,
    pub game_form: game::Form,
    pub playtime: PlayDb,
    /// Landscape header art (Continue playing strip, detail hero).
    pub headers: HashMap<u32, Cover>,
    pub ge: game::GeState,
    pub http: reqwest::Client,
    pub storefront: StorefrontClient,
    pub front: storefront::State,
}

impl App {
    fn new() -> (Self, Task<Message>) {
        let paths = Paths::from_xdg().unwrap_or_else(|| {
            let base = std::env::temp_dir().join("kettle");
            tracing::warn!("no home directory; using {}", base.display());
            Paths { config_dir: base.join("config"), cache_dir: base.join("cache"), data_dir: base.join("data") }
        });
        let settings = Settings::load(&paths.settings_file());
        let installed = InstalledDb::load(&paths.installed_db_file());
        let paths_playtime = paths.playtime_file();
        let http = http::client();
        let json_cache = JsonCache::new(paths.cache_dir.join("json"));
        let mut app = Self {
            store: StoreClient::new(http.clone(), Some(json_cache.clone())),
            storefront: StorefrontClient::new(http.clone(), Some(json_cache.clone())),
            front: storefront::State::default(),
            protondb: ProtonDbClient::new(http.clone(), Some(json_cache.clone())),
            webapi: WebApiClient::new(http.clone()),
            images: ImageCache::new(paths.cache_dir.join("images"), DEFAULT_IMAGE_CACHE_CAP, http.clone()),
            http,
            json_cache,
            cc: config::country_code(),
            settings_form: settings::Form::from_settings(&settings, &paths),
            paths,
            settings,
            tab: Tab::Library,
            notice: None,
            search: search::State::default(),
            badges: HashMap::new(),
            api_key: ApiKey::Loading,
            owned: Owned::NotConfigured,
            installed,
            library: library::State::default(),
            covers: HashMap::new(),
            queue: VecDeque::new(),
            active: None,
            job_seq: 0,
            resolving: HashSet::new(),
            pending: HashMap::new(),
            job_errors: HashMap::new(),
            login: login::State::default(),
            steam: SteamState::default(),
            appinfo: None,
            running: HashMap::new(),
            steamworks: HashMap::new(),
            game_form: game::Form::default(),
            playtime: PlayDb::load(&paths_playtime),
            headers: HashMap::new(),
            ge: game::GeState::default(),
        };

        // Games left "incomplete" by a crash or quit mid-download stay resumable.
        let load_key = Task::perform(
            async { auth::load_api_key().await.map_err(|e| e.to_string()) },
            Message::ApiKeyLoaded,
        );
        let scan = Task::perform(kettle_core::steam::acf::scan_steam(), Message::SteamScanned);
        let appinfo = Task::perform(kettle_core::steam::appinfo::load_local(), Message::AppInfoLoaded);
        let mut tasks = vec![load_key, scan, appinfo, app.request_visible(), app.check_ge_release()];

        // `kettle <terms>` starts on the search tab with that search.
        let query = std::env::args().skip(1).collect::<Vec<_>>().join(" ");
        if !query.trim().is_empty() {
            app.tab = Tab::Search;
            app.search.query = query;
            tasks.push(app.update(Message::Search(search::Msg::Submit)));
        }
        (app, Task::batch(tasks))
    }

    pub fn downloader(&self) -> DepotDownloader {
        DepotDownloader::new(self.settings.depotdownloader(), self.paths.cache_dir.join("depotdownloader"))
    }

    pub fn library_folder(&self) -> LibraryFolder {
        LibraryFolder::new(self.settings.library_dir(&self.paths))
    }

    pub fn save_settings(&mut self) {
        if let Err(e) = self.settings.save(&self.paths.settings_file()) {
            tracing::error!("saving settings failed: {e}");
            self.notice = Some(format!("Could not save settings: {e}"));
        }
    }

    pub fn save_installed(&mut self) {
        if let Err(e) = self.installed.save(&self.paths.installed_db_file()) {
            tracing::error!("saving installed-games database failed: {e}");
            self.notice = Some(format!("Could not save the installed-games list: {e}"));
        }
    }

    fn update(&mut self, message: Message) -> Task<Message> {
        match message {
            Message::Tab(tab) => {
                self.tab = tab;
                self.notice = None;
                if tab == Tab::Library {
                    return self.request_visible();
                }
                self.store_tab_opened(tab)
            }
            Message::Store(msg) => self.update_store(msg),
            Message::Search(msg) => self.update_search(msg),
            Message::Library(msg) => self.update_library(msg),
            Message::Settings(msg) => self.update_settings(msg),
            Message::Login(msg) => self.update_login(msg),
            Message::LoginEvent(event) => self.login_event(event),
            Message::ProtonDb(appid, result) => {
                let badge = match result {
                    Ok(Some(s)) => Badge::Found(s),
                    Ok(None) => Badge::NoReports,
                    Err(e) => {
                        tracing::warn!("ProtonDB lookup for {appid} failed: {e}");
                        Badge::Failed
                    }
                };
                self.badges.insert(appid, badge);
                Task::none()
            }
            Message::CoverLoaded(appid, result) => {
                let missing = matches!(result, Ok(None));
                let cover = match result {
                    Ok(Some(img)) => Cover::Ready(image::Handle::from_rgba(img.width, img.height, img.pixels)),
                    Ok(None) => Cover::Missing,
                    Err(e) => {
                        tracing::debug!("cover for {appid} failed: {e}");
                        Cover::Missing
                    }
                };
                if !self.covers.contains_key(&appid) {
                    return Task::none();
                }
                self.covers.insert(appid, cover);
                // Newer games only have art under hashed store paths.
                if missing { self.art_missing(appid, true) } else { Task::none() }
            }
            Message::ApiKeyLoaded(result) => {
                self.api_key = match result {
                    Ok(Some(k)) => ApiKey::Present(k),
                    Ok(None) => ApiKey::Missing,
                    Err(e) => {
                        tracing::warn!("keyring: {e}");
                        ApiKey::Unavailable(e)
                    }
                };
                self.load_owned(true)
            }
            Message::RefreshOwned => self.load_owned(false),
            Message::OwnedLoaded { from_cache, result } => {
                match result {
                    Ok(games) => {
                        if let Some(id) = self.settings.steam_id
                            && !from_cache
                        {
                            let cache = self.json_cache.clone();
                            let copy = games.clone();
                            // Keep a copy so the library shows instantly next start.
                            let save = Task::perform(
                                async move { cache.put("owned", &id.to_string(), &copy).await },
                                |_| Message::Opened(Ok(())),
                            );
                            self.owned = Owned::Loaded(games);
                            return Task::batch([save, self.request_visible()]);
                        }
                        self.owned = Owned::Loaded(games);
                    }
                    Err(e) => {
                        if from_cache {
                            return Task::none();
                        }
                        // Keep showing a cached list if we have one.
                        if !matches!(self.owned, Owned::Loaded(_)) {
                            self.owned = Owned::Failed(e);
                        } else {
                            self.notice = Some(format!("Could not refresh owned games: {e}"));
                        }
                    }
                }
                self.request_visible()
            }
            Message::InstallResolved { appid, name, details } => self.install_resolved(appid, name, details),
            Message::Planned(target, result) => self.planned(target, result),
            Message::ConfirmInstall(appid) => {
                let Some(p) = self.pending.remove(&appid) else {
                    return Task::none();
                };
                let t = p.target;
                self.installed.games.insert(
                    t.appid,
                    InstalledGame {
                        appid: t.appid,
                        name: t.name.clone(),
                        os: t.os,
                        dir: t.dir.clone(),
                        complete: false,
                        depots: Vec::new(),
                        updated_at: None,
                        disk_bytes: Some(p.plan.disk_bytes()),
                        from_steam: false,
                    },
                );
                self.save_installed();
                self.enqueue(t, &p.plan)
            }
            Message::DiscardInstall(appid) => {
                self.pending.remove(&appid);
                Task::none()
            }
            Message::Job(event) => self.job_event(event),
            Message::Uninstalled(appid, result) => {
                match result {
                    Ok(()) => {
                        if let Some(g) = self.installed.games.remove(&appid) {
                            self.remove_manifest(appid, &g.dir);
                        }
                        self.steamworks.remove(&appid);
                        self.save_installed();
                        self.job_errors.remove(&appid);
                    }
                    Err(e) => {
                        self.job_errors.insert(appid, format!("Uninstall failed: {e}"));
                    }
                }
                Task::none()
            }
            Message::Opened(result) => {
                if let Err(e) = result {
                    self.notice = Some(e);
                }
                Task::none()
            }
            Message::Game(msg) => self.update_game(msg),
            Message::GeRelease(r) => self.ge_release(r),
            Message::GeEvent(e) => self.ge_event(e),
            Message::HeaderLoaded(appid, result) => {
                let missing = matches!(result, Ok(None));
                let h = match result {
                    Ok(Some(img)) => Cover::Ready(image::Handle::from_rgba(img.width, img.height, img.pixels)),
                    _ => Cover::Missing,
                };
                self.headers.insert(appid, h);
                // Newer games only have art under hashed store paths.
                if missing { self.art_missing(appid, false) } else { Task::none() }
            }
            Message::TopSearch => {
                self.tab = Tab::Search;
                self.notice = None;
                let home = self.store_tab_opened(Tab::Search);
                Task::batch([home, self.update_search(search::Msg::Submit)])
            }
            Message::SteamScanned(state) => self.steam_scanned(state),
            Message::AppInfoLoaded(result) => self.appinfo_loaded(result),
        }
    }

    /// Fetch the owned-games list. With `cached_first`, show the last saved copy
    /// immediately and refresh in the background.
    fn load_owned(&mut self, cached_first: bool) -> Task<Message> {
        let (ApiKey::Present(key), Some(steam_id)) = (&self.api_key, self.settings.steam_id) else {
            self.owned = Owned::NotConfigured;
            return Task::none();
        };
        if !matches!(self.owned, Owned::Loaded(_)) {
            self.owned = Owned::Loading;
        }
        let (client, key) = (self.webapi.clone(), key.clone());
        let fetch = Task::perform(
            async move { client.owned_games(&key, steam_id).await.map_err(|e| e.to_string()) },
            |result| Message::OwnedLoaded { from_cache: false, result },
        );
        if !cached_first {
            return fetch;
        }
        let cache = self.json_cache.clone();
        let cached = Task::perform(
            async move {
                // Any age is fine for a first paint; the fetch below refreshes it.
                cache
                    .get::<Vec<OwnedGame>>("owned", &steam_id.to_string(), std::time::Duration::from_secs(u64::MAX / 4))
                    .await
                    .ok_or_else(|| "no cached list".to_string())
            },
            |result| Message::OwnedLoaded { from_cache: true, result },
        );
        Task::batch([cached, fetch])
    }

    pub fn fetch_badge(&mut self, appid: u32) -> Option<Task<Message>> {
        if !matches!(self.badges.get(&appid), None | Some(Badge::Failed)) {
            return None;
        }
        self.badges.insert(appid, Badge::Loading);
        let client = self.protondb.clone();
        Some(Task::perform(
            async move { client.summary(appid).await.map_err(|e| e.to_string()) },
            move |r| Message::ProtonDb(appid, r),
        ))
    }

    pub fn fetch_header(&mut self, appid: u32) -> Option<Task<Message>> {
        if self.headers.contains_key(&appid) {
            return None;
        }
        self.headers.insert(appid, Cover::Loading);
        let images = self.images.clone();
        Some(Task::perform(
            async move { images.art(appid, Art::Header, 460, 215).await.map_err(|e| e.to_string()) },
            move |r| Message::HeaderLoaded(appid, r),
        ))
    }

    pub fn save_playtime(&mut self) {
        if let Err(e) = self.playtime.save(&self.paths.playtime_file()) {
            tracing::warn!("saving play history failed: {e}");
        }
    }

    pub fn fetch_cover(&mut self, appid: u32) -> Option<Task<Message>> {
        if self.covers.contains_key(&appid) {
            return None;
        }
        self.covers.insert(appid, Cover::Loading);
        let images = self.images.clone();
        let (w, h) = library::cover_pixels();
        Some(Task::perform(
            async move { images.cover(appid, w, h).await.map_err(|e| e.to_string()) },
            move |r| Message::CoverLoaded(appid, r),
        ))
    }

    // ---- jobs -------------------------------------------------------------------

    pub fn is_busy(&self, appid: u32) -> bool {
        self.resolving.contains(&appid)
            || self.pending.contains_key(&appid)
            || self.active.as_ref().is_some_and(|a| a.job.appid == appid)
            || self.queue.iter().any(|q| q.job.appid == appid)
    }

    /// Install (or resume) a game: pick Linux or Windows from store data, then plan.
    pub fn install(&mut self, appid: u32, name: String) -> Task<Message> {
        if self.is_busy(appid) {
            return Task::none();
        }
        if self.settings.account_name.is_none() {
            self.tab = Tab::Login;
            self.notice = Some("Sign in to Steam first to download games.".into());
            return Task::none();
        }
        self.job_errors.remove(&appid);
        // Resume a partial install with the same folder and platform.
        if let Some(g) = self.installed.games.get(&appid) {
            let target = Target { appid, name, kind: JobKind::Install, os: g.os, dir: g.dir.clone() };
            return self.plan(target);
        }
        self.resolving.insert(appid);
        let (store, cc) = (self.store.clone(), self.cc.clone());
        Task::perform(
            async move { store.app_details(appid, &cc).await.map_err(|e| e.to_string()) },
            move |details| Message::InstallResolved { appid, name: name.clone(), details },
        )
    }

    fn install_resolved(
        &mut self,
        appid: u32,
        name: String,
        details: Result<Option<AppDetails>, String>,
    ) -> Task<Message> {
        self.resolving.remove(&appid);
        let os = match &details {
            Ok(Some(d)) if d.platforms.linux => TargetOs::Linux,
            Ok(_) => TargetOs::Windows,
            Err(e) => {
                // Without store data we can't tell; Windows + Proton works for most games.
                tracing::warn!("store details for {appid} unavailable ({e}); using the Windows build");
                TargetOs::Windows
            }
        };
        let folder = self.library_folder();
        // Use Steam's folder name so the official client finds the install.
        let dir = match self.appinfo.as_ref().and_then(|a| a.get(&appid)).and_then(|i| i.installdir.clone()) {
            Some(d) if !d.is_empty() && !d.contains('/') && d != "." && d != ".." => folder.common_dir().join(d),
            _ => folder.install_dir_for(appid, &name),
        };
        self.plan(Target { appid, name, kind: JobKind::Install, os, dir })
    }

    /// Ask the downloader which depots it would fetch, and how big they are.
    pub fn plan(&mut self, target: Target) -> Task<Message> {
        self.resolving.insert(target.appid);
        let req = PlanRequest { appid: target.appid, os: target.os, account: self.settings.account_name.clone() };
        let fut = self.downloader().plan(req);
        let dir = target.dir.clone();
        Task::perform(
            async move {
                let plan = fut.await?;
                Ok((plan, free_space(&dir)))
            },
            move |r| Message::Planned(target.clone(), r),
        )
    }

    fn planned(&mut self, target: Target, result: Result<(InstallPlan, Option<u64>), JobError>) -> Task<Message> {
        self.resolving.remove(&target.appid);
        let (plan, free_bytes) = match result {
            Ok(r) => r,
            Err(e) => {
                tracing::warn!(appid = target.appid, "planning failed: {e}");
                if matches!(e, JobError::NeedsLogin(_)) {
                    self.notice = Some("Your Steam login has expired. Sign in again to continue.".into());
                }
                self.job_errors.insert(target.appid, e.to_string());
                return Task::none();
            }
        };
        if plan.selected_depots().is_empty() {
            self.job_errors.insert(target.appid, "Steam lists no downloadable content for this platform.".into());
            return Task::none();
        }
        let fresh = target.kind == JobKind::Install && !self.installed.games.contains_key(&target.appid);
        if fresh {
            // Show the size and let the user confirm.
            self.pending.insert(target.appid, PendingInstall { target, plan, free_bytes });
            return Task::none();
        }
        if let Some(g) = self.installed.games.get_mut(&target.appid) {
            g.disk_bytes = Some(plan.disk_bytes());
        }
        self.enqueue(target, &plan)
    }

    pub fn enqueue(&mut self, target: Target, plan: &InstallPlan) -> Task<Message> {
        let job = Job {
            appid: target.appid,
            kind: target.kind,
            os: target.os,
            dir: target.dir,
            account: self.settings.account_name.clone(),
            depots: plan.job_depots(),
        };
        // An update only fetches what changed, so the full size would mislead.
        let download_bytes = (target.kind == JobKind::Install).then(|| plan.download_bytes());
        self.queue.push_back(QueuedJob { job, name: target.name, download_bytes });
        self.start_next();
        Task::none()
    }

    fn start_next(&mut self) {
        if self.active.is_some() {
            return;
        }
        if let Some(next) = self.queue.pop_front() {
            self.job_seq += 1;
            self.active = Some(ActiveJob {
                job: next.job,
                name: next.name,
                progress: None,
                download_bytes: next.download_bytes,
                seq: self.job_seq,
            });
        }
    }

    pub fn cancel(&mut self, appid: u32) {
        if self.active.as_ref().is_some_and(|a| a.job.appid == appid) {
            // Dropping the subscription kills DepotDownloader.
            self.active = None;
            self.start_next();
        } else {
            self.queue.retain(|q| q.job.appid != appid);
        }
    }

    fn job_event(&mut self, event: JobEvent) -> Task<Message> {
        let Some(active) = &mut self.active else {
            return Task::none();
        };
        match event {
            JobEvent::Progress(p) => {
                active.progress = Some(p);
            }
            JobEvent::Finished(result) => {
                let active = self.active.take().expect("active job");
                let appid = active.job.appid;
                match result {
                    Ok(outcome) => {
                        if let Some(g) = self.installed.games.get_mut(&appid) {
                            g.complete = true;
                            g.depots = outcome.depots;
                            g.updated_at = Some(unix_now());
                        }
                        self.save_installed();
                        self.steamworks.remove(&appid);
                        self.write_manifest(appid, &active.job.depots);
                        tracing::info!(appid, bytes = outcome.bytes_downloaded, kind = ?active.job.kind, "job finished");
                    }
                    Err(e) => {
                        tracing::warn!(appid, "job failed: {e}");
                        if matches!(e, JobError::NeedsLogin(_)) {
                            self.notice = Some("Your Steam login has expired. Sign in again to continue.".into());
                        }
                        self.job_errors.insert(appid, e.to_string());
                    }
                }
                self.start_next();
            }
        }
        Task::none()
    }

    pub fn uninstall(&mut self, appid: u32) -> Task<Message> {
        if self.is_busy(appid) || self.running.contains_key(&appid) {
            return Task::none();
        }
        let Some(game) = self.installed.games.get(&appid) else {
            return Task::none();
        };
        let dir = game.dir.clone();
        let Some(library) = LibraryFolder::containing(&dir) else {
            self.job_errors.insert(appid, format!("{} is not inside a steamapps/common folder", dir.display()));
            return Task::none();
        };
        let fut = self.downloader().uninstall(library, dir);
        Task::perform(async move { fut.await.map_err(|e| e.to_string()) }, move |r| Message::Uninstalled(appid, r))
    }

    // ---- subscriptions & view ---------------------------------------------------

    fn subscription(&self) -> Subscription<Message> {
        let mut subs = Vec::new();
        if let Some(active) = &self.active {
            subs.push(
                Subscription::run_with((self.downloader(), active.job.clone(), active.seq), |(dd, job, _)| {
                    dd.run(job.clone())
                })
                .map(Message::Job),
            );
        }
        if let Some((method, attempt)) = self.login.running() {
            subs.push(
                Subscription::run_with((self.downloader(), method, attempt), |(dd, method, _)| {
                    dd.login(method.clone())
                })
                .map(Message::LoginEvent),
            );
        }
        subs.push(self.subscription_running());
        subs.push(self.subscription_ge());
        Subscription::batch(subs)
    }

    fn view(&self) -> Element<'_, Message> {
        let body = match self.tab {
            Tab::Library => self.view_library(),
            Tab::Search => self.view_store(),
            Tab::Wishlist => self.view_wishlist(),
            Tab::Settings => self.view_settings(),
            Tab::Login => self.view_login(),
        };

        let mut page = column![self.view_top_bar()];
        if let Some(n) = &self.notice {
            page = page.push(
                container(
                    row![
                        text(n).size(13).width(Length::Fill),
                        button(text("Dismiss").size(12)).style(widgets::link).padding([2, 8]).on_press(Message::Tab(self.tab)),
                    ]
                    .align_y(Alignment::Center),
                )
                .padding([8, 16])
                .width(Length::Fill)
                .style(|_| container::Style {
                    background: Some(iced::Background::Color(widgets::NOTICE_BG)),
                    text_color: Some(widgets::TEXT),
                    ..Default::default()
                }),
            );
        }
        page = page.push(container(body).height(Length::Fill));
        if let Some(bar) = self.view_job_bar() {
            page = page.push(bar);
        }
        container(page).style(|_| container::Style {
            background: Some(iced::Background::Color(widgets::BG)),
            text_color: Some(widgets::TEXT),
            ..Default::default()
        })
        .into()
    }

    fn view_top_bar(&self) -> Element<'_, Message> {
        let bold = Font { weight: iced::font::Weight::Bold, ..Font::DEFAULT };
        let logo = row![
            container(space().width(10).height(10)).style(|_| container::Style {
                background: Some(iced::Background::Color(widgets::ACCENT)),
                border: Border::default().rounded(5),
                ..Default::default()
            }),
            text("kettle").size(19).font(bold),
        ]
        .spacing(8)
        .align_y(Alignment::Center);

        let nav = |label: &'static str, tab: Tab| {
            let active = self.tab == tab || (tab == Tab::Settings && self.tab == Tab::Login);
            button(text(label).size(14)).padding([6, 14]).style(widgets::chip(active)).on_press(Message::Tab(tab))
        };
        let search = text_input("Search the store…", &self.search.query)
            .on_input(|q| Message::Search(search::Msg::QueryChanged(q)))
            .on_submit(Message::TopSearch)
            .padding([7, 12])
            .size(14)
            .width(Length::Fixed(300.0))
            .style(widgets::input);

        let mut right = row![search].spacing(12).align_y(Alignment::Center);
        if let Some(a) = &self.active {
            let pct = a.progress.as_ref().and_then(|p| p.fraction).map(|f| format!(" {:.0}%", f * 100.0)).unwrap_or_default();
            right = right.push(
                button(text(format!("Downloading{pct}")).size(12))
                    .padding([5, 10])
                    .style(widgets::chip(true))
                    .on_press(Message::Library(library::Msg::Select(a.job.appid))),
            );
        }
        let account: Element<'_, Message> = match &self.settings.account_name {
            Some(name) => {
                let initial = name.chars().next().map(|c| c.to_uppercase().to_string()).unwrap_or_default();
                button(
                    row![
                        container(text(initial).size(12).font(bold).color(widgets::BG))
                            .center(Length::Fixed(24.0))
                            .style(|_| container::Style {
                                background: Some(iced::Background::Color(widgets::ACCENT)),
                                border: Border::default().rounded(12),
                                ..Default::default()
                            }),
                        text(name.as_str()).size(13),
                    ]
                    .spacing(8)
                    .align_y(Alignment::Center),
                )
                .padding([3, 10])
                .style(widgets::chip(false))
                .on_press(Message::Tab(Tab::Settings))
                .into()
            }
            None => button(text("Sign in").size(13))
                .padding([6, 14])
                .style(widgets::solid(widgets::ACCENT))
                .on_press(Message::Tab(Tab::Login))
                .into(),
        };
        right = right.push(account);

        let bar = row![
            logo,
            space().width(18),
            nav("Library", Tab::Library),
            nav("Store", Tab::Search),
            nav("Wishlist", Tab::Wishlist),
            nav("Settings", Tab::Settings),
            space::horizontal(),
            right,
        ]
        .spacing(4)
        .align_y(Alignment::Center)
        .padding([10, 18]);
        container(bar)
            .width(Length::Fill)
            .style(|_| container::Style {
                background: Some(iced::Background::Color(widgets::SURFACE)),
                border: Border { color: widgets::BORDER, width: 0.0, radius: 0.0.into() },
                shadow: iced::Shadow {
                    color: widgets::alpha(iced::Color::BLACK, 0.35),
                    offset: iced::Vector::new(0.0, 1.0),
                    blur_radius: 8.0,
                },
                ..Default::default()
            })
            .into()
    }

    /// Bottom bar with the running download.
    fn view_job_bar(&self) -> Option<Element<'_, Message>> {
        let active = self.active.as_ref()?;
        let (label, fraction) = widgets::job_status(active);
        let queued = if self.queue.is_empty() { String::new() } else { format!("  ·  {} queued", self.queue.len()) };
        Some(
            container(
                row![
                    column![
                        text(active.name.as_str()).size(13),
                        text(format!("{label}{queued}")).size(12).color(widgets::MUTED),
                    ]
                    .spacing(2)
                    .width(Length::FillPortion(2)),
                    progress_bar(0.0..=1.0, fraction.unwrap_or(0.0))
                        .girth(6)
                        .length(Length::FillPortion(3))
                        .style(widgets::progress),
                    button(text("Cancel").size(12))
                        .style(widgets::ghost)
                        .padding([4, 10])
                        .on_press(Message::Library(library::Msg::Cancel(active.job.appid))),
                ]
                .spacing(16)
                .align_y(Alignment::Center),
            )
            .padding([10, 18])
            .width(Length::Fill)
            .style(widgets::surface)
            .into(),
        )
    }
}
