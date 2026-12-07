//! Mod support for games we recognize. First up: Stardew Valley with SMAPI.
//!
//! SMAPI's installer zip (from GitHub) holds `internal/<os>/install.dat`, itself a zip of
//! the files that go into the game folder. We do what its installer does, without its
//! terminal window: copy those files in, swap in SMAPI's launcher on Linux, and add the
//! bundled mods. Mods are folders with a `manifest.json`, in the game's `Mods` folder;
//! SMAPI skips folders whose name starts with a dot, which is how a mod gets turned off.

use crate::model::{Game, GameKind};
use crate::net;
use crate::steam;
use serde::Deserialize;
use std::io::{Read, Seek, Write};
use std::path::{Path, PathBuf};

pub const STARDEW_APPID: u32 = 413150;

/// Games with mod support.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Moddable {
    StardewValley,
}

impl Moddable {
    pub fn loader(self) -> &'static str {
        match self {
            Moddable::StardewValley => "SMAPI",
        }
    }
}

/// Which build of the game is installed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Platform {
    Linux,
    /// The Windows build, run through Proton or Wine.
    Windows,
}

/// A recognized game's install, found from a library entry.
#[derive(Clone, Debug)]
pub struct ModTarget {
    pub game: Moddable,
    pub dir: PathBuf,
    pub platform: Platform,
    /// Steam starts it, not us (matters for how SMAPI gets launched).
    pub via_steam: bool,
}

impl ModTarget {
    pub fn mods_dir(&self) -> PathBuf {
        self.dir.join("Mods")
    }

    /// SMAPI's version, if it's installed.
    pub fn loader_version(&self) -> Option<String> {
        smapi_version(&self.dir)
    }

    /// What to run instead of the game to start it with SMAPI (None if not installed).
    pub fn modded_exe(&self) -> Option<PathBuf> {
        let exe = match self.platform {
            Platform::Windows => self.dir.join("StardewModdingAPI.exe"),
            Platform::Linux => self.dir.join("StardewModdingAPI"),
        };
        exe.is_file().then_some(exe)
    }

    /// The game without mods. On Linux SMAPI's launcher took over the StardewValley
    /// script (which start.sh runs too), so the plain game is the backed-up original.
    pub fn plain_exe(&self) -> Option<PathBuf> {
        let original = self.dir.join("StardewValley-original");
        (self.platform == Platform::Linux && original.is_file()).then_some(original)
    }

    /// For the Windows build on Steam: launch options that make Steam start SMAPI.
    /// (The Linux build needs none: SMAPI replaces its StardewValley launch script.)
    pub fn steam_launch_options(&self) -> Option<&'static str> {
        (self.via_steam && self.platform == Platform::Windows).then_some(
            r#"bash -c 'exec "${@/Stardew Valley.exe/StardewModdingAPI.exe}"' -- %command%"#,
        )
    }
}

/// Is this library entry a game we can mod? Looks at its files, not just its name.
pub fn detect(game: &Game, steam_roots: &[PathBuf]) -> Option<ModTarget> {
    match &game.kind {
        GameKind::Steam { appid } if *appid == STARDEW_APPID => {
            let dir = steam::installed_games(steam_roots)
                .into_iter()
                .find(|a| a.appid == STARDEW_APPID)?
                .install_dir;
            let platform = stardew_platform(&dir, None)?;
            Some(ModTarget {
                game: Moddable::StardewValley,
                dir,
                platform,
                via_steam: true,
            })
        }
        GameKind::Steam { .. } => None,
        GameKind::Windows { exe, .. } | GameKind::Native { exe } => {
            let wants = match game.kind {
                GameKind::Windows { .. } => Platform::Windows,
                _ => Platform::Linux,
            };
            // The exe is usually in the game folder; GOG's Linux build starts from a
            // start.sh next to game/.
            exe.ancestors()
                .skip(1)
                .take(3)
                .flat_map(|dir| [dir.to_path_buf(), dir.join("game")])
                .find_map(|dir| {
                    let platform = stardew_platform(&dir, Some(wants))?;
                    Some(ModTarget {
                        game: Moddable::StardewValley,
                        dir,
                        platform,
                        via_steam: false,
                    })
                })
        }
    }
}

/// A Stardew Valley folder holds "Stardew Valley.dll" (1.5.5 and later), next to
/// "Stardew Valley.exe" (Windows) or the "StardewValley" launch script (Linux).
fn stardew_platform(dir: &Path, wants: Option<Platform>) -> Option<Platform> {
    if !dir.join("Stardew Valley.dll").is_file() {
        return None;
    }
    let windows = dir.join("Stardew Valley.exe").is_file();
    let linux = dir.join("StardewValley").is_file() || dir.join("Stardew Valley").is_file();
    match wants {
        Some(p @ Platform::Windows) if windows => Some(p),
        Some(p @ Platform::Linux) if linux => Some(p),
        Some(_) => None,
        None if linux => Some(Platform::Linux),
        None if windows => Some(Platform::Windows),
        None => None,
    }
}

