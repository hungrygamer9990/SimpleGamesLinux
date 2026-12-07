//! Finding games: usual install folders, Wine prefixes, Steam, and Downloads.

use crate::model::{Game, GameKind, Source, clean_name, id_for_path, normalize, steam_id};
use crate::paths::Paths;
use crate::steam;
use std::path::{Path, PathBuf};
use std::time::Duration;

pub struct ScanConfig {
    pub paths: Paths,
    pub steam_roots: Vec<PathBuf>,
    pub extra_dirs: Vec<PathBuf>,
    pub watch_downloads: bool,
    /// Prefixes an installer is writing into right now; scanning them would add
    /// half-installed games.
    pub skip_prefixes: Vec<PathBuf>,
    /// Also skip every prefix with a Windows program running in it (an installer the
    /// user started some other way, or a game's own setup/launcher), and leave Downloads
    /// alone while any installer runs. Looked up when the scan starts.
    pub watch_processes: bool,
}

/// Files changed more recently than this are probably still downloading, unpacking or
/// installing, so Downloads leaves them alone until they settle.
pub const SETTLE_TIME: Duration = Duration::from_secs(15);

#[derive(Debug, Default)]
pub struct ScanOutput {
    pub games: Vec<Game>,
    pub downloads: Vec<DownloadFind>,
    /// An installer was running somewhere, so busy prefixes and Downloads were skipped.
    pub installer_running: Option<String>,
}

/// An .exe sitting in Downloads that we'll ask about once.
#[derive(Clone, Debug)]
pub struct DownloadFind {
    pub path: PathBuf,
    pub name: String,
    /// "setup"/"install" in the name: we offer to run it. Otherwise we offer to add it.
    pub is_installer: bool,
    /// Windows or Linux program (installers are always Windows).
    pub ty: ExeType,
}

/// What kind of program a file is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ExeType {
    Windows,
    Native,
}

pub fn scan(cfg: &ScanConfig) -> ScanOutput {
    let home = &cfg.paths.home;
    let mut out = ScanOutput::default();
    let activity = if cfg.watch_processes {
        crate::procs::snapshot()
    } else {
        Default::default()
    };
    let skip: Vec<PathBuf> = cfg
        .skip_prefixes
        .iter()
        .map(|p| std::fs::canonicalize(p).unwrap_or_else(|_| p.clone()))
        .collect();

    // 1. Steam games.
    for app in steam::installed_games(&cfg.steam_roots) {
        out.games.push(Game::new(
            steam_id(app.appid),
            app.name,
            GameKind::Steam { appid: app.appid },
            Source::Steam,
        ));
    }

    // 2. Folders where every subfolder is usually one game.
    let mut roots: Vec<PathBuf> = vec![
        home.join("Games"),
        home.join("games"),
        home.join("GOG Games"),
        home.join(".local/share/games"),
    ];
    roots.extend(cfg.extra_dirs.iter().cloned());
    for root in roots {
        scan_game_root(&root, 0, &cfg.paths, &mut out.games);
    }

    // 3. Wine prefixes: games installed into them.
    let mut prefixes = vec![home.join(".wine")];
    for bottles in [
        home.join(".local/share/bottles/bottles"),
        home.join(".var/app/com.usebottles.bottles/data/bottles/bottles"),
        cfg.paths.prefixes.clone(),
    ] {
        prefixes.extend(subdirs(&bottles));
    }
    for p in prefixes {
        if let Some(pfx) = wine_prefix_in(&p)
            && !skip.contains(&std::fs::canonicalize(&pfx).unwrap_or_else(|_| pfx.clone()))
            && !activity.prefix_busy(&pfx)
        {
            out.games.extend(scan_prefix(&pfx, Source::Scanned));
        }
    }

    // 4. Downloads.
    out.installer_running = activity.installer.clone();
    if cfg.watch_downloads && !activity.installing() {
        out.downloads = scan_downloads(&cfg.paths.downloads(), SETTLE_TIME);
    }

    let mut seen = std::collections::HashSet::new();
    out.games.retain(|g| seen.insert(g.id.clone()));
    out
}

