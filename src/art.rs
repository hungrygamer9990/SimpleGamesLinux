//! Cover art: Steam's cache, the web (looked up by game name), images in the game's
//! folder, or the icon inside the .exe.

use crate::model::{GameKind, normalize};
use crate::net;
use crate::paths::Paths;
use crate::steam;
use serde::Deserialize;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{Sender, channel};

pub struct ArtJob {
    pub id: String,
    pub name: String,
    pub kind: GameKind,
    pub online: bool,
}

/// Starts the background worker. `done(id, art)` is called for every job.
pub fn spawn_worker(
    paths: Paths,
    steam_roots: Vec<PathBuf>,
    done: impl Fn(String, Option<PathBuf>) + Send + 'static,
) -> Sender<ArtJob> {
    let (tx, rx) = channel::<ArtJob>();
    std::thread::spawn(move || {
        for job in rx {
            let art = find_art(&job, &paths, &steam_roots);
            done(job.id, art);
        }
    });
    tx
}

fn find_art(job: &ArtJob, paths: &Paths, steam_roots: &[PathBuf]) -> Option<PathBuf> {
    let base = paths.art.join(format!("{}-{}", job.id, unique()));
    match &job.kind {
        GameKind::Steam { appid } => {
            if let Some(cached) = steam::cached_cover(steam_roots, *appid) {
                let dest = base.with_extension("jpg");
                if std::fs::copy(&cached, &dest).is_ok() {
                    return Some(dest);
                }
            }
            if job.online {
                return steam_cover(*appid, &base);
            }
            None
        }
        GameKind::Native { exe } | GameKind::Windows { exe, .. } => {
            if job.online
                && let Some(appid) = store_search(&job.name)
                && let Some(art) = steam_cover(appid, &base)
            {
                return Some(art);
            }
            if let Some(dir) = exe.parent()
                && let Some(img) = local_image(dir, &job.name)
                && let Some(art) = import_image(&img, &base)
            {
                return Some(art);
            }
            if exe
                .extension()
                .is_some_and(|e| e.eq_ignore_ascii_case("exe"))
            {
                return exe_icon(exe, &base);
            }
            None
        }
    }
}

fn unique() -> u128 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0)
}

#[derive(Deserialize)]
struct StoreSearch {
    #[serde(default)]
    items: Vec<StoreItem>,
}

#[derive(Deserialize)]
struct StoreItem {
    id: u32,
    name: String,
}

/// Finds a game on the Steam store by name. Only returns confident matches.
fn store_search(name: &str) -> Option<u32> {
    let url = format!(
        "https://store.steampowered.com/api/storesearch/?term={}&l=english&cc=US",
        url_encode(name)
    );
    let found: StoreSearch = net::get_json(&url).ok()?;
    best_match(name, &found.items)
}

fn best_match(name: &str, items: &[StoreItem]) -> Option<u32> {
    let query = normalize(name);
    if query.len() < 2 {
        return None;
    }
    // Numbers must agree, or "The Witcher 3" would match "The Witcher".
    let numbers = |s: &str| -> Vec<String> {
        s.split(|c: char| !c.is_ascii_digit())
            .filter(|t| !t.is_empty())
            .map(String::from)
            .collect()
    };
    let wanted = numbers(name);
    let scored = items
        .iter()
        .filter(|item| numbers(&item.name) == wanted)
        .map(|item| {
            (
                strsim::normalized_levenshtein(&query, &normalize(&item.name)),
                item,
            )
        })
        .max_by(|a, b| a.0.total_cmp(&b.0));
    match scored {
        Some((score, item)) if score >= 0.8 => Some(item.id),
        // "The Witcher 3" → "The Witcher 3: Wild Hunt": accept the top hit if it starts with the query.
        _ => items
            .first()
            .filter(|top| {
                query.len() >= 5
                    && normalize(&top.name).starts_with(&query)
                    && numbers(&top.name) == wanted
            })
            .map(|top| top.id),
    }
}

fn url_encode(s: &str) -> String {
    s.bytes()
        .map(|b| match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                (b as char).to_string()
            }
            _ => format!("%{b:02X}"),
        })
        .collect()
}

/// Portrait cover from Steam's CDN, or the store header image as a fallback.
fn steam_cover(appid: u32, base: &Path) -> Option<PathBuf> {
    let urls = [
        format!(
            "https://shared.cloudflare.steamstatic.com/store_item_assets/steam/apps/{appid}/library_600x900.jpg"
        ),
        format!("https://cdn.cloudflare.steamstatic.com/steam/apps/{appid}/library_600x900.jpg"),
    ];
    for url in urls {
        if let Some(path) = save_image_from(&url, base) {
            return Some(path);
        }
    }
    // Newer apps use hashed asset URLs; the store API knows the header image's.
    let details: serde_json::Value = net::get_json(&format!(
        "https://store.steampowered.com/api/appdetails?appids={appid}"
    ))
    .ok()?;
    let header = details[appid.to_string()]["data"]["header_image"].as_str()?;
    save_image_from(header, base)
}

