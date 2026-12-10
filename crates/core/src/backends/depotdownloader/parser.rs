//! Parser for DepotDownloader's plain-text output (v3.4.0).
//!
//! This is the most fragile part of kettle: the strings below come from
//! DepotDownloader's `Console.Write*` calls and change whenever upstream rewords them.
//! Every pattern is covered by tests in this file against captured real output
//! (`tests/fixtures/depotdownloader/`) or the exact upstream format strings.
//!
//! Notes on the format:
//! - Progress lines are `"{0,6:#00.00}% {path}"`: percent of the *current depot*,
//!   printed once per finished file. Run with `DOTNET_SYSTEM_GLOBALIZATION_INVARIANT=1`
//!   so the decimal separator is always `.`.
//! - DepotDownloader first prints `Processing depot N` for every depot, then downloads
//!   them one after another (`Downloading depot N` … `Depot N - Downloaded …`).
//! - Interactive prompts are written without a trailing newline; see [`classify_prompt`].
//! - On Linux there is no machine-readable overall progress (the OSC 9;4 sequences are
//!   disabled there), so overall progress is estimated per depot.

use crate::backends::{JobError, JobOutcome, Phase, Progress};
use crate::steam::auth::QrCode;
use crate::steam::library::DepotManifest;

/// One classified line of output.
#[derive(Debug, Clone, PartialEq)]
pub enum Line {
    Connecting,
    ConnectRetry,
    ProcessingDepot(u32),
    DownloadingManifest(u32),
    /// `Got manifest request code for depot D from app A, …`: A differs from the
    /// requested app for shared depots (e.g. Steamworks Common Redistributables).
    ManifestRequest { depot: u32, from_app: u32 },
    Manifest(u64),
    DownloadingDepot(u32),
    FileProgress { percent: f32, path: String },
    Validating(String),
    PreAllocating(String),
    DepotDone { depot: u32, bytes: u64 },
    Total { bytes: u64, depots: u32 },
    Licenses(u32),
    LoggingIn(String),
    QrSuccess(String),
    QrStart,
    MobileConfirm,
    CodeIncorrect,
    LoginFailed(String),
    TokenRejected(String),
    NotAvailable(String),
    Error(String),
    Other,
}

/// An interactive prompt (a partial line waiting for input on stdin).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Prompt {
    Password,
    AuthenticatorCode,
    EmailCode { email: Option<String> },
}

fn num<T: std::str::FromStr>(s: &str) -> Option<T> {
    s.trim().parse().ok()
}

/// `"{a} bytes ({b} bytes uncompressed)"` → a
fn bytes_prefix(s: &str) -> Option<u64> {
    num(s.split(" bytes").next()?)
}

