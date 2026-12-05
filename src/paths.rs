//! Where SimpleGamesLinux keeps its files.

use std::path::PathBuf;

#[derive(Clone, Debug)]
pub struct Paths {
    pub home: PathBuf,
    /// ~/.local/share/simplegameslinux
    pub data: PathBuf,
    /// One Wine/Proton prefix per Windows game: prefixes/<game id>/pfx
    pub prefixes: PathBuf,
    /// Proton needs a "compat data" folder that contains `pfx`. For games that live in
    /// someone else's prefix (~/.wine, Bottles, Lutris) we make one here that links to it.
    pub compat: PathBuf,
    /// GE-Proton downloads when Steam isn't installed.
    pub tools: PathBuf,
    /// Output of each game's last run.
    pub logs: PathBuf,
    /// Cover art and icons.
    pub art: PathBuf,
    pub library_file: PathBuf,
}

impl Paths {
    pub fn new() -> Self {
        let home = dirs::home_dir().unwrap_or_else(|| PathBuf::from("/tmp"));
        let data = dirs::data_dir()
            .unwrap_or_else(|| home.join(".local/share"))
            .join("simplegameslinux");
        let cache = dirs::cache_dir()
            .unwrap_or_else(|| home.join(".cache"))
            .join("simplegameslinux");
        let paths = Paths {
            prefixes: data.join("prefixes"),
            compat: data.join("compat"),
            tools: data.join("compatibilitytools.d"),
            logs: data.join("logs"),
            art: cache.join("art"),
            library_file: data.join("library.json"),
            data,
            home,
        };
        for dir in [&paths.data, &paths.prefixes, &paths.logs, &paths.art] {
            let _ = std::fs::create_dir_all(dir);
        }
        paths
    }

    /// The Wine prefix a new Windows game gets.
    pub fn new_prefix(&self, game_id: &str) -> PathBuf {
        self.prefixes.join(game_id).join("pfx")
    }

    pub fn downloads(&self) -> PathBuf {
        dirs::download_dir().unwrap_or_else(|| self.home.join("Downloads"))
    }
}
