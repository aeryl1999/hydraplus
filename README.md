<div align="center">

<img src="resources/icon.png" width="128" alt="Hydra+ icon"/>

# Hydra+

is a [Hydra Launcher](https://github.com/hydralauncher/hydra) fork that runs on
Linux, keeps your saves local and sends no usage analytics.

[Changes](#changes-from-hydra) · [Install](#install) · [Data](#your-data) · [Roadmap](#roadmap) · [Build](docs/development.md)

</div>

Based on Hydra 5.0.4. Unofficial, and not affiliated with the Hydra team.

![The Saves page: every game with snapshots, and the space they use](docs/saves.png)

## Changes from Hydra

**Removed**

- Hydra Cloud's sales screens: checkout, gifts and upgrade prompts
- Usage analytics
- The updater, the support chat and the feedback form
- The Windows build and the web app

**Added or changed**

- Hydra Cloud features (cloud saves, souvenirs, VikingFile downloads, animated
  avatars and banners, achievement comparison) show only to accounts that
  already subscribe
- [Save snapshots](#saves) in a folder you choose, which Syncthing can share
  between your devices
- A Saves page in the sidebar, to see and manage every game's snapshots
- Steam import: one button adds the games installed in Steam, starts them
  through Steam, and keeps their Steam playtime and achievements up to date. Only
  the achievements need a Hydra account
- Its own name, data folder, command and `hydraplus://` links, so it can be
  installed beside an official Hydra
- AppImage, Flatpak, deb and Arch packages
- Downloads can't write to or delete anything outside their folder
- Emulator downloads are checked against the SHA-256 GitHub publishes, where
  there is one
- The data folder is readable only by your user
- A message when another overlay in a game's Steam launch options blocks this one

The rest works as in Hydra 5.0.4.

## Install

Files are on the [Releases](https://github.com/aeryl1999/hydraplus/releases)
page. Builds marked *rc* are not proper releases.

| System | How |
|---|---|
| **Steam Deck** | In Desktop Mode, make the `.AppImage` executable and run it. "Add to Steam" shows it in Gaming Mode. |
| **CachyOS, Arch** | `sudo pacman -U hydraplus-*.pkg.tar.zst` |
| **Flatpak** | `flatpak install --user ./hydraplus-*.flatpak` |
| **Debian, Ubuntu** | `sudo apt install ./hydraplus-*-amd64.deb` |

There is no updater: install a newer build over the old one.

## Your data

| What | Where |
|---|---|
| Settings, library, login | `~/.config/hydraplus` |
| Helper files | `~/.local/share/hydraplus` |
| Screenshots | `~/Pictures/Hydra+` |
| Save snapshots | The folder you choose, `Hydra+ Saves` unless you rename it |

Hydra+ still uses Hydra's servers for the catalogue. If you sign in, with the
same free account, your profile, games, playtime and achievements sync with
them, as in Hydra.

### Saves

Once you choose a folder, Hydra+ takes a snapshot of a game's saves each time it
closes, and every 30 minutes while it runs if they changed. The newest 10 stay,
and older ones thin out: the last one of each hour, day, week, month and year.
You can change every number, for all games or for one, or keep all.
Snapshots you take yourself, with the button or `Ctrl + F9` in a game, stay until
you delete them.

To share saves, put the folder in Syncthing and open it in Hydra+ on the other
device. Before a game starts, the newest save is put in place. If you played on
both, Hydra+ asks which one to continue.

If a game uses Hydra Cloud saves, those are restored before launch instead.

Not covered: emulator saves, and saves kept in the Windows registry. Games you
added by hand don't match between devices. Epic's own cloud saves still work.

## Roadmap

**Next**

- Snapshots of emulator saves and memory cards
- Your own key for the snapshot hotkey

**Later**

- Export and import of the library, playtime and settings
- A theme editor

**Not planned**

- A hosted service of its own
- An automatic updater
- Windows and macOS builds

## Problems

Report them [here](https://github.com/aeryl1999/hydraplus/issues), not to the
Hydra team. For security problems, see [SECURITY.md](SECURITY.md).

## License

Hydra's: Apache 2.0 with the Commons Clause ([LICENSE](LICENSE)). You may use,
change and share it, not sell it. [NOTICE](NOTICE) lists the parts under other
licenses.
