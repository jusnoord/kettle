//! Local play history: when each game was last played and how long kettle has seen
//! it running. Steam counts its own sessions; for games kettle starts directly (no
//! Steam client) this is the only record.

use std::collections::BTreeMap;
use std::path::Path;

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct PlayStats {
    /// Unix seconds when the last session started.
    pub last_played: u64,
    /// Minutes played in sessions Steam didn't see (started directly by kettle).
    pub minutes_untracked_by_steam: u64,
    /// Minutes of every session kettle saw, however it was started.
    pub minutes_total: u64,
    pub sessions: u32,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PlayDb {
    #[serde(default)]
    pub games: BTreeMap<u32, PlayStats>,
}

impl PlayDb {
    pub fn load(path: &Path) -> Self {
        std::fs::read(path).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default()
    }

    pub fn save(&self, path: &Path) -> std::io::Result<()> {
        crate::config::write_json_atomic(path, self)
    }

    /// Record a finished session. `seen_by_steam`: launched through the Steam client.
    pub fn record(&mut self, appid: u32, started_at: u64, seconds: u64, seen_by_steam: bool) {
        let s = self.games.entry(appid).or_default();
        let minutes = seconds.div_ceil(60);
        s.last_played = s.last_played.max(started_at);
        s.minutes_total += minutes;
        if !seen_by_steam {
            s.minutes_untracked_by_steam += minutes;
        }
        s.sessions += 1;
    }

    /// Mark a session start (so "last played" is right even if kettle quits mid-game).
    pub fn started(&mut self, appid: u32, at: u64) {
        let s = self.games.entry(appid).or_default();
        s.last_played = s.last_played.max(at);
    }
}

/// "just now", "5 minutes ago", "yesterday", "3 days ago", "2 months ago"…
pub fn relative_time(then: u64, now: u64) -> String {
    let d = now.saturating_sub(then);
    let plural = |n: u64, unit: &str| format!("{n} {unit}{} ago", if n == 1 { "" } else { "s" });
    match d {
        0..60 => "just now".into(),
        60..3600 => plural(d / 60, "minute"),
        3600..86_400 => plural(d / 3600, "hour"),
        86_400..172_800 => "yesterday".into(),
        172_800..2_592_000 => plural(d / 86_400, "day"),
        2_592_000..31_536_000 => plural(d / 2_592_000, "month"),
        _ => plural(d / 31_536_000, "year"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn records_sessions() {
        let mut db = PlayDb::default();
        db.started(1, 1000);
        db.record(1, 1000, 61, false);
        db.record(1, 5000, 3600, true);
        let s = db.games[&1];
        assert_eq!((s.last_played, s.minutes_total, s.minutes_untracked_by_steam, s.sessions), (5000, 62, 2, 2));
    }

    #[test]
    fn relative() {
        assert_eq!(relative_time(100, 110), "just now");
        assert_eq!(relative_time(0, 120), "2 minutes ago");
        assert_eq!(relative_time(0, 3600), "1 hour ago");
        assert_eq!(relative_time(0, 90_000), "yesterday");
        assert_eq!(relative_time(0, 86_400 * 3), "3 days ago");
        assert_eq!(relative_time(0, 86_400 * 65), "2 months ago");
        assert_eq!(relative_time(500, 100), "just now");
    }
}
