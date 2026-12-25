use crate::commands::fs::MountInfo;
use crate::errors::api_error::ApiResult;
use once_cell::sync::OnceCell;
use std::collections::{HashMap, HashSet};
#[cfg(not(target_os = "windows"))]
use std::io;
#[cfg(not(target_os = "windows"))]
use std::net::UdpSocket;
#[cfg(not(target_os = "windows"))]
use std::process::Command;
use std::sync::Mutex;
use std::time::{Duration, Instant};
use url::Url;

use super::{
    error::{map_api_result, NetworkError, NetworkErrorCode, NetworkResult},
    uri::canonicalize_uri,
};
#[cfg(not(target_os = "windows"))]
use super::{limited_command::output_within, uri::is_option_like_host};

const DISCOVERY_CACHE_TTL: Duration = Duration::from_secs(20);
/// Avahi gives up on a service that does not answer after about five seconds.
#[cfg(not(target_os = "windows"))]
const DISCOVERY_COMMAND_LIMIT: Duration = Duration::from_secs(10);
/// Short, because `xdg-open` may also report what went wrong after the page was opened.
#[cfg(target_os = "linux")]
const BROWSER_FAILURE_WINDOW: Duration = Duration::from_millis(250);

fn instant_ago(d: Duration) -> Instant {
    Instant::now().checked_sub(d).unwrap_or_else(Instant::now)
}

#[cfg(not(target_os = "windows"))]
static NETWORK_DISCOVERY_CACHE: OnceCell<Mutex<(Instant, Vec<MountInfo>)>> = OnceCell::new();

#[cfg(not(target_os = "windows"))]
fn network_discovery_cache() -> &'static Mutex<(Instant, Vec<MountInfo>)> {
    NETWORK_DISCOVERY_CACHE
        .get_or_init(|| Mutex::new((instant_ago(DISCOVERY_CACHE_TTL), Vec::new())))
}

fn scheme_label(scheme: &str) -> &'static str {
    match scheme {
        "sftp" => "SFTP",
        "smb" => "SMB",
        "nfs" => "NFS",
        "ftp" => "FTP",
        "dav" => "WebDAV",
        "davs" => "WebDAVS",
        "afp" => "AFP",
        "http" => "HTTP",
        "https" => "HTTPS",
        _ => "Network",
    }
}

fn host_from_uri(uri: &str) -> Option<String> {
    if let Ok(url) = Url::parse(uri) {
        if let Some(host) = url.host_str() {
            let trimmed = host.trim().trim_end_matches('.');
            if !trimmed.is_empty() {
                return Some(trimmed.to_string());
            }
        }
    }

    let (_, rest) = uri.split_once("://")?;
    let authority = rest.split('/').next()?.trim();
    if authority.is_empty() {
        return None;
    }
    let authority = authority.rsplit('@').next().unwrap_or(authority);
    let host = if authority.starts_with('[') {
        if let Some(end) = authority.find(']') {
            &authority[1..end]
        } else {
            authority
        }
    } else {
        authority.split(':').next().unwrap_or(authority)
    };
    let trimmed = host.trim().trim_end_matches('.');
    if trimmed.is_empty() {
        None
    } else {
        Some(trimmed.to_string())
    }
}

fn default_label(name: Option<&str>, scheme: &str, uri: &str) -> String {
    let explicit = name.unwrap_or("").trim();
    if !explicit.is_empty() {
        return explicit.to_string();
    }
    if let Some(host) = host_from_uri(uri) {
        return format!("{} ({host})", scheme_label(scheme));
    }
    scheme_label(scheme).to_string()
}

fn mount_info(label: String, path: String, fs: &str) -> MountInfo {
    MountInfo {
        label,
        path,
        fs: fs.to_string(),
        removable: false,
        formattable: false,
        size_bytes: None,
    }
}

