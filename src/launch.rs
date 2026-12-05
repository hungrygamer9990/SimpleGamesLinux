//! Building the commands that start games, installers and winetricks.

use crate::deps::which;
use crate::paths::Paths;
use crate::proton::Resolved;
use std::fs::File;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};

#[derive(Clone)]
pub struct LaunchEnv {
    pub paths: Paths,
    pub steam_root: Option<PathBuf>,
    /// umu-run, if installed. Preferred for Proton: it sets up the Steam runtime
    /// that newer Proton builds (including Experimental) expect.
    pub umu: Option<PathBuf>,
}

/// Runs a Windows program in `prefix` (the folder that holds drive_c).
pub fn windows_command(
    env: &LaunchEnv,
    exe: &Path,
    args: &[String],
    prefix: &Path,
    runner: &Resolved,
    game_id: &str,
) -> Result<Command, String> {
    if let Some(parent) = prefix.parent() {
        std::fs::create_dir_all(parent)
            .map_err(|e| format!("can't create the prefix folder: {e}"))?;
    }
    let mut cmd = match runner {
        Resolved::Proton(proton) if env.umu.is_some() => {
            let mut c = Command::new(env.umu.as_ref().unwrap());
            c.arg(exe).args(args);
            c.env("WINEPREFIX", prefix)
                .env("PROTONPATH", &proton.dir)
                .env("GAMEID", "umu-default")
                .env("STORE", "none");
            c
        }
        Resolved::Proton(proton) => {
            if which("python3").is_none() {
                return Err("Proton needs Python 3. Install it from the Updates tab.".into());
            }
            let compat = compat_dir(env, prefix, game_id)?;
            let mut c = Command::new(proton.script());
            c.arg("waitforexitandrun").arg(exe).args(args);
            c.env("STEAM_COMPAT_DATA_PATH", &compat).env(
                "STEAM_COMPAT_CLIENT_INSTALL_PATH",
                env.steam_root.as_deref().unwrap_or(&env.paths.data),
            );
            c
        }
        Resolved::Wine => {
            let mut c = Command::new("wine");
            c.arg(exe).args(args);
            c.env("WINEPREFIX", prefix);
            c
        }
    };
    if let Some(dir) = exe.parent() {
        cmd.current_dir(dir);
    }
    Ok(cmd)
}

/// Proton wants STEAM_COMPAT_DATA_PATH to be a folder *containing* `pfx`.
/// Our own prefixes are already laid out that way; for others (~/.wine, Bottles, Lutris)
/// we make a folder whose `pfx` is a link to the real prefix.
fn compat_dir(env: &LaunchEnv, prefix: &Path, game_id: &str) -> Result<PathBuf, String> {
    if prefix.file_name().is_some_and(|n| n == "pfx") {
        return Ok(prefix.parent().unwrap_or(prefix).to_path_buf());
    }
    let dir = env.paths.compat.join(game_id);
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    let link = dir.join("pfx");
    if std::fs::symlink_metadata(&link).is_err() {
        std::os::unix::fs::symlink(prefix, &link).map_err(|e| e.to_string())?;
    }
    Ok(dir)
}

/// Runs a Linux game from its own folder.
pub fn native_command(exe: &Path, args: &[String]) -> Command {
    use std::os::unix::fs::PermissionsExt;
    let is_script = exe.extension().is_some_and(|e| e == "sh");
    let executable = std::fs::metadata(exe).is_ok_and(|m| m.permissions().mode() & 0o111 != 0);
    if !executable && !is_script {
        // Downloaded binaries often lose the exec bit; restore it.
        if let Ok(meta) = std::fs::metadata(exe) {
            let mut perms = meta.permissions();
            perms.set_mode(perms.mode() | 0o755);
            let _ = std::fs::set_permissions(exe, perms);
        }
    }
    let mut cmd = if is_script && !executable {
        let mut c = Command::new("sh");
        c.arg(exe);
        c
    } else {
        Command::new(exe)
    };
    cmd.args(args);
    if let Some(dir) = exe.parent() {
        cmd.current_dir(dir);
    }
    cmd
}

/// Asks Steam to start (or install/update) something by steam:// link.
pub fn steam_uri_command(uri: &str) -> Command {
    let mut cmd = if which("steam").is_some() {
        Command::new("steam")
    } else {
        Command::new("xdg-open")
    };
    cmd.arg(uri);
    cmd
}

