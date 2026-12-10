//! DepotDownloader subprocess backend.

pub mod parser;

use std::collections::VecDeque;
use std::ffi::OsString;
use std::path::PathBuf;
use std::process::Stdio;

use futures::StreamExt;
use futures::stream::BoxStream;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWriteExt};
use tokio::process::{Child, ChildStderr, ChildStdin, ChildStdout, Command};
use tokio::sync::mpsc;

use self::parser::{DownloadTracker, Line, PlanTracker, Prompt, QrCollector, classify, classify_prompt, parse_manifest_txt};
use super::{Downloader, InstallPlan, Job, JobError, JobEvent, JobKind, PlanRequest};
use crate::steam::auth::{LoginEvent, LoginInput, LoginMethod};

/// Small anonymous-accessible app (Steamworks SDK Redist) used as the `-app` for
/// login-only runs: DepotDownloader refuses to run without `-app`. The process is
/// stopped as soon as the login succeeds.
const LOGIN_PROBE_APP: u32 = 1007;

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct DepotDownloader {
    exe: PathBuf,
    /// Scratch directory for login-only runs.
    scratch_dir: PathBuf,
}

impl DepotDownloader {
    pub fn new(exe: impl Into<PathBuf>, scratch_dir: impl Into<PathBuf>) -> Self {
        Self { exe: exe.into(), scratch_dir: scratch_dir.into() }
    }

    fn command(&self, args: Vec<OsString>) -> Command {
        let mut cmd = Command::new(&self.exe);
        cmd.args(args)
            // Invariant culture: "12.34%" not "12,34%".
            .env("DOTNET_SYSTEM_GLOBALIZATION_INVARIANT", "1")
            .env("DOTNET_CLI_TELEMETRY_OPTOUT", "1")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        cmd
    }

    /// Start an interactive login. Drop the stream to cancel.
    pub fn login(&self, method: LoginMethod) -> BoxStream<'static, LoginEvent> {
        let args = login_args(&method, &self.scratch_dir.join("login-probe"));
        let cmd = self.command(args);
        spawn_stream(move |tx| drive_login(cmd, method, tx))
    }
}

/// A random-enough LogonID so we never collide with the official client's session.
fn login_id() -> u32 {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.subsec_nanos())
        .unwrap_or(0);
    nanos ^ std::process::id().rotate_left(16) ^ 0x6b65_7474
}

pub fn job_args(job: &Job) -> Vec<OsString> {
    let mut args: Vec<OsString> = vec![
        "-app".into(),
        job.appid.to_string().into(),
        "-os".into(),
        job.os.as_arg().into(),
        "-osarch".into(),
        "64".into(),
        "-dir".into(),
        job.dir.clone().into_os_string(),
    ];
    if !job.depots.is_empty() {
        args.push("-depot".into());
        args.extend(job.depots.iter().map(|(d, _)| d.to_string().into()));
    }
    if job.kind == JobKind::Verify {
        args.push("-validate".into());
    }
    if let Some(account) = &job.account {
        args.extend(["-username".into(), account.into(), "-remember-password".into()]);
    }
    args.extend(["-loginid".into(), login_id().to_string().into()]);
    args
}

pub fn plan_args(req: &PlanRequest, dir: &std::path::Path) -> Vec<OsString> {
    let mut args: Vec<OsString> = vec![
        "-app".into(),
        req.appid.to_string().into(),
        "-os".into(),
        req.os.as_arg().into(),
        "-osarch".into(),
        "64".into(),
        "-manifest-only".into(),
        "-dir".into(),
        dir.as_os_str().to_owned(),
    ];
    if let Some(account) = &req.account {
        args.extend(["-username".into(), account.into(), "-remember-password".into()]);
    }
    args.extend(["-loginid".into(), login_id().to_string().into()]);
    args
}

pub fn login_args(method: &LoginMethod, probe_dir: &std::path::Path) -> Vec<OsString> {
    let mut args: Vec<OsString> = match method {
        LoginMethod::Qr => vec!["-qr".into()],
        LoginMethod::Password { account } => vec!["-username".into(), account.into()],
    };
    args.extend([
        "-remember-password".into(),
        "-app".into(),
        LOGIN_PROBE_APP.to_string().into(),
        "-manifest-only".into(),
        "-dir".into(),
        probe_dir.as_os_str().to_owned(),
        "-loginid".into(),
        login_id().to_string().into(),
    ]);
    args
}