#[cfg(not(target_os = "windows"))]
fn optional_discovery_command_output(
    program: &str,
    args: &[&str],
) -> NetworkResult<Option<std::process::Output>> {
    match output_within(Command::new(program).args(args), DISCOVERY_COMMAND_LIMIT) {
        Ok(output) if output.status.success() => Ok(Some(output)),
        Ok(output) => Err(NetworkError::new(
            NetworkErrorCode::DiscoveryFailed,
            format!(
                "{program} {} failed with status {}",
                args.join(" "),
                output.status
            ),
        )),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(NetworkError::new(
            NetworkErrorCode::DiscoveryFailed,
            format!("Failed to run {program}: {error}"),
        )),
    }
}

#[cfg(not(target_os = "windows"))]
fn parse_gio_name(line: &str) -> Option<String> {
    let trimmed = line.trim();
    if !(trimmed.starts_with("Volume(") || trimmed.starts_with("Mount(")) {
        return None;
    }
    let (_, rest) = trimmed.split_once(':')?;
    let raw = rest.split("->").next().unwrap_or(rest).trim();
    if raw.is_empty() {
        None
    } else {
        Some(raw.to_string())
    }
}

#[cfg(not(target_os = "windows"))]
fn list_from_gio() -> NetworkResult<Vec<MountInfo>> {
    let mut out = Vec::new();
    let Some(output) = optional_discovery_command_output("gio", &["mount", "-li"])? else {
        return Ok(out);
    };
    let stdout = String::from_utf8_lossy(&output.stdout);
    let mut current_name: Option<String> = None;

    for line in stdout.lines() {
        let l = line.trim();
        if let Some(name) = parse_gio_name(l) {
            current_name = Some(name);
            continue;
        }

        let uri = l
            .strip_prefix("activation_root=")
            .or_else(|| l.strip_prefix("default_location="));
        let Some(uri_raw) = uri else { continue };
        let Some((scheme, normalized)) = canonicalize_uri(uri_raw) else {
            continue;
        };
        let label = default_label(current_name.as_deref(), &scheme, &normalized);
        out.push(mount_info(label, normalized, &scheme));
    }

    Ok(out)
}

#[cfg(not(target_os = "windows"))]
fn scheme_for_service_type(service_type: &str) -> Option<&'static str> {
    match service_type.to_ascii_lowercase().as_str() {
        "_sftp-ssh._tcp" | "_ssh._tcp" => Some("sftp"),
        "_smb._tcp" => Some("smb"),
        "_nfs._tcp" => Some("nfs"),
        "_ftp._tcp" => Some("ftp"),
        "_webdav._tcp" => Some("dav"),
        "_webdavs._tcp" => Some("davs"),
        "_afpovertcp._tcp" => Some("afp"),
        "_http._tcp" => Some("http"),
        "_https._tcp" => Some("https"),
        _ => None,
    }
}

#[cfg(not(target_os = "windows"))]
fn default_port_for_scheme(scheme: &str) -> Option<u16> {
    match scheme {
        "http" => Some(80),
        "https" => Some(443),
        "sftp" => Some(22),
        "smb" => Some(445),
        "nfs" => Some(2049),
        "ftp" => Some(21),
        "dav" => Some(80),
        "davs" => Some(443),
        "afp" => Some(548),
        _ => None,
    }
}

#[cfg(not(target_os = "windows"))]
fn format_host_for_uri(host: &str) -> String {
    let trimmed = host.trim().trim_end_matches('.');
    if trimmed.contains(':') && !trimmed.starts_with('[') && !trimmed.ends_with(']') {
        format!("[{trimmed}]")
    } else {
        trimmed.to_string()
    }
}

