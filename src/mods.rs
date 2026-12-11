//! Mod support for games we recognize:
//! - Stardew Valley with SMAPI
//! - The Elder Scrolls V: Skyrim (Special/Anniversary Edition, Legendary Edition, VR) with SKSE
//!
//! Stardew Valley mods sit as folders with `manifest.json` in `Mods/`; SMAPI skips folders
//! whose name starts with a dot, which is how a mod gets turned off.
//!
//! Skyrim mods are staged under `.sgl-skyrim-mods/` and deployed into `Data/` with tracked
//! file lists so mods can be toggled on/off cleanly, alongside `plugins.txt` activation
//! inside the game's Wine/Proton prefix and SKSE loader management.

use crate::model::{Game, GameKind};
use crate::net;
use crate::steam;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeSet, HashMap, HashSet};
use std::io::{Read, Seek, Write};
use std::path::{Path, PathBuf};

pub const STARDEW_APPID: u32 = 413150;
pub const SKYRIM_SE_APPID: u32 = 489830;
pub const SKYRIM_LE_APPID: u32 = 72850;
pub const SKYRIM_VR_APPID: u32 = 611670;

const SKYRIM_STAGE_DIR: &str = ".sgl-skyrim-mods";
const SKYRIM_META_FILE: &str = ".sgl-mod.json";
const UNPACK: &str = ".sgl-unpack";

/// Games with mod support.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Moddable {
    StardewValley,
    SkyrimSE,
    SkyrimLE,
    SkyrimVR,
}

impl Moddable {
    pub fn is_skyrim(self) -> bool {
        matches!(
            self,
            Moddable::SkyrimSE | Moddable::SkyrimLE | Moddable::SkyrimVR
        )
    }

    pub fn edition_label(self) -> &'static str {
        match self {
            Moddable::StardewValley => "Stardew Valley",
            Moddable::SkyrimSE => "Skyrim Special Edition",
            Moddable::SkyrimLE => "Skyrim (Legendary)",
            Moddable::SkyrimVR => "Skyrim VR",
        }
    }

    pub fn loader(self) -> &'static str {
        match self {
            Moddable::StardewValley => "SMAPI",
            Moddable::SkyrimSE => "SKSE64",
            Moddable::SkyrimLE => "SKSE",
            Moddable::SkyrimVR => "SKSEVR",
        }
    }

    pub fn loader_exe(self) -> &'static str {
        match self {
            Moddable::StardewValley => "StardewModdingAPI.exe",
            Moddable::SkyrimSE => "skse64_loader.exe",
            Moddable::SkyrimLE => "skse_loader.exe",
            Moddable::SkyrimVR => "sksevr_loader.exe",
        }
    }

    fn game_exe_name(self) -> &'static str {
        match self {
            Moddable::StardewValley => "Stardew Valley.exe",
            Moddable::SkyrimSE => "SkyrimSE.exe",
            Moddable::SkyrimLE => "TESV.exe",
            Moddable::SkyrimVR => "SkyrimVR.exe",
        }
    }

    fn uses_star_plugins_txt(self) -> bool {
        matches!(self, Moddable::SkyrimSE | Moddable::SkyrimVR)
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
    /// Steam starts it, not us (matters for how the mod loader gets launched).
    pub via_steam: bool,
    /// Wine/Proton prefix (`drive_c` parent), when known (needed for Skyrim `plugins.txt`).
    pub prefix: Option<PathBuf>,
}

impl ModTarget {
    pub fn mods_dir(&self) -> PathBuf {
        if self.game.is_skyrim() {
            self.dir.join(SKYRIM_STAGE_DIR)
        } else {
            self.dir.join("Mods")
        }
    }

    pub fn data_dir(&self) -> PathBuf {
        self.dir.join("Data")
    }

    /// Game binary version (helpful for matching SKSE builds on Skyrim).
    pub fn game_version(&self) -> Option<String> {
        if !self.game.is_skyrim() {
            return None;
        }
        pe_version(&self.dir.join(self.game.game_exe_name()))
    }

    /// Mod loader's version, if installed.
    pub fn loader_version(&self) -> Option<String> {
        match self.game {
            Moddable::StardewValley => smapi_version(&self.dir),
            Moddable::SkyrimSE | Moddable::SkyrimLE | Moddable::SkyrimVR => {
                skse_version(&self.dir, self.game)
            }
        }
    }

    /// What to run instead of the game to start it with mods (None if loader not installed).
    pub fn modded_exe(&self) -> Option<PathBuf> {
        let exe = match (self.game, self.platform) {
            (Moddable::StardewValley, Platform::Windows) => self.dir.join("StardewModdingAPI.exe"),
            (Moddable::StardewValley, Platform::Linux) => self.dir.join("StardewModdingAPI"),
            (g, _) if g.is_skyrim() => self.dir.join(g.loader_exe()),
            _ => return None,
        };
        exe.is_file().then_some(exe)
    }

    /// The game without mods. On Linux Stardew, SMAPI took over the StardewValley script,
    /// so the plain game is the backed-up original. On Skyrim, launching the regular exe
    /// skips SKSE.
    pub fn plain_exe(&self) -> Option<PathBuf> {
        if self.game == Moddable::StardewValley && self.platform == Platform::Linux {
            let original = self.dir.join("StardewValley-original");
            original.is_file().then_some(original)
        } else {
            None
        }
    }

    /// Launch options for Steam (Windows builds under Proton) so Steam starts the loader.
    pub fn steam_launch_options(&self) -> Option<&'static str> {
        if !self.via_steam || self.platform != Platform::Windows {
            return None;
        }
        match self.game {
            Moddable::StardewValley => Some(
                r#"bash -c 'exec "${@/Stardew Valley.exe/StardewModdingAPI.exe}"' -- %command%"#,
            ),
            Moddable::SkyrimSE => Some(
                r#"bash -c 'a=("$@"); a=("${a[@]/SkyrimSELauncher.exe/skse64_loader.exe}"); a=("${a[@]/SkyrimSE.exe/skse64_loader.exe}"); exec "${a[@]}"' -- %command%"#,
            ),
            Moddable::SkyrimLE => Some(
                r#"bash -c 'a=("$@"); a=("${a[@]/SkyrimLauncher.exe/skse_loader.exe}"); a=("${a[@]/TESV.exe/skse_loader.exe}"); exec "${a[@]}"' -- %command%"#,
            ),
            Moddable::SkyrimVR => Some(
                r#"bash -c 'exec "${@/SkyrimVR.exe/sksevr_loader.exe}"' -- %command%"#,
            ),
        }
    }

    pub fn is_gog_skyrim(&self) -> bool {
        if self.game != Moddable::SkyrimSE {
            return false;
        }
        if self.dir.join("Galaxy64.dll").is_file() {
            return true;
        }
        std::fs::read_dir(&self.dir)
            .ok()
            .into_iter()
            .flatten()
            .flatten()
            .any(|e| {
                let n = e.file_name().to_string_lossy().to_lowercase();
                n.starts_with("goggame-") && (n.ends_with(".info") || n.ends_with(".dll"))
            })
    }

    /// Path to `plugins.txt` inside the game's Wine/Proton prefix (Skyrim only).
    pub fn plugins_txt_path(&self) -> Option<PathBuf> {
        if !self.game.is_skyrim() {
            return None;
        }
        let prefix = self.prefix.as_ref()?;
        let users_dir = prefix.join("drive_c/users");
        if !users_dir.is_dir() {
            return None;
        }
        let user_dir = pick_wine_user_dir(&users_dir)?;
        let local = user_dir.join("AppData/Local");
        let folder = match self.game {
            Moddable::SkyrimSE => {
                if self.is_gog_skyrim() || local.join("Skyrim Special Edition GOG").is_dir() {
                    "Skyrim Special Edition GOG"
                } else {
                    "Skyrim Special Edition"
                }
            }
            Moddable::SkyrimLE => "Skyrim",
            Moddable::SkyrimVR => "Skyrim VR",
            Moddable::StardewValley => return None,
        };
        Some(local.join(folder).join("plugins.txt"))
    }
}

fn pick_wine_user_dir(users_dir: &Path) -> Option<PathBuf> {
    let steamuser = users_dir.join("steamuser");
    if steamuser.is_dir() {
        return Some(steamuser);
    }
    let Ok(entries) = std::fs::read_dir(users_dir) else {
        return None;
    };
    entries
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.is_dir())
        .find(|p| {
            let name = p
                .file_name()
                .unwrap_or_default()
                .to_string_lossy()
                .to_lowercase();
            !matches!(name.as_str(), "public" | "all users" | "default")
        })
}

/// Is this library entry a game we can mod? Looks at actual files on disk, not just its name.
pub fn detect(game: &Game, steam_roots: &[PathBuf]) -> Option<ModTarget> {
    match &game.kind {
        GameKind::Steam { appid } => {
            let apps = steam::installed_games(steam_roots);
            let app = apps.into_iter().find(|a| a.appid == *appid)?;
            let dir = app.install_dir;
            match *appid {
                STARDEW_APPID => {
                    let platform = stardew_platform(&dir, None)?;
                    Some(ModTarget {
                        game: Moddable::StardewValley,
                        dir,
                        platform,
                        via_steam: true,
                        prefix: None,
                    })
                }
                SKYRIM_SE_APPID => detect_skyrim_steam(Moddable::SkyrimSE, dir, *appid, steam_roots),
                SKYRIM_LE_APPID => detect_skyrim_steam(Moddable::SkyrimLE, dir, *appid, steam_roots),
                SKYRIM_VR_APPID => detect_skyrim_steam(Moddable::SkyrimVR, dir, *appid, steam_roots),
                _ => None,
            }
        }
        GameKind::Windows { exe, prefix } => {
            // Check Stardew Valley first.
            if let Some(target) = detect_stardew_nonsteam(exe, Platform::Windows, Some(prefix)) {
                return Some(target);
            }
            // Then check Skyrim editions.
            exe.ancestors().skip(1).take(3).find_map(|dir| {
                let kind = skyrim_edition_in(dir)?;
                Some(ModTarget {
                    game: kind,
                    dir: dir.to_path_buf(),
                    platform: Platform::Windows,
                    via_steam: false,
                    prefix: Some(prefix.clone()),
                })
            })
        }
        GameKind::Native { exe } => detect_stardew_nonsteam(exe, Platform::Linux, None),
    }
}

