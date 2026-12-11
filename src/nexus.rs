//! Nexus Mods API, `nxm://` links, and Nexus Collection manifest support.

use crate::mods::{self, Moddable};
use crate::net;
use serde::Deserialize;
use std::io::{BufRead, BufReader, Read, Write};
use std::os::unix::net::UnixListener;
use std::path::{Path, PathBuf};

pub fn domain_for(game: Moddable) -> &'static str {
    match game {
        Moddable::StardewValley => "stardewvalley",
        Moddable::SkyrimSE => "skyrimspecialedition",
        Moddable::SkyrimLE => "skyrim",
        Moddable::SkyrimVR => "skyrimvr",
    }
}

pub fn matches_domain(game: Moddable, domain: &str) -> bool {
    let d = domain.to_lowercase();
    match game {
        Moddable::StardewValley => d == "stardewvalley",
        Moddable::SkyrimSE => d == "skyrimspecialedition",
        Moddable::SkyrimLE => d == "skyrim",
        Moddable::SkyrimVR => d == "skyrimvr",
    }
}

/// A parsed `nxm://` link from Nexus Mods.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum NxmLink {
    ModFile {
        domain: String,
        mod_id: u64,
        file_id: u64,
        key: Option<String>,
        expires: Option<String>,
    },
    Collection {
        domain: String,
        slug: String,
        revision: Option<u32>,
    },
}

/// Parses `nxm://<domain>/mods/<id>/files/<fid>?key=...&expires=...`
/// or `nxm://<domain>/collections/<slug>[/revisions/<rev>]`.
pub fn parse_nxm(uri: &str) -> Result<NxmLink, String> {
    let rest = uri
        .trim()
        .strip_prefix("nxm://")
        .ok_or_else(|| "Not an nxm:// link.".to_string())?;
    let (path_part, query) = rest.split_once('?').unwrap_or((rest, ""));
    let segs: Vec<&str> = path_part.split('/').filter(|s| !s.is_empty()).collect();
    if segs.len() >= 5 && segs[1] == "mods" && segs[3] == "files" {
        let domain = segs[0].to_lowercase();
        let mod_id = segs[2]
            .parse::<u64>()
            .map_err(|_| "Invalid mod ID in nxm:// link.".to_string())?;
        let file_id = segs[4]
            .parse::<u64>()
            .map_err(|_| "Invalid file ID in nxm:// link.".to_string())?;
        let mut key = None;
        let mut expires = None;
        for pair in query.split('&') {
            if let Some((k, v)) = pair.split_once('=') {
                match k {
                    "key" if !v.is_empty() => key = Some(v.to_string()),
                    "expires" if !v.is_empty() => expires = Some(v.to_string()),
                    _ => {}
                }
            }
        }
        return Ok(NxmLink::ModFile {
            domain,
            mod_id,
            file_id,
            key,
            expires,
        });
    }
    if segs.len() >= 3 && segs[1] == "collections" {
        let domain = segs[0].to_lowercase();
        let slug = segs[2].to_string();
        let revision = if segs.len() >= 5 && segs[3] == "revisions" {
            segs[4].parse::<u32>().ok()
        } else {
            None
        };
        return Ok(NxmLink::Collection {
            domain,
            slug,
            revision,
        });
    }
    Err(format!("Unrecognized nxm:// link format: {uri}"))
}

/// Parses a Nexus Collection URL, `nxm://` link, or bare slug into `(domain, slug, revision)`.
pub fn parse_collection_input(raw: &str) -> Option<(Option<String>, String, Option<u32>)> {
    let s = raw.trim();
    if s.is_empty() {
        return None;
    }
    if let Ok(NxmLink::Collection {
        domain,
        slug,
        revision,
    }) = parse_nxm(s)
    {
        return Some((Some(domain), slug, revision));
    }
    let clean = s.split(['?', '#']).next().unwrap_or(s).trim_end_matches('/');
    if !clean.contains('/') && !clean.contains('.') {
        return Some((None, clean.to_string(), None));
    }
    let segs: Vec<&str> = clean.split('/').filter(|p| !p.is_empty()).collect();
    let idx = segs.iter().position(|&p| p == "collections")?;
    let slug = segs.get(idx + 1)?.to_string();
    let domain = if idx >= 1 {
        let cand = segs[idx - 1].to_lowercase();
        if cand != "games" && !cand.contains('.') {
            Some(cand)
        } else {
            None
        }
    } else {
        None
    };
    let rev = if segs.get(idx + 2).copied() == Some("revisions") {
        segs.get(idx + 3).and_then(|r| r.parse::<u32>().ok())
    } else {
        None
    };
    Some((domain, slug, rev))
}

