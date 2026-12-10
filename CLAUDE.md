# Project: lightweight Steam frontend for Linux (working name: `kettle`)

A small native Linux app that replaces day-to-day use of the official Steam client.
Goal: search, install and run Steam games with ProtonDB info built in, at roughly
60–150 MB idle instead of Steam's 400 MB–1 GB+. Full feature parity is NOT a goal.

The developer is on **NixOS**. Everything must build and run from a Nix flake.

## Decisions already made (change only if the developer agrees)

- **Language/UI:** Rust + `iced` (Elm-style, pure Rust). Use the `tokio` feature for async.
  If wgpu's idle memory/GPU use is too high, try iced's `tiny-skia` software renderer
  before anything else. (relm4 = gtk4-rs + libadwaita is the fallback if iced blocks us.)
- **Core crates:** `tokio`, `reqwest` (rustls), `serde`/`serde_json`, `keyring` (Secret Service),
  `keyvalues-parser` or `keyvalues-serde` for VDF/ACF, `directories` for XDG paths,
  `tracing` for logs, `thiserror`/`anyhow` for errors, `image` for cover art.
- **Downloader backend:** DepotDownloader (SteamRE, built on SteamKit2), run as a subprocess.
  `steamcmd` is the fallback backend behind the same interface. Do not use Aurelia
  (too new to trust with Steam credentials).
- **Proton:** launch Windows games via `umu-launcher` (`umu-run`) with GE-Proton
  or an existing official Proton install the user picks.
- **Steamworks games:** many games need a running Steam client (DRM, achievements,
  multiplayer). For those, launch through the official client headlessly
  (`steam -silent -applaunch <appid>` or `steam://rungameid/<appid>`) and let it run
  only for the session. **Never** add Steam emulators (Goldberg etc.) or anything that
  circumvents DRM.
- **Buying:** open the store page in the user's browser. No checkout in-app.

## Hard rules

- Never store the Steam password in plaintext. Use the system keyring (the `keyring`
  crate, Secret Service backend) or DepotDownloader's own `-remember-password` token.
  Prefer QR-code login (`-qr`).
- Never log credentials, session tokens or Steam Guard codes.
- Respect rate limits on all web endpoints; cache aggressively (see Caching).
- Keep idle memory low: lazy-load cover art, cap the image cache, no web views/WebKit.
- The UI must never block on network or subprocess I/O (use iced `Task`s / subscriptions;
  stream subprocess progress through a subscription).

## Features, in priority order

### Tier 1 — MVP must-haves
1. **Login** via DepotDownloader (QR first, username + Steam Guard fallback).
2. **Library:** list owned games (see Open problems: owned-games source).
3. **Search** the store by name.
4. **Install / uninstall / update / verify** with a real progress bar and cancel.
5. **Run** games: native Linux → exec directly; Windows → umu-run; Steamworks-dependent
   → headless official client. Per-game launch options and env vars.

### Tier 2
6. **ProtonDB badge** (tier + confidence + report count) on every game card and search result.
7. **Steam Deck Verified status** badge.
8. **Proton management:** per-game Proton version, per-game prefix, "open prefix folder",
   reset prefix.