/// SMAPI's version from StardewModdingAPI.dll's version info ("4.5.2").
pub fn smapi_version(dir: &Path) -> Option<String> {
    use pelite::PeFile;
    let bytes = std::fs::read(dir.join("StardewModdingAPI.dll")).ok()?;
    let pe = PeFile::from_bytes(&bytes).ok()?;
    let fixed = pe.resources().ok()?.version_info().ok()?.fixed()?;
    let v = fixed.dwProductVersion;
    let mut s = format!("{}.{}.{}", v.Major, v.Minor, v.Patch);
    if v.Build != 0 {
        s.push_str(&format!(".{}", v.Build));
    }
    Some(s)
}

// ---------- installing SMAPI ----------

#[derive(Clone, Debug)]
pub struct SmapiRelease {
    pub tag: String,
    pub url: String,
    pub size: u64,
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

/// SMAPI's newest release on GitHub (Pathoschild/SMAPI).
pub fn fetch_latest_smapi() -> Result<SmapiRelease, String> {
    let rel: GhRelease =
        net::get_json("https://api.github.com/repos/Pathoschild/SMAPI/releases/latest")?;
    pick_smapi(rel)
}

fn pick_smapi(rel: GhRelease) -> Result<SmapiRelease, String> {
    let asset = rel
        .assets
        .into_iter()
        .find(|a| a.name.ends_with("-installer.zip") && !a.name.contains("developers"))
        .ok_or_else(|| format!("SMAPI {} has no installer download", rel.tag_name))?;
    Ok(SmapiRelease {
        tag: rel.tag_name,
        url: asset.browser_download_url,
        size: asset.size,
    })
}

/// Downloads SMAPI and installs it into the game folder. Returns the installed version.
pub fn install_smapi(
    rel: &SmapiRelease,
    target: &ModTarget,
    scratch: &Path,
    progress: impl Fn(u64, u64),
) -> Result<String, String> {
    if !target.dir.join("Stardew Valley.dll").is_file() {
        return Err("SMAPI needs Stardew Valley 1.6 or later.".into());
    }
    std::fs::create_dir_all(scratch).map_err(|e| e.to_string())?;
    let zip_path = scratch.join(format!("SMAPI-{}-installer.zip", rel.tag));
    let result = (|| {
        let resp = net::download_agent()
            .get(&rel.url)
            .call()
            .map_err(|e| format!("download failed: {e}"))?;
        let total = resp.body().content_length().unwrap_or(rel.size);
        let mut reader = resp.into_body().into_reader();
        let mut file = std::fs::File::create(&zip_path).map_err(|e| e.to_string())?;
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
            done += n as u64;
            progress(done, total);
        }
        drop(file);
        install_from_zip(
            std::fs::File::open(&zip_path).map_err(|e| e.to_string())?,
            target,
        )?;
        Ok(smapi_version(&target.dir).unwrap_or_else(|| rel.tag.clone()))
    })();
    let _ = std::fs::remove_file(&zip_path);
    result
}

