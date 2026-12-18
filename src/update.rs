//! New-version check against the project's GitHub Releases.
//!
//! Synchronous on purpose, like the rest of the crate: one HTTP/1.1 GET over a
//! rustls stream, the same pattern `doh.rs` and `proxy.rs` already use. The GUI
//! runs it on its own thread and never on the paint loop.

use std::fs;
use std::io::{self, Read, Write};
use std::net::{TcpStream, ToSocketAddrs};
use std::path::PathBuf;
use std::sync::{Arc, OnceLock};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use rustls::pki_types::ServerName;
use rustls::{ClientConfig, ClientConnection};
use serde::{Deserialize, Serialize};

/// The GitHub repository whose releases this build checks, as `owner/name`.
///
/// CI sets `AG_RELEASES_REPO` to the repository it builds in, so a build of
/// any fork offers that fork's releases - its own platforms and its own
/// changes - and not another project's. A local build checks this fork.
pub const RELEASES_REPO: &str = match option_env!("AG_RELEASES_REPO") {
    Some(repo) => repo,
    None => "Breakdownx/psychotic-fork",
};

/// Where the "new version" button and line send the user: always `/latest`.
pub fn releases_latest_url() -> String {
    format!("https://github.com/{RELEASES_REPO}/releases/latest")
}

const API_HOST: &str = "api.github.com";

fn api_path() -> String {
    format!("/repos/{RELEASES_REPO}/releases/latest")
}
const CHECK_INTERVAL: Duration = Duration::from_secs(8 * 60 * 60);

const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
const IO_TIMEOUT: Duration = Duration::from_secs(10);
const MAX_BODY: usize = 256 * 1024;

/// The one name the user sees for this application - the window, the exe's
/// properties, the .app, the DMG, the release titles. Always next to its
/// version, so that number is never read as the version of an Antigravity
/// client. Internal identifiers (`AGUnlocker`, `com.agunlocker.*`) are not
/// names and stay as they are.
pub const APP_NAME: &str = "Antigravity Unlocker";

/// The fork's own version: the package version in Cargo.toml, nothing else.
///
/// Since 1.0.0 it is independent of Antigravity's numbering - Antigravity
/// Unlocker 1.0.0 finds Antigravity IDE 2.35.2 just as well, and the next fix of the
/// fork is 1.0.1. The release tag is `v<this>` (checked by both workflows).
pub fn current_version() -> &'static str {
    env!("CARGO_PKG_VERSION")
}

/// «Antigravity Unlocker 1.0.0» - the window title, the reports, --status.
pub fn app_title() -> String {
    format!("{APP_NAME} {}", current_version())
}

/// Releases published before this moment belong to the old numbering, which
/// followed Antigravity (2.35.2, 2.35.1_1, ...). Numerically every one of them
/// is above 1.0.0, so without this a 1.x build would offer v2.35.2 as an update
/// - from a cached check, or from `/latest` before 1.0.0 is up. After the last
/// old release (v2.35.2, 2026-11-27 15:02 UTC) and before the first new one.
const OWN_NUMBERING_SINCE: &str = "2026-11-28T00:00:00Z";

/// Whether `release` is from the series before the fork's own numbering.
///
/// By publication date rather than by the shape of the number: the fork will
/// one day reach 2.x itself, and a date cannot collide with a future version.
/// GitHub's timestamps are fixed-width UTC (`YYYY-MM-DDTHH:MM:SSZ`), so they
/// compare as strings. A release without a date is judged by its number.
fn is_legacy_release(release: &ReleaseInfo) -> bool {
    release
        .published_at
        .as_deref()
        .is_some_and(|at| at.trim() < OWN_NUMBERING_SINCE)
}

/// The update rule with the running version passed in, so it can be tested
/// against versions other than the one this test binary was built as.
fn is_update_for(release: &ReleaseInfo, current: &str) -> bool {
    !release.draft
        && !is_legacy_release(release)
        && is_newer_version(&release.tag_name, current)
}

