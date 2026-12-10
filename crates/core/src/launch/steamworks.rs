//! Process inspection through `/proc`: whether the Steam client runs, and which
//! processes belong to a game (both Steam and umu set `SteamAppId=<appid>`).

use std::path::Path;

fn pids() -> impl Iterator<Item = i32> {
    std::fs::read_dir("/proc")
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|e| e.file_name().to_str()?.parse().ok())
}

/// Whether a process named `steam` (the client) is running for this user.
pub fn steam_running() -> bool {
    pids().any(|pid| {
        std::fs::read_to_string(format!("/proc/{pid}/comm")).is_ok_and(|c| c.trim() == "steam")
    })
}

/// True if a NUL-separated environment block sets `SteamAppId` to `appid`.
pub fn environ_matches(environ: &[u8], appid: u32) -> bool {
    let want = format!("SteamAppId={appid}");
    environ.split(|&b| b == 0).any(|kv| kv == want.as_bytes())
}

/// PIDs of processes running for `appid` (only this user's processes are readable).
pub fn game_pids(appid: u32) -> Vec<i32> {
    let me = std::process::id() as i32;
    pids()
        .filter(|&pid| pid != me)
        .filter(|pid| {
            std::fs::read(Path::new("/proc").join(pid.to_string()).join("environ"))
                .is_ok_and(|env| environ_matches(&env, appid))
        })
        .collect()
}

/// Whether `cmdline` (NUL-separated) is Steam's shader pre-caching for `appid`.
pub fn is_shader_job(cmdline: &[u8], appid: u32) -> bool {
    let want = format!("/shadercache/{appid}/");
    let first = cmdline.split(|&b| b == 0).next().unwrap_or_default();
    first.ends_with(b"fossilize_replay")
        && cmdline.windows(want.len()).any(|w| w == want.as_bytes())
}

/// Steam compiles a game's Vulkan shaders (`fossilize_replay`) before the first
/// launch; the game only starts afterwards.
pub fn shaders_compiling(appid: u32) -> bool {
    pids().any(|pid| {
        std::fs::read(format!("/proc/{pid}/cmdline")).is_ok_and(|c| is_shader_job(&c, appid))
    })
}

/// Ask processes to exit (SIGTERM).
pub fn terminate(pids: &[i32]) {
    for &pid in pids {
        if let Some(pid) = rustix::process::Pid::from_raw(pid) {
            let _ = rustix::process::kill_process(pid, rustix::process::Signal::TERM);
        }
    }
}

/// Signal a whole process group (games started by kettle run in their own group).
pub fn terminate_group(pgid: u32) {
    if let Some(pid) = rustix::process::Pid::from_raw(pgid as i32) {
        let _ = rustix::process::kill_process_group(pid, rustix::process::Signal::TERM);
    }
}

/// Shut down the Steam client (used when kettle started it just for one game).
pub fn shutdown_steam() {
    match std::process::Command::new("steam").arg("-shutdown").spawn() {
        Ok(mut child) => {
            std::thread::spawn(move || child.wait());
        }
        Err(e) => tracing::warn!("could not ask Steam to shut down: {e}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn environ_parsing() {
        let env = b"HOME=/home/u\0SteamAppId=427520\0PATH=/bin\0";
        assert!(environ_matches(env, 427520));
        assert!(!environ_matches(env, 42752));
        assert!(!environ_matches(b"SteamAppId=4275200\0", 427520));
    }

    #[test]
    fn shader_jobs() {
        let c = b"/home/u/.local/share/Steam/ubuntu12_64/fossilize_replay\0/home/u/.local/share/Steam/steamapps/shadercache/381210/fozpipelinesv6/x.foz\0--master-process\0";
        assert!(is_shader_job(c, 381210));
        assert!(!is_shader_job(c, 38121));
        assert!(!is_shader_job(b"/usr/bin/cat\0/x/shadercache/381210/a\0", 381210));
    }

    #[test]
    fn finds_own_child_by_env() {
        let mut child = std::process::Command::new("sleep")
            .arg("5")
            .env("SteamAppId", "999999123")
            .spawn()
            .unwrap();
        std::thread::sleep(std::time::Duration::from_millis(100));
        let found = game_pids(999999123);
        assert_eq!(found, vec![child.id() as i32]);
        terminate(&found);
        let status = child.wait().unwrap();
        assert!(!status.success());
    }
}