pub fn classify(raw: &str) -> Line {
    let line = raw.trim_end_matches(['\r', '\n']);
    let t = line.trim();

    if let Some(rest) = t.strip_prefix("Processing depot ") {
        return num(rest).map_or(Line::Other, Line::ProcessingDepot);
    }
    if let Some(rest) = t.strip_prefix("Downloading depot ") {
        if let Some(id) = rest.strip_suffix(" manifest") {
            return num(id).map_or(Line::Other, Line::DownloadingManifest);
        }
        return num(rest).map_or(Line::Other, Line::DownloadingDepot);
    }
    if let Some(rest) = t.strip_prefix("Got manifest request code for depot ") {
        // "228988 from app 228980, manifest 6645201662696499616, result: 0"
        let parsed = rest.split_once(" from app ").and_then(|(d, tail)| {
            let app = tail.split(',').next()?;
            Some(Line::ManifestRequest { depot: num(d)?, from_app: num(app)? })
        });
        return parsed.unwrap_or(Line::Other);
    }
    if let Some(rest) = t.strip_prefix("Manifest ") {
        // "Manifest 7604377918839582995 (09/15/2026 18:29:04)"
        return rest.split(' ').next().and_then(num).map_or(Line::Other, Line::Manifest);
    }
    if let Some(rest) = t.strip_prefix("Validating ") {
        return Line::Validating(rest.to_string());
    }
    if let Some(rest) = t.strip_prefix("Pre-allocating ") {
        return Line::PreAllocating(rest.to_string());
    }
    if let Some(rest) = t.strip_prefix("Total downloaded: ") {
        // "24251776 bytes (67863136 bytes uncompressed) from 1 depots"
        let depots = rest
            .rsplit_once(" from ")
            .and_then(|(_, d)| num(d.trim_end_matches(" depots")));
        return match (bytes_prefix(rest), depots) {
            (Some(bytes), Some(depots)) => Line::Total { bytes, depots },
            _ => Line::Other,
        };
    }
    if let Some(rest) = t.strip_prefix("Depot ") {
        // "Depot 1004 - Downloaded 24251776 bytes (67863136 bytes uncompressed)"
        if let Some((id, tail)) = rest.split_once(" - Downloaded ") {
            return match (num(id), bytes_prefix(tail)) {
                (Some(depot), Some(bytes)) => Line::DepotDone { depot, bytes },
                _ => Line::Other,
            };
        }
        if rest.ends_with(" is not available from this account.") {
            return Line::NotAvailable(t.to_string());
        }
    }
    if let Some((pct, path)) = t.split_once("% ")
        && let Ok(percent) = pct.parse::<f32>()
    {
        return Line::FileProgress { percent, path: path.to_string() };
    }
    if t.starts_with("Connecting to Steam3...") {
        return Line::Connecting;
    }
    if t.starts_with("Connection to Steam failed. Trying again")
        || t == "Lost connection to Steam. Reconnecting"
        || t.starts_with("Retrying Steam3 connection")
    {
        return Line::ConnectRetry;
    }
    if let Some(rest) = t.strip_prefix("Got ")
        && let Some(n) = rest.strip_suffix(" licenses for account!")
    {
        return num(n).map_or(Line::Other, Line::Licenses);
    }
    if let Some(rest) = t.strip_prefix("Logging '")
        && let Some(name) = rest.strip_suffix("' into Steam3...")
    {
        return Line::LoggingIn(name.to_string());
    }
    if let Some(rest) = t.strip_prefix("Success! Next time you can login with -username ")
        && let Some((name, _)) = rest.split_once(' ')
    {
        return Line::QrSuccess(name.to_string());
    }
    if t == "Use the Steam Mobile App to sign in with this QR code:" {
        return Line::QrStart;
    }
    if t.starts_with("STEAM GUARD! Use the Steam Mobile App to confirm your sign in") {
        return Line::MobileConfirm;
    }
    if t == "The previous 2-factor auth code you have provided is incorrect." {
        return Line::CodeIncorrect;
    }
    if let Some(msg) = t.strip_prefix("Failed to authenticate with Steam: ") {
        return Line::LoginFailed(msg.to_string());
    }
    if let Some(msg) = t.strip_prefix("Unable to login to Steam3: ") {
        return Line::LoginFailed(msg.trim().to_string());
    }
    if t.starts_with("Access token was rejected") {
        return Line::TokenRejected(t.to_string());
    }
    if t.starts_with("App ") && t.ends_with(" is not available from this account.") {
        return Line::NotAvailable(t.to_string());
    }
    if t.starts_with("No valid depot key for ") {
        return Line::NotAvailable(t.to_string());
    }
    if t.starts_with("Error: ")
        || t.starts_with("Couldn't find any depots to download")
        || t.starts_with("Download failed to due to an unhandled exception")
        || t.starts_with("Could not connect to Steam after")
        || t.starts_with("Unable to ")
        || t.starts_with("Failed to ")
        || (t.starts_with("App ") && t.ends_with(" was not completely downloaded."))
        || (t.starts_with("Depot ") && t.contains(" not listed for app "))
    {
        return Line::Error(t.to_string());
    }
    Line::Other
}