/// Information about a GitHub release asset.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ReleaseAsset {
    pub name: String,
    pub browser_download_url: String,
    #[serde(default)]
    pub size: u64,
    /// `sha256:<hex>`, as GitHub publishes it for every release file.
    #[serde(default)]
    pub digest: Option<String>,
}

/// Details of the latest release fetched from the GitHub API.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ReleaseInfo {
    pub tag_name: String,
    pub html_url: String,
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub body: Option<String>,
    #[serde(default)]
    pub published_at: Option<String>,
    #[serde(default)]
    pub prerelease: bool,
    #[serde(default)]
    pub draft: bool,
    #[serde(default)]
    pub assets: Vec<ReleaseAsset>,
}

impl ReleaseInfo {
    /// Returns true if this release is an update for the running binary: of the
    /// fork's own numbering and strictly newer.
    pub fn is_newer_than_current(&self) -> bool {
        is_update_for(self, current_version())
    }

    /// Strips leading 'v' / 'V' and whitespace from tag name for display.
    pub fn display_version(&self) -> &str {
        self.tag_name
            .trim()
            .trim_start_matches(|c| c == 'v' || c == 'V')
    }
}

/// Cached check payload stored on disk.
#[derive(Debug, Serialize, Deserialize)]
struct CachedCheck {
    checked_at_unix: u64,
    release: ReleaseInfo,
}

/// Returns the path to the update check cache file in the system temp directory.
fn cache_path() -> PathBuf {
    // Per repository: a check cached against another one must not be offered.
    // `_v1`: the fork's own numbering. A check cached by a 2.35.x build is not
    // read back as if it had been made for this one.
    std::env::temp_dir().join(format!(
        "ag_unlocker_update_cache_v1_{}.json",
        RELEASES_REPO.replace(['/', '\\'], "_")
    ))
}

/// Compares two version strings (e.g. "v2.11.0_4" vs "2.11.0_1", "2.11.0" vs "2.10.0").
/// Returns true if `remote` is strictly newer than `current`.
pub fn is_newer_version(remote: &str, current: &str) -> bool {
    let parse_segments = |v: &str| -> Vec<u64> {
        let clean = v.trim().trim_start_matches(|c| c == 'v' || c == 'V');
        clean
            .split(|c: char| !c.is_ascii_digit())
            .filter(|s| !s.is_empty())
            .filter_map(|s| s.parse::<u64>().ok())
            .collect()
    };

    let r_parts = parse_segments(remote);
    let c_parts = parse_segments(current);

    let max_len = r_parts.len().max(c_parts.len());
    for i in 0..max_len {
        let r = r_parts.get(i).copied().unwrap_or(0);
        let c = c_parts.get(i).copied().unwrap_or(0);
        if r > c {
            return true;
        } else if r < c {
            return false;
        }
    }
    false
}

/// Client configuration for TLS. Reuses the project's standard pattern with WebPKI roots
/// and HTTP/1.1 ALPN protocol.
pub(crate) fn tls_config() -> Arc<ClientConfig> {
    static CFG: OnceLock<Arc<ClientConfig>> = OnceLock::new();
    CFG.get_or_init(|| {
        let roots = rustls::RootCertStore {
            roots: webpki_roots::TLS_SERVER_ROOTS.to_vec(),
        };
        let mut cfg = ClientConfig::builder()
            .with_root_certificates(roots)
            .with_no_client_auth();
        cfg.alpn_protocols = vec![b"http/1.1".to_vec()];
        Arc::new(cfg)
    })
    .clone()
}

