//! The game library and settings, saved as JSON.

use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum GameKind {
    /// A Linux program: ELF binary, AppImage or shell script.
    Native { exe: PathBuf },
    /// A Windows .exe run through Proton or Wine. `prefix` is the Wine prefix
    /// (the folder that contains drive_c).
    Windows { exe: PathBuf, prefix: PathBuf },
    /// Installed through Steam; Steam launches it.
    Steam { appid: u32 },
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Source {
    Manual,
    Scanned,
    Steam,
    Installed,
    Downloads,
}

/// Which compatibility tool runs a Windows game.
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum RunnerChoice {
    /// For a game: use the launcher-wide default.
    /// As the default: Proton Experimental, else the newest Proton-CachyOS (when umu-launcher
    /// is installed), else the newest GE-Proton, else any Proton, else Wine.
    #[default]
    Auto,
    /// A Proton build, by folder name ("Proton - Experimental", "GE-Proton10-25", ...).
    Proton(String),
    /// The system's `wine`.
    Wine,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Game {
    pub id: String,
    pub name: String,
    pub kind: GameKind,
    pub source: Source,
    #[serde(default)]
    pub args: String,
    #[serde(default)]
    pub runner: RunnerChoice,
    #[serde(default)]
    pub art: Option<PathBuf>,
    /// True once we've looked for art, so we don't hit the network every start.
    #[serde(default)]
    pub art_checked: bool,
    #[serde(default)]
    pub last_played: Option<u64>,
    #[serde(default)]
    pub playtime_secs: u64,
    /// True once we've looked for this game's saves in other Wine/Proton prefixes
    /// (after its first run), so the search only happens by itself once.
    #[serde(default)]
    pub saves_checked: bool,
    /// For a moddable game with its mod loader installed (SMAPI): start the plain game.
    #[serde(default)]
    pub mods_off: bool,
}

impl Game {
    pub fn new(id: String, name: String, kind: GameKind, source: Source) -> Self {
        Game {
            id,
            name,
            kind,
            source,
            args: String::new(),
            runner: RunnerChoice::Auto,
            art: None,
            art_checked: false,
            last_played: None,
            playtime_secs: 0,
            saves_checked: false,
            mods_off: false,
        }
    }

    pub fn exe(&self) -> Option<&Path> {
        match &self.kind {
            GameKind::Native { exe } | GameKind::Windows { exe, .. } => Some(exe),
            GameKind::Steam { .. } => None,
        }
    }

    pub fn prefix(&self) -> Option<&Path> {
        match &self.kind {
            GameKind::Windows { prefix, .. } => Some(prefix),
            _ => None,
        }
    }

    pub fn folder(&self) -> Option<&Path> {
        self.exe().and_then(Path::parent)
    }

    pub fn is_missing(&self) -> bool {
        self.exe().is_some_and(|e| !e.exists())
    }

    pub fn kind_label(&self) -> &'static str {
        match self.kind {
            GameKind::Native { .. } => "Linux",
            GameKind::Windows { .. } => "Windows",
            GameKind::Steam { .. } => "Steam",
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    pub default_runner: RunnerChoice,
    /// Folders to scan on top of the usual places. Each subfolder is treated as one game.
    pub extra_scan_dirs: Vec<PathBuf>,
    pub scan_on_start: bool,
    pub watch_downloads: bool,
    pub online_art: bool,
    /// True once a Proton was downloaded for the user (on first start with none installed).
    pub proton_setup_done: bool,
    /// Install new versions of the launcher by itself when it starts.
    pub auto_update: bool,
    /// When we last looked for a new launcher version (Unix seconds).
    pub last_update_check: u64,
    /// Personal Nexus Mods API key (optional; enables automated downloads & collections).
    pub nexus_api_key: String,
}

impl Default for Settings {
    fn default() -> Self {
        Settings {
            default_runner: RunnerChoice::Auto,
            extra_scan_dirs: Vec::new(),
            scan_on_start: true,
            watch_downloads: true,
            online_art: true,
            proton_setup_done: false,
            auto_update: true,
            last_update_check: 0,
            nexus_api_key: String::new(),
        }
    }
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Library {
    pub games: Vec<Game>,
    pub settings: Settings,
    /// Games the user removed; scans won't add them back.
    pub ignored: BTreeSet<String>,
    /// Files in Downloads we've already asked about (asked once, never again).
    pub asked_downloads: BTreeSet<PathBuf>,
}

impl Library {
    pub fn load(file: &Path) -> Library {
        match std::fs::read_to_string(file) {
            Ok(text) => serde_json::from_str(&text).unwrap_or_else(|e| {
                // Keep the unreadable file so nothing is lost, and start fresh.
                let backup = file.with_extension("json.broken");
                let _ = std::fs::rename(file, &backup);
                eprintln!(
                    "library.json could not be read ({e}); moved it to {}",
                    backup.display()
                );
                Library::default()
            }),
            Err(_) => Library::default(),
        }
    }

    pub fn save(&self, file: &Path) -> std::io::Result<()> {
        let tmp = file.with_extension("json.tmp");
        std::fs::write(&tmp, serde_json::to_vec_pretty(self)?)?;
        std::fs::rename(tmp, file)
    }

    pub fn get(&self, id: &str) -> Option<&Game> {
        self.games.iter().find(|g| g.id == id)
    }

    pub fn get_mut(&mut self, id: &str) -> Option<&mut Game> {
        self.games.iter_mut().find(|g| g.id == id)
    }

    pub fn contains(&self, id: &str) -> bool {
        self.get(id).is_some()
    }

    /// Adds a game unless it's already there or the user removed it. Returns true if added.
    pub fn add(&mut self, game: Game) -> bool {
        if self.contains(&game.id) || self.ignored.contains(&game.id) {
            return false;
        }
        self.games.push(game);
        true
    }

    pub fn remove(&mut self, id: &str) {
        self.games.retain(|g| g.id != id);
        self.ignored.insert(id.to_string());
    }
}

pub fn now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// Stable id for a game, from its executable path.
pub fn id_for_path(path: &Path) -> String {
    let canon = std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    // FNV-1a: tiny and stable across Rust versions (unlike DefaultHasher).
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for byte in canon.to_string_lossy().bytes() {
        hash ^= byte as u64;
        hash = hash.wrapping_mul(0x0100_0000_01b3);
    }
    format!("g{hash:016x}")
}

pub fn steam_id(appid: u32) -> String {
    format!("steam-{appid}")
}

/// Turns file names like `setup_hollow_knight_1.5.78_(64bit).exe` or `HollowKnight.x86_64`
/// into something readable ("Hollow Knight").
pub fn clean_name(raw: &str) -> String {
    let mut s = raw.to_string();
    for ext in [
        ".exe",
        ".x86_64",
        ".x86",
        ".sh",
        ".appimage",
        ".bin",
        ".msi",
    ] {
        if s.to_lowercase().ends_with(ext) {
            s.truncate(s.len() - ext.len());
        }
    }
    for suffix in [
        "-Win64-Shipping",
        "-Win32-Shipping",
        "-Linux-Shipping",
        "-Shipping",
    ] {
        if let Some(stripped) = s.strip_suffix(suffix) {
            s = stripped.to_string();
        }
    }
    // Drop (...) and [...] groups.
    let mut out = String::new();
    let mut depth = 0i32;
    for c in s.chars() {
        match c {
            '(' | '[' => depth += 1,
            ')' | ']' => depth = (depth - 1).max(0),
            _ if depth == 0 => out.push(c),
            _ => {}
        }
    }
    const NOISE: &[&str] = &[
        "setup",
        "install",
        "installer",
        "x64",
        "x86",
        "win64",
        "win32",
        "64bit",
        "32bit",
        "gog",
        "portable",
        "windows",
        "linux",
        "amd64",
    ];
    let is_version = |t: &str| {
        let t = t.to_lowercase();
        let body = t.strip_prefix('v').unwrap_or(&t);
        let numeric_dotted = !body.is_empty()
            && body.chars().all(|c| c.is_ascii_digit() || c == '.')
            && body.chars().next().is_some_and(|c| c.is_ascii_digit());
        // "1.5.78", "v2", "v1.0"; long build numbers like "51314". A short bare
        // number ("2" in "Portal 2", "2077") is kept.
        (numeric_dotted && (body.contains('.') || t.starts_with('v')))
            || (numeric_dotted && body.len() >= 5)
    };
    let tokens: Vec<String> = out
        .split(['_', ' ', '-'])
        .filter(|t| !t.is_empty())
        .filter(|t| !NOISE.contains(&t.to_lowercase().as_str()) && !is_version(t))
        .map(|t| t.replace('.', " "))
        .collect();
    let mut joined = tokens.join(" ");
    // Split CamelCase only when there's a single word ("HollowKnight").
    if !joined.trim().contains(' ') {
        joined = split_camel(joined.trim());
    }
    let words: Vec<String> = joined
        .split_whitespace()
        .filter(|w| !NOISE.contains(&w.to_lowercase().as_str()))
        .map(|w| {
            let mut chars = w.chars();
            match chars.next() {
                Some(first) if w.chars().all(|c| !c.is_uppercase()) => {
                    first.to_uppercase().collect::<String>() + chars.as_str()
                }
                _ => w.to_string(),
            }
        })
        .collect();
    let name = words.join(" ");
    if name.is_empty() {
        raw.to_string()
    } else {
        name
    }
}

fn split_camel(s: &str) -> String {
    let chars: Vec<char> = s.chars().collect();
    let mut out = String::new();
    for (i, &c) in chars.iter().enumerate() {
        if i > 0 && c.is_uppercase() {
            let prev = chars[i - 1];
            let next_lower = chars.get(i + 1).is_some_and(|n| n.is_lowercase());
            if prev.is_lowercase() || (prev.is_uppercase() && next_lower) || prev.is_ascii_digit() {
                out.push(' ');
            }
        }
        out.push(c);
    }
    out
}

/// Lowercase letters and digits only, for comparing names.
pub fn normalize(s: &str) -> String {
    s.chars()
        .filter(|c| c.is_alphanumeric())
        .flat_map(char::to_lowercase)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cleans_installer_names() {
        assert_eq!(
            clean_name("setup_hollow_knight_1.5.78.11833_(64bit)_(51314).exe"),
            "Hollow Knight"
        );
        assert_eq!(clean_name("HollowKnight.x86_64"), "Hollow Knight");
        assert_eq!(clean_name("Celeste.exe"), "Celeste");
        assert_eq!(clean_name("Portal 2"), "Portal 2");
        assert_eq!(clean_name("SteamSetup.exe"), "Steam");
        assert_eq!(clean_name("MyGame-Win64-Shipping.exe"), "My Game");
        assert_eq!(clean_name("doom_v2_installer.exe"), "Doom");
    }

    #[test]
    fn ids_are_stable() {
        let a = id_for_path(Path::new("/nonexistent/game.exe"));
        let b = id_for_path(Path::new("/nonexistent/game.exe"));
        assert_eq!(a, b);
        assert_ne!(a, id_for_path(Path::new("/nonexistent/other.exe")));
    }

    #[test]
    fn library_round_trip_and_ignore() {
        let mut lib = Library::default();
        let g = Game::new(
            "a".into(),
            "A".into(),
            GameKind::Steam { appid: 1 },
            Source::Steam,
        );
        assert!(lib.add(g.clone()));
        assert!(!lib.add(g.clone()));
        lib.remove("a");
        assert!(!lib.add(g));
        let json = serde_json::to_string(&lib).unwrap();
        let back: Library = serde_json::from_str(&json).unwrap();
        assert!(back.ignored.contains("a"));
        // Older files without newer fields still load.
        let old: Library = serde_json::from_str(r#"{"games":[]}"#).unwrap();
        assert!(old.settings.scan_on_start);
    }
}