/// Recognize a prompt in a partial (newline-less) chunk of output.
pub fn classify_prompt(partial: &str) -> Option<Prompt> {
    let t = partial.trim();
    if !t.ends_with(':') {
        return None;
    }
    if t.starts_with("Enter account password for") {
        return Some(Prompt::Password);
    }
    if t.contains("2-factor auth code") || t.contains("2 factor auth code") {
        return Some(Prompt::AuthenticatorCode);
    }
    if let Some(rest) = t.split_once("auth code sent to the email at ").map(|(_, r)| r) {
        return Some(Prompt::EmailCode { email: Some(rest.trim_end_matches(':').trim().to_string()) });
    }
    if t.contains("authentication code sent to your email") {
        return Some(Prompt::EmailCode { email: None });
    }
    None
}

/// Collects the text-art QR code that follows [`Line::QrStart`].
/// Each module is two characters wide (`██` dark, two spaces light) and one line tall,
/// quiet zone included, so the code is complete once rows == columns.
#[derive(Debug, Default)]
pub struct QrCollector {
    rows: Option<Vec<Vec<bool>>>,
}

impl QrCollector {
    pub fn start(&mut self) {
        self.rows = Some(Vec::new());
    }

    /// Feed a raw line; returns true if the line was consumed as part of a QR code.
    pub fn push(&mut self, raw: &str) -> (bool, Option<QrCode>) {
        let Some(rows) = &mut self.rows else {
            return (false, None);
        };
        let line = raw.trim_end_matches(['\r', '\n']);
        let chars: Vec<char> = line.chars().collect();
        let valid = chars.len() >= 42 && chars.len().is_multiple_of(2) && chars.iter().all(|&c| c == '█' || c == ' ');
        if !valid {
            self.rows = None;
            return (false, None);
        }
        let row: Vec<bool> = chars.chunks(2).map(|pair| pair[0] == '█').collect();
        if rows.first().is_some_and(|r| r.len() != row.len()) {
            self.rows = None;
            return (false, None);
        }
        rows.push(row);
        if rows.len() == rows[0].len() {
            let rows = self.rows.take().unwrap_or_default();
            let size = rows.len();
            let modules = rows.into_iter().flatten().collect();
            return (true, Some(QrCode { size, modules }));
        }
        (true, None)
    }
}

/// Tracks an install/update/verify run and turns output into progress.
#[derive(Debug, Default)]
pub struct DownloadTracker {
    phase: Phase,
    depots_total: u32,
    depots_done: u32,
    depot_percent: f32,
    processing: Option<u32>,
    manifests: Vec<DepotManifest>,
    total: Option<(u64, u32)>,
    not_available: Vec<String>,
    last_error: Option<String>,
    current_file: Option<String>,
    /// Depot sizes from the install plan, to weight overall progress by bytes.
    weights: Vec<(u32, u64)>,
    current_depot: Option<u32>,
    done_depots: Vec<u32>,
}

impl DownloadTracker {
    /// Weight progress by depot size (bytes on disk) instead of counting depots equally.
    pub fn with_weights(weights: Vec<(u32, u64)>) -> Self {
        Self { weights, ..Self::default() }
    }

    fn weighted_fraction(&self) -> Option<f32> {
        let weight = |d: u32| self.weights.iter().find(|w| w.0 == d).map(|w| w.1);
        let total: u64 = self.weights.iter().map(|w| w.1).sum();
        if total == 0 {
            return None;
        }
        let mut done: f64 = self.done_depots.iter().filter_map(|&d| weight(d)).sum::<u64>() as f64;
        if let Some(d) = self.current_depot
            && !self.done_depots.contains(&d)
        {
            done += weight(d)? as f64 * f64::from(self.depot_percent) / 100.0;
        }
        Some((done / total as f64).clamp(0.0, 1.0) as f32)
    }

