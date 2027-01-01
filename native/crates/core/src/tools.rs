//! Downloads the two helper executables used for YouTube music: the official `yt-dlp.exe` and
//! the QuickJS-NG `qjs.exe`, each verified against the SHA-256 digest GitHub publishes for the
//! release asset. Nothing is bundled, nothing is installed system-wide, and nothing is
//! downloaded until the user presses "Get yt-dlp".

use std::ffi::c_void;
use std::fs::{self, File};
use std::io::{BufWriter, Write};
use std::path::{Path, PathBuf};

use serde_json::Value;
use sha2::{Digest, Sha256};

use crate::CancelFlag;

pub const YTDLP_REPO: &str = "yt-dlp/yt-dlp";
pub const QUICKJS_REPO: &str = "quickjs-ng/quickjs";
pub const YTDLP_ASSET: &str = "yt-dlp.exe";
pub const QUICKJS_ASSET: &str = "qjs-windows-x86_64.exe";
pub const LOCAL_YTDLP_NAME: &str = "yt-dlp.exe";
pub const LOCAL_QUICKJS_NAME: &str = "qjs.exe";
/// Official yt-dlp.exe ships with its EJS runtime support, so no extra files are needed.
pub const MIN_QUICKJS_VERSION: (u64, u64, u64) = (0, 12, 0);
const MAX_RELEASE_JSON_BYTES: usize = 1024 * 1024;
const MAX_TOOL_BYTES: u64 = 200 * 1024 * 1024;

#[derive(Clone, Debug, PartialEq)]
pub struct ToolError {
    pub message: String,
    pub details: String,
    pub cancelled: bool,
}

impl ToolError {
    fn new(message: impl Into<String>, details: impl Into<String>) -> Self {
        Self {
            message: message.into(),
            details: details.into(),
            cancelled: false,
        }
    }