#[cfg(not(target_os = "windows"))]
fn build_uri(scheme: &str, host: &str, port: Option<u16>) -> Option<String> {
    let host = format_host_for_uri(host);
    if host.is_empty() || is_option_like_host(&host) {
        return None;
    }
    let include_port = match (port, default_port_for_scheme(scheme)) {
        (Some(p), Some(default)) if p != default => Some(p),
        (Some(p), None) => Some(p),
        _ => None,
    };
    Some(match include_port {
        Some(p) => format!("{scheme}://{host}:{p}/"),
        None => format!("{scheme}://{host}/"),
    })
}

/// Avahi writes a byte outside `A-Za-z0-9_-` as a backslash and three decimal digits, and
/// puts a backslash before a dot or a backslash.
#[cfg(not(target_os = "windows"))]
fn decode_service_name(escaped: &str) -> String {
    let mut bytes = Vec::with_capacity(escaped.len());
    let mut rest = escaped.as_bytes();
    while let Some((&byte, tail)) = rest.split_first() {
        let code = (byte == b'\\')
            .then(|| tail.get(..3))
            .flatten()
            .and_then(|digits| std::str::from_utf8(digits).ok())
            .filter(|digits| digits.bytes().all(|digit| digit.is_ascii_digit()))
            .and_then(|digits| digits.parse::<u8>().ok());
        match (code, tail.split_first()) {
            (Some(code), _) => {
                bytes.push(code);
                rest = &tail[3..];
            }
            (None, Some((&next, after))) if byte == b'\\' => {
                bytes.push(next);
                rest = after;
            }
            _ => {
                bytes.push(byte);
                rest = tail;
            }
        }
    }
    // Anyone on the network chooses this text. Keep it on one line.
    String::from_utf8_lossy(&bytes).replace(char::is_control, " ")
}

#[cfg(not(target_os = "windows"))]
fn list_from_avahi() -> NetworkResult<Vec<MountInfo>> {
    let Some(output) =
        optional_discovery_command_output("avahi-browse", &["-a", "-r", "-t", "-p"])?
    else {
        return Ok(Vec::new());
    };
    Ok(parse_avahi_services(&String::from_utf8_lossy(
        &output.stdout,
    )))
}

#[cfg(not(target_os = "windows"))]
fn parse_avahi_services(text: &str) -> Vec<MountInfo> {
    let mut out = Vec::new();
    for line in text.lines() {
        let cols: Vec<&str> = line.split(';').collect();
        if cols.len() < 9 || cols[0] != "=" {
            continue;
        }
        let service_name = decode_service_name(cols[3]);
        let service_type = cols[4].trim();
        let Some(scheme) = scheme_for_service_type(service_type) else {
            continue;
        };
        let host = cols[6].trim();
        let addr = cols[7].trim();
        let target = if !host.is_empty() { host } else { addr };
        let port = cols[8].trim().parse::<u16>().ok();
        let Some(uri) = build_uri(scheme, target, port) else {
            continue;
        };
        let label = default_label(Some(&service_name), scheme, &uri);
        out.push(mount_info(label, uri, scheme));
    }

    out
}

#[cfg(not(target_os = "windows"))]
fn parse_ssdp_headers(
    response: &str,
) -> (
    Option<String>,
    Option<String>,
    Option<String>,
    Option<String>,
) {
    let mut location: Option<String> = None;
    let mut server: Option<String> = None;
    let mut st: Option<String> = None;
    let mut usn: Option<String> = None;
    for line in response.lines() {
        let Some((key, value)) = line.split_once(':') else {
            continue;
        };
        let key_lc = key.trim().to_ascii_lowercase();
        let value = value.trim();
        if value.is_empty() {
            continue;
        }
        match key_lc.as_str() {
            "location" => location = Some(value.to_string()),
            "server" => server = Some(value.to_string()),
            "st" => st = Some(value.to_string()),
            "usn" => usn = Some(value.to_string()),
            _ => {}
        }
    }
    (location, server, st, usn)
}

