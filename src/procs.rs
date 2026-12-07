//! Watching running programs: which Wine prefixes are busy, whether an installer is
//! running anywhere (started by us or not), and stopping a game's processes.

use crate::scan::{is_installer_name, is_support_program};
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Duration;

/// One running process we could read.
#[derive(Clone, Debug, Default)]
pub struct Proc {
    pub pid: u32,
    /// Lowercased file names of the program and its arguments, with Windows (`C:\…`)
    /// and Linux paths stripped ("setup_game.exe", "wine64-preloader", ...).
    pub names: Vec<String>,
    /// The Wine prefix it runs in (from WINEPREFIX or Proton's STEAM_COMPAT_DATA_PATH).
    pub prefix: Option<PathBuf>,
    /// Set for anything Steam started for a game.
    pub steam_appid: Option<u32>,
    /// The process group, for stopping everything a launch started.
    pub pgid: Option<u32>,
}

impl Proc {
    /// Wine's own programs, or a Windows program (Wine shows its path as the command
    /// line). Having WINEPREFIX set isn't enough: a terminal can have it exported.
    fn is_wine(&self) -> bool {
        self.names.iter().any(|n| {
            n.ends_with(".exe")
                || n.ends_with(".msi")
                || matches!(
                    n.as_str(),
                    "wine" | "wine64" | "wine-preloader" | "wine64-preloader" | "wineserver"
                )
        })
    }

    /// An installer: a setup/install .exe, an Inno Setup or NSIS helper unpacked to Temp
    /// (`is-XXXX.tmp\setup.tmp`), msiexec, a runtime installer, or a GOG/MojoSetup .sh.
    pub fn installer_name(&self) -> Option<&str> {
        self.names
            .iter()
            .find(|n| {
                let stem = n.rsplit_once('.').map_or(n.as_str(), |(s, _)| s);
                let windows = n.ends_with(".exe") || n.ends_with(".msi") || n.ends_with(".tmp");
                (windows && (is_installer_name(stem) || is_support_program(stem)))
                    || (n.ends_with(".tmp") && self.prefix.is_some())
                    || n.as_str() == "msiexec.exe"
                    || n.contains("mojosetup")
                    || (n.starts_with("gog_") && n.ends_with(".sh"))
            })
            .map(String::as_str)
    }
}

/// What's running right now, as far as Wine and installers go.
#[derive(Clone, Debug, Default)]
pub struct Activity {
    /// Prefixes with any Windows program (or wineserver) running in them.
    pub busy_prefixes: HashSet<PathBuf>,
    /// The first installer found running, for the status bar.
    pub installer: Option<String>,
    /// Steam games with something running.
    pub steam_running: HashSet<u32>,
}

impl Activity {
    pub fn installing(&self) -> bool {
        self.installer.is_some()
    }

    pub fn prefix_busy(&self, prefix: &Path) -> bool {
        self.busy_prefixes.contains(&canonical(prefix))
    }
}

/// Looks at every process of this user once.
pub fn snapshot() -> Activity {
    activity_of(&all())
}

fn activity_of(procs: &[Proc]) -> Activity {
    let mut a = Activity::default();
    for p in procs {
        if let Some(prefix) = &p.prefix
            && p.is_wine()
        {
            a.busy_prefixes.insert(canonical(prefix));
        }
        if a.installer.is_none()
            && let Some(name) = p.installer_name()
        {
            a.installer = Some(name.to_string());
        }
        if let Some(id) = p.steam_appid {
            a.steam_running.insert(id);
        }
    }
    a
}

/// Every process we're allowed to read (our own user's), except this launcher.
pub fn all() -> Vec<Proc> {
    let me = std::process::id();
    let Ok(entries) = std::fs::read_dir("/proc") else {
        return Vec::new();
    };
    entries
        .flatten()
        .filter_map(|e| e.file_name().to_str()?.parse::<u32>().ok())
        .filter(|&pid| pid != me)
        .filter_map(read_proc)
        .collect()
}