/// Installers and games in Downloads: loose .exe files at the top, plus folders inside it
/// (an unzipped game, a GOG installer with its .bin parts, folders of folders).
/// Files changed within `min_age` are skipped (pass `Duration::ZERO` to see everything).
pub fn scan_downloads(dir: &Path, min_age: Duration) -> Vec<DownloadFind> {
    let mut finds = Vec::new();
    for path in files_in(dir) {
        if !has_ext(&path, "exe") || !settled(&path, min_age) {
            continue;
        }
        let stem = stem_lower(&path);
        if is_support_program(&stem) {
            continue;
        }
        finds.push(DownloadFind {
            name: installer_or_file_name(&path, dir),
            is_installer: is_installer_name(&stem),
            ty: ExeType::Windows,
            path,
        });
    }
    let mut budget = 20_000usize; // stop walking enormous Downloads folders
    for sub in subdirs(dir) {
        walk_download_folder(&sub, 1, min_age, &mut budget, &mut finds);
    }
    finds.sort_by(|a, b| a.path.cmp(&b.path));
    finds
}

/// True when neither the file nor its folder changed within `min_age`
/// (a folder's time changes while files are being unpacked into it).
fn settled(path: &Path, min_age: Duration) -> bool {
    if min_age.is_zero() {
        return true;
    }
    let old_enough = |p: &Path| {
        std::fs::metadata(p)
            .and_then(|m| m.modified())
            .ok()
            .and_then(|t| t.elapsed().ok())
            .is_none_or(|age| age >= min_age)
    };
    old_enough(path) && path.parent().is_none_or(old_enough)
}

/// How deep to look inside Downloads.
const DOWNLOADS_DEPTH: usize = 4;

fn walk_download_folder(
    dir: &Path,
    depth: usize,
    min_age: Duration,
    budget: &mut usize,
    finds: &mut Vec<DownloadFind>,
) {
    if depth > DOWNLOADS_DEPTH || *budget == 0 || SKIP_DIRS.contains(&file_name_lower(dir).as_str())
    {
        return;
    }
    let files = files_in(dir);
    let dirs = subdirs(dir);
    *budget = budget.saturating_sub(files.len() + dirs.len());

    // Installers here: offer each one, and don't treat the folder as a game.
    let installers: Vec<&PathBuf> = files
        .iter()
        .filter(|p| has_ext(p, "exe"))
        .filter(|p| {
            let stem = stem_lower(p);
            is_installer_name(&stem) && !is_support_program(&stem)
        })
        .collect();
    if !installers.is_empty() {
        for path in installers.into_iter().filter(|p| settled(p, min_age)) {
            finds.push(DownloadFind {
                name: installer_or_file_name(path, dir),
                is_installer: true,
                ty: ExeType::Windows,
                path: path.clone(),
            });
        }
        return;
    }

    // A folder with a program right in it is a game folder (an unzipped game).
    let has_program = files.iter().any(|p| {
        let name = p
            .file_name()
            .unwrap_or_default()
            .to_string_lossy()
            .to_lowercase();
        std::fs::metadata(p).is_ok_and(|m| exe_type_of(p, &m).is_some())
            && !JUNK.iter().any(|j| name.contains(j))
    });
    if has_program {
        if let Some((exe, ty)) = best_executable(dir)
            && (ty == ExeType::Windows || looks_like_game_binary(&exe, dir))
            && settled(&exe, min_age)
            && settled(dir, min_age)
        {
            finds.push(DownloadFind {
                path: exe,
                name: game_folder_name(dir),
                is_installer: false,
                ty,
            });
        }
        return;
    }

    // Otherwise it's a folder of folders: look inside.
    for sub in dirs {
        walk_download_folder(&sub, depth + 1, min_age, budget, finds);
    }
}

pub(crate) fn is_installer_name(stem: &str) -> bool {
    (stem.contains("setup") || stem.contains("install")) && !stem.contains("unins")
}

