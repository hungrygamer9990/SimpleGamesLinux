//! Finding a game's save files in other Wine/Proton prefixes (Steam's Proton, ~/.wine,
//! Bottles, Lutris, Heroic, other SimpleGamesLinux prefixes) and copying them over.
//!
//! Windows games keep saves in a few well-known folders (Documents, Saved Games,
//! AppData), named after the game or after the developer with the game inside.
//! We look there in every prefix for folders whose name matches the game's name or
//! its developer, as read from the .exe.

use crate::art;
use crate::paths::Paths;
use crate::scan::wine_prefix_in;
use crate::steam;
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;

/// How close a folder name has to be to the game's name to count.
const MATCH: f64 = 0.8;
/// A folder bigger than this is a cache or a game install, not saves.
const MAX_FILES: u64 = 20_000;
const MAX_BYTES: u64 = 4 * 1024 * 1024 * 1024;
/// Shown at most, best first.
const MAX_RESULTS: usize = 8;

/// A Wine prefix that isn't the game's own.
#[derive(Clone, Debug)]
pub struct OtherPrefix {
    /// Where it comes from, for people: "Steam: Hollow Knight", "Wine (~/.wine)".
    pub label: String,
    /// The folder that holds drive_c.
    pub pfx: PathBuf,
}

/// Which part of drive_c a save folder sits in. User folders are mapped to the game
/// prefix's user ("steamuser" for Proton, your username for Wine).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Base {
    User,
    Public,
    ProgramData,
}

#[derive(Clone, Debug)]
pub struct SaveCandidate {
    pub prefix_label: String,
    /// The folder found in the other prefix.
    pub source: PathBuf,
    pub base: Base,
    /// Path inside `base`, with modern folder names: "AppData/LocalLow/Team Cherry/Hollow Knight".
    pub rel: PathBuf,
    /// Where it goes in the game's own prefix.
    pub dest: PathBuf,
    pub files: u64,
    pub bytes: u64,
    /// Newest file's modification time (Unix seconds).
    pub modified: u64,
    pub score: f64,
}

/// What a search needs to know about the game.
#[derive(Clone, Debug)]
pub struct SearchRequest {
    pub name: String,
    pub exe: PathBuf,
    /// The game's own prefix (with drive_c), where saves get copied to.
    pub prefix: PathBuf,
}

/// Every Wine/Proton prefix we know how to find. `game_names` turns our own prefix
/// folders (named by game id) into game names.
pub fn other_prefixes(
    paths: &Paths,
    steam_roots: &[PathBuf],
    game_names: &HashMap<String, String>,
    extra_dirs: &[PathBuf],
) -> Vec<OtherPrefix> {
    let home = &paths.home;
    let mut found: Vec<OtherPrefix> = Vec::new();
    let mut seen: HashSet<PathBuf> = HashSet::new();
    let mut add = |dir: &Path, label: String| {
        if let Some(pfx) = wine_prefix_in(dir) {
            let key = std::fs::canonicalize(&pfx).unwrap_or_else(|_| pfx.clone());
            if seen.insert(key) {
                found.push(OtherPrefix { label, pfx });
            }
        }
    };

    // Steam's Proton: one prefix per game in each library's compatdata.
    let steam_names: HashMap<u32, String> = steam::installed_games(steam_roots)
        .into_iter()
        .map(|a| (a.appid, a.name))
        .collect();
    for root in steam_roots {
        for lib in steam::library_folders(root) {
            for dir in subdirs(&lib.join("steamapps/compatdata")) {
                let id = file_name(&dir);
                let label = match id.parse::<u32>().ok().and_then(|n| steam_names.get(&n)) {
                    Some(name) => format!("Steam: {name}"),
                    None => format!("Steam (app {id})"),
                };
                add(&dir, label);
            }
        }
    }

    add(&home.join(".wine"), "Wine (~/.wine)".into());
    for bottles in [
        home.join(".local/share/bottles/bottles"),
        home.join(".var/app/com.usebottles.bottles/data/bottles/bottles"),
    ] {
        for dir in subdirs(&bottles) {
            add(&dir, format!("Bottles: {}", file_name(&dir)));
        }
    }
    // Lutris and Heroic put prefixes in game folders under ~/Games.
    let mut roots = vec![
        home.join("Games"),
        home.join("games"),
        home.join("Games/Heroic/Prefixes/default"),
        home.join("Games/Heroic/Prefixes"),
        home.join(".local/share/lutris/prefixes"),
    ];
    roots.extend(extra_dirs.iter().cloned());
    for root in roots {
        for dir in subdirs(&root) {
            add(&dir, format!("Prefix: {}", tilde(&dir, home)));
        }
    }
    for dir in subdirs(&paths.prefixes) {
        let id = file_name(&dir);
        let name = game_names.get(&id).cloned().unwrap_or(id);
        add(&dir, format!("SimpleGamesLinux: {name}"));
    }
    found
}