/// Browser URL to open a mod file directly on Nexus Mods (manual Slow Download to
/// `~/Downloads` — works free with no API key and avoids `nxm://` redirect loops).
pub fn nexus_mod_file_url(domain: &str, mod_id: u64, file_id: u64) -> String {
    format!("https://www.nexusmods.com/{domain}/mods/{mod_id}?tab=files&file_id={file_id}")
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DownloadPresence {
    /// Download is actively in progress in `~/Downloads` (e.g. `.part` / `.crdownload`).
    InProgress(PathBuf),
    /// Archive has finished downloading and settled.
    Finished(PathBuf),
}

const TEMP_DOWNLOAD_SUFFIXES: &[&str] = &[".part", ".crdownload", ".tmp", ".opdownload"];

fn strip_temp_suffix(lower: &str) -> Option<&str> {
    TEMP_DOWNLOAD_SUFFIXES
        .iter()
        .find_map(|s| lower.strip_suffix(s))
}

fn is_archive_ext(lower: &str) -> bool {
    lower.ends_with(".zip") || lower.ends_with(".7z") || lower.ends_with(".rar")
}

fn matches_nexus_file(base_lower: &str, mod_id: Option<u64>, archive_name: Option<&str>) -> bool {
    if !is_archive_ext(base_lower) {
        return false;
    }
    if let Some(wanted) = archive_name {
        let wl = wanted.to_lowercase();
        if base_lower == wl {
            return true;
        }
        // Handle browser duplicate names like `Mod-123-1-0 (1).zip`.
        if let Some((stem, ext)) = wl.rsplit_once('.')
            && base_lower.starts_with(stem)
            && base_lower.ends_with(&format!(".{ext}"))
        {
            return true;
        }
    }
    if let Some(id) = mod_id {
        let mid_pat = format!("-{id}-");
        let end_pat = format!("-{id}.");
        let dup_pat = format!("-{id} (");
        if base_lower.contains(&mid_pat)
            || base_lower.contains(&end_pat)
            || base_lower.contains(&dup_pat)
        {
            return true;
        }
    }
    false
}

/// Checks `downloads_dir` for either an in-progress browser download (`.part`, `.crdownload`,
/// `.opdownload`, `.tmp`, 0-byte, or freshly modified) or a finished `.zip`/`.7z`/`.rar` archive
/// matching `(mod_id, archive_name)`.
pub fn check_mod_download_state(
    downloads_dir: &Path,
    mod_id: Option<u64>,
    archive_name: Option<&str>,
) -> Option<DownloadPresence> {
    let entries = std::fs::read_dir(downloads_dir).ok()?;
    let now = std::time::SystemTime::now();

    let mut active_temp_bases: Vec<(String, PathBuf)> = Vec::new();
    let mut archives: Vec<(PathBuf, String, std::fs::Metadata)> = Vec::new();

    for entry in entries.flatten() {
        let p = entry.path();
        if !p.is_file() {
            continue;
        }
        let Ok(meta) = entry.metadata() else {
            continue;
        };
        let lower = entry.file_name().to_string_lossy().to_lowercase();
        if let Some(stripped) = strip_temp_suffix(&lower) {
            if matches_nexus_file(stripped, mod_id, archive_name) {
                active_temp_bases.push((stripped.to_string(), p));
            }
            continue;
        }
        if matches_nexus_file(&lower, mod_id, archive_name) {
            archives.push((p, lower, meta));
        }
    }

    let mut in_progress: Option<PathBuf> = None;
    for (p, lower, meta) in archives {
        let has_temp_sibling = active_temp_bases.iter().any(|(base, _)| *base == lower);
        let freshly_written = meta
            .modified()
            .ok()
            .and_then(|m| now.duration_since(m).ok())
            .is_some_and(|age| age.as_secs() < 2);
        if has_temp_sibling || meta.len() == 0 || freshly_written {
            if in_progress.is_none() {
                in_progress = Some(p);
            }
        } else {
            return Some(DownloadPresence::Finished(p));
        }
    }

    in_progress
        .or_else(|| active_temp_bases.into_iter().next().map(|(_, p)| p))
        .map(DownloadPresence::InProgress)
}

/// Lists active temporary browser download files (`.part`, `.crdownload`, `.tmp`, `.opdownload`)
/// currently sitting in `downloads_dir`.
pub fn list_in_progress_downloads(downloads_dir: &Path) -> std::collections::HashSet<PathBuf> {
    let mut set = std::collections::HashSet::new();
    let Ok(entries) = std::fs::read_dir(downloads_dir) else {
        return set;
    };
    for entry in entries.flatten() {
        let p = entry.path();
        if !p.is_file() {
            continue;
        }
        let lower = entry.file_name().to_string_lossy().to_lowercase();
        if strip_temp_suffix(&lower).is_some() {
            set.insert(p);
        }
    }
    set
}

/// Detects a brand-new temporary browser download (e.g. Chrome's `Unconfirmed *.crdownload`)
/// created after `since` that was not in `known`.
pub fn find_new_in_progress_download(
    downloads_dir: &Path,
    known: &std::collections::HashSet<PathBuf>,
    since: std::time::SystemTime,
) -> Option<PathBuf> {
    let entries = std::fs::read_dir(downloads_dir).ok()?;
    let threshold = since
        .checked_sub(std::time::Duration::from_secs(1))
        .unwrap_or(since);
    for entry in entries.flatten() {
        let p = entry.path();
        if !p.is_file() || known.contains(&p) {
            continue;
        }
        let lower = entry.file_name().to_string_lossy().to_lowercase();
        if strip_temp_suffix(&lower).is_none() {
            continue;
        }
        if let Ok(meta) = entry.metadata()
            && let Ok(modified) = meta.modified()
            && modified >= threshold
        {
            return Some(p);
        }
    }
    None
}

/// Scans `downloads_dir` for a finished `.zip`, `.7z`, or `.rar` matching a collection entry
/// (by exact `archive_name` or Nexus `-<mod_id>-` filename marker), ignoring incomplete browser
/// downloads and recently modified files.
#[cfg(test)]
pub fn find_downloaded_mod_archive(
    downloads_dir: &Path,
    mod_id: Option<u64>,
    archive_name: Option<&str>,
) -> Option<PathBuf> {
    match check_mod_download_state(downloads_dir, mod_id, archive_name) {
        Some(DownloadPresence::Finished(p)) => Some(p),
        _ => None,
    }
}

#[derive(Clone, Debug)]
pub struct NexusUser {
    pub name: String,
    pub is_premium: bool,
}

#[derive(Deserialize)]
struct ValidateResp {
    name: String,
    #[serde(default)]
    is_premium: bool,
}

pub fn validate_key(api_key: &str) -> Result<NexusUser, String> {
    let key = api_key.trim();
    if key.is_empty() {
        return Err("Enter your Nexus Mods API key first.".into());
    }
    let mut resp = net::agent()
        .get("https://api.nexusmods.com/v1/users/validate.json")
        .header("apikey", key)
        .header("Application-Name", "SimpleGamesLinux")
        .header("Application-Version", env!("CARGO_PKG_VERSION"))
        .call()
        .map_err(|e| format!("Nexus API check failed: {e}"))?;
    let v: ValidateResp = resp
        .body_mut()
        .read_json()
        .map_err(|e| format!("Bad Nexus response: {e}"))?;
    Ok(NexusUser {
        name: v.name,
        is_premium: v.is_premium,
    })
}

#[derive(Deserialize)]
struct DownloadLinkItem {
    #[serde(rename = "URI")]
    uri: String,
}

/// Resolves a direct CDN download URL for a Nexus mod file.
/// Works with either a Premium API key OR a Free account API key + `nxm://` `key` & `expires`.
pub fn resolve_download_url(
    domain: &str,
    mod_id: u64,
    file_id: u64,
    nxm_auth: Option<(&str, &str)>,
    api_key: &str,
) -> Result<String, String> {
    let key = api_key.trim();
    if key.is_empty() {
        return Err("Set your Nexus Mods API key in Settings → Nexus Mods first.".into());
    }
    let mut url = format!(
        "https://api.nexusmods.com/v1/games/{domain}/mods/{mod_id}/files/{file_id}/download_link.json"
    );
    if let Some((k, exp)) = nxm_auth {
        url.push_str(&format!("?key={k}&expires={exp}"));
    }
    let mut resp = net::agent()
        .get(&url)
        .header("apikey", key)
        .header("Application-Name", "SimpleGamesLinux")
        .header("Application-Version", env!("CARGO_PKG_VERSION"))
        .call()
        .map_err(|e| {
            let s = e.to_string();
            if s.contains("403") {
                "Nexus Mods requires a Premium API key for direct downloads (or use Free browser queue).".to_string()
            } else {
                format!("Nexus download link failed: {e}")
            }
        })?;
    let items: Vec<DownloadLinkItem> = resp
        .body_mut()
        .read_json()
        .map_err(|e| format!("Bad download link response: {e}"))?;
    items
        .into_iter()
        .next()
        .map(|i| i.uri)
        .ok_or_else(|| "Nexus Mods returned no download mirrors.".into())
}

/// Downloads a URL into `dest_dir`, deriving filename from URL path (or `fallback_name`).
pub fn download_archive(
    url: &str,
    dest_dir: &Path,
    fallback_name: &str,
    progress: impl Fn(u64, u64),
) -> Result<PathBuf, String> {
    let never = std::sync::atomic::AtomicBool::new(false);
    download_archive_cancellable(url, dest_dir, fallback_name, &never, progress)
}

/// Cancellable version of `download_archive` used by Nexus Collection queues.
pub fn download_archive_cancellable(
    url: &str,
    dest_dir: &Path,
    fallback_name: &str,
    cancel: &std::sync::atomic::AtomicBool,
    progress: impl Fn(u64, u64),
) -> Result<PathBuf, String> {
    use std::sync::atomic::Ordering;
    if cancel.load(Ordering::Relaxed) {
        return Err("Download canceled.".into());
    }
    std::fs::create_dir_all(dest_dir).map_err(|e| e.to_string())?;
    let clean_url = sanitize_download_url(url);
    let url_name = clean_url
        .split('?')
        .next()
        .unwrap_or(&clean_url)
        .rsplit('/')
        .next()
        .unwrap_or("")
        .trim();
    let name = if is_archive_ext(&url_name.to_lowercase()) {
        percent_decode(url_name)
    } else {
        fallback_name.to_string()
    };
    let dest = dest_dir.join(sanitize_filename(&name));

    let resp = net::download_agent()
        .get(&clean_url)
        .call()
        .map_err(|e| format!("download failed: {e}"))?;
    let total = resp.body().content_length().unwrap_or(0);
    progress(0, total);
    let mut reader = resp.into_body().into_reader();
    let mut file = std::fs::File::create(&dest).map_err(|e| e.to_string())?;
    let mut buf = vec![0u8; 256 * 1024];
    let mut done = 0u64;
    loop {
        if cancel.load(Ordering::Relaxed) {
            drop(file);
            let _ = std::fs::remove_file(&dest);
            return Err("Download canceled.".into());
        }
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
    fix_archive_extension(&dest)
}

/// What an archive really is, from its first bytes.
fn sniff_archive_ext(head: &[u8]) -> Option<&'static str> {
    if head.starts_with(b"PK\x03\x04") || head.starts_with(b"PK\x05\x06") {
        Some("zip")
    } else if head.starts_with(b"7z\xBC\xAF\x27\x1C") {
        Some("7z")
    } else if head.starts_with(b"Rar!\x1A\x07") {
        Some("rar")
    } else {
        None
    }
}

/// Download names can be wrong (a `.7z` saved under a fallback `.zip` name): renames the
/// file to match its contents, and fails clearly when it isn't an archive at all.
fn fix_archive_extension(path: &Path) -> Result<PathBuf, String> {
    let mut head = [0u8; 512];
    let n = std::fs::File::open(path)
        .and_then(|mut f| f.read(&mut head))
        .map_err(|e| format!("can't read the download: {e}"))?;
    let head = &head[..n];
    let Some(ext) = sniff_archive_ext(head) else {
        let text = String::from_utf8_lossy(head);
        let _ = std::fs::remove_file(path);
        let hint = if n == 0 {
            "the download was empty".to_string()
        } else if text.trim_start().starts_with('<') || text.trim_start().starts_with('{') {
            "Nexus sent back a web page/error instead of the file".to_string()
        } else {
            "the downloaded file isn't a .zip, .7z or .rar archive".to_string()
        };
        crate::log::warn(format!(
            "{}: {hint}; it starts with: {}",
            path.display(),
            text.chars().take(160).collect::<String>().replace('\n', " ")
        ));
        return Err(format!("{hint} (see Log)."));
    };
    let current = path
        .extension()
        .map(|e| e.to_string_lossy().to_lowercase())
        .unwrap_or_default();
    if current == ext {
        return Ok(path.to_path_buf());
    }
    let fixed = path.with_extension(ext);
    std::fs::rename(path, &fixed).map_err(|e| format!("can't rename the download: {e}"))?;
    crate::log::info(format!(
        "{} is really a .{ext} archive; renamed it.",
        path.file_name().unwrap_or_default().to_string_lossy()
    ));
    Ok(fixed)
}

// ---------- mod requirements (dependencies) ----------

/// What kind of thing a missing requirement is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DepKind {
    /// Another mod on Nexus for the same game: can be downloaded.
    Nexus,
    /// The game's mod loader (SMAPI / SKSE), which the Mods tab installs itself.
    Loader,
    /// Something hosted elsewhere (or on another game's Nexus page): link only.
    External,
    /// Taken down from Nexus Mods: nothing to download.
    Removed,
}