/// Uninstallers and the runtime installers games ship with (DirectX, Visual C++, .NET...).
pub(crate) fn is_support_program(stem: &str) -> bool {
    const SUPPORT: &[&str] = &[
        "unins",
        "dxsetup",
        "dxwebsetup",
        "vcredist",
        "vc_redist",
        "redist",
        "directx",
        "dotnet",
        "ndp4",
        "ndp48",
        "oalinst",
        "physx",
        "prereq",
        "easyanticheat",
        "battleye",
        "xnafx",
    ];
    SUPPORT.iter().any(|s| stem.contains(s))
}

/// A Linux binary in Downloads only counts as a game when it looks like one, since
/// unpacked tools (node, ffmpeg...) live there too.
fn looks_like_game_binary(exe: &Path, dir: &Path) -> bool {
    let name = exe
        .file_name()
        .unwrap_or_default()
        .to_string_lossy()
        .to_lowercase();
    if name == "start.sh"
        || name.ends_with(".x86_64")
        || name.ends_with(".x86")
        || name.ends_with(".appimage")
    {
        return true;
    }
    // bin/ next to include/, lib/ or share/ is how software packages are laid out, not games.
    if file_name_lower(dir) == "bin"
        && let Some(root) = dir.parent()
        && ["include", "lib", "share"]
            .iter()
            .any(|d| root.join(d).is_dir())
    {
        return false;
    }
    let stem = normalize(&clean_name(&name));
    let folder = normalize(&game_folder_name(dir));
    stem.len() >= 3 && folder.len() >= 3 && (folder.contains(&stem) || stem.contains(&folder))
}

/// Folder names that hold a game's files rather than naming the game.
const GENERIC_FOLDERS: &[&str] = &[
    "bin", "bin32", "bin64", "game", "binaries", "win64", "win32", "x64", "x86", "x86_64",
    "windows", "linux", "release", "data", "app", "files",
];

/// A readable name from a game's folder, skipping generic folders like bin/ or Win64/.
fn game_folder_name(dir: &Path) -> String {
    let mut current = dir;
    while GENERIC_FOLDERS.contains(&file_name_lower(current).as_str())
        && let Some(parent) = current.parent()
    {
        current = parent;
    }
    clean_name(&current.file_name().unwrap_or_default().to_string_lossy())
}

/// "setup_hollow_knight_1.5.exe" → "Hollow Knight"; a bare "setup.exe" is named after its folder.
fn installer_or_file_name(path: &Path, dir: &Path) -> String {
    let name = clean_name(&path.file_name().unwrap_or_default().to_string_lossy());
    if name.to_lowercase().ends_with(".exe") || normalize(&name).len() < 2 {
        game_folder_name(dir)
    } else {
        name
    }
}

fn stem_lower(path: &Path) -> String {
    path.file_stem()
        .unwrap_or_default()
        .to_string_lossy()
        .to_lowercase()
}

fn files_in(dir: &Path) -> Vec<PathBuf> {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut files: Vec<PathBuf> = entries
        .flatten()
        .filter(|e| !e.file_name().to_string_lossy().starts_with('.'))
        .map(|e| e.path())
        .filter(|p| p.is_file())
        .collect();
    files.sort();
    files
}

/// Games inside a Wine prefix's Program Files / GOG Games folders.
/// `prefix` is the folder that contains drive_c.
pub fn scan_prefix(prefix: &Path, source: Source) -> Vec<Game> {
    let drive_c = prefix.join("drive_c");
    let mut games = Vec::new();
    for root in ["Program Files", "Program Files (x86)", "GOG Games", "Games"] {
        for dir in subdirs(&drive_c.join(root)) {
            let lower = file_name_lower(&dir);
            if SYSTEM_FOLDERS.contains(&lower.as_str()) {
                continue;
            }
            if CONTAINERS.contains(&lower.as_str()) {
                for inner in subdirs(&dir) {
                    if !SYSTEM_FOLDERS.contains(&file_name_lower(&inner).as_str())
                        && let Some(g) = game_from_folder(&inner, Some(prefix), None, source)
                    {
                        games.push(g);
                    }
                }
                continue;
            }
            if let Some(g) = game_from_folder(&dir, Some(prefix), None, source) {
                games.push(g);
            }
        }
    }
    games
}

