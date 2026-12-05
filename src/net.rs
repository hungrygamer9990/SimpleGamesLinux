//! Small HTTP helpers.

use std::time::Duration;

const USER_AGENT: &str = concat!(
    "SimpleGamesLinux/",
    env!("CARGO_PKG_VERSION"),
    " (+https://github.com/hungrygamer9990/SimpleGamesLinux)"
);

/// Trust the system's certificate store (so distro CA updates and corporate
/// proxies work), like the rest of the desktop does.
fn tls() -> ureq::tls::TlsConfig {
    ureq::tls::TlsConfig::builder()
        .root_certs(ureq::tls::RootCerts::PlatformVerifier)
        .build()
}

/// For API calls and images: give up after 20 seconds.
pub fn agent() -> ureq::Agent {
    ureq::Agent::config_builder()
        .tls_config(tls())
        .user_agent(USER_AGENT)
        .timeout_global(Some(Duration::from_secs(20)))
        .build()
        .into()
}

/// For big downloads: only the connection has a time limit.
pub fn download_agent() -> ureq::Agent {
    ureq::Agent::config_builder()
        .tls_config(tls())
        .user_agent(USER_AGENT)
        .timeout_connect(Some(Duration::from_secs(15)))
        .build()
        .into()
}

pub fn get_json<T: serde::de::DeserializeOwned>(url: &str) -> Result<T, String> {
    agent()
        .get(url)
        .call()
        .map_err(|e| e.to_string())?
        .body_mut()
        .read_json()
        .map_err(|e| e.to_string())
}

pub fn get_text(url: &str) -> Result<String, String> {
    agent()
        .get(url)
        .call()
        .map_err(|e| e.to_string())?
        .body_mut()
        .read_to_string()
        .map_err(|e| e.to_string())
}

/// Downloads an image (at most 10 MB). Fails unless the server says it's an image.
pub fn get_image(url: &str) -> Result<Vec<u8>, String> {
    let mut resp = agent().get(url).call().map_err(|e| e.to_string())?;
    let is_image = resp
        .headers()
        .get("content-type")
        .and_then(|v| v.to_str().ok())
        .is_some_and(|v| v.starts_with("image/"));
    if !is_image {
        return Err("not an image".into());
    }
    let bytes = resp.body_mut().read_to_vec().map_err(|e| e.to_string())?;
    if bytes.len() < 1024 {
        return Err("image too small".into());
    }
    Ok(bytes)
}