/// Connects a TCP stream to `host:port` with a connection timeout.
fn connect_tcp(host: &str, port: u16) -> Result<TcpStream, String> {
    let addrs: Vec<_> = (host, port)
        .to_socket_addrs()
        .map_err(|e| format!("DNS resolution failed for {}: {}", host, e))?
        .collect();

    let mut last_err = None;
    for addr in addrs {
        match TcpStream::connect_timeout(&addr, CONNECT_TIMEOUT) {
            Ok(sock) => {
                sock.set_read_timeout(Some(IO_TIMEOUT)).ok();
                sock.set_write_timeout(Some(IO_TIMEOUT)).ok();
                return Ok(sock);
            }
            Err(e) => last_err = Some(e),
        }
    }
    Err(format!(
        "could not connect to {}:{}: {}",
        host,
        port,
        last_err.map_or_else(|| "no address resolved".to_string(), |e| e.to_string())
    ))
}

/// Decodes HTTP chunked transfer encoding if present in response.
fn decode_chunked(raw: &[u8]) -> Result<Vec<u8>, String> {
    let mut out = Vec::new();
    let mut cursor = 0;
    while cursor < raw.len() {
        let rem = &raw[cursor..];
        let Some(pos) = rem.windows(2).position(|w| w == b"\r\n") else {
            break;
        };
        let line = std::str::from_utf8(&rem[..pos])
            .map_err(|e| format!("invalid chunk size encoding: {}", e))?
            .trim();
        let chunk_size = usize::from_str_radix(line.split(';').next().unwrap_or("").trim(), 16)
            .map_err(|e| format!("invalid chunk size hex '{}': {}", line, e))?;
        if chunk_size == 0 {
            break;
        }
        let chunk_start = cursor + pos + 2;
        // Checked: the size comes off the wire, and `chunk_start + chunk_size`
        // on a hostile or corrupt value overflows. `panic = "abort"` makes an
        // overflow panic a dead window rather than a caught error.
        let Some(chunk_end) = chunk_start.checked_add(chunk_size) else {
            return Err("chunk size out of range".to_string());
        };
        if chunk_end > raw.len() {
            return Err("truncated chunk data in HTTP response".to_string());
        }
        out.extend_from_slice(&raw[chunk_start..chunk_end]);
        cursor = chunk_end + 2; // skip trailing \r\n
    }
    Ok(out)
}

/// One HTTPS GET, the whole response read: status code, headers (lower-cased
/// names), body with chunked encoding undone. `limit` caps the body.
struct Response {
    status: u16,
    headers: Vec<(String, String)>,
    body: Vec<u8>,
}

impl Response {
    fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(n, _)| n == name)
            .map(|(_, v)| v.as_str())
    }
}

fn get(host: &str, path: &str, accept: &str, limit: usize) -> Result<Response, String> {
    exchange(connect_tcp(host, 443)?, host, path, accept, limit)
}

/// One HTTPS GET to `host` over exactly `addr`, never another address of the
/// name: the route check asks "where does *this family* leave", and a fallback
/// to the other family would answer a different question. Returns the status
/// and the body as text.
pub(crate) fn get_text_at(
    addr: std::net::SocketAddr,
    host: &str,
    path: &str,
    timeout: Duration,
    limit: usize,
) -> Result<(u16, String), String> {
    let sock = TcpStream::connect_timeout(&addr, timeout).map_err(|e| e.to_string())?;
    sock.set_read_timeout(Some(timeout)).ok();
    sock.set_write_timeout(Some(timeout)).ok();
    let resp = exchange(sock, host, path, "text/plain", limit)?;
    Ok((resp.status, String::from_utf8_lossy(&resp.body).into_owned()))
}