/// Save folders for the game in `others`, best match first.
pub fn find(req: &SearchRequest, others: &[OtherPrefix]) -> Vec<SaveCandidate> {
    let keys = name_keys(req);
    let devs: Vec<String> = art::exe_company_name(&req.exe)
        .map(|d| norm(&d))
        .filter(|d| d.len() >= 3)
        .into_iter()
        .collect();
    if keys.is_empty() {
        return Vec::new();
    }
    let own = canon(&req.prefix);
    let user = prefix_user(&req.prefix);

    let mut out: Vec<SaveCandidate> = Vec::new();
    let mut seen: HashSet<PathBuf> = HashSet::new();
    for other in others {
        if canon(&other.pfx) == own {
            continue;
        }
        for (base, base_dir, root_rel) in save_roots(&other.pfx) {
            let root = base_dir.join(&root_rel);
            for (dir, score) in matches_in(&root, &keys, &devs) {
                let Ok(inside) = dir.strip_prefix(&base_dir) else {
                    continue;
                };
                let rel = modern_rel(inside);
                let dest = dest_dir(&req.prefix, &user, base, &rel);
                let real = canon(&dir);
                // The same folder reached twice (Wine links Documents to ~/Documents in
                // every prefix), or already the game's own folder.
                if real == canon(&dest) || !seen.insert(real) {
                    continue;
                }
                let Some((files, bytes, modified)) = measure(&dir) else {
                    continue;
                };
                out.push(SaveCandidate {
                    prefix_label: other.label.clone(),
                    source: dir,
                    base,
                    rel,
                    dest,
                    files,
                    bytes,
                    modified,
                    score,
                });
            }
        }
    }
    out.sort_by(|a, b| {
        b.score
            .total_cmp(&a.score)
            .then_with(|| b.modified.cmp(&a.modified))
    });
    out.truncate(MAX_RESULTS);
    out
}

/// Which results to tick by default: the best one for each place in the prefix
/// (a game can keep saves in LocalLow and settings in Roaming, say).
pub fn default_selection(found: &[SaveCandidate]) -> Vec<bool> {
    let mut taken: HashSet<(Base, PathBuf)> = HashSet::new();
    found
        .iter()
        .map(|c| taken.insert((c.base, c.rel.clone())))
        .collect()
}

/// Copies a save folder into the game's prefix. Anything already at the destination is
/// first renamed to "<name>.before-import-<time>" next to it, so nothing is lost.
/// Returns how many files were copied.
pub fn import(c: &SaveCandidate) -> Result<u64, String> {
    if !c.source.is_dir() {
        return Err(format!("{} is gone", c.source.display()));
    }
    let dest = &c.dest;
    if dest.exists() {
        let has_files = std::fs::read_dir(dest)
            .map(|mut rd| rd.next().is_some())
            .unwrap_or(false);
        if has_files {
            let name = format!(
                "{}.before-import-{}",
                file_name(dest),
                crate::model::now_secs()
            );
            std::fs::rename(dest, dest.with_file_name(name))
                .map_err(|e| format!("couldn't back up {}: {e}", dest.display()))?;
        }
    }
    copy_dir(&c.source, dest)
}

