# Hydra+ code map

A Linux fork of the Hydra game launcher: a Rust workspace drawn with GPUI.
Build, test and release steps, and the "light fork" rule: `docs/development.md`.

The source is large (`crates/hydra-gpui` alone is over 300,000 lines). Search
for a name first, then read only the lines around it.

## Rules

- Don't create Markdown files or add code comments unless the user asks.

## Where things are

| Area | Place |
|---|---|
| App start, windows, main frame | `crates/hydra-gpui/src/main.rs`, `app.rs`, `shell.rs` |
| Pages, settings included | `crates/hydra-gpui/src/pages/` |
| Game page and its options window | `crates/hydra-gpui/src/game/` |
| Library page | `crates/hydra-gpui/src/library/` |
| Hydra+ Saves page and panel | `crates/hydra-gpui/src/saves/` |
| Big Picture | `crates/hydra-gpui/src/big_picture/`; logic without UI in `crates/hydra-bp-data`, `crates/hydra-bp-nav` |
| Background work the UI starts | `crates/hydra-gpui/src/services/` |
| Library, preferences, Hydra API, scan | `crates/hydra-core/src/` (`library_actions.rs`, `library_sync.rs`, `scan.rs`) |
| Installed Steam games, executables | `crates/hydra-core/src/steam_apps.rs`, `steam_link.rs` |
| Steam import (Hydra+), Steam's local playtime | `crates/hydra-core/src/steam_import.rs`, `steam_local_playtime.rs`; button and page: `crates/hydra-gpui/src/services/steam_import.rs` |
| Steam account sync (needs a Hydra account) | `crates/hydra-core/src/steam_sync.rs`, `steam_sync_run.rs` |
| Launching and playtime | `crates/hydra-launch/src/`; through Steam: `steam_protocol.rs` |
| Hydra+ save snapshots | `crates/hydra-cloud-save/src/local/` |
| Hydra Cloud saves | `crates/hydra-cloud-save/src/cloud_save/` |
| Downloads, torrents | `crates/hydra-downloads`, `crates/hydra-torrent` |
| Epic, emulators | `crates/hydra-epic`, `crates/hydra-emulators` |
| Local database | `crates/hydra-db` |
| UI text | `assets/locales/<language>/translation.json`; Hydra+ text goes in `en` and `pt-BR` |
| Packages and releases | `tools/package/`, `.github/workflows/package.yml` |

`VERSION` is the upstream Hydra version; `HYDRAPLUS_VERSION` is ours.
