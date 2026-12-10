//! Inspecting an install folder: does the game need the Steam client, and which
//! files could be its executable.

use std::path::{Path, PathBuf};

use crate::steam::library::TargetOs;

const STEAM_API_FILES: [&str; 3] = ["steam_api.dll", "steam_api64.dll", "libsteam_api.so"];
const MAX_DEPTH: usize = 6;
const MAX_ENTRIES: usize = 50_000;

fn walk(dir: &Path, depth: usize, seen: &mut usize, f: &mut dyn FnMut(&Path, &std::fs::Metadata) -> bool) -> bool {
    if depth > MAX_DEPTH {
        return false;
    }
    let Ok(entries) = std::fs::read_dir(dir) else {
        return false;
    };
    for e in entries.flatten() {
        *seen += 1;
        if *seen > MAX_ENTRIES {
            return true;
        }
        let path = e.path();
        // Don't follow symlinks (Wine prefixes link to the whole filesystem).
        let Ok(meta) = std::fs::symlink_metadata(&path) else { continue };
        if f(&path, &meta) {
            return true;
        }
        if meta.is_dir() && e.file_name() != ".DepotDownloader" && walk(&path, depth + 1, seen, f) {
            return true;
        }
    }
    false
}

/// Heuristic from CLAUDE.md: games shipping the Steamworks API library need a running
/// Steam client (DRM, achievements, multiplayer).
pub fn uses_steamworks(dir: &Path) -> bool {
    let mut found = false;
    walk(dir, 0, &mut 0, &mut |p, meta| {
        found = meta.is_file()
            && p.file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|n| STEAM_API_FILES.iter().any(|s| n.eq_ignore_ascii_case(s)));
        found
    });
    found
}

/// Whether a Windows executable is wrapped in SteamStub, Steam's DRM wrapper (it
/// adds a `.bind` section). Such games only run when started by the Steam client.
pub fn has_steamstub(exe: &Path) -> bool {
    use std::io::{Read, Seek, SeekFrom};
    let check = || -> std::io::Result<bool> {
        let mut f = std::fs::File::open(exe)?;
        let mut dos = [0u8; 64];
        f.read_exact(&mut dos)?;
        if &dos[..2] != b"MZ" {
            return Ok(false);
        }
        let pe = u32::from_le_bytes([dos[60], dos[61], dos[62], dos[63]]) as u64;
        f.seek(SeekFrom::Start(pe))?;
        let mut hdr = [0u8; 24];
        f.read_exact(&mut hdr)?;
        if &hdr[..4] != b"PE\0\0" {
            return Ok(false);
        }
        let sections = u16::from_le_bytes([hdr[6], hdr[7]]).min(96) as usize;
        let opt_size = u16::from_le_bytes([hdr[20], hdr[21]]) as u64;
        f.seek(SeekFrom::Start(pe + 24 + opt_size))?;
        let mut table = vec![0u8; sections * 40];
        f.read_exact(&mut table)?;
        Ok(table.chunks(40).any(|s| s.starts_with(b".bind")))
    };
    check().unwrap_or(false)
}

/// What an install needs from Steam.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct SteamNeeds {
    /// Ships the Steamworks API (achievements, overlay, networking, maybe DRM).
    pub steam_api: bool,
    /// Main executable is SteamStub-wrapped: must start through Steam.
    pub drm: bool,
}

/// Likely game executables, relative to `dir`, best guesses first (largest files
/// first; installers, crash reporters and redistributables last).
pub fn executable_candidates(dir: &Path, os: TargetOs) -> Vec<PathBuf> {
    let mut found: Vec<(bool, u64, PathBuf)> = Vec::new();
    walk(dir, 0, &mut 0, &mut |p, meta| {
        if !meta.is_file() {
            return false;
        }
        let name = p.file_name().and_then(|n| n.to_str()).unwrap_or_default().to_ascii_lowercase();
        let ok = match os {
            TargetOs::Windows => name.ends_with(".exe"),
            TargetOs::Linux => {
                use std::os::unix::fs::PermissionsExt;
                let exec = meta.permissions().mode() & 0o111 != 0;
                exec && (name.ends_with(".sh") || name.ends_with(".x86_64") || !name.contains('.') || is_elf(p))
            }
        };
        if ok && let Ok(rel) = p.strip_prefix(dir) {
            let unlikely = ["unins", "setup", "install", "crash", "report", "redist", "vcredist", "dxsetup", "launcherhelper", "ue4prereq"]
                .iter()
                .any(|w| name.contains(w));
            found.push((unlikely, meta.len(), rel.to_path_buf()));
        }
        false
    });
    found.sort_by(|a, b| a.0.cmp(&b.0).then(b.1.cmp(&a.1)));
    found.into_iter().map(|f| f.2).take(30).collect()
}

