//! Live tests against the real DepotDownloader and Steam (network, ~25 MB anonymous
//! download). Run with: cargo test -p kettle-core --test depotdownloader_live -- --ignored

use futures::StreamExt;
use kettle_core::backends::depotdownloader::DepotDownloader;
use kettle_core::backends::{Downloader, Job, JobEvent, JobKind, PlanRequest};
use kettle_core::steam::library::{LibraryFolder, TargetOs};

fn setup(name: &str) -> (DepotDownloader, LibraryFolder) {
    let root = std::env::temp_dir().join(format!("kettle-live-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    let exe = std::env::var("KETTLE_DEPOTDOWNLOADER").unwrap_or_else(|_| "DepotDownloader".into());
    (DepotDownloader::new(exe, root.join("scratch")), LibraryFolder::new(root))
}

fn job(lib: &LibraryFolder, kind: JobKind) -> Job {
    Job {
        appid: 1007,
        kind,
        os: TargetOs::Windows,
        dir: lib.install_dir_for(1007, "Steamworks SDK Redist"),
        account: None,
        depots: Vec::new(),
    }
}

#[tokio::test]
#[ignore]
async fn anonymous_install_verify_uninstall() {
    let (dd, lib) = setup("install");
    let mut events = dd.run(job(&lib, JobKind::Install));
    let mut progress = 0;
    let outcome = loop {
        match events.next().await.expect("stream ended without Finished") {
            JobEvent::Progress(_) => progress += 1,
            JobEvent::Finished(r) => break r.expect("install failed"),
        }
    };
    assert!(progress > 3);
    assert!(outcome.bytes_downloaded > 1_000_000);
    assert_eq!(outcome.depots[0].depot, 1004);

    let dir = lib.install_dir_for(1007, "Steamworks SDK Redist");
    std::fs::write(dir.join("steamclient.dll"), b"corrupted").unwrap();
    let mut events = dd.run(job(&lib, JobKind::Verify));
    let outcome = loop {
        if let JobEvent::Finished(r) = events.next().await.unwrap() {
            break r.expect("verify failed");
        }
    };
    assert!(outcome.bytes_downloaded > 0, "verify should re-download the corrupted file");
    assert!(std::fs::metadata(dir.join("steamclient.dll")).unwrap().len() > 1000);

    dd.uninstall(lib.clone(), dir.clone()).await.unwrap();
    assert!(!dir.exists());
    let _ = std::fs::remove_dir_all(&lib.root);
}

#[tokio::test]
#[ignore]
async fn cancel_kills_process() {
    let (dd, lib) = setup("cancel");
    let mut events = dd.run(job(&lib, JobKind::Install));
    // Wait until it is clearly running, then drop the stream.
    loop {
        match events.next().await.unwrap() {
            JobEvent::Progress(p) if p.phase != kettle_core::backends::Phase::Connecting => break,
            JobEvent::Finished(r) => panic!("finished before cancel: {r:?}"),
            _ => {}
        }
    }
    drop(events);
    tokio::time::sleep(std::time::Duration::from_secs(2)).await;
    let out = std::process::Command::new("pgrep").args(["-f", &lib.root.to_string_lossy()]).output().unwrap();
    assert!(out.stdout.is_empty(), "DepotDownloader still running: {}", String::from_utf8_lossy(&out.stdout));
    let _ = std::fs::remove_dir_all(&lib.root);
}

#[tokio::test]
#[ignore]
async fn plan_reports_depots_and_sizes() {
    let (dd, lib) = setup("plan");
    let plan = dd
        .plan(PlanRequest { appid: 1007, os: TargetOs::Windows, account: None })
        .await
        .expect("plan failed");
    assert_eq!(plan.selected_depots(), vec![1004]);
    assert!(plan.download_bytes() > 1_000_000);
    assert!(plan.disk_bytes() > plan.download_bytes());
    // The scratch directory is cleaned up.
    let leftovers = std::fs::read_dir(lib.root.join("scratch")).map(|d| d.count()).unwrap_or(0);
    assert_eq!(leftovers, 0);
    let _ = std::fs::remove_dir_all(&lib.root);
}