    pub fn progress(&self) -> Progress {
        let fraction = matches!(self.phase, Phase::Downloading | Phase::Validating).then(|| {
            self.weighted_fraction().unwrap_or_else(|| {
                let total = self.depots_total.max(1) as f32;
                ((self.depots_done as f32 + self.depot_percent / 100.0) / total).clamp(0.0, 1.0)
            })
        });
        Progress {
            phase: self.phase,
            fraction,
            depots_done: self.depots_done,
            depots_total: self.depots_total,
            current_file: self.current_file.clone(),
        }
    }

    /// Feed one line. Returns the new progress if it changed, or a fatal error.
    pub fn line(&mut self, raw: &str) -> Result<Option<Progress>, JobError> {
        let before = (self.phase, self.depots_done, self.depot_percent.to_bits(), self.depots_total);
        match classify(raw) {
            Line::Connecting | Line::ConnectRetry => self.phase = Phase::Connecting,
            Line::ProcessingDepot(id) => {
                self.phase = Phase::Preparing;
                self.depots_total += 1;
                self.processing = Some(id);
            }
            Line::Manifest(manifest) => {
                if let Some(depot) = self.processing.take() {
                    self.manifests.retain(|m| m.depot != depot);
                    self.manifests.push(DepotManifest { depot, manifest });
                }
            }
            Line::DownloadingDepot(id) => {
                self.phase = Phase::Downloading;
                self.depot_percent = 0.0;
                self.current_depot = Some(id);
            }
            Line::Validating(path) => {
                self.phase = Phase::Validating;
                self.current_file = Some(path);
            }
            Line::PreAllocating(path) => self.current_file = Some(path),
            Line::FileProgress { percent, path } => {
                if self.phase != Phase::Validating {
                    self.phase = Phase::Downloading;
                }
                self.depot_percent = percent;
                self.current_file = Some(path);
            }
            Line::DepotDone { depot, .. } => {
                self.done_depots.push(depot);
                self.depots_done += 1;
                self.depot_percent = 0.0;
                self.current_file = None;
            }
            Line::Total { bytes, depots } => self.total = Some((bytes, depots)),
            Line::LoginFailed(msg) | Line::TokenRejected(msg) => {
                return Err(JobError::NeedsLogin(msg));
            }
            Line::NotAvailable(msg) => self.not_available.push(msg),
            Line::Error(msg) => self.last_error = Some(msg),
            _ => {}
        }
        let after = (self.phase, self.depots_done, self.depot_percent.to_bits(), self.depots_total);
        Ok((before != after).then(|| self.progress()))
    }

    /// Any prompt during a download means the remembered login is missing or expired.
    pub fn prompt(&self, prompt: &Prompt) -> JobError {
        JobError::NeedsLogin(match prompt {
            Prompt::Password => "no remembered login for this account".into(),
            _ => "Steam asked for a Steam Guard code".into(),
        })
    }

    pub fn finish(self, exit_ok: bool) -> Result<JobOutcome, JobError> {
        if !self.not_available.is_empty() {
            return Err(JobError::NotOwned(self.not_available.join("\n")));
        }
        match (exit_ok, self.total) {
            (true, Some((bytes, _))) => Ok(JobOutcome { depots: self.manifests, bytes_downloaded: bytes }),
            (true, None) => Err(JobError::Failed(
                self.last_error.unwrap_or_else(|| "DepotDownloader finished without downloading anything".into()),
            )),
            (false, _) => Err(JobError::Failed(
                self.last_error.unwrap_or_else(|| "DepotDownloader exited with an error".into()),
            )),
        }
    }
}

/// Header of a `manifest_<depot>_<manifest>.txt` file written by `-manifest-only`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ManifestSummary {
    pub depot: u32,
    pub manifest: u64,
    pub files: u64,
    pub disk_bytes: u64,
    pub download_bytes: u64,
}

