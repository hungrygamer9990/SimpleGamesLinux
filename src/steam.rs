//! Reading the local Steam install: library folders, installed games, cached art.

use std::path::{Path, PathBuf};

/// Steam installs we can find (native and Flatpak), without duplicates.
pub fn steam_roots(home: &Path) -> Vec<PathBuf> {
    let candidates = [
        home.join(".local/share/Steam"),
        home.join(".steam/steam"),
        home.join(".steam/root"),
        home.join(".var/app/com.valvesoftware.Steam/data/Steam"),
        home.join(".var/app/com.valvesoftware.Steam/.local/share/Steam"),
    ];
    let mut roots: Vec<PathBuf> = Vec::new();
    for c in candidates {
        if c.join("steamapps").is_dir()
            && let Ok(real) = std::fs::canonicalize(&c)
            && !roots.contains(&real)
        {
            roots.push(real);
        }
    }
    roots
}

/// Every Steam library folder (the root itself plus any extra drives).
pub fn library_folders(root: &Path) -> Vec<PathBuf> {
    let mut libs = vec![root.to_path_buf()];
    for file in [
        root.join("steamapps/libraryfolders.vdf"),
        root.join("config/libraryfolders.vdf"),
    ] {
        if let Ok(text) = std::fs::read_to_string(&file) {
            for (key, value) in vdf_pairs(&text) {
                if key.eq_ignore_ascii_case("path") {
                    let p = PathBuf::from(value);
                    let p = std::fs::canonicalize(&p).unwrap_or(p);
                    if p.join("steamapps").is_dir() && !libs.contains(&p) {
                        libs.push(p);
                    }
                }
            }
        }
    }
    libs
}

#[derive(Clone, Debug)]
pub struct SteamApp {
    pub appid: u32,
    pub name: String,
    pub install_dir: PathBuf,
}

/// Installed Steam games (Proton, runtimes and redistributables left out).
pub fn installed_games(roots: &[PathBuf]) -> Vec<SteamApp> {
    let mut apps: Vec<SteamApp> = Vec::new();
    for root in roots {
        for lib in library_folders(root) {
            let Ok(entries) = std::fs::read_dir(lib.join("steamapps")) else {
                continue;
            };
            for entry in entries.flatten() {
                let name = entry.file_name().to_string_lossy().to_string();
                if !(name.starts_with("appmanifest_") && name.ends_with(".acf")) {
                    continue;
                }
                let Ok(text) = std::fs::read_to_string(entry.path()) else {
                    continue;
                };
                if let Some(app) = parse_manifest(&text, &lib)
                    && !is_tool(&app.name)
                    && app.install_dir.is_dir()
                    && !apps.iter().any(|a| a.appid == app.appid)
                {
                    apps.push(app);
                }
            }
        }
    }
    apps
}

fn parse_manifest(text: &str, lib: &Path) -> Option<SteamApp> {
    let pairs = vdf_pairs(text);
    let get = |k: &str| {
        pairs
            .iter()
            .find(|(key, _)| key.eq_ignore_ascii_case(k))
            .map(|(_, v)| v.clone())
    };
    let appid = get("appid")?.parse().ok()?;
    let name = get("name")?;
    let installdir = get("installdir")?;
    Some(SteamApp {
        appid,
        name,
        install_dir: lib.join("steamapps/common").join(installdir),
    })
}

/// Steam "apps" that aren't games.
pub fn is_tool(name: &str) -> bool {
    let n = name.to_lowercase();
    n.starts_with("proton")
        || n.starts_with("steam linux runtime")
        || n.starts_with("steamworks")
        || n == "steamvr"
        || n.contains("redistributable")
}

/// Cover art Steam has already downloaded for its own library view.
pub fn cached_cover(roots: &[PathBuf], appid: u32) -> Option<PathBuf> {
    for root in roots {
        let cache = root.join("appcache/librarycache");
        // Older layout: <appid>_library_600x900.jpg
        let flat = cache.join(format!("{appid}_library_600x900.jpg"));
        if flat.is_file() {
            return Some(flat);
        }
        // Newer layout: <appid>/library_600x900.jpg, sometimes one folder deeper.
        let dir = cache.join(appid.to_string());
        let direct = dir.join("library_600x900.jpg");
        if direct.is_file() {
            return Some(direct);
        }
        if let Ok(entries) = std::fs::read_dir(&dir) {
            for e in entries.flatten() {
                let p = e.path().join("library_600x900.jpg");
                if p.is_file() {
                    return Some(p);
                }
            }
        }
    }
    None
}

/// Flattens Valve's KeyValues text format into (key, value) string pairs, in order.
/// Nesting is ignored, which is all we need for manifests and library lists.
pub fn vdf_pairs(text: &str) -> Vec<(String, String)> {
    let mut tokens: Vec<Option<String>> = Vec::new(); // None marks a brace
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '"' => {
                let mut s = String::new();
                while let Some(c) = chars.next() {
                    match c {
                        '\\' => match chars.next() {
                            Some('n') => s.push('\n'),
                            Some('t') => s.push('\t'),
                            Some(other) => s.push(other),
                            None => break,
                        },
                        '"' => break,
                        _ => s.push(c),
                    }
                }
                tokens.push(Some(s));
            }
            '{' | '}' => tokens.push(None),
            '/' if chars.peek() == Some(&'/') => {
                for c in chars.by_ref() {
                    if c == '\n' {
                        break;
                    }
                }
            }
            _ => {}
        }
    }
    let mut pairs = Vec::new();
    let mut i = 0;
    while i + 1 < tokens.len() {
        if let (Some(k), Some(v)) = (&tokens[i], &tokens[i + 1]) {
            pairs.push((k.clone(), v.clone()));
            i += 2;
        } else {
            i += 1;
        }
    }
    pairs
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_manifest_and_library_list() {
        let acf = r#""AppState"
{
	"appid"		"367520"
	"name"		"Hollow Knight"
	"StateFlags"		"4"
	"installdir"		"Hollow Knight"
	"UserConfig"
	{
		"language"		"english"
	}
}"#;
        let app = parse_manifest(acf, Path::new("/lib")).unwrap();
        assert_eq!(app.appid, 367520);
        assert_eq!(app.name, "Hollow Knight");
        assert_eq!(
            app.install_dir,
            PathBuf::from("/lib/steamapps/common/Hollow Knight")
        );

        let lf = r#""libraryfolders"
{
	"0"
	{
		"path"		"/home/joe/.local/share/Steam"
		"apps" { "228980" "123" }
	}
	"1"
	{
		"path"		"/mnt/games/SteamLibrary"
	}
}"#;
        let paths: Vec<_> = vdf_pairs(lf)
            .into_iter()
            .filter(|(k, _)| k == "path")
            .map(|(_, v)| v)
            .collect();
        assert_eq!(
            paths,
            vec!["/home/joe/.local/share/Steam", "/mnt/games/SteamLibrary"]
        );
    }

    #[test]
    fn filters_tools() {
        assert!(is_tool("Proton Experimental"));
        assert!(is_tool("Steam Linux Runtime 3.0 (sniper)"));
        assert!(is_tool("Steamworks Common Redistributables"));
        assert!(!is_tool("Hollow Knight"));
    }
}