/// Opens winetricks' window for a game's prefix, using the same Wine the game runs with.
pub fn winetricks_command(prefix: &Path, runner: &Resolved) -> Result<Command, String> {
    if which("winetricks").is_none() {
        return Err("Winetricks isn't installed. Install it from the Updates tab.".into());
    }
    if !prefix.join("drive_c").is_dir() {
        return Err("Start the game once first so its Windows prefix gets created.".into());
    }
    let mut cmd = Command::new("winetricks");
    cmd.arg("--gui").env("WINEPREFIX", prefix);
    if let Resolved::Proton(p) = runner
        && let (Some(wine), Some(server)) = (p.wine_bin("wine"), p.wine_bin("wineserver"))
    {
        cmd.env("WINE", wine).env("WINESERVER", server);
    }
    Ok(cmd)
}

/// Waits until every Windows program in a prefix has exited (installers often
/// hand off to child processes and exit early).
pub fn wait_for_prefix(prefix: &Path, runner: &Resolved) {
    let server = match runner {
        Resolved::Proton(p) => p.wine_bin("wineserver"),
        Resolved::Wine => which("wineserver"),
    };
    if let Some(server) = server {
        let _ = Command::new(server)
            .arg("-w")
            .env("WINEPREFIX", prefix)
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
    }
}

/// Starts a command with its output going to a log file.
pub fn spawn_logged(mut cmd: Command, log: &Path) -> Result<Child, String> {
    if let Some(dir) = log.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    let out = File::create(log).map_err(|e| format!("can't write log: {e}"))?;
    let err = out.try_clone().map_err(|e| e.to_string())?;
    {
        use std::io::Write;
        let mut header = &out;
        let _ = writeln!(header, "$ {cmd:?}\n");
    }
    cmd.stdin(Stdio::null()).stdout(out).stderr(err);
    cmd.spawn().map_err(|e| {
        let program = cmd.get_program().to_string_lossy().to_string();
        if e.kind() == std::io::ErrorKind::NotFound {
            format!("'{program}' isn't installed")
        } else {
            format!("couldn't start {program}: {e}")
        }
    })
}

/// Opens a file or folder in the desktop's default app.
pub fn open_path(path: &Path) {
    let _ = Command::new("xdg-open")
        .arg(path)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn();
}

/// Splits launch options like a shell would for simple cases: spaces separate,
/// quotes group.
pub fn split_args(s: &str) -> Vec<String> {
    let mut args = Vec::new();
    let mut cur = String::new();
    let mut quote: Option<char> = None;
    let mut has = false;
    for c in s.chars() {
        match (quote, c) {
            (Some(q), c) if c == q => quote = None,
            (Some(_), c) => cur.push(c),
            (None, '"' | '\'') => {
                quote = Some(c);
                has = true;
            }
            (None, c) if c.is_whitespace() => {
                if has || !cur.is_empty() {
                    args.push(std::mem::take(&mut cur));
                    has = false;
                }
            }
            (None, c) => cur.push(c),
        }
    }
    if has || !cur.is_empty() {
        args.push(cur);
    }
    args
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn splits_args() {
        assert_eq!(
            split_args(r#"-windowed  -name "Big Joe" ''"#),
            ["-windowed", "-name", "Big Joe", ""]
        );
        assert!(split_args("   ").is_empty());
    }

    #[test]
    fn wine_and_proton_commands() {
        let paths = Paths::new();
        let env = LaunchEnv {
            paths: paths.clone(),
            steam_root: None,
            umu: None,
        };
        let tmp = std::env::temp_dir().join(format!("sgl-launch-{}", std::process::id()));
        let prefix = tmp.join("other-prefix");
        let cmd = windows_command(
            &env,
            Path::new("/g/game.exe"),
            &["-x".into()],
            &prefix,
            &Resolved::Wine,
            "g1",
        )
        .unwrap();
        assert_eq!(cmd.get_program(), "wine");
        assert!(
            cmd.get_envs()
                .any(|(k, v)| k == "WINEPREFIX" && v == Some(prefix.as_os_str()))
        );
        assert_eq!(cmd.get_current_dir(), Some(Path::new("/g")));

        // Proton with a foreign prefix gets a compat folder linking to it.
        let compat = compat_dir(&env, &prefix, "test-compat-link").unwrap();
        assert_eq!(std::fs::read_link(compat.join("pfx")).unwrap(), prefix);
        let own = paths.new_prefix("abc");
        assert_eq!(
            compat_dir(&env, &own, "abc").unwrap(),
            paths.prefixes.join("abc")
        );
        let _ = std::fs::remove_dir_all(compat);
        let _ = std::fs::remove_dir_all(tmp);
    }
}