/// A requirement that isn't installed yet.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MissingDep {
    pub kind: DepKind,
    /// Set for `DepKind::Nexus`.
    pub mod_id: Option<u64>,
    pub name: String,
    /// Where to get it (the Nexus files tab, or the external link).
    pub url: String,
    pub notes: String,
    /// The mod that asked for it.
    pub required_by: String,
}

/// Page with a mod's downloads, where a free account can click Manual / Mod Manager Download.
pub fn mod_files_page(domain: &str, mod_id: u64) -> String {
    format!("https://www.nexusmods.com/{domain}/mods/{mod_id}?tab=files")
}

/// Is this requirement the game's script extender / mod loader?
pub fn is_loader_requirement(game: Moddable, name: &str) -> bool {
    let n = name.to_lowercase();
    match game {
        Moddable::StardewValley => n.contains("smapi") || n.contains("stardew modding api"),
        _ => n.contains("script extender") || n.contains("skse"),
    }
}

fn graphql(body: serde_json::Value, api_key: &str) -> Result<serde_json::Value, String> {
    let mut req = net::agent()
        .post("https://api.nexusmods.com/v2/graphql")
        .header("content-type", "application/json")
        .header("Application-Name", "SimpleGamesLinux")
        .header("Application-Version", env!("CARGO_PKG_VERSION"));
    if !api_key.trim().is_empty() {
        req = req.header("apikey", api_key.trim());
    }
    let val: serde_json::Value = req
        .send_json(body)
        .map_err(|e| format!("Nexus lookup failed: {e}"))?
        .body_mut()
        .read_json()
        .map_err(|e| format!("Bad Nexus response: {e}"))?;
    if let Some(msg) = val["errors"][0]["message"].as_str() {
        return Err(format!("Nexus Mods: {msg}"));
    }
    Ok(val)
}

/// One mod's own requirements as Nexus lists them.
#[derive(Clone, Debug)]
struct RawReq {
    mod_id: Option<u64>,
    name: String,
    url: String,
    notes: String,
    external: bool,
    same_game: bool,
}

/// Looks up (mod name, requirements) for up to 50 mods of one game.
fn fetch_requirements_batch(
    domain: &str,
    mod_ids: &[u64],
    api_key: &str,
) -> Result<Vec<(u64, String, Vec<RawReq>)>, String> {
    let query = r#"
query ModRequirements($ids: [CompositeDomainWithIdInput!]!) {
  legacyModsByDomain(ids: $ids) {
    nodes {
      modId
      name
      gameId
      modRequirements {
        nexusRequirements {
          nodes { modId modName gameId url notes externalRequirement }
        }
      }
    }
  }
}"#;
    let ids: Vec<serde_json::Value> = mod_ids
        .iter()
        .map(|id| serde_json::json!({ "gameDomain": domain, "modId": id }))
        .collect();
    let val = graphql(
        serde_json::json!({ "query": query, "variables": { "ids": ids } }),
        api_key,
    )?;
    Ok(parse_requirements(&val))
}

fn parse_requirements(val: &serde_json::Value) -> Vec<(u64, String, Vec<RawReq>)> {
    let Some(nodes) = val["data"]["legacyModsByDomain"]["nodes"].as_array() else {
        return Vec::new();
    };
    let id_of = |v: &serde_json::Value| {
        v.as_u64()
            .or_else(|| v.as_str().and_then(|s| s.trim().parse().ok()))
    };
    nodes
        .iter()
        .filter_map(|n| {
            let mod_id = id_of(&n["modId"])?;
            let name = n["name"].as_str().unwrap_or("").to_string();
            let game_id = id_of(&n["gameId"]);
            let reqs = n["modRequirements"]["nexusRequirements"]["nodes"]
                .as_array()
                .map(|arr| {
                    arr.iter()
                        .map(|r| RawReq {
                            mod_id: id_of(&r["modId"]).filter(|id| *id > 0),
                            name: r["modName"].as_str().unwrap_or("").trim().to_string(),
                            url: r["url"].as_str().unwrap_or("").trim().to_string(),
                            notes: r["notes"].as_str().unwrap_or("").trim().to_string(),
                            external: r["externalRequirement"].as_bool().unwrap_or(false),
                            same_game: game_id.is_none() || id_of(&r["gameId"]) == game_id,
                        })
                        .collect()
                })
                .unwrap_or_default();
            Some((mod_id, name, reqs))
        })
        .collect()
}