fn copy_dir(from: &Path, to: &Path) -> Result<u64, String> {
    std::fs::create_dir_all(to).map_err(|e| format!("can't create {}: {e}", to.display()))?;
    let mut copied = 0;
    let entries = std::fs::read_dir(from).map_err(|e| e.to_string())?;
    for entry in entries.flatten() {
        let src = entry.path();
        let dst = to.join(entry.file_name());
        let Ok(kind) = entry.file_type() else {
            continue;
        };
        if kind.is_dir() {
            copied += copy_dir(&src, &dst)?;
        } else if src.is_file() {
            // Plain files, and links to files (copied as the file they point to).
            std::fs::copy(&src, &dst)
                .map_err(|e| format!("couldn't copy {}: {e}", src.display()))?;
            if let Ok(modified) = std::fs::metadata(&src).and_then(|m| m.modified())
                && let Ok(f) = std::fs::File::options().write(true).open(&dst)
            {
                // Keep the original dates, so games that compare them see the right save.
                let _ = f.set_modified(modified);
            }
            copied += 1;
        }
        // Links to folders are skipped: they could loop or point outside the prefix.
    }
    Ok(copied)
}

// ---------- matching ----------

/// Names the game might use for its save folder, normalized.
fn name_keys(req: &SearchRequest) -> Vec<String> {
    let mut raw = vec![req.name.clone()];
    if let Some(p) = art::exe_product_name(&req.exe) {
        raw.push(p);
    }
    if let Some(stem) = req.exe.file_stem() {
        raw.push(stem.to_string_lossy().to_string());
    }
    // The game's folder, skipping engine subfolders like Binaries/Win64.
    let mut dir = req.exe.parent();
    while let Some(d) = dir {
        let n = norm(&file_name(d));
        if ![
            "bin", "binaries", "win64", "win32", "x64", "x86", "game", "windows",
        ]
        .contains(&n.as_str())
        {
            raw.push(file_name(d));
            break;
        }
        dir = d.parent();
    }
    let mut keys: Vec<String> = Vec::new();
    for r in raw {
        let mut k = norm(&r);
        for suffix in [
            "win64shipping",
            "shipping",
            "win64",
            "win32",
            "x64",
            "dx11",
            "dx12",
        ] {
            if k.len() > suffix.len() + 2
                && let Some(s) = k.strip_suffix(suffix)
            {
                k = s.to_string();
            }
        }
        let generic = [
            "game",
            "launcher",
            "start",
            "play",
            "run",
            "setup",
            "main",
            "client",
            "app",
            "unityplayer",
        ];
        if k.len() >= 3 && !generic.contains(&k.as_str()) && !keys.contains(&k) {
            keys.push(k);
        }
    }
    keys
}

/// Folders under `root` that look like the game's saves, with how sure we are.
/// Checks `root/<Game>`, `root/<Developer>/<Game>` and `root/<anything>/<Game>`.
fn matches_in(root: &Path, keys: &[String], devs: &[String]) -> Vec<(PathBuf, f64)> {
    let mut out = Vec::new();
    for d1 in subdirs(root) {
        let n1 = norm(&file_name(&d1));
        if JUNK.contains(&n1.as_str()) {
            continue;
        }
        let s1 = best_score(&n1, keys);
        if s1 >= MATCH {
            out.push((d1, s1));
            continue;
        }
        let is_dev = devs.iter().any(|d| score(&n1, d) >= 0.9);
        let children = subdirs(&d1);
        let mut child_hit = false;
        for d2 in &children {
            let s2 = best_score(&norm(&file_name(d2)), keys);
            if s2 >= MATCH {
                let bonus = if is_dev { 0.05 } else { 0.0 };
                out.push((d2.clone(), (s2 + bonus).min(1.0)));
                child_hit = true;
            }
        }
        // The developer's folder with one game in it, named differently: probably ours.
        if is_dev && !child_hit {
            match children.as_slice() {
                [only] => out.push((only.clone(), 0.75)),
                [] => out.push((d1, 0.7)),
                _ => {}
            }
        }
    }
    out
}