/// Installs from SMAPI's installer zip (split out so tests can run it without a download).
fn install_from_zip(installer: impl Read + Seek, target: &ModTarget) -> Result<(), String> {
    let mut outer =
        zip::ZipArchive::new(installer).map_err(|e| format!("bad SMAPI download: {e}"))?;
    let os = match target.platform {
        Platform::Linux => "linux",
        Platform::Windows => "windows",
    };
    let wanted = format!("internal/{os}/install.dat");
    let name = (0..outer.len())
        .filter_map(|i| {
            outer
                .by_index_raw(i)
                .ok()?
                .name()
                .ok()
                .map(|n| n.to_string())
        })
        .find(|n| n.ends_with(&wanted))
        .ok_or("the SMAPI download doesn't have the expected files")?;
    let mut dat = Vec::new();
    outer
        .by_name(&name)
        .and_then(|mut f| f.read_to_end(&mut dat).map_err(Into::into))
        .map_err(|e| format!("bad SMAPI download: {e}"))?;
    let mut inner = zip::ZipArchive::new(std::io::Cursor::new(dat))
        .map_err(|e| format!("bad SMAPI download: {e}"))?;

    let dir = &target.dir;
    // Replace SMAPI's own top-level files and folders (not Mods: that's the user's).
    let mut tops = std::collections::BTreeSet::new();
    for i in 0..inner.len() {
        let entry = inner.by_index(i).map_err(|e| e.to_string())?;
        if let Some(path) = entry.enclosed_name()
            && let Some(first) = path.components().next()
        {
            tops.insert(PathBuf::from(first.as_os_str()));
        }
    }
    for top in &tops {
        if top.as_os_str() == "Mods" {
            continue;
        }
        let p = dir.join(top);
        if p.is_dir() {
            std::fs::remove_dir_all(&p)
                .map_err(|e| format!("can't replace {}: {e}", p.display()))?;
        }
    }
    // Bundled mods (ConsoleCommands, SaveBackup) replace older copies of themselves.
    let mods = dir.join("Mods");
    std::fs::create_dir_all(&mods).map_err(|e| format!("can't create the Mods folder: {e}"))?;
    let bundled: std::collections::BTreeSet<PathBuf> = (0..inner.len())
        .filter_map(|i| {
            let e = inner.by_index(i).ok()?;
            let p = e.enclosed_name()?;
            let mut c = p.components();
            if c.next()?.as_os_str() != "Mods" {
                return None;
            }
            Some(mods.join(c.next()?.as_os_str()))
        })
        .collect();
    for b in &bundled {
        if b.is_dir() {
            let _ = std::fs::remove_dir_all(b);
        }
    }
    extract_all(&mut inner, dir)?;

    if target.platform == Platform::Linux {
        // Like SMAPI's installer: keep the game's own launch script as
        // StardewValley-original and put SMAPI's in its place, so Steam starts SMAPI.
        let vanilla = dir.join("StardewValley");
        let backup = dir.join("StardewValley-original");
        if vanilla.exists() {
            if backup.exists() {
                std::fs::remove_file(&vanilla).map_err(|e| e.to_string())?;
            } else {
                std::fs::rename(&vanilla, &backup).map_err(|e| e.to_string())?;
            }
        }
        std::fs::rename(dir.join("unix-launcher.sh"), &vanilla)
            .map_err(|e| format!("can't set up SMAPI's launcher: {e}"))?;
        for f in [&vanilla, &dir.join("StardewModdingAPI")] {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(f, std::fs::Permissions::from_mode(0o755));
        }
    }
    // SMAPI needs the game's deps.json under its own name to find native libraries.
    let deps = dir.join("Stardew Valley.deps.json");
    if deps.is_file() {
        std::fs::copy(&deps, dir.join("StardewModdingAPI.deps.json")).map_err(|e| e.to_string())?;
    }
    Ok(())
}

/// Unpacks a zip into `dest`, refusing entries that would land outside it.
fn extract_all(zip: &mut zip::ZipArchive<impl Read + Seek>, dest: &Path) -> Result<(), String> {
    for i in 0..zip.len() {
        let mut entry = zip.by_index(i).map_err(|e| format!("bad zip: {e}"))?;
        let Some(rel) = entry.enclosed_name() else {
            continue;
        };
        let out = dest.join(rel);
        if entry.is_dir() {
            std::fs::create_dir_all(&out).map_err(|e| e.to_string())?;
            continue;
        }
        if let Some(parent) = out.parent() {
            std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
        }
        let mut f = std::fs::File::create(&out)
            .map_err(|e| format!("can't write {}: {e}", out.display()))?;
        std::io::copy(&mut entry, &mut f).map_err(|e| format!("can't unpack: {e}"))?;
        if let Some(mode) = entry.unix_mode() {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(&out, std::fs::Permissions::from_mode(mode & 0o777));
        }
    }
    Ok(())
}

// ---------- mods ----------

/// An installed mod.
#[derive(Clone, Debug, PartialEq)]
pub struct ModInfo {
    pub folder: PathBuf,
    pub name: String,
    pub version: String,
    pub author: String,
    pub unique_id: String,
    pub enabled: bool,
}

/// Every mod under `mods_dir`, by name. Mods can sit in group folders
/// (Mods/Stardew Valley Expanded/[CP] Stardew Valley Expanded).
pub fn list(mods_dir: &Path) -> Vec<ModInfo> {
    let mut found = Vec::new();
    for dir in mod_folders(mods_dir, 4) {
        let enabled = dir
            .strip_prefix(mods_dir)
            .map(|rel| {
                !rel.components()
                    .any(|c| c.as_os_str().to_string_lossy().starts_with('.'))
            })
            .unwrap_or(true);
        let m = read_manifest(&dir.join("manifest.json"));
        let folder_name = dir.file_name().unwrap_or_default().to_string_lossy();
        let get = |key: &str| {
            m.as_ref()
                .and_then(|m| m.get(key))
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string()
        };
        let name = get("Name");
        found.push(ModInfo {
            name: if name.is_empty() {
                folder_name.trim_start_matches('.').to_string()
            } else {
                name
            },
            version: get("Version"),
            author: get("Author"),
            unique_id: get("UniqueID"),
            enabled,
            folder: dir,
        });
    }
    found.sort_by_key(|m| m.name.to_lowercase());
    found
}