fn exchange(
    mut sock: TcpStream,
    host: &str,
    path: &str,
    accept: &str,
    limit: usize,
) -> Result<Response, String> {
    let server_name = ServerName::try_from(host.to_string())
        .map_err(|e| format!("invalid TLS server name {}: {}", host, e))?;
    let mut conn = ClientConnection::new(tls_config(), server_name)
        .map_err(|e| format!("failed to initialize TLS client connection: {}", e))?;
    let mut stream = rustls::Stream::new(&mut conn, &mut sock);

    let req = format!(
        "GET {} HTTP/1.1\r\n\
         Host: {}\r\n\
         User-Agent: ag_unlocker/{}\r\n\
         Accept: {}\r\n\
         Connection: close\r\n\r\n",
        path,
        host,
        current_version(),
        accept
    );

    stream
        .write_all(req.as_bytes())
        .map_err(|e| format!("failed to write HTTP request: {}", e))?;
    stream
        .flush()
        .map_err(|e| format!("failed to flush request: {}", e))?;

    let mut response_buf = Vec::new();
    let mut chunk = [0u8; 16 * 1024];
    loop {
        match stream.read(&mut chunk) {
            Ok(0) => break,
            Ok(n) => {
                response_buf.extend_from_slice(&chunk[..n]);
                if response_buf.len() > limit {
                    return Err(format!("response body exceeded limit ({} bytes)", limit));
                }
            }
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(e) if e.kind() == io::ErrorKind::UnexpectedEof => {
                // Connection closed without TLS close_notify alert
                break;
            }
            Err(e) => return Err(format!("error reading HTTPS response: {}", e)),
        }
    }

    if response_buf.is_empty() {
        return Err(format!("empty response received from {host}"));
    }

    let header_delim = response_buf
        .windows(4)
        .position(|w| w == b"\r\n\r\n")
        .ok_or_else(|| "missing header delimiter in HTTP response".to_string())?;

    let header_str = String::from_utf8_lossy(&response_buf[..header_delim]).to_string();
    let body_raw = &response_buf[header_delim + 4..];

    let mut lines = header_str.lines();
    let status_line = lines.next().unwrap_or("");
    let status = status_line
        .split_whitespace()
        .nth(1)
        .and_then(|c| c.parse::<u16>().ok())
        .ok_or_else(|| format!("bad HTTP status line: {status_line}"))?;
    let headers: Vec<(String, String)> = lines
        .filter_map(|l| l.split_once(':'))
        .map(|(n, v)| (n.trim().to_ascii_lowercase(), v.trim().to_string()))
        .collect();

    let is_chunked = headers
        .iter()
        .any(|(n, v)| n == "transfer-encoding" && v.to_ascii_lowercase().contains("chunked"));
    let body = if is_chunked {
        decode_chunked(body_raw)?
    } else {
        body_raw.to_vec()
    };
    Ok(Response {
        status,
        headers,
        body,
    })
}

/// Synchronously fetches the latest release from the GitHub API over HTTPS.
pub fn fetch_latest_release() -> Result<ReleaseInfo, String> {
    let resp = get(API_HOST, &api_path(), "application/vnd.github.v3+json", MAX_BODY)?;
    if resp.status != 200 {
        return Err(format!("GitHub API returned non-200 status: {}", resp.status));
    }
    serde_json::from_slice(&resp.body)
        .map_err(|e| format!("failed to deserialize release JSON: {}", e))
}

// ---------------------------------------------------------------------------
// Installing an update in one click
// ---------------------------------------------------------------------------

/// The largest file the window will download: the exe is ~10 MB, the DMG
/// about as much. Far above either, far below anything that could hurt.
const MAX_DOWNLOAD: usize = 200 * 1024 * 1024;

/// The file of `release` for this platform, by the release naming scheme
/// (`AG_Unlocker_<version>.exe` / `.dmg`). `None` where there is no such file
/// - Linux, or an older release named another way - and the window then
/// opens the release page as before.
pub fn platform_asset(release: &ReleaseInfo) -> Option<&ReleaseAsset> {
    let name = asset_name_for(release.display_version())?;
    release.assets.iter().find(|a| a.name == name)
}

fn asset_name_for(version: &str) -> Option<String> {
    if cfg!(windows) {
        Some(format!("AG_Unlocker_{version}.exe"))
    } else if cfg!(target_os = "macos") {
        Some(format!("AG_Unlocker_{version}.dmg"))
    } else {
        None
    }
}

/// Only GitHub serves a release file: its own host, and the storage host it
/// redirects to. A redirect anywhere else is refused.
fn allowed_download_host(host: &str) -> bool {
    host == "github.com" || host.ends_with(".githubusercontent.com")
}

