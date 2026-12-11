<div align="center">

<img src="assets/simplegameslinux.png" width="104" alt="SimpleGamesLinux icon">

# SimpleGamesLinux

**Every game on your Linux PC, in one library.**

Windows `.exe` games through Proton, native Linux games and your Steam library.<br>
Found automatically, with cover art, launched with one click.

**New in v1.4.1:** automatic mod dependency checker, Skyrim game health check, built-in error log console (F12), and auto-skip in the Collections queue.

**v1.4:** COSMIC-inspired redesign with custom window controls, Skyrim (SE/AE, Legendary, VR) & `.rar` mod support, and native Nexus Mods Collections (free IDM-style browser handoff queue + optional Nexus Premium API auto-downloads, no Vortex needed).

[![Release](https://img.shields.io/github/v/release/hungrygamer9990/SimpleGamesLinux?label=release&color=66c0f4)](https://github.com/hungrygamer9990/SimpleGamesLinux/releases/latest)
[![Linux](https://img.shields.io/badge/platform-Linux-FCC624?logo=linux&logoColor=black)](#install)
[![Proton](https://img.shields.io/badge/Proton-Experimental%20%C2%B7%20GE-1b2838?logo=steam&logoColor=white)](#how-it-runs-games)
[![Rust](https://img.shields.io/badge/built%20with-Rust-b7410e?logo=rust&logoColor=white)](#build-from-source)

[Install](#install) · [Update](#update) · [Uninstall](#uninstall) · [Features](#features) · [Screenshots](#screenshots) · [FAQ](#faq)

<br>

<img src="docs/screenshots/library.png" alt="The SimpleGamesLinux v1.4 library in COSMIC dark theme with custom window controls and mod badges" width="880">

<sub>The games in these screenshots are made up for the demo.</sub>

</div>


## Install

### Option 1: download it ready to run (fastest) *Possibly less up to date 

Grab **`SimpleGamesLinux-v1.0-x86_64-linux.tar.gz`** from the [latest release](https://github.com/hungrygamer9990/SimpleGamesLinux/releases/latest), then:

```bash
tar xzf SimpleGamesLinux-v1.0-x86_64-linux.tar.gz
cd SimpleGamesLinux-v1.0-x86_64-linux
./install.sh
```

Nothing to compile, so it's done in seconds. Needs a 64-bit PC and glibc 2.28 or newer, which any distro from 2019 onwards has.

### Option 2: build from source (updates with one command)

```bash
git clone https://github.com/hungrygamer9990/SimpleGamesLinux.git
cd SimpleGamesLinux
./install.sh
```

Either way, open **SimpleGamesLinux** from your app menu when it's done.

`install.sh` runs as your normal user and asks for your password once, for system packages. It:

1. Installs **Wine, winetricks and Python** with your distro's package manager, plus **umu-launcher** on Arch and Fedora (Debian, Ubuntu and openSUSE don't package it; see the FAQ)
2. From source only: installs **Rust** into `~/.cargo` if you don't already have 1.95 or newer, and **builds** the launcher (a few minutes the first time)
3. Adds it to your **app menu**
4. Downloads **Proton-CachyOS** (Valve's Proton Experimental, built by CachyOS) when umu-launcher is installed, or **GE-Proton** when it isn't, so Windows games work right away

Works on **Arch** (Manjaro, EndeavourOS, CachyOS), **Debian / Ubuntu** (Mint, Pop!_OS), **Fedora** (Nobara) and **openSUSE**. To install without touching system packages, run `./install.sh --no-deps`. To skip the Proton download, add `--no-proton`.

## Update

**Self-updating since v1.1.** When the launcher starts, it checks GitHub for a new release (at most every 6 hours), downloads it, checks its checksum and swaps it in. A **⟳ Restart** button in the status bar starts the new version. You can also check by hand, or turn automatic updates off, under **Updates → SimpleGamesLinux**. Your library and settings carry over.

Still on v1.0 (or older)? Those versions can't update themselves yet. Get v1.1 once, from [Releases](https://github.com/hungrygamer9990/SimpleGamesLinux/releases/latest) or with `./update.sh` below, and from then on it keeps itself up to date.

If you installed from source, you can still update from the terminal:

```bash
cd SimpleGamesLinux
./update.sh
```

`update.sh` pulls the latest version from GitHub, shows what changed and rebuilds. If you already have the latest version, it says so and does nothing.

If you installed a release download, you can also get the newest one from [Releases](https://github.com/hungrygamer9990/SimpleGamesLinux/releases) and run its `./install.sh`.

| Option | What it does |
| --- | --- |
| `./update.sh --deps` | Also re-checks system packages (Wine, winetricks, umu-launcher) |
| `./update.sh --force` | Rebuilds and reinstalls even when nothing changed |

If SimpleGamesLinux is open while it updates, restart it to use the new version. Snap installs are updated by the Snap Store instead.

## Uninstall

```bash
./uninstall.sh
```

Run it from the folder you installed from (the git clone or the unpacked release).

This removes the launcher and its menu entry. Your library, each game's Windows prefix and your saves are kept, so reinstalling picks up where you left off.

To delete everything, saves included:

```bash
./uninstall.sh --purge
```

It asks you to type `yes` first. Your games themselves (`~/Games`, Steam, `~/.wine`) and any GE-Proton builds are never touched. After uninstalling, you can delete the `SimpleGamesLinux` folder too.

## Features

<table>
<tr>
<td width="50%" valign="top">

### 🔎 Finds your games
Scans `~/Games`, `~/GOG Games`, Lutris and Heroic folders, `~/.wine`, Bottles and every Steam library. It picks out each game's real executable and skips uninstallers, crash reporters and redistributables.

</td>
<td width="50%" valign="top">

### 📥 Watches your Downloads
Download a `setup.exe` and it asks once: **Install?** The installer runs in its own Windows prefix, and the game appears in your library when it finishes. It looks inside folders too (up to four levels down), so an unzipped game or a GOG installer in its own folder gets an *Add to library?* or *Install?* prompt. It never offers uninstallers or the DirectX and Visual C++ setups that games ship with. While any installer is running, even one you started yourself or a game's own setup, it waits: no prompts pop up over it and its prefix isn't scanned until it's done.

</td>
</tr>
<tr>
<td valign="top">

### 🍷 Proton Experimental by default
Windows games run with Valve's newest Proton, through [umu-launcher](https://github.com/Open-Wine-Components/umu-launcher) when it's installed, the same way Steam runs it. No Steam? [Proton-CachyOS](https://github.com/CachyOS/proton-cachyos), a build of the same Proton Experimental, is downloaded for you. You can switch any game to GE-Proton, another Proton build or Wine.

</td>
<td valign="top">

### ⬆️ One-click Proton updates
The **Updates** tab updates Proton Experimental through Steam, downloads the newest Proton-CachyOS and GE-Proton (checksum-verified) and removes old builds. It also installs any missing system packages.

</td>
</tr>
<tr>
<td valign="top">

### 🖼️ Cover art, automatically
It looks each game up on the Steam store by name. If that doesn't find it, it uses a cover or icon from the game's folder, then the icon inside the `.exe`. Right-click a game to choose your own.

</td>
<td valign="top">

### ⚙️ Per-game control
Launch options, which Proton to use, **winetricks** for DirectX, .NET and Visual C++, the game's log and folder, and playtime tracking, all under right-click → Properties.

</td>
</tr>
<tr>
<td valign="top">

### 💾 Brings your saves along
Played a game before through Steam, `~/.wine`, Bottles, Lutris or Heroic? After its first run here, the launcher finds that game's saves in your other prefixes, matching folders by the game's name or its developer, and offers to copy them over. Whatever was already there is kept as a backup. **Properties → Find saves** searches again any time. *New in v1.1.*

</td>
<td valign="top">

### 🔄 Updates itself
When it starts, the launcher checks for a new release, downloads it, verifies its checksum and swaps it in. Click **Restart** and you're on the new version. No terminal, no revisiting GitHub. Turn it off under **Updates → SimpleGamesLinux**. *New in v1.1.*

</td>
</tr>
<tr>
<td valign="top">

### 🔧 Mods for Stardew Valley & Skyrim (SE/AE, Legendary, VR)
Have Stardew Valley or Skyrim in your library and a **Mods** tab shows up alongside a **Moddable Games Library** grid and top switcher. Download and install **SMAPI** or **SKSE64 / SKSE / SKSEVR** with one click when ready (no framework ships bundled), drop `.zip`, `.7z`, `.rar` files or folders in, toggle mods without deleting them, and manage Skyrim's **Plugins & Load Order (`plugins.txt`)**.

</td>
<td valign="top">

### 📦 Nexus Collections (No Vortex Needed)
Install Nexus Mods Collections right inside **Mods → Collections**. Free accounts work with no API key using an **Game store esque-style browser queue** (hands off once each download starts in `~/Downloads`, opens the next mod immediately, and applies **FOMOD** presets). Nexus Premium API keys enable one-click automatic queue downloads with live progress and **Cancel All**, plus an 18+ confirmation prompt for adult collections.

</td>
</tr>
<tr>
<td valign="top">

### ⏹️ Stop a game
A game froze or won't close? Right-click it → **Stop**. It ends the game and everything it started (launchers, the Wine processes in its prefix), asking nicely first and forcing it after a few seconds. Works for Steam games too.

</td>
<td valign="top">

### 🖥️ COSMIC dark theme & window controls
Layered dark surfaces, teal accents, pill navigation, hover action pills (`Mods`), and custom client-side minimize/maximize/close window controls with edge resizing.

</td>
</tr>
</table>

## Screenshots

<table>
<tr>
<td width="50%"><img src="docs/screenshots/mods-library.png" alt="Moddable Games Library showing installed moddable games (Skyrim SE and Stardew Valley)"></td>
<td width="50%"><img src="docs/screenshots/mods.png" alt="Spacious two-column Mods workspace for Skyrim SE with SKSE64 Mod Activation Center, Drag & Drop (.zip, .7z, .rar), Installed Mods list, Plugins & Load Order, and Collections"></td>
</tr>
<tr>
<td align="center"><sub><b>Moddable Games Library.</b> Click-through grid showing only installed games with mod support.</sub></td>
<td align="center"><sub><b>Mods Workspace.</b> One-click SKSE/SMAPI setup, Drag &amp; Drop (.zip/.7z/.rar), Installed Mods &amp; Plugins.</sub></td>
</tr>
<tr>
<td><img src="docs/screenshots/collections.png" alt="Nexus Mods Collections manager showing Nexus Premium active status, FOMOD preset tags, progress bar, Pause Queue, and Cancel All"></td>
<td><img src="docs/screenshots/install-prompt.png" alt="Prompt offering to install a setup .exe found in Downloads"></td>
</tr>
<tr>
<td align="center"><sub><b>Collections (No Vortex Needed).</b> Free IDM-style browser queue or Nexus Premium auto-downloads + Cancel All.</sub></td>
<td align="center"><sub><b>Installer prompt.</b> Detects new installers in Downloads and sets up an isolated prefix.</sub></td>
</tr>
<tr>
<td><img src="docs/screenshots/properties.png" alt="Game properties: name, launch options, Proton version, winetricks, cover art"></td>
<td><img src="docs/screenshots/updates.png" alt="Updates tab: SimpleGamesLinux v1.4.0, Proton Experimental, Proton-CachyOS, GE-Proton"></td>
</tr>
<tr>
<td align="center"><sub><b>Properties.</b> Launch options, Proton version, winetricks, saves, custom art, and logs.</sub></td>
<td align="center"><sub><b>Updates.</b> Self-updates, Proton Experimental, Proton-CachyOS, GE-Proton, and system packages.</sub></td>
</tr>
<tr>
<td><img src="docs/screenshots/settings.png" alt="Settings tab: default compatibility tool, scan options, Nexus Mods API key"></td>
<td><img src="docs/screenshots/stop-menu.png" alt="Right-click menu on a running game with Stop at the top"></td>
</tr>
<tr>
<td align="center"><sub><b>Settings.</b> Default Proton, scanning, Nexus API key, and folder locations.</sub></td>
<td align="center"><sub><b>Stop.</b> Ends a running game and everything it started.</sub></td>
</tr>
</table>

## How it runs games

| Game | How it's launched |
| --- | --- |
| Windows `.exe` | Proton Experimental → newest Proton-CachyOS (needs umu-launcher) → newest GE-Proton → any Proton → Wine, whichever is installed first in that order (or the one you pick) |
| Linux binary, AppImage or `.sh` | Run directly from its own folder (GOG's `start.sh` is used when present) |
| Steam game | Handed to Steam, so your Steam settings apply |

- **One prefix per game.** Each Windows game gets its own prefix in `~/.local/share/simplegameslinux/prefixes/`, so one game's tweaks can't break another. Games found inside an existing prefix (`~/.wine`, Bottles, Lutris) keep using that one.
- **Brings your saves along.** After a Windows game's first run, it looks for that game's saves in your other prefixes (Steam's Proton, `~/.wine`, Bottles, Lutris, Heroic), matching folders by the game's name or its developer, and offers to copy them over. Anything already there is kept as a backup. **Properties → Find saves** searches again any time.
- **Logs for every run.** Each launch of a non-Steam game writes a log you can open from Properties.

| What | Where |
| --- | --- |
| Library and settings | `~/.local/share/simplegameslinux/library.json` |
| Windows prefixes | `~/.local/share/simplegameslinux/prefixes/` |
| Game logs | `~/.local/share/simplegameslinux/logs/` |
| Cover art | `~/.cache/simplegameslinux/art/` |
| Proton-CachyOS and GE-Proton downloads | Steam's `compatibilitytools.d` (so Steam can use them too) |

## FAQ

<details>
<summary><b>Do I need Steam?</b></summary>

No. Proton Experimental only comes through Steam, so without Steam the launcher uses Proton-CachyOS (the same Proton, built by CachyOS) or GE-Proton, both downloaded from the **Updates** tab, and `install.sh` downloads one for you. If you have none of them, games run with Wine.
</details>

<details>
<summary><b>A game won't start. What now?</b></summary>

Right-click it → **Properties** → **Open log** to see what went wrong. Common fixes:
- Pick a different Proton version under **Run with**. GE-Proton often fixes games that Proton Experimental doesn't.
- Use **Winetricks** to install what the game is missing (`vcrun2022`, `d3dcompiler_47`, `dotnet48`...).
- Install umu-launcher (**Updates** tab) so Proton runs in Steam's runtime.
</details>

<details>
<summary><b>A game is missing from my library.</b></summary>

Press **Scan**, add its folder under **Settings → Your extra folders**, or use **Add game** to pick its `.exe` or Linux binary directly. Games in Downloads are asked about only once; **Settings → Ask again about Downloads files** brings back the prompts you skipped.
</details>

<details>
<summary><b>It picked the wrong cover art.</b></summary>

Right-click the game → **Choose cover art…** to use any image, or rename the game in Properties and it looks again.
</details>

<details>
<summary><b>Arch: wine didn't install.</b></summary>

Arch's `wine` package needs the `[multilib]` repo. Enable it in `/etc/pacman.conf` and run `./install.sh` again. Proton works without it.
</details>

<details>
<summary><b>umu-launcher isn't available on Debian/Ubuntu.</b></summary>

It isn't in their repos. Grab the `.deb` from [umu-launcher's releases](https://github.com/Open-Wine-Components/umu-launcher/releases). Without it, GE-Proton and Steam's Proton still run directly, but Proton-CachyOS isn't used by default because it's built for Steam's runtime, which umu provides.
</details>

<details>
<summary><b>Stardew Valley mods don't load when I start it from Steam.</b></summary>

On Linux, installing SMAPI makes Steam start it automatically. If Steam runs the Windows version through Proton, the **Mods** tab shows a line to paste into Stardew Valley's launch options in Steam (it has a **Copy** button). Games you start from SimpleGamesLinux need nothing: it starts SMAPI for you, and **Start without mods** in the Mods tab starts the plain game.
</details>

<details>
<summary><b>What does it change on my system?</b></summary>

Only the packages `install.sh` installs. Everything else (the launcher, its menu entry, prefixes, art) lives in your home folder. `./uninstall.sh` removes the launcher, and `./uninstall.sh --purge` removes its data too.
</details>
Note Early Builds are AI gen but going forward are coded by humans 
I plan to add a Fortnite install checklist to get computers ready to play Fortnight as well as native mod support.
**Not affiliated with Epic Games**

## Build from source

Needs Rust 1.95 or newer.

```bash
cargo build --release
./target/release/simplegameslinux
cargo test
```

Written in Rust with [egui](https://github.com/emilk/egui).

### Trademarks
Linux® is the registered trademark of Linus Torvalds in the U.S. and other countries. Steam and Proton are trademarks of Valve Corporation. Rust and the Rust logo are trademarks of the Rust Foundation. Stardew Valley is a trademark of ConcernedApe LLC. SimpleGamesLinux is an independent hobby project and is not affiliated with, endorsed by, or sponsored by Linus Torvalds, the Linux Foundation, Valve Corporation, Epic Games, the Rust Foundation, Vortex, ZeniMax Media, or ConcernedApe.

This launcher is not intended to subvert or circumvent copyright law. No features will be added to aid in such manners. 