/// Folder names in save locations that never hold a game's saves.
const JUNK: &[&str] = &[
    "microsoft",
    "temp",
    "tmp",
    "wine",
    "openal",
    "nvidia",
    "nvidiacorporation",
    "amd",
    "intel",
    "d3dscache",
    "crashdumps",
    "crashreportclient",
    "steam",
    "unity",
    "packages",
    "programs",
    "mozilla",
    "google",
    "apple",
    "applecomputer",
    "adobe",
    "mymusic",
    "mypictures",
    "myvideos",
    "music",
    "pictures",
    "videos",
    "downloads",
    "desktop",
    "templates",
    "umu",
    "dxvk",
    "vkd3d",
    "mesashadercache",
    "fontconfig",
    "cache",
    "history",
    "cookies",
    "connecteddevicesplatform",
    "comms",
    "publisher",
    "identities",
    "gecko",
    "mono",
    "dotnet",
    "packagecache",
    "nuget",
    "epicgameslauncher",
    "egs",
    "ubisoft",
    "ubisoftgamelauncher",
    "origin",
    "eadesktop",
    "electronicarts",
    "battlenet",
    "blizzardentertainment",
    "galaxyclient",
    "gog",
    "gogcom",
    "itch",
    "discord",
];

fn best_score(name: &str, keys: &[String]) -> f64 {
    keys.iter().map(|k| score(name, k)).fold(0.0, f64::max)
}

/// How well a normalized folder name matches a normalized key, 0 to 1.
fn score(name: &str, key: &str) -> f64 {
    if name.len() < 3 || key.len() < 3 {
        return 0.0;
    }
    if name == key {
        return 1.0;
    }
    let (short, long) = if name.len() < key.len() {
        (name, key)
    } else {
        (key, name)
    };
    // "hollowknight" in "hollowknightsave", but not "portal" in "portalknights".
    if short.len() >= 4 && long.contains(short) && short.len() * 10 >= long.len() * 7 {
        return 0.85;
    }
    let jw = strsim::jaro_winkler(name, key);
    if jw >= 0.93 { jw * 0.95 } else { 0.0 }
}

/// Lowercase letters and digits only: "Hollow Knight" and "hollow_knight" are the same.
fn norm(s: &str) -> String {
    s.chars()
        .filter(|c| c.is_alphanumeric())
        .flat_map(char::to_lowercase)
        .collect()
}

// ---------- prefix layout ----------

/// Places in a prefix where games keep saves: (kind, the folder the path is relative
/// to, the save folder inside it).
fn save_roots(pfx: &Path) -> Vec<(Base, PathBuf, PathBuf)> {
    let drive_c = pfx.join("drive_c");
    let mut roots = Vec::new();
    for user_dir in subdirs(&drive_c.join("users")) {
        let base = if file_name(&user_dir).eq_ignore_ascii_case("public") {
            Base::Public
        } else {
            Base::User
        };
        for rel in [
            "Documents",
            "Documents/My Games",
            "My Documents",
            "My Documents/My Games",
            "Saved Games",
            "AppData/Local",
            "AppData/LocalLow",
            "AppData/Roaming",
            "Application Data",
            "Local Settings/Application Data",
        ] {
            if user_dir.join(rel).is_dir() {
                roots.push((base, user_dir.clone(), PathBuf::from(rel)));
            }
        }
    }
    let program_data = drive_c.join("ProgramData");
    if program_data.is_dir() {
        roots.push((Base::ProgramData, program_data, PathBuf::new()));
    }
    roots
}

/// Old Wine folder names to the ones current Wine and Proton use.
fn modern_rel(rel: &Path) -> PathBuf {
    let s = rel.to_string_lossy();
    for (old, new) in [
        ("Local Settings/Application Data", "AppData/Local"),
        ("Application Data", "AppData/Roaming"),
        ("My Documents", "Documents"),
    ] {
        if let Some(rest) = s.strip_prefix(old)
            && (rest.is_empty() || rest.starts_with('/'))
        {
            return PathBuf::from(format!("{new}{rest}"));
        }
    }
    rel.to_path_buf()
}

/// The prefix's user folder name: "steamuser" in Proton prefixes, your username in Wine's.
fn prefix_user(pfx: &Path) -> String {
    let users = pfx.join("drive_c/users");
    if users.join("steamuser").is_dir() {
        return "steamuser".into();
    }
    subdirs(&users)
        .into_iter()
        .map(|d| file_name(&d))
        .find(|n| !n.eq_ignore_ascii_case("public"))
        .unwrap_or_else(|| "steamuser".into())
}

fn dest_dir(pfx: &Path, user: &str, base: Base, rel: &Path) -> PathBuf {
    let drive_c = pfx.join("drive_c");
    match base {
        Base::User => drive_c.join("users").join(user).join(rel),
        Base::Public => drive_c.join("users/Public").join(rel),
        Base::ProgramData => drive_c.join("ProgramData").join(rel),
    }
}