/// Folder names inside a games folder that hold more game folders, not a game.
const CONTAINERS: &[&str] = &[
    "heroic",
    "umu",
    "gog",
    "gog games",
    "epic games",
    "lutris",
    "legendary",
    "itch",
    "games",
];

/// Program Files entries that are never games.
const SYSTEM_FOLDERS: &[&str] = &[
    "common files",
    "internet explorer",
    "windows media player",
    "windows nt",
    "windows defender",
    "windows mail",
    "windows photo viewer",
    "windows sidebar",
    "windowspowershell",
    "microsoft.net",
    "microsoft",
    "reference assemblies",
    "msbuild",
    "dotnet",
    "mono",
    "wine",
    "uninstall information",
    "steam",
    "gog galaxy",
    "launcher",
    "battle.net",
    "ea desktop",
    "electronic arts",
    "ubisoft",
    "rockstar games launcher",
    "modifiablewindowsapps",
    "windowsapps",
    "nvidia corporation",
];

fn scan_game_root(root: &Path, depth: usize, paths: &Paths, out: &mut Vec<Game>) {
    for dir in subdirs(root) {
        let lower = file_name_lower(&dir);
        // Heroic's prefix folder, launcher runtimes and Steam libraries aren't games.
        if ["prefixes", "runners", "tools", "steamlibrary"].contains(&lower.as_str())
            || dir.join("steamapps").is_dir()
        {
            continue;
        }
        if let Some(pfx) = wine_prefix_in(&dir) {
            out.extend(scan_prefix(&pfx, Source::Scanned));
        } else if depth < 2 && CONTAINERS.contains(&file_name_lower(&dir).as_str()) {
            scan_game_root(&dir, depth + 1, paths, out);
        } else if let Some(g) = game_from_folder(&dir, None, Some(paths), Source::Scanned) {
            out.push(g);
        }
    }
}

/// The Wine prefix (folder with drive_c) at `dir`, or Proton-style at `dir/pfx`.
pub fn wine_prefix_in(dir: &Path) -> Option<PathBuf> {
    if dir.join("drive_c").is_dir() {
        Some(dir.to_path_buf())
    } else if dir.join("pfx/drive_c").is_dir() {
        Some(dir.join("pfx"))
    } else {
        None
    }
}

/// Turns one game folder into a Game, picking its main executable.
/// Windows games get `prefix` if given, otherwise a fresh prefix of their own.
fn game_from_folder(
    dir: &Path,
    prefix: Option<&Path>,
    paths: Option<&Paths>,
    source: Source,
) -> Option<Game> {
    let (exe, ty) = best_executable(dir)?;
    let id = id_for_path(&exe);
    let folder_name = dir.file_name()?.to_string_lossy().to_string();
    let name = if folder_name.len() <= 2 {
        clean_name(&exe.file_name()?.to_string_lossy())
    } else {
        folder_name
    };
    let kind = match ty {
        ExeType::Native => GameKind::Native { exe },
        ExeType::Windows => GameKind::Windows {
            prefix: match (prefix, paths) {
                (Some(p), _) => p.to_path_buf(),
                (None, Some(paths)) => paths.new_prefix(&id),
                (None, None) => return None,
            },
            exe,
        },
    };
    Some(Game::new(id, name, kind, source))
}

/// Executable names that are never the game itself.
const JUNK: &[&str] = &[
    "unins",
    "uninstall",
    "setup",
    "install",
    "crash",
    "redist",
    "vcredist",
    "vc_redist",
    "dxsetup",
    "dxwebsetup",
    "directx",
    "dotnet",
    "ndp4",
    "oalinst",
    "physx",
    "prereq",
    "easyanticheat",
    "battleye",
    "be_service",
    "cefprocess",
    "cef_",
    "helper",
    "report",
    "dump",
    "notification",
    "overlay",
    "update",
    "patcher",
    "7z",
    "unitycrashhandler",
    "ue4prereq",
    "touchup",
    "cleanup",
    "registry",
    "nwjs",
    "python",
    "dosbox-",
    "service",
];