    fn cancelled() -> Self {
        Self {
            message: "Cancelled".to_string(),
            details: String::new(),
            cancelled: true,
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct ToolProgress {
    pub stage: &'static str,
    /// 0..=100 across the whole action (both downloads); `None` while no percent is measured.
    pub percent: Option<f64>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct ToolRelease {
    pub version: String,
    pub asset_name: String,
    pub url: String,
    pub sha256: String,
    pub size: u64,
}

#[derive(Clone, Debug, PartialEq)]
pub struct InstalledTools {
    pub ytdlp: PathBuf,
    pub qjs: PathBuf,
    pub ytdlp_version: String,
    pub qjs_version: String,
}

/// Where the two releases are read from. Tests point these at a local HTTP server.
#[derive(Clone, Debug, PartialEq)]
pub struct ToolSources {
    pub ytdlp_release: String,
    pub quickjs_release: String,
}

impl Default for ToolSources {
    fn default() -> Self {
        Self {
            ytdlp_release: format!("https://api.github.com/repos/{YTDLP_REPO}/releases/latest"),
            quickjs_release: format!("https://api.github.com/repos/{QUICKJS_REPO}/releases/latest"),
        }
    }
}

pub fn parse_version(text: &str) -> Option<(u64, u64, u64)> {
    let normalized = text.trim().trim_start_matches(['v', 'V']);
    let core = normalized.split(['-', '+']).next()?;
    let parts: Vec<&str> = core.split('.').collect();
    if parts.len() < 2 || parts.len() > 3 {
        return None;
    }
    let major = parts[0].parse().ok()?;
    let minor = parts[1].parse().ok()?;
    let patch = if parts.len() == 3 {
        parts[2].parse().ok()?
    } else {
        0
    };
    Some((major, minor, patch))
}

pub fn version_at_least(version: &str, minimum: (u64, u64, u64)) -> bool {
    parse_version(version).is_some_and(|parsed| parsed >= minimum)
}

/// Release assets must come over https. Loopback http is allowed only so tests can use a local
/// HTTP server.
fn is_acceptable_download_url(url: &str) -> bool {
    url.starts_with("https://")
        || url.starts_with("http://127.0.0.1:")
        || url.starts_with("http://localhost:")
}

/// Reads the asset digest GitHub publishes as `sha256:<hex>`. No digest means no download.
pub fn parse_sha256_digest(digest: &str) -> Option<String> {
    let hex = digest.trim().strip_prefix("sha256:")?;
    if hex.len() != 64 || !hex.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return None;
    }
    Some(hex.to_ascii_lowercase())
}

/// Picks `asset_name` from a GitHub `releases/latest` JSON body. The asset must carry a
/// `sha256:` digest and a size; a release without one is an error, never a silent skip.
pub fn parse_release_asset(json: &str, asset_name: &str) -> Result<ToolRelease, String> {
    let value: Value =
        serde_json::from_str(json).map_err(|error| format!("Invalid release JSON: {error}"))?;
    let version = value
        .get("tag_name")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|tag| !tag.is_empty())
        .ok_or("The release has no version tag.")?
        .trim_start_matches(['v', 'V'])
        .to_string();
    if value.get("draft").and_then(Value::as_bool) == Some(true) {
        return Err("The latest release is a draft.".to_string());
    }
    if value.get("prerelease").and_then(Value::as_bool) == Some(true) {
        return Err("The latest release is a prerelease.".to_string());
    }
    let assets = value
        .get("assets")
        .and_then(Value::as_array)
        .ok_or("The release has no assets.")?;
    let asset = assets
        .iter()
        .find(|asset| asset.get("name").and_then(Value::as_str) == Some(asset_name))
        .ok_or_else(|| format!("The release does not include {asset_name}."))?;
    let url = asset
        .get("browser_download_url")
        .and_then(Value::as_str)
        .filter(|url| is_acceptable_download_url(url))
        .ok_or_else(|| format!("{asset_name} has no https download URL."))?
        .to_string();
    let digest = asset.get("digest").and_then(Value::as_str).ok_or_else(|| {
        format!("GitHub published no SHA-256 digest for {asset_name}; refusing to download it.")
    })?;
    let sha256 = parse_sha256_digest(digest).ok_or_else(|| {
        format!(
            "GitHub published no usable SHA-256 digest for {asset_name}; refusing to download it."
        )
    })?;
    let size = asset.get("size").and_then(Value::as_u64).unwrap_or(0);
    if size > MAX_TOOL_BYTES {
        return Err(format!("{asset_name} is larger than expected."));
    }
    Ok(ToolRelease {
        version,
        asset_name: asset_name.to_string(),
        url,
        sha256,
        size,
    })
}

/// Downloads both tools and publishes them in `local_dir` only after both are verified.
pub fn install_tools(
    local_dir: &Path,
    cancel: &CancelFlag,
    on_progress: &mut dyn FnMut(ToolProgress),
) -> Result<InstalledTools, ToolError> {
    install_tools_from(&ToolSources::default(), local_dir, cancel, on_progress)
}

/// Same as `install_tools` with explicit release URLs.
pub fn install_tools_from(
    sources: &ToolSources,
    local_dir: &Path,
    cancel: &CancelFlag,
    on_progress: &mut dyn FnMut(ToolProgress),
) -> Result<InstalledTools, ToolError> {
    // `None` shows a moving bar without a number (release checks and the final file moves).
    let mut stage = |stage: &'static str, percent: Option<f64>| {
        on_progress(ToolProgress {
            stage,
            percent: percent.map(|value| value.clamp(0.0, 100.0)),
        });
    };
    stage("Checking releases", None);
    if cancel.is_cancelled() {
        return Err(ToolError::cancelled());
    }

    let ytdlp_json =
        http_get_string(&sources.ytdlp_release, MAX_RELEASE_JSON_BYTES).map_err(|error| {
            ToolError::new("Couldn't reach GitHub.", format!("yt-dlp release: {error}"))
        })?;
    if cancel.is_cancelled() {
        return Err(ToolError::cancelled());
    }
    let ytdlp = parse_release_asset(&ytdlp_json, YTDLP_ASSET)
        .map_err(|error| ToolError::new("Couldn't find the yt-dlp download.", error))?;

    let quickjs_json =
        http_get_string(&sources.quickjs_release, MAX_RELEASE_JSON_BYTES).map_err(|error| {
            ToolError::new(
                "Couldn't reach GitHub.",
                format!("QuickJS release: {error}"),
            )
        })?;
    if cancel.is_cancelled() {
        return Err(ToolError::cancelled());
    }
    let quickjs = parse_release_asset(&quickjs_json, QUICKJS_ASSET)
        .map_err(|error| ToolError::new("Couldn't find the QuickJS download.", error))?;
    if !version_at_least(&quickjs.version, MIN_QUICKJS_VERSION) {
        return Err(ToolError::new(
            "QuickJS is too old for yt-dlp.",
            format!(
                "The latest QuickJS-NG release is {}; yt-dlp needs {}.{} or newer.",
                quickjs.version, MIN_QUICKJS_VERSION.0, MIN_QUICKJS_VERSION.1
            ),
        ));
    }

    fs::create_dir_all(local_dir).map_err(|error| {
        ToolError::new(
            "Couldn't save yt-dlp.",
            format!("{}: {error}", local_dir.display()),
        )
    })?;
    let ytdlp_final = local_dir.join(LOCAL_YTDLP_NAME);
    let qjs_final = local_dir.join(LOCAL_QUICKJS_NAME);
    let ytdlp_part = local_dir.join(format!("{LOCAL_YTDLP_NAME}.part"));
    let qjs_part = local_dir.join(format!("{LOCAL_QUICKJS_NAME}.part"));
    let _ = fs::remove_file(&ytdlp_part);
    let _ = fs::remove_file(&qjs_part);

    let result = (|| -> Result<(), ToolError> {
        stage("Downloading yt-dlp", Some(1.0));
        download_verified(
            &ytdlp.url,
            &ytdlp_part,
            &ytdlp.sha256,
            ytdlp.size,
            cancel,
            &mut |fraction| stage("Downloading yt-dlp", Some(1.0 + fraction * 44.0)),
        )
        .map_err(|error| classify_download_error("yt-dlp", error))?;
        if cancel.is_cancelled() {
            return Err(ToolError::cancelled());
        }
        stage("Downloading QuickJS", Some(46.0));
        download_verified(
            &quickjs.url,
            &qjs_part,
            &quickjs.sha256,
            quickjs.size,
            cancel,
            &mut |fraction| stage("Downloading QuickJS", Some(46.0 + fraction * 44.0)),
        )
        .map_err(|error| classify_download_error("QuickJS", error))?;
        if cancel.is_cancelled() {
            return Err(ToolError::cancelled());
        }
        stage("Finishing", None);
        fs::rename(&ytdlp_part, &ytdlp_final).map_err(|error| {
            ToolError::new(
                "Couldn't save yt-dlp.",
                format!("Close any running download and try again: {error}"),
            )
        })?;
        if let Err(error) = fs::rename(&qjs_part, &qjs_final) {
            let _ = fs::remove_file(&ytdlp_part);
            return Err(ToolError::new(
                "Couldn't save QuickJS.",
                format!("Close any running download and try again: {error}"),
            ));
        }
        Ok(())
    })();
    if result.is_err() {
        let _ = fs::remove_file(&ytdlp_part);
        let _ = fs::remove_file(&qjs_part);
    }
    result?;
    stage("Ready", Some(100.0));
    Ok(InstalledTools {
        ytdlp: ytdlp_final,
        qjs: qjs_final,
        ytdlp_version: ytdlp.version,
        qjs_version: quickjs.version,
    })
}

fn classify_download_error(tool: &str, details: String) -> ToolError {
    if details == "Cancelled" {
        ToolError::cancelled()
    } else {
        ToolError::new(format!("Couldn't download {tool}."), details)
    }
}

/// Streams `url` to `part`, checking size and SHA-256 before returning.
fn download_verified(
    url: &str,
    part: &Path,
    expected_sha256: &str,
    expected_size: u64,
    cancel: &CancelFlag,
    on_fraction: &mut dyn FnMut(f64),
) -> Result<(), String> {
    let parsed = ParsedUrl::parse(url).ok_or("Invalid download URL")?;
    if !parsed.secure && !parsed.is_local() {
        return Err("Downloads must use https.".to_string());
    }
    let response = Handles::new(open_request(&parsed, "application/octet-stream", true)?);
    let file = File::create(part).map_err(|error| error.to_string())?;
    let mut writer = BufWriter::new(file);
    let mut hasher = Sha256::new();
    let mut downloaded: u64 = 0;
    let mut last_percent = u32::MAX;
    let mut buffer = [0u8; 64 * 1024];
    loop {
        if cancel.is_cancelled() {
            return Err("Cancelled".to_string());
        }
        let read = read_chunk(response.request.0, &mut buffer)?;
        if read == 0 {
            break;
        }
        downloaded += read as u64;
        if downloaded > MAX_TOOL_BYTES {
            return Err("Download is larger than expected.".to_string());
        }
        writer
            .write_all(&buffer[..read])
            .map_err(|error| error.to_string())?;
        hasher.update(&buffer[..read]);
        if expected_size > 0 {
            let percent = (downloaded.saturating_mul(100) / expected_size.max(1)).min(100) as u32;
            if percent != last_percent {
                last_percent = percent;
                on_fraction(f64::from(percent) / 100.0);
            }
        }
    }
    writer.flush().map_err(|error| error.to_string())?;
    drop(writer);
    if expected_size > 0 && downloaded != expected_size {
        return Err(format!(
            "Download incomplete ({downloaded} of {expected_size} bytes)."
        ));
    }
    let digest = format!("{:x}", hasher.finalize());
    if !digest.eq_ignore_ascii_case(expected_sha256) {
        return Err(format!(
            "The download did not match its published SHA-256 (got {digest})."
        ));
    }
    on_fraction(1.0);
    Ok(())
}

// ---------------------------------------------------------------------------
// WinHTTP helpers (same WinHTTP-only approach as BornCompress)
// ---------------------------------------------------------------------------

struct ParsedUrl {
    secure: bool,
    host: String,
    port: u16,
    path: String,
}

impl ParsedUrl {
    fn parse(url: &str) -> Option<Self> {
        let (secure, rest) = if let Some(rest) = url.strip_prefix("https://") {
            (true, rest)
        } else {
            let rest = url.strip_prefix("http://")?;
            (false, rest)
        };
        let (host_port, path) = match rest.find('/') {
            Some(index) => (&rest[..index], &rest[index..]),
            None => (rest, "/"),
        };
        let (host, port) = match host_port.rsplit_once(':') {
            Some((host, port)) if port.chars().all(|c| c.is_ascii_digit()) => {
                (host, port.parse::<u16>().ok()?)
            }
            _ => (host_port, if secure { 443 } else { 80 }),
        };
        if host.is_empty() {
            return None;
        }
        Some(Self {
            secure,
            host: host.to_string(),
            port,
            path: path.to_string(),
        })
    }

