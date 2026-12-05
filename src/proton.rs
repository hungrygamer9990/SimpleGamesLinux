//! Finding Proton builds, choosing one, and installing GE-Proton updates.

use crate::model::RunnerChoice;
use crate::net;
use serde::Deserialize;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};

/// Steam's app id for Proton Experimental (installing it goes through Steam).
pub const PROTON_EXPERIMENTAL_APPID: u32 = 1493710;
const GE_RELEASES: &str =
    "https://api.github.com/repos/GloriousEggroll/proton-ge-custom/releases/latest";

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum ProtonKind {
    Experimental,
    Ge,
    Valve,
    Other,
}

#[derive(Clone, Debug)]
pub struct ProtonInstall {
    /// Folder name, used to refer to it in settings.
    pub name: String,
    pub dir: PathBuf,
    pub kind: ProtonKind,
    /// From the `version` file, when there is one.
    pub version: Option<String>,
    /// Ours or the user's compatibilitytools.d (not Steam-managed, not system-wide).
    pub removable: bool,
}

impl ProtonInstall {
    pub fn script(&self) -> PathBuf {
        self.dir.join("proton")
    }

    /// Proton's own wine binaries (files/ in Proton 5.13+, dist/ before that).
    pub fn wine_bin(&self, name: &str) -> Option<PathBuf> {
        ["files/bin", "dist/bin"]
            .iter()
            .map(|d| self.dir.join(d).join(name))
            .find(|p| p.is_file())
    }
}

/// Everything installed, best first: Proton Experimental, then GE-Proton newest first,
/// then Valve's numbered releases newest first.
pub fn detect(steam_roots: &[PathBuf], own_tools: &Path) -> Vec<ProtonInstall> {
    let mut found: Vec<ProtonInstall> = Vec::new();
    let mut add = |dir: PathBuf, removable: bool| {
        if !dir.join("proton").is_file() {
            return;
        }
        let Some(name) = dir.file_name().map(|n| n.to_string_lossy().to_string()) else {
            return;
        };
        if found.iter().any(|p| p.name == name) {
            return;
        }
        let lower = name.to_lowercase();
        let kind = if lower.contains("experimental") {
            ProtonKind::Experimental
        } else if lower.contains("ge-proton")
            || lower.contains("proton-ge")
            || lower.contains("-ge-")
        {
            ProtonKind::Ge
        } else if lower.starts_with("proton ") {
            ProtonKind::Valve
        } else {
            ProtonKind::Other
        };
        let version = std::fs::read_to_string(dir.join("version"))
            .ok()
            .map(|v| v.split_whitespace().last().unwrap_or("").to_string())
            .filter(|v| !v.is_empty());
        found.push(ProtonInstall {
            name,
            dir,
            kind,
            version,
            removable,
        });
    };

    for root in steam_roots {
        for lib in crate::steam::library_folders(root) {
            for dir in subdirs(&lib.join("steamapps/common")) {
                add(dir, false);
            }
        }
        for dir in subdirs(&root.join("compatibilitytools.d")) {
            add(dir, true);
        }
    }
    for dir in subdirs(own_tools) {
        add(dir, true);
    }
    for dir in subdirs(Path::new("/usr/share/steam/compatibilitytools.d")) {
        add(dir, false);
    }

    found.sort_by(|a, b| {
        a.kind
            .cmp(&b.kind)
            .then_with(|| version_key(&b.name).cmp(&version_key(&a.name)))
    });
    found
}

/// Numbers in a name, for sorting "GE-Proton10-3" before "GE-Proton9-27".
fn version_key(name: &str) -> Vec<u64> {
    name.split(|c: char| !c.is_ascii_digit())
        .filter_map(|s| s.parse().ok())
        .collect()
}

/// What will actually run a Windows game.
#[derive(Clone, Debug)]
pub enum Resolved {
    Proton(ProtonInstall),
    Wine,
}

impl Resolved {
    pub fn label(&self) -> String {
        match self {
            Resolved::Proton(p) => p.name.clone(),
            Resolved::Wine => "System Wine".into(),
        }
    }
}

/// Picks the tool for a game: its own choice, else the default, else the best available.
pub fn resolve(
    game_choice: &RunnerChoice,
    default: &RunnerChoice,
    installs: &[ProtonInstall],
    wine_available: bool,
) -> Option<Resolved> {
    let pick = |choice: &RunnerChoice| -> Option<Resolved> {
        match choice {
            RunnerChoice::Auto => None,
            RunnerChoice::Wine => wine_available.then_some(Resolved::Wine),
            RunnerChoice::Proton(name) => installs
                .iter()
                .find(|p| &p.name == name)
                .cloned()
                .map(Resolved::Proton),
        }
    };
    pick(game_choice)
        .or_else(|| pick(default))
        .or_else(|| installs.first().cloned().map(Resolved::Proton))
        .or_else(|| wine_available.then_some(Resolved::Wine))
}