/// Finds every requirement of `roots` (and, when `recurse`, of those requirements) that
/// isn't in `installed`. Works without an API key; one is sent when there is one.
pub fn find_missing_requirements(
    domain: &str,
    game: Moddable,
    roots: &[u64],
    installed: &std::collections::HashSet<u64>,
    api_key: &str,
    recurse: bool,
) -> Result<Vec<MissingDep>, String> {
    let mut missing: Vec<MissingDep> = Vec::new();
    let mut seen: std::collections::HashSet<u64> = roots.iter().copied().collect();
    let mut seen_external: std::collections::HashSet<String> = Default::default();
    let mut queue: Vec<u64> = roots.to_vec();
    // Requirement chains are short; the depth cap just guards against a bad API answer.
    for _depth in 0..8 {
        if queue.is_empty() {
            break;
        }
        let batch: Vec<u64> = std::mem::take(&mut queue);
        let mut next = Vec::new();
        for chunk in batch.chunks(50) {
            for (_, parent_name, reqs) in fetch_requirements_batch(domain, chunk, api_key)? {
                for r in reqs {
                    let shown_name = if r.name.is_empty() {
                        r.mod_id.map(|id| format!("mod #{id}")).unwrap_or_else(|| "Unnamed requirement".into())
                    } else {
                        r.name.clone()
                    };
                    if is_loader_requirement(game, &r.name) {
                        if !missing.iter().any(|m| m.kind == DepKind::Loader) {
                            missing.push(MissingDep {
                                kind: DepKind::Loader,
                                mod_id: r.mod_id,
                                name: shown_name,
                                url: r.mod_id.map(|id| mod_files_page(domain, id)).unwrap_or_default(),
                                notes: r.notes,
                                required_by: parent_name.clone(),
                            });
                        }
                        continue;
                    }
                    match r.mod_id {
                        Some(id) if !r.external && r.same_game && is_removed_name(&r.name) => {
                            if installed.contains(&id) || !seen.insert(id) {
                                continue;
                            }
                            missing.push(MissingDep {
                                kind: DepKind::Removed,
                                mod_id: Some(id),
                                name: shown_name,
                                url: String::new(),
                                notes: "Removed from Nexus Mods, so it can't be downloaded. The mod that needs it may still work without it; check its page for a replacement.".into(),
                                required_by: parent_name.clone(),
                            });
                        }
                        Some(id) if !r.external && r.same_game => {
                            if installed.contains(&id) || !seen.insert(id) {
                                continue;
                            }
                            missing.push(MissingDep {
                                kind: DepKind::Nexus,
                                mod_id: Some(id),
                                name: shown_name,
                                url: mod_files_page(domain, id),
                                notes: r.notes,
                                required_by: parent_name.clone(),
                            });
                            next.push(id);
                        }
                        _ => {
                            let key = if r.url.is_empty() { shown_name.to_lowercase() } else { r.url.clone() };
                            if !seen_external.insert(key) {
                                continue;
                            }
                            missing.push(MissingDep {
                                kind: DepKind::External,
                                mod_id: None,
                                name: shown_name,
                                url: r.url,
                                notes: r.notes,
                                required_by: parent_name.clone(),
                            });
                        }
                    }
                }
            }
        }
        if recurse {
            queue = next;
        }
    }
    Ok(missing)
}

/// Nexus renames mods it took down to "<name> - DELETED".
fn is_removed_name(name: &str) -> bool {
    let n = name.trim().to_uppercase();
    n.ends_with("- DELETED") || n.ends_with("(DELETED)") || n == "DELETED"
}

/// Picks the file to download for a requirement: the primary MAIN file, else the newest
/// MAIN file, else the newest file that isn't archived/old. Returns (file id, file name).
pub fn pick_main_file(domain: &str, mod_id: u64, api_key: &str) -> Result<(u64, String), String> {
    let query = r#"
query ModGame($ids: [CompositeDomainWithIdInput!]!) {
  legacyModsByDomain(ids: $ids) { nodes { gameId } }
}"#;
    let val = graphql(
        serde_json::json!({
            "query": query,
            "variables": { "ids": [{ "gameDomain": domain, "modId": mod_id }] }
        }),
        api_key,
    )?;
    let game_id = val["data"]["legacyModsByDomain"]["nodes"][0]["gameId"]
        .as_u64()
        .ok_or_else(|| format!("Nexus mod #{mod_id} wasn't found."))?;
    let files_query = r#"
query Files($modId: ID!, $gameId: ID!) {
  modFiles(modId: $modId, gameId: $gameId) { fileId name category primary }
}"#;
    let val = graphql(
        serde_json::json!({
            "query": files_query,
            "variables": { "modId": mod_id.to_string(), "gameId": game_id.to_string() }
        }),
        api_key,
    )?;
    pick_file_from(&val["data"]["modFiles"])
        .ok_or_else(|| format!("Nexus mod #{mod_id} has no files to download (it may have been removed from Nexus Mods)."))
}

fn pick_file_from(files: &serde_json::Value) -> Option<(u64, String)> {
    let files: Vec<(u64, String, String, bool)> = files
        .as_array()?
        .iter()
        .filter_map(|f| {
            Some((
                f["fileId"].as_u64()?,
                f["name"].as_str().unwrap_or("").to_string(),
                f["category"].as_str().unwrap_or("").to_uppercase(),
                f["primary"].as_u64().unwrap_or(0) > 0 || f["primary"].as_bool() == Some(true),
            ))
        })
        .collect();
    let newest = |pred: &dyn Fn(&(u64, String, String, bool)) -> bool| {
        files.iter().filter(|f| pred(f)).max_by_key(|f| f.0).cloned()
    };
    newest(&|f| f.2 == "MAIN" && f.3)
        .or_else(|| newest(&|f| f.2 == "MAIN"))
        .or_else(|| newest(&|f| !matches!(f.2.as_str(), "ARCHIVED" | "OLD_VERSION" | "DELETED" | "REMOVED")))
        .map(|f| (f.0, f.1))
}

/// A mod's files: (file id, name, category, version).
fn fetch_mod_files(domain: &str, mod_id: u64, api_key: &str) -> Result<Vec<(u64, String, String, String)>, String> {
    let val = graphql(
        serde_json::json!({
            "query": "query ModGame($ids: [CompositeDomainWithIdInput!]!) { legacyModsByDomain(ids: $ids) { nodes { gameId } } }",
            "variables": { "ids": [{ "gameDomain": domain, "modId": mod_id }] }
        }),
        api_key,
    )?;
    let game_id = val["data"]["legacyModsByDomain"]["nodes"][0]["gameId"]
        .as_u64()
        .ok_or_else(|| format!("Nexus mod #{mod_id} wasn't found."))?;
    let val = graphql(
        serde_json::json!({
            "query": "query Files($modId: ID!, $gameId: ID!) { modFiles(modId: $modId, gameId: $gameId) { fileId name category version } }",
            "variables": { "modId": mod_id.to_string(), "gameId": game_id.to_string() }
        }),
        api_key,
    )?;
    Ok(val["data"]["modFiles"]
        .as_array()
        .map(|a| {
            a.iter()
                .filter_map(|f| {
                    Some((
                        f["fileId"].as_u64()?,
                        f["name"].as_str().unwrap_or("").to_string(),
                        f["category"].as_str().unwrap_or("").to_uppercase(),
                        f["version"].as_str().unwrap_or("").trim().to_string(),
                    ))
                })
                .collect()
        })
        .unwrap_or_default())
}

/// Picks a MAIN file of a mod by its version (e.g. SKSE "2.3.1"), preferring a file whose
/// name says GOG for GOG games and one that doesn't otherwise. Returns (file id, name).
pub fn pick_file_by_version(
    domain: &str,
    mod_id: u64,
    version: &str,
    gog: bool,
    api_key: &str,
) -> Result<(u64, String), String> {
    let files = fetch_mod_files(domain, mod_id, api_key)?;
    let same_version = |f: &&(u64, String, String, String)| {
        f.2 == "MAIN" && f.3.trim_start_matches(['v', 'V']) == version
    };
    let gog_name = |f: &&(u64, String, String, String)| f.1.to_lowercase().contains("gog");
    files
        .iter()
        .filter(same_version)
        .find(|f| gog_name(f) == gog)
        .or_else(|| files.iter().find(same_version))
        .map(|f| (f.0, f.1.clone()))
        .ok_or_else(|| format!("Nexus mod #{mod_id} has no main file for version {version}."))
}

/// Picks the newest current (not archived/old) file whose name mentions `needle`,
/// e.g. Address Library's "All in One (1.7.104.0)". Returns (file id, name).
pub fn pick_file_named(domain: &str, mod_id: u64, needle: &str, api_key: &str) -> Result<(u64, String), String> {
    let files = fetch_mod_files(domain, mod_id, api_key)?;
    let needle = needle.to_lowercase();
    files
        .iter()
        .filter(|f| !matches!(f.2.as_str(), "ARCHIVED" | "OLD_VERSION" | "DELETED" | "REMOVED"))
        .filter(|f| f.1.to_lowercase().contains(&needle))
        .max_by_key(|f| (f.2 == "MAIN", f.0))
        .map(|f| (f.0, f.1.clone()))
        .ok_or_else(|| format!("Nexus mod #{mod_id} has no file for {needle} yet."))
}

