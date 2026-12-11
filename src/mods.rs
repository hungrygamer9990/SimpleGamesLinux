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
        let local = find_dir_ci(&user_dir, "AppData")
            .and_then(|d| find_dir_ci(&d, "Local"))
            .unwrap_or_else(|| user_dir.join("AppData/Local"));
        let folder = match self.game {
            Moddable::SkyrimSE => {
                if self.is_gog_skyrim() || find_dir_ci(&local, "Skyrim Special Edition GOG").is_some() {
                    "Skyrim Special Edition GOG"
                } else {
                    "Skyrim Special Edition"
                }
            }
            Moddable::SkyrimLE => "Skyrim",
            Moddable::SkyrimVR => "Skyrim VR",
            Moddable::StardewValley => return None,
        };
        let dir = find_dir_ci(&local, folder).unwrap_or_else(|| local.join(folder));
        let existing = find_file_ci(&dir, "plugins.txt");
        Some(existing.unwrap_or_else(|| dir.join("plugins.txt")))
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
    // The page lists one build per game version ("build 2.3.1 (game version 1.7.104)"),
    // linking either an archive or, for some builds, the Nexus Mods page.
    if edition == Moddable::SkyrimSE {
        let listed = parse_skse_listing(html);
        if !listed.is_empty() {
            return pick_listed_skse(&listed, game_ver, is_gog);
        }
    }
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

/// One build as skse.silverlock.org lists it.
#[derive(Clone, Debug, PartialEq)]
struct ListedSkse {
    text: String,
    build: String,
    game_version: String,
    href: String,
}

/// Reads "… build X (game version Y): <a href=…>" entries for SKSE64 (not VR/classic).
fn parse_skse_listing(html: &str) -> Vec<ListedSkse> {
    fn num_after(text: &str, key: &str) -> Option<String> {
        let lower = text.to_lowercase();
        let at = lower.find(key)? + key.len();
        let v: String = text[at..]
            .trim_start()
            .chars()
            .take_while(|c| c.is_ascii_digit() || *c == '.')
            .collect();
        let v = v.trim_end_matches('.').to_string();
        (!v.is_empty()).then_some(v)
    }
    html.split("<p")
        .filter_map(|block| {
            let block = block.split("</p>").next().unwrap_or(block);
            let mut text = String::new();
            let mut in_tag = false;
            for c in block.chars() {
                match c {
                    '<' => in_tag = true,
                    '>' => in_tag = false,
                    _ if !in_tag => text.push(c),
                    _ => {}
                }
            }
            let text = text.split_whitespace().collect::<Vec<_>>().join(" ");
            let lower = text.to_lowercase();
            if lower.contains(" vr ") || lower.contains("classic") {
                return None;
            }
            let game_version = num_after(&text, "game version")?;
            let build = num_after(&text, "build")?;
            let href = extract_hrefs(block).into_iter().next()?;
            Some(ListedSkse {
                text,
                build,
                game_version,
                href,
            })
        })
        .collect()
}

fn pick_listed_skse(
    listed: &[ListedSkse],
    game_ver: Option<&str>,
    is_gog: bool,
) -> Result<LoaderRelease, String> {
    let fits = |e: &&ListedSkse| {
        game_ver.is_none_or(|v| v == e.game_version || v.starts_with(&format!("{}.", e.game_version)))
    };
    let is_gog_entry = |e: &&ListedSkse| e.text.to_lowercase().contains("gog");
    let picked = listed
        .iter()
        .filter(fits)
        .find(|e| is_gog_entry(e) == is_gog)
        .or_else(|| listed.iter().find(fits))
        .ok_or_else(|| {
            let known: Vec<&str> = listed.iter().map(|e| e.game_version.as_str()).collect();
            format!(
                "skse.silverlock.org has no SKSE64 build for Skyrim {} (it lists {}). SKSE may not support this game update yet.",
                game_ver.unwrap_or("?"),
                known.join(", ")
            )
        })?;
    let url = if picked.href.starts_with("http://") || picked.href.starts_with("https://") {
        picked.href.clone()
    } else {
        format!("https://skse.silverlock.org/{}", picked.href.trim_start_matches('/'))
    };
    Ok(LoaderRelease {
        tag: picked.build.clone(),
        url,
        size: 0,
    })
}

impl LoaderRelease {
    /// Some SKSE builds are only published on Nexus Mods: (game domain, mod id).
    pub fn nexus_page(&self) -> Option<(String, u64)> {
        let rest = self.url.split("nexusmods.com/").nth(1)?;
        let mut segs = rest.split(['/', '?']);
        let domain = segs.next()?.to_string();
        if segs.next()? != "mods" {
            return None;
        }
        let id = segs.next()?.parse().ok()?;
        Some((domain, id))
    }
}

/// Installs an SKSE archive downloaded from Nexus and records its version.
pub fn install_skse_from_nexus_archive(
    archive: &Path,
    target: &ModTarget,
    tag: &str,
) -> Result<String, String> {
    install_skse_from_archive(archive, target)?;
    let _ = std::fs::write(target.dir.join(".sgl-skse-version"), tag);
    Ok(tag.to_string())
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

/// SKSE's own files in Data/ (lowercase, `/`-separated), written when SKSE is installed.
const SKSE_FILES_LIST: &str = ".sgl-skse-files";

/// SKSE's own Data files, which mod deploys leave alone.
fn skse_protected_files(target: &ModTarget) -> HashSet<String> {
    std::fs::read_to_string(target.dir.join(SKSE_FILES_LIST))
        .unwrap_or_default()
        .lines()
        .map(|l| l.trim().to_lowercase())
        .filter(|l| !l.is_empty())
        .collect()
}

/// The game versions an SKSE build supports, from its runtime DLL names
/// (`skse64_1_7_104.dll` → `1.7.104`).
fn skse_runtime_versions(skse_root: &Path, game: Moddable) -> Vec<String> {
    let prefix = format!(
        "{}_",
        game.loader_exe().trim_end_matches("_loader.exe").to_lowercase()
    );
    std::fs::read_dir(skse_root)
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|e| {
            let n = e.file_name().to_string_lossy().to_lowercase();
            let mid = n.strip_prefix(&prefix)?.strip_suffix(".dll")?;
            (!mid.is_empty() && mid.chars().all(|c| c.is_ascii_digit() || c == '_'))
                .then(|| mid.replace('_', "."))
        })
        .collect()
}