impl Downloader for DepotDownloader {
    fn run(&self, job: Job) -> BoxStream<'static, JobEvent> {
        let cmd = self.command(job_args(&job));
        tracing::info!(appid = job.appid, kind = ?job.kind, os = ?job.os, depots = ?job.depots, "starting DepotDownloader");
        let tracker = DownloadTracker::with_weights(job.depots.clone());
        spawn_stream(move |tx| drive_job(cmd, tracker, tx))
    }

    fn plan(&self, req: PlanRequest) -> futures::future::BoxFuture<'static, Result<InstallPlan, JobError>> {
        let dir = self.scratch_dir.join(format!("plan-{}-{}", req.appid, login_id()));
        let cmd = self.command(plan_args(&req, &dir));
        Box::pin(async move {
            let result = drive_plan(cmd, req.appid, &dir).await;
            let _ = tokio::fs::remove_dir_all(&dir).await;
            result
        })
    }
}

async fn drive_plan(cmd: Command, appid: u32, dir: &std::path::Path) -> Result<InstallPlan, JobError> {
    let mut io = ProcessIo::spawn(cmd).map_err(|e| JobError::Spawn(e.to_string()))?;
    let mut tracker = PlanTracker::default();
    loop {
        match io.next().await {
            None => return Err(JobError::Failed("DepotDownloader output ended unexpectedly".into())),
            Some(Output::Line(line)) => {
                tracing::debug!(target: "kettle::depotdownloader", "{line}");
                if let Err(e) = tracker.line(&line) {
                    io.kill().await;
                    return Err(e);
                }
            }
            Some(Output::Prompt(p)) => {
                io.kill().await;
                return Err(DownloadTracker::default().prompt(&p));
            }
            Some(Output::Exit(ok)) => {
                let mut manifests = Vec::new();
                if let Ok(mut entries) = tokio::fs::read_dir(dir).await {
                    while let Ok(Some(e)) = entries.next_entry().await {
                        let name = e.file_name();
                        let name = name.to_string_lossy();
                        if name.starts_with("manifest_") && name.ends_with(".txt") {
                            // Only the header is needed; files can list many thousands of entries.
                            if let Ok(text) = read_head(&e.path(), 2048).await
                                && let Some(m) = parse_manifest_txt(&text)
                            {
                                manifests.push(m);
                            }
                        }
                    }
                }
                return tracker.finish(appid, ok, manifests);
            }
        }
    }
}

async fn read_head(path: &std::path::Path, max: usize) -> std::io::Result<String> {
    let mut f = tokio::fs::File::open(path).await?;
    let mut buf = vec![0u8; max];
    let mut n = 0;
    while n < max {
        let read = f.read(&mut buf[n..]).await?;
        if read == 0 {
            break;
        }
        n += read;
    }
    Ok(String::from_utf8_lossy(&buf[..n]).into_owned())
}

/// Run `driver` on the tokio runtime and expose its events as a stream. The driver is
/// spawned lazily on first poll, so building the stream needs no runtime context.
/// Dropping the stream closes the channel, which the driver treats as "cancel".
fn spawn_stream<E, F, Fut>(driver: F) -> BoxStream<'static, E>
where
    E: Send + 'static,
    F: FnOnce(mpsc::Sender<E>) -> Fut + Send + 'static,
    Fut: std::future::Future<Output = ()> + Send + 'static,
{
    futures::stream::once(async move {
        let (tx, rx) = mpsc::channel(64);
        tokio::spawn(driver(tx));
        futures::stream::unfold(rx, |mut rx| async move { rx.recv().await.map(|e| (e, rx)) })
    })
    .flatten()
    .boxed()
}

enum Output {
    Line(String),
    Prompt(Prompt),
    Exit(bool),
}

/// Reads a child's stdout and stderr as lines, and recognizes prompts that are
/// written without a newline.
struct ProcessIo {
    child: Child,
    stdin: Option<ChildStdin>,
    stdout: Option<ChildStdout>,
    stderr: Option<ChildStderr>,
    out_buf: String,
    err_buf: String,
    queue: VecDeque<Output>,
    exited: bool,
}

impl ProcessIo {
    fn spawn(mut cmd: Command) -> std::io::Result<Self> {
        let mut child = cmd.spawn()?;
        Ok(Self {
            stdin: child.stdin.take(),
            stdout: child.stdout.take(),
            stderr: child.stderr.take(),
            child,
            out_buf: String::new(),
            err_buf: String::new(),
            queue: VecDeque::new(),
            exited: false,
        })
    }

    async fn write_line(&mut self, line: &str) -> std::io::Result<()> {
        let stdin = self.stdin.as_mut().ok_or_else(|| std::io::Error::other("stdin closed"))?;
        stdin.write_all(line.as_bytes()).await?;
        stdin.write_all(b"\n").await?;
        stdin.flush().await
    }