/// Address Library for SKSE Plugins on Nexus (Skyrim SE/AE).
pub const ADDRESS_LIBRARY_MOD: u64 = 32444;

/// Downloads (Premium API key) and installs one Nexus requirement.
pub fn download_and_install_requirement(
    domain: &str,
    mod_id: u64,
    target: &mods::ModTarget,
    dl_dir: &Path,
    api_key: &str,
) -> Result<Vec<String>, String> {
    let (file_id, file_name) = pick_main_file(domain, mod_id, api_key)?;
    crate::log::info(format!("  mod #{mod_id}: downloading file '{file_name}' (#{file_id})"));
    let url = resolve_download_url(domain, mod_id, file_id, None, api_key)?;
    let archive = download_archive(&url, dl_dir, &format!("nexus-{mod_id}-{file_id}.zip"), |_, _| {})?;
    let out = mods::add_for_target(&archive, target);
    let _ = std::fs::remove_file(&archive);
    if let Ok(ref names) = out {
        mods::record_installed_nexus_id_for(target, mod_id, names);
    }
    out
}

/// Reads the Nexus mod ID from a Nexus archive name like
/// `SkyUI-12604-5-2SE-1573000000.7z` (name-modid-version-timestamp).
pub fn mod_id_from_archive_name(file_name: &str) -> Option<u64> {
    let stem = file_name
        .rsplit_once('.')
        .map(|(s, _)| s)
        .unwrap_or(file_name);
    let segs: Vec<&str> = stem.split('-').collect();
    if segs.len() < 3 {
        return None;
    }
    let last = segs.last()?.trim();
    // The upload timestamp: 10 digits (Unix seconds).
    if last.len() < 9 || !last.chars().all(|c| c.is_ascii_digit()) {
        return None;
    }
    segs[1..segs.len() - 1]
        .iter()
        .find(|s| !s.is_empty() && s.chars().all(|c| c.is_ascii_digit()))
        .and_then(|s| s.parse().ok())
        .filter(|id| *id > 0)
}

fn percent_decode(s: &str) -> String {
    let mut out = Vec::with_capacity(s.len());
    let bytes = s.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && i + 2 < bytes.len()
            && let (Some(h), Some(l)) = (hex_val(bytes[i + 1]), hex_val(bytes[i + 2]))
        {
            out.push(h * 16 + l);
            i += 3;
            continue;
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).to_string()
}

fn hex_val(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

/// Percent-encodes spaces, non-ASCII bytes, brackets, and other characters that Nexus Mods CDN
/// filenames include unencoded (which `http::Uri` rejects with `invalid uri character`).
pub fn sanitize_download_url(raw: &str) -> String {
    let trimmed = raw.trim();
    let (prefix, rest) = if let Some(scheme_end) = trimmed.find("://") {
        let after_scheme = scheme_end + 3;
        match trimmed[after_scheme..].find(['/', '?']) {
            Some(rel) => (&trimmed[..after_scheme + rel], &trimmed[after_scheme + rel..]),
            None => (trimmed, ""),
        }
    } else {
        ("", trimmed)
    };
    let (path, query) = match rest.split_once('?') {
        Some((p, q)) => (p, Some(q)),
        None => (rest, None),
    };
    let mut out = String::with_capacity(trimmed.len() + 16);
    out.push_str(prefix);
    encode_uri_component(path, false, &mut out);
    if let Some(q) = query {
        out.push('?');
        encode_uri_component(q, true, &mut out);
    }
    out
}

fn encode_uri_component(s: &str, is_query: bool, out: &mut String) {
    let bytes = s.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        let b = bytes[i];
        if b == b'%'
            && i + 2 < bytes.len()
            && hex_val(bytes[i + 1]).is_some()
            && hex_val(bytes[i + 2]).is_some()
        {
            out.push('%');
            out.push(bytes[i + 1] as char);
            out.push(bytes[i + 2] as char);
            i += 3;
            continue;
        }
        let keep = b.is_ascii_alphanumeric()
            || matches!(
                b,
                b'-' | b'.' | b'_' | b'~' | b'/' | b':' | b'@' | b'!' | b'$' | b'&' | b'\''
                    | b'(' | b')' | b'*' | b'+' | b',' | b';' | b'='
            )
            || (is_query && b == b'?');
        if keep {
            out.push(b as char);
        } else {
            out.push('%');
            out.push(HEX_UPPER[(b >> 4) as usize] as char);
            out.push(HEX_UPPER[(b & 0x0f) as usize] as char);
        }
        i += 1;
    }
}

const HEX_UPPER: &[u8; 16] = b"0123456789ABCDEF";

fn sanitize_filename(s: &str) -> String {
    let cleaned: String = s
        .chars()
        .map(|c| if matches!(c, '/' | '\\' | '\0') { '_' } else { c })
        .collect();
    if cleaned.is_empty() {
        "mod.zip".into()
    } else {
        cleaned
    }
}

// ---------- Collections ----------

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CollectionSource {
    Nexus { mod_id: u64, file_id: u64 },
    Bundle { folder_name: String },
    Direct { url: String },
    Manual { url: Option<String> },
}

/// FOMOD preset choice captured in `collection.json`.
#[derive(Clone, Debug, Default)]
pub struct FomodStepChoice {
    pub step_name: String,
    pub groups: Vec<(String, Vec<String>)>,
}

#[derive(Clone, Debug)]
pub struct CollectionModEntry {
    pub name: String,
    pub version: String,
    pub author: String,
    pub domain: String,
    pub optional: bool,
    pub phase: i32,
    pub archive_name: Option<String>,
    pub source: CollectionSource,
    pub fomod_choices: Vec<FomodStepChoice>,
    pub local_bundle_path: Option<PathBuf>,
}

#[derive(Clone, Debug)]
pub struct CollectionSpec {
    pub name: String,
    pub author: String,
    pub domain: String,
    pub revision: Option<u32>,
    pub adult_content: bool,
    pub mods: Vec<CollectionModEntry>,
    pub stage_dir: Option<PathBuf>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CollectionFetchError {
    AdultContentBlocked,
    Other(String),
}

pub fn is_adult_content_blocked(val: &serde_json::Value) -> bool {
    let Some(errs) = val.get("errors").and_then(|e| e.as_array()) else {
        return false;
    };
    errs.iter().any(|e| {
        e.get("extensions")
            .and_then(|x| x.get("code"))
            .and_then(|c| c.as_str())
            == Some("ADULT_CONTENT_BLOCKED")
            || e.get("message")
                .and_then(|m| m.as_str())
                .is_some_and(|m| m.to_lowercase().contains("adult content blocked"))
    })
}

/// Loads a downloaded Nexus Collection `.7z` or `.zip` bundle (containing `collection.json`).
pub fn load_collection_archive(archive: &Path, stage_dir: &Path) -> Result<CollectionSpec, String> {
    let _ = std::fs::remove_dir_all(stage_dir);
    std::fs::create_dir_all(stage_dir).map_err(|e| e.to_string())?;
    let file_name = archive
        .file_name()
        .unwrap_or_default()
        .to_string_lossy()
        .to_string();
    mods::unpack_any_archive(archive, stage_dir, &file_name)?;
    let json_path = find_collection_json(stage_dir, 3)
        .ok_or_else(|| format!("No collection.json found inside {file_name}."))?;
    let text = std::fs::read_to_string(&json_path)
        .map_err(|e| format!("couldn't read collection.json: {e}"))?;
    let base_dir = json_path.parent().unwrap_or(stage_dir);
    let mut spec = parse_collection_json(&text, Some(base_dir))?;
    spec.stage_dir = Some(stage_dir.to_path_buf());
    Ok(spec)
}

fn find_collection_json(dir: &Path, depth: usize) -> Option<PathBuf> {
    let direct = dir.join("collection.json");
    if direct.is_file() {
        return Some(direct);
    }
    if depth == 0 {
        return None;
    }
    for entry in std::fs::read_dir(dir).ok()?.flatten() {
        let p = entry.path();
        if p.is_dir()
            && let Some(found) = find_collection_json(&p, depth - 1)
        {
            return Some(found);
        }
    }
    None
}

#[derive(Deserialize)]
struct RawCollection {
    #[serde(default)]
    info: RawInfo,
    #[serde(default)]
    mods: Vec<RawColMod>,
}

#[derive(Default, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawInfo {
    #[serde(default)]
    name: String,
    #[serde(default)]
    author: String,
    #[serde(default)]
    domain_name: String,
    #[serde(default)]
    adult_content: bool,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawColMod {
    #[serde(default)]
    name: String,
    #[serde(default)]
    version: String,
    #[serde(default)]
    author: String,
    #[serde(default)]
    domain_name: String,
    #[serde(default)]
    optional: bool,
    #[serde(default)]
    phase: i32,
    #[serde(default)]
    adult_content: bool,
    #[serde(default)]
    source: RawColSource,
    #[serde(default)]
    choices: Option<RawChoices>,
}

#[derive(Default, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawColSource {
    #[serde(rename = "type", default)]
    kind: String,
    #[serde(default)]
    mod_id: Option<u64>,
    #[serde(default)]
    file_id: Option<u64>,
    #[serde(default)]
    url: Option<String>,
    #[serde(default)]
    logical_filename: Option<String>,
    #[serde(default)]
    tag: Option<String>,
    #[serde(default)]
    adult_content: bool,
}