    fn is_local(&self) -> bool {
        self.host.eq_ignore_ascii_case("localhost") || self.host == "127.0.0.1"
    }
}

struct InternetHandle(*mut c_void);

impl Drop for InternetHandle {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe {
                WinHttpCloseHandle(self.0);
            }
        }
    }
}

struct Handles {
    // Fields drop in declaration order: request before connect before session.
    request: InternetHandle,
    _connect: InternetHandle,
    _session: InternetHandle,
}

impl Handles {
    fn new((session, connect, request): (InternetHandle, InternetHandle, InternetHandle)) -> Self {
        Self {
            request,
            _connect: connect,
            _session: session,
        }
    }
}

use windows_sys::Win32::Networking::WinHttp::{
    WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY, WINHTTP_ACCESS_TYPE_NO_PROXY, WINHTTP_FLAG_SECURE,
    WINHTTP_QUERY_FLAG_NUMBER, WINHTTP_QUERY_STATUS_CODE, WinHttpCloseHandle, WinHttpConnect,
    WinHttpOpen, WinHttpOpenRequest, WinHttpQueryHeaders, WinHttpReadData, WinHttpReceiveResponse,
    WinHttpSendRequest, WinHttpSetTimeouts, WinHttpSetOption, WINHTTP_OPTION_REDIRECT_POLICY,
    WINHTTP_OPTION_REDIRECT_POLICY_NEVER,
};