    async fn kill(&mut self) {
        let _ = self.child.kill().await;
    }

    /// Next piece of output; `Exit` is returned once, after both pipes close.
    async fn next(&mut self) -> Option<Output> {
        loop {
            if let Some(o) = self.queue.pop_front() {
                return Some(o);
            }
            if self.exited {
                return None;
            }
            if self.stdout.is_none() && self.stderr.is_none() {
                for buf in [std::mem::take(&mut self.out_buf), std::mem::take(&mut self.err_buf)] {
                    if !buf.trim().is_empty() {
                        self.queue.push_back(Output::Line(buf));
                    }
                }
                let ok = self.child.wait().await.map(|s| s.success()).unwrap_or(false);
                self.queue.push_back(Output::Exit(ok));
                self.exited = true;
                continue;
            }
            let mut a = [0u8; 8192];
            let mut b = [0u8; 8192];
            tokio::select! {
                n = read_opt(&mut self.stdout, &mut a), if self.stdout.is_some() => {
                    match n {
                        Ok(0) | Err(_) => self.stdout = None,
                        Ok(n) => split(&mut self.out_buf, &a[..n], &mut self.queue),
                    }
                }
                n = read_opt(&mut self.stderr, &mut b), if self.stderr.is_some() => {
                    match n {
                        Ok(0) | Err(_) => self.stderr = None,
                        Ok(n) => split(&mut self.err_buf, &b[..n], &mut self.queue),
                    }
                }
            }
        }
    }
}

async fn read_opt<R: AsyncRead + Unpin>(r: &mut Option<R>, buf: &mut [u8]) -> std::io::Result<usize> {
    match r {
        Some(r) => r.read(buf).await,
        None => std::future::pending().await,
    }
}

/// Append bytes, queue complete lines, and queue a prompt if the remainder is one.
fn split(buf: &mut String, bytes: &[u8], queue: &mut VecDeque<Output>) {
    buf.push_str(&String::from_utf8_lossy(bytes));
    while let Some(i) = buf.find('\n') {
        let line: String = buf.drain(..=i).collect();
        queue.push_back(Output::Line(line.trim_end_matches(['\r', '\n']).to_string()));
    }
    if let Some(p) = classify_prompt(buf) {
        buf.clear();
        queue.push_back(Output::Prompt(p));
    }
}

async fn drive_job(cmd: Command, mut tracker: DownloadTracker, tx: mpsc::Sender<JobEvent>) {
    let mut io = match ProcessIo::spawn(cmd) {
        Ok(io) => io,
        Err(e) => {
            let _ = tx.send(JobEvent::Finished(Err(JobError::Spawn(e.to_string())))).await;
            return;
        }
    };
    loop {
        let out = tokio::select! {
            out = io.next() => out,
            _ = tx.closed() => {
                tracing::info!("download cancelled; stopping DepotDownloader");
                io.kill().await;
                return;
            }
        };
        let event = match out {
            None => return,
            Some(Output::Line(line)) => {
                tracing::debug!(target: "kettle::depotdownloader", "{line}");
                match tracker.line(&line) {
                    Ok(Some(p)) => JobEvent::Progress(p),
                    Ok(None) => continue,
                    Err(e) => {
                        io.kill().await;
                        let _ = tx.send(JobEvent::Finished(Err(e))).await;
                        return;
                    }
                }
            }
            Some(Output::Prompt(p)) => {
                // Never answer prompts during a download: the login must be redone in the UI.
                io.kill().await;
                let _ = tx.send(JobEvent::Finished(Err(tracker.prompt(&p)))).await;
                return;
            }
            Some(Output::Exit(ok)) => {
                let result = std::mem::take(&mut tracker).finish(ok);
                let _ = tx.send(JobEvent::Finished(result)).await;
                return;
            }
        };
        if tx.send(event).await.is_err() {
            io.kill().await;
            return;
        }
    }
}