/// Where new GE-Proton builds go: Steam's compatibilitytools.d (so Steam can use them too),
/// or our own folder if Steam isn't installed.
pub fn ge_install_dir(steam_roots: &[PathBuf], own_tools: &Path) -> PathBuf {
    steam_roots
        .first()
        .map(|r| r.join("compatibilitytools.d"))
        .unwrap_or_else(|| own_tools.to_path_buf())
}

#[derive(Clone, Debug)]
pub struct GeRelease {
    pub tag: String,
    pub tarball_url: String,
    pub size: u64,
    pub checksum_url: Option<String>,
}

#[derive(Deserialize)]
struct GhRelease {
    tag_name: String,
    assets: Vec<GhAsset>,
}

#[derive(Deserialize)]
struct GhAsset {
    name: String,
    size: u64,
    browser_download_url: String,
}

pub fn fetch_latest_ge() -> Result<GeRelease, String> {
    let rel: GhRelease = net::get_json(GE_RELEASES)?;
    pick_ge_assets(rel, std::env::consts::ARCH)
}

fn pick_ge_assets(rel: GhRelease, arch: &str) -> Result<GeRelease, String> {
    let wants_arm = arch == "aarch64";
    let tarball = rel
        .assets
        .iter()
        .find(|a| a.name.ends_with(".tar.gz") && a.name.contains("aarch64") == wants_arm)
        .ok_or_else(|| format!("{} has no download for {arch}", rel.tag_name))?;
    let checksum_name = tarball.name.replace(".tar.gz", ".sha512sum");
    Ok(GeRelease {
        tag: rel.tag_name.clone(),
        tarball_url: tarball.browser_download_url.clone(),
        size: tarball.size,
        checksum_url: rel
            .assets
            .iter()
            .find(|a| a.name == checksum_name)
            .map(|a| a.browser_download_url.clone()),
    })
}

/// Downloads, checks and unpacks a GE-Proton release into `dest`.
/// `progress(done, total)` is called as bytes arrive.
pub fn install_ge(
    rel: &GeRelease,
    dest: &Path,
    progress: impl Fn(u64, u64),
) -> Result<PathBuf, String> {
    use sha2::{Digest, Sha512};
    std::fs::create_dir_all(dest).map_err(|e| format!("can't create {}: {e}", dest.display()))?;
    let work = dest.join(format!(".sgl-download-{}", rel.tag));
    let _ = std::fs::remove_dir_all(&work);
    std::fs::create_dir_all(&work).map_err(|e| e.to_string())?;
    let result = (|| {
        let tarball = work.join("proton.tar.gz");
        let resp = net::download_agent()
            .get(&rel.tarball_url)
            .call()
            .map_err(|e| format!("download failed: {e}"))?;
        let total = resp.body().content_length().unwrap_or(rel.size);
        let mut reader = resp.into_body().into_reader();
        let mut file = std::fs::File::create(&tarball).map_err(|e| e.to_string())?;
        let mut hasher = Sha512::new();
        let mut buf = vec![0u8; 256 * 1024];
        let mut done = 0u64;
        loop {
            let n = reader
                .read(&mut buf)
                .map_err(|e| format!("download failed: {e}"))?;
            if n == 0 {
                break;
            }
            file.write_all(&buf[..n])
                .map_err(|e| format!("disk write failed: {e}"))?;
            hasher.update(&buf[..n]);
            done += n as u64;
            progress(done, total);
        }
        drop(file);

        if let Some(url) = &rel.checksum_url {
            let expected = net::get_text(url)?;
            let expected = expected
                .split_whitespace()
                .next()
                .unwrap_or("")
                .to_lowercase();
            let actual: String = hasher
                .finalize()
                .iter()
                .map(|b| format!("{b:02x}"))
                .collect();
            if expected != actual {
                return Err("download is corrupted (checksum mismatch), try again".into());
            }
        }

        unpack_proton(&tarball, &work.join("unpacked"), dest)
    })();
    let _ = std::fs::remove_dir_all(&work);
    result
}

/// Unpacks a Proton .tar.gz into `scratch`, then moves the build folder into `dest`
/// in one step, so a failed unpack never leaves a half-installed Proton behind.
fn unpack_proton(tarball: &Path, scratch: &Path, dest: &Path) -> Result<PathBuf, String> {
    let gz = flate2::read::GzDecoder::new(std::fs::File::open(tarball).map_err(|e| e.to_string())?);
    tar::Archive::new(gz)
        .unpack(scratch)
        .map_err(|e| format!("couldn't unpack: {e}"))?;
    let inner = subdirs(scratch)
        .into_iter()
        .find(|d| d.join("proton").is_file())
        .ok_or("the download doesn't contain a Proton build")?;
    let final_dir = dest.join(inner.file_name().unwrap());
    if final_dir.exists() {
        std::fs::remove_dir_all(&final_dir).map_err(|e| e.to_string())?;
    }
    std::fs::rename(&inner, &final_dir).map_err(|e| e.to_string())?;
    Ok(final_dir)
}

