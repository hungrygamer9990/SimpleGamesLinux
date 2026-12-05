//! System software the launcher relies on, and installing it with the distro's package manager.

use std::path::PathBuf;
use std::process::Command;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Pm {
    Pacman,
    Apt,
    Dnf,
    Zypper,
}

#[derive(Clone, Debug)]
pub struct Distro {
    pub name: String,
    pub pm: Option<Pm>,
}

pub fn detect_distro() -> Distro {
    let text = std::fs::read_to_string("/etc/os-release").unwrap_or_default();
    let field = |key: &str| {
        text.lines()
            .find_map(|l| l.strip_prefix(&format!("{key}=")))
            .map(|v| v.trim_matches('"').to_string())
            .unwrap_or_default()
    };
    let name = Some(field("PRETTY_NAME"))
        .filter(|n| !n.is_empty())
        .unwrap_or_else(|| "Linux".into());
    let ids = format!("{} {}", field("ID"), field("ID_LIKE")).to_lowercase();
    let pm = if ids.contains("arch") {
        Some(Pm::Pacman)
    } else if ids.contains("debian") || ids.contains("ubuntu") {
        Some(Pm::Apt)
    } else if ids.contains("fedora") || ids.contains("rhel") {
        Some(Pm::Dnf)
    } else if ids.contains("suse") {
        Some(Pm::Zypper)
    } else if which("pacman").is_some() {
        Some(Pm::Pacman)
    } else if which("apt-get").is_some() {
        Some(Pm::Apt)
    } else if which("dnf").is_some() {
        Some(Pm::Dnf)
    } else if which("zypper").is_some() {
        Some(Pm::Zypper)
    } else {
        None
    };
    Distro { name, pm }
}

#[derive(Clone, Debug)]
pub struct Dep {
    pub name: &'static str,
    pub command: &'static str,
    pub why: &'static str,
    pub present: bool,
}

pub fn check() -> Vec<Dep> {
    [
        (
            "Wine",
            "wine",
            "Runs Windows games when no Proton is installed",
        ),
        (
            "Winetricks",
            "winetricks",
            "Installs Windows components (DirectX, .NET, Visual C++) into a game's prefix",
        ),
        (
            "umu-launcher",
            "umu-run",
            "Runs Proton outside Steam the way Steam does (recommended)",
        ),
        ("Python 3", "python3", "Proton's launch script needs it"),
    ]
    .into_iter()
    .map(|(name, command, why)| Dep {
        name,
        command,
        why,
        present: which(command).is_some(),
    })
    .collect()
}

/// The package that provides a command, if this distro has one.
pub fn package_for(pm: Pm, command: &str) -> Option<&'static str> {
    Some(match (pm, command) {
        (_, "wine") => "wine",
        (_, "winetricks") => "winetricks",
        (Pm::Pacman, "umu-run") => "umu-launcher",
        (Pm::Dnf, "umu-run") => "umu-launcher",
        (Pm::Pacman, "python3") => "python",
        (_, "python3") => "python3",
        _ => return None,
    })
}

/// A command that installs `packages` as root through pkexec (a graphical password prompt).
/// Each package is tried on its own so one missing package doesn't stop the rest.
pub fn install_command(pm: Pm, packages: &[&str]) -> Result<Command, String> {
    let one = match pm {
        Pm::Pacman => "pacman -S --needed --noconfirm",
        Pm::Apt => "DEBIAN_FRONTEND=noninteractive apt-get install -y",
        Pm::Dnf => "dnf install -y",
        Pm::Zypper => "zypper --non-interactive install",
    };
    let mut script = String::new();
    if pm == Pm::Apt {
        script.push_str("apt-get update || true; ");
    }
    script.push_str("failed=''; ");
    for p in packages {
        script.push_str(&format!("{one} {p} || failed=\"$failed {p}\"; "));
    }
    script.push_str("if [ -n \"$failed\" ]; then echo \"Could not install:$failed\"; exit 1; fi");
    if which("pkexec").is_none() {
        return Err(format!(
            "pkexec isn't available. Run this in a terminal instead:\nsudo sh -c '{script}'"
        ));
    }
    let mut cmd = Command::new("pkexec");
    cmd.args(["sh", "-c", &script]);
    Ok(cmd)
}

/// Finds a program on PATH.
pub fn which(command: &str) -> Option<PathBuf> {
    let path = std::env::var_os("PATH")?;
    std::env::split_paths(&path)
        .map(|dir| dir.join(command))
        .find(|p| is_executable(p))
}

fn is_executable(p: &std::path::Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    std::fs::metadata(p).is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn maps_packages() {
        assert_eq!(package_for(Pm::Pacman, "umu-run"), Some("umu-launcher"));
        assert_eq!(package_for(Pm::Apt, "umu-run"), None);
        assert_eq!(package_for(Pm::Pacman, "python3"), Some("python"));
        assert_eq!(package_for(Pm::Dnf, "wine"), Some("wine"));
        assert!(which("sh").is_some());
        assert!(which("definitely-not-a-command-xyz").is_none());
    }
}