/// Folders holding a manifest.json, not looking inside a mod once found
/// (our own unpacking folders are skipped).
fn mod_folders(dir: &Path, depth: usize) -> Vec<PathBuf> {
    if dir.join("manifest.json").is_file() {
        return vec![dir.to_path_buf()];
    }
    if depth == 0 {
        return Vec::new();
    }
    let Ok(entries) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut subs: Vec<PathBuf> = entries
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.is_dir())
        .filter(|p| {
            !p.file_name()
                .unwrap_or_default()
                .to_string_lossy()
                .starts_with(UNPACK)
        })
        .collect();
    subs.sort();
    subs.into_iter()
        .flat_map(|s| mod_folders(&s, depth - 1))
        .collect()
}

const UNPACK: &str = ".sgl-unpack";

/// Reads a manifest.json the way SMAPI does: comments and trailing commas allowed,
/// and a byte-order mark at the start is fine.
fn read_manifest(path: &Path) -> Option<serde_json::Value> {
    let text = std::fs::read_to_string(path).ok()?;
    serde_json::from_str(&relaxed_json(text.trim_start_matches('\u{feff}'))).ok()
}

/// Strips // and /* */ comments and trailing commas, leaving strings alone.
fn relaxed_json(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut chars = s.chars().peekable();
    let mut in_str = false;
    while let Some(c) = chars.next() {
        if in_str {
            out.push(c);
            if c == '\\' {
                if let Some(n) = chars.next() {
                    out.push(n);
                }
            } else if c == '"' {
                in_str = false;
            }
            continue;
        }
        match (c, chars.peek()) {
            ('"', _) => {
                in_str = true;
                out.push(c);
            }
            ('/', Some('/')) => {
                for n in chars.by_ref() {
                    if n == '\n' {
                        out.push('\n');
                        break;
                    }
                }
            }
            ('/', Some('*')) => {
                chars.next();
                let mut prev = ' ';
                for n in chars.by_ref() {
                    if prev == '*' && n == '/' {
                        break;
                    }
                    prev = n;
                }
            }
            (',', _) => {
                // Drop it if the next real character closes an object or array.
                if !matches!(next_significant(chars.clone()), Some('}' | ']')) {
                    out.push(c);
                }
            }
            _ => out.push(c),
        }
    }
    out
}

/// The next character that isn't whitespace or inside a comment.
fn next_significant(mut chars: std::iter::Peekable<std::str::Chars>) -> Option<char> {
    while let Some(c) = chars.next() {
        match (c, chars.peek()) {
            (c, _) if c.is_whitespace() => {}
            ('/', Some('/')) => {
                for n in chars.by_ref() {
                    if n == '\n' {
                        break;
                    }
                }
            }
            ('/', Some('*')) => {
                chars.next();
                let mut prev = ' ';
                for n in chars.by_ref() {
                    if prev == '*' && n == '/' {
                        break;
                    }
                    prev = n;
                }
            }
            (c, _) => return Some(c),
        }
    }
    None
}

/// Turns a mod on or off (SMAPI ignores folders starting with a dot).
pub fn set_enabled(m: &ModInfo, on: bool) -> Result<PathBuf, String> {
    let name = m
        .folder
        .file_name()
        .ok_or("bad mod folder")?
        .to_string_lossy()
        .to_string();
    let bare = name.trim_start_matches('.');
    let new_name = if on {
        bare.to_string()
    } else {
        format!(".{bare}")
    };
    if new_name == name {
        return Ok(m.folder.clone());
    }
    let dest = m.folder.with_file_name(&new_name);
    if dest.exists() {
        return Err(format!("{} already exists in the Mods folder", new_name));
    }
    std::fs::rename(&m.folder, &dest)
        .map_err(|e| format!("couldn't rename the mod's folder: {e}"))?;
    Ok(dest)
}