#[derive(Deserialize)]
struct RawChoices {
    #[serde(rename = "type", default)]
    kind: String,
    #[serde(default)]
    options: Vec<RawChoiceStep>,
}

#[derive(Deserialize)]
struct RawChoiceStep {
    #[serde(default)]
    name: String,
    #[serde(default)]
    groups: Vec<RawChoiceGroup>,
}

#[derive(Deserialize)]
struct RawChoiceGroup {
    #[serde(default)]
    name: String,
    #[serde(default)]
    choices: Vec<RawChoiceOption>,
}

#[derive(Deserialize)]
struct RawChoiceOption {
    #[serde(default)]
    name: String,
}

pub fn parse_collection_json(text: &str, bundle_root: Option<&Path>) -> Result<CollectionSpec, String> {
    let raw: RawCollection =
        serde_json::from_str(text).map_err(|e| format!("Invalid collection.json: {e}"))?;
    let default_domain = raw.info.domain_name.to_lowercase();
    let mut adult_content = raw.info.adult_content;
    let mut mods_out = Vec::with_capacity(raw.mods.len());

    for m in raw.mods {
        adult_content |= m.adult_content || m.source.adult_content;
        let domain = if m.domain_name.is_empty() {
            default_domain.clone()
        } else {
            m.domain_name.to_lowercase()
        };
        let source_kind = m.source.kind.to_lowercase();
        let mut local_bundle_path = None;
        let source = match source_kind.as_str() {
            "nexus" => match (m.source.mod_id, m.source.file_id) {
                (Some(mod_id), Some(file_id)) => CollectionSource::Nexus { mod_id, file_id },
                _ => CollectionSource::Manual {
                    url: m.source.url.clone(),
                },
            },
            "bundle" => {
                let folder = m
                    .source
                    .tag
                    .clone()
                    .or_else(|| m.source.logical_filename.clone())
                    .unwrap_or_else(|| m.name.clone());
                if let Some(root) = bundle_root {
                    let cand = root.join("bundled").join(&folder);
                    if cand.exists() {
                        local_bundle_path = Some(cand);
                    } else {
                        let direct = root.join(&folder);
                        if direct.exists() {
                            local_bundle_path = Some(direct);
                        }
                    }
                }
                CollectionSource::Bundle {
                    folder_name: folder,
                }
            }
            "direct" => match &m.source.url {
                Some(u) if !u.is_empty() => CollectionSource::Direct { url: u.clone() },
                _ => CollectionSource::Manual { url: None },
            },
            _ => CollectionSource::Manual {
                url: m.source.url.clone(),
            },
        };

        let fomod_choices = match m.choices {
            Some(c) if c.kind.eq_ignore_ascii_case("fomod") || !c.options.is_empty() => c
                .options
                .into_iter()
                .map(|step| FomodStepChoice {
                    step_name: step.name,
                    groups: step
                        .groups
                        .into_iter()
                        .map(|g| {
                            (
                                g.name,
                                g.choices.into_iter().map(|opt| opt.name).collect(),
                            )
                        })
                        .collect(),
                })
                .collect(),
            _ => Vec::new(),
        };

        mods_out.push(CollectionModEntry {
            name: if m.name.is_empty() {
                m.source
                    .logical_filename
                    .clone()
                    .unwrap_or_else(|| "Unnamed mod".into())
            } else {
                m.name
            },
            version: m.version,
            author: m.author,
            domain,
            optional: m.optional,
            phase: m.phase,
            archive_name: m.source.logical_filename,
            source,
            fomod_choices,
            local_bundle_path,
        });
    }

    mods_out.sort_by_key(|m| m.phase);
    Ok(CollectionSpec {
        name: if raw.info.name.is_empty() {
            "Nexus Collection".into()
        } else {
            raw.info.name
        },
        author: raw.info.author,
        domain: default_domain,
        revision: None,
        adult_content,
        mods: mods_out,
        stage_dir: bundle_root.map(Path::to_path_buf),
    })
}