#[cfg(not(target_os = "windows"))]
fn ssdp_dedupe_key(location: &str, usn: Option<&str>) -> Option<String> {
    if let Some(usn) = usn {
        let root = usn.split("::").next().unwrap_or(usn).trim();
        if !root.is_empty() {
            return Some(format!("ssdp-usn:{}", root.to_ascii_lowercase()));
        }
    }

    let (scheme, normalized) = canonicalize_uri(location)?;
    let host = host_from_uri(&normalized)?;
    Some(format!(
        "ssdp-host:{}:{}",
        scheme,
        host.to_ascii_lowercase()
    ))
}

#[cfg(not(target_os = "windows"))]
fn prefer_discovery_candidate(candidate: &MountInfo, existing: &MountInfo) -> bool {
    let candidate_len = candidate.path.len();
    let existing_len = existing.path.len();
    if candidate_len != existing_len {
        return candidate_len < existing_len;
    }
    if candidate.path != existing.path {
        return candidate.path < existing.path;
    }
    candidate.label < existing.label
}

fn external_http_host(item: &MountInfo) -> Option<String> {
    let scheme = item.fs.trim().to_ascii_lowercase();
    if !matches!(scheme.as_str(), "http" | "https") {
        return None;
    }
    host_from_uri(item.path.trim())
}

fn external_http_dedupe_key(item: &MountInfo) -> Option<String> {
    let host = external_http_host(item)?;
    let label = item.label.trim();
    if label.is_empty() {
        return None;
    }
    Some(format!(
        "{}|{}",
        host.to_ascii_lowercase(),
        label.to_ascii_lowercase()
    ))
}

fn disambiguate_external_http_labels(items: &mut [MountInfo]) {
    let mut label_counts = HashMap::<String, usize>::new();
    for item in items.iter() {
        if external_http_host(item).is_none() {
            continue;
        }
        let label = item.label.trim();
        if label.is_empty() {
            continue;
        }
        let key = format!(
            "{}|{}",
            item.fs.to_ascii_lowercase(),
            label.to_ascii_lowercase()
        );
        *label_counts.entry(key).or_default() += 1;
    }

    for item in items.iter_mut() {
        let Some(host) = external_http_host(item) else {
            continue;
        };
        let label = item.label.trim();
        if label.is_empty() {
            continue;
        }
        let key = format!(
            "{}|{}",
            item.fs.to_ascii_lowercase(),
            label.to_ascii_lowercase()
        );
        if label_counts.get(&key).copied().unwrap_or(0) <= 1 {
            continue;
        }
        let host_suffix = format!("({host})");
        if !item.label.contains(&host_suffix) {
            item.label = format!("{label} ({host})");
        }
    }
}

#[cfg(not(target_os = "windows"))]
fn list_from_ssdp() -> NetworkResult<Vec<MountInfo>> {
    let mut deduped = HashMap::<String, MountInfo>::new();
    let socket = match UdpSocket::bind("0.0.0.0:0") {
        Ok(s) => s,
        Err(error) => {
            return Err(NetworkError::new(
                NetworkErrorCode::DiscoveryFailed,
                format!("Failed to bind SSDP socket: {error}"),
            ))
        }
    };
    let _ = socket.set_read_timeout(Some(Duration::from_millis(250)));
    let req = concat!(
        "M-SEARCH * HTTP/1.1\r\n",
        "HOST:239.255.255.250:1900\r\n",
        "MAN:\"ssdp:discover\"\r\n",
        "MX:1\r\n",
        "ST:ssdp:all\r\n",
        "\r\n"
    );
    let _ = socket.send_to(req.as_bytes(), "239.255.255.250:1900");

    let deadline = Instant::now() + Duration::from_millis(1200);
    let mut buf = [0u8; 8192];
    while Instant::now() < deadline {
        match socket.recv_from(&mut buf) {
            Ok((n, _)) => {
                let text = String::from_utf8_lossy(&buf[..n]);
                let (location, server, st, usn) = parse_ssdp_headers(&text);
                let Some(location) = location else { continue };
                let Some((scheme, normalized)) = canonicalize_uri(&location) else {
                    continue;
                };
                // SSDP is unauthenticated LAN UDP discovery: only allow HTTP/HTTPS
                // device pages, never mountable file-sharing schemes.
                if !matches!(scheme.as_str(), "http" | "https") {
                    continue;
                }
                let Some(key) = ssdp_dedupe_key(&normalized, usn.as_deref()) else {
                    continue;
                };
                let source = server.or(st);
                let label = default_label(source.as_deref(), &scheme, &normalized);
                let candidate = mount_info(label, normalized, &scheme);
                match deduped.get_mut(&key) {
                    Some(existing) if prefer_discovery_candidate(&candidate, existing) => {
                        *existing = candidate;
                    }
                    Some(_) => {}
                    None => {
                        deduped.insert(key, candidate);
                    }
                }
            }
            Err(err)
                if matches!(
                    err.kind(),
                    std::io::ErrorKind::TimedOut | std::io::ErrorKind::WouldBlock
                ) =>
            {
                break;
            }
            Err(_) => break,
        }
    }

    Ok(deduped.into_values().collect())
}