/// Adds mods from a .zip, a folder (holding one mod or several), or a manifest.json.
/// A mod already there (same folder name or same UniqueID) is replaced, which is how
/// updating works. Returns the names of the mods added.
pub fn add(source: &Path, mods_dir: &Path) -> Result<Vec<String>, String> {
    std::fs::create_dir_all(mods_dir).map_err(|e| format!("can't create the Mods folder: {e}"))?;
    let lower = source.to_string_lossy().to_lowercase();
    let file_name = source
        .file_name()
        .unwrap_or_default()
        .to_string_lossy()
        .to_string();
    if source.is_file() && file_name.eq_ignore_ascii_case("manifest.json") {
        return add(source.parent().ok_or("bad path")?, mods_dir);
    }
    if source.is_dir() {
        if source.starts_with(mods_dir) {
            return Err(format!("{file_name} is already in the Mods folder."));
        }
        let found = mod_folders(source, 4);
        if found.is_empty() {
            return Err(no_mod_in(&file_name));
        }
        return found
            .iter()
            .map(|dir| place(dir, mods_dir, false))
            .collect();
    }
    let seven_zip = lower.ends_with(".7z");
    if lower.ends_with(".rar") {
        return Err(format!(
            "{file_name}: .rar files aren't supported yet. Extract it, then drop the folder here."
        ));
    }
    if !lower.ends_with(".zip") && !seven_zip {
        return Err(format!(
            "{file_name} isn't a mod (drop a .zip or .7z file, or a mod's folder)."
        ));
    }
    let unpack = mods_dir.join(format!("{UNPACK}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&unpack);
    // A zip with the mod's files at its root unpacks into a folder named after the zip.
    let stem = source
        .file_stem()
        .unwrap_or_default()
        .to_string_lossy()
        .to_string();
    let root = unpack.join(clean_folder_name(&stem));
    let result = (|| {
        if seven_zip {
            // sevenz-rust2 refuses entries that would land outside `root`.
            sevenz_rust2::decompress_file(source, &root)
                .map_err(|e| format!("couldn't unpack {file_name}: {e}"))?;
        } else {
            let file =
                std::fs::File::open(source).map_err(|e| format!("can't open {file_name}: {e}"))?;
            let mut zip = zip::ZipArchive::new(file)
                .map_err(|e| format!("{file_name} isn't a valid zip: {e}"))?;
            extract_all(&mut zip, &root)?;
        }
        let found = mod_folders(&root, 5);
        if found.is_empty() {
            return Err(no_mod_in(&file_name));
        }
        found.iter().map(|dir| place(dir, mods_dir, true)).collect()
    })();
    let _ = std::fs::remove_dir_all(&unpack);
    result
}

fn no_mod_in(name: &str) -> String {
    format!("No mod found in {name}: there's no manifest.json inside. Is it a SMAPI mod?")
}

/// Puts one mod folder into Mods, replacing an older copy. `move_it` for our own
/// unpacked copies; folders the user dropped are copied and left alone.
fn place(dir: &Path, mods_dir: &Path, move_it: bool) -> Result<String, String> {
    let info = read_manifest(&dir.join("manifest.json"));
    let id = info
        .as_ref()
        .and_then(|m| m.get("UniqueID"))
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_lowercase();
    let name = info
        .as_ref()
        .and_then(|m| m.get("Name"))
        .and_then(|v| v.as_str())
        .map(str::to_string);
    let folder = clean_folder_name(&dir.file_name().unwrap_or_default().to_string_lossy());
    // Same mod already there, maybe under another folder name or turned off.
    let old: Vec<ModInfo> = list(mods_dir)
        .into_iter()
        .filter(|m| {
            (!id.is_empty() && m.unique_id.to_lowercase() == id)
                || m.folder
                    .file_name()
                    .is_some_and(|f| f.to_string_lossy().trim_start_matches('.') == folder)
        })
        .collect();
    let was_off = old.iter().any(|m| !m.enabled);
    for m in &old {
        std::fs::remove_dir_all(&m.folder)
            .map_err(|e| format!("can't replace {}: {e}", m.folder.display()))?;
    }
    let dest = mods_dir.join(if was_off {
        format!(".{folder}")
    } else {
        folder.clone()
    });
    if move_it {
        std::fs::rename(dir, &dest).map_err(|e| format!("can't add {folder}: {e}"))?;
    } else {
        copy_dir(dir, &dest).map_err(|e| format!("can't copy {folder}: {e}"))?;
    }
    Ok(name.unwrap_or(folder))
}

/// Nexus zips are often named "Content Patcher 2.4.0-1915-2-4-0-1733600000";
/// the folder inside is what matters, but a root-level zip needs some name.
fn clean_folder_name(s: &str) -> String {
    let s: String = s
        .chars()
        .map(|c| if c == '/' || c == '\\' { '_' } else { c })
        .collect();
    let s = s.trim().trim_start_matches('.').to_string();
    if s.is_empty() { "mod".into() } else { s }
}

fn copy_dir(from: &Path, to: &Path) -> std::io::Result<()> {
    std::fs::create_dir_all(to)?;
    for entry in std::fs::read_dir(from)?.flatten() {
        let src = entry.path();
        let dst = to.join(entry.file_name());
        let ty = entry.file_type()?;
        if ty.is_dir() {
            copy_dir(&src, &dst)?;
        } else if ty.is_file() {
            std::fs::copy(&src, &dst)?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::Source;

    fn tmp(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("sgl-mods-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    fn manifest(dir: &Path, name: &str, id: &str) {
        std::fs::create_dir_all(dir).unwrap();
        std::fs::write(
            dir.join("manifest.json"),
            format!(
                "\u{feff}{{\n  // a comment\n  \"Name\": \"{name}\",\n  \"Author\": \"Someone\",\n  \"Version\": \"1.0.0\",\n  \"UniqueID\": \"{id}\", /* trailing */\n}}\n"
            ),
        )
        .unwrap();
    }

    fn zip_of(files: &[(&str, &[u8])]) -> Vec<u8> {
        let mut buf = std::io::Cursor::new(Vec::new());
        {
            let mut z = zip::ZipWriter::new(&mut buf);
            let opts = zip::write::SimpleFileOptions::default()
                .compression_method(zip::CompressionMethod::Stored);
            for (name, data) in files {
                if name.ends_with('/') {
                    z.add_directory(*name, opts).unwrap();
                } else {
                    z.start_file(*name, opts).unwrap();
                    z.write_all(data).unwrap();
                }
            }
            z.finish().unwrap();
        }
        buf.into_inner()
    }

    #[test]
    fn reads_relaxed_json() {
        let v: serde_json::Value = serde_json::from_str(&relaxed_json(
            r#"{ "a": "http://x//y", /* c */ "b": [1, 2,], // end
            }"#,
        ))
        .unwrap();
        assert_eq!(v["a"], "http://x//y");
        assert_eq!(v["b"][1], 2);
    }

    #[test]
    fn recognizes_stardew_installs() {
        let d = tmp("detect");
        let win = d.join("win/Stardew Valley");
        std::fs::create_dir_all(&win).unwrap();
        for f in ["Stardew Valley.dll", "Stardew Valley.exe"] {
            std::fs::write(win.join(f), b"x").unwrap();
        }
        let g = Game::new(
            "a".into(),
            "Stardew".into(),
            GameKind::Windows {
                exe: win.join("Stardew Valley.exe"),
                prefix: d.join("pfx"),
            },
            Source::Manual,
        );
        let t = detect(&g, &[]).unwrap();
        assert_eq!(
            (t.platform, t.dir.clone(), t.via_steam),
            (Platform::Windows, win.clone(), false)
        );
        assert_eq!(t.steam_launch_options(), None);

        // GOG Linux: start.sh one folder above game/.
        let gog = d.join("gog/Stardew Valley");
        std::fs::create_dir_all(gog.join("game")).unwrap();
        for f in ["Stardew Valley.dll", "StardewValley", "Stardew Valley"] {
            std::fs::write(gog.join("game").join(f), b"x").unwrap();
        }
        std::fs::write(gog.join("start.sh"), b"x").unwrap();
        let g = Game::new(
            "b".into(),
            "SV".into(),
            GameKind::Native {
                exe: gog.join("start.sh"),
            },
            Source::Manual,
        );
        let t = detect(&g, &[]).unwrap();
        assert_eq!((t.platform, t.dir), (Platform::Linux, gog.join("game")));
        let g = Game::new(
            "c".into(),
            "SV".into(),
            GameKind::Native {
                exe: gog.join("game/StardewValley"),
            },
            Source::Manual,
        );
        assert_eq!(detect(&g, &[]).unwrap().platform, Platform::Linux);

        // Something else entirely.
        let other = Game::new(
            "d".into(),
            "Celeste".into(),
            GameKind::Native {
                exe: d.join("celeste/Celeste"),
            },
            Source::Manual,
        );
        assert!(detect(&other, &[]).is_none());
        let _ = std::fs::remove_dir_all(d);
    }

    #[test]
    fn adds_lists_toggles_and_updates_mods() {
        let d = tmp("add");
        let mods = d.join("game/Mods");

        // A zip with a folder inside, like most Nexus downloads.
        let mf = br#"{"Name":"Content Patcher","Version":"2.4.0","UniqueID":"Pathoschild.ContentPatcher","Author":"Pathoschild"}"#;
        let z = d.join("ContentPatcher 2.4.0-1915.zip");
        std::fs::write(
            &z,
            zip_of(&[
                ("ContentPatcher/manifest.json", mf),
                ("ContentPatcher/ContentPatcher.dll", b"dll"),
            ]),
        )
        .unwrap();
        assert_eq!(add(&z, &mods).unwrap(), ["Content Patcher"]);
        assert!(mods.join("ContentPatcher/ContentPatcher.dll").is_file());

        // A zip with files at its root, and a zip holding two mods.
        let z2 = d.join("Lookup Anything.zip");
        std::fs::write(
            &z2,
            zip_of(&[(
                "manifest.json",
                br#"{"Name":"Lookup Anything","UniqueID":"P.LA"}"#,
            )]),
        )
        .unwrap();
        assert_eq!(add(&z2, &mods).unwrap(), ["Lookup Anything"]);
        assert!(mods.join("Lookup Anything/manifest.json").is_file());
        let z3 = d.join("sve.zip");
        std::fs::write(
            &z3,
            zip_of(&[
                (
                    "SVE/[CP] SVE/manifest.json",
                    br#"{"Name":"SVE","UniqueID":"F.SVE"}"#,
                ),
                (
                    "SVE/[FTM] SVE/manifest.json",
                    br#"{"Name":"SVE FTM","UniqueID":"F.SVEFTM"}"#,
                ),
            ]),
        )
        .unwrap();
        assert_eq!(add(&z3, &mods).unwrap().len(), 2);

        // A dropped folder (with a relaxed manifest) is copied, not moved.
        let folder = d.join("downloads/Better Crafting");
        manifest(&folder, "Better Crafting", "leclair.bettercrafting");
        assert_eq!(add(&folder, &mods).unwrap(), ["Better Crafting"]);
        assert!(folder.join("manifest.json").is_file());

        let listed = list(&mods);
        let names: Vec<&str> = listed.iter().map(|m| m.name.as_str()).collect();
        assert_eq!(
            names,
            [
                "Better Crafting",
                "Content Patcher",
                "Lookup Anything",
                "SVE",
                "SVE FTM"
            ]
        );
        assert_eq!(listed[0].author, "Someone");

        // Off, then an update arrives under a new folder name: replaces it and stays off.
        let cp = listed.iter().find(|m| m.name == "Content Patcher").unwrap();
        set_enabled(cp, false).unwrap();
        assert!(mods.join(".ContentPatcher").is_dir());
        let z4 = d.join("cp-new.zip");
        std::fs::write(&z4, zip_of(&[("Content Patcher New/manifest.json", br#"{"Name":"Content Patcher","Version":"2.5.0","UniqueID":"pathoschild.contentpatcher"}"#)])).unwrap();
        add(&z4, &mods).unwrap();
        let cp: Vec<ModInfo> = list(&mods)
            .into_iter()
            .filter(|m| m.name == "Content Patcher")
            .collect();
        assert_eq!(cp.len(), 1);
        assert_eq!((cp[0].version.as_str(), cp[0].enabled), ("2.5.0", false));
        set_enabled(&cp[0], true).unwrap();
        assert!(list(&mods).iter().all(|m| m.enabled));

        // Things that aren't mods.
        let empty = d.join("nothing.zip");
        std::fs::write(&empty, zip_of(&[("readme.txt", b"hi")])).unwrap();
        assert!(add(&empty, &mods).unwrap_err().contains("No mod found"));
        assert!(add(&d.join("x.rar"), &mods).unwrap_err().contains(".rar"));
        assert!(
            add(&d.join("broken.7z"), &mods)
                .unwrap_err()
                .contains("couldn't unpack")
        );
        // Zip entries can't escape the Mods folder.
        let evil = d.join("evil.zip");
        std::fs::write(
            &evil,
            zip_of(&[("../../escaped/manifest.json", br#"{"Name":"E"}"#)]),
        )
        .unwrap();
        let _ = add(&evil, &mods);
        assert!(!d.join("escaped").exists());
        // No unpacking leftovers.
        assert!(
            std::fs::read_dir(&mods)
                .unwrap()
                .flatten()
                .all(|e| !e.file_name().to_string_lossy().starts_with(UNPACK))
        );
        let _ = std::fs::remove_dir_all(d);
    }

    #[test]
    fn adds_mods_from_7z_files() {
        let d = tmp("7z");
        let mods = d.join("Mods");
        // Many Nexus mods come as .7z: a folder inside, or files at the archive's root.
        let src = d.join("src");
        manifest(
            &src.join("in-folder/Fishing Overhaul"),
            "Fishing Overhaul",
            "a.fishing",
        );
        std::fs::write(
            src.join("in-folder/Fishing Overhaul/FishingOverhaul.dll"),
            b"dll",
        )
        .unwrap();
        manifest(&src.join("at-root"), "Bigger Barns", "b.barns");
        let a = d.join("Fishing Overhaul 2.0-1234.7z");
        let b = d.join("Bigger Barns.7z");
        sevenz_rust2::compress_to_path(src.join("in-folder"), &a).unwrap();
        sevenz_rust2::compress_to_path(src.join("at-root"), &b).unwrap();
        assert_eq!(add(&a, &mods).unwrap(), ["Fishing Overhaul"]);
        assert!(mods.join("Fishing Overhaul/FishingOverhaul.dll").is_file());
        assert_eq!(add(&b, &mods).unwrap(), ["Bigger Barns"]);
        assert!(mods.join("Bigger Barns/manifest.json").is_file());
        let _ = std::fs::remove_dir_all(d);
    }

    #[test]
    fn installs_smapi_like_its_installer() {
        let d = tmp("smapi");
        let dat = |os: &str| {
            let mut files: Vec<(&str, &[u8])> = vec![
                ("Mods/", b""),
                (
                    "Mods/ConsoleCommands/manifest.json",
                    br#"{"Name":"Console Commands","UniqueID":"SMAPI.ConsoleCommands"}"#,
                ),
                ("smapi-internal/config.json", b"{}"),
                ("StardewModdingAPI.dll", b"dll"),
            ];
            if os == "linux" {
                files.push(("StardewModdingAPI", b"elf"));
                files.push(("unix-launcher.sh", b"#!/bin/sh\n"));
            } else {
                files.push(("StardewModdingAPI.exe", b"exe"));
            }
            zip_of(&files)
        };
        let linux_dat = dat("linux");
        let win_dat = dat("windows");
        let installer = zip_of(&[
            (
                "SMAPI 4.5.2 installer/internal/linux/install.dat",
                &linux_dat,
            ),
            (
                "SMAPI 4.5.2 installer/internal/windows/install.dat",
                &win_dat,
            ),
        ]);

        // Linux build: launcher swapped, original kept, user mods untouched.
        let game = d.join("Stardew Valley");
        std::fs::create_dir_all(game.join("Mods/MyMod")).unwrap();
        std::fs::create_dir_all(game.join("smapi-internal/old")).unwrap();
        for (f, body) in [
            ("Stardew Valley.dll", "x"),
            ("StardewValley", "vanilla"),
            ("Stardew Valley.deps.json", "{}"),
        ] {
            std::fs::write(game.join(f), body).unwrap();
        }
        let target = ModTarget {
            game: Moddable::StardewValley,
            dir: game.clone(),
            platform: Platform::Linux,
            via_steam: true,
        };
        install_from_zip(std::io::Cursor::new(installer.clone()), &target).unwrap();
        assert_eq!(
            std::fs::read_to_string(game.join("StardewValley-original")).unwrap(),
            "vanilla"
        );
        assert_eq!(
            std::fs::read_to_string(game.join("StardewValley")).unwrap(),
            "#!/bin/sh\n"
        );
        assert!(!game.join("unix-launcher.sh").exists());
        assert!(!game.join("smapi-internal/old").exists());
        assert!(
            game.join("Mods/MyMod").is_dir()
                && game.join("Mods/ConsoleCommands/manifest.json").is_file()
        );
        assert!(game.join("StardewModdingAPI.deps.json").is_file());
        assert_eq!(target.modded_exe(), Some(game.join("StardewModdingAPI")));
        assert_eq!(
            target.plain_exe(),
            Some(game.join("StardewValley-original"))
        );
        // Reinstalling keeps the vanilla backup.
        install_from_zip(std::io::Cursor::new(installer.clone()), &target).unwrap();
        assert_eq!(
            std::fs::read_to_string(game.join("StardewValley-original")).unwrap(),
            "vanilla"
        );

        // Windows build under Proton.
        let wgame = d.join("win");
        std::fs::create_dir_all(&wgame).unwrap();
        std::fs::write(wgame.join("Stardew Valley.dll"), b"x").unwrap();
        let wt = ModTarget {
            game: Moddable::StardewValley,
            dir: wgame.clone(),
            platform: Platform::Windows,
            via_steam: true,
        };
        install_from_zip(std::io::Cursor::new(installer), &wt).unwrap();
        assert_eq!(wt.modded_exe(), Some(wgame.join("StardewModdingAPI.exe")));
        assert!(
            wt.steam_launch_options()
                .unwrap()
                .contains("StardewModdingAPI.exe")
        );
        let _ = std::fs::remove_dir_all(d);
    }

    #[test]
    fn picks_the_installer_asset() {
        let rel = GhRelease {
            tag_name: "4.5.2".into(),
            assets: vec![
                GhAsset {
                    name: "SMAPI-4.5.2-installer-for-developers.zip".into(),
                    size: 1,
                    browser_download_url: "dev".into(),
                },
                GhAsset {
                    name: "SMAPI-4.5.2-installer.zip".into(),
                    size: 2,
                    browser_download_url: "u".into(),
                },
            ],
        };
        let r = pick_smapi(rel).unwrap();
        assert_eq!((r.tag.as_str(), r.url.as_str()), ("4.5.2", "u"));
    }
}