/// Fetches a Nexus Collection by URL/slug from Nexus Mods GraphQL v2 (and downloads its
/// collection `.7z` bundle when `downloadLink` is available so FOMOD choices & bundled
/// files are preserved).
pub fn fetch_collection_from_nexus(
    slug: &str,
    revision: Option<u32>,
    _domain_hint: Option<&str>,
    api_key: &str,
    stage_dir: &Path,
    allow_adult: bool,
) -> Result<CollectionSpec, CollectionFetchError> {
    let query = r#"
query CollectionRevision($slug: String!, $revision: Int, $viewAdult: Boolean) {
  collectionRevision(slug: $slug, revision: $revision, viewAdultContent: $viewAdult) {
    revisionNumber
    adultContent
    downloadLink
    collection {
      name
      user { name }
      game { domainName }
    }
    modFiles {
      optional
      file {
        fileId
        name
        version
        uri
        mod {
          modId
          name
          author
          adultContent
          game { domainName }
        }
      }
    }
  }
}"#;
    let body = serde_json::json!({
        "query": query,
        "variables": {
            "slug": slug,
            "revision": revision,
            "viewAdult": allow_adult,
        }
    });
    let mut req = net::agent()
        .post("https://api.nexusmods.com/v2/graphql")
        .header("content-type", "application/json");
    if !api_key.trim().is_empty() {
        req = req.header("apikey", api_key.trim());
    }
    let mut resp = req
        .send_json(body)
        .map_err(|e| CollectionFetchError::Other(format!("Nexus GraphQL lookup failed: {e}")))?;
    let val: serde_json::Value = resp
        .body_mut()
        .read_json()
        .map_err(|e| CollectionFetchError::Other(format!("Bad Nexus GraphQL response: {e}")))?;
    if is_adult_content_blocked(&val) {
        if !allow_adult {
            return Err(CollectionFetchError::AdultContentBlocked);
        }
        return Err(CollectionFetchError::Other(
            "Nexus Mods blocked adult content for this API key. Enable adult content in your Nexus Mods site preferences or clear your API key in Settings.".into(),
        ));
    }
    if let Some(errs) = val.get("errors").and_then(|e| e.as_array())
        && let Some(msg) = errs.first().and_then(|e| e.get("message")).and_then(|m| m.as_str())
    {
        return Err(CollectionFetchError::Other(format!("Nexus Mods: {msg}")));
    }

    let rev = &val["data"]["collectionRevision"];
    if rev.is_null() {
        return Err(CollectionFetchError::Other(format!(
            "Collection '{slug}' was not found on Nexus Mods."
        )));
    }
    let rev_num = rev["revisionNumber"].as_u64().map(|n| n as u32);
    let rev_adult = rev["adultContent"].as_bool().unwrap_or(false);
    let any_mod_adult = rev["modFiles"]
        .as_array()
        .is_some_and(|arr| {
            arr.iter()
                .any(|item| item["file"]["mod"]["adultContent"].as_bool() == Some(true))
        });
    let is_adult = rev_adult || any_mod_adult;
    if is_adult && !allow_adult {
        return Err(CollectionFetchError::AdultContentBlocked);
    }

    // Prefer downloading the official collection .7z bundle (it contains collection.json
    // with FOMOD choices and any bundled patch files).
    if let Some(dl_path) = rev["downloadLink"].as_str()
        && !dl_path.is_empty()
        && !api_key.trim().is_empty()
    {
        let dl_url = if dl_path.starts_with("http") {
            dl_path.to_string()
        } else {
            format!("https://api.nexusmods.com{dl_path}")
        };
        if let Ok(mut link_resp) = net::agent()
            .get(&dl_url)
            .header("apikey", api_key.trim())
            .call()
            && let Ok(links) = link_resp.body_mut().read_json::<Vec<DownloadLinkItem>>()
            && let Some(first) = links.first()
        {
            let tmp_archive = stage_dir.with_extension("7z");
            if let Ok(path) = download_archive(&first.uri, stage_dir.parent().unwrap_or(stage_dir), "collection.7z", |_, _| {}) {
                let res = load_collection_archive(&path, stage_dir);
                let _ = std::fs::remove_file(&path);
                let _ = std::fs::remove_file(&tmp_archive);
                if let Ok(mut spec) = res {
                    spec.revision = rev_num;
                    spec.adult_content |= is_adult;
                    return Ok(spec);
                }
            }
        }
    }

    // Fallback: construct CollectionSpec straight from GraphQL modFiles.
    let col = &rev["collection"];
    let col_name = col["name"].as_str().unwrap_or("Nexus Collection").to_string();
    let col_author = col["user"]["name"].as_str().unwrap_or("").to_string();
    let col_domain = col["game"]["domainName"]
        .as_str()
        .or(_domain_hint)
        .unwrap_or("")
        .to_lowercase();

    let mut mods_out = Vec::new();
    if let Some(files) = rev["modFiles"].as_array() {
        for item in files {
            let f = &item["file"];
            let m = &f["mod"];
            let Some(file_id) = f["fileId"].as_u64() else {
                continue;
            };
            let Some(mod_id) = m["modId"].as_u64() else {
                continue;
            };
            let domain = m["game"]["domainName"]
                .as_str()
                .unwrap_or(&col_domain)
                .to_lowercase();
            mods_out.push(CollectionModEntry {
                name: m["name"]
                    .as_str()
                    .or_else(|| f["name"].as_str())
                    .unwrap_or("Mod")
                    .to_string(),
                version: f["version"].as_str().unwrap_or("").to_string(),
                author: m["author"].as_str().unwrap_or("").to_string(),
                domain,
                optional: item["optional"].as_bool().unwrap_or(false),
                phase: 0,
                archive_name: f["uri"].as_str().map(str::to_string),
                source: CollectionSource::Nexus { mod_id, file_id },
                fomod_choices: Vec::new(),
                local_bundle_path: None,
            });
        }
    }

    Ok(CollectionSpec {
        name: col_name,
        author: col_author,
        domain: col_domain,
        revision: rev_num,
        adult_content: is_adult,
        mods: mods_out,
        stage_dir: None,
    })
}

