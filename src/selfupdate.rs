//! Keeping SimpleGamesLinux itself up to date from its GitHub releases.
//!
//! Each release has a precompiled tarball and a SHA256SUMS file (see
//! .github/workflows/release.yml). Updating downloads the tarball, checks it, takes the
//! `simplegameslinux` program out of it and swaps it in for the one that's running.
//! Linux keeps the running program working until it exits, so a restart finishes it.

use crate::net;
use serde::Deserialize;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};

const LATEST: &str =
    "https://api.github.com/repos/hungrygamer9990/SimpleGamesLinux/releases/latest";
const PROGRAM: &str = "simplegameslinux";

#[derive(Clone, Debug)]
pub struct AppRelease {
    /// "v1.1"
    pub tag: String,
    pub tarball_url: String,
    pub size: u64,
    pub sums_url: Option<String>,
    /// The release's GitHub page, for "What's new".
    pub page: String,
}

impl AppRelease {
    pub fn is_newer(&self) -> bool {
        newer(&self.tag, env!("CARGO_PKG_VERSION"))
    }
}

/// How this copy was installed, which decides whether it can update itself.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum InstallKind {
    /// install.sh put it in your home folder: it can replace itself.
    Home(PathBuf),
    /// From the Snap Store, which updates it.
    Snap,
    /// Somewhere system-wide (a distro or AUR package): that package manager updates it.
    System(PathBuf),
    /// Running from a cargo build folder.
    Dev,
}

impl InstallKind {
    pub fn detect(exe: &Path, home: &Path) -> InstallKind {
        if std::env::var_os("SNAP").is_some() || exe.starts_with("/snap") {
            InstallKind::Snap
        } else if exe.components().any(|c| c.as_os_str() == "target") {
            InstallKind::Dev
        } else if exe.starts_with(home) {
            InstallKind::Home(exe.to_path_buf())
        } else {
            InstallKind::System(exe.to_path_buf())
        }
    }

    /// Why this copy can't update itself, if it can't.
    pub fn why_not(&self) -> Option<String> {
        match self {
            InstallKind::Home(_) => None,
            InstallKind::Snap => {
                Some("Installed from the Snap Store, which keeps it up to date.".into())
            }
            InstallKind::System(p) => Some(format!(
                "Installed system-wide ({}), so your package manager updates it.",
                p.display()
            )),
            InstallKind::Dev => Some(
                "Running from a development build: update with git pull and cargo build.".into(),
            ),
        }
    }
}

#[derive(Deserialize)]
struct GhRelease {
    tag_name: String,
    html_url: String,
    #[serde(default)]
    draft: bool,
    #[serde(default)]
    prerelease: bool,
    assets: Vec<GhAsset>,
}

#[derive(Deserialize)]
struct GhAsset {
    name: String,
    size: u64,
    browser_download_url: String,
}

pub fn fetch_latest() -> Result<AppRelease, String> {
    let rel: GhRelease = net::get_json(LATEST)?;
    pick(rel)
}

fn pick(rel: GhRelease) -> Result<AppRelease, String> {
    if rel.draft || rel.prerelease {
        return Err("the newest release isn't final yet".into());
    }
    let tarball = rel
        .assets
        .iter()
        .find(|a| a.name.ends_with("-x86_64-linux.tar.gz"))
        .ok_or_else(|| format!("{} has no download for 64-bit Linux", rel.tag_name))?;
    Ok(AppRelease {
        tag: rel.tag_name.clone(),
        tarball_url: tarball.browser_download_url.clone(),
        size: tarball.size,
        sums_url: rel
            .assets
            .iter()
            .find(|a| a.name == "SHA256SUMS")
            .map(|a| a.browser_download_url.clone()),
        page: rel.html_url,
    })
}

/// "v1.1" > "1.0.0"? Missing parts count as 0.
pub fn newer(tag: &str, current: &str) -> bool {
    let parse = |s: &str| -> Vec<u64> {
        let mut v: Vec<u64> = s
            .trim_start_matches(['v', 'V'])
            .split(['.', '-', '+'])
            .map_while(|p| p.parse().ok())
            .collect();
        v.resize(3, 0);
        v
    };
    parse(tag) > parse(current)
}

/// Downloads `rel`, checks it, and replaces the program at `exe` with the new one.
/// `progress(done, total)` is called as bytes arrive.
pub fn install(rel: &AppRelease, exe: &Path, progress: impl Fn(u64, u64)) -> Result<(), String> {
    use sha2::{Digest, Sha256};
    let dir = exe
        .parent()
        .ok_or("can't tell where the launcher is installed")?;
    let tarball_name = rel.tarball_url.rsplit('/').next().unwrap_or("").to_string();

    // Download into memory: the tarball is a few MB.
    let resp = net::download_agent()
        .get(&rel.tarball_url)
        .call()
        .map_err(|e| format!("download failed: {e}"))?;
    let total = resp.body().content_length().unwrap_or(rel.size);
    let mut reader = resp.into_body().into_reader();
    let mut data = Vec::with_capacity(total as usize);
    let mut buf = vec![0u8; 64 * 1024];
    loop {
        let n = reader
            .read(&mut buf)
            .map_err(|e| format!("download failed: {e}"))?;
        if n == 0 {
            break;
        }
        data.extend_from_slice(&buf[..n]);
        progress(data.len() as u64, total);
    }

    if let Some(url) = &rel.sums_url {
        let sums = net::get_text(url)?;
        let expected = sums
            .lines()
            .filter_map(|l| l.split_once(char::is_whitespace))
            .find(|(_, name)| name.trim().trim_start_matches('*') == tarball_name)
            .map(|(hash, _)| hash.to_lowercase())
            .ok_or("the release's SHA256SUMS doesn't list the download")?;
        let actual: String = Sha256::digest(&data)
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect();
        if expected != actual {
            return Err("the download is corrupted (checksum mismatch), try again".into());
        }
    }

    let program = extract_program(&data)?;
    replace_program(dir, exe, &program)
}