pub fn parse_manifest_txt(text: &str) -> Option<ManifestSummary> {
    let mut depot = None;
    let mut manifest = None;
    let (mut files, mut disk, mut compressed) = (None, None, None);
    for line in text.lines().take(12) {
        let t = line.trim();
        if let Some(rest) = t.strip_prefix("Content Manifest for Depot ") {
            depot = num(rest);
        } else if let Some((key, value)) = t.split_once(':') {
            let value = value.trim();
            match key.trim() {
                "Manifest ID / date" => manifest = value.split(' ').next().and_then(num),
                "Total number of files" => files = num(value),
                "Total bytes on disk" => disk = num(value),
                "Total bytes compressed" => compressed = num(value),
                _ => {}
            }
        }
    }
    Some(ManifestSummary {
        depot: depot?,
        manifest: manifest?,
        files: files?,
        disk_bytes: disk?,
        download_bytes: compressed?,
    })
}

/// Tracks a `-manifest-only` run: which depots would be downloaded, and from which app.
#[derive(Debug, Default)]
pub struct PlanTracker {
    from_app: Vec<(u32, u32)>,
    not_available: Vec<String>,
    last_error: Option<String>,
    finished: bool,
}

impl PlanTracker {
    pub fn line(&mut self, raw: &str) -> Result<(), JobError> {
        match classify(raw) {
            Line::ManifestRequest { depot, from_app } => self.from_app.push((depot, from_app)),
            Line::LoginFailed(msg) | Line::TokenRejected(msg) => return Err(JobError::NeedsLogin(msg)),
            Line::NotAvailable(msg) => self.not_available.push(msg),
            Line::Error(msg) => self.last_error = Some(msg),
            Line::Total { .. } => self.finished = true,
            _ => {}
        }
        Ok(())
    }