fn dedupe_and_sort(mut list: Vec<MountInfo>) -> Vec<MountInfo> {
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    for item in list.drain(..) {
        let key = format!(
            "{}|{}",
            item.fs.to_ascii_lowercase(),
            item.path.trim_end_matches('/').to_ascii_lowercase()
        );
        if seen.insert(key) {
            out.push(item);
        }
    }

    let mut external_seen = HashMap::<String, usize>::new();
    let mut collapsed = Vec::new();
    for item in out.drain(..) {
        let Some(key) = external_http_dedupe_key(&item) else {
            collapsed.push(item);
            continue;
        };
        match external_seen.get(&key).copied() {
            Some(index) if prefer_discovery_candidate(&item, &collapsed[index]) => {
                collapsed[index] = item;
            }
            Some(_) => {}
            None => {
                external_seen.insert(key, collapsed.len());
                collapsed.push(item);
            }
        }
    }

    disambiguate_external_http_labels(&mut collapsed);
    collapsed.sort_by(|a, b| {
        a.label
            .to_ascii_lowercase()
            .cmp(&b.label.to_ascii_lowercase())
            .then(a.path.cmp(&b.path))
    });
    collapsed
}

fn combine_discovery_results(
    results: impl IntoIterator<Item = NetworkResult<Vec<MountInfo>>>,
) -> NetworkResult<Vec<MountInfo>> {
    let mut combined = Vec::new();
    let mut errors = Vec::new();
    for result in results {
        match result {
            Ok(entries) => combined.extend(entries),
            Err(error) => errors.push(error.message().to_string()),
        }
    }
    if combined.is_empty() && !errors.is_empty() {
        return Err(NetworkError::new(
            NetworkErrorCode::DiscoveryFailed,
            format!("Network discovery failed: {}", errors.join(" | ")),
        ));
    }
    Ok(dedupe_and_sort(combined))
}

#[cfg(not(target_os = "windows"))]
pub(super) fn list_network_devices_sync(force_refresh: bool) -> NetworkResult<Vec<MountInfo>> {
    let cache = network_discovery_cache();

    if !force_refresh {
        if let Ok(guard) = cache.lock() {
            if guard.0.elapsed() < DISCOVERY_CACHE_TTL {
                return Ok(guard.1.clone());
            }
        }
    }

    let results = [list_from_gio(), list_from_avahi(), list_from_ssdp()];
    let all_sources_succeeded = results.iter().all(Result::is_ok);
    let result = combine_discovery_results(results)?;

    if all_sources_succeeded {
        if let Ok(mut guard) = cache.lock() {
            *guard = (Instant::now(), result.clone());
        }
    }
    Ok(result)
}