fn split_https(url: &str) -> Result<(String, String), String> {
    let rest = url
        .strip_prefix("https://")
        .ok_or_else(|| format!("не HTTPS: {url}"))?;
    let (host, path) = match rest.find('/') {
        Some(i) => (&rest[..i], &rest[i..]),
        None => (rest, "/"),
    };
    if host.is_empty() || host.contains(['@', ':']) {
        return Err(format!("неожиданный адрес: {url}"));
    }
    Ok((host.to_ascii_lowercase(), path.to_string()))
}

/// The `sha256:<hex>` GitHub publishes for the asset, as lower-case hex.
fn expected_sha256(asset: &ReleaseAsset) -> Option<String> {
    let hex = asset.digest.as_deref()?.strip_prefix("sha256:")?;
    (hex.len() == 64 && hex.chars().all(|c| c.is_ascii_hexdigit())).then(|| hex.to_ascii_lowercase())
}

fn sha256_hex(bytes: &[u8]) -> String {
    use sha2::{Digest, Sha256};
    hex::encode(Sha256::digest(bytes))
}

/// Downloads `asset` into `dir` and checks it against the SHA-256 GitHub
/// published for it. Without a published digest nothing is downloaded: the
/// file is going to be opened or run, and HTTPS alone says only where it came
/// from, not that it is the file that was released.
pub fn download(asset: &ReleaseAsset, dir: &std::path::Path) -> Result<PathBuf, String> {
    let expected = expected_sha256(asset)
        .ok_or_else(|| "у файла релиза нет контрольной суммы".to_string())?;
    let mut url = asset.browser_download_url.clone();
    let mut body = None;
    for _ in 0..5 {
        let (host, path) = split_https(&url)?;
        if !allowed_download_host(&host) {
            return Err(format!("загрузка с {host} не разрешена"));
        }
        let resp = get(&host, &path, "application/octet-stream", MAX_DOWNLOAD)?;
        match resp.status {
            200 => {
                body = Some(resp.body);
                break;
            }
            301 | 302 | 303 | 307 | 308 => {
                url = resp
                    .header("location")
                    .ok_or("переадресация без адреса")?
                    .to_string();
            }
            code => return Err(format!("GitHub ответил {code}")),
        }
    }
    let body = body.ok_or("слишком много переадресаций")?;
    if sha256_hex(&body) != expected {
        return Err("контрольная сумма не совпала, файл не сохранён".to_string());
    }
    // A plain file name from our own release, but checked anyway: it becomes
    // a path.
    if asset.name.contains(['/', '\\']) || asset.name.starts_with('.') {
        return Err(format!("неожиданное имя файла: {}", asset.name));
    }
    std::fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    let dest = dir.join(&asset.name);
    let mut tmp = dest.as_os_str().to_os_string();
    tmp.push(".part");
    let tmp = PathBuf::from(tmp);
    fs::write(&tmp, &body).map_err(|e| format!("{}: {e}", tmp.display()))?;
    fs::rename(&tmp, &dest).map_err(|e| {
        fs::remove_file(&tmp).ok();
        format!("{}: {e}", dest.display())
    })?;
    Ok(dest)
}

/// Where a downloaded update goes: the user's Downloads folder.
pub fn downloads_dir() -> PathBuf {
    let home = std::env::var_os("USERPROFILE")
        .filter(|_| cfg!(windows))
        .or_else(|| std::env::var_os("HOME"))
        .map(PathBuf::from)
        .unwrap_or_else(std::env::temp_dir);
    home.join("Downloads")
}