/// Refuses an SKSE build made for another game version (Nexus hosts old builds), which
/// would put mismatched scripts into Data/.
fn check_skse_matches_game(skse_root: &Path, target: &ModTarget) -> Result<(), String> {
    let Some(game_ver) = target.game_version() else {
        return Ok(());
    };
    let builds = skse_runtime_versions(skse_root, target.game);
    if builds.is_empty() {
        return Ok(());
    }
    let matches = builds
        .iter()
        .any(|b| game_ver == *b || game_ver.starts_with(&format!("{b}.")));
    if matches {
        Ok(())
    } else {
        Err(format!(
            "this {} build is for Skyrim {}, but your game is {game_ver}. Use \"Install mod framework\" in the Mods tab to get the matching build.",
            target.game.loader(),
            builds.join(", ")
        ))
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
        check_skse_matches_game(&skse_root, target)?;

        // Remove older versioned SKSE runtime DLLs (e.g. skse64_1_5_97.dll) not in this build.
        let runtime_prefix = format!(
            "{}_1_",
            loader_name.trim_end_matches("_loader.exe").to_lowercase()
        );
        let new_top: HashSet<String> = std::fs::read_dir(&skse_root)
            .into_iter()
            .flatten()
            .flatten()
            .filter(|e| e.path().is_file())
            .map(|e| e.file_name().to_string_lossy().to_lowercase())
            .collect();
        for entry in std::fs::read_dir(&target.dir).into_iter().flatten().flatten() {
            let p = entry.path();
            if p.is_file() {
                let lower = entry.file_name().to_string_lossy().to_lowercase();
                if lower.starts_with(&runtime_prefix)
                    && lower.ends_with(".dll")
                    && !new_top.contains(&lower)
                {
                    let _ = std::fs::remove_file(&p);
                }
            }
        }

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
        // Copy Data/ (Scripts/*.pex, etc.) into game/Data/, replacing files that differ
        // only in letter case (an older SKSE's `Actor.pex` next to the new `actor.pex`
        // would otherwise leave the game loading the old script).
        if let Some(data_src) = find_dir_ci(&skse_root, "Data") {
            let data_dir = target.data_dir();
            let mut rels = Vec::new();
            collect_relative_files(&data_src, &data_src, &mut rels)?;
            let mut removed_dupes = 0usize;
            for rel in &rels {
                let dst = join_ci_path(&data_dir, rel);
                let parent = dst.parent().unwrap_or(&data_dir).to_path_buf();
                std::fs::create_dir_all(&parent)
                    .map_err(|e| format!("couldn't copy SKSE Data scripts: {e}"))?;
                let wanted = rel.file_name().unwrap_or_default().to_string_lossy().to_string();
                for e in std::fs::read_dir(&parent).into_iter().flatten().flatten() {
                    let n = e.file_name().to_string_lossy().to_string();
                    if n.eq_ignore_ascii_case(&wanted) && e.path().is_file() {
                        if n != wanted {
                            removed_dupes += 1;
                        }
                        let _ = std::fs::remove_file(e.path());
                    }
                }
                std::fs::copy(data_src.join(rel), parent.join(&wanted))
                    .map_err(|e| format!("couldn't copy SKSE Data scripts: {e}"))?;
            }
            if removed_dupes > 0 {
                crate::log::info(format!(
                    "Removed {removed_dupes} old SKSE script(s) whose names differed only in case."
                ));
            }
            // Remember SKSE's own Data files so mods never overwrite or remove them.
            let list: Vec<String> = rels
                .iter()
                .map(|r| r.to_string_lossy().replace('\\', "/").to_lowercase())
                .collect();
            let _ = std::fs::write(target.dir.join(SKSE_FILES_LIST), list.join("\n"));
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

fn nexus_ids_from_mod(target: &ModTarget, m: &ModInfo) -> HashSet<u64> {
    let mut ids = HashSet::new();
    if target.game.is_skyrim() {
        if let Some(meta) = read_skyrim_meta(&m.folder)
            && let Some(id) = meta.nexus_id
        {
            ids.insert(id);
        }
    } else {
        if let Ok(text) = std::fs::read_to_string(m.folder.join(".sgl-nexus-id"))
            && let Ok(id) = text.trim().parse::<u64>()
        {
            ids.insert(id);
        }
        if let Some(manifest) = read_manifest(&m.folder.join("manifest.json"))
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
    ids
}

/// Collects Nexus mod IDs already installed for `target` (via Stardew `manifest.json`
/// `UpdateKeys`, Skyrim stage folder names / metadata, and `.sgl-nexus-ids`).
pub fn installed_nexus_ids(target: &ModTarget) -> HashSet<u64> {
    let mut ids = HashSet::new();
    let mods_dir = target.mods_dir();
    if let Ok(text) = std::fs::read_to_string(mods_dir.join(".sgl-nexus-ids")) {
        for line in text.lines() {
            let id_part = line.split('\t').next().unwrap_or("").trim();
            if let Ok(id) = id_part.parse::<u64>() {
                ids.insert(id);
            }
        }
    }
    for m in list_for_target(target) {
        ids.extend(nexus_ids_from_mod(target, &m));
    }
    ids
}

/// Records a Nexus mod ID installed for `target` so future collection loads recognize it.
pub fn record_installed_nexus_id(target: &ModTarget, mod_id: u64) {
    record_installed_nexus_id_for(target, mod_id, &[]);
}

/// Records a Nexus mod ID and links it to the newly installed mod name(s) so deleting
/// that mod later clears the recorded Nexus ID cleanly.
pub fn record_installed_nexus_id_for(target: &ModTarget, mod_id: u64, mod_names: &[String]) {
    let dir = target.mods_dir();
    let _ = std::fs::create_dir_all(&dir);
    let mut linked_folders: Vec<String> = Vec::new();
    if !mod_names.is_empty() {
        for m in list_for_target(target) {
            let folder_name = m
                .folder
                .file_name()
                .map(|n| n.to_string_lossy().to_string())
                .unwrap_or_default();
            let matches = mod_names.iter().any(|wanted| {
                m.name.eq_ignore_ascii_case(wanted)
                    || folder_name.eq_ignore_ascii_case(wanted)
                    || folder_name.eq_ignore_ascii_case(&clean_folder_name(wanted))
            });
            if matches {
                if target.game.is_skyrim() {
                    if let Some(mut meta) = read_skyrim_meta(&m.folder) {
                        meta.nexus_id = Some(mod_id);
                        let _ = write_skyrim_meta(&m.folder, &meta);
                    }
                } else {
                    let _ = std::fs::write(m.folder.join(".sgl-nexus-id"), mod_id.to_string());
                }
                if !folder_name.is_empty() {
                    linked_folders.push(folder_name);
                }
            }
        }
    }

    let path = dir.join(".sgl-nexus-ids");
    let existing = std::fs::read_to_string(&path).unwrap_or_default();
    let needle = mod_id.to_string();
    let mut lines: Vec<String> = existing
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .map(str::to_string)
        .collect();

    if linked_folders.is_empty() {
        if !lines
            .iter()
            .any(|l| l.split('\t').next().unwrap_or("") == needle)
        {
            lines.push(needle);
            let _ = std::fs::write(&path, format!("{}\n", lines.join("\n")));
        }
        return;
    }

    // Drop bare `<id>` line in favor of `<id>\t<folder>` entries so removals can target it.
    lines.retain(|l| l != &needle);
    for folder in linked_folders {
        let entry = format!("{mod_id}\t{folder}");
        if !lines.iter().any(|l| l == &entry) {
            lines.push(entry);
        }
    }
    let _ = std::fs::write(&path, format!("{}\n", lines.join("\n")));
}

/// Removes a specific Nexus mod ID from `.sgl-nexus-ids` (unless a remaining mod still owns it).
pub fn remove_nexus_id(target: &ModTarget, mod_id: u64) {
    let path = target.mods_dir().join(".sgl-nexus-ids");
    let Ok(text) = std::fs::read_to_string(&path) else {
        return;
    };
    let needle = mod_id.to_string();
    let kept: Vec<&str> = text
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty() && l.split('\t').next().unwrap_or("") != needle)
        .collect();
    if kept.is_empty() {
        let _ = std::fs::remove_file(&path);
    } else {
        let _ = std::fs::write(&path, format!("{}\n", kept.join("\n")));
    }
}

fn remove_nexus_ids_for_mod(target: &ModTarget, m: &ModInfo) {
    let mods_dir = target.mods_dir();
    let path = mods_dir.join(".sgl-nexus-ids");
    let mod_folder_name = m
        .folder
        .file_name()
        .map(|n| n.to_string_lossy().to_string())
        .unwrap_or_default();
    let mut ids_to_drop = nexus_ids_from_mod(target, m);

    let existing = std::fs::read_to_string(&path).unwrap_or_default();
    for line in existing.lines() {
        if let Some((id_part, folder_part)) = line.trim().split_once('\t')
            && folder_part.eq_ignore_ascii_case(&mod_folder_name)
            && let Ok(id) = id_part.trim().parse::<u64>()
        {
            ids_to_drop.insert(id);
        }
    }

    let still_owned: HashSet<u64> = list_for_target(target)
        .into_iter()
        .filter(|other| other.folder != m.folder)
        .flat_map(|other| nexus_ids_from_mod(target, &other))
        .collect();

    if existing.is_empty() {
        return;
    }
    let kept: Vec<String> = existing
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .filter(|l| {
            let mut parts = l.splitn(2, '\t');
            let id_ok = parts.next().and_then(|s| s.parse::<u64>().ok());
            let folder_part = parts.next();
            if folder_part.is_some_and(|f| f.eq_ignore_ascii_case(&mod_folder_name)) {
                return false;
            }
            if let Some(id) = id_ok
                && ids_to_drop.contains(&id)
                && !still_owned.contains(&id)
            {
                return false;
            }
            true
        })
        .map(str::to_string)
        .collect();
    if kept.is_empty() {
        let _ = std::fs::remove_file(&path);
    } else {
        let _ = std::fs::write(&path, format!("{}\n", kept.join("\n")));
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

/// Removes a mod cleanly (disables/undeploys first for Skyrim, strips leftover/disabled
/// copies and cross-mod backups, updates plugins.txt, and clears recorded Nexus IDs).
pub fn remove_for_target(target: &ModTarget, m: &ModInfo) -> Result<(), String> {
    if target.game.is_skyrim() {
        cleanup_other_mod_backups(target, &m.folder);
        if m.enabled {
            set_skyrim_enabled(target, m, false)?;
        }
        cleanup_leftover_skyrim_mod_files(target, m);
        remove_nexus_ids_for_mod(target, m);
        remove_dir_all_writable(&m.folder)
            .map_err(|e| format!("couldn't remove {}: {e}", m.name))?;
        Ok(())
    } else {
        remove_nexus_ids_for_mod(target, m);
        remove_dir_all_writable(&m.folder)
            .map_err(|e| format!("couldn't remove {}: {e}", m.name))?;
        prune_empty_parents(&m.folder, &target.mods_dir());
        Ok(())
    }
}

/// Removes all installed mods for `target`, restoring vanilla backups and clearing
/// staged folders, leftover SKSE plugin DLLs/behavior outputs, plugins.txt entries, and
/// recorded Nexus IDs (keeps SKSE/SMAPI and vanilla game files).
pub fn wipe_all_mods_for_target(target: &ModTarget) -> Result<usize, String> {
    if target.game.is_skyrim() {
        let stage = target.mods_dir();
        let states = list_skyrim_states(&stage);
        let count = states.len();
        let data_dir = target.data_dir();
        let protected = skse_protected_files(target);

        // Identify files that existed before any staged mod deployed (vanilla backups):
        // if a mod has a backup file whose relative path is NOT in any other mod's files/,
        // it came from vanilla/pre-mod Data/ and should be restored.
        let mut all_mod_files: HashSet<String> = HashSet::new();
        for (dir, _) in &states {
            let files_dir = dir.join("files");
            if files_dir.is_dir() {
                let mut rels = Vec::new();
                if collect_relative_files(&files_dir, &files_dir, &mut rels).is_ok() {
                    for r in rels {
                        all_mod_files.insert(normalize_rel_ci(&r));
                    }
                }
            }
        }

        let mut removed_paths: HashSet<String> = HashSet::new();
        for (dir, meta) in &states {
            for rel_str in &meta.deployed {
                let norm = normalize_rel_ci(Path::new(rel_str));
                if protected.contains(&norm) || !removed_paths.insert(norm) {
                    continue;
                }
                let rel = Path::new(rel_str);
                if let Some(dst) = find_rel_ci(&data_dir, rel) {
                    let _ = std::fs::remove_file(&dst);
                    prune_empty_parents(&dst, &data_dir);
                }
                let dis = disabled_sibling_path(&data_dir.join(rel));
                if let Some(dis_dst) = find_rel_ci(&data_dir, dis.strip_prefix(&data_dir).unwrap_or(&dis)) {
                    let _ = std::fs::remove_file(&dis_dst);
                    prune_empty_parents(&dis_dst, &data_dir);
                }
            }
            // Restore any genuine vanilla backup (file not provided by any staged mod).
            let bak_dir = dir.join("backup");
            if bak_dir.is_dir() {
                let mut baks = Vec::new();
                if collect_relative_files(&bak_dir, &bak_dir, &mut baks).is_ok() {
                    for rel in baks {
                        let norm = normalize_rel_ci(&rel);
                        if !protected.contains(&norm) && !all_mod_files.contains(&norm) {
                            let dst = join_ci_path(&data_dir, &rel);
                            if let Some(parent) = dst.parent() {
                                let _ = std::fs::create_dir_all(parent);
                            }
                            let _ = std::fs::rename(bak_dir.join(&rel), &dst);
                        }
                    }
                }
            }
            // Also sweep any leftover identical files for disabled mods.
            if !meta.enabled {
                let files_dir = dir.join("files");
                let mut rels = Vec::new();
                if files_dir.is_dir() && collect_relative_files(&files_dir, &files_dir, &mut rels).is_ok() {
                    for rel in rels {
                        let norm = normalize_rel_ci(&rel);
                        if protected.contains(&norm) || !removed_paths.insert(norm) {
                            continue;
                        }
                        if let Some(dst) = find_rel_ci(&data_dir, &rel)
                            && files_identical(&files_dir.join(&rel), &dst)
                        {
                            let _ = std::fs::remove_file(&dst);
                            prune_empty_parents(&dst, &data_dir);
                        }
                    }
                }
            }
        }

        if stage.is_dir() {
            for entry in std::fs::read_dir(&stage).into_iter().flatten().flatten() {
                let p = entry.path();
                if p.is_dir() {
                    let _ = remove_dir_all_writable(&p);
                } else {
                    let _ = std::fs::remove_file(&p);
                }
            }
        }
        // Remove any remaining SKSE/Plugins DLLs/configs (untracked or .disabled) while
        // preserving SKSE's own scripts recorded in .sgl-skse-files.
        if let Some(plugins_dir) = skse_plugins_dir(target) {
            for entry in std::fs::read_dir(&plugins_dir).into_iter().flatten().flatten() {
                let p = entry.path();
                let rel = p
                    .strip_prefix(&data_dir)
                    .map(normalize_rel_ci)
                    .unwrap_or_default();
                if !protected.contains(&rel) {
                    if p.is_dir() {
                        let _ = remove_dir_all_writable(&p);
                    } else {
                        let _ = std::fs::remove_file(&p);
                    }
                }
            }
        }
        // Remove mod-only tool/generated folders (never vanilla Video/Strings/ShadersFX).
        for folder in [
            "Nemesis_Engine",
            "Pandora_Engine",
            "CalienteTools",
            "fomod",
            "BashTags",
            "Seq",
            "OStim",
            "OSA",
        ] {
            if let Some(dir) = find_dir_ci(&data_dir, folder) {
                let _ = remove_dir_all_writable(&dir);
            }
        }
        if let Some(meshes) = find_dir_ci(&data_dir, "Meshes")
            && let Some(actors) = find_dir_ci(&meshes, "actors")
            && let Some(ch) = find_dir_ci(&actors, "character")
            && let Some(behaviors) = find_dir_ci(&ch, "behaviors")
        {
            let _ = remove_dir_all_writable(&behaviors);
            prune_empty_parents(&behaviors, &data_dir);
        }
        if let Some(scripts) = find_dir_ci(&data_dir, "Scripts") {
            for entry in std::fs::read_dir(&scripts).into_iter().flatten().flatten() {
                let p = entry.path();
                let rel = p
                    .strip_prefix(&data_dir)
                    .map(normalize_rel_ci)
                    .unwrap_or_default();
                if protected.contains(&rel) {
                    continue;
                }
                let lower = entry.file_name().to_string_lossy().to_lowercase();
                if p.is_file()
                    && (lower.starts_with("nemesis_")
                        || lower.starts_with("fnis")
                        || lower == "genericracecontroller.pex")
                {
                    let _ = std::fs::remove_file(&p);
                }
            }
        }
        let _ = std::fs::remove_file(target.dir.join(BEHAVIORS_STAMP));
        if target.plugins_txt_path().is_some() {
            let current = list_skyrim_plugins(target);
            let _ = save_skyrim_plugins(target, &current);
        }
        Ok(count)
    } else {
        let mods = list_for_target(target);
        let count = mods.len();
        for m in &mods {
            remove_for_target(target, m)?;
        }
        let _ = std::fs::remove_file(target.mods_dir().join(".sgl-nexus-ids"));
        Ok(count)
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
    #[serde(default, skip_serializing_if = "Option::is_none")]
    nexus_id: Option<u64>,
}

fn read_skyrim_meta(mod_dir: &Path) -> Option<SkyrimModMeta> {
    let text = std::fs::read_to_string(mod_dir.join(SKYRIM_META_FILE)).ok()?;
    serde_json::from_str(&text).ok()
}

fn list_skyrim_states(stage_root: &Path) -> Vec<(PathBuf, SkyrimModMeta)> {
    let Ok(entries) = std::fs::read_dir(stage_root) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for entry in entries.flatten() {
        let dir = entry.path();
        if !dir.is_dir() {
            continue;
        }
        let fname = entry.file_name().to_string_lossy().to_string();
        if fname.starts_with(UNPACK) {
            continue;
        }
        if let Some(meta) = read_skyrim_meta(&dir) {
            out.push((dir, meta));
        }
    }
    out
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
            find_skyrim_payload_root(source).ok_or_else(|| no_skyrim_mod_in_dir(source, &file_name, target))?
        };
        let display_name = override_name
            .map(str::to_string)
            .unwrap_or_else(|| clean_skyrim_mod_name(&file_name));
        if let Err(e) = reject_32bit_animations(&payload, target, &file_name) {
            let _ = std::fs::remove_dir_all(&fomod_tmp);
            return Err(e);
        }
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
            find_skyrim_payload_root(&unpack).ok_or_else(|| no_skyrim_mod_in_dir(&unpack, &file_name, target))?
        };
        let display_name = override_name
            .map(str::to_string)
            .unwrap_or_else(|| clean_skyrim_mod_name(&stem));
        reject_32bit_animations(&payload, target, &file_name)?;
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

/// Like `no_skyrim_mod_in`, but says so when the mod is meant for the game folder
/// (DLLs/EXEs next to the game's .exe, e.g. DLL loaders and ENB), which isn't a Data mod.
fn no_skyrim_mod_in_dir(dir: &Path, name: &str, target: &ModTarget) -> String {
    let mut root_files = Vec::new();
    collect_root_game_files(dir, 0, &mut root_files);
    if root_files.is_empty() {
        return no_skyrim_mod_in(name);
    }
    root_files.sort();
    root_files.dedup();
    let shown: Vec<String> = root_files.iter().take(4).cloned().collect();
    format!(
        "{name} goes in the game folder next to {} (it has {}), not in Data/. SimpleGamesLinux only installs Data mods, so copy those files into {} by hand.",
        target.game.game_exe_name(),
        shown.join(", "),
        target.dir.display()
    )
}

/// .dll / .exe files outside an SKSE plugins folder (up to two folders deep).
fn collect_root_game_files(dir: &Path, depth: usize, out: &mut Vec<String>) {
    let Ok(rd) = std::fs::read_dir(dir) else { return };
    for e in rd.flatten() {
        let p = e.path();
        let name = e.file_name().to_string_lossy().to_string();
        let lower = name.to_lowercase();
        if p.is_dir() {
            if depth < 2 && lower != "skse" && lower != "plugins" && lower != "fomod" {
                collect_root_game_files(&p, depth + 1, out);
            }
        } else if lower.ends_with(".dll") || lower.ends_with(".exe") {
            out.push(name);
        }
    }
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
    let old_nexus_id = existing
        .as_ref()
        .and_then(|old| read_skyrim_meta(&old.folder))
        .and_then(|meta| meta.nexus_id);
    if let Some(old) = existing {
        cleanup_other_mod_backups(target, &old.folder);
        if old.enabled {
            set_skyrim_enabled(target, &old, false)?;
        }
        let _ = remove_dir_all_writable(&old.folder);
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
        nexus_id: old_nexus_id,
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

    let protected = skse_protected_files(target);
    let is_protected = |rel: &Path| {
        protected.contains(&rel.to_string_lossy().replace('\\', "/").to_lowercase())
    };

    if on {
        let mut rels = Vec::new();
        collect_relative_files(&files_dir, &files_dir, &mut rels)?;
        let mut deployed = Vec::with_capacity(rels.len());
        let mut kept_skse = 0usize;
        for rel in rels {
            if is_protected(&rel) {
                kept_skse += 1;
                continue;
            }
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
        if kept_skse > 0 {
            crate::log::warn(format!(
                "{}: skipped {kept_skse} file(s) that would have replaced SKSE's own scripts.",
                m.name
            ));
        }
        meta.deployed = deployed;
        meta.enabled = true;
        write_skyrim_meta(&m.folder, &meta)?;
        for plugin in &meta.plugins {
            let _ = set_skyrim_plugin_enabled(target, plugin, true);
        }
    } else {
        let other_mods = list_skyrim_states(&target.mods_dir());
        for rel_str in &meta.deployed {
            let rel = Path::new(rel_str);
            // Installed over by SKSE since: leave SKSE's file in place.
            if is_protected(rel) {
                continue;
            }
            let norm = normalize_rel_ci(rel);
            let overwritten_by_other = other_mods.iter().any(|(odir, ometa)| {
                ometa.enabled
                    && *odir != m.folder
                    && find_rel_ci(&odir.join("backup"), rel).is_some()
            });
            if overwritten_by_other {
                continue;
            }
            let dst = find_rel_ci(&data_dir, rel).unwrap_or_else(|| data_dir.join(rel));
            if dst.is_file() {
                let _ = std::fs::remove_file(&dst);
            }
            let disabled_dst = disabled_sibling_path(&dst);
            let still_owned = other_mods.iter().find(|(odir, ometa)| {
                ometa.enabled
                    && *odir != m.folder
                    && find_rel_ci(&odir.join("files"), rel).is_some()
            });
            if still_owned.is_none() && disabled_dst.is_file() {
                let _ = std::fs::remove_file(&disabled_dst);
            }
            let bak = find_rel_ci(&backup_dir, rel).unwrap_or_else(|| backup_dir.join(rel));
            if bak.is_file() {
                if let Some(parent) = dst.parent() {
                    let _ = std::fs::create_dir_all(parent);
                }
                let _ = std::fs::rename(&bak, &dst);
            } else if let Some((odir, _)) = still_owned
                && let Some(other_src) = find_rel_ci(&odir.join("files"), rel)
            {
                if let Some(parent) = dst.parent() {
                    let _ = std::fs::create_dir_all(parent);
                }
                let _ = std::fs::copy(&other_src, &dst);
            }
            prune_empty_parents(&dst, &data_dir);
            let _ = norm;
        }
        let _ = remove_dir_all_writable(&backup_dir);
        meta.deployed.clear();
        meta.enabled = false;
        write_skyrim_meta(&m.folder, &meta)?;

        // Sync plugins.txt now that removed plugins are no longer in Data/ (or keep
        // plugins still provided by another active mod).
        if !meta.plugins.is_empty() && target.plugins_txt_path().is_some() {
            let current = list_skyrim_plugins(target);
            let _ = save_skyrim_plugins(target, &current);
        }
    }
    Ok(())
}

fn normalize_rel_ci(rel: &Path) -> String {
    rel.to_string_lossy().replace('\\', "/").to_lowercase()
}

fn find_rel_ci(base: &Path, rel: &Path) -> Option<PathBuf> {
    let direct = base.join(rel);
    if direct.is_file() {
        return Some(direct);
    }
    let mut cur = base.to_path_buf();
    for comp in rel.components() {
        let wanted = comp.as_os_str().to_string_lossy();
        let next = std::fs::read_dir(&cur)
            .ok()?
            .flatten()
            .find(|e| e.file_name().to_string_lossy().eq_ignore_ascii_case(&wanted))?
            .path();
        cur = next;
    }
    cur.is_file().then_some(cur)
}

fn disabled_sibling_path(p: &Path) -> PathBuf {
    let mut os = p.as_os_str().to_os_string();
    os.push(".disabled");
    PathBuf::from(os)
}

fn files_identical(a: &Path, b: &Path) -> bool {
    let (Ok(ma), Ok(mb)) = (std::fs::metadata(a), std::fs::metadata(b)) else {
        return false;
    };
    if ma.len() != mb.len() {
        return false;
    }
    match (std::fs::read(a), std::fs::read(b)) {
        (Ok(ba), Ok(bb)) => ba == bb,
        _ => false,
    }
}

/// Ensures removing `deleted_mod` never leaves its files inside another mod's `backup/`
/// folder (which would otherwise resurrect deleted files when that other mod is turned off).
fn cleanup_other_mod_backups(target: &ModTarget, deleted_mod: &Path) {
    let deleted_files = deleted_mod.join("files");
    let deleted_backup = deleted_mod.join("backup");
    let mods = list_skyrim_states(&target.mods_dir());
    for (other_dir, _) in &mods {
        if *other_dir == deleted_mod {
            continue;
        }
        let other_backup = other_dir.join("backup");
        if !other_backup.is_dir() {
            continue;
        }
        let mut rels = Vec::new();
        if collect_relative_files(&other_backup, &other_backup, &mut rels).is_err() {
            continue;
        }
        for rel in rels {
            if find_rel_ci(&deleted_files, &rel).is_none() {
                continue;
            }
            let other_bak_file = other_backup.join(&rel);
            if let Some(del_bak) = find_rel_ci(&deleted_backup, &rel) {
                let _ = std::fs::copy(&del_bak, &other_bak_file);
            } else if let Some(replacement) = mods.iter().find_map(|(cdir, cmeta)| {
                (cmeta.enabled && *cdir != deleted_mod && *cdir != *other_dir)
                    .then(|| find_rel_ci(&cdir.join("files"), &rel))
                    .flatten()
            }) {
                let _ = std::fs::copy(&replacement, &other_bak_file);
            } else {
                let _ = std::fs::remove_file(&other_bak_file);
                prune_empty_parents(&other_bak_file, &other_backup);
            }
        }
    }
}

/// Removes any leftover files in `Data/` (or `.disabled` copies) left behind by a deleted
/// Skyrim mod (for example when disabled or from stale metadata).
fn cleanup_leftover_skyrim_mod_files(target: &ModTarget, m: &ModInfo) {
    let files_dir = m.folder.join("files");
    if !files_dir.is_dir() {
        return;
    }
    let mut rels = Vec::new();
    if collect_relative_files(&files_dir, &files_dir, &mut rels).is_err() {
        return;
    }
    let data_dir = target.data_dir();
    let protected = skse_protected_files(target);
    let other_mods = list_skyrim_states(&target.mods_dir());
    let mut touched_plugins = false;
    for rel in rels {
        if protected.contains(&normalize_rel_ci(&rel)) {
            continue;
        }
        let still_owned = other_mods.iter().any(|(odir, ometa)| {
            ometa.enabled
                && *odir != m.folder
                && find_rel_ci(&odir.join("files"), &rel).is_some()
        });
        if still_owned {
            continue;
        }
        let mod_file = files_dir.join(&rel);
        if let Some(dst) = find_rel_ci(&data_dir, &rel)
            && files_identical(&mod_file, &dst)
        {
            if rel.parent().is_none_or(|p| p.as_os_str().is_empty())
                && is_plugin_file(&rel.to_string_lossy())
            {
                touched_plugins = true;
            }
            let _ = std::fs::remove_file(&dst);
            prune_empty_parents(&dst, &data_dir);
        }
        let disabled_rel = disabled_sibling_path(&rel);
        if let Some(dis_dst) = find_rel_ci(&data_dir, &disabled_rel) {
            let _ = std::fs::remove_file(&dis_dst);
            prune_empty_parents(&dis_dst, &data_dir);
        }
    }
    if touched_plugins && target.plugins_txt_path().is_some() {
        let current = list_skyrim_plugins(target);
        let _ = save_skyrim_plugins(target, &current);
    }
}

fn remove_dir_all_writable(dir: &Path) -> std::io::Result<()> {
    match std::fs::remove_dir_all(dir) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::PermissionDenied => {
            fn make_writable(p: &Path) {
                if let Ok(meta) = std::fs::metadata(p) {
                    let mut perms = meta.permissions();
                    if perms.readonly() {
                        perms.set_readonly(false);
                        let _ = std::fs::set_permissions(p, perms);
                    }
                }
                if p.is_dir() {
                    for entry in std::fs::read_dir(p).into_iter().flatten().flatten() {
                        make_writable(&entry.path());
                    }
                }
            }
            make_writable(dir);
            std::fs::remove_dir_all(dir)
        }
        Err(e) => Err(e),
    }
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
    "_resourcepack.esl",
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

fn find_file_ci(parent: &Path, name: &str) -> Option<PathBuf> {
    std::fs::read_dir(parent)
        .ok()?
        .flatten()
        .map(|e| e.path())
        .find(|p| {
            p.is_file()
                && p.file_name()
                    .is_some_and(|n| n.to_string_lossy().eq_ignore_ascii_case(name))
        })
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


// ---------- Skyrim health checks (SKSE plugins, Address Library, animations) ----------

/// An SKSE plugin that didn't load at the last game start.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SksePluginIssue {
    pub file: String,
    pub name: String,
    /// What SKSE said.
    pub reason: String,
    /// What to do about it, in plain words.
    pub hint: String,
}

#[derive(Clone, Debug)]
pub struct SkseReport {
    pub log: PathBuf,
    /// When the game last started (the log's time).
    pub when: Option<std::time::SystemTime>,
    pub runtime: Option<String>,
    pub loaded: Vec<String>,
    /// Issues whose DLLs are still active in `Data/SKSE/Plugins/`.
    pub issues: Vec<SksePluginIssue>,
    /// Issues from the log whose DLLs were already removed/disabled since last game start.
    pub resolved_since_run: usize,
}

/// SKSE's log from the last game start, inside the game's prefix.
pub fn skse_log_path(target: &ModTarget) -> Option<PathBuf> {
    let log_name = match target.game {
        Moddable::SkyrimSE => "skse64.log",
        Moddable::SkyrimLE => "skse.log",
        Moddable::SkyrimVR => "sksevr.log",
        Moddable::StardewValley => return None,
    };
    let users = target.prefix.as_ref()?.join("drive_c/users");
    let mut best: Option<(std::time::SystemTime, PathBuf)> = None;
    for user in std::fs::read_dir(users).ok()?.flatten() {
        let my_games = user.path().join("Documents/My Games");
        for game in std::fs::read_dir(&my_games).into_iter().flatten().flatten() {
            let log = game.path().join("SKSE").join(log_name);
            if let Ok(t) = std::fs::metadata(&log).and_then(|m| m.modified())
                && best.as_ref().is_none_or(|(bt, _)| t > *bt)
            {
                best = Some((t, log));
            }
        }
    }
    best.map(|(_, p)| p)
}

pub fn skse_plugins_dir(target: &ModTarget) -> Option<PathBuf> {
    find_dir_ci(&target.data_dir(), "SKSE").and_then(|d| find_dir_ci(&d, "Plugins"))
}

pub fn read_skse_report(target: &ModTarget) -> Option<SkseReport> {
    let log = skse_log_path(target)?;
    let text = std::fs::read(&log).ok()?;
    let text = String::from_utf8_lossy(&text);
    let when = std::fs::metadata(&log).and_then(|m| m.modified()).ok();
    let game_ver = target.game_version();
    let (runtime, loaded, raw_issues) = parse_skse_log(&text, game_ver.as_deref());
    let addrlib_ok = address_library_ok(target);
    let game_label = game_ver
        .as_deref()
        .map(|v| v.trim_end_matches(".0").to_string())
        .unwrap_or_else(|| "this game version".into());
    let plugins_dir = skse_plugins_dir(target);

    let mut issues = Vec::new();
    let mut resolved_since_run = 0usize;
    for mut issue in raw_issues {
        let still_active = plugins_dir
            .as_ref()
            .and_then(|dir| find_file_ci(dir, &issue.file))
            .is_some();
        if !still_active {
            resolved_since_run += 1;
            continue;
        }
        if addrlib_ok == Some(true) && issue.reason.to_lowercase().contains("address library") {
            issue.hint = format!(
                "Needs a build recompiled for Skyrim {game_label} (Address Library is already up to date)."
            );
        }
        issues.push(issue);
    }

    Some(SkseReport {
        log,
        when,
        runtime,
        loaded,
        issues,
        resolved_since_run,
    })
}

/// Active staged mods that deployed `SKSE/Plugins/<dll_file>` (case-insensitive).
pub fn mods_owning_skse_plugin(target: &ModTarget, dll_file: &str) -> Vec<ModInfo> {
    if !target.game.is_skyrim() {
        return Vec::new();
    }
    let needle = format!("skse/plugins/{}", dll_file.to_lowercase());
    list_skyrim(&target.mods_dir())
        .into_iter()
        .filter(|m| m.enabled)
        .filter(|m| {
            let in_meta = read_skyrim_meta(&m.folder).is_some_and(|meta| {
                meta.deployed
                    .iter()
                    .any(|p| p.replace('\\', "/").to_lowercase() == needle)
            });
            in_meta
                || find_rel_ci(&m.folder.join("files"), Path::new(&needle)).is_some()
        })
        .collect()
}

/// Renames `Data/SKSE/Plugins/<dll_file>` to `<dll_file>.disabled` so SKSE stops
/// trying to load an incompatible DLL on startup.
pub fn disable_skse_plugin_dll(target: &ModTarget, dll_file: &str) -> Result<(), String> {
    let Some(dir) = skse_plugins_dir(target) else {
        return Ok(());
    };
    let Some(path) = find_file_ci(&dir, dll_file) else {
        return Ok(());
    };
    let dest = disabled_sibling_path(&path);
    if dest.exists() {
        let _ = std::fs::remove_file(&dest);
    }
    std::fs::rename(&path, &dest)
        .map_err(|e| format!("couldn't disable {dll_file}: {e}"))
}

fn parse_skse_log(
    text: &str,
    game_ver: Option<&str>,
) -> (Option<String>, Vec<String>, Vec<SksePluginIssue>) {
    let game = game_ver
        .map(|v| v.trim_end_matches(".0").to_string())
        .unwrap_or_else(|| "this game version".into());
    let mut runtime = None;
    let mut loaded = Vec::new();
    let mut issues: Vec<SksePluginIssue> = Vec::new();
    for line in text.lines() {
        let line = line.trim();
        if let Some(rest) = line.strip_prefix("SKSE64 runtime: initialize (version = ")
            .or_else(|| line.strip_prefix("SKSE runtime: initialize (version = "))
            .or_else(|| line.strip_prefix("SKSEVR runtime: initialize (version = "))
        {
            runtime = rest.split_whitespace().next().map(str::to_string);
            continue;
        }
        let Some(rest) = line.strip_prefix("plugin ") else { continue };
        let Some((file, after)) = rest.split_once(" (") else { continue };
        let file = file.trim().to_string();
        // "(00000001 Bug Fixes SSE 0000000A) disabled, reason 0 (handle 0)"
        let (inner, tail) = after.split_once(')').unwrap_or((after, ""));
        let mut words: Vec<&str> = inner.split_whitespace().collect();
        if words.len() >= 2 {
            words.remove(0);
            words.pop();
        }
        let name = if words.is_empty() { file.clone() } else { words.join(" ") };
        let tail = tail.trim().trim_start_matches(',').trim();
        if tail.starts_with("loaded correctly") {
            loaded.push(name);
            continue;
        }
        let trimmed_handle = if let Some(pos) = tail.rfind("(handle ")
            && tail[pos..].ends_with(')')
        {
            tail[..pos].trim()
        } else {
            tail
        };
        let reason = trimmed_handle
            .trim_start_matches("disabled,")
            .trim()
            .trim_end_matches(" 0")
            .trim()
            .to_string();
        if reason.is_empty() {
            continue;
        }
        let r = reason.to_lowercase();
        let hint = if r.contains("address library") {
            format!("Needs Address Library for Skyrim {game}. If it's already up to date, this plugin needs an update for {game}.")
        } else if r.contains("incompatible with current version") {
            format!("Not updated for Skyrim {game} yet. Look for a newer version on its mod page, or turn the mod off for now.")
        } else if r.contains("no version data") {
            "Built for old Skyrim SE (1.5.97). Install the Anniversary Edition (AE / NG) version of this mod.".into()
        } else if r.contains("fatal error") {
            format!("Fatal error while loading on Skyrim {game}. This plugin is incompatible — turn the mod off or disable the DLL.")
        } else if r.contains("couldn't load") || r.contains("failed") {
            "Couldn't be loaded: a file it needs is probably missing (check the mod's requirements).".into()
        } else {
            "Didn't load. Check the mod page for a version that matches your game.".into()
        };
        if !issues.iter().any(|i| i.file.eq_ignore_ascii_case(&file)) {
            issues.push(SksePluginIssue {
                file,
                name,
                reason,
                hint,
            });
        }
    }
    (runtime, loaded, issues)
}

/// Havok `.hkx` files start with a packfile header whose layout byte says the pointer size:
/// 4 for old Skyrim (LE, 32-bit), 8 for Skyrim SE/AE/VR. LE files break SE: characters
/// freeze or T-pose.
fn hkx_is_32bit(path: &Path) -> bool {
    let mut head = [0u8; 0x14];
    let Ok(mut f) = std::fs::File::open(path) else { return false };
    if f.read_exact(&mut head).is_err() {
        return false;
    }
    head[..8] == [0x57, 0xE0, 0xE0, 0x57, 0x10, 0xC0, 0xC0, 0x10] && head[0x10] == 4
}

/// 32-bit `.hkx` files under `dir` (paths relative to it).
fn find_32bit_hkx(dir: &Path) -> Vec<PathBuf> {
    let mut rels = Vec::new();
    let _ = collect_relative_files(dir, dir, &mut rels);
    rels.into_iter()
        .filter(|r| r.extension().is_some_and(|e| e.eq_ignore_ascii_case("hkx")))
        // Only what the game loads: tools such as Nemesis keep LE templates elsewhere.
        .filter(|r| {
            r.components()
                .next()
                .is_some_and(|c| c.as_os_str().to_string_lossy().eq_ignore_ascii_case("meshes"))
        })
        .filter(|r| hkx_is_32bit(&dir.join(r)))
        .collect()
}

fn reject_32bit_animations(payload: &Path, target: &ModTarget, file_name: &str) -> Result<(), String> {
    if target.game == Moddable::SkyrimLE {
        return Ok(());
    }
    let bad = find_32bit_hkx(payload);
    if bad.is_empty() {
        return Ok(());
    }
    let shown: Vec<String> = bad
        .iter()
        .take(3)
        .map(|p| p.file_name().unwrap_or_default().to_string_lossy().to_string())
        .collect();
    Err(format!(
        "{file_name} is made for the old Skyrim (Legendary Edition): {} of its animation files ({}{}) are 32-bit, and {} can't use them — characters freeze or T-pose. Get the Special Edition version of this mod (nexusmods.com/skyrimspecialedition) instead.",
        bad.len(),
        shown.join(", "),
        if bad.len() > 3 { ", …" } else { "" },
        target.game.edition_label()
    ))
}

/// Installed, turned-on mods carrying 32-bit (Skyrim LE) animation files:
/// (mod folder, mod name, how many files).
pub fn mods_with_32bit_animations(target: &ModTarget) -> Vec<(PathBuf, String, usize)> {
    if !target.game.is_skyrim() || target.game == Moddable::SkyrimLE {
        return Vec::new();
    }
    list_skyrim(&target.mods_dir())
        .into_iter()
        .filter(|m| m.enabled)
        .filter_map(|m| {
            let n = find_32bit_hkx(&m.folder.join("files")).len();
            (n > 0).then_some((m.folder, m.name, n))
        })
        .collect()
}

/// Is there an Address Library database for this game version? None when it can't tell
/// (no SKSE / unknown version).
pub fn address_library_ok(target: &ModTarget) -> Option<bool> {
    if !target.game.is_skyrim() || target.loader_version().is_none() {
        return None;
    }
    let raw_ver = target.game_version()?;
    let ver = raw_ver.replace('.', "-");
    let ver4 = if raw_ver.split('.').count() == 3 {
        format!("{ver}-0")
    } else {
        ver.clone()
    };
    let Some(plugins) = skse_plugins_dir(target) else {
        return Some(false);
    };
    let wanted = [
        format!("versionlib-{ver}.bin"),
        format!("version-{ver}.bin"),
        format!("versionlib-{ver4}.bin"),
        format!("version-{ver4}.bin"),
    ];
    Some(std::fs::read_dir(plugins).into_iter().flatten().flatten().any(|e| {
        let n = e.file_name().to_string_lossy().to_lowercase();
        wanted.iter().any(|w| *w == n)
    }))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BehaviorTool {
    Pandora,
    Nemesis,
    Fnis,
}

impl BehaviorTool {
    pub fn label(self) -> &'static str {
        match self {
            BehaviorTool::Pandora => "Pandora",
            BehaviorTool::Nemesis => "Nemesis",
            BehaviorTool::Fnis => "FNIS",
        }
    }
}

/// Animation (behavior) generator state for a Skyrim install.
#[derive(Clone, Debug)]
pub struct BehaviorState {
    /// The generator to run, and its .exe.
    pub tool: Option<(BehaviorTool, PathBuf)>,
    /// Every generator found (more than one usually means conflicts).
    pub found: Vec<BehaviorTool>,
    /// Mods changed since the generator last ran here (or it never ran).
    pub needs_run: bool,
    pub last_run: Option<u64>,
}

const BEHAVIORS_STAMP: &str = ".sgl-behaviors-generated";

fn find_behavior_tools(data: &Path) -> Vec<(BehaviorTool, PathBuf)> {
    let mut out = Vec::new();
    for (tool, exe) in [
        (BehaviorTool::Pandora, "Pandora Behaviour Engine+.exe"),
        (BehaviorTool::Pandora, "Pandora Behaviour Engine.exe"),
        (BehaviorTool::Nemesis, "Nemesis Unlimited Behavior Engine.exe"),
        (BehaviorTool::Fnis, "GenerateFNISforUsers.exe"),
    ] {
        if out.iter().any(|(t, _)| *t == tool) {
            continue;
        }
        if let Some(dir) = find_file_parent(data, exe, 3) {
            out.push((tool, dir.join(exe)));
        }
    }
    out
}

pub fn behavior_state(target: &ModTarget) -> BehaviorState {
    let found = find_behavior_tools(&target.data_dir());
    let last_run = std::fs::read_to_string(target.dir.join(BEHAVIORS_STAMP))
        .ok()
        .and_then(|s| s.trim().parse::<u64>().ok());
    // Latest change to any staged mod (installed, turned on or off).
    let latest_change = std::fs::read_dir(target.mods_dir())
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|e| std::fs::metadata(e.path().join(SKYRIM_META_FILE)).ok())
        .filter_map(|m| m.modified().ok())
        .filter_map(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|d| d.as_secs())
        .max();
    let needs_run = !found.is_empty()
        && match (last_run, latest_change) {
            (None, _) => true,
            (Some(run), Some(change)) => change > run,
            (Some(_), None) => false,
        };
    BehaviorState {
        tool: found.first().cloned(),
        found: found.iter().map(|(t, _)| *t).collect(),
        needs_run,
        last_run,
    }
}

/// The generated master behavior file; a generator run rewrites it.
pub fn master_behavior_file(target: &ModTarget) -> Option<PathBuf> {
    let meshes = find_dir_ci(&target.data_dir(), "Meshes")?;
    let actors = find_dir_ci(&meshes, "actors")?;
    let character = find_dir_ci(&actors, "character")?;
    let behaviors = find_dir_ci(&character, "behaviors")?;
    std::fs::read_dir(&behaviors)
        .ok()?
        .flatten()
        .find(|e| e.file_name().to_string_lossy().eq_ignore_ascii_case("0_master.hkx"))
        .map(|e| e.path())
}

pub fn record_behaviors_generated(target: &ModTarget) {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let _ = std::fs::write(target.dir.join(BEHAVIORS_STAMP), now.to_string());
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
    fn skse_install_replaces_case_duplicates_and_mods_cannot_overwrite_it() {
        let d = tmp("skse-case");
        let game_dir = d.join("SkyrimSE");
        std::fs::create_dir_all(game_dir.join("Data/Scripts")).unwrap();
        std::fs::write(game_dir.join("SkyrimSE.exe"), b"exe").unwrap();
        std::fs::write(game_dir.join("Data/Skyrim.esm"), b"esm").unwrap();
        // Left behind by an older SKSE with different capitalisation.
        std::fs::write(game_dir.join("Data/Scripts/Actor.pex"), b"old").unwrap();
        std::fs::write(game_dir.join("Data/Scripts/SKSE.pex"), b"old").unwrap();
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
                ("skse64_2_02_06/Data/Scripts/actor.pex", b"new"),
                ("skse64_2_02_06/Data/Scripts/skse.pex", b"new"),
            ]),
        )
        .unwrap();
        install_skse_from_archive(&skse_zip, &target).unwrap();
        let mut names: Vec<String> = std::fs::read_dir(game_dir.join("Data/Scripts"))
            .unwrap()
            .flatten()
            .map(|e| e.file_name().to_string_lossy().to_string())
            .collect();
        names.sort();
        assert_eq!(names, vec!["actor.pex", "skse.pex"]);
        assert_eq!(std::fs::read(game_dir.join("Data/Scripts/skse.pex")).unwrap(), b"new");
        assert_eq!(
            skse_runtime_versions(&game_dir, Moddable::SkyrimSE),
            vec!["1.6.1170".to_string()]
        );

        // A mod that bundles old SKSE scripts can't replace them, and turning it off
        // doesn't delete them.
        let mod_zip = d.join("OldMod.zip");
        std::fs::write(
            &mod_zip,
            zip_of(&[
                ("OldMod.esp", b"esp"),
                ("Scripts/SKSE.pex", b"bundled-old"),
                ("Scripts/OldMod.pex", b"mine"),
            ]),
        )
        .unwrap();
        add_for_target(&mod_zip, &target).unwrap();
        let data = game_dir.join("Data");
        assert_eq!(std::fs::read(data.join("Scripts/skse.pex")).unwrap(), b"new");
        assert!(!data.join("Scripts/SKSE.pex").exists());
        assert!(data.join("Scripts/OldMod.pex").is_file());
        let m = list_skyrim(&target.mods_dir()).into_iter().next().unwrap();
        set_skyrim_enabled(&target, &m, false).unwrap();
        assert_eq!(std::fs::read(data.join("Scripts/skse.pex")).unwrap(), b"new");
        assert!(!data.join("Scripts/OldMod.pex").exists());

        let _ = std::fs::remove_dir_all(d);
    }

    #[test]
    fn picks_skse_build_for_the_game_version() {
        let html = r#"
      <p class="topic"><b>Downloads</b></p>
      <p>Current Anniversary Edition build 2.3.1 (game version 1.7.104):
         <a href="https://www.nexusmods.com/skyrimspecialedition/mods/30379?tab=files">Nexus</a>
      </p>
	  <p>Current GOG Anniversary Edition build 2.2.6 (game version 1.6.1179):
         <a href="https://skse.silverlock.org/beta/skse64_2_02_06_gog.7z">Download 7z File</a>
      </p>
      <p>Current Special Edition build 2.0.20 (game version 1.5.97):
         <a href="https://skse.silverlock.org/beta/skse64_2_00_20.7z">Download 7z File</a>
      </p>
      <p>Current classic build 1.7.3: <a href="beta/skse_1_07_03_installer.exe">Download installer</a></p>
      <p>Current VR build 2.0.12 (game version 1.4.15): <a href="https://skse.silverlock.org/beta/sksevr_2_00_12.7z">Download 7z File</a></p>
        "#;
        let ae = pick_skse_from_html(html, Moddable::SkyrimSE, Some("1.7.104.0"), false).unwrap();
        assert_eq!(ae.tag, "2.3.1");
        assert_eq!(ae.nexus_page(), Some(("skyrimspecialedition".into(), 30379)));
        let gog = pick_skse_from_html(html, Moddable::SkyrimSE, Some("1.6.1179.0"), true).unwrap();
        assert_eq!(gog.url, "https://skse.silverlock.org/beta/skse64_2_02_06_gog.7z");
        assert_eq!(gog.nexus_page(), None);
        let se = pick_skse_from_html(html, Moddable::SkyrimSE, Some("1.5.97.0"), false).unwrap();
        assert_eq!(se.url, "https://skse.silverlock.org/beta/skse64_2_00_20.7z");
        let err = pick_skse_from_html(html, Moddable::SkyrimSE, Some("1.8.1.0"), false).unwrap_err();
        assert!(err.contains("no SKSE64 build for Skyrim 1.8.1.0"), "{err}");
        // Unknown game version: the first (current) build.
        assert_eq!(pick_skse_from_html(html, Moddable::SkyrimSE, None, false).unwrap().tag, "2.3.1");
    }

    #[test]
    fn refuses_skyrim_le_animation_mods_on_se() {
        let d = tmp("le-hkx");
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
        let header = |ptr: u8| {
            let mut h = vec![0x57, 0xE0, 0xE0, 0x57, 0x10, 0xC0, 0xC0, 0x10, 0, 0, 0, 0, 8, 0, 0, 0];
            h.extend([ptr, 1, 0, 1, 3, 0, 0, 0]);
            h
        };
        let le = header(4);
        let se = header(8);
        let le_zip = d.join("OldBehaviors.zip");
        std::fs::write(
            &le_zip,
            zip_of(&[("meshes/actors/character/defaultmale.hkx", &le)]),
        )
        .unwrap();
        let err = add_for_target(&le_zip, &target).unwrap_err();
        assert!(err.contains("Legendary Edition"), "{err}");
        assert!(list_skyrim(&target.mods_dir()).is_empty());

        let se_zip = d.join("NewBehaviors.zip");
        std::fs::write(
            &se_zip,
            zip_of(&[("meshes/actors/character/defaultmale.hkx", &se)]),
        )
        .unwrap();
        add_for_target(&se_zip, &target).unwrap();
        assert!(mods_with_32bit_animations(&target).is_empty());
        // An LE template inside a tool's own folder isn't loaded by the game: allowed.
        let tool_zip = d.join("Tool.zip");
        std::fs::write(
            &tool_zip,
            zip_of(&[
                ("Nemesis_Engine/cached_behaviors/0_master.hkx", &le),
                ("meshes/actors/character/behaviors/x.hkx", &se),
            ]),
        )
        .unwrap();
        add_for_target(&tool_zip, &target).unwrap();
        assert!(mods_with_32bit_animations(&target).is_empty());
        let _ = std::fs::remove_dir_all(d);
    }

    #[test]
    fn reads_skse_plugin_problems() {
        let log = "SKSE64 runtime: initialize (version = 2.3.1 01070680 01DD893B7B67EB3A, os = 6.2 (9200))
checking plugin BugFixesSSE.dll
plugin BugFixesSSE.dll (00000001 Bug Fixes SSE 0000000A) disabled, address library needs to be updated 0 (handle 0)
checking plugin cbp.dll
plugin cbp.dll (00000000  00000000) no version data 0 (handle 0)
plugin skee64.dll (00000001 skee 00000001) disabled, incompatible with current version of the game 0 (handle 0)
plugin AchievementsModsEnablerLoader.dll (00000001 Achievements Mods Enabler Loader 00000001) loaded correctly (handle 1)
";
        let (runtime, loaded, issues) = parse_skse_log(log, Some("1.7.104.0"));
        assert_eq!(runtime.as_deref(), Some("2.3.1"));
        assert_eq!(loaded, vec!["Achievements Mods Enabler Loader"]);
        assert_eq!(issues.len(), 3);
        assert_eq!(issues[0].name, "Bug Fixes SSE");
        assert!(issues[0].hint.contains("Address Library for Skyrim 1.7.104"));
        assert_eq!(issues[1].file, "cbp.dll");
        assert!(issues[1].hint.contains("1.5.97"));
        assert_eq!(issues[2].name, "skee");
        assert!(issues[2].hint.contains("Not updated for Skyrim 1.7.104"));
    }

    #[test]
    fn removing_skyrim_mod_cleans_data_backups_plugins_txt_and_nexus_ids() {
        let d = tmp("remove-skyrim-clean");
        let game_dir = d.join("SkyrimSE");
        let pfx = d.join("pfx");
        let plugins_dir = pfx.join("drive_c/users/steamuser/AppData/Local/Skyrim Special Edition");
        std::fs::create_dir_all(game_dir.join("Data/SKSE/Plugins")).unwrap();
        std::fs::create_dir_all(&plugins_dir).unwrap();
        std::fs::write(game_dir.join("SkyrimSE.exe"), b"exe").unwrap();
        std::fs::write(game_dir.join("Data/Skyrim.esm"), b"esm").unwrap();
        // Capitalized Plugins.txt as created by Proton/Wine.
        let plugins_txt = plugins_dir.join("Plugins.txt");
        std::fs::write(&plugins_txt, "*ModA.esp\r\n").unwrap();

        let target = ModTarget {
            game: Moddable::SkyrimSE,
            dir: game_dir.clone(),
            platform: Platform::Windows,
            via_steam: true,
            prefix: Some(pfx.clone()),
        };
        assert_eq!(target.plugins_txt_path().as_deref(), Some(plugins_txt.as_path()));

        let zip_a = d.join("ModA.zip");
        std::fs::write(
            &zip_a,
            zip_of(&[
                ("ModA.esp", b"esp-a"),
                ("SKSE/Plugins/Shared.dll", b"old-a"),
                ("SKSE/Plugins/OnlyA.dll", b"only-a"),
            ]),
        )
        .unwrap();
        let added_a = add_for_target(&zip_a, &target).unwrap();
        record_installed_nexus_id_for(&target, 11111, &added_a);

        let zip_b = d.join("ModB.zip");
        std::fs::write(
            &zip_b,
            zip_of(&[
                ("ModB.esp", b"esp-b"),
                ("SKSE/Plugins/Shared.dll", b"new-b"),
            ]),
        )
        .unwrap();
        let added_b = add_for_target(&zip_b, &target).unwrap();
        record_installed_nexus_id_for(&target, 22222, &added_b);

        assert!(installed_nexus_ids(&target).contains(&11111));
        assert!(installed_nexus_ids(&target).contains(&22222));
        assert_eq!(
            std::fs::read(game_dir.join("Data/SKSE/Plugins/Shared.dll")).unwrap(),
            b"new-b"
        );

        // Disable OnlyA.dll via the helper, then delete ModA.
        disable_skse_plugin_dll(&target, "OnlyA.dll").unwrap();
        assert!(game_dir.join("Data/SKSE/Plugins/OnlyA.dll.disabled").is_file());

        let mod_a = list_for_target(&target)
            .into_iter()
            .find(|m| m.name == "ModA")
            .unwrap();
        remove_for_target(&target, &mod_a).unwrap();

        // ModA is gone from staging, Data/, Plugins.txt, and .sgl-nexus-ids;
        // ModB's Shared.dll stays intact and ModA's Shared.dll was stripped from ModB's backup.
        assert!(!mod_a.folder.exists());
        assert!(!game_dir.join("Data/ModA.esp").exists());
        assert!(!game_dir.join("Data/SKSE/Plugins/OnlyA.dll").exists());
        assert!(!game_dir.join("Data/SKSE/Plugins/OnlyA.dll.disabled").exists());
        assert_eq!(
            std::fs::read(game_dir.join("Data/SKSE/Plugins/Shared.dll")).unwrap(),
            b"new-b"
        );
        let ptxt = std::fs::read_to_string(&plugins_txt).unwrap();
        assert!(!ptxt.contains("ModA.esp"), "{ptxt}");
        assert!(ptxt.contains("ModB.esp"), "{ptxt}");
        assert!(!installed_nexus_ids(&target).contains(&11111));
        assert!(installed_nexus_ids(&target).contains(&22222));

        // Removing ModB must NOT resurrect ModA's old Shared.dll!
        let mod_b = list_for_target(&target)
            .into_iter()
            .find(|m| m.name == "ModB")
            .unwrap();
        remove_for_target(&target, &mod_b).unwrap();
        assert!(!game_dir.join("Data/SKSE/Plugins/Shared.dll").exists());
        assert!(!installed_nexus_ids(&target).contains(&22222));

        // Wipe all mods removes multiple overlapping mods cleanly while keeping vanilla/SKSE files.
        let vanilla = game_dir.join("Data/Skyrim.esm");
        add_for_target(&zip_a, &target).unwrap();
        add_for_target(&zip_b, &target).unwrap();
        assert_eq!(list_for_target(&target).len(), 2);
        assert_eq!(wipe_all_mods_for_target(&target).unwrap(), 2);
        assert!(list_for_target(&target).is_empty());
        assert!(vanilla.is_file());
        assert!(!game_dir.join("Data/ModA.esp").exists());
        assert!(!game_dir.join("Data/ModB.esp").exists());
        assert!(!game_dir.join("Data/SKSE/Plugins/Shared.dll").exists());
        assert!(installed_nexus_ids(&target).is_empty());

        let _ = std::fs::remove_dir_all(d);
    }

    #[test]
    fn skse_report_filters_resolved_and_maps_owners() {
        let d = tmp("skse-report-live");
        let game_dir = d.join("SkyrimSE");
        let skse_dir = d.join("pfx/drive_c/users/steamuser/Documents/My Games/Skyrim Special Edition/SKSE");
        std::fs::create_dir_all(game_dir.join("Data/SKSE/Plugins")).unwrap();
        std::fs::create_dir_all(&skse_dir).unwrap();
        std::fs::write(game_dir.join("SkyrimSE.exe"), b"exe").unwrap();
        std::fs::write(game_dir.join("Data/Skyrim.esm"), b"esm").unwrap();
        std::fs::write(
            skse_dir.join("skse64.log"),
            "SKSE64 runtime: initialize (version = 2.3.1 01070680)\n\
             plugin ConsoleUtilSSE.dll (00000001 ConsoleUtilSSE 01040000) must be recompiled for new address library 0 (handle 0)\n\
             plugin fnis_aa.dll (00000001 fnis_aa 03010010) disabled, fatal error occurred while loading plugin 0 (handle 3)\n",
        )
        .unwrap();

        let target = ModTarget {
            game: Moddable::SkyrimSE,
            dir: game_dir.clone(),
            platform: Platform::Windows,
            via_steam: true,
            prefix: Some(d.join("pfx")),
        };

        let zip = d.join("ConsoleUtilSSE.zip");
        std::fs::write(&zip, zip_of(&[("SKSE/Plugins/ConsoleUtilSSE.dll", b"dll")])).unwrap();
        add_for_target(&zip, &target).unwrap();

        let report = read_skse_report(&target).unwrap();
        assert_eq!(report.issues.len(), 1);
        assert_eq!(report.resolved_since_run, 1); // fnis_aa.dll is not on disk
        assert_eq!(report.issues[0].file, "ConsoleUtilSSE.dll");
        let owners = mods_owning_skse_plugin(&target, "ConsoleUtilSSE.dll");
        assert_eq!(owners.len(), 1);
        assert_eq!(owners[0].name, "ConsoleUtilSSE");

        disable_skse_plugin_dll(&target, "ConsoleUtilSSE.dll").unwrap();
        let report2 = read_skse_report(&target).unwrap();
        assert!(report2.issues.is_empty());
        assert_eq!(report2.resolved_since_run, 2);

        let _ = std::fs::remove_dir_all(d);
    }

    /// Reads (never changes) a real install: `SGL_SKYRIM_DIR=… SGL_SKYRIM_PFX=… cargo test -- --ignored live_health`.
    #[test]
    #[ignore]
    fn live_health_checks() {
        let (Ok(dir), Ok(pfx)) = (std::env::var("SGL_SKYRIM_DIR"), std::env::var("SGL_SKYRIM_PFX")) else {
            return;
        };
        let target = ModTarget {
            game: Moddable::SkyrimSE,
            dir: PathBuf::from(dir),
            platform: Platform::Windows,
            via_steam: true,
            prefix: Some(PathBuf::from(pfx)),
        };
        eprintln!("game {:?} skse {:?}", target.game_version(), target.loader_version());
        eprintln!("address library ok: {:?}", address_library_ok(&target));
        let b = behavior_state(&target);
        eprintln!("behaviors: tool {:?} found {:?} needs_run {}", b.tool, b.found, b.needs_run);
        eprintln!("master: {:?}", master_behavior_file(&target));
        eprintln!("LE animation mods: {:?}", mods_with_32bit_animations(&target));
        let r = read_skse_report(&target).expect("skse log");
        eprintln!("skse {:?}: {} loaded, {} issues", r.runtime, r.loaded.len(), r.issues.len());
        for i in &r.issues {
            eprintln!("  {} ({}): {}", i.name, i.file, i.hint);
        }
    }

    /// Talks to skse.silverlock.org: `cargo test -- --ignored live_skse`.
    #[test]
    #[ignore]
    fn live_skse_pick() {
        let html = net::get_text("https://skse.silverlock.org/").unwrap();
        let rel = pick_skse_from_html(&html, Moddable::SkyrimSE, Some("1.7.104.0"), false).unwrap();
        eprintln!("{rel:?} nexus={:?}", rel.nexus_page());
        assert!(!rel.url.contains("2_00_20"));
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