fn save_image_from(url: &str, base: &Path) -> Option<PathBuf> {
    let bytes = net::get_image(url).ok()?;
    image::load_from_memory(&bytes).ok()?;
    let ext = match image::guess_format(&bytes).ok()? {
        image::ImageFormat::Png => "png",
        _ => "jpg",
    };
    let dest = base.with_extension(ext);
    std::fs::write(&dest, bytes).ok()?;
    Some(dest)
}

/// Subfolder names that hold a game's binaries rather than being the game's folder.
const GENERIC_SUBDIRS: &[&str] = &[
    "bin", "bin32", "bin64", "game", "binaries", "win64", "win32", "x64", "x86", "x86_64", "amd64",
    "linux", "linux64", "windows", "release", "app", "data",
];

/// An image file in the game's folder that looks like its art or icon.
fn local_image(dir: &Path, game_name: &str) -> Option<PathBuf> {
    let name = normalize(game_name);
    let mut best: Option<(i32, u64, PathBuf)> = None;
    // The exe's folder, plus its parents while the exe sits in a generic subfolder
    // (game/, bin/, Binaries/Win64): the art is usually at the game's top folder.
    let mut bases = vec![dir.to_path_buf()];
    let mut current = dir;
    while bases.len() < 4 {
        let name = current
            .file_name()
            .unwrap_or_default()
            .to_string_lossy()
            .to_lowercase();
        match current.parent() {
            Some(parent) if GENERIC_SUBDIRS.contains(&name.as_str()) => {
                bases.push(parent.to_path_buf());
                current = parent;
            }
            _ => break,
        }
    }
    let mut dirs = Vec::new();
    for base in bases {
        for sub in ["", "icons", "Icons", "icon", "res", "resources"] {
            dirs.push(base.join(sub));
        }
    }
    for d in dirs {
        let Ok(entries) = std::fs::read_dir(&d) else {
            continue;
        };
        for e in entries.flatten() {
            let path = e.path();
            let Some(ext) = path.extension().map(|x| x.to_string_lossy().to_lowercase()) else {
                continue;
            };
            if !["png", "jpg", "jpeg", "ico", "bmp"].contains(&ext.as_str()) {
                continue;
            }
            let stem = normalize(&path.file_stem().unwrap_or_default().to_string_lossy());
            let mut score = 0;
            if ["cover", "boxart", "poster", "capsule", "folder"]
                .iter()
                .any(|k| stem.contains(k))
            {
                score += 100;
            }
            if !name.is_empty()
                && (stem.contains(&name) || name.contains(&stem))
                && !stem.is_empty()
            {
                score += 70;
            }
            if stem.contains("icon") || stem.starts_with("goggame") {
                score += 60;
            }
            if stem.contains("logo") {
                score += 40;
            }
            if ext == "ico" {
                score += 30;
            }
            if score < 30 {
                continue;
            }
            let size = e.metadata().map(|m| m.len()).unwrap_or(0);
            if best
                .as_ref()
                .is_none_or(|(s, sz, _)| score > *s || (score == *s && size > *sz))
            {
                best = Some((score, size, path));
            }
        }
    }
    best.map(|(_, _, p)| p)
}

/// Copies a picture into the art cache (PNG/JPEG as-is, others converted to PNG).
pub fn import_image(src: &Path, base: &Path) -> Option<PathBuf> {
    let bytes = std::fs::read(src).ok()?;
    let img = image::load_from_memory(&bytes).ok()?;
    if img.width() < 16 || img.height() < 16 {
        return None;
    }
    match image::guess_format(&bytes).ok()? {
        image::ImageFormat::Png | image::ImageFormat::Jpeg => {
            let ext = if image::guess_format(&bytes).ok()? == image::ImageFormat::Png {
                "png"
            } else {
                "jpg"
            };
            let dest = base.with_extension(ext);
            std::fs::write(&dest, &bytes).ok()?;
            Some(dest)
        }
        _ => {
            let dest = base.with_extension("png");
            img.save_with_format(&dest, image::ImageFormat::Png).ok()?;
            Some(dest)
        }
    }
}