#[cfg(target_os = "windows")]
pub(super) fn list_network_devices_sync(_force_refresh: bool) -> NetworkResult<Vec<MountInfo>> {
    Ok(Vec::new())
}

#[cfg(not(target_os = "windows"))]
pub(super) fn invalidate_network_devices_cache() {
    let cache = network_discovery_cache();
    if let Ok(mut guard) = cache.lock() {
        guard.0 = instant_ago(DISCOVERY_CACHE_TTL);
    }
}

#[cfg(target_os = "windows")]
pub(super) fn invalidate_network_devices_cache() {}

#[tauri::command]
pub async fn list_network_devices() -> ApiResult<Vec<MountInfo>> {
    map_api_result(list_network_devices_impl().await)
}

#[tauri::command]
pub async fn open_network_uri(uri: String) -> ApiResult<()> {
    map_api_result(open_network_uri_impl(uri).await)
}

async fn list_network_devices_impl() -> NetworkResult<Vec<MountInfo>> {
    let task = tauri::async_runtime::spawn_blocking(|| list_network_devices_sync(false));
    match task.await {
        Ok(result) => result,
        Err(error) => Err(NetworkError::new(
            NetworkErrorCode::TaskFailed,
            format!("network discovery failed: {error}"),
        )),
    }
}

pub(super) async fn open_network_uri_impl(uri: String) -> NetworkResult<()> {
    tauri::async_runtime::spawn_blocking(move || open_in_browser(&uri)).await?
}

fn open_in_browser(uri: &str) -> NetworkResult<()> {
    let Some((scheme, normalized)) = canonicalize_uri(uri) else {
        return Err(NetworkError::new(
            NetworkErrorCode::UnsupportedUri,
            "Unsupported URI",
        ));
    };
    if !matches!(scheme.as_str(), "http" | "https") {
        return Err(NetworkError::new(
            NetworkErrorCode::UnsupportedScheme,
            "Only HTTP/HTTPS URIs are supported",
        ));
    }
    let parsed = Url::parse(&normalized).map_err(|e| {
        NetworkError::new(NetworkErrorCode::InvalidUri, format!("Invalid URI: {e}"))
    })?;
    launch_browser(parsed.as_str()).map_err(|e| {
        NetworkError::new(
            NetworkErrorCode::OpenFailed,
            format!("Failed to open URI: {e}"),
        )
    })
}

/// `open::that_detached`, but with the environment the user started Browsey in.
#[cfg(target_os = "linux")]
fn launch_browser(address: &str) -> std::io::Result<()> {
    let mut failure = None;
    for launcher in open::commands(address) {
        match crate::commands::open_with::spawn_launcher(launcher, BROWSER_FAILURE_WINDOW) {
            Ok(()) => return Ok(()),
            // A launcher that is not installed says less than one that failed.
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                failure.get_or_insert(error);
            }
            Err(error) => failure = Some(error),
        }
    }
    Err(failure.unwrap_or_else(|| io::ErrorKind::NotFound.into()))
}