fn read_proc(pid: u32) -> Option<Proc> {
    let dir = PathBuf::from(format!("/proc/{pid}"));
    let cmdline = std::fs::read(dir.join("cmdline")).ok()?;
    if cmdline.is_empty() {
        return None; // kernel thread or a zombie
    }
    let names = cmdline
        .split(|b| *b == 0)
        .filter(|a| !a.is_empty())
        .map(|a| base_name(&String::from_utf8_lossy(a)))
        .collect();
    let mut p = Proc {
        pid,
        names,
        pgid: read_pgid(&dir),
        ..Default::default()
    };
    // Someone else's processes can't be read; that's fine.
    if let Ok(env) = std::fs::read(dir.join("environ")) {
        let mut compat = None;
        for var in env.split(|b| *b == 0) {
            let var = String::from_utf8_lossy(var);
            if let Some(v) = var.strip_prefix("WINEPREFIX=") {
                p.prefix = Some(PathBuf::from(v));
            } else if let Some(v) = var.strip_prefix("STEAM_COMPAT_DATA_PATH=") {
                compat = Some(PathBuf::from(v).join("pfx"));
            } else if let Some(v) = var.strip_prefix("SteamAppId=") {
                p.steam_appid = v.parse().ok().filter(|id| *id != 0);
            }
        }
        if p.prefix.is_none() {
            p.prefix = compat;
        }
    }
    Some(p)
}

/// Field 5 of /proc/PID/stat. The program name (field 2) is in parentheses and may
/// contain spaces, so count from the last ')'.
fn read_pgid(dir: &Path) -> Option<u32> {
    let stat = std::fs::read_to_string(dir.join("stat")).ok()?;
    let rest = &stat[stat.rfind(')')? + 1..];
    rest.split_whitespace().nth(2)?.parse().ok()
}

/// "C:\\Games\\Foo\\Setup.exe" and "/opt/foo/bar" → "setup.exe", "bar".
fn base_name(arg: &str) -> String {
    arg.rsplit(['/', '\\']).next().unwrap_or(arg).to_lowercase()
}

/// Prefixes are compared by their real path (Proton reaches ours through compat/…/pfx links).
fn canonical(p: &Path) -> PathBuf {
    std::fs::canonicalize(p).unwrap_or_else(|_| p.to_path_buf())
}

/// What a Stop should end.
pub struct StopTarget<'a> {
    /// The process group the launcher started the game in.
    pub pgid: Option<u32>,
    /// A Windows game's prefix, plus the wineserver that runs it.
    pub prefix: Option<&'a Path>,
    pub wineserver: Option<PathBuf>,
    pub steam_appid: Option<u32>,
}

/// Ends a game: asks nicely first, then forces whatever is left after a few seconds.
/// Blocks for up to ~5 seconds, so run it off the UI thread. Returns how many
/// processes were signalled.
pub fn stop(target: &StopTarget) -> usize {
    let prefix = target.prefix.map(canonical);
    let matching = || -> Vec<u32> {
        all()
            .into_iter()
            .filter(|p| {
                target.pgid.is_some_and(|g| p.pgid == Some(g))
                    // Only Wine's own processes: a terminal with WINEPREFIX exported
                    // isn't part of the game.
                    || (prefix.is_some()
                        && p.is_wine()
                        && p.prefix.as_deref().map(canonical) == prefix)
                    || (target.steam_appid.is_some() && p.steam_appid == target.steam_appid)
            })
            .map(|p| p.pid)
            .collect()
    };
    let first = matching();
    signal(&first, "TERM");
    // wineserver -k ends every Windows program in the prefix, including ones that were
    // started by something else (a game's launcher, a crash reporter).
    if let (Some(prefix), Some(server)) = (target.prefix, &target.wineserver) {
        let _ = Command::new(server)
            .arg("-k")
            .env("WINEPREFIX", prefix)
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
    }
    for _ in 0..10 {
        if matching().is_empty() {
            return first.len();
        }
        std::thread::sleep(Duration::from_millis(500));
    }
    signal(&matching(), "KILL");
    first.len()
}

fn signal(pids: &[u32], sig: &str) {
    if pids.is_empty() {
        return;
    }
    let _ = Command::new("kill")
        .arg(format!("-{sig}"))
        .arg("--")
        .args(pids.iter().map(u32::to_string))
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();
}

#[cfg(test)]
mod tests {
    use super::*;

    fn proc_of(args: &[&str], prefix: Option<&str>) -> Proc {
        Proc {
            pid: 1,
            names: args.iter().map(|a| base_name(a)).collect(),
            prefix: prefix.map(PathBuf::from),
            ..Default::default()
        }
    }