/// Files, bytes and newest change in a folder; None if it's empty or too big for saves.
fn measure(dir: &Path) -> Option<(u64, u64, u64)> {
    let mut files = 0u64;
    let mut bytes = 0u64;
    let mut newest = 0u64;
    let mut stack = vec![dir.to_path_buf()];
    while let Some(d) = stack.pop() {
        let Ok(rd) = std::fs::read_dir(&d) else {
            continue;
        };
        for entry in rd.flatten() {
            let Ok(kind) = entry.file_type() else {
                continue;
            };
            if kind.is_dir() {
                stack.push(entry.path());
            } else if let Ok(meta) = std::fs::metadata(entry.path())
                && meta.is_file()
            {
                files += 1;
                bytes += meta.len();
                if let Some(t) = meta
                    .modified()
                    .ok()
                    .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                {
                    newest = newest.max(t.as_secs());
                }
                if files > MAX_FILES || bytes > MAX_BYTES {
                    return None;
                }
            }
        }
    }
    (files > 0).then_some((files, bytes, newest))
}

fn canon(p: &Path) -> PathBuf {
    std::fs::canonicalize(p).unwrap_or_else(|_| p.to_path_buf())
}

fn subdirs(dir: &Path) -> Vec<PathBuf> {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut dirs: Vec<PathBuf> = entries
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.is_dir())
        .collect();
    dirs.sort();
    dirs
}

fn file_name(p: &Path) -> String {
    p.file_name()
        .unwrap_or_default()
        .to_string_lossy()
        .to_string()
}