fn detect_skyrim_steam(
    edition: Moddable,
    dir: PathBuf,
    appid: u32,
    steam_roots: &[PathBuf],
) -> Option<ModTarget> {
    if !has_skyrim_files(&dir, edition) {
        return None;
    }
    let prefix = find_steam_compat_prefix(&dir, appid, steam_roots);
    Some(ModTarget {
        game: edition,
        dir,
        platform: Platform::Windows,
        via_steam: true,
        prefix,
    })
}

fn find_steam_compat_prefix(
    install_dir: &Path,
    appid: u32,
    steam_roots: &[PathBuf],
) -> Option<PathBuf> {
    // install_dir is typically <lib>/steamapps/common/<Game>
    if let Some(steamapps) = install_dir.parent().and_then(|p| p.parent()) {
        let pfx = steamapps
            .join("compatdata")
            .join(appid.to_string())
            .join("pfx");
        if pfx.join("drive_c").is_dir() {
            return Some(pfx);
        }
    }
    for root in steam_roots {
        for lib in steam::library_folders(root) {
            let pfx = lib
                .join("steamapps/compatdata")
                .join(appid.to_string())
                .join("pfx");
            if pfx.join("drive_c").is_dir() {
                return Some(pfx);
            }
        }
    }
    None
}

fn detect_stardew_nonsteam(
    exe: &Path,
    wants: Platform,
    prefix: Option<&Path>,
) -> Option<ModTarget> {
    // The exe is usually in the game folder; GOG's Linux build starts from a start.sh next to game/.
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
                prefix: prefix.map(Path::to_path_buf),
            })
        })
}

fn skyrim_edition_in(dir: &Path) -> Option<Moddable> {
    for edition in [Moddable::SkyrimSE, Moddable::SkyrimVR, Moddable::SkyrimLE] {
        if has_skyrim_files(dir, edition) {
            return Some(edition);
        }
    }
    None
}

fn has_skyrim_files(dir: &Path, edition: Moddable) -> bool {
    dir.join(edition.game_exe_name()).is_file() && dir.join("Data/Skyrim.esm").is_file()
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

/// Reads fixed product/file version from a PE binary (`"1.6.1170.0"` or `"4.5.2"`).
fn pe_version(path: &Path) -> Option<String> {
    use pelite::PeFile;
    let bytes = std::fs::read(path).ok()?;
    let pe = PeFile::from_bytes(&bytes).ok()?;
    let fixed = pe.resources().ok()?.version_info().ok()?.fixed()?;
    let v = fixed.dwProductVersion;
    let mut s = format!("{}.{}.{}", v.Major, v.Minor, v.Patch);
    if v.Build != 0 {
        s.push_str(&format!(".{}", v.Build));
    }
    if s == "0.0.0" {
        let fv = fixed.dwFileVersion;
        let mut fs = format!("{}.{}.{}", fv.Major, fv.Minor, fv.Patch);
        if fv.Build != 0 {
            fs.push_str(&format!(".{}", fv.Build));
        }
        return (fs != "0.0.0").then_some(fs);
    }
    Some(s)
}

/// SMAPI's version from StardewModdingAPI.dll's version info ("4.5.2").
pub fn smapi_version(dir: &Path) -> Option<String> {
    pe_version(&dir.join("StardewModdingAPI.dll"))
}

/// SKSE's version from `.sgl-skse-version`, its loader exe PE info, or DLL filenames.
pub fn skse_version(dir: &Path, edition: Moddable) -> Option<String> {
    let loader = dir.join(edition.loader_exe());
    if !loader.is_file() {
        return None;
    }
    if let Ok(v) = std::fs::read_to_string(dir.join(".sgl-skse-version")) {
        let v = v.trim();
        if !v.is_empty() {
            return Some(v.to_string());
        }
    }
    let normalize_skse_pe = |s: String| -> String {
        // SKSE binaries commonly store 2.2.6 as 0.2.2.6 in PE version info.
        if let Some(rest) = s.strip_prefix("0.")
            && rest.split('.').count() == 3
        {
            return rest.to_string();
        }
        s
    };
    if let Some(v) = pe_version(&loader) {
        return Some(normalize_skse_pe(v));
    }
    // Fallback: look for `skse64_*.dll` / `skse_*.dll` / `sksevr_*.dll` next to it.
    let prefix = match edition {
        Moddable::SkyrimSE => "skse64_",
        Moddable::SkyrimLE => "skse_",
        Moddable::SkyrimVR => "sksevr_",
        Moddable::StardewValley => return None,
    };
    if let Ok(entries) = std::fs::read_dir(dir) {
        for e in entries.flatten() {
            let name = e.file_name().to_string_lossy().to_lowercase();
            if name.starts_with(prefix) && name.ends_with(".dll") {
                return pe_version(&e.path())
                    .map(normalize_skse_pe)
                    .or_else(|| Some("installed".into()));
            }
        }
    }
    Some("installed".into())
}

// ---------- installing SMAPI ----------

#[derive(Clone, Debug)]
pub struct LoaderRelease {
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
pub fn fetch_latest_smapi() -> Result<LoaderRelease, String> {
    let rel: GhRelease =
        net::get_json("https://api.github.com/repos/Pathoschild/SMAPI/releases/latest")?;
    pick_smapi(rel)
}

fn pick_smapi(rel: GhRelease) -> Result<LoaderRelease, String> {
    let asset = rel
        .assets
        .into_iter()
        .find(|a| a.name.ends_with("-installer.zip") && !a.name.contains("developers"))
        .ok_or_else(|| format!("SMAPI {} has no installer download", rel.tag_name))?;
    Ok(LoaderRelease {
        tag: rel.tag_name,
        url: asset.browser_download_url,
        size: asset.size,
    })
}

/// Fetches the matching SKSE build URL from skse.silverlock.org.
pub fn fetch_latest_skse(target: &ModTarget) -> Result<LoaderRelease, String> {
    let html = net::get_text("https://skse.silverlock.org/")
        .map_err(|e| format!("couldn't reach skse.silverlock.org: {e}"))?;
    let game_ver = target.game_version();
    let is_gog = target.is_gog_skyrim();
    pick_skse_from_html(&html, target.game, game_ver.as_deref(), is_gog)
}

fn pick_skse_from_html(
    html: &str,
    edition: Moddable,
    game_ver: Option<&str>,
    is_gog: bool,
) -> Result<LoaderRelease, String> {
    let links = extract_hrefs(html);
    let wanted_prefix = match edition {
        Moddable::SkyrimSE => "skse64_",
        Moddable::SkyrimLE => "skse_1_",
        Moddable::SkyrimVR => "sksevr_",
        Moddable::StardewValley => return Err("not a Skyrim edition".into()),
    };

    let archives: Vec<&str> = links
        .iter()
        .map(String::as_str)
        .filter(|l| {
            let file = l.rsplit('/').next().unwrap_or(l).to_lowercase();
            file.starts_with(wanted_prefix) && file.ends_with(".7z")
        })
        .collect();

    if archives.is_empty() {
        return Err("couldn't find an SKSE download link on skse.silverlock.org".into());
    }

    let picked = match edition {
        Moddable::SkyrimSE => {
            if game_ver.is_some_and(|v| v.starts_with("1.5.97")) {
                archives
                    .iter()
                    .find(|l| l.contains("2_00_"))
                    .copied()
                    .or_else(|| archives.first().copied())
            } else if is_gog || game_ver.is_some_and(|v| v.starts_with("1.6.1179")) {
                archives
                    .iter()
                    .find(|l| l.to_lowercase().contains("_gog.7z"))
                    .copied()
                    .or_else(|| archives.first().copied())
            } else {
                archives
                    .iter()
                    .find(|l| {
                        let lower = l.to_lowercase();
                        !lower.contains("_gog") && !lower.contains("_epic")
                    })
                    .copied()
                    .or_else(|| archives.first().copied())
            }
        }
        Moddable::SkyrimLE | Moddable::SkyrimVR => archives.first().copied(),
        Moddable::StardewValley => None,
    }
    .ok_or("no matching SKSE archive found")?;

    let url = if picked.starts_with("http://") || picked.starts_with("https://") {
        picked.to_string()
    } else {
        format!("https://skse.silverlock.org/{}", picked.trim_start_matches('/'))
    };
    let file_name = picked.rsplit('/').next().unwrap_or(picked);
    let tag = parse_skse_tag(file_name);
    Ok(LoaderRelease { tag, url, size: 0 })
}

fn extract_hrefs(html: &str) -> Vec<String> {
    let mut out = Vec::new();
    let lower = html.to_lowercase();
    let mut idx = 0;
    while let Some(pos) = lower[idx..].find("href=") {
        let start = idx + pos + 5;
        let rest = &html[start..];
        let mut chars = rest.chars();
        if let Some(quote @ ('"' | '\'')) = chars.next() {
            let body = &rest[1..];
            if let Some(end) = body.find(quote) {
                out.push(body[..end].to_string());
                idx = start + 1 + end + 1;
                continue;
            }
        }
        idx = start;
    }
    out
}

fn parse_skse_tag(file_name: &str) -> String {
    let stem = file_name.strip_suffix(".7z").unwrap_or(file_name);
    let parts: Vec<&str> = stem.split('_').collect();
    if parts.len() >= 4 {
        let nums: Vec<&str> = parts[1..4]
            .iter()
            .map(|p| p.trim_start_matches('0'))
            .map(|p| if p.is_empty() { "0" } else { p })
            .collect();
        return nums.join(".");
    }
    stem.to_string()
}

/// Downloads SMAPI and installs it into the game folder. Returns the installed version.
pub fn install_smapi(
    rel: &LoaderRelease,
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
        download_to_file(&rel.url, rel.size, &zip_path, progress)?;
        install_from_zip(
            std::fs::File::open(&zip_path).map_err(|e| e.to_string())?,
            target,
        )?;
        Ok(smapi_version(&target.dir).unwrap_or_else(|| rel.tag.clone()))
    })();
    let _ = std::fs::remove_file(&zip_path);
    result
}