    #[test]
    fn spots_installers_by_their_command_line() {
        let setup = proc_of(
            &["Z:\\home\\j\\Downloads\\setup_hollow_knight_1.5.exe"],
            Some("/p/a"),
        );
        assert_eq!(setup.installer_name(), Some("setup_hollow_knight_1.5.exe"));
        // Inno Setup re-runs itself from Temp as a .tmp.
        let inno = proc_of(
            &[
                "C:\\users\\steamuser\\Temp\\is-AB12C.tmp\\game.tmp",
                "/SL5=...",
            ],
            Some("/p/a"),
        );
        assert!(inno.installer_name().is_some());
        let proton = proc_of(
            &[
                "python3",
                "/x/proton",
                "waitforexitandrun",
                "/d/Game Setup.exe",
            ],
            None,
        );
        assert!(proton.installer_name().is_some());
        let redist = proc_of(&["C:\\_CommonRedist\\vcredist_x64.exe", "/q"], Some("/p"));
        assert!(redist.installer_name().is_some());
        let gog = proc_of(&["/bin/bash", "/home/j/Downloads/gog_celeste_2.0.sh"], None);
        assert!(gog.installer_name().is_some());

        // Games, Wine itself and ordinary programs aren't installers.
        assert_eq!(
            proc_of(&["C:\\Games\\Celeste\\Celeste.exe"], Some("/p")).installer_name(),
            None
        );
        assert_eq!(proc_of(&["wineserver"], Some("/p")).installer_name(), None);
        assert_eq!(
            proc_of(&["/usr/bin/firefox", "about:blank"], None).installer_name(),
            None
        );
        assert_eq!(
            proc_of(&["/usr/bin/cp", "a.tmp", "b"], None).installer_name(),
            None
        );
    }

    #[test]
    fn collects_busy_prefixes_and_steam_games() {
        let tmp = std::env::temp_dir().join(format!("sgl-procs-{}", std::process::id()));
        std::fs::create_dir_all(tmp.join("pfx")).unwrap();
        let pfx = tmp.join("pfx");
        let mut steam = proc_of(&["/s/common/Game/game.x86_64"], None);
        steam.steam_appid = Some(413150);
        let procs = vec![
            proc_of(&["C:\\Games\\Celeste.exe"], pfx.to_str()),
            proc_of(&["/usr/bin/bash"], Some("/not/wine/just/env")),
            steam,
        ];
        let a = activity_of(&procs);
        assert!(a.prefix_busy(&pfx));
        assert!(!a.prefix_busy(Path::new("/not/wine/just/env")));
        assert!(!a.installing());
        assert!(a.steam_running.contains(&413150));
        let _ = std::fs::remove_dir_all(tmp);
    }

    #[test]
    fn stop_ends_the_games_wine_processes_but_not_a_shell_in_the_same_prefix() {
        use std::os::unix::process::CommandExt;
        let pfx = std::env::temp_dir().join(format!("sgl-stop-{}", std::process::id()));
        std::fs::create_dir_all(&pfx).unwrap();
        let spawn = |argv0: &str, own_group: bool| {
            let mut c = Command::new("bash");
            c.args(["-c", &format!("exec -a '{argv0}' sleep 30")])
                .env("WINEPREFIX", &pfx);
            if own_group {
                c.process_group(0);
            }
            c.spawn().unwrap()
        };
        let mut game = spawn(r"C:\Games\Celeste\Celeste.exe", true);
        let mut shell = spawn("bash", true);
        std::thread::sleep(Duration::from_millis(200));
        stop(&StopTarget {
            pgid: None,
            prefix: Some(&pfx),
            wineserver: None,
            steam_appid: None,
        });
        assert!(
            game.try_wait().unwrap().is_some(),
            "the game is still running"
        );
        assert!(shell.try_wait().unwrap().is_none(), "the shell was killed");
        let _ = shell.kill();
        let _ = shell.wait();
        let _ = std::fs::remove_dir_all(pfx);
    }

    #[test]
    fn reads_this_systems_processes() {
        // Our own parent (cargo/the shell) is always there.
        let procs = all();
        assert!(!procs.is_empty());
        assert!(procs.iter().all(|p| p.pid != std::process::id()));
        assert!(procs.iter().any(|p| p.pgid.is_some()));
    }
}
