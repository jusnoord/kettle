# kettle

A small native Steam frontend for Linux. It does the stuff I actually use Steam for (browsing the store, installing games, launching them) without keeping a 500 MB+ client running all day. It sits at around 90 MB idle.

It's not trying to replace everything Steam does. There's no friends list, no chat, no workshop, no in-app checkout (buying opens the store page in your browser).

## What it does

- Library of everything you own, plus whatever Steam already has installed
- ProtonDB ratings and Steam Deck status next to every game
- Install / update / verify / uninstall with real download sizes and progress (via [DepotDownloader](https://github.com/SteamRE/DepotDownloader))
- Installs go into your normal Steam library with proper app manifests, so the official client still sees them
- Launch games natively, through Proton with [umu](https://github.com/Open-Wine-Components/umu-launcher), or through the Steam client for games that need it (DRM, anti-cheat)
- Per-game launch options (paste your ProtonDB fixes), Proton version, and Wine prefix tools
- Can download and manage GE-Proton for you
- Store front page, search, and your wishlist with current prices

## Running it

It's built with Nix. On NixOS or anything with flakes:

```sh
nix run github:jusnoord/kettle
```

The package wraps in DepotDownloader, umu-launcher and the graphics libraries it needs, so there's nothing else to install.

To see your owned games you'll need a [Steam Web API key](https://steamcommunity.com/dev/apikey) and your profile ID, both entered in Settings. The key is stored in your system keyring (Secret Service, so GNOME Keyring, KeePassXC, etc.), never in a file. Your profile's game details need to be public for the owned-games list and wishlist to work.

Signing in for downloads goes through DepotDownloader, either by scanning a QR code with the Steam mobile app or with your password + Steam Guard. kettle never stores your password.

## How games get launched

Every game can be set to one of:

- **Through Steam**: the default. Starts the official client in the background just for that session and closes it afterwards if kettle opened it. Works for everything.
- **kettle**: runs the game directly, no Steam at all. Native Linux builds run in the Steam Linux Runtime; Windows builds run through umu + Proton. Games with Steam DRM or anti-cheat won't start this way, and you won't get achievements.
- **Automatic**: tries without Steam first, falls back to Steam if the game needs it, and remembers what worked.

You can change the default in Settings and override it per game.

## Development

```sh
nix develop
cargo run -p kettle-gui
cargo test
cargo clippy -- -D warnings
```

The code is split into `crates/core` (Steam/ProtonDB clients, the DepotDownloader wrapper, launching, all the parsing, no UI) and `crates/gui` (the [iced](https://iced.rs) app). Parsers and API clients are tested against recorded responses in `crates/core/tests/fixtures`. A few tests that hit the network or need a real Steam install are `#[ignore]`d; run them with `cargo test -- --ignored`.

If the GPU renderer gives you trouble, `ICED_BACKEND=tiny-skia` switches to software rendering (and uses even less memory).

## Notes

Most of the Steam endpoints this uses are public but undocumented, so things may break when Valve changes them. kettle isn't affiliated with Valve, and it doesn't do anything to get around DRM. Games that need the Steam client get launched through the Steam client.

## License

MIT, see [LICENSE](LICENSE).