/// Downloads SKSE and installs it into the Skyrim folder. Returns the installed version.
pub fn install_skse(
    rel: &LoaderRelease,
    target: &ModTarget,
    scratch: &Path,
    progress: impl Fn(u64, u64),
) -> Result<String, String> {
    if !target.game.is_skyrim() {
        return Err("Not a Skyrim install.".into());
    }
    std::fs::create_dir_all(scratch).map_err(|e| e.to_string())?;
    let archive_path = scratch.join(format!("skse-{}.7z", rel.tag));
    let result = (|| {
        download_to_file(&rel.url, rel.size, &archive_path, progress)?;
        let ver = install_skse_from_archive(&archive_path, target)?;
        let recorded = if ver == "installed" {
            rel.tag.clone()
        } else {
            ver
        };
        let _ = std::fs::write(target.dir.join(".sgl-skse-version"), &recorded);
        Ok(recorded)
    })();
    let _ = std::fs::remove_file(&archive_path);
    result
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ArchiveKind {
    Zip,
    SevenZip,
    Rar,
}

impl ArchiveKind {
    fn from_path(path: &Path) -> Option<Self> {
        let lower = path.to_string_lossy().to_lowercase();
        if lower.ends_with(".zip") {
            Some(Self::Zip)
        } else if lower.ends_with(".7z") {
            Some(Self::SevenZip)
        } else if lower.ends_with(".rar") {
            Some(Self::Rar)
        } else {
            None
        }
    }
}

/// Installs SKSE from a local `.7z`, `.zip`, or `.rar` archive into `target.dir`.
pub fn install_skse_from_archive(archive: &Path, target: &ModTarget) -> Result<String, String> {
    if !target.game.is_skyrim() {
        return Err("Not a Skyrim install.".into());
    }
    let kind = ArchiveKind::from_path(archive)
        .ok_or_else(|| "SKSE archive must be a .7z, .zip, or .rar file.".to_string())?;
    let unpack = target
        .dir
        .join(format!("{UNPACK}-skse-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&unpack);
    std::fs::create_dir_all(&unpack).map_err(|e| e.to_string())?;

    let res = (|| {
        let archive_name = archive
            .file_name()
            .unwrap_or_default()
            .to_string_lossy()
            .to_string();
        unpack_archive(archive, &unpack, kind, &archive_name)?;

        let loader_name = target.game.loader_exe();
        let skse_root = find_file_parent(&unpack, loader_name, 4)
            .ok_or_else(|| format!("archive doesn't contain {loader_name}"))?;

        // Copy top-level loader executables and DLLs into the game directory.
        let entries = std::fs::read_dir(&skse_root).map_err(|e| e.to_string())?;
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_file() {
                let name = entry.file_name();
                let lower = name.to_string_lossy().to_lowercase();
                if lower.ends_with(".exe") || lower.ends_with(".dll") {
                    std::fs::copy(&path, target.dir.join(name))
                        .map_err(|e| format!("couldn't copy SKSE file: {e}"))?;
                }
            }
        }
        // Copy Data/ (Scripts/*.pex, etc.) into game/Data/.
        if let Some(data_src) = find_dir_ci(&skse_root, "Data") {
            copy_dir(&data_src, &target.data_dir())
                .map_err(|e| format!("couldn't copy SKSE Data scripts: {e}"))?;
        }
        let file_name = archive
            .file_name()
            .unwrap_or_default()
            .to_string_lossy()
            .to_string();
        let tag = parse_skse_tag(&file_name);
        if tag.chars().next().is_some_and(|c| c.is_ascii_digit()) {
            let _ = std::fs::write(target.dir.join(".sgl-skse-version"), &tag);
        }
        Ok(target
            .loader_version()
            .unwrap_or_else(|| "installed".to_string()))
    })();

    let _ = std::fs::remove_dir_all(&unpack);
    res
}

fn download_to_file(
    url: &str,
    expected_size: u64,
    dest: &Path,
    progress: impl Fn(u64, u64),
) -> Result<(), String> {
    let resp = net::download_agent()
        .get(url)
        .call()
        .map_err(|e| format!("download failed: {e}"))?;
    let total = resp.body().content_length().unwrap_or(expected_size);
    let mut reader = resp.into_body().into_reader();
    let mut file = std::fs::File::create(dest).map_err(|e| e.to_string())?;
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
    Ok(())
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
    let mut tops = BTreeSet::new();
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
    let bundled: BTreeSet<PathBuf> = (0..inner.len())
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

// ---------- unified mod listing / toggling / adding ----------

/// An installed mod (for either Stardew Valley or Skyrim).
#[derive(Clone, Debug, PartialEq)]
pub struct ModInfo {
    pub folder: PathBuf,
    pub name: String,
    pub version: String,
    pub author: String,
    pub unique_id: String,
    pub enabled: bool,
    /// Relative plugin names (e.g. `MyMod.esp`) provided by a Skyrim mod.
    pub plugins: Vec<String>,
    /// Number of files in the mod (Skyrim).
    pub file_count: usize,
}

/// Lists installed mods for `target`.
pub fn list_for_target(target: &ModTarget) -> Vec<ModInfo> {
    if target.game.is_skyrim() {
        list_skyrim(&target.mods_dir())
    } else {
        list(&target.mods_dir())
    }
}

/// Collects Nexus mod IDs already installed for `target` (via Stardew `manifest.json`
/// `UpdateKeys`, Skyrim stage folder names, and `.sgl-nexus-ids`).
pub fn installed_nexus_ids(target: &ModTarget) -> HashSet<u64> {
    let mut ids = HashSet::new();
    let mods_dir = target.mods_dir();
    if let Ok(text) = std::fs::read_to_string(mods_dir.join(".sgl-nexus-ids")) {
        for line in text.lines() {
            if let Ok(id) = line.trim().parse::<u64>() {
                ids.insert(id);
            }
        }
    }
    for m in list_for_target(target) {
        if !target.game.is_skyrim()
            && let Some(manifest) = read_manifest(&m.folder.join("manifest.json"))
            && let Some(keys) = manifest.get("UpdateKeys").and_then(|v| v.as_array())
        {
            for k in keys.iter().filter_map(|v| v.as_str()) {
                let low = k.trim().to_ascii_lowercase();
                if let Some(rest) = low.strip_prefix("nexus:") {
                    let num_part = rest.split(['@', ':']).next().unwrap_or("");
                    if let Ok(id) = num_part.trim().parse::<u64>() {
                        ids.insert(id);
                    }
                }
            }
        }
        if let Some(fname) = m.folder.file_name().and_then(|n| n.to_str()) {
            for seg in fname.split('-') {
                if seg.len() >= 2 && seg.chars().all(|c| c.is_ascii_digit())
                    && let Ok(id) = seg.parse::<u64>()
                {
                    ids.insert(id);
                }
            }
        }
    }
    ids
}

/// Records a Nexus mod ID installed for `target` so future collection loads recognize it.
pub fn record_installed_nexus_id(target: &ModTarget, mod_id: u64) {
    let dir = target.mods_dir();
    let _ = std::fs::create_dir_all(&dir);
    let path = dir.join(".sgl-nexus-ids");
    let existing = std::fs::read_to_string(&path).unwrap_or_default();
    let needle = mod_id.to_string();
    if existing.lines().any(|l| l.trim() == needle) {
        return;
    }
    if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(&path) {
        let _ = writeln!(f, "{mod_id}");
    }
}

/// Turns a mod on or off for `target`.
pub fn set_enabled_for_target(target: &ModTarget, m: &ModInfo, on: bool) -> Result<(), String> {
    if target.game.is_skyrim() {
        set_skyrim_enabled(target, m, on)
    } else {
        set_enabled(m, on).map(|_| ())
    }
}

/// Removes a mod cleanly (disables/undeploys first for Skyrim).
pub fn remove_for_target(target: &ModTarget, m: &ModInfo) -> Result<(), String> {
    if target.game.is_skyrim() {
        if m.enabled {
            set_skyrim_enabled(target, m, false)?;
        }
        std::fs::remove_dir_all(&m.folder)
            .map_err(|e| format!("couldn't remove {}: {e}", m.name))?;
        Ok(())
    } else {
        std::fs::remove_dir_all(&m.folder)
            .map_err(|e| format!("couldn't remove {}: {e}", m.name))
    }
}

/// Adds mods from a `.zip`, `.7z`, `.rar`, or folder for `target`.
pub fn add_for_target(source: &Path, target: &ModTarget) -> Result<Vec<String>, String> {
    add_for_target_with_fomod(source, target, &[], None)
}

/// Adds mods for `target`, optionally applying FOMOD preset choices and an explicit
/// mod name (used by Nexus Collections).
pub fn add_for_target_with_fomod(
    source: &Path,
    target: &ModTarget,
    fomod_choices: &[crate::nexus::FomodStepChoice],
    override_name: Option<&str>,
) -> Result<Vec<String>, String> {
    if target.game.is_skyrim() {
        add_skyrim_with_fomod(source, target, fomod_choices, override_name)
    } else {
        add(source, &target.mods_dir())
    }
}

/// Unpacks any supported archive (`.zip`, `.7z`, `.rar`) into `dest`.
pub fn unpack_any_archive(source: &Path, dest: &Path, file_name: &str) -> Result<(), String> {
    let kind = ArchiveKind::from_path(source)
        .ok_or_else(|| format!("{file_name}: unsupported archive format"))?;
    unpack_archive(source, dest, kind, file_name)
}

// ---------- Stardew Valley mods ----------

/// Every Stardew mod under `mods_dir`, by name. Mods can sit in group folders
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
            plugins: Vec::new(),
            file_count: 0,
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

/// Turns a Stardew mod on or off (SMAPI ignores folders starting with a dot).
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

/// Adds Stardew mods from a `.zip`, `.7z`, `.rar`, a folder (holding one mod or several),
/// or a manifest.json. A mod already there (same folder name or same UniqueID) is replaced,
/// which is how updating works. Returns the names of the mods added.
pub fn add(source: &Path, mods_dir: &Path) -> Result<Vec<String>, String> {
    std::fs::create_dir_all(mods_dir).map_err(|e| format!("can't create the Mods folder: {e}"))?;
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
    let Some(kind) = ArchiveKind::from_path(source) else {
        return Err(format!(
            "{file_name} isn't a mod (drop a .zip, .7z or .rar file, or a mod's folder)."
        ));
    };
    let unpack = mods_dir.join(format!("{UNPACK}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&unpack);
    // An archive with the mod's files at its root unpacks into a folder named after it.
    let stem = source
        .file_stem()
        .unwrap_or_default()
        .to_string_lossy()
        .to_string();
    let root = unpack.join(clean_folder_name(&stem));
    let result = (|| {
        unpack_archive(source, &root, kind, &file_name)?;
        let found = mod_folders(&root, 5);
        if found.is_empty() {
            return Err(no_mod_in(&file_name));
        }
        found.iter().map(|dir| place(dir, mods_dir, true)).collect()
    })();
    let _ = std::fs::remove_dir_all(&unpack);
    result
}

fn unpack_archive(
    source: &Path,
    dest: &Path,
    kind: ArchiveKind,
    file_name: &str,
) -> Result<(), String> {
    match kind {
        ArchiveKind::SevenZip => sevenz_rust2::decompress_file(source, dest)
            .map_err(|e| format!("couldn't unpack {file_name}: {e}")),
        ArchiveKind::Zip => {
            let file =
                std::fs::File::open(source).map_err(|e| format!("can't open {file_name}: {e}"))?;
            let mut zip = zip::ZipArchive::new(file)
                .map_err(|e| format!("{file_name} isn't a valid zip: {e}"))?;
            extract_all(&mut zip, dest)
        }
        ArchiveKind::Rar => extract_rar(source, dest, file_name),
    }
}

fn extract_rar(source: &Path, dest: &Path, file_name: &str) -> Result<(), String> {
    use std::process::Command;

    if !source.is_file() {
        return Err(format!("can't open {file_name}: file not found"));
    }
    std::fs::create_dir_all(dest).map_err(|e| format!("can't unpack {file_name}: {e}"))?;

    let tools: &[&str] = &["unrar", "unar", "7zz", "7z", "bsdtar", "rar"];
    let mut found_any = false;
    let mut last_err = String::new();

    for tool in tools {
        let Some(bin) = crate::deps::which(tool) else {
            continue;
        };
        found_any = true;
        let mut cmd = Command::new(&bin);
        match *tool {
            "unrar" | "rar" => {
                let mut dest_dir = dest.as_os_str().to_os_string();
                dest_dir.push("/");
                cmd.args(["x", "-o+", "-y", "-idq"]).arg(source).arg(dest_dir);
            }
            "unar" => {
                cmd.args(["-f", "-q", "-o"]).arg(dest).arg(source);
            }
            "7zz" | "7z" => {
                let mut out_arg = std::ffi::OsString::from("-o");
                out_arg.push(dest.as_os_str());
                cmd.args(["x", "-y"]).arg(out_arg).arg(source);
            }
            "bsdtar" => {
                cmd.arg("-xf").arg(source).arg("-C").arg(dest);
            }
            _ => continue,
        }

        match cmd.output() {
            Ok(out) if out.status.success() => {
                remove_escaping_symlinks(dest, dest);
                return Ok(());
            }
            Ok(out) => {
                let msg = String::from_utf8_lossy(&out.stderr).trim().to_string();
                let msg = if msg.is_empty() {
                    String::from_utf8_lossy(&out.stdout).trim().to_string()
                } else {
                    msg
                };
                last_err = if msg.is_empty() {
                    format!("{tool} exited with {}", out.status)
                } else {
                    msg
                };
                // Clean partial files before trying the next extractor.
                let _ = std::fs::remove_dir_all(dest);
                let _ = std::fs::create_dir_all(dest);
            }
            Err(e) => last_err = e.to_string(),
        }
    }

    if !found_any {
        return Err(format!(
            "To unpack {file_name}, install 'unrar', 'unar', or '7z' with your package manager."
        ));
    }
    Err(format!("couldn't unpack {file_name}: {last_err}"))
}

/// Removes symlinks inside `dest` whose targets resolve outside `root`, so extracted
/// archives cannot read files outside the unpack sandbox.
fn remove_escaping_symlinks(dir: &Path, root: &Path) {
    let Ok(canon_root) = std::fs::canonicalize(root) else {
        return;
    };
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let p = entry.path();
        let Ok(meta) = std::fs::symlink_metadata(&p) else {
            continue;
        };
        if meta.file_type().is_symlink() {
            let safe = std::fs::canonicalize(&p).is_ok_and(|t| t.starts_with(&canon_root));
            if !safe {
                let _ = std::fs::remove_file(&p);
            }
        } else if meta.is_dir() {
            remove_escaping_symlinks(&p, root);
        }
    }
}

fn no_mod_in(name: &str) -> String {
    format!("No mod found in {name}: there's no manifest.json inside. Is it a SMAPI mod?")
}

/// Puts one Stardew mod folder into Mods, replacing an older copy. `move_it` for our own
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

// ---------- Skyrim staged mods & plugins.txt ----------

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
struct SkyrimModMeta {
    name: String,
    version: String,
    enabled: bool,
    #[serde(default)]
    plugins: Vec<String>,
    #[serde(default)]
    deployed: Vec<String>,
}

/// Lists staged Skyrim mods under `.sgl-skyrim-mods/`.
pub fn list_skyrim(stage_root: &Path) -> Vec<ModInfo> {
    let Ok(entries) = std::fs::read_dir(stage_root) else {
        return Vec::new();
    };
    let mut mods = Vec::new();
    for entry in entries.flatten() {
        let dir = entry.path();
        if !dir.is_dir() {
            continue;
        }
        let fname = entry.file_name().to_string_lossy().to_string();
        if fname.starts_with(UNPACK) {
            continue;
        }
        let meta_path = dir.join(SKYRIM_META_FILE);
        let Ok(text) = std::fs::read_to_string(&meta_path) else {
            continue;
        };
        let Ok(meta) = serde_json::from_str::<SkyrimModMeta>(&text) else {
            continue;
        };
        let files_dir = dir.join("files");
        let file_count = count_files(&files_dir);
        mods.push(ModInfo {
            folder: dir,
            name: meta.name,
            version: meta.version,
            author: String::new(),
            unique_id: fname,
            enabled: meta.enabled,
            plugins: meta.plugins,
            file_count,
        });
    }
    mods.sort_by_key(|m| m.name.to_lowercase());
    mods
}

fn count_files(dir: &Path) -> usize {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return 0;
    };
    let mut total = 0;
    for entry in entries.flatten() {
        let p = entry.path();
        if p.is_dir() {
            total += count_files(&p);
        } else if p.is_file() {
            total += 1;
        }
    }
    total
}

/// Stages and deploys a Skyrim mod from a `.zip`, `.7z`, `.rar`, or folder.
fn add_skyrim_with_fomod(
    source: &Path,
    target: &ModTarget,
    fomod_choices: &[crate::nexus::FomodStepChoice],
    override_name: Option<&str>,
) -> Result<Vec<String>, String> {
    let stage_root = target.mods_dir();
    std::fs::create_dir_all(&stage_root)
        .map_err(|e| format!("can't create Skyrim mod staging folder: {e}"))?;

    let file_name = source
        .file_name()
        .unwrap_or_default()
        .to_string_lossy()
        .to_string();

    if source.is_dir() {
        if source.starts_with(&stage_root) {
            return Err(format!("{file_name} is already staged."));
        }
        if source.join(target.game.loader_exe()).is_file() {
            return Err(format!(
                "{file_name} looks like an unpacked SKSE folder; drop its .7z/.zip archive to install {}.",
                target.game.loader()
            ));
        }
        let fomod_tmp = stage_root.join(format!("{UNPACK}-fomod-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&fomod_tmp);
        let payload = if let Some(built) = try_build_fomod_payload(source, &fomod_tmp, fomod_choices)? {
            built
        } else {
            find_skyrim_payload_root(source).ok_or_else(|| no_skyrim_mod_in(&file_name))?
        };
        let display_name = override_name
            .map(str::to_string)
            .unwrap_or_else(|| clean_skyrim_mod_name(&file_name));
        let res = place_skyrim_mod(&payload, &display_name, target).map(|a| vec![a]);
        let _ = std::fs::remove_dir_all(&fomod_tmp);
        return res;
    }

    let Some(kind) = ArchiveKind::from_path(source) else {
        return Err(format!(
            "{file_name} isn't a mod (drop a .zip, .7z or .rar file, or a mod's folder)."
        ));
    };

    let unpack = stage_root.join(format!("{UNPACK}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&unpack);
    let stem = source
        .file_stem()
        .unwrap_or_default()
        .to_string_lossy()
        .to_string();

    let result = (|| {
        unpack_archive(source, &unpack, kind, &file_name)?;
        // If the user dropped an SKSE archive directly into the dropzone, install SKSE!
        if find_file_parent(&unpack, target.game.loader_exe(), 4).is_some() {
            let ver = install_skse_from_archive(source, target)?;
            return Ok(vec![format!("{} ({ver})", target.game.loader())]);
        }
        let fomod_tmp = unpack.join(".sgl-fomod-out");
        let payload = if let Some(built) = try_build_fomod_payload(&unpack, &fomod_tmp, fomod_choices)? {
            built
        } else {
            find_skyrim_payload_root(&unpack).ok_or_else(|| no_skyrim_mod_in(&file_name))?
        };
        let display_name = override_name
            .map(str::to_string)
            .unwrap_or_else(|| clean_skyrim_mod_name(&stem));
        let added = place_skyrim_mod(&payload, &display_name, target)?;
        Ok(vec![added])
    })();
    let _ = std::fs::remove_dir_all(&unpack);
    result
}

/// If `root` (or a single wrapper subfolder) contains `fomod/ModuleConfig.xml`, builds a
/// flat `Data/` payload directory using `choices` (from a Nexus Collection) or sensible defaults.
fn try_build_fomod_payload(
    root: &Path,
    out_dir: &Path,
    choices: &[crate::nexus::FomodStepChoice],
) -> Result<Option<PathBuf>, String> {
    let Some((fomod_base, xml_path)) = find_fomod_xml(root, 2) else {
        return Ok(None);
    };
    let bytes = std::fs::read(&xml_path).map_err(|e| format!("couldn't read FOMOD config: {e}"))?;
    let xml = decode_xml_bytes(&bytes);
    let ops = select_fomod_file_ops(&xml, choices);
    if ops.is_empty() {
        return Ok(None);
    }
    let _ = std::fs::remove_dir_all(out_dir);
    std::fs::create_dir_all(out_dir).map_err(|e| e.to_string())?;
    let mut copied_any = false;
    for (is_folder, src_rel, dst_rel) in ops {
        let src = resolve_fomod_rel(&fomod_base, &src_rel);
        if !src.exists() {
            continue;
        }
        let clean_dst = normalize_fomod_dest(&dst_rel);
        let dst = if clean_dst.as_os_str().is_empty() {
            out_dir.to_path_buf()
        } else {
            join_ci_path(out_dir, &clean_dst)
        };
        if is_folder && src.is_dir() {
            copy_dir(&src, &dst).map_err(|e| format!("FOMOD copy failed: {e}"))?;
            copied_any = true;
        } else if !is_folder && src.is_file() {
            let final_dst = if dst.is_dir() || dst_rel.is_empty() || dst_rel.ends_with(['/', '\\']) {
                dst.join(src.file_name().unwrap_or_default())
            } else {
                dst
            };
            if let Some(p) = final_dst.parent() {
                let _ = std::fs::create_dir_all(p);
            }
            std::fs::copy(&src, &final_dst).map_err(|e| format!("FOMOD copy failed: {e}"))?;
            copied_any = true;
        }
    }
    Ok(copied_any.then(|| out_dir.to_path_buf()))
}

fn find_fomod_xml(dir: &Path, depth: usize) -> Option<(PathBuf, PathBuf)> {
    if let Some(fomod_dir) = find_dir_ci(dir, "fomod")
        && let Ok(entries) = std::fs::read_dir(&fomod_dir)
    {
        for e in entries.flatten() {
            if e.path().is_file()
                && e.file_name()
                    .to_string_lossy()
                    .eq_ignore_ascii_case("ModuleConfig.xml")
            {
                return Some((dir.to_path_buf(), e.path()));
            }
        }
    }
    if depth == 0 {
        return None;
    }
    let dirs: Vec<PathBuf> = std::fs::read_dir(dir)
        .ok()?
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.is_dir())
        .collect();
    if dirs.len() == 1 {
        return find_fomod_xml(&dirs[0], depth - 1);
    }
    None
}

fn decode_xml_bytes(bytes: &[u8]) -> String {
    if bytes.starts_with(&[0xFF, 0xFE]) {
        let u16s: Vec<u16> = bytes[2..]
            .chunks_exact(2)
            .map(|c| u16::from_le_bytes([c[0], c[1]]))
            .collect();
        String::from_utf16_lossy(&u16s)
    } else if bytes.starts_with(&[0xFE, 0xFF]) {
        let u16s: Vec<u16> = bytes[2..]
            .chunks_exact(2)
            .map(|c| u16::from_be_bytes([c[0], c[1]]))
            .collect();
        String::from_utf16_lossy(&u16s)
    } else {
        String::from_utf8_lossy(bytes)
            .trim_start_matches('\u{feff}')
            .to_string()
    }
}

fn resolve_fomod_rel(base: &Path, rel: &str) -> PathBuf {
    let mut p = PathBuf::new();
    for part in rel.split(['\\', '/']).filter(|s| !s.is_empty() && *s != ".") {
        if part == ".." {
            continue;
        }
        p.push(part);
    }
    join_ci_path(base, &p)
}

fn normalize_fomod_dest(dst: &str) -> PathBuf {
    let mut comps: Vec<&str> = dst
        .split(['\\', '/'])
        .filter(|s| !s.is_empty() && *s != "." && *s != "..")
        .collect();
    if comps.first().is_some_and(|c| c.eq_ignore_ascii_case("data")) {
        comps.remove(0);
    }
    let mut out = PathBuf::new();
    for c in comps {
        out.push(c);
    }
    out
}

/// Minimal FOMOD ModuleConfig.xml evaluator: collects `<requiredInstallFiles>` plus
/// `<files>` for plugins matching `choices` (or default/single-choice plugins if empty).
fn select_fomod_file_ops(
    xml: &str,
    choices: &[crate::nexus::FomodStepChoice],
) -> Vec<(bool, String, String)> {
    let mut ops = Vec::new();
    // 1. Required files.
    if let Some(req_block) = xml_inner(xml, "requiredInstallFiles") {
        collect_file_tags(req_block, &mut ops);
    }
    // 2. Install steps.
    let mut steps_xml = xml;
    while let Some((step_attrs, step_body, rest)) = next_tag_block(steps_xml, "installStep") {
        steps_xml = rest;
        let step_name = xml_attr(step_attrs, "name").unwrap_or_default();
        let step_choice = choices
            .iter()
            .find(|c| c.step_name.eq_ignore_ascii_case(&step_name));

        let mut groups_xml = step_body;
        while let Some((g_attrs, g_body, g_rest)) = next_tag_block(groups_xml, "group") {
            groups_xml = g_rest;
            let g_name = xml_attr(g_attrs, "name").unwrap_or_default();
            let g_type = xml_attr(g_attrs, "type").unwrap_or_default();
            let picked_names = step_choice.and_then(|sc| {
                sc.groups
                    .iter()
                    .find(|(gn, _)| gn.eq_ignore_ascii_case(&g_name))
                    .map(|(_, names)| names)
            });

            let mut plugins_xml = g_body;
            let mut plugin_idx = 0usize;
            while let Some((p_attrs, p_body, p_rest)) = next_tag_block(plugins_xml, "plugin") {
                plugins_xml = p_rest;
                let p_name = xml_attr(p_attrs, "name").unwrap_or_default();
                let selected = if let Some(names) = picked_names {
                    names.iter().any(|n| n.eq_ignore_ascii_case(&p_name))
                } else if choices.is_empty() {
                    g_type.eq_ignore_ascii_case("SelectAll")
                        || (g_type.eq_ignore_ascii_case("SelectExactlyOne") && plugin_idx == 0)
                } else {
                    false
                };
                if selected && let Some(files_block) = xml_inner(p_body, "files") {
                    collect_file_tags(files_block, &mut ops);
                }
                plugin_idx += 1;
            }
        }
    }
    ops
}

fn collect_file_tags(xml: &str, out: &mut Vec<(bool, String, String)>) {
    let mut rest = xml;
    while let Some(pos) = rest.find('<') {
        rest = &rest[pos + 1..];
        let Some(end) = rest.find('>') else { break };
        let tag = &rest[..end];
        rest = &rest[end + 1..];
        let trimmed = tag.trim();
        let is_folder = trimmed.starts_with("folder");
        let is_file = trimmed.starts_with("file");
        if (is_folder || is_file)
            && let Some(src) = xml_attr(trimmed, "source")
        {
            let dst = xml_attr(trimmed, "destination").unwrap_or_default();
            out.push((is_folder, src, dst));
        }
    }
}

fn xml_inner<'a>(xml: &'a str, tag: &str) -> Option<&'a str> {
    next_tag_block(xml, tag).map(|(_, body, _)| body)
}

fn next_tag_block<'a>(xml: &'a str, tag: &str) -> Option<(&'a str, &'a str, &'a str)> {
    let open = format!("<{tag}");
    let close = format!("</{tag}>");
    let mut search = xml;
    let mut offset = 0usize;
    while let Some(pos) = search.find(&open) {
        let after_name = pos + open.len();
        let next_ch = search[after_name..].chars().next();
        if !matches!(next_ch, Some(' ' | '\t' | '\r' | '\n' | '>')) {
            offset += after_name;
            search = &search[after_name..];
            continue;
        }
        let tag_tail = &search[after_name..];
        let gt = tag_tail.find('>')?;
        let attrs = tag_tail[..gt].trim();
        let body_start = after_name + gt + 1;
        if attrs.ends_with('/') {
            return Some((attrs.trim_end_matches('/'), "", &xml[offset + body_start..]));
        }
        let body_search = &search[body_start..];
        let end_rel = body_search.find(&close)?;
        let body = &body_search[..end_rel];
        let rest_start = offset + body_start + end_rel + close.len();
        return Some((attrs, body, &xml[rest_start..]));
    }
    None
}

fn xml_attr(attrs: &str, key: &str) -> Option<String> {
    let needle = format!("{key}=");
    let mut pos = 0usize;
    while let Some(idx) = attrs[pos..].find(&needle) {
        let start = pos + idx;
        if start > 0 && !attrs[..start].ends_with(|c: char| c.is_whitespace()) {
            pos = start + needle.len();
            continue;
        }
        let rest = attrs[start + needle.len()..].trim_start();
        let quote = rest.chars().next()?;
        if quote != '"' && quote != '\'' {
            return None;
        }
        let val = &rest[1..];
        let end = val.find(quote)?;
        return Some(
            val[..end]
                .replace("&amp;", "&")
                .replace("&lt;", "<")
                .replace("&gt;", ">")
                .replace("&quot;", "\"")
                .replace("&apos;", "'"),
        );
    }
    None
}

fn no_skyrim_mod_in(name: &str) -> String {
    format!(
        "No Skyrim mod files found in {name} (expected a Data/ folder, .esp/.esm/.esl/.bsa files, or Meshes/Textures/Scripts/SKSE)."
    )
}

fn place_skyrim_mod(
    payload_root: &Path,
    display_name: &str,
    target: &ModTarget,
) -> Result<String, String> {
    let stage_root = target.mods_dir();
    let folder_name = clean_folder_name(display_name);
    let mod_dir = stage_root.join(&folder_name);

    // Preserve previous enabled/disabled state if updating an existing mod.
    let existing = list_skyrim(&stage_root)
        .into_iter()
        .find(|m| m.unique_id.eq_ignore_ascii_case(&folder_name) || m.name == display_name);
    let was_off = existing.as_ref().is_some_and(|m| !m.enabled);
    if let Some(old) = existing {
        if old.enabled {
            set_skyrim_enabled(target, &old, false)?;
        }
        std::fs::remove_dir_all(&old.folder)
            .map_err(|e| format!("can't replace {}: {e}", old.name))?;
    }

    let files_dir = mod_dir.join("files");
    copy_dir(payload_root, &files_dir).map_err(|e| format!("can't stage {display_name}: {e}"))?;

    let plugins = find_root_plugins(&files_dir);
    let meta = SkyrimModMeta {
        name: display_name.to_string(),
        version: String::new(),
        enabled: false,
        plugins: plugins.clone(),
        deployed: Vec::new(),
    };
    write_skyrim_meta(&mod_dir, &meta)?;

    if !was_off {
        let info = ModInfo {
            folder: mod_dir.clone(),
            name: meta.name.clone(),
            version: meta.version.clone(),
            author: String::new(),
            unique_id: folder_name,
            enabled: false,
            plugins,
            file_count: count_files(&files_dir),
        };
        set_skyrim_enabled(target, &info, true)?;
    }

    Ok(display_name.to_string())
}

/// Activates or deactivates a staged Skyrim mod by deploying/removing its files in `Data/`
/// and updating `plugins.txt`.
pub fn set_skyrim_enabled(target: &ModTarget, m: &ModInfo, on: bool) -> Result<(), String> {
    let meta_path = m.folder.join(SKYRIM_META_FILE);
    let text = std::fs::read_to_string(&meta_path)
        .map_err(|e| format!("couldn't read mod state for {}: {e}", m.name))?;
    let mut meta: SkyrimModMeta = serde_json::from_str(&text)
        .map_err(|e| format!("corrupt mod metadata for {}: {e}", m.name))?;

    if meta.enabled == on {
        return Ok(());
    }

    let data_dir = target.data_dir();
    std::fs::create_dir_all(&data_dir).map_err(|e| format!("can't access Data/: {e}"))?;
    let files_dir = m.folder.join("files");
    let backup_dir = m.folder.join("backup");

    if on {
        let mut rels = Vec::new();
        collect_relative_files(&files_dir, &files_dir, &mut rels)?;
        let mut deployed = Vec::with_capacity(rels.len());
        for rel in rels {
            let src = files_dir.join(&rel);
            let dst = join_ci_path(&data_dir, &rel);
            let actual_rel = dst.strip_prefix(&data_dir).unwrap_or(&rel).to_path_buf();
            if let Some(parent) = dst.parent() {
                std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
            }
            if dst.is_file() {
                let bak = backup_dir.join(&actual_rel);
                if let Some(parent) = bak.parent() {
                    std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
                }
                let _ = std::fs::copy(&dst, &bak);
            }
            std::fs::copy(&src, &dst)
                .map_err(|e| format!("couldn't deploy {}: {e}", rel.display()))?;
            deployed.push(actual_rel.to_string_lossy().to_string());
        }
        meta.deployed = deployed;
        meta.enabled = true;
        write_skyrim_meta(&m.folder, &meta)?;
        for plugin in &meta.plugins {
            let _ = set_skyrim_plugin_enabled(target, plugin, true);
        }
    } else {
        for rel_str in &meta.deployed {
            let rel = Path::new(rel_str);
            let dst = data_dir.join(rel);
            if dst.is_file() {
                let _ = std::fs::remove_file(&dst);
            }
            let bak = backup_dir.join(rel);
            if bak.is_file() {
                if let Some(parent) = dst.parent() {
                    let _ = std::fs::create_dir_all(parent);
                }
                let _ = std::fs::rename(&bak, &dst);
            }
            prune_empty_parents(&dst, &data_dir);
        }
        let _ = std::fs::remove_dir_all(&backup_dir);
        meta.deployed.clear();
        meta.enabled = false;
        write_skyrim_meta(&m.folder, &meta)?;

        // Disable plugins unless another still-enabled mod owns the same plugin filename.
        let still_provided: HashSet<String> = list_skyrim(&target.mods_dir())
            .into_iter()
            .filter(|other| other.enabled && other.folder != m.folder)
            .flat_map(|other| other.plugins)
            .map(|p| p.to_lowercase())
            .collect();
        for plugin in &meta.plugins {
            if !still_provided.contains(&plugin.to_lowercase()) {
                let _ = set_skyrim_plugin_enabled(target, plugin, false);
            }
        }
    }
    Ok(())
}

fn write_skyrim_meta(mod_dir: &Path, meta: &SkyrimModMeta) -> Result<(), String> {
    std::fs::create_dir_all(mod_dir).map_err(|e| e.to_string())?;
    let json = serde_json::to_vec_pretty(meta).map_err(|e| e.to_string())?;
    std::fs::write(mod_dir.join(SKYRIM_META_FILE), json).map_err(|e| e.to_string())
}

fn collect_relative_files(root: &Path, cur: &Path, out: &mut Vec<PathBuf>) -> Result<(), String> {
    let entries = std::fs::read_dir(cur).map_err(|e| e.to_string())?;
    for entry in entries.flatten() {
        let p = entry.path();
        if p.is_dir() {
            collect_relative_files(root, &p, out)?;
        } else if p.is_file()
            && let Ok(rel) = p.strip_prefix(root)
        {
            out.push(rel.to_path_buf());
        }
    }
    Ok(())
}

/// Joins `rel` onto `base`, matching existing case-insensitive directory/file names on Linux
/// so `textures/...` merges into `Data/Textures/...` cleanly without duplicate folders.
fn join_ci_path(base: &Path, rel: &Path) -> PathBuf {
    let mut cur = base.to_path_buf();
    for comp in rel.components() {
        let wanted = comp.as_os_str().to_string_lossy();
        let matched = std::fs::read_dir(&cur)
            .ok()
            .into_iter()
            .flatten()
            .flatten()
            .find(|e| e.file_name().to_string_lossy().eq_ignore_ascii_case(&wanted))
            .map(|e| e.file_name());
        if let Some(existing) = matched {
            cur.push(existing);
        } else {
            cur.push(comp);
        }
    }
    cur
}

fn prune_empty_parents(file: &Path, stop_at: &Path) {
    let mut cur = file.parent();
    while let Some(dir) = cur {
        if dir == stop_at || !dir.starts_with(stop_at) {
            break;
        }
        if std::fs::remove_dir(dir).is_err() {
            break;
        }
        cur = dir.parent();
    }
}

/// Finds the `Data/`-equivalent root inside an unpacked Skyrim mod folder.
fn find_skyrim_payload_root(root: &Path) -> Option<PathBuf> {
    // 1. Direct `Data/` folder inside root.
    if let Some(data) = find_dir_ci(root, "Data")
        && looks_like_skyrim_data(&data)
    {
        return Some(data);
    }
    // 2. Files directly at root (e.g. `MyMod.esp` + `Textures/`).
    if looks_like_skyrim_data(root) {
        return Some(root.to_path_buf());
    }
    // 3. Single wrapper subfolder (e.g. `SkyUI_5_2_SE/SkyUI_SE.esp` or `ModName/Data/...`).
    let dirs: Vec<PathBuf> = std::fs::read_dir(root)
        .ok()?
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.is_dir())
        .collect();
    if dirs.len() == 1 {
        return find_skyrim_payload_root(&dirs[0]);
    }
    // 4. Common simple FOMOD / multi-root fallback: look for a `00 Core` / `Core` / `Data` folder.
    for d in &dirs {
        let name = d.file_name().unwrap_or_default().to_string_lossy().to_lowercase();
        if (name == "data" || name.starts_with("00")) && looks_like_skyrim_data(d) {
            return Some(d.clone());
        }
    }
    None
}

fn looks_like_skyrim_data(dir: &Path) -> bool {
    const DATA_DIRS: &[&str] = &[
        "meshes",
        "textures",
        "scripts",
        "interface",
        "sound",
        "music",
        "skse",
        "seq",
        "strings",
        "shadersfx",
        "grass",
        "lodsettings",
        "video",
        "source",
        "calientetools",
        "nemesis_engine",
        "distantlod",
    ];
    let Ok(entries) = std::fs::read_dir(dir) else {
        return false;
    };
    for entry in entries.flatten() {
        let p = entry.path();
        let name = entry.file_name().to_string_lossy().to_lowercase();
        if p.is_dir() && DATA_DIRS.contains(&name.as_str()) {
            return true;
        }
        if p.is_file()
            && (name.ends_with(".esp")
                || name.ends_with(".esm")
                || name.ends_with(".esl")
                || name.ends_with(".bsa")
                || name.ends_with(".ba2"))
        {
            return true;
        }
    }
    false
}

fn find_root_plugins(dir: &Path) -> Vec<String> {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut out: Vec<String> = entries
        .flatten()
        .filter(|e| e.path().is_file())
        .filter_map(|e| {
            let name = e.file_name().to_string_lossy().to_string();
            is_plugin_file(&name).then_some(name)
        })
        .collect();
    out.sort_by_key(|n| n.to_lowercase());
    out
}

fn is_plugin_file(name: &str) -> bool {
    let l = name.to_lowercase();
    l.ends_with(".esp") || l.ends_with(".esm") || l.ends_with(".esl")
}

fn clean_skyrim_mod_name(raw: &str) -> String {
    // Strip Nexus archive suffix like "-12604-5-2SE-154..." when clearly numeric Nexus IDs.
    let parts: Vec<&str> = raw.split('-').collect();
    if parts.len() >= 4
        && parts.last().is_some_and(|p| p.len() >= 8 && p.chars().all(|c| c.is_ascii_digit()))
    {
        if let Some(pos) = parts.iter().position(|p| p.len() >= 3 && p.chars().all(|c| c.is_ascii_digit()))
            && pos >= 1
        {
            return parts[..pos].join(" ").trim().to_string();
        }
    }
    raw.trim().to_string()
}

// ---------- Skyrim plugins.txt & load order ----------

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SkyrimPlugin {
    pub name: String,
    pub enabled: bool,
    pub is_base: bool,
}

const BASE_SKYRIM_PLUGINS: &[&str] = &[
    "skyrim.esm",
    "update.esm",
    "dawnguard.esm",
    "hearthfires.esm",
    "dragonborn.esm",
    "skyrimvr.esm",
];

fn is_base_plugin(name: &str) -> bool {
    BASE_SKYRIM_PLUGINS.contains(&name.to_lowercase().as_str())
}

/// Lists `.esp`/`.esm`/`.esl` plugins in `Data/`, merged with `plugins.txt` enablement & order.
pub fn list_skyrim_plugins(target: &ModTarget) -> Vec<SkyrimPlugin> {
    if !target.game.is_skyrim() {
        return Vec::new();
    }
    let disk_plugins = find_root_plugins(&target.data_dir());
    let disk_by_lower: HashMap<String, String> = disk_plugins
        .iter()
        .map(|n| (n.to_lowercase(), n.clone()))
        .collect();

    let mut ordered = Vec::new();
    let mut seen = HashSet::new();

    if let Some(txt_path) = target.plugins_txt_path()
        && let Ok(text) = std::fs::read_to_string(&txt_path)
    {
        let uses_star = target.game.uses_star_plugins_txt();
        for line in text.lines() {
            let trimmed = line.trim().trim_start_matches('\u{feff}');
            if trimmed.is_empty() || trimmed.starts_with('#') {
                continue;
            }
            let (enabled, raw_name) = if uses_star {
                if let Some(rest) = trimmed.strip_prefix('*') {
                    (true, rest.trim())
                } else {
                    (false, trimmed)
                }
            } else {
                (true, trimmed)
            };
            let lower = raw_name.to_lowercase();
            if let Some(real_name) = disk_by_lower.get(&lower)
                && seen.insert(lower)
            {
                let base = is_base_plugin(real_name);
                ordered.push(SkyrimPlugin {
                    name: real_name.clone(),
                    enabled: base || enabled,
                    is_base: base,
                });
            }
        }
    }

    // Ensure base game ESMs appear first if not already in plugins.txt.
    let mut missing_base = Vec::new();
    let mut missing_other = Vec::new();
    for name in disk_plugins {
        let lower = name.to_lowercase();
        if seen.contains(&lower) {
            continue;
        }
        if is_base_plugin(&name) {
            missing_base.push(SkyrimPlugin {
                name,
                enabled: true,
                is_base: true,
            });
        } else {
            missing_other.push(SkyrimPlugin {
                name,
                enabled: false,
                is_base: false,
            });
        }
    }
    let mut result = missing_base;
    result.extend(ordered);
    result.extend(missing_other);
    result
}

pub fn set_skyrim_plugin_enabled(
    target: &ModTarget,
    plugin_name: &str,
    on: bool,
) -> Result<(), String> {
    if is_base_plugin(plugin_name) {
        return Ok(());
    }
    let mut plugins = list_skyrim_plugins(target);
    let mut changed = false;
    for p in &mut plugins {
        if p.name.eq_ignore_ascii_case(plugin_name) {
            p.enabled = on;
            changed = true;
        }
    }
    if changed {
        save_skyrim_plugins(target, &plugins)?;
    }
    Ok(())
}

/// Moves a non-base plugin up (`delta = -1`) or down (`delta = 1`) in load order.
pub fn move_skyrim_plugin(target: &ModTarget, plugin_name: &str, delta: isize) -> Result<(), String> {
    let mut plugins = list_skyrim_plugins(target);
    let Some(idx) = plugins
        .iter()
        .position(|p| p.name.eq_ignore_ascii_case(plugin_name))
    else {
        return Ok(());
    };
    if plugins[idx].is_base {
        return Ok(());
    }
    let target_idx = (idx as isize + delta).clamp(0, plugins.len().saturating_sub(1) as isize) as usize;
    if target_idx != idx && !plugins[target_idx].is_base {
        plugins.swap(idx, target_idx);
        save_skyrim_plugins(target, &plugins)?;
    }
    Ok(())
}

fn save_skyrim_plugins(target: &ModTarget, plugins: &[SkyrimPlugin]) -> Result<(), String> {
    let Some(path) = target.plugins_txt_path() else {
        return Err("No Wine/Proton prefix found for this Skyrim install yet (start the game once first).".into());
    };
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|e| format!("can't create plugins.txt folder: {e}"))?;
    }
    let uses_star = target.game.uses_star_plugins_txt();
    let mut out = String::from("# This file is managed by SimpleGamesLinux.\r\n");
    for p in plugins {
        if p.is_base {
            continue;
        }
        if uses_star {
            if p.enabled {
                out.push('*');
            }
            out.push_str(&p.name);
            out.push_str("\r\n");
        } else if p.enabled {
            out.push_str(&p.name);
            out.push_str("\r\n");
        }
    }
    std::fs::write(&path, out).map_err(|e| format!("couldn't write plugins.txt: {e}"))
}