async fn drive_login(cmd: Command, method: LoginMethod, tx: mpsc::Sender<LoginEvent>) {
    let mut io = match ProcessIo::spawn(cmd) {
        Ok(io) => io,
        Err(e) => {
            let _ = tx.send(LoginEvent::Failed(format!("could not start DepotDownloader: {e}"))).await;
            return;
        }
    };
    let (input_tx, mut input_rx) = mpsc::channel::<String>(4);
    if tx.send(LoginEvent::Started(LoginInput(input_tx))).await.is_err() {
        io.kill().await;
        return;
    }
    let mut account = match &method {
        LoginMethod::Password { account } => Some(account.clone()),
        LoginMethod::Qr => None,
    };
    let mut qr = QrCollector::default();
    let mut failure: Option<String> = None;

    loop {
        let out = tokio::select! {
            out = io.next() => out,
            Some(secret) = input_rx.recv() => {
                if io.write_line(&secret).await.is_err() {
                    let _ = tx.send(LoginEvent::Failed("DepotDownloader stopped".into())).await;
                    io.kill().await;
                    return;
                }
                continue;
            }
            _ = tx.closed() => {
                io.kill().await;
                return;
            }
        };
        let event = match out {
            None => return,
            Some(Output::Prompt(Prompt::Password)) => LoginEvent::NeedPassword,
            Some(Output::Prompt(Prompt::AuthenticatorCode)) => LoginEvent::NeedAuthenticatorCode,
            Some(Output::Prompt(Prompt::EmailCode { email })) => LoginEvent::NeedEmailCode { email },
            Some(Output::Exit(_)) => {
                let msg = failure.take().unwrap_or_else(|| "DepotDownloader exited before the login finished".into());
                let _ = tx.send(LoginEvent::Failed(msg)).await;
                return;
            }
            Some(Output::Line(line)) => {
                // Never log raw login output at info level: it carries the QR challenge.
                if let (true, code) = qr.push(&line) {
                    match code {
                        Some(code) => LoginEvent::Qr(code),
                        None => continue,
                    }
                } else {
                    match classify(&line) {
                        Line::QrStart => {
                            qr.start();
                            continue;
                        }
                        Line::Connecting => LoginEvent::Status("Connecting to Steam…".into()),
                        Line::ConnectRetry => LoginEvent::Status("Reconnecting to Steam…".into()),
                        Line::LoggingIn(name) | Line::QrSuccess(name) => {
                            account = Some(name);
                            LoginEvent::Status("Signing in…".into())
                        }
                        Line::MobileConfirm => LoginEvent::WaitingForMobileConfirmation,
                        Line::CodeIncorrect => LoginEvent::CodeRejected,
                        Line::Licenses(_) => {
                            // Logged in and the token is saved; stop before any download.
                            io.kill().await;
                            let _ = tx.send(LoginEvent::Success { account: account.clone() }).await;
                            return;
                        }
                        Line::LoginFailed(msg) | Line::TokenRejected(msg) | Line::Error(msg) => {
                            failure = Some(msg);
                            continue;
                        }
                        _ => continue,
                    }
                }
            }
        };
        if tx.send(event).await.is_err() {
            io.kill().await;
            return;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::steam::library::TargetOs;

    fn strs(v: Vec<OsString>) -> Vec<String> {
        v.into_iter().map(|s| s.into_string().unwrap()).collect()
    }

    #[test]
    fn job_arguments() {
        let job = Job {
            appid: 1145360,
            kind: JobKind::Verify,
            os: TargetOs::Windows,
            dir: "/lib/steamapps/common/Hades".into(),
            account: Some("someone".into()),
            depots: vec![(1145361, 10), (1145362, 20)],
        };
        let args = strs(job_args(&job));
        let joined = args.join(" ");
        assert!(joined.starts_with(
            "-app 1145360 -os windows -osarch 64 -dir /lib/steamapps/common/Hades -depot 1145361 1145362 -validate -username someone -remember-password -loginid "
        ), "{joined}");
        assert!(!args.iter().any(|a| a == "-password"));
    }

    #[test]
    fn login_arguments_never_contain_password() {
        let args = strs(login_args(&LoginMethod::Password { account: "someone".into() }, "/tmp/p".as_ref()));
        assert_eq!(&args[..3], ["-username", "someone", "-remember-password"]);
        assert!(!args.iter().any(|a| a == "-password"));
        let args = strs(login_args(&LoginMethod::Qr, "/tmp/p".as_ref()));
        assert_eq!(&args[..2], ["-qr", "-remember-password"]);
    }

    #[test]
    fn splitter_handles_partial_lines_and_prompts() {
        let mut buf = String::new();
        let mut q = VecDeque::new();
        split(&mut buf, b"Connecting to Steam3...", &mut q);
        assert!(q.is_empty());
        split(&mut buf, b" Done!\nEnter account password for \"x\": ", &mut q);
        assert!(matches!(q.pop_front(), Some(Output::Line(l)) if l == "Connecting to Steam3... Done!"));
        assert!(matches!(q.pop_front(), Some(Output::Prompt(Prompt::Password))));
        assert!(buf.is_empty());
    }
}