/// Opens the downloaded update the way it installs: the DMG is mounted and
/// shown in Finder (drag to Applications), the exe is started - and, being a
/// newer copy of this window, closes this one (`instances`).
pub fn open_downloaded(path: &std::path::Path) -> Result<(), String> {
    #[cfg(target_os = "macos")]
    {
        let status = std::process::Command::new("/usr/bin/open")
            .arg(path)
            .status()
            .map_err(|e| e.to_string())?;
        if !status.success() {
            return Err(format!("open вернул {status}"));
        }
    }
    #[cfg(windows)]
    {
        std::process::Command::new(path)
            .spawn()
            .map_err(|e| e.to_string())?;
    }
    #[cfg(all(not(windows), not(target_os = "macos")))]
    {
        let _ = path;
        return Err("на этой системе обновление устанавливается вручную".into());
    }
    #[allow(unreachable_code)]
    Ok(())
}

/// Checks for updates respecting `CHECK_INTERVAL` (8 hours).
/// If `force` is false, it uses the cached result if available and fresh.
/// If an update is available, returns `Ok(Some(release))`.
pub fn check_update_cached(force: bool) -> Result<Option<ReleaseInfo>, String> {
    let now_unix = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);

    let path = cache_path();
    if !force {
        if let Ok(data) = fs::read_to_string(&path) {
            if let Ok(cached) = serde_json::from_str::<CachedCheck>(&data) {
                if now_unix >= cached.checked_at_unix
                    && Duration::from_secs(now_unix - cached.checked_at_unix) < CHECK_INTERVAL
                {
                    return if cached.release.is_newer_than_current() {
                        Ok(Some(cached.release))
                    } else {
                        Ok(None)
                    };
                }
            }
        }
    }

    let release = fetch_latest_release()?;
    let cache_entry = CachedCheck {
        checked_at_unix: now_unix,
        release: release.clone(),
    };
    if let Ok(serialized) = serde_json::to_string(&cache_entry) {
        fs::write(&path, serialized).ok();
    }

    if release.is_newer_than_current() {
        Ok(Some(release))
    } else {
        Ok(None)
    }
}

