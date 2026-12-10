//! Download backends. DepotDownloader is the primary one; steamcmd is the planned
//! fallback behind the same [`Downloader`] trait.
//!
//! A job is a stream of [`JobEvent`]s. Cancelling a job = dropping its stream: the
//! backend then kills the subprocess. Partially downloaded files stay on disk so a
//! later install resumes.

pub mod depotdownloader;
pub mod steamcmd;

use std::path::PathBuf;

use futures::future::BoxFuture;
use futures::stream::BoxStream;

use crate::steam::library::{DepotManifest, LibraryError, LibraryFolder, TargetOs};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum JobKind {
    Install,
    Update,
    Verify,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct Job {
    pub appid: u32,
    pub kind: JobKind,
    pub os: TargetOs,
    pub dir: PathBuf,
    /// Account with a remembered login; `None` downloads anonymously.
    pub account: Option<String>,
    /// Depots to fetch with their size on disk (for progress). Empty: let the
    /// backend pick every depot for `os`.
    pub depots: Vec<(u32, u64)>,
}

/// Steamworks Common Redistributables (DirectX, VC++ runtimes). Steam installs these
/// once into "Steamworks Shared"; DepotDownloader would copy them into every game.
/// They are skipped: Proton ships its own runtimes, native games don't use them.
pub const STEAMWORKS_REDIST_APP: u32 = 228980;

/// What `plan` asks about.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct PlanRequest {
    pub appid: u32,
    pub os: TargetOs,
    pub account: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlannedDepot {
    pub depot: u32,
    pub manifest: u64,
    /// The app the depot belongs to (differs from the game for shared depots).
    pub from_app: u32,
    pub files: u64,
    pub disk_bytes: u64,
    pub download_bytes: u64,
}

impl PlannedDepot {
    pub fn is_redistributable(&self) -> bool {
        self.from_app == STEAMWORKS_REDIST_APP
    }
}

/// The depots a download would fetch, with sizes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InstallPlan {
    pub appid: u32,
    pub depots: Vec<PlannedDepot>,
}

impl InstallPlan {
    fn selected(&self) -> impl Iterator<Item = &PlannedDepot> {
        self.depots.iter().filter(|d| !d.is_redistributable())
    }

    pub fn selected_depots(&self) -> Vec<u32> {
        self.selected().map(|d| d.depot).collect()
    }

    /// `(depot, bytes on disk)` for [`Job::depots`].
    pub fn job_depots(&self) -> Vec<(u32, u64)> {
        self.selected().map(|d| (d.depot, d.disk_bytes)).collect()
    }

    pub fn download_bytes(&self) -> u64 {
        self.selected().map(|d| d.download_bytes).sum()
    }

    pub fn disk_bytes(&self) -> u64 {
        self.selected().map(|d| d.disk_bytes).sum()
    }

    /// Download size of the skipped shared redistributables.
    pub fn skipped_bytes(&self) -> u64 {
        self.depots.iter().filter(|d| d.is_redistributable()).map(|d| d.download_bytes).sum()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum Phase {
    #[default]
    Connecting,
    Preparing,
    Downloading,
    Validating,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Progress {
    pub phase: Phase,
    /// Overall 0.0–1.0, when known. Estimated per depot: DepotDownloader only reports
    /// per-depot percentages.
    pub fraction: Option<f32>,
    pub depots_done: u32,
    pub depots_total: u32,
    pub current_file: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JobOutcome {
    pub depots: Vec<DepotManifest>,
    pub bytes_downloaded: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum JobError {
    #[error("Steam login needed: {0}")]
    NeedsLogin(String),
    #[error("not available from this account: {0}")]
    NotOwned(String),
    #[error("{0}")]
    Failed(String),
    #[error("could not start the downloader: {0}")]
    Spawn(String),
}

#[derive(Debug, Clone, PartialEq)]
pub enum JobEvent {
    Progress(Progress),
    Finished(Result<JobOutcome, JobError>),
}

pub trait Downloader: Send + Sync {
    /// Find out which depots a download would fetch and how big they are, without
    /// downloading game files. Drop the future to cancel.
    fn plan(&self, req: PlanRequest) -> BoxFuture<'static, Result<InstallPlan, JobError>>;

    /// Start a job (install, update or verify). Drop the stream to cancel.
    fn run(&self, job: Job) -> BoxStream<'static, JobEvent>;

    /// Remove an installed game's files.
    fn uninstall(&self, library: LibraryFolder, dir: PathBuf) -> BoxFuture<'static, Result<(), LibraryError>> {
        Box::pin(async move { library.remove_install(&dir).await })
    }
}
