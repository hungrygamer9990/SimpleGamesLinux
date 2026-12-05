<p align="center"><img src="assets/simplegameslinux.svg" width="96" alt=""></p>

# SimpleGamesLinux

A simple launcher for all your games on Linux: Windows `.exe` games through Proton or Wine, native Linux games and your Steam library, in one place. It finds your games, sets up the software they need and grabs cover art for them.

## Install

```bash
git clone https://github.com/hungrygamer9990/SimpleGamesLinux.git
cd SimpleGamesLinux
./install.sh
```

That's it. Open **SimpleGamesLinux** from your app menu.

`install.sh` works out your distro (Arch, Debian/Ubuntu, Fedora or openSUSE) and installs Wine, winetricks, umu-launcher and Python with your package manager. If it needs to, it also installs Rust into `~/.cargo`. Then it builds the launcher and adds it to your app menu. Run it as your normal user. It asks for your password when it needs it.

| Command | What it does |
| --- | --- |
| `git pull && ./install.sh` | Update to the latest version |
| `./install.sh --no-deps` | Install without touching system packages |
| `./install.sh --uninstall` | Remove the launcher (your library and prefixes stay) |

## What it does

- **Finds your games.** On start (or when you press Scan) it looks in `~/Games`, `~/GOG Games`, Lutris/Heroic folders, `~/.wine`, Bottles prefixes and your Steam libraries, plus any folders you add in Settings.
- **Watches Downloads.** When a new `setup*.exe` or installer appears in Downloads, it asks once: *Install?* If you say yes, the installer runs in its own Windows prefix and the game lands in your library when it's done. Other `.exe` files get an "Add to library?" prompt. Either way you're asked only once per file.
- **Runs anything.** Add any Windows `.exe` or Linux program (binary, AppImage, `.sh`) with **Add game**.
- **Uses Proton Experimental by default** for Windows games, if Steam has it installed. Otherwise it uses the newest GE-Proton, and Wine after that. You can pick a different tool for each game in its Properties.
- **Updates tab.** Install or update Proton Experimental through Steam, download the latest GE-Proton with one click (checksum-verified), remove old versions, and install missing system packages.
- **Cover art.** It looks the game up on the Steam store by name. If nothing matches, it uses an icon or cover image in the game's folder, then the icon inside the `.exe`. Right-click a game to pick your own art.
- **Per-game extras.** Right-click → Properties for launch options, winetricks (DirectX, .NET, Visual C++), the game's log, and its folder.
- Tracks how long you've played each game.

## Good to know

- Each Windows game gets its own prefix in `~/.local/share/simplegameslinux/prefixes/`, so one game's fixes never break another. Games found inside an existing prefix (`~/.wine`, Bottles, Lutris) keep using that prefix.
- If [umu-launcher](https://github.com/Open-Wine-Components/umu-launcher) is installed, Proton runs inside Steam's runtime, the same way Steam runs it. That's the most reliable way to use Proton Experimental outside Steam. On Debian/Ubuntu it isn't in the repos; get it from its releases page.
- Proton Experimental is only distributed through Steam. Without Steam, use GE-Proton from the Updates tab.
- Logs from each game's last run are in `~/.local/share/simplegameslinux/logs/`.

## Building by hand

Needs Rust 1.95 or newer.

```bash
cargo build --release
./target/release/simplegameslinux
```

`cargo test` runs the unit tests.