fn open_request(
    parsed: &ParsedUrl,
    accept: &str,
    redirects: bool,
) -> Result<(InternetHandle, InternetHandle, InternetHandle), String> {
    let (status, handles) = open_response(parsed, accept, redirects)?;
    if status != 200 {
        return Err(format!("HTTP {status}"));
    }
    Ok(handles)
}

fn open_response(
    parsed: &ParsedUrl,
    accept: &str,
    redirects: bool,
) -> Result<(u32, (InternetHandle, InternetHandle, InternetHandle)), String> {
    let agent = wide(&format!("BornCut/{}", env!("CARGO_PKG_VERSION")));
    let access_type = if parsed.is_local() {
        WINHTTP_ACCESS_TYPE_NO_PROXY
    } else {
        WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY
    };
    let session = InternetHandle(unsafe {
        WinHttpOpen(
            agent.as_ptr(),
            access_type,
            std::ptr::null(),
            std::ptr::null(),
            0,
        )
    });
    if session.0.is_null() {
        return Err("WinHttpOpen failed".to_string());
    }
    unsafe {
        WinHttpSetTimeouts(session.0, 10_000, 10_000, 10_000, 30_000);
    }
    let host = wide(&parsed.host);
    let connect =
        InternetHandle(unsafe { WinHttpConnect(session.0, host.as_ptr(), parsed.port, 0) });
    if connect.0.is_null() {
        return Err("WinHttpConnect failed".to_string());
    }
    let verb = wide("GET");
    let path = wide(&parsed.path);
    let flags = if parsed.secure {
        WINHTTP_FLAG_SECURE
    } else {
        0
    };
    let request = InternetHandle(unsafe {
        WinHttpOpenRequest(
            connect.0,
            verb.as_ptr(),
            path.as_ptr(),
            std::ptr::null(),
            std::ptr::null(),
            std::ptr::null(),
            flags,
        )
    });
    if request.0.is_null() {
        return Err("WinHttpOpenRequest failed".to_string());
    }
    if !redirects {
        let policy = WINHTTP_OPTION_REDIRECT_POLICY_NEVER;
        if unsafe { WinHttpSetOption(request.0, WINHTTP_OPTION_REDIRECT_POLICY, std::ptr::from_ref(&policy).cast(), size_of_val(&policy) as u32) } == 0 {
            return Err("Could not disable HTTP redirects".into());
        }
    }
    let headers = wide(&format!(
        "Accept: {accept}\r\nUser-Agent: BornCut/{}\r\n",
        env!("CARGO_PKG_VERSION")
    ));
    let sent = unsafe {
        WinHttpSendRequest(
            request.0,
            headers.as_ptr(),
            u32::MAX,
            std::ptr::null(),
            0,
            0,
            0,
        )
    };
    if sent == 0 {
        return Err("WinHttpSendRequest failed".to_string());
    }
    let received = unsafe { WinHttpReceiveResponse(request.0, std::ptr::null_mut()) };
    if received == 0 {
        return Err("WinHttpReceiveResponse failed".to_string());
    }
    let mut status: u32 = 0;
    let mut length = std::mem::size_of::<u32>() as u32;
    let ok = unsafe {
        WinHttpQueryHeaders(
            request.0,
            WINHTTP_QUERY_STATUS_CODE | WINHTTP_QUERY_FLAG_NUMBER,
            std::ptr::null(),
            (&mut status as *mut u32).cast(),
            &mut length,
            std::ptr::null_mut(),
        )
    };
    if ok == 0 {
        return Err("WinHttpQueryHeaders failed".to_string());
    }
    Ok((status, (session, connect, request)))
}

