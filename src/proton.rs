//! Finding Proton builds, choosing one, and installing Proton-CachyOS and GE-Proton.

use crate::model::RunnerChoice;
use crate::net;
use serde::Deserialize;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};

/// Steam's app id for Proton Experimental (installing it goes through Steam).
pub const PROTON_EXPERIMENTAL_APPID: u32 = 1493710;

/// The Proton builds SimpleGamesLinux can download from GitHub by itself.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Flavor {
    /// CachyOS's build of Valve's Proton Experimental. Made for the Steam runtime,
    /// so outside Steam it runs through umu-launcher.
    CachyOs,
    Ge,
}

impl Flavor {
    pub const ALL: [Flavor; 2] = [Flavor::CachyOs, Flavor::Ge];

    pub fn label(self) -> &'static str {
        match self {
            Flavor::CachyOs => "Proton-CachyOS",
            Flavor::Ge => "GE-Proton",
        }
    }

    fn releases_url(self) -> &'static str {
        match self {
            Flavor::CachyOs => {
                "https://api.github.com/repos/CachyOS/proton-cachyos/releases/latest"
            }
            Flavor::Ge => {
                "https://api.github.com/repos/GloriousEggroll/proton-ge-custom/releases/latest"
            }
        }
    }

    /// What to download when nothing is installed: Proton-CachyOS if umu-launcher can
    /// run it, otherwise GE-Proton, which runs without it.
    pub fn preferred(umu_available: bool) -> Flavor {
        if umu_available {
            Flavor::CachyOs
        } else {
            Flavor::Ge
        }
    }
}

/// Best first: this order decides the default for Windows games.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum ProtonKind {
    Experimental,
    CachyOs,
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