### Tier 3
9. **Home tab:** specials / top sellers / new releases (approximation of Steam's home page).
10. **Wishlist** with current price and discount.
11. **Buy / view in store** → open browser.

## Steam/ProtonDB endpoints to use (verify each one before relying on it)

These are public but mostly undocumented by Valve; shapes can change. Write a thin
client per endpoint with recorded JSON fixtures for tests.

- Store search: `https://store.steampowered.com/api/storesearch/?term=<q>&cc=<cc>&l=english`
- App details: `https://store.steampowered.com/api/appdetails?appids=<id>&cc=<cc>`
- Home page data: `https://store.steampowered.com/api/featuredcategories?cc=<cc>`
- Wishlist: `https://api.steampowered.com/IWishlistService/GetWishlist/v1/?steamid=<id64>`
  (then batch `appdetails` for prices)
- Deck compat: `https://store.steampowered.com/saleaction/ajaxgetdeckappcompatibilityreport?nAppID=<id>`
- ProtonDB summary (unofficial): `https://www.protondb.com/api/v1/reports/summaries/<appid>.json`
- Cover art: `https://cdn.cloudflare.steamstatic.com/steam/apps/<appid>/library_600x900.jpg`
  (fall back to `header.jpg`)

## DepotDownloader integration notes

- Useful flags: `-app <id>`, `-depot <id>`, `-os windows|linux`, `-osarch 64`,
  `-dir <path>`, `-validate`, `-filelist <file>`, `-username`, `-remember-password`, `-qr`.
- Progress is plain text on stdout; parse it in a dedicated module with unit tests
  against captured real output. Keep the parser isolated; it is the most fragile part.
- Pick the depot: Linux depot if the game has one and the user didn't force Proton,
  else the Windows depot.
- **Write Steam-compatible manifests** (`steamapps/appmanifest_<appid>.acf`, VDF format)
  into a Steam library folder so the official client recognizes installs (needed for the
  Steamworks launch path). Use the VDF crate chosen above. Test this carefully against a
  real Steam install. If it proves unreliable, switch to steamcmd for that game.

## Open problems (decide with the developer, don't guess silently)

1. **Owned-games list.** DepotDownloader doesn't list licenses. Options:
   (a) the user provides their own Steam Web API key → `IPlayerService/GetOwnedGames`;
   (b) a small SteamKit2-based helper that lists licenses after login;
   (c) read the local Steam install's data if present.
   Start with (a); propose (b) if it's annoying.
2. **Launch executable/arguments.** Steam stores these in appinfo (PICS). Options: read
   `appinfo.vdf` from an existing Steam install, fetch through a SteamKit2 helper, or
   fall back to an executable picker the first time a game runs and remember the choice.
3. **Which games need Steamworks.** No clean flag exists. Heuristic: the game ships
   `steam_api.dll` / `steam_api64.dll` / `libsteam_api.so` → use the headless-client path.
   Let the user override per game.

## Architecture

Cargo workspace, so the non-UI logic is testable and reusable (e.g. a TUI later):

```
kettle/
  Cargo.toml                # workspace
  crates/
    core/                   # no UI deps
      src/steam/store.rs    # store/search/appdetails/featured/wishlist clients
      src/steam/protondb.rs # ProtonDB + Deck compat
      src/steam/auth.rs     # login flow, keyring
      src/steam/library.rs  # installed games, acf manifests, library folders
      src/backends/mod.rs   # Downloader trait: install/update/verify/uninstall/progress/cancel
      src/backends/depotdownloader.rs
      src/backends/steamcmd.rs
      src/launch/{native,proton,steamworks,detect}.rs
      src/cache.rs          # on-disk JSON + image cache with TTLs and a size cap
      src/config.rs         # XDG: ~/.config/kettle, ~/.cache/kettle, ~/.local/share/kettle
      tests/fixtures/       # recorded JSON + captured DepotDownloader output
    gui/                    # iced app: Home, Library, Search, Game detail, Settings
flake.nix                   # devShell (rust toolchain via fenix or rust-overlay, rust-analyzer,
                            # depotdownloader, umu-launcher, wayland/x11/vulkan libs for iced)
                            # + package built with crane
```

## Caching

- ProtonDB / Deck status: 24 h TTL. Store app details: 6 h. Featured/home: 1 h.
- Image cache: on disk, LRU, 300 MB cap by default (configurable).

## How to work

- Build in phases and stop for review after each:
  1. Flake + empty iced window + store search with ProtonDB badges (no login needed; the
     fastest way to see something working).
  2. Login + library + install/uninstall with progress.
  3. Launching (native, Proton, Steamworks path) + per-game settings.
  4. Home tab + wishlist + buy links.
- Write `cargo test` tests for every parser and API client using fixtures. The UI can be
  checked by hand. Keep `cargo clippy -- -D warnings` clean.
- On NixOS, iced needs `LD_LIBRARY_PATH` (or wrapped binary) for wayland, libxkbcommon,
  vulkan-loader and X11 libs; set this up in the devShell and the package wrapper.
- After phase 1, measure idle RSS (`ps -o rss`) and report it; flag anything over 150 MB.
- Ask before adding a crate that pulls in a C library, or any non-Rust runtime dependency.