fn read_chunk(request: *mut c_void, buffer: &mut [u8]) -> Result<usize, String> {
    let mut read: u32 = 0;
    let ok = unsafe {
        WinHttpReadData(
            request,
            buffer.as_mut_ptr().cast(),
            buffer.len() as u32,
            &mut read,
        )
    };
    if ok == 0 {
        return Err("WinHttpReadData failed".to_string());
    }
    Ok(read as usize)
}

fn http_get_string(url: &str, max_bytes: usize) -> Result<String, String> {
    let parsed = ParsedUrl::parse(url).ok_or("Invalid URL")?;
    if !parsed.secure && !parsed.is_local() {
        return Err("Requests must use https.".to_string());
    }
    let response = Handles::new(open_request(&parsed, "application/vnd.github+json", true)?);
    let mut body = Vec::new();
    let mut buffer = [0u8; 16 * 1024];
    loop {
        let read = read_chunk(response.request.0, &mut buffer)?;
        if read == 0 {
            break;
        }
        body.extend_from_slice(&buffer[..read]);
        if body.len() > max_bytes {
            return Err("Response too large".to_string());
        }
    }
    String::from_utf8(body).map_err(|error| error.to_string())
}

/// Read a bounded body, validating the destination before every network request.
pub(crate) fn http_get_bytes(
    url: &str,
    max_bytes: usize,
    allowed: impl Fn(&str) -> bool,
) -> Result<Vec<u8>, String> {
    let mut url = url.to_owned();
    for _ in 0..=5 {
        if !allowed(&url) {
            return Err("Invalid YouTube media address".into());
        }
        let parsed = ParsedUrl::parse(&url).ok_or("Invalid URL")?;
        let (status, handles) = open_response(&parsed, "*/*", false)?;
        let response = Handles::new(handles);
        match status {
            200 => return read_body(response.request.0, max_bytes),
            301 | 302 | 303 | 307 | 308 => {
                url = redirect_url(&url, &redirect_location(response.request.0)?)?;
            }
            _ => return Err(format!("HTTP {status}")),
        }
    }
    Err("Too many HTTP redirects".into())
}

fn redirect_location(request: *mut c_void) -> Result<String, String> {
    use windows_sys::Win32::Networking::WinHttp::WINHTTP_QUERY_LOCATION;
    let mut buffer = [0u16; 8192];
    let mut length = size_of_val(&buffer) as u32;
    let ok = unsafe {
        WinHttpQueryHeaders(request, WINHTTP_QUERY_LOCATION, std::ptr::null(),
            buffer.as_mut_ptr().cast(), &mut length, std::ptr::null_mut())
    };
    if ok == 0 {
        return Err("Invalid redirect location".into());
    }
    String::from_utf16(&buffer[..length as usize / 2]).map_err(|_| "Invalid redirect location".into())
}