/// The application icon stored inside a Windows .exe, saved as PNG.
pub fn exe_icon(exe: &Path, base: &Path) -> Option<PathBuf> {
    use pelite::PeFile;
    let size = std::fs::metadata(exe).ok()?.len();
    if size > 512 * 1024 * 1024 {
        return None;
    }
    let bytes = std::fs::read(exe).ok()?;
    let pe = PeFile::from_bytes(&bytes).ok()?;
    let resources = pe.resources().ok()?;
    let mut best: Option<image::DynamicImage> = None;
    for group in resources.icons().flatten().take(4) {
        let (_, icon) = group;
        let mut ico = Vec::new();
        if icon.write(&mut ico).is_err() {
            continue;
        }
        if let Ok(img) = image::load_from_memory_with_format(&ico, image::ImageFormat::Ico)
            && best.as_ref().is_none_or(|b| img.width() > b.width())
        {
            best = Some(img);
        }
    }
    let img = best?;
    if img.width() < 16 {
        return None;
    }
    let dest = base.with_extension("png");
    img.save_with_format(&dest, image::ImageFormat::Png).ok()?;
    Some(dest)
}

/// "ProductName" from the .exe's version info, e.g. "Hollow Knight". Used for naming.
pub fn exe_product_name(exe: &Path) -> Option<String> {
    let name = exe_version_value(exe, "ProductName")?;
    let generic = ["", "unity player", "unreal engine", "game", "launcher"];
    (!generic.contains(&name.to_lowercase().as_str()) && name.len() < 80).then_some(name)
}

/// "CompanyName" from the .exe's version info, e.g. "Team Cherry": the developer, whose
/// name games often use as a folder for their saves. Engine makers are left out.
pub fn exe_company_name(exe: &Path) -> Option<String> {
    let name = exe_version_value(exe, "CompanyName")?;
    let lower = name.to_lowercase();
    let generic = [
        "",
        "unity technologies",
        "unity technologies aps",
        "epic games, inc.",
        "epic games",
        "microsoft corporation",
        "valve",
        "valve corporation",
        "defaultcompany",
        "company",
    ];
    (!generic.contains(&lower.as_str()) && name.len() < 80).then_some(name)
}

fn exe_version_value(exe: &Path, key: &str) -> Option<String> {
    use pelite::PeFile;
    if std::fs::metadata(exe).ok()?.len() > 512 * 1024 * 1024 {
        return None;
    }
    let bytes = std::fs::read(exe).ok()?;
    let pe = PeFile::from_bytes(&bytes).ok()?;
    let info = pe.resources().ok()?.version_info().ok()?;
    let lang = *info.translation().first()?;
    Some(info.value(lang, key)?.trim().to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn item(id: u32, name: &str) -> StoreItem {
        StoreItem {
            id,
            name: name.into(),
        }
    }

    #[test]
    fn matches_store_results() {
        let items = [item(1, "Hollow Knight: Silksong"), item(2, "Hollow Knight")];
        assert_eq!(best_match("Hollow Knight", &items), Some(2));
        let items = [item(3, "The Witcher 3: Wild Hunt"), item(4, "The Witcher")];
        assert_eq!(best_match("The Witcher 3", &items), Some(3));
        let items = [item(6, "Portal 2"), item(7, "Portal Knights")];
        assert_eq!(best_match("Portal", &items), None);
        let items = [item(5, "Totally Different")];
        assert_eq!(best_match("Celeste", &items), None);
        assert_eq!(best_match("x", &items), None);
        assert_eq!(
            url_encode("Hollow Knight: Silksong"),
            "Hollow%20Knight%3A%20Silksong"
        );
    }

    #[test]
    fn finds_local_icons() {
        let d = std::env::temp_dir().join(format!("sgl-art-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        std::fs::write(d.join("screenshot1.png"), b"x").unwrap();
        std::fs::write(d.join("icon.png"), b"x").unwrap();
        std::fs::write(d.join("goggame-123.ico"), b"xx").unwrap();
        // goggame ico scores 60+30 > icon.png's 60.
        assert_eq!(
            local_image(&d, "Some Game").unwrap(),
            d.join("goggame-123.ico")
        );
        std::fs::write(d.join("cover.jpg"), b"x").unwrap();
        assert_eq!(local_image(&d, "Some Game").unwrap(), d.join("cover.jpg"));
        // Art at the game root is found when the exe sits in a subfolder.
        std::fs::create_dir_all(d.join("game/bin")).unwrap();
        assert_eq!(
            local_image(&d.join("game/bin"), "Some Game").unwrap(),
            d.join("cover.jpg")
        );

        // A real image round-trips through import_image as PNG.
        let png = d.join("logo.bmp");
        image::RgbImage::from_pixel(64, 64, image::Rgb([200, 30, 30]))
            .save(&png)
            .unwrap();
        let out = import_image(&png, &d.join("out")).unwrap();
        assert_eq!(out.extension().unwrap(), "png");
        assert!(exe_icon(&png, &d.join("nope")).is_none());
        let _ = std::fs::remove_dir_all(d);
    }
}