/// Subfolders that hold support files rather than the game.
const SKIP_DIRS: &[&str] = &[
    "_commonredist",
    "commonredist",
    "redist",
    "redistributables",
    "directx",
    "vcredist",
    "__installer",
    "_installer",
    "installer",
    "installers",
    "support",
    "thirdparty",
    "monobleedingedge",
    "dotnet",
    "prerequisites",
    "prereqs",
    "easyanticheat",
    "battleye",
    "crashreporter",
    "engine",
    "__support",
    "tools",
    "uninstall",
    "updater",
];

/// The most likely "main" executable in a game folder, searching a few levels down.
pub fn best_executable(dir: &Path) -> Option<(PathBuf, ExeType)> {
    let folder = normalize(&dir.file_name()?.to_string_lossy());
    let mut best: Option<(f64, PathBuf, ExeType)> = None;
    let mut budget = 4000usize; // stop walking huge folders
    let mut stack = vec![(dir.to_path_buf(), 0usize)];
    while let Some((current, depth)) = stack.pop() {
        let Ok(entries) = std::fs::read_dir(&current) else {
            continue;
        };
        for entry in entries.flatten() {
            if budget == 0 {
                break;
            }
            budget -= 1;
            let path = entry.path();
            let name = entry.file_name().to_string_lossy().to_lowercase();
            if name.starts_with('.') {
                continue;
            }
            let Ok(meta) = entry.metadata() else { continue };
            if meta.is_dir() {
                if depth < 3 && !SKIP_DIRS.contains(&name.as_str()) {
                    stack.push((path, depth + 1));
                }
                continue;
            }
            let Some(ty) = exe_type_of(&path, &meta) else {
                continue;
            };
            let stem = normalize(&clean_name(&name));
            if JUNK.iter().any(|j| name.contains(j)) {
                continue;
            }
            let similarity = if stem.is_empty() || folder.is_empty() {
                0.0
            } else if folder.contains(&stem) || stem.contains(&folder) {
                1.0
            } else {
                strsim::normalized_levenshtein(&stem, &folder)
            };
            let size_mb = meta.len() as f64 / 1_048_576.0;
            let mut score = similarity * 100.0 - depth as f64 * 15.0 + (size_mb + 1.0).log2() * 3.0;
            if ty == ExeType::Native {
                score += 10.0;
            }
            if name == "start.sh" {
                // GOG's Linux launcher. At the top of the folder it's always the way in,
                // even though the real binary (in game/) matches the folder name better.
                score += if depth == 0 { 200.0 } else { 60.0 };
            }
            if name.ends_with(".sh") && name != "start.sh" {
                score -= 20.0;
            }
            if best.as_ref().is_none_or(|(s, _, _)| score > *s) {
                best = Some((score, path, ty));
            }
        }
    }
    best.map(|(_, p, t)| (p, t))
}

/// Windows .exe, or a Linux program (ELF binary with the exec bit, AppImage, .x86_64, .sh).
pub fn exe_type_of(path: &Path, meta: &std::fs::Metadata) -> Option<ExeType> {
    use std::os::unix::fs::PermissionsExt;
    let name = path.file_name()?.to_string_lossy().to_lowercase();
    if name.ends_with(".exe") {
        return Some(ExeType::Windows);
    }
    if name.contains(".so") || name.ends_with(".dll") || name.ends_with(".py") {
        return None;
    }
    if name.ends_with(".x86_64") || name.ends_with(".x86") || name.ends_with(".appimage") {
        return Some(ExeType::Native);
    }
    let executable = meta.permissions().mode() & 0o111 != 0;
    if name.ends_with(".sh") {
        return executable.then_some(ExeType::Native);
    }
    if executable && meta.len() > 4096 && is_elf(path) {
        return Some(ExeType::Native);
    }
    None
}

/// For "Add game": what kind of file the user picked.
pub fn detect_file(path: &Path) -> Option<ExeType> {
    let meta = std::fs::metadata(path).ok()?;
    if !meta.is_file() {
        return None;
    }
    exe_type_of(path, &meta).or_else(|| {
        // Picked by hand, so accept any ELF or script even without the exec bit.
        let name = path.file_name()?.to_string_lossy().to_lowercase();
        (is_elf(path) || name.ends_with(".sh")).then_some(ExeType::Native)
    })
}