/// The `simplegameslinux` program from a release tarball (it sits in the top folder).
fn extract_program(tar_gz: &[u8]) -> Result<Vec<u8>, String> {
    let mut archive = tar::Archive::new(flate2::read::GzDecoder::new(tar_gz));
    for entry in archive
        .entries()
        .map_err(|e| format!("couldn't read the download: {e}"))?
    {
        let mut entry = entry.map_err(|e| format!("couldn't read the download: {e}"))?;
        let path = entry.path().map_err(|e| e.to_string())?.into_owned();
        let parts: Vec<_> = path.components().collect();
        if parts.len() == 2
            && parts[1].as_os_str() == PROGRAM
            && entry.header().entry_type().is_file()
        {
            let mut bytes = Vec::new();
            entry.read_to_end(&mut bytes).map_err(|e| e.to_string())?;
            // Make sure it's a Linux program, not something else by that name.
            if !bytes.starts_with(b"\x7fELF") {
                return Err("the download's program isn't a Linux program".into());
            }
            return Ok(bytes);
        }
    }
    Err("the download doesn't contain the launcher".into())
}

/// Writes the new program next to the old one, then renames it over the old one in one
/// step, so a failure never leaves a half-written launcher.
fn replace_program(dir: &Path, exe: &Path, program: &[u8]) -> Result<(), String> {
    use std::os::unix::fs::PermissionsExt;
    let tmp = dir.join(format!(".{PROGRAM}.update"));
    let result = (|| {
        let mut f = std::fs::File::create(&tmp)
            .map_err(|e| format!("can't write to {}: {e}", dir.display()))?;
        f.write_all(program)
            .map_err(|e| format!("disk write failed: {e}"))?;
        f.sync_all().map_err(|e| e.to_string())?;
        drop(f);
        std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o755))
            .map_err(|e| e.to_string())?;
        std::fs::rename(&tmp, exe).map_err(|e| format!("couldn't replace the launcher: {e}"))
    })();
    if result.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn compares_versions() {
        assert!(newer("v1.1", "1.0.0"));
        assert!(newer("v1.0.1", "1.0.0"));
        assert!(newer("v2", "1.9.9"));
        assert!(!newer("v1.0", "1.0.0"));
        assert!(!newer("v1.0", "1.1.0"));
        assert!(newer("v1.10", "1.9.0"));
    }

    #[test]
    fn picks_the_tarball_and_knows_install_kinds() {
        let json = r#"{"tag_name":"v1.1","html_url":"https://g/r/v1.1","assets":[
            {"name":"SHA256SUMS","size":1,"browser_download_url":"https://x/sums"},
            {"name":"SimpleGamesLinux-v1.1-x86_64-linux.tar.gz","size":5,"browser_download_url":"https://x/t.tar.gz"}]}"#;
        let rel = pick(serde_json::from_str(json).unwrap()).unwrap();
        assert_eq!(rel.tarball_url, "https://x/t.tar.gz");
        assert_eq!(rel.sums_url.as_deref(), Some("https://x/sums"));

        let home = Path::new("/home/joe");
        // Only checks $SNAP when it's set; the test environment doesn't set it.
        if std::env::var_os("SNAP").is_none() {
            assert_eq!(
                InstallKind::detect(Path::new("/home/joe/.local/bin/simplegameslinux"), home),
                InstallKind::Home("/home/joe/.local/bin/simplegameslinux".into())
            );
            assert_eq!(
                InstallKind::detect(Path::new("/usr/bin/simplegameslinux"), home),
                InstallKind::System("/usr/bin/simplegameslinux".into())
            );
            assert_eq!(
                InstallKind::detect(
                    Path::new("/home/joe/sgl/target/release/simplegameslinux"),
                    home
                ),
                InstallKind::Dev
            );
        }
    }

    #[test]
    fn extracts_and_swaps_in_the_new_program() {
        let dir = std::env::temp_dir().join(format!("sgl-selfupdate-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let mut tar_gz = Vec::new();
        {
            let gz = flate2::write::GzEncoder::new(&mut tar_gz, flate2::Compression::fast());
            let mut b = tar::Builder::new(gz);
            for (name, body) in [
                (
                    "SimpleGamesLinux-v1.1-x86_64-linux/install.sh",
                    &b"#!/bin/sh"[..],
                ),
                (
                    "SimpleGamesLinux-v1.1-x86_64-linux/simplegameslinux",
                    &b"\x7fELFnew"[..],
                ),
            ] {
                let mut h = tar::Header::new_gnu();
                h.set_size(body.len() as u64);
                h.set_mode(0o755);
                h.set_cksum();
                b.append_data(&mut h, name, body).unwrap();
            }
            b.into_inner().unwrap().finish().unwrap();
        }
        let program = extract_program(&tar_gz).unwrap();
        assert_eq!(program, b"\x7fELFnew");

        let exe = dir.join("simplegameslinux");
        std::fs::write(&exe, b"\x7fELFold").unwrap();
        replace_program(&dir, &exe, &program).unwrap();
        assert_eq!(std::fs::read(&exe).unwrap(), b"\x7fELFnew");
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(
            std::fs::metadata(&exe).unwrap().permissions().mode() & 0o777,
            0o755
        );
        assert!(!dir.join(".simplegameslinux.update").exists());
        assert!(extract_program(b"garbage").is_err());
        let _ = std::fs::remove_dir_all(dir);
    }
}