/// Watches for a newer release for as long as the receiver lives.
///
/// Checks at startup and every `CHECK_INTERVAL` while the window stays open.
/// Only the first check can use the on-disk cache.
pub fn spawn_watch(tx: std::sync::mpsc::Sender<ReleaseInfo>, wake: Box<dyn Fn() + Send>) {
    std::thread::Builder::new()
        .name("update-watch".to_string())
        .spawn(move || {
            let mut first = true;
            loop {
                match check_update_cached(!first) {
                    Ok(Some(rel)) => {
                        // A closed receiver means the window is gone; so is the
                        // reason to keep checking.
                        if tx.send(rel).is_err() {
                            return;
                        }
                        // egui sleeps until something asks it to repaint, so a
                        // banner that only lands in a channel stays invisible
                        // until the user happens to move the mouse.
                        wake();
                    }
                    Ok(None) => {}
                    Err(_e) => {
                        // Background check: a failure is not the user's problem,
                        // and there is no UI surface that could act on it.
                        #[cfg(debug_assertions)]
                        eprintln!("update check failed: {}", _e);
                    }
                }
                first = false;
                std::thread::sleep(CHECK_INTERVAL);
            }
        })
        .ok();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_release_links_name_one_repository() {
        assert_eq!(RELEASES_REPO.matches('/').count(), 1, "{RELEASES_REPO}");
        assert_eq!(
            releases_latest_url(),
            format!("https://github.com/{RELEASES_REPO}/releases/latest")
        );
        assert_eq!(api_path(), format!("/repos/{RELEASES_REPO}/releases/latest"));
        // The repository's slash must not turn the cache name into a subdirectory.
        assert_eq!(cache_path().parent(), Some(std::env::temp_dir().as_path()));
    }

    #[test]
    fn test_current_version_not_empty() {
        assert!(!current_version().is_empty());
    }

    #[test]
    fn test_version_comparison() {
        assert!(is_newer_version("2.11.0_1", "2.11.0"));
        assert!(is_newer_version("v2.11.0_4", "2.11.0_1"));
        assert!(is_newer_version("2.12.0", "2.11.0_5"));
        assert!(is_newer_version("v3.0.0", "2.11.0"));
        assert!(!is_newer_version("2.11.0", "2.11.0"));
        assert!(!is_newer_version("v2.11.0", "2.11.0"));
        assert!(!is_newer_version("2.11.0_1", "2.11.0_4"));
        assert!(!is_newer_version("2.10.0", "2.11.0"));
    }

    fn release(tag: &str, published_at: Option<&str>) -> ReleaseInfo {
        ReleaseInfo {
            tag_name: tag.to_string(),
            html_url: String::new(),
            name: None,
            body: None,
            published_at: published_at.map(str::to_string),
            prerelease: false,
            draft: false,
            assets: Vec::new(),
        }
    }

    #[test]
    fn the_fork_version_is_the_package_version() {
        assert_eq!(current_version(), env!("CARGO_PKG_VERSION"));
        assert_eq!(app_title(), format!("Antigravity Unlocker {}", env!("CARGO_PKG_VERSION")));
    }

    #[test]
    fn a_fix_of_the_fork_is_an_update_for_1_0_0() {
        assert!(is_newer_version("v1.0.1", "1.0.0"));
        assert!(is_newer_version("v1.1.0", "1.0.0"));
        assert!(!is_newer_version("v1.0.0", "1.0.0"));
        assert!(is_update_for(&release("v1.0.1", Some("2026-12-02T10:00:00Z")), "1.0.0"));
        assert!(is_update_for(&release("v1.0.1", None), "1.0.0"));
        assert!(!is_update_for(&release("v1.0.0", Some("2026-12-01T10:00:00Z")), "1.0.0"));
    }

    #[test]
    fn the_old_numbering_is_never_an_update_for_the_new_one() {
        // Numerically above 1.0.0, published before the switch.
        for (tag, at) in [
            ("v2.35.2", "2026-11-27T15:02:59Z"),
            ("v2.35.1_1", "2026-11-25T19:21:49Z"),
            ("v2.35.1", "2026-11-25T18:27:25Z"),
        ] {
            assert!(is_newer_version(tag, "1.0.0"), "{tag}");
            assert!(!is_update_for(&release(tag, Some(at)), "1.0.0"), "{tag}");
        }
        // The fork's own 2.x, one day, is an update again.
        assert!(is_update_for(&release("v2.0.0", Some("2028-01-01T00:00:00Z")), "1.9.3"));
    }

    #[test]
    fn a_draft_is_not_offered() {
        let mut rel = release("v1.0.1", Some("2026-12-02T10:00:00Z"));
        rel.draft = true;
        assert!(!is_update_for(&rel, "1.0.0"));
    }

    /// Why the release notes of 1.0.0 tell 2.35.x users to download it by
    /// hand: the check built into 2.35.2 compares numbers only.
    #[test]
    fn the_check_in_2_35_2_reads_1_0_0_as_older() {
        assert!(!is_newer_version("v1.0.0", "2.35.2"));
    }

    #[test]
    fn test_release_json_deserialization() {
        let sample = r#"{
            "tag_name": "v2.11.0_4",
            "html_url": "https://github.com/confeden/Antigravity/releases/tag/v2.11.0_4",
            "name": "Релиз v2.11.0_4",
            "draft": false,
            "prerelease": false,
            "published_at": "2026-09-02T19:02:18Z",
            "body": "Release notes",
            "assets": [
                {
                    "name": "AG_2.11.0_4.exe",
                    "browser_download_url": "https://example.com/AG.exe",
                    "size": 12345,
                    "digest": "sha256:00"
                }
            ]
        }"#;

        let rel: ReleaseInfo = serde_json::from_str(sample).expect("valid json");
        assert_eq!(rel.tag_name, "v2.11.0_4");
        assert_eq!(rel.display_version(), "2.11.0_4");
        assert_eq!(rel.assets.len(), 1);
        assert_eq!(rel.assets[0].name, "AG_2.11.0_4.exe");
    }

    #[test]
    fn the_update_file_is_picked_by_the_release_naming_scheme() {
        let mut rel = release("v1.0.1", Some("2026-12-02T10:00:00Z"));
        let asset = |name: &str| ReleaseAsset {
            name: name.into(),
            browser_download_url: format!("https://github.com/o/r/releases/download/v1.0.1/{name}"),
            size: 1,
            digest: None,
        };
        rel.assets = ["AG_Unlocker_1.0.1.exe", "AG_Unlocker_1.0.1.dmg", "AG_Unlocker_1.0.1_macOS.zip"]
            .iter()
            .map(|n| asset(n))
            .collect();
        let picked = platform_asset(&rel).map(|a| a.name.as_str());
        if cfg!(windows) {
            assert_eq!(picked, Some("AG_Unlocker_1.0.1.exe"));
        } else if cfg!(target_os = "macos") {
            assert_eq!(picked, Some("AG_Unlocker_1.0.1.dmg"));
        } else {
            assert_eq!(picked, None);
        }
        // A release named the old way offers no file; the page opens instead.
        rel.assets = vec![asset("Psychotic_AG_Fork.dmg"), asset("AG_1.0.0.exe")];
        assert!(platform_asset(&rel).is_none());
    }

    #[test]
    fn a_download_goes_only_to_github_and_needs_a_digest() {
        assert!(allowed_download_host("github.com"));
        assert!(allowed_download_host("release-assets.githubusercontent.com"));
        assert!(allowed_download_host("objects.githubusercontent.com"));
        assert!(!allowed_download_host("githubusercontent.com.evil.example"));
        assert!(!allowed_download_host("example.com"));
        assert_eq!(
            split_https("https://github.com/o/r/releases/download/v1/a.dmg").unwrap(),
            ("github.com".to_string(), "/o/r/releases/download/v1/a.dmg".to_string())
        );
        assert!(split_https("http://github.com/x").is_err());
        assert!(split_https("https://user@github.com/x").is_err());

        let mut a = ReleaseAsset {
            name: "AG_Unlocker_1.0.1.dmg".into(),
            browser_download_url: "https://github.com/x".into(),
            size: 0,
            digest: None,
        };
        assert_eq!(expected_sha256(&a), None);
        let dir = std::env::temp_dir().join(format!("ag_dl_{}", std::process::id()));
        assert!(download(&a, &dir).unwrap_err().contains("контрольной суммы"));
        a.digest = Some(format!("sha256:{}", "AB".repeat(32)));
        assert_eq!(expected_sha256(&a), Some("ab".repeat(32)));
        assert_eq!(
            sha256_hex(b"abc"),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
        assert!(!dir.exists());
    }

    /// Downloads the published v1.0.0 exe and checks it against its digest.
    ///
    ///     cargo test downloads_a_real_release_file -- --ignored
    #[test]
    #[ignore = "downloads a release file from GitHub; requires internet access"]
    fn downloads_a_real_release_file() {
        let rel = fetch_latest_release().expect("latest release");
        let asset = rel.assets.iter().find(|a| a.name.ends_with(".exe")).expect("an exe");
        let dir = std::env::temp_dir().join(format!("ag_dl_live_{}", std::process::id()));
        let path = download(asset, &dir).expect("downloaded");
        assert_eq!(std::fs::metadata(&path).unwrap().len(), asset.size);
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn test_decode_chunked() {
        let chunked = b"5\r\nhello\r\n6\r\n world\r\n0\r\n\r\n";
        let decoded = decode_chunked(chunked).expect("chunked decode");
        assert_eq!(decoded, b"hello world");
    }

    #[test]
    fn test_tls_config_init() {
        let cfg = tls_config();
        assert_eq!(cfg.alpn_protocols, vec![b"http/1.1".to_vec()]);
    }

    #[test]
    #[ignore = "performs real HTTPS request to api.github.com; requires internet access"]
    fn test_live_fetch_latest_release() {
        let rel = fetch_latest_release().expect("live fetch succeeded");
        assert!(!rel.tag_name.is_empty());
        assert!(rel.html_url.contains("github.com"));
    }
}