    /// Combine what was printed with the manifest summaries read from disk.
    pub fn finish(
        self,
        appid: u32,
        exit_ok: bool,
        manifests: Vec<ManifestSummary>,
    ) -> Result<crate::backends::InstallPlan, JobError> {
        if !self.not_available.is_empty() {
            return Err(JobError::NotOwned(self.not_available.join("\n")));
        }
        if !exit_ok || !self.finished {
            return Err(JobError::Failed(
                self.last_error.unwrap_or_else(|| "could not read the game's depot list".into()),
            ));
        }
        let mut depots: Vec<crate::backends::PlannedDepot> = manifests
            .into_iter()
            .map(|m| crate::backends::PlannedDepot {
                depot: m.depot,
                manifest: m.manifest,
                from_app: self.from_app.iter().find(|f| f.0 == m.depot).map_or(appid, |f| f.1),
                files: m.files,
                disk_bytes: m.disk_bytes,
                download_bytes: m.download_bytes,
            })
            .collect();
        depots.sort_by_key(|d| d.depot);
        Ok(crate::backends::InstallPlan { appid, depots })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const ANON: &str = include_str!("../../../tests/fixtures/depotdownloader/anon_download.txt");
    const RERUN: &str = include_str!("../../../tests/fixtures/depotdownloader/rerun.txt");
    const VALIDATE: &str = include_str!("../../../tests/fixtures/depotdownloader/validate.txt");
    const QR: &str = include_str!("../../../tests/fixtures/depotdownloader/qr_login_start.txt");
    const PICO: &str = include_str!("../../../tests/fixtures/depotdownloader/pico_park_install.txt");
    const MANIFEST_ONLY: &str = include_str!("../../../tests/fixtures/depotdownloader/manifest_only_1007.txt");
    const MANIFEST_TXT: &str = include_str!("../../../tests/fixtures/depotdownloader/manifest_1004.txt");

    #[test]
    fn manifest_requests_mark_shared_depots() {
        assert_eq!(
            classify("Got manifest request code for depot 228988 from app 228980, manifest 6645201662696499616, result: 0"),
            Line::ManifestRequest { depot: 228988, from_app: 228980 }
        );
        let shared: Vec<_> = PICO
            .lines()
            .filter_map(|l| match classify(l) {
                Line::ManifestRequest { depot, from_app } => Some((depot, from_app)),
                _ => None,
            })
            .collect();
        assert_eq!(shared, vec![(228988, 228980), (228990, 228980), (1509961, 1509960)]);
    }

    #[test]
    fn manifest_txt_header() {
        assert_eq!(
            parse_manifest_txt(MANIFEST_TXT),
            Some(ManifestSummary {
                depot: 1004,
                manifest: 7604377918839582995,
                files: 8,
                disk_bytes: 67863136,
                download_bytes: 24251776,
            })
        );
        assert_eq!(parse_manifest_txt("garbage"), None);
    }

    #[test]
    fn plan_from_manifest_only_run() {
        let mut t = PlanTracker::default();
        for l in MANIFEST_ONLY.lines() {
            t.line(l).unwrap();
        }
        let plan = t.finish(1007, true, vec![parse_manifest_txt(MANIFEST_TXT).unwrap()]).unwrap();
        assert_eq!(plan.depots.len(), 1);
        assert_eq!(plan.depots[0].from_app, 1007);
        assert_eq!(plan.download_bytes(), 24251776);
        assert_eq!(plan.selected_depots(), vec![1004]);
    }

    #[test]
    fn plan_skips_steamworks_redistributables() {
        let mut t = PlanTracker::default();
        for l in PICO.lines() {
            t.line(l).unwrap();
        }
        let m = |depot, disk, dl| ManifestSummary { depot, manifest: 1, files: 1, disk_bytes: disk, download_bytes: dl };
        let plan = t
            .finish(
                1509960,
                true,
                vec![m(228988, 29212173, 28583296), m(228990, 102931551, 100658080), m(1509961, 80044324, 8896704)],
            )
            .unwrap();
        assert_eq!(plan.selected_depots(), vec![1509961]);
        assert_eq!(plan.download_bytes(), 8896704);
        assert_eq!(plan.disk_bytes(), 80044324);
        assert_eq!(plan.skipped_bytes(), 28583296 + 100658080);
    }

    #[test]
    fn real_multi_depot_install_with_weights() {
        let weights = vec![(228988, 29212173), (228990, 102931551), (1509961, 80044324)];
        let mut t = DownloadTracker::with_weights(weights);
        let mut fractions = Vec::new();
        for l in PICO.lines() {
            if let Some(p) = t.line(l).unwrap()
                && let Some(f) = p.fraction
            {
                fractions.push(f);
            }
        }
        assert!(fractions.windows(2).all(|w| w[0] <= w[1] + 1e-6), "progress went backwards");
        assert!((fractions.last().unwrap() - 1.0).abs() < 1e-6);
        let outcome = t.finish(true).unwrap();
        assert_eq!(outcome.depots.len(), 3);
        assert_eq!(outcome.bytes_downloaded, 138138080);
    }

    fn run(text: &str) -> (Vec<Progress>, Result<JobOutcome, JobError>) {
        let mut t = DownloadTracker::default();
        let mut events = Vec::new();
        for line in text.lines() {
            if let Some(p) = t.line(line).unwrap() {
                events.push(p);
            }
        }
        (events, t.finish(true))
    }

    #[test]
    fn classifies_real_lines() {
        assert_eq!(classify("Processing depot 1004"), Line::ProcessingDepot(1004));
        assert_eq!(classify("Downloading depot 1004 manifest"), Line::DownloadingManifest(1004));
        assert_eq!(classify("Downloading depot 1004"), Line::DownloadingDepot(1004));
        assert_eq!(
            classify("Manifest 7604377918839582995 (09/15/2026 18:29:04)"),
            Line::Manifest(7604377918839582995)
        );
        assert_eq!(
            classify(" 13.21% /games/steamapps/common/X/steamwebrtc.dll"),
            Line::FileProgress { percent: 13.21, path: "/games/steamapps/common/X/steamwebrtc.dll".into() }
        );
        assert_eq!(
            classify("100.00% /a b/c% d"),
            Line::FileProgress { percent: 100.0, path: "/a b/c% d".into() }
        );
        assert_eq!(
            classify("Depot 1004 - Downloaded 24251776 bytes (67863136 bytes uncompressed)"),
            Line::DepotDone { depot: 1004, bytes: 24251776 }
        );
        assert_eq!(
            classify("Total downloaded: 24251776 bytes (67863136 bytes uncompressed) from 1 depots"),
            Line::Total { bytes: 24251776, depots: 1 }
        );
        assert_eq!(classify("Connecting to Steam3... Done!"), Line::Connecting);
        assert_eq!(classify("Got AppInfo for 1007"), Line::Other);
        assert_eq!(classify("Disconnected from Steam"), Line::Other);
    }

    /// Lines built from DepotDownloader 3.4.0's format strings (not yet seen live).
    #[test]
    fn classifies_upstream_format_strings() {
        assert_eq!(classify("Got 123 licenses for account!"), Line::Licenses(123));
        assert_eq!(classify("Logging 'someone' into Steam3..."), Line::LoggingIn("someone".into()));
        assert_eq!(
            classify("Success! Next time you can login with -username someone -remember-password instead of -qr."),
            Line::QrSuccess("someone".into())
        );
        assert_eq!(classify("STEAM GUARD! Use the Steam Mobile App to confirm your sign in..."), Line::MobileConfirm);
        assert_eq!(
            classify("The previous 2-factor auth code you have provided is incorrect."),
            Line::CodeIncorrect
        );
        assert_eq!(
            classify("Failed to authenticate with Steam: InvalidPassword"),
            Line::LoginFailed("InvalidPassword".into())
        );
        assert_eq!(classify("Unable to login to Steam3: RateLimitExceeded"), Line::LoginFailed("RateLimitExceeded".into()));
        assert!(matches!(classify("Access token was rejected (AccessDenied)."), Line::TokenRejected(_)));
        assert!(matches!(classify("Depot 1004 is not available from this account."), Line::NotAvailable(_)));
        assert!(matches!(classify("App 440 (Team Fortress 2) is not available from this account."), Line::NotAvailable(_)));
        assert!(matches!(classify("No valid depot key for 1004, unable to download."), Line::NotAvailable(_)));
        assert!(matches!(classify("Couldn't find any depots to download for app 1007"), Line::Error(_)));
        assert!(matches!(classify("App 1007 was not completely downloaded."), Line::Error(_)));
        assert!(matches!(classify("Error: Unable to create install directories!"), Line::Error(_)));
        assert!(matches!(classify("Depot 5 not listed for app 1007"), Line::Error(_)));
        assert_eq!(classify("Connection to Steam failed. Trying again (#2)..."), Line::ConnectRetry);
    }

    #[test]
    fn prompts() {
        assert_eq!(classify_prompt("Enter account password for \"someone\": "), Some(Prompt::Password));
        assert_eq!(
            classify_prompt("STEAM GUARD! Please enter your 2-factor auth code from your authenticator app: "),
            Some(Prompt::AuthenticatorCode)
        );
        assert_eq!(
            classify_prompt("Please enter your 2 factor auth code from your authenticator app: "),
            Some(Prompt::AuthenticatorCode)
        );
        assert_eq!(
            classify_prompt("STEAM GUARD! Please enter the auth code sent to the email at s***@example.com: "),
            Some(Prompt::EmailCode { email: Some("s***@example.com".into()) })
        );
        assert_eq!(
            classify_prompt("Please enter the authentication code sent to your email address: "),
            Some(Prompt::EmailCode { email: None })
        );
        // Not prompts: ordinary partial output.
        assert_eq!(classify_prompt("Connecting to Steam3..."), None);
        assert_eq!(classify_prompt("Logging anonymously into Steam3..."), None);
    }

    #[test]
    fn full_download_fixture() {
        let (events, outcome) = run(ANON);
        let outcome = outcome.unwrap();
        assert_eq!(outcome.bytes_downloaded, 24251776);
        assert_eq!(outcome.depots, vec![DepotManifest { depot: 1004, manifest: 7604377918839582995 }]);

        let fractions: Vec<f32> = events.iter().filter_map(|p| p.fraction).collect();
        assert!(fractions.windows(2).all(|w| w[0] <= w[1]), "progress must not go backwards: {fractions:?}");
        assert!((fractions.iter().cloned().fold(0.0, f32::max) - 1.0).abs() < 1e-6);
        assert_eq!(events.last().unwrap().depots_done, 1);
        assert_eq!(events.last().unwrap().depots_total, 1);
    }

    #[test]
    fn rerun_fixture_is_a_noop_update() {
        let outcome = run(RERUN).1.unwrap();
        assert_eq!(outcome.bytes_downloaded, 0);
        assert_eq!(outcome.depots[0].manifest, 7604377918839582995);
    }

    #[test]
    fn validate_fixture() {
        let (events, outcome) = run(VALIDATE);
        assert!(events.iter().any(|p| p.phase == Phase::Validating));
        assert_eq!(outcome.unwrap().bytes_downloaded, 403792);
    }

    #[test]
    fn multi_depot_progress() {
        let text = "Processing depot 1\nManifest 11 (x)\nProcessing depot 2\nManifest 22 (x)\n\
                    Downloading depot 1\n 50.00% a\nDepot 1 - Downloaded 5 bytes (5 bytes uncompressed)\n\
                    Downloading depot 2\n 50.00% b\n";
        let mut t = DownloadTracker::default();
        let mut last = None;
        for l in text.lines() {
            if let Some(p) = t.line(l).unwrap() {
                last = p.fraction;
            }
        }
        assert_eq!(last, Some(0.75));
        assert_eq!(t.progress().depots_total, 2);
    }

    #[test]
    fn failures() {
        let mut t = DownloadTracker::default();
        t.line("Depot 1004 is not available from this account.").unwrap();
        t.line("Total downloaded: 0 bytes (0 bytes uncompressed) from 0 depots").unwrap();
        assert!(matches!(t.finish(true), Err(JobError::NotOwned(_))));

        let mut t = DownloadTracker::default();
        t.line("Couldn't find any depots to download for app 1007").unwrap();
        match t.finish(false) {
            Err(JobError::Failed(m)) => assert!(m.contains("Couldn't find any depots")),
            other => panic!("{other:?}"),
        }

        let mut t = DownloadTracker::default();
        assert!(matches!(t.line("Access token was rejected (AccessDenied)."), Err(JobError::NeedsLogin(_))));
        assert!(matches!(DownloadTracker::default().finish(true), Err(JobError::Failed(_))));
    }

    #[test]
    fn qr_fixture() {
        let mut qr = QrCollector::default();
        let mut code = None;
        for line in QR.lines() {
            if classify(line) == Line::QrStart {
                qr.start();
                continue;
            }
            if let (_, Some(c)) = qr.push(line) {
                code = Some(c);
            }
        }
        let code = code.expect("QR code parsed");
        assert_eq!(code.size, 37);
        assert_eq!(code.modules.len(), 37 * 37);
        // Quiet zone is light; the top-left finder pattern starts dark at (4, 4).
        assert!(!code.get(0, 0));
        assert!(code.get(4, 4));
        assert!(code.get(10, 4));
        assert!(!code.get(5, 5) || !code.get(6, 6));
    }

    #[test]
    fn qr_collector_rejects_garbage() {
        let mut qr = QrCollector::default();
        qr.start();
        assert!(!qr.push("not a qr line").0);
        assert!(!qr.push(&"██".repeat(25)).0, "collector stops after a bad line");
    }
}