fn tilde(p: &Path, home: &Path) -> String {
    match p.strip_prefix(home) {
        Ok(rest) => format!("~/{}", rest.display()),
        Err(_) => p.display().to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    fn tmp(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("sgl-saves-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&d);
        fs::create_dir_all(&d).unwrap();
        d
    }

    fn file(path: &Path, body: &str) {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, body).unwrap();
    }

    #[test]
    fn scores_names() {
        assert_eq!(score(&norm("Hollow Knight"), "hollowknight"), 1.0);
        assert!(score(&norm("HollowKnight_Saves"), "hollowknight") >= MATCH);
        assert!(score(&norm("Portal Knights"), "portal") < MATCH);
        assert!(score(&norm("Celeste"), "hollowknight") < MATCH);
        assert!(score("ab", "ab") == 0.0);
        assert_eq!(
            modern_rel(Path::new("Application Data/Foo")),
            PathBuf::from("AppData/Roaming/Foo")
        );
        assert_eq!(
            modern_rel(Path::new("My Documents")),
            PathBuf::from("Documents")
        );
        assert_eq!(
            modern_rel(Path::new("My Documentsx/Foo")),
            PathBuf::from("My Documentsx/Foo")
        );
    }

    #[test]
    fn finds_saves_in_other_prefixes_and_imports_them() {
        let root = tmp("find");
        // The game, in its own (Proton) prefix.
        let exe = root.join("games/Hollow Knight/hollow_knight.exe");
        file(&exe, "MZ");
        let own = root.join("own/pfx");
        fs::create_dir_all(own.join("drive_c/users/steamuser/AppData/LocalLow")).unwrap();
        file(
            &own.join(
                "drive_c/users/steamuser/AppData/LocalLow/Team Cherry/Hollow Knight/user1.dat",
            ),
            "new game",
        );

        // Old saves in Steam's Proton prefix, under the developer's folder.
        let steam = root.join("steam/pfx");
        file(
            &steam.join(
                "drive_c/users/steamuser/AppData/LocalLow/Team Cherry/Hollow Knight/user1.dat",
            ),
            "112% save",
        );
        file(
            &steam.join(
                "drive_c/users/steamuser/AppData/LocalLow/Team Cherry/Hollow Knight/user2.dat",
            ),
            "second slot",
        );
        // Unrelated games and junk in the same places.
        file(
            &steam.join("drive_c/users/steamuser/AppData/LocalLow/Other Dev/Celeste/s.dat"),
            "x",
        );
        file(
            &steam.join("drive_c/users/steamuser/AppData/Local/Temp/hollow knight.log"),
            "x",
        );
        // Plain Wine prefix, old folder names, empty match (ignored).
        let wine = root.join("wine");
        file(
            &wine.join("drive_c/users/joseph/Application Data/HollowKnight/settings.ini"),
            "vol=5",
        );
        fs::create_dir_all(wine.join("drive_c/users/joseph/Saved Games/Hollow Knight")).unwrap();
        // Older than the Steam saves, so it's listed second.
        fs::File::options()
            .write(true)
            .open(wine.join("drive_c/users/joseph/Application Data/HollowKnight/settings.ini"))
            .unwrap()
            .set_modified(UNIX_EPOCH + std::time::Duration::from_secs(1_600_000_000))
            .unwrap();

        let others = vec![
            OtherPrefix {
                label: "Steam: Hollow Knight".into(),
                pfx: steam.clone(),
            },
            OtherPrefix {
                label: "Wine (~/.wine)".into(),
                pfx: wine.clone(),
            },
            OtherPrefix {
                label: "itself".into(),
                pfx: own.clone(),
            },
        ];
        let req = SearchRequest {
            name: "Hollow Knight".into(),
            exe: exe.clone(),
            prefix: own.clone(),
        };
        let found = find(&req, &others);
        let rels: Vec<String> = found
            .iter()
            .map(|c| format!("{}|{}", c.prefix_label, c.rel.display()))
            .collect();
        assert_eq!(
            rels,
            [
                "Steam: Hollow Knight|AppData/LocalLow/Team Cherry/Hollow Knight",
                "Wine (~/.wine)|AppData/Roaming/HollowKnight",
            ],
        );
        assert_eq!(found[0].files, 2);
        assert_eq!(
            found[1].dest,
            own.join("drive_c/users/steamuser/AppData/Roaming/HollowKnight")
        );
        assert_eq!(default_selection(&found), [true, true]);

        // Importing backs up what was there and copies the old saves in.
        assert_eq!(import(&found[0]).unwrap(), 2);
        let dest = own.join("drive_c/users/steamuser/AppData/LocalLow/Team Cherry/Hollow Knight");
        assert_eq!(
            fs::read_to_string(dest.join("user1.dat")).unwrap(),
            "112% save"
        );
        assert!(dest.join("user2.dat").is_file());
        let backups: Vec<_> = subdirs(dest.parent().unwrap())
            .into_iter()
            .filter(|d| file_name(d).starts_with("Hollow Knight.before-import-"))
            .collect();
        assert_eq!(backups.len(), 1);
        assert_eq!(
            fs::read_to_string(backups[0].join("user1.dat")).unwrap(),
            "new game"
        );
        // Dates are kept.
        let src_t = fs::metadata(found[0].source.join("user1.dat"))
            .unwrap()
            .modified()
            .unwrap();
        let dst_t = fs::metadata(dest.join("user1.dat"))
            .unwrap()
            .modified()
            .unwrap();
        assert_eq!(src_t, dst_t);
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn same_folder_through_a_link_is_not_offered() {
        let root = tmp("link");
        let docs = root.join("Documents");
        file(&docs.join("My Games/Terraria/player.plr"), "p");
        let exe = root.join("Terraria/Terraria.exe");
        file(&exe, "MZ");
        // Two Wine prefixes whose Documents both link to the same real folder.
        let mut others = Vec::new();
        for name in ["a", "b", "own"] {
            let user = root.join(name).join("drive_c/users/joseph");
            fs::create_dir_all(&user).unwrap();
            std::os::unix::fs::symlink(&docs, user.join("Documents")).unwrap();
            others.push(OtherPrefix {
                label: name.into(),
                pfx: root.join(name),
            });
        }
        let req = SearchRequest {
            name: "Terraria".into(),
            exe,
            prefix: root.join("own"),
        };
        // The game's own prefix already sees the same folder: nothing to import.
        assert!(find(&req, &others).is_empty());

        // With its own real Documents, the shared one is offered once.
        let own_docs = root.join("own/drive_c/users/joseph/Documents");
        fs::remove_file(&own_docs).unwrap();
        fs::create_dir_all(&own_docs).unwrap();
        let found = find(&req, &others);
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].rel, PathBuf::from("Documents/My Games/Terraria"));
        let _ = fs::remove_dir_all(root);
    }
}