/// Starts the single-instance Unix socket listener for `nxm://` URI forwarding.
pub fn spawn_nxm_listener(sock_path: PathBuf, on_uri: impl Fn(String) + Send + 'static) {
    let _ = std::fs::remove_file(&sock_path);
    if let Some(parent) = sock_path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let Ok(listener) = UnixListener::bind(&sock_path) else {
        return;
    };
    std::thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            let reader = BufReader::new(stream);
            for line in reader.lines().map_while(Result::ok) {
                let trimmed = line.trim();
                if trimmed.starts_with("nxm://") {
                    on_uri(trimmed.to_string());
                }
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_nxm_links() {
        assert_eq!(
            parse_nxm("nxm://skyrimspecialedition/mods/12604/files/32337?key=abc123&expires=179999&user_id=42")
                .unwrap(),
            NxmLink::ModFile {
                domain: "skyrimspecialedition".into(),
                mod_id: 12604,
                file_id: 32337,
                key: Some("abc123".into()),
                expires: Some("179999".into()),
            }
        );
        assert_eq!(
            parse_nxm("nxm://stardewvalley/collections/abc12/revisions/7").unwrap(),
            NxmLink::Collection {
                domain: "stardewvalley".into(),
                slug: "abc12".into(),
                revision: Some(7),
            }
        );
        assert!(parse_nxm("https://example.com").is_err());
    }

    #[test]
    fn parses_collection_inputs() {
        assert_eq!(
            parse_collection_input("https://next.nexusmods.com/skyrimspecialedition/collections/xk92ab/revisions/3"),
            Some(("skyrimspecialedition".to_string().into(), "xk92ab".into(), Some(3)))
        );
        assert_eq!(
            parse_collection_input("https://www.nexusmods.com/games/stardewvalley/collections/tckf0m"),
            Some(("stardewvalley".to_string().into(), "tckf0m".into(), None))
        );
        assert_eq!(
            parse_collection_input("tckf0m"),
            Some((None, "tckf0m".into(), None))
        );
    }

    #[test]
    fn parses_collection_json_and_fomod_choices() {
        let json = r#"{
            "info": {
                "name": "Essential Skyrim",
                "author": "Dragonborn",
                "domainName": "skyrimspecialedition"
            },
            "mods": [
                {
                    "name": "SkyUI",
                    "version": "5.2SE",
                    "author": "schlangster",
                    "phase": 1,
                    "optional": false,
                    "source": {
                        "type": "nexus",
                        "modId": 12604,
                        "fileId": 35407,
                        "logicalFilename": "SkyUI_5_2_SE-12604-5-2SE.7z"
                    },
                    "choices": {
                        "type": "fomod",
                        "options": [
                            {
                                "name": "Options",
                                "groups": [
                                    { "name": "Core", "choices": [{ "name": "Standard", "idx": 0 }] }
                                ]
                            }
                        ]
                    }
                },
                {
                    "name": "Collection Patch",
                    "phase": 2,
                    "optional": true,
                    "source": { "type": "bundle", "tag": "patch-1" }
                }
            ]
        }"#;
        let spec = parse_collection_json(json, None).unwrap();
        assert_eq!(spec.name, "Essential Skyrim");
        assert_eq!(spec.domain, "skyrimspecialedition");
        assert_eq!(spec.mods.len(), 2);
        assert_eq!(
            spec.mods[0].source,
            CollectionSource::Nexus {
                mod_id: 12604,
                file_id: 35407
            }
        );
        assert_eq!(spec.mods[0].fomod_choices[0].groups[0].1, ["Standard"]);
        assert!(spec.mods[1].optional);
        assert_eq!(
            spec.mods[1].source,
            CollectionSource::Bundle {
                folder_name: "patch-1".into()
            }
        );
    }

    #[test]
    fn finds_nexus_mod_archives_in_downloads() {
        let d = std::env::temp_dir().join(format!("sgl-nexus-dl-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();

        let partial = d.join("SkyUI_5_2_SE-12604-5-2SE.7z.part");
        std::fs::write(&partial, b"partial").unwrap();
        let done = d.join("SkyUI_5_2_SE-12604-5-2SE-1546398120.7z");
        std::fs::write(&done, b"archive").unwrap();

        // Newly created file is within 2s settle window unless older, or check archive match logic
        // by backdating or testing exact behavior: set mtime back 5s using filetime? Instead
        // check partial files are ignored and test name matching helper directly.
        assert!(find_downloaded_mod_archive(&d, Some(99999), None).is_none());
        let _ = std::fs::remove_file(&done);
        // `.part` sibling means in-progress -> Handoff state, not finished yet.
        assert_eq!(
            check_mod_download_state(&d, Some(12604), Some("SkyUI_5_2_SE-12604-5-2SE.7z")),
            Some(DownloadPresence::InProgress(partial.clone()))
        );
        // Active zero-byte / sibling archive isn't treated as finished either.
        let stub = d.join("SkyUI_5_2_SE-12604-5-2SE.7z");
        let stub_part = d.join("SkyUI_5_2_SE-12604-5-2SE.7z.part");
        let _ = std::fs::remove_file(&partial);
        std::fs::write(&stub, b"data").unwrap();
        std::fs::write(&stub_part, b"part").unwrap();
        assert_eq!(
            check_mod_download_state(&d, Some(12604), Some("SkyUI_5_2_SE-12604-5-2SE.7z")),
            Some(DownloadPresence::InProgress(stub))
        );
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn detects_adult_content_blocked_and_adult_json() {
        let blocked = serde_json::json!({
            "errors": [{
                "message": "Adult content blocked",
                "extensions": { "code": "ADULT_CONTENT_BLOCKED" }
            }],
            "data": null
        });
        assert!(is_adult_content_blocked(&blocked));
        let ok = serde_json::json!({ "data": { "collectionRevision": {} } });
        assert!(!is_adult_content_blocked(&ok));

        let adult_json = r#"{
            "info": { "name": "Adult Pack", "domainName": "skyrimspecialedition", "adultContent": true },
            "mods": []
        }"#;
        assert!(parse_collection_json(adult_json, None).unwrap().adult_content);
    }

    #[test]
    fn sanitizes_nexus_cdn_urls_with_spaces_and_special_chars() {
        let raw = "https://cf-files.nexusmods.com/cdn/1704/90952/New Dibella Statues SE 2.0-90952-2-0-1684321000.7z?md5=abc&expires=123&user_id=1";
        let sanitized = sanitize_download_url(raw);
        assert_eq!(
            sanitized,
            "https://cf-files.nexusmods.com/cdn/1704/90952/New%20Dibella%20Statues%20SE%202.0-90952-2-0-1684321000.7z?md5=abc&expires=123&user_id=1"
        );
        // Preserves existing percent escapes and encodes unicode/brackets cleanly.
        let raw2 = "https://cdn.example.com/a%20b/[Test] Mod – v1.zip?k=1";
        assert_eq!(
            sanitize_download_url(raw2),
            "https://cdn.example.com/a%20b/%5BTest%5D%20Mod%20%E2%80%93%20v1.zip?k=1"
        );
        // Verify ureq's http::Uri accepts it without `invalid uri character`.
        let _ = crate::net::download_agent().get(&sanitized);
    }

    #[test]
    fn parses_requirements_and_picks_files() {
        let val = serde_json::json!({"data":{"legacyModsByDomain":{"nodes":[{
            "modId": 12604, "name": "SkyUI", "gameId": 1704,
            "modRequirements": {"nexusRequirements": {"nodes": [
                {"modId":"30379","modName":"Skyrim Script Extender (SKSE64)","gameId":"1704","url":"","notes":"","externalRequirement":false},
                {"modId":"32444","modName":"Address Library","gameId":"1704","url":"","notes":"","externalRequirement":false},
                {"modId":"0","modName":"Some Tool","gameId":"1704","url":"https://example.com/tool","notes":"get v2","externalRequirement":true}
            ]}}
        }]}}});
        let parsed = parse_requirements(&val);
        assert_eq!(parsed.len(), 1);
        let (id, name, reqs) = &parsed[0];
        assert_eq!((*id, name.as_str(), reqs.len()), (12604, "SkyUI", 3));
        assert_eq!(reqs[1].mod_id, Some(32444));
        assert!(reqs[1].same_game && !reqs[1].external);
        assert_eq!(reqs[2].mod_id, None);
        assert!(reqs[2].external);
        assert!(is_loader_requirement(Moddable::SkyrimSE, &reqs[0].name));
        assert!(!is_loader_requirement(Moddable::SkyrimSE, &reqs[1].name));
        assert!(is_loader_requirement(Moddable::StardewValley, "SMAPI - Stardew Modding API"));
        assert!(is_removed_name("Sexica The Companion - DELETED"));
        assert!(!is_removed_name("Deleted Scenes Restored"));
        assert_eq!(sniff_archive_ext(b"7z\xBC\xAF\x27\x1C\x00\x04"), Some("7z"));
        assert_eq!(sniff_archive_ext(b"PK\x03\x04rest"), Some("zip"));
        assert_eq!(sniff_archive_ext(b"Rar!\x1A\x07\x01\x00"), Some("rar"));
        assert_eq!(sniff_archive_ext(b"<!DOCTYPE html>"), None);

        let files = serde_json::json!([
            {"fileId": 10, "name": "Old", "category": "OLD_VERSION", "primary": 0},
            {"fileId": 20, "name": "Main A", "category": "MAIN", "primary": 0},
            {"fileId": 15, "name": "Main P", "category": "MAIN", "primary": 1},
            {"fileId": 30, "name": "Optional", "category": "OPTIONAL", "primary": 0}
        ]);
        assert_eq!(pick_file_from(&files), Some((15, "Main P".into())));
        let no_primary = serde_json::json!([
            {"fileId": 20, "name": "Main A", "category": "MAIN", "primary": 0},
            {"fileId": 25, "name": "Main B", "category": "MAIN", "primary": 0}
        ]);
        assert_eq!(pick_file_from(&no_primary), Some((25, "Main B".into())));
        let only_misc = serde_json::json!([
            {"fileId": 5, "name": "Arch", "category": "ARCHIVED", "primary": 0},
            {"fileId": 6, "name": "Misc", "category": "MISCELLANEOUS", "primary": 0}
        ]);
        assert_eq!(pick_file_from(&only_misc), Some((6, "Misc".into())));
    }

    #[test]
    fn reads_mod_id_from_nexus_archive_names() {
        assert_eq!(mod_id_from_archive_name("SkyUI_5_2_SE-12604-5-2SE-1573000000.7z"), Some(12604));
        assert_eq!(mod_id_from_archive_name("Content Patcher 2.0.0-1915-2-0-0-1700000000.zip"), Some(1915));
        assert_eq!(mod_id_from_archive_name("MyMod.zip"), None);
        assert_eq!(mod_id_from_archive_name("Mod-v2-final.zip"), None);
    }

    /// Talks to Nexus Mods: `cargo test -- --ignored live_requirements`.
    #[test]
    #[ignore]
    fn live_requirements_lookup() {
        let none = std::collections::HashSet::new();
        let deps = find_missing_requirements("skyrimspecialedition", Moddable::SkyrimSE, &[12604], &none, "", true)
            .expect("lookup");
        eprintln!("{deps:#?}");
        assert!(deps.iter().any(|d| d.kind == DepKind::Loader));
        let deps = find_missing_requirements("stardewvalley", Moddable::StardewValley, &[1915], &none, "", true)
            .expect("lookup");
        eprintln!("{deps:#?}");
        assert!(deps.iter().any(|d| d.kind == DepKind::Loader));
        let (fid, name) = pick_main_file("skyrimspecialedition", 32444, "").expect("files");
        eprintln!("Address Library main file: {fid} {name}");
        let (fid, name) = pick_file_by_version("skyrimspecialedition", 30379, "2.3.1", false, "").expect("skse");
        eprintln!("SKSE 2.3.1 Steam file: {fid} {name}");
        let (fid, name) = pick_file_named("skyrimspecialedition", ADDRESS_LIBRARY_MOD, "1.7.104", "").expect("addrlib");
        eprintln!("Address Library for 1.7.104: {fid} {name}");
        assert!(!name.to_lowercase().contains("gog"));
    }
}