fn subdirs(dir: &Path) -> Vec<PathBuf> {
    std::fs::read_dir(dir)
        .map(|rd| {
            rd.flatten()
                .map(|e| e.path())
                .filter(|p| {
                    p.is_dir()
                        && !p
                            .file_name()
                            .unwrap_or_default()
                            .to_string_lossy()
                            .starts_with('.')
                })
                .collect()
        })
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fake(root: &Path, name: &str) {
        let d = root.join(name);
        std::fs::create_dir_all(&d).unwrap();
        std::fs::write(d.join("proton"), "#!/usr/bin/env python3\n").unwrap();
    }

    #[test]
    fn detects_and_orders_protons() {
        let home = std::env::temp_dir().join(format!("sgl-proton-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&home);
        let steam = home.join("Steam");
        let common = steam.join("steamapps/common");
        fake(&common, "Proton 8.0");
        fake(&common, "Proton 9.0 (Beta)");
        fake(&common, "Proton - Experimental");
        std::fs::create_dir_all(common.join("Some Game")).unwrap();
        fake(&steam.join("compatibilitytools.d"), "GE-Proton9-27");
        fake(&steam.join("compatibilitytools.d"), "GE-Proton10-3");
        let found = detect(std::slice::from_ref(&steam), &home.join("own"));
        let names: Vec<_> = found.iter().map(|p| p.name.as_str()).collect();
        assert_eq!(
            names,
            [
                "Proton - Experimental",
                "GE-Proton10-3",
                "GE-Proton9-27",
                "Proton 9.0 (Beta)",
                "Proton 8.0"
            ]
        );
        assert!(found[1].removable && !found[0].removable);

        // Auto picks Experimental; a game's own choice wins; missing choices fall back.
        let r = resolve(&RunnerChoice::Auto, &RunnerChoice::Auto, &found, true).unwrap();
        assert_eq!(r.label(), "Proton - Experimental");
        let r = resolve(
            &RunnerChoice::Proton("GE-Proton9-27".into()),
            &RunnerChoice::Auto,
            &found,
            true,
        )
        .unwrap();
        assert_eq!(r.label(), "GE-Proton9-27");
        let r = resolve(
            &RunnerChoice::Proton("Gone".into()),
            &RunnerChoice::Wine,
            &found,
            true,
        )
        .unwrap();
        assert_eq!(r.label(), "System Wine");
        assert!(resolve(&RunnerChoice::Auto, &RunnerChoice::Auto, &[], false).is_none());
        let _ = std::fs::remove_dir_all(home);
    }

    #[test]
    fn unpacks_a_release_tarball() {
        let root = std::env::temp_dir().join(format!("sgl-unpack-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        let tarball = root.join("GE-Proton10-25.tar.gz");
        {
            let gz = flate2::write::GzEncoder::new(
                std::fs::File::create(&tarball).unwrap(),
                flate2::Compression::fast(),
            );
            let mut builder = tar::Builder::new(gz);
            for (name, body) in [
                ("GE-Proton10-25/proton", "#!/usr/bin/env python3\n"),
                ("GE-Proton10-25/version", "1 GE-Proton10-25\n"),
            ] {
                let mut header = tar::Header::new_gnu();
                header.set_size(body.len() as u64);
                header.set_mode(0o755);
                header.set_cksum();
                builder
                    .append_data(&mut header, name, body.as_bytes())
                    .unwrap();
            }
            builder.into_inner().unwrap().finish().unwrap();
        }
        let dest = root.join("compatibilitytools.d");
        std::fs::create_dir_all(&dest).unwrap();
        let installed = unpack_proton(&tarball, &root.join("scratch"), &dest).unwrap();
        assert_eq!(installed, dest.join("GE-Proton10-25"));
        let found = detect(&[], &dest);
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].kind, ProtonKind::Ge);
        assert_eq!(found[0].version.as_deref(), Some("GE-Proton10-25"));
        // Installing the same version again replaces it cleanly.
        assert!(unpack_proton(&tarball, &root.join("scratch2"), &dest).is_ok());
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn picks_release_assets_by_arch() {
        let json = r#"{"tag_name":"GE-Proton10-25","assets":[
            {"name":"GE-Proton10-25-aarch64.tar.gz","size":1,"browser_download_url":"https://x/arm.tar.gz"},
            {"name":"GE-Proton10-25.sha512sum","size":1,"browser_download_url":"https://x/sum"},
            {"name":"GE-Proton10-25.tar.gz","size":2,"browser_download_url":"https://x/amd.tar.gz"}]}"#;
        let rel: GhRelease = serde_json::from_str(json).unwrap();
        let r = pick_ge_assets(rel, "x86_64").unwrap();
        assert_eq!(r.tarball_url, "https://x/amd.tar.gz");
        assert_eq!(r.checksum_url.as_deref(), Some("https://x/sum"));
        let rel: GhRelease = serde_json::from_str(json).unwrap();
        assert_eq!(
            pick_ge_assets(rel, "aarch64").unwrap().tarball_url,
            "https://x/arm.tar.gz"
        );
    }
}