#[cfg(not(target_os = "linux"))]
fn launch_browser(address: &str) -> std::io::Result<()> {
    open::that_detached(address)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mount(label: &str, path: &str, fs: &str) -> MountInfo {
        MountInfo {
            label: label.to_string(),
            path: path.to_string(),
            fs: fs.to_string(),
            removable: false,
            formattable: false,
            size_bytes: None,
        }
    }

    #[test]
    fn canonicalize_uri_maps_alias_schemes() {
        let (scheme, uri) = canonicalize_uri("ssh://user@host/").expect("ssh should map");
        assert_eq!(scheme, "sftp");
        assert_eq!(uri, "sftp://user@host/");

        let (scheme, uri) = canonicalize_uri("webdavs://host/share").expect("webdavs should map");
        assert_eq!(scheme, "davs");
        assert_eq!(uri, "davs://host/share");

        let (scheme, uri) = canonicalize_uri("ftps://host/path").expect("ftps should map");
        assert_eq!(scheme, "ftp");
        assert_eq!(uri, "ftps://host/path");
    }

    #[cfg(not(target_os = "windows"))]
    #[test]
    fn announced_names_are_shown_as_written_and_stay_on_one_line() {
        assert_eq!(decode_service_name(r"Stue\032NAS"), "Stue NAS");
        assert_eq!(decode_service_name(r"B\195\166rum\059 1\.2"), "Bærum; 1.2");
        assert_eq!(decode_service_name(r"a\\032b"), r"a\032b");
        assert_eq!(
            decode_service_name(r"two\010lines\027[31m"),
            "two lines [31m"
        );
        // Not escapes: too large for a byte, cut off, or a lone backslash.
        assert_eq!(decode_service_name(r"x\999"), "x999");
        assert_eq!(decode_service_name(r"x\03"), "x03");
        assert_eq!(decode_service_name("x\\"), "x\\");

        let services = parse_avahi_services(concat!(
            "+;eth0;IPv4;Stue\\032NAS;_smb._tcp;local\n",
            "=;eth0;IPv4;Stue\\032NAS;_smb._tcp;local;nas.local;192.0.2.7;445;\n",
            "=;eth0;IPv4;Semi\\059colon;_sftp-ssh._tcp;local;box.local;192.0.2.8;2222;\n",
            "=;eth0;IPv4;Trap;_sftp-ssh._tcp;local;-oProxyCommand=x;192.0.2.9;22;\n",
        ));
        let shown: Vec<_> = services
            .iter()
            .map(|service| (service.label.as_str(), service.path.as_str()))
            .collect();
        assert_eq!(
            shown,
            [
                ("Stue NAS", "smb://nas.local/"),
                ("Semi;colon", "sftp://box.local:2222/"),
            ]
        );
    }

    #[cfg(not(target_os = "windows"))]
    #[test]
    fn parse_ssdp_headers_extracts_location_and_server() {
        let payload = concat!(
            "HTTP/1.1 200 OK\r\n",
            "LOCATION: http://192.168.1.10:80/desc.xml\r\n",
            "SERVER: Fibaro/1.0 UPnP/1.1\r\n",
            "ST: upnp:rootdevice\r\n",
            "USN: uuid:device-1::upnp:rootdevice\r\n",
            "\r\n"
        );
        let (location, server, st, usn) = parse_ssdp_headers(payload);
        assert_eq!(location.as_deref(), Some("http://192.168.1.10:80/desc.xml"));
        assert_eq!(server.as_deref(), Some("Fibaro/1.0 UPnP/1.1"));
        assert_eq!(st.as_deref(), Some("upnp:rootdevice"));
        assert_eq!(usn.as_deref(), Some("uuid:device-1::upnp:rootdevice"));
    }

    #[cfg(not(target_os = "windows"))]
    #[test]
    fn ssdp_dedupe_key_prefers_usn_root_over_service_suffix() {
        let key_a = ssdp_dedupe_key(
            "http://192.168.1.10:1400/xml/device.xml",
            Some("uuid:RINCON_0001::urn:schemas-upnp-org:device:ZonePlayer:1"),
        )
        .expect("usn key");
        let key_b = ssdp_dedupe_key(
            "http://192.168.1.10:1400/xml/zone.xml",
            Some("uuid:RINCON_0001::upnp:rootdevice"),
        )
        .expect("usn key");
        assert_eq!(key_a, key_b);
    }

    #[cfg(not(target_os = "windows"))]
    #[test]
    fn ssdp_dedupe_key_falls_back_to_scheme_and_host() {
        let key_a =
            ssdp_dedupe_key("http://192.168.1.20:1400/xml/device.xml", None).expect("host key");
        let key_b =
            ssdp_dedupe_key("http://192.168.1.20:1400/description.xml", None).expect("host key");
        assert_eq!(key_a, key_b);
    }

    #[cfg(not(target_os = "windows"))]
    #[test]
    fn prefer_ssdp_candidate_keeps_shorter_stabler_path() {
        let existing = mount(
            "Linux UPnP/1.0 Sonos/93.1-74010 (ZPS13)",
            "http://192.168.1.20:1400/xml/device_description.xml",
            "http",
        );
        let candidate = mount(
            "Linux UPnP/1.0 Sonos/93.1-74010 (ZPS13)",
            "http://192.168.1.20:1400/desc.xml",
            "http",
        );
        assert!(prefer_discovery_candidate(&candidate, &existing));
        assert!(!prefer_discovery_candidate(&existing, &candidate));
    }

    #[test]
    fn dedupe_and_sort_collapses_external_http_entries_with_same_host_and_label() {
        let entries = dedupe_and_sort(vec![
            mount(
                "Samsung-Linux/4.1, UPnP/1.0, Samsung_UPnP_SDK/1.0",
                "http://192.168.1.77:9119/screen_sharing",
                "http",
            ),
            mount(
                "Samsung-Linux/4.1, UPnP/1.0, Samsung_UPnP_SDK/1.0",
                "http://192.168.1.77:7678/nservice/",
                "http",
            ),
            mount(
                "Linux/4.1.10, UPnP/1.0, Portable SDK for UPnP devices",
                "http://192.168.1.77:9080",
                "http",
            ),
        ]);
        assert_eq!(entries.len(), 2);
        assert!(entries
            .iter()
            .any(|entry| entry.label == "Samsung-Linux/4.1, UPnP/1.0, Samsung_UPnP_SDK/1.0"));
        assert!(entries
            .iter()
            .any(|entry| entry.label == "Linux/4.1.10, UPnP/1.0, Portable SDK for UPnP devices"));
    }

    #[test]
    fn dedupe_and_sort_disambiguates_same_external_http_label_on_different_hosts() {
        let entries = dedupe_and_sort(vec![
            mount(
                "Linux UPnP/1.0 Sonos/93.1-74010 (ZPS13)",
                "http://192.168.1.57:1400/xml/device_description.xml",
                "http",
            ),
            mount(
                "Linux UPnP/1.0 Sonos/93.1-74010 (ZPS13)",
                "http://192.168.1.91:1400/xml/device_description.xml",
                "http",
            ),
        ]);
        assert_eq!(entries.len(), 2);
        assert!(entries
            .iter()
            .any(|entry| entry.label == "Linux UPnP/1.0 Sonos/93.1-74010 (ZPS13) (192.168.1.57)"));
        assert!(entries
            .iter()
            .any(|entry| entry.label == "Linux UPnP/1.0 Sonos/93.1-74010 (ZPS13) (192.168.1.91)"));
    }

    #[test]
    fn combine_discovery_results_returns_error_when_all_sources_fail() {
        let result = combine_discovery_results([
            Err(NetworkError::new(
                NetworkErrorCode::DiscoveryFailed,
                "gio failed",
            )),
            Err(NetworkError::new(
                NetworkErrorCode::DiscoveryFailed,
                "avahi failed",
            )),
        ]);
        match result {
            Ok(_) => panic!("expected discovery error"),
            Err(error) => {
                assert!(error.to_string().contains("gio failed"));
                assert!(error.to_string().contains("avahi failed"));
            }
        }
    }

    #[test]
    fn combine_discovery_results_preserves_partial_success() {
        let result = combine_discovery_results([
            Ok(vec![mount("NAS", "smb://nas/", "smb")]),
            Err(NetworkError::new(
                NetworkErrorCode::DiscoveryFailed,
                "avahi failed",
            )),
        ])
        .expect("expected partial success");
        assert_eq!(result.len(), 1);
        assert_eq!(result[0].label, "NAS");
    }
}