fn is_elf(p: &Path) -> bool {
    use std::io::Read;
    let mut magic = [0u8; 4];
    std::fs::File::open(p).and_then(|mut f| f.read_exact(&mut magic)).is_ok() && magic == *b"\x7fELF"
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    fn tmp(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("kettle-detect-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn steamworks_detection() {
        let d = tmp("sw");
        std::fs::create_dir_all(d.join("Game_Data/Plugins/x86_64")).unwrap();
        assert!(!uses_steamworks(&d));
        std::fs::write(d.join("Game_Data/Plugins/x86_64/Steam_API64.DLL"), b"").unwrap();
        assert!(uses_steamworks(&d));
        let _ = std::fs::remove_dir_all(&d);
    }

    /// Minimal PE file with the given section names.
    fn pe(sections: &[&[u8]]) -> Vec<u8> {
        let mut f = vec![0u8; 64];
        f[..2].copy_from_slice(b"MZ");
        f[60..64].copy_from_slice(&64u32.to_le_bytes());
        f.extend_from_slice(b"PE\0\0");
        let mut coff = [0u8; 20];
        coff[2..4].copy_from_slice(&(sections.len() as u16).to_le_bytes());
        coff[16..18].copy_from_slice(&16u16.to_le_bytes()); // optional header size
        f.extend_from_slice(&coff);
        f.extend_from_slice(&[0u8; 16]);
        for name in sections {
            let mut s = [0u8; 40];
            s[..name.len()].copy_from_slice(name);
            f.extend_from_slice(&s);
        }
        f
    }

    #[test]
    fn steamstub() {
        let d = tmp("stub");
        std::fs::write(d.join("drm.exe"), pe(&[b".text", b".rdata", b".bind"])).unwrap();
        std::fs::write(d.join("free.exe"), pe(&[b".text", b".rdata"])).unwrap();
        std::fs::write(d.join("elf"), b"\x7fELF").unwrap();
        assert!(has_steamstub(&d.join("drm.exe")));
        assert!(!has_steamstub(&d.join("free.exe")));
        assert!(!has_steamstub(&d.join("elf")));
        assert!(!has_steamstub(&d.join("missing.exe")));
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn candidates() {
        let d = tmp("cand");
        std::fs::create_dir_all(d.join("bin")).unwrap();
        std::fs::write(d.join("Game.exe"), vec![0u8; 1000]).unwrap();
        std::fs::write(d.join("UnityCrashHandler64.exe"), vec![0u8; 5000]).unwrap();
        std::fs::write(d.join("bin/small.exe"), vec![0u8; 10]).unwrap();
        std::fs::write(d.join("readme.txt"), b"").unwrap();
        let c = executable_candidates(&d, TargetOs::Windows);
        assert_eq!(c, [PathBuf::from("Game.exe"), PathBuf::from("bin/small.exe"), PathBuf::from("UnityCrashHandler64.exe")]);

        let elf = d.join("bin/game");
        std::fs::write(&elf, b"\x7fELF....").unwrap();
        std::fs::set_permissions(&elf, std::fs::Permissions::from_mode(0o755)).unwrap();
        std::fs::write(d.join("data.pak"), b"").unwrap();
        assert_eq!(executable_candidates(&d, TargetOs::Linux), [PathBuf::from("bin/game")]);
        let _ = std::fs::remove_dir_all(&d);
    }
}
