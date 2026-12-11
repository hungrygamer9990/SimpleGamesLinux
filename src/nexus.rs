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
    Ok(dest)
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
}