/// Everything installed, best first: Proton Experimental, then Proton-CachyOS and
/// GE-Proton newest first, then Valve's numbered releases newest first.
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
        // Checked before "experimental": CachyOS builds are based on Experimental and
        // could say so in their name.
        let kind = if lower.contains("cachyos") {
            ProtonKind::CachyOs
        } else if lower.contains("experimental") {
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
/// Proton-CachyOS is only picked automatically when umu-launcher can run it, since it's
/// built for the Steam runtime; anything picked by hand is used as asked.
pub fn resolve(
    game_choice: &RunnerChoice,
    default: &RunnerChoice,
    installs: &[ProtonInstall],
    wine_available: bool,
    umu_available: bool,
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
    let usable = |p: &&ProtonInstall| umu_available || p.kind != ProtonKind::CachyOs;
    pick(game_choice)
        .or_else(|| pick(default))
        .or_else(|| installs.iter().find(usable).cloned().map(Resolved::Proton))
        .or_else(|| wine_available.then_some(Resolved::Wine))
        .or_else(|| installs.first().cloned().map(Resolved::Proton))
}

/// Where downloaded Proton builds go: Steam's compatibilitytools.d (so Steam can use them
/// too), or our own folder if Steam isn't installed. install.sh uses the same rule.
pub fn install_dir(steam_roots: &[PathBuf], own_tools: &Path) -> PathBuf {
    steam_roots
        .first()
        .map(|r| r.join("compatibilitytools.d"))
        .unwrap_or_else(|| own_tools.to_path_buf())
}

#[derive(Clone, Debug)]
pub struct Release {
    pub flavor: Flavor,
    pub tag: String,
    pub tarball_url: String,
    pub size: u64,
    pub checksum_url: Option<String>,
}

impl Release {
    /// Whether one of the installed Proton folders is this release.
    /// GE-Proton's folder is named after the tag ("GE-Proton10-25"); Proton-CachyOS's
    /// contains the version from the tag ("cachyos-11.0-20261015-slr").
    pub fn is_installed(&self, installed_names: &[String]) -> bool {
        let version = self.tag.strip_prefix("cachyos-").unwrap_or(&self.tag);
        installed_names
            .iter()
            .any(|n| n == &self.tag || n.contains(version))
    }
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

pub fn fetch_latest(flavor: Flavor) -> Result<Release, String> {
    let rel: GhRelease = net::get_json(flavor.releases_url())?;
    pick_assets(flavor, rel, std::env::consts::ARCH)
}

fn pick_assets(flavor: Flavor, rel: GhRelease, arch: &str) -> Result<Release, String> {
    let wants_arm = arch == "aarch64";
    let tarball = rel
        .assets
        .iter()
        .find(|a| match flavor {
            Flavor::Ge => a.name.ends_with(".tar.gz") && a.name.contains("aarch64") == wants_arm,
            // The plain x86_64 build, not x86_64_v3 (that one needs a 2015-or-newer CPU).
            Flavor::CachyOs if wants_arm => a.name.ends_with("-arm64.tar.xz"),
            Flavor::CachyOs => a.name.ends_with("-x86_64.tar.xz"),
        })
        .ok_or_else(|| format!("{} has no download for {arch}", rel.tag_name))?;
    let checksum_name = tarball
        .name
        .replace(".tar.gz", ".sha512sum")
        .replace(".tar.xz", ".sha512sum");
    Ok(Release {
        flavor,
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

/// Downloads, checks and unpacks a Proton release into `dest`.
/// `progress(done, total)` is called as bytes arrive.
pub fn install(rel: &Release, dest: &Path, progress: impl Fn(u64, u64)) -> Result<PathBuf, String> {
    use sha2::{Digest, Sha512};
    std::fs::create_dir_all(dest).map_err(|e| format!("can't create {}: {e}", dest.display()))?;
    let work = dest.join(format!(".sgl-download-{}", rel.tag));
    let _ = std::fs::remove_dir_all(&work);
    std::fs::create_dir_all(&work).map_err(|e| e.to_string())?;
    let result = (|| {
        let ext = if rel.tarball_url.ends_with(".tar.xz") {
            "tar.xz"
        } else {
            "tar.gz"
        };
        let tarball = work.join(format!("proton.{ext}"));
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

/// Unpacks a Proton .tar.gz or .tar.xz into `scratch`, then moves the build folder into
/// `dest` in one step, so a failed unpack never leaves a half-installed Proton behind.
fn unpack_proton(tarball: &Path, scratch: &Path, dest: &Path) -> Result<PathBuf, String> {
    let file = std::fs::File::open(tarball).map_err(|e| e.to_string())?;
    if tarball.to_string_lossy().ends_with(".xz") {
        unpack_xz(file, scratch)?;
    } else {
        tar::Archive::new(flate2::read::GzDecoder::new(file))
            .unpack(scratch)
            .map_err(|e| format!("couldn't unpack: {e}"))?;
    }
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

/// Unpacks a .tar.xz without a temporary .tar: one thread decompresses into a pipe
/// while tar reads the other end.
fn unpack_xz(file: std::fs::File, scratch: &Path) -> Result<(), String> {
    let (reader, writer) = std::io::pipe().map_err(|e| e.to_string())?;
    let decoder = std::thread::spawn(move || {
        let mut input = std::io::BufReader::new(file);
        let mut output = writer;
        lzma_rs::xz_decompress(&mut input, &mut output).map_err(|e| format!("{e:?}"))
        // `output` drops here, which ends the stream for tar.
    });
    let mut archive = tar::Archive::new(reader);
    let unpacked = archive.unpack(scratch);
    // tar can stop before the last padding bytes; read them so the decoder finishes.
    let mut rest = archive.into_inner();
    let _ = std::io::copy(&mut rest, &mut std::io::sink());
    drop(rest);
    let decoded = decoder
        .join()
        .unwrap_or_else(|_| Err("the decompressor crashed".into()));
    unpacked.map_err(|e| format!("couldn't unpack: {e}"))?;
    decoded.map_err(|e| format!("couldn't decompress: {e}"))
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
        let r = resolve(&RunnerChoice::Auto, &RunnerChoice::Auto, &found, true, true).unwrap();
        assert_eq!(r.label(), "Proton - Experimental");
        let r = resolve(
            &RunnerChoice::Proton("GE-Proton9-27".into()),
            &RunnerChoice::Auto,
            &found,
            true,
            true,
        )
        .unwrap();
        assert_eq!(r.label(), "GE-Proton9-27");
        let r = resolve(
            &RunnerChoice::Proton("Gone".into()),
            &RunnerChoice::Wine,
            &found,
            true,
            true,
        )
        .unwrap();
        assert_eq!(r.label(), "System Wine");
        assert!(resolve(&RunnerChoice::Auto, &RunnerChoice::Auto, &[], false, true).is_none());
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
        let r = pick_assets(Flavor::Ge, rel, "x86_64").unwrap();
        assert_eq!(r.tarball_url, "https://x/amd.tar.gz");
        assert_eq!(r.checksum_url.as_deref(), Some("https://x/sum"));
        let rel: GhRelease = serde_json::from_str(json).unwrap();
        assert_eq!(
            pick_assets(Flavor::Ge, rel, "aarch64").unwrap().tarball_url,
            "https://x/arm.tar.gz"
        );
    }

    #[test]
    fn cachyos_ranks_after_experimental_and_needs_umu() {
        let home = std::env::temp_dir().join(format!("sgl-cachy-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&home);
        let tools = home.join("compatibilitytools.d");
        fake(&tools, "GE-Proton10-25");
        fake(&tools, "proton-cachyos-11.0-20261015-slr-x86_64");
        let found = detect(&[], &tools);
        assert_eq!(found[0].kind, ProtonKind::CachyOs);
        assert_eq!(found[1].kind, ProtonKind::Ge);

        // With umu, CachyOS is the default; without it, GE-Proton is.
        let r = resolve(&RunnerChoice::Auto, &RunnerChoice::Auto, &found, true, true).unwrap();
        assert_eq!(r.label(), "proton-cachyos-11.0-20261015-slr-x86_64");
        let r = resolve(
            &RunnerChoice::Auto,
            &RunnerChoice::Auto,
            &found,
            true,
            false,
        )
        .unwrap();
        assert_eq!(r.label(), "GE-Proton10-25");
        // Chosen by hand, it's used anyway.
        let r = resolve(
            &RunnerChoice::Proton("proton-cachyos-11.0-20261015-slr-x86_64".into()),
            &RunnerChoice::Auto,
            &found,
            true,
            false,
        )
        .unwrap();
        assert_eq!(r.label(), "proton-cachyos-11.0-20261015-slr-x86_64");
        // If CachyOS is all there is and there's no Wine, still use it rather than nothing.
        let only = &found[..1];
        assert!(resolve(&RunnerChoice::Auto, &RunnerChoice::Auto, only, false, false).is_some());
        let r = resolve(&RunnerChoice::Auto, &RunnerChoice::Auto, only, true, false).unwrap();
        assert_eq!(r.label(), "System Wine");
        let _ = std::fs::remove_dir_all(home);
    }

    #[test]
    fn picks_cachyos_assets_and_knows_whats_installed() {
        let json = r#"{"tag_name":"cachyos-11.0-20261015-slr","assets":[
            {"name":"proton-cachyos-11.0-20261015-slr-arm64.tar.xz","size":1,"browser_download_url":"https://x/arm"},
            {"name":"proton-cachyos-11.0-20261015-slr-x86_64.sha512sum","size":1,"browser_download_url":"https://x/sum"},
            {"name":"proton-cachyos-11.0-20261015-slr-x86_64_v3.tar.xz","size":3,"browser_download_url":"https://x/v3"},
            {"name":"proton-cachyos-11.0-20261015-slr-x86_64.tar.xz","size":2,"browser_download_url":"https://x/amd"}]}"#;
        let rel: GhRelease = serde_json::from_str(json).unwrap();
        let r = pick_assets(Flavor::CachyOs, rel, "x86_64").unwrap();
        assert_eq!(r.tarball_url, "https://x/amd");
        assert_eq!(r.checksum_url.as_deref(), Some("https://x/sum"));
        assert!(r.is_installed(&["proton-cachyos-11.0-20261015-slr-x86_64".into()]));
        assert!(!r.is_installed(&["proton-cachyos-10.0-20260930-slr-x86_64".into()]));
        let rel: GhRelease = serde_json::from_str(json).unwrap();
        assert_eq!(
            pick_assets(Flavor::CachyOs, rel, "aarch64")
                .unwrap()
                .tarball_url,
            "https://x/arm"
        );
    }

    #[test]
    fn unpacks_a_tar_xz() {
        let root = std::env::temp_dir().join(format!("sgl-xz-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        let mut tar_bytes = Vec::new();
        {
            let mut builder = tar::Builder::new(&mut tar_bytes);
            // Big enough to cross the pipe buffer several times.
            let big = vec![7u8; 3 * 1024 * 1024];
            for (name, body) in [
                (
                    "proton-cachyos-x/proton",
                    b"#!/usr/bin/env python3\n".to_vec(),
                ),
                ("proton-cachyos-x/files/lib/big.so", big),
            ] {
                let mut header = tar::Header::new_gnu();
                header.set_size(body.len() as u64);
                header.set_mode(0o755);
                header.set_cksum();
                builder
                    .append_data(&mut header, name, body.as_slice())
                    .unwrap();
            }
            builder.finish().unwrap();
        }
        let tarball = root.join("proton.tar.xz");
        let mut xz = Vec::new();
        lzma_rs::xz_compress(&mut tar_bytes.as_slice(), &mut xz).unwrap();
        std::fs::write(&tarball, xz).unwrap();
        let dest = root.join("tools");
        std::fs::create_dir_all(&dest).unwrap();
        let installed = unpack_proton(&tarball, &root.join("scratch"), &dest).unwrap();
        assert_eq!(installed, dest.join("proton-cachyos-x"));
        assert_eq!(
            std::fs::metadata(installed.join("files/lib/big.so"))
                .unwrap()
                .len(),
            3 * 1024 * 1024
        );
        // A corrupt download fails cleanly instead of hanging.
        std::fs::write(&tarball, b"not xz at all").unwrap();
        assert!(unpack_proton(&tarball, &root.join("scratch3"), &dest).is_err());
        let _ = std::fs::remove_dir_all(root);
    }
}