fn is_elf(path: &Path) -> bool {
    use std::io::Read;
    let mut magic = [0u8; 4];
    std::fs::File::open(path)
        .and_then(|mut f| f.read_exact(&mut magic))
        .is_ok()
        && magic == *b"\x7fELF"
}

fn has_ext(path: &Path, ext: &str) -> bool {
    path.extension()
        .is_some_and(|e| e.eq_ignore_ascii_case(ext))
}

fn subdirs(dir: &Path) -> Vec<PathBuf> {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut dirs: Vec<PathBuf> = entries
        .flatten()
        .filter(|e| !e.file_name().to_string_lossy().starts_with('.'))
        .map(|e| e.path())
        .filter(|p| p.is_dir())
        .collect();
    dirs.sort();
    dirs
}

fn file_name_lower(p: &Path) -> String {
    p.file_name()
        .unwrap_or_default()
        .to_string_lossy()
        .to_lowercase()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::os::unix::fs::PermissionsExt;

    fn touch(path: &Path, size: usize) {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, vec![0u8; size]).unwrap();
    }

    fn elf(path: &Path) {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        let mut bytes = b"\x7fELF".to_vec();
        bytes.resize(10_000, 0);
        fs::write(path, bytes).unwrap();
        fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
    }

    fn tmp(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("sgl-test-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&d);
        fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn picks_main_exe_over_helpers() {
        let d = tmp("pick");
        let game = d.join("Hollow Knight");
        touch(&game.join("hollow_knight.exe"), 600_000);
        touch(&game.join("UnityCrashHandler64.exe"), 1_500_000);
        touch(&game.join("unins000.exe"), 1_000_000);
        touch(&game.join("_CommonRedist/vcredist_x64.exe"), 9_000_000);
        let (exe, ty) = best_executable(&game).unwrap();
        assert_eq!(exe.file_name().unwrap(), "hollow_knight.exe");
        assert_eq!(ty, ExeType::Windows);

        // Unreal: the small root launcher beats the deep shipping binary.
        let ue = d.join("Cool Game");
        touch(&ue.join("CoolGame.exe"), 300_000);
        touch(
            &ue.join("CoolGame/Binaries/Win64/CoolGame-Win64-Shipping.exe"),
            80_000_000,
        );
        touch(
            &ue.join("Engine/Binaries/Win64/CrashReportClient.exe"),
            20_000_000,
        );
        assert_eq!(
            best_executable(&ue).unwrap().0.file_name().unwrap(),
            "CoolGame.exe"
        );

        // Native Linux build.
        let native = d.join("Celeste");
        elf(&native.join("Celeste"));
        touch(&native.join("libSDL2.so.0"), 1_000_000);
        assert_eq!(
            best_executable(&native).unwrap(),
            (native.join("Celeste"), ExeType::Native)
        );

        // GOG Linux installs launch through start.sh.
        let gog = d.join("Stardew Valley");
        fs::create_dir_all(gog.join("game")).unwrap();
        elf(&gog.join("game/StardewValley"));
        touch(&gog.join("start.sh"), 3000);
        fs::set_permissions(gog.join("start.sh"), fs::Permissions::from_mode(0o755)).unwrap();
        assert_eq!(best_executable(&gog).unwrap().0, gog.join("start.sh"));
        let gog2 = d.join("Neon Drift");
        elf(&gog2.join("game/NeonDrift"));
        touch(&gog2.join("start.sh"), 30);
        fs::set_permissions(gog2.join("start.sh"), fs::Permissions::from_mode(0o755)).unwrap();
        assert_eq!(best_executable(&gog2).unwrap().0, gog2.join("start.sh"));

        assert!(best_executable(&d.join("missing")).is_none());
        let _ = fs::remove_dir_all(d);
    }

    #[test]
    fn finds_installers_and_games_in_download_folders() {
        let d = tmp("dlnested");
        let dl = d.join("Downloads");
        // Loose files at the top: a game and an uninstaller (never offered).
        touch(&dl.join("Celeste.exe"), 1000);
        touch(&dl.join("uninstall.exe"), 1000);
        // A GOG installer with its .bin part, inside a folder.
        touch(&dl.join("GOG/setup_hollow_knight_1.5.78_(64bit).exe"), 1000);
        touch(
            &dl.join("GOG/setup_hollow_knight_1.5.78_(64bit)-1.bin"),
            1000,
        );
        // A bare setup.exe is named after its folder.
        touch(&dl.join("Moonlit Harbor v1.0/setup.exe"), 1000);
        // An unzipped game two folders deep, shipping its own DirectX installer.
        let game = dl.join("games/cool_game_v1.2/Cool Game");
        touch(&game.join("CoolGame.exe"), 300_000);
        touch(&game.join("UnityCrashHandler64.exe"), 1_000_000);
        touch(&game.join("_CommonRedist/DirectX/DXSETUP.exe"), 500_000);
        // A Linux game, and an unpacked tool that isn't a game.
        elf(&dl.join("Neon Drift/NeonDrift.x86_64"));
        elf(&dl.join("node-v20-linux-x64/bin/node"));
        fs::create_dir_all(dl.join("node-v20-linux-x64/include/node")).unwrap();
        fs::create_dir_all(dl.join("node-v20-linux-x64/share/doc")).unwrap();
        // Exes in a generic subfolder get the game's name, not "Win64".
        touch(&dl.join("Starfall Odyssey/Win64/Starfall.exe"), 2_000_000);
        // Too deep to look.
        touch(&dl.join("a/b/c/d/e/Deep.exe"), 1000);

        let finds = scan_downloads(&dl, Duration::ZERO);
        let summary: Vec<(String, bool, ExeType)> = finds
            .iter()
            .map(|f| (f.name.clone(), f.is_installer, f.ty))
            .collect();
        assert_eq!(
            summary,
            vec![
                ("Celeste".to_string(), false, ExeType::Windows),
                ("Hollow Knight".to_string(), true, ExeType::Windows),
                ("Moonlit Harbor".to_string(), true, ExeType::Windows),
                ("Neon Drift".to_string(), false, ExeType::Native),
                ("Starfall Odyssey".to_string(), false, ExeType::Windows),
                ("Cool Game".to_string(), false, ExeType::Windows),
            ]
        );
        assert_eq!(finds[5].path, game.join("CoolGame.exe"));
        // Everything here was just written, so none of it has settled yet.
        assert!(scan_downloads(&dl, Duration::from_secs(3600)).is_empty());
        let _ = fs::remove_dir_all(d);
    }

    #[test]
    fn finds_games_in_prefix_and_downloads() {
        let d = tmp("prefix");
        let pfx = d.join("pfx");
        touch(
            &pfx.join("drive_c/Program Files/Internet Explorer/iexplore.exe"),
            100_000,
        );
        touch(
            &pfx.join("drive_c/Program Files/Windows Media Player/wmplayer.exe"),
            100_000,
        );
        touch(
            &pfx.join("drive_c/GOG Games/Hollow Knight/hollow_knight.exe"),
            600_000,
        );
        let games = scan_prefix(&pfx, Source::Installed);
        assert_eq!(games.len(), 1);
        assert_eq!(games[0].name, "Hollow Knight");
        assert_eq!(games[0].prefix(), Some(pfx.as_path()));
        assert_eq!(wine_prefix_in(&d), Some(pfx.clone()));

        let dl = d.join("Downloads");
        touch(
            &dl.join("setup_hollow_knight_1.5.78.11833_(64bit)_(51314).exe"),
            1000,
        );
        touch(&dl.join("Celeste.exe"), 1000);
        touch(&dl.join("notes.txt"), 10);
        let finds = scan_downloads(&dl, Duration::ZERO);
        assert_eq!(finds.len(), 2);
        assert!(!finds[0].is_installer && finds[0].name == "Celeste");
        assert!(finds[1].is_installer && finds[1].name == "Hollow Knight");
        let _ = fs::remove_dir_all(d);
    }
}