fn redirect_url(base: &str, location: &str) -> Result<String, String> {
    if location.is_empty()
        || location.chars().any(|c| c.is_control() || c.is_whitespace() || c == '\\')
    {
        return Err("Invalid redirect location".into());
    }
    if location.contains("://") {
        return Ok(location.to_owned());
    }
    if location.starts_with("//") {
        return Ok(format!("https:{location}"));
    }
    let base = base.split('?').next().unwrap_or(base);
    let (host, path) = base.strip_prefix("https://").and_then(|s| s.split_once('/'))
        .ok_or("Invalid redirect base")?;
    if location.starts_with('/') {
        Ok(format!("https://{host}{location}"))
    } else if location.starts_with('?') {
        Ok(format!("{base}{location}"))
    } else {
        let parent = path.rsplit_once('/').map_or("", |(parent, _)| parent);
        let slash = if parent.is_empty() { "" } else { "/" };
        Ok(format!("https://{host}/{parent}{slash}{location}"))
    }
}

fn read_body(request: *mut c_void, max_bytes: usize) -> Result<Vec<u8>, String> {
    let mut body = Vec::new();
    let mut buffer = vec![0u8; 64 * 1024];
    loop {
        let read = read_chunk(request, &mut buffer)?;
        if read == 0 {
            return Ok(body);
        }
        body.extend_from_slice(&buffer[..read]);
        if body.len() > max_bytes {
            return Err("Response too large".to_string());
        }
    }
}

fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain(Some(0)).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read, Write};
    use std::net::TcpListener;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::thread;

    #[test]
    fn media_redirect_is_validated_before_it_is_followed() {
        for allow_target in [true, false] {
            let server = TcpListener::bind("127.0.0.1:0").unwrap();
            let origin = format!("http://{}", server.local_addr().unwrap());
            let source = format!("{origin}/manifest");
            let target = format!("{origin}/part");
            let location = target.clone();
            let worker = thread::spawn(move || {
                let respond = |response: String| {
                    let (mut client, _) = server.accept().unwrap();
                    let mut request = [0; 4096];
                    assert_ne!(client.read(&mut request).unwrap(), 0);
                    client.write_all(response.as_bytes()).unwrap();
                };
                respond(format!("HTTP/1.1 302 Found\r\nLocation: {location}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"));
                if allow_target {
                    respond("HTTP/1.1 200 OK\r\nContent-Length: 4\r\nConnection: close\r\n\r\npart".into());
                }
            });
            let body = http_get_bytes(&source, 16, |url| {
                url == source || (allow_target && url == target)
            });
            worker.join().unwrap();
            if allow_target {
                assert_eq!(body.unwrap(), b"part");
            } else {
                assert_eq!(body.unwrap_err(), "Invalid YouTube media address");
            }
        }
    }

    #[test]
    fn version_parsing_and_minimum() {
        assert_eq!(parse_version("v0.19.0"), Some((0, 19, 0)));
        assert_eq!(parse_version("0.12.0"), Some((0, 12, 0)));
        assert_eq!(parse_version("v1.5-beta"), Some((1, 5, 0)));
        assert_eq!(parse_version("nope"), None);
        assert!(version_at_least("v0.19.0", MIN_QUICKJS_VERSION));
        assert!(version_at_least("0.12.0", MIN_QUICKJS_VERSION));
        assert!(!version_at_least("0.11.9", MIN_QUICKJS_VERSION));
        assert!(!version_at_least("garbage", MIN_QUICKJS_VERSION));
        assert_eq!(MIN_QUICKJS_VERSION, (0, 12, 0));
    }

    #[test]
    fn release_asset_requires_official_digest() {
        let json = r#"{
            "tag_name": "v0.19.0",
            "draft": false,
            "prerelease": false,
            "assets": [
                {"name": "qjs-windows-x86_64.exe", "browser_download_url": "https://github.com/quickjs-ng/quickjs/releases/download/v0.19.0/qjs-windows-x86_64.exe", "size": 1979896, "digest": "sha256:B1315B129FAAB4FD7FA466946289F33446917476E86CBB5AD523124318E6628C"},
                {"name": "other.zip", "browser_download_url": "https://example.test/o.zip", "size": 1, "digest": "sha256:00"}
            ]
        }"#;
        let release = parse_release_asset(json, QUICKJS_ASSET).unwrap();
        assert_eq!(release.version, "0.19.0");
        assert_eq!(release.size, 1_979_896);
        assert_eq!(
            release.sha256,
            "b1315b129faab4fd7fa466946289f33446917476e86cbb5ad523124318e6628c"
        );
        assert!(
            release
                .url
                .starts_with("https://github.com/quickjs-ng/quickjs/releases/download/")
        );
        // Missing digest, wrong asset, draft, prerelease and non-https URLs all fail.
        let no_digest = json.replace(r#""digest": "sha256:B1315B129FAAB4FD7FA466946289F33446917476E86CBB5AD523124318E6628C""#, r#""digest": null"#);
        assert!(
            parse_release_asset(&no_digest, QUICKJS_ASSET)
                .unwrap_err()
                .contains("no SHA-256 digest")
        );
        let bad_digest = json.replace(
            "sha256:B1315B129FAAB4FD7FA466946289F33446917476E86CBB5AD523124318E6628C",
            "sha256:xyz",
        );
        assert!(parse_release_asset(&bad_digest, QUICKJS_ASSET).is_err());
        assert!(
            parse_release_asset(json, "missing.exe")
                .unwrap_err()
                .contains("does not include")
        );
        assert!(
            parse_release_asset(
                &json.replace("\"draft\": false", "\"draft\": true"),
                QUICKJS_ASSET
            )
            .is_err()
        );
        assert!(
            parse_release_asset(
                &json.replace("\"prerelease\": false", "\"prerelease\": true"),
                QUICKJS_ASSET
            )
            .is_err()
        );
        assert!(
            parse_release_asset(
                &json.replace("https://github.com", "http://github.com"),
                QUICKJS_ASSET
            )
            .is_err()
        );
        assert!(
            parse_release_asset(
                &json.replace("\"tag_name\": \"v0.19.0\"", "\"tag_name\": \"\""),
                QUICKJS_ASSET
            )
            .is_err()
        );
    }

    fn sha256_hex(bytes: &[u8]) -> String {
        format!("{:x}", Sha256::digest(bytes))
    }

    fn spawn_server(
        listener: TcpListener,
        responses: Vec<(String, Vec<u8>)>,
    ) -> (Arc<AtomicBool>, thread::JoinHandle<()>) {
        let stop = Arc::new(AtomicBool::new(false));
        let stop_thread = Arc::clone(&stop);
        let handle = thread::spawn(move || {
            for stream in listener.incoming() {
                if stop_thread.load(Ordering::SeqCst) {
                    break;
                }
                let Ok(mut stream) = stream else { continue };
                let mut request = [0u8; 4096];
                let _ = stream.read(&mut request);
                let text = String::from_utf8_lossy(&request);
                let path = text
                    .lines()
                    .next()
                    .and_then(|line| line.split_whitespace().nth(1))
                    .unwrap_or("/")
                    .to_string();
                let found = responses.iter().find(|(route, _)| *route == path);
                let (status, body) = found
                    .map(|(_, body)| ("200 OK", body.clone()))
                    .unwrap_or(("404 Not Found", b"not found".to_vec()));
                let header = format!(
                    "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    body.len()
                );
                let _ = stream.write_all(header.as_bytes());
                let _ = stream.write_all(&body);
            }
        });
        (stop, handle)
    }

    fn release_json(tag: &str, name: &str, url: &str, size: usize, sha: &str) -> String {
        format!(
            r#"{{"tag_name":"{tag}","draft":false,"prerelease":false,"assets":[{{"name":"{name}","browser_download_url":"{url}","size":{size},"digest":"sha256:{sha}"}}]}}"#
        )
    }

    #[test]
    fn install_from_local_server_verifies_both_and_cleans_up_on_failure() {
        let ytdlp_bytes = b"#!/fake yt-dlp binary bytes".to_vec();
        let qjs_bytes = b"#!/fake quickjs binary bytes".to_vec();
        let ytdlp_sha = sha256_hex(&ytdlp_bytes);
        let qjs_sha = sha256_hex(&qjs_bytes);
        let dir = std::env::temp_dir().join(format!("borncut-tools-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let mut ports = Vec::new();
        let mut stops = Vec::new();
        let mut handles = Vec::new();

        // Success: both files downloaded, verified and published.
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        ports.push(port);
        let base = format!("http://127.0.0.1:{port}");
        let responses = vec![
            (
                "/ytdlp".to_string(),
                release_json(
                    "2026.12.12",
                    YTDLP_ASSET,
                    &format!("{base}/files/yt-dlp.exe"),
                    ytdlp_bytes.len(),
                    &ytdlp_sha,
                )
                .into_bytes(),
            ),
            (
                "/quickjs".to_string(),
                release_json(
                    "v0.19.0",
                    QUICKJS_ASSET,
                    &format!("{base}/files/qjs.exe"),
                    qjs_bytes.len(),
                    &qjs_sha,
                )
                .into_bytes(),
            ),
            ("/files/yt-dlp.exe".to_string(), ytdlp_bytes.clone()),
            ("/files/qjs.exe".to_string(), qjs_bytes.clone()),
        ];
        let (stop, handle) = spawn_server(listener, responses);
        stops.push(stop);
        handles.push(handle);
        let sources = ToolSources {
            ytdlp_release: format!("{base}/ytdlp"),
            quickjs_release: format!("{base}/quickjs"),
        };
        let mut stages = Vec::new();
        let tools = install_tools_from(&sources, &dir, &CancelFlag::new(), &mut |progress| {
            stages.push(progress)
        })
        .unwrap();
        assert_eq!(tools.ytdlp, dir.join("yt-dlp.exe"));
        assert_eq!(tools.qjs, dir.join("qjs.exe"));
        assert_eq!(tools.ytdlp_version, "2026.12.12");
        assert_eq!(tools.qjs_version, "0.19.0");
        assert_eq!(fs::read(&tools.ytdlp).unwrap(), ytdlp_bytes);
        assert_eq!(fs::read(&tools.qjs).unwrap(), qjs_bytes);
        assert!(!dir.join("yt-dlp.exe.part").exists());
        assert_eq!(stages.last().unwrap().percent, Some(100.0));
        assert!(
            stages
                .iter()
                .any(|stage| stage.stage == "Downloading QuickJS")
        );

        // A tampered QuickJS download fails, keeps the old qjs, and removes the new yt-dlp part.
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        ports.push(port);
        let base = format!("http://127.0.0.1:{port}");
        let responses = vec![
            (
                "/ytdlp".to_string(),
                release_json(
                    "2026.12.12",
                    YTDLP_ASSET,
                    &format!("{base}/files/yt-dlp.exe"),
                    ytdlp_bytes.len(),
                    &ytdlp_sha,
                )
                .into_bytes(),
            ),
            (
                "/quickjs".to_string(),
                release_json(
                    "v0.19.0",
                    QUICKJS_ASSET,
                    &format!("{base}/files/qjs.exe"),
                    qjs_bytes.len(),
                    &qjs_sha,
                )
                .into_bytes(),
            ),
            ("/files/yt-dlp.exe".to_string(), ytdlp_bytes.clone()),
            ("/files/qjs.exe".to_string(), vec![b'X'; qjs_bytes.len()]),
        ];
        let (stop2, handle2) = spawn_server(listener, responses);
        stops.push(stop2);
        handles.push(handle2);
        let bad_sources = ToolSources {
            ytdlp_release: format!("{base}/ytdlp"),
            quickjs_release: format!("{base}/quickjs"),
        };
        let error =
            install_tools_from(&bad_sources, &dir, &CancelFlag::new(), &mut |_| {}).unwrap_err();
        assert!(error.message.contains("QuickJS"), "{error:?}");
        assert!(error.details.contains("SHA-256"), "{error:?}");
        assert_eq!(fs::read(dir.join("qjs.exe")).unwrap(), qjs_bytes);
        assert!(!dir.join("yt-dlp.exe.part").exists());
        assert!(!dir.join("qjs.exe.part").exists());

        // Cancel stops before downloading anything and cleans up.
        let cancel = CancelFlag::new();
        cancel.cancel();
        let error = install_tools_from(&sources, &dir, &cancel, &mut |_| {}).unwrap_err();
        assert!(error.cancelled);

        // Old QuickJS release is rejected.
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        ports.push(port);
        let base = format!("http://127.0.0.1:{port}");
        let responses = vec![
            (
                "/ytdlp".to_string(),
                release_json(
                    "2026.12.12",
                    YTDLP_ASSET,
                    &format!("{base}/f/y"),
                    3,
                    &ytdlp_sha,
                )
                .into_bytes(),
            ),
            (
                "/quickjs".to_string(),
                release_json(
                    "v0.11.0",
                    QUICKJS_ASSET,
                    &format!("{base}/f/q"),
                    2,
                    &qjs_sha,
                )
                .into_bytes(),
            ),
        ];
        let (stop3, handle3) = spawn_server(listener, responses);
        stops.push(stop3);
        handles.push(handle3);
        let old_sources = ToolSources {
            ytdlp_release: format!("{base}/ytdlp"),
            quickjs_release: format!("{base}/quickjs"),
        };
        let error =
            install_tools_from(&old_sources, &dir, &CancelFlag::new(), &mut |_| {}).unwrap_err();
        assert!(error.message.contains("too old"), "{error:?}");

        for stop in &stops {
            stop.store(true, Ordering::SeqCst);
        }
        for port in ports {
            let _ = std::net::TcpStream::connect(("127.0.0.1", port));
        }
        for handle in handles {
            let _ = handle.join();
        }
        let _ = fs::remove_dir_all(&dir);
    }
}