// ---------- shared filesystem helpers ----------

fn find_file_parent(dir: &Path, filename: &str, depth: usize) -> Option<PathBuf> {
    if dir.join(filename).is_file() {
        return Some(dir.to_path_buf());
    }
    if depth == 0 {
        return None;
    }
    let entries = std::fs::read_dir(dir).ok()?;
    for entry in entries.flatten() {
        let p = entry.path();
        if p.is_dir()
            && let Some(found) = find_file_parent(&p, filename, depth - 1)
        {
            return Some(found);
        }
    }
    None
}

fn find_dir_ci(parent: &Path, name: &str) -> Option<PathBuf> {
    std::fs::read_dir(parent)
        .ok()?
        .flatten()
        .map(|e| e.path())
        .find(|p| {
            p.is_dir()
                && p.file_name()
                    .is_some_and(|n| n.to_string_lossy().eq_ignore_ascii_case(name))
        })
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
    fn recognizes_skyrim_editions_only_when_installed() {
        let d = tmp("skyrim-detect");
        let se = d.join("SkyrimSE");
        std::fs::create_dir_all(se.join("Data")).unwrap();
        std::fs::write(se.join("SkyrimSE.exe"), b"exe").unwrap();
        std::fs::write(se.join("Data/Skyrim.esm"), b"esm").unwrap();
        let pfx = d.join("pfx");
        std::fs::create_dir_all(pfx.join("drive_c/users/steamuser/AppData/Local")).unwrap();

        let g = Game::new(
            "se".into(),
            "Skyrim Special Edition".into(),
            GameKind::Windows {
                exe: se.join("SkyrimSELauncher.exe"),
                prefix: pfx.clone(),
            },
            Source::Manual,
        );
        let t = detect(&g, &[]).unwrap();
        assert_eq!(t.game, Moddable::SkyrimSE);
        assert_eq!(t.dir, se);
        assert_eq!(
            t.plugins_txt_path(),
            Some(pfx.join("drive_c/users/steamuser/AppData/Local/Skyrim Special Edition/plugins.txt"))
        );

        // Missing Skyrim.esm means not detected as installed Skyrim.
        let missing = d.join("SkyrimLE");
        std::fs::create_dir_all(&missing).unwrap();
        std::fs::write(missing.join("TESV.exe"), b"exe").unwrap();
        let g_missing = Game::new(
            "le".into(),
            "Skyrim".into(),
            GameKind::Windows {
                exe: missing.join("TESV.exe"),
                prefix: pfx,
            },
            Source::Manual,
        );
        assert!(detect(&g_missing, &[]).is_none());

        let _ = std::fs::remove_dir_all(d);
    }

    #[test]
    fn skyrim_mods_stage_deploy_toggle_and_plugins_txt() {
        let d = tmp("skyrim-mods");
        let game_dir = d.join("SkyrimSE");
        std::fs::create_dir_all(game_dir.join("Data/Textures")).unwrap();
        std::fs::write(game_dir.join("SkyrimSE.exe"), b"exe").unwrap();
        std::fs::write(game_dir.join("Data/Skyrim.esm"), b"esm").unwrap();
        std::fs::write(game_dir.join("Data/Textures/existing.dds"), b"old").unwrap();

        let pfx = d.join("pfx");
        std::fs::create_dir_all(pfx.join("drive_c/users/steamuser/AppData/Local/Skyrim Special Edition")).unwrap();

        let target = ModTarget {
            game: Moddable::SkyrimSE,
            dir: game_dir.clone(),
            platform: Platform::Windows,
            via_steam: false,
            prefix: Some(pfx),
        };

        // Mod zip with Data/ folder inside and an overlapping texture.
        let z = d.join("CoolMod-1234-1-0-1700000000.zip");
        std::fs::write(
            &z,
            zip_of(&[
                ("Data/CoolMod.esp", b"esp"),
                ("Data/textures/existing.dds", b"new"),
                ("Data/Meshes/sword.nif", b"nif"),
            ]),
        )
        .unwrap();

        let added = add_for_target(&z, &target).unwrap();
        assert_eq!(added, ["CoolMod"]);
        assert!(game_dir.join("Data/CoolMod.esp").is_file());
        assert!(game_dir.join("Data/Meshes/sword.nif").is_file());
        assert_eq!(
            std::fs::read(game_dir.join("Data/Textures/existing.dds")).unwrap(),
            b"new"
        );

        let plugins = list_skyrim_plugins(&target);
        assert!(plugins.iter().any(|p| p.name == "Skyrim.esm" && p.is_base && p.enabled));
        assert!(plugins.iter().any(|p| p.name == "CoolMod.esp" && p.enabled));

        // Disabling restores existing.dds and removes CoolMod.esp from Data/ and plugins.txt.
        let listed = list_for_target(&target);
        assert_eq!(listed.len(), 1);
        assert!(listed[0].enabled);
        set_enabled_for_target(&target, &listed[0], false).unwrap();
        assert!(!game_dir.join("Data/CoolMod.esp").exists());
        assert!(!game_dir.join("Data/Meshes/sword.nif").exists());
        assert_eq!(
            std::fs::read(game_dir.join("Data/Textures/existing.dds")).unwrap(),
            b"old"
        );
        let plugins_after = list_skyrim_plugins(&target);
        assert!(!plugins_after.iter().any(|p| p.name == "CoolMod.esp"));

        // Re-enabling deploys again and activates plugin.
        let listed = list_for_target(&target);
        assert!(!listed[0].enabled);
        set_enabled_for_target(&target, &listed[0], true).unwrap();
        assert!(game_dir.join("Data/CoolMod.esp").is_file());
        assert!(
            list_skyrim_plugins(&target)
                .iter()
                .any(|p| p.name == "CoolMod.esp" && p.enabled)
        );

        let _ = std::fs::remove_dir_all(d);
    }

    #[test]
    fn installs_skyrim_fomod_with_collection_choices() {
        let d = tmp("fomod");
        let game_dir = d.join("SkyrimSE");
        std::fs::create_dir_all(game_dir.join("Data")).unwrap();
        std::fs::write(game_dir.join("SkyrimSE.exe"), b"exe").unwrap();
        std::fs::write(game_dir.join("Data/Skyrim.esm"), b"esm").unwrap();

        let target = ModTarget {
            game: Moddable::SkyrimSE,
            dir: game_dir.clone(),
            platform: Platform::Windows,
            via_steam: false,
            prefix: None,
        };

        let xml = br#"<config>
            <requiredInstallFiles>
                <folder source="00 Core" destination="" />
            </requiredInstallFiles>
            <installSteps>
                <installStep name="Options">
                    <optionalFileGroups>
                        <group name="Quality" type="SelectExactlyOne">
                            <plugins>
                                <plugin name="2K">
                                    <files><folder source="01 2K" destination="Data" /></files>
                                </plugin>
                                <plugin name="4K">
                                    <files><folder source="02 4K" destination="Data" /></files>
                                </plugin>
                            </plugins>
                        </group>
                    </optionalFileGroups>
                </installStep>
            </installSteps>
        </config>"#;

        let z = d.join("TestFomod.zip");
        std::fs::write(
            &z,
            zip_of(&[
                ("fomod/ModuleConfig.xml", xml),
                ("00 Core/CoreMod.esp", b"core"),
                ("01 2K/Textures/rock.dds", b"2k"),
                ("02 4K/Textures/rock.dds", b"4k"),
            ]),
        )
        .unwrap();

        let choices = vec![crate::nexus::FomodStepChoice {
            step_name: "Options".into(),
            groups: vec![("Quality".into(), vec!["4K".into()])],
        }];

        let added = add_for_target_with_fomod(&z, &target, &choices, Some("Test FOMOD")).unwrap();
        assert_eq!(added, ["Test FOMOD"]);
        assert!(game_dir.join("Data/CoreMod.esp").is_file());
        assert_eq!(
            std::fs::read(game_dir.join("Data/Textures/rock.dds")).unwrap(),
            b"4k"
        );
        let _ = std::fs::remove_dir_all(d);
    }

    #[test]
    fn installs_skse_from_archive() {
        let d = tmp("skse-archive");
        let game_dir = d.join("SkyrimSE");
        std::fs::create_dir_all(game_dir.join("Data")).unwrap();
        std::fs::write(game_dir.join("SkyrimSE.exe"), b"exe").unwrap();
        std::fs::write(game_dir.join("Data/Skyrim.esm"), b"esm").unwrap();

        let target = ModTarget {
            game: Moddable::SkyrimSE,
            dir: game_dir.clone(),
            platform: Platform::Windows,
            via_steam: false,
            prefix: None,
        };

        let skse_zip = d.join("skse64_2_02_06.zip");
        std::fs::write(
            &skse_zip,
            zip_of(&[
                ("skse64_2_02_06/skse64_loader.exe", b"loader"),
                ("skse64_2_02_06/skse64_1_6_1170.dll", b"dll"),
                ("skse64_2_02_06/Data/Scripts/Actor.pex", b"pex"),
            ]),
        )
        .unwrap();

        install_skse_from_archive(&skse_zip, &target).unwrap();
        assert!(game_dir.join("skse64_loader.exe").is_file());
        assert!(game_dir.join("skse64_1_6_1170.dll").is_file());
        assert!(game_dir.join("Data/Scripts/Actor.pex").is_file());
        assert_eq!(target.modded_exe(), Some(game_dir.join("skse64_loader.exe")));

        let _ = std::fs::remove_dir_all(d);
    }

    #[test]
    fn picks_skse_link_from_html() {
        let html = r#"
            <a href="beta/skse64_2_02_06.7z">Current AE 1.6.1170</a>
            <a href="beta/skse64_2_02_06_gog.7z">Current GOG 1.6.1179</a>
            <a href="beta/skse64_2_00_20.7z">SE 1.5.97</a>
            <a href="beta/sksevr_2_00_12.7z">VR</a>
            <a href="beta/skse_1_07_03.7z">LE</a>
        "#;
        assert_eq!(
            pick_skse_from_html(html, Moddable::SkyrimSE, Some("1.6.1170.0"), false)
                .unwrap()
                .url,
            "https://skse.silverlock.org/beta/skse64_2_02_06.7z"
        );
        assert_eq!(
            pick_skse_from_html(html, Moddable::SkyrimSE, Some("1.6.1179.0"), true)
                .unwrap()
                .url,
            "https://skse.silverlock.org/beta/skse64_2_02_06_gog.7z"
        );
        assert_eq!(
            pick_skse_from_html(html, Moddable::SkyrimSE, Some("1.5.97.0"), false)
                .unwrap()
                .url,
            "https://skse.silverlock.org/beta/skse64_2_00_20.7z"
        );
        assert_eq!(
            pick_skse_from_html(html, Moddable::SkyrimLE, None, false)
                .unwrap()
                .url,
            "https://skse.silverlock.org/beta/skse_1_07_03.7z"
        );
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
        assert!(add(&d.join("x.txt"), &mods).unwrap_err().contains("isn't a mod"));
        assert!(add(&d.join("missing.rar"), &mods).unwrap_err().contains("can't open"));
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
    fn adds_mods_from_rar_files() {
        let Some(rar_bin) = crate::deps::which("rar") else {
            return;
        };
        let d = tmp("rar");
        let mods = d.join("Mods");
        let src = d.join("src");
        manifest(&src.join("RarMod"), "Rar Mod", "test.rarmod");
        std::fs::write(src.join("RarMod/RarMod.dll"), b"dll").unwrap();
        let archive = d.join("RarMod.rar");
        let ok = std::process::Command::new(rar_bin)
            .current_dir(&src)
            .args(["a", "-idq"])
            .arg(&archive)
            .arg("RarMod")
            .status()
            .is_ok_and(|s| s.success());
        if ok {
            assert_eq!(add(&archive, &mods).unwrap(), ["Rar Mod"]);
            assert!(mods.join("RarMod/RarMod.dll").is_file());
        }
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
            prefix: None,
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
            prefix: None,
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
