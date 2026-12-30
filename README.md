<div align="center">

<img src="resources/icon.png" width="180" alt="Hydra+ icon"/>

# Hydra+

[![Latest downloads](https://img.shields.io/github/downloads/aeryl1999/hydraplus/latest/total?label=Latest%20Downloads&labelColor=27303D&color=0D1117&logo=github)](https://github.com/aeryl1999/hydraplus/releases/latest)
[![Total downloads](https://img.shields.io/github/downloads/aeryl1999/hydraplus/total?label=Total%20Downloads&labelColor=27303D&color=0D1117&logo=github)](https://github.com/aeryl1999/hydraplus/releases)
[![Stable](https://img.shields.io/badge/dynamic/regex?url=https%3A%2F%2Fapi.github.com%2Frepos%2Faeryl1999%2Fhydraplus%2Freleases%2Flatest&search=%22tag_name%22%3A%5Cs*%22hydraplus-%28%5B%5E%22%5D%2B%29%22&replace=%241&label=Stable&labelColor=06599d&color=043b69)](https://github.com/aeryl1999/hydraplus/releases/latest)
[![Build](https://img.shields.io/github/actions/workflow/status/aeryl1999/hydraplus/package.yml?label=Build&labelColor=27303D)](https://github.com/aeryl1999/hydraplus/actions/workflows/package.yml)
[![License](https://img.shields.io/badge/License-Apache_2.0_+_Commons_Clause-0877d2?labelColor=27303D)](LICENSE)

[![Download](https://img.shields.io/badge/Download-1a7f37?style=for-the-badge)](https://github.com/aeryl1999/hydraplus/releases/latest)

</div>

**Hydra+** is a fork of [Hydra Launcher](https://github.com/hydralauncher/hydra)
5.0.4 for Linux and Steam Deck. It adds its own features and stays close to
Hydra.

<sub>Unofficial, and not affiliated with the Hydra team.</sub>

![The library, the saves manager, a game's saves and the Custom Theme settings](docs/screens.jpg)

## Features

- `Autosave` Saves your progress automatically. Customize the folder, timing and limits
- `Saves manager` See and manage every game's saves, also in Big Picture
- `Steam import` Adds your installed games and starts them through Steam
- `Custom Theme` Set your own background and achievement sound, with no CSS
- `No analytics` Sends no usage analytics
- `No Hydra Cloud ads` No checkout, gifts or upgrade prompts
- `Side by side` Installs beside the official Hydra

<details>
<summary><b>Features from Hydra</b></summary>

- Game catalogue and library
- Downloads and torrents
- Big Picture with a controller
- Achievements and profiles
- Emulators and Epic games
- Themes

</details>

## Install

| System | How |
|---|---|
| **Steam Deck** | In Desktop Mode, make the `.AppImage` executable and run it. "Add to Steam" shows it in Gaming Mode. |
| **CachyOS, Arch** | `sudo pacman -U hydraplus-*.pkg.tar.zst` |
| **Flatpak** | `flatpak install --user ./hydraplus-*.flatpak` |
| **Debian, Ubuntu** | `sudo apt install ./hydraplus-*-amd64.deb` |

Files are on the [Releases](https://github.com/aeryl1999/hydraplus/releases)
page. There is no updater: install a newer build over the old one.

## Planned features

Work in progress.

- `Proton Manager` Download and manage Proton versions
- `Prefix tools` Delete, recreate or transfer a game's prefix without harming its saves, using Autosave
- `Performance toggles` One click for Mako, OptiScaler and vkBasalt, with frame generation and an FPS cap

Feature requests are welcome.
[Open a request](https://github.com/aeryl1999/hydraplus/issues/new?template=feature_request.md)
with your idea.

## License

Hydra's: Apache 2.0 with the Commons Clause ([LICENSE](LICENSE)). You may use,
change and share it, not sell it. [NOTICE](NOTICE) lists the parts under other
licenses. To build it yourself, see [development](docs/development.md).
