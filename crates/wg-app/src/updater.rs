use std::cmp::Ordering;
use std::fs::{self, File};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering as AtomicOrdering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use chrono::Utc;
use serde_json::Value;
use sha2::{Digest, Sha256};
use tracing::{info, warn};
use wg_core::config::{exe_dir, probe_dir_writable, ProxyMode, UpdateConfig};
use wg_core::model::{UpdateInfo, UpdateStateSnapshot, UpdateStatus};
use wg_core::GITHUB_REPO;

const MAX_UPDATE_ZIP_BYTES: u64 = 256 * 1024 * 1024;
const MAX_UPDATE_ZIP_ENTRIES: usize = 4096;
const MAX_JSON_BYTES: u64 = 1024 * 1024;
const DOWNLOAD_CHUNK_BYTES: usize = 64 * 1024;
const PROGRESS_INTERVAL: Duration = Duration::from_millis(150);

const GITHUB_RELEASES_LATEST_WEB: &str =
    "https://github.com/CnRuQi/WatchGame/releases/latest";
const GITHUB_VERSION_JSON_CDN: &str =
    "https://github.com/CnRuQi/WatchGame/releases/latest/download/version.json";
const GITHUB_API_LATEST: &str =
    "https://api.github.com/repos/CnRuQi/WatchGame/releases/latest";
const GITHUB_API_RELEASES_LIST: &str =
    "https://api.github.com/repos/CnRuQi/WatchGame/releases?per_page=10";
const GITHUB_API_TAG_PREFIX: &str =
    "https://api.github.com/repos/CnRuQi/WatchGame/releases/tags/";

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CheckOutcome {
    UpdateAvailable(Box<UpdateInfo>),
    UpToDate,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct ParsedSemver {
    core: Vec<u64>,
    prerelease: Vec<String>,
}

fn parse_semver(input: &str) -> ParsedSemver {
    let trimmed = input.trim().trim_start_matches(['v', 'V']);
    let without_build = trimmed.split('+').next().unwrap_or("");
    let (core_str, pre_str) = match without_build.split_once('-') {
        Some((c, p)) => (c, Some(p)),
        None => (without_build, None),
    };
    let core: Vec<u64> = core_str
        .split('.')
        .filter(|s| !s.is_empty())
        .map(|part| part.trim().parse::<u64>().unwrap_or(0))
        .collect();
    let prerelease: Vec<String> = match pre_str {
        Some(p) if !p.trim().is_empty() => p
            .split('.')
            .filter(|s| !s.is_empty())
            .map(|s| s.trim().to_string())
            .collect(),
        _ => Vec::new(),
    };
    ParsedSemver { core, prerelease }
}

fn is_ascii_digits(s: &str) -> bool {
    !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit())
}

fn cmp_numeric_str(a: &str, b: &str) -> Ordering {
    let a_trim = a.trim_start_matches('0');
    let b_trim = b.trim_start_matches('0');
    let a_norm = if a_trim.is_empty() { "0" } else { a_trim };
    let b_norm = if b_trim.is_empty() { "0" } else { b_trim };
    a_norm.len().cmp(&b_norm.len()).then_with(|| a_norm.cmp(b_norm))
}

/// Strictly compare two SemVer 2.0 version strings including prerelease precedence.
///
/// Build metadata (`+...`) is ignored. Examples:
/// `1.0.0-alpha < 1.0.0-beta < 1.0.0-beta.2 < 1.0.0-beta.10 < 1.0.0-rc.1 < 1.0.0 < 1.0.1`.
pub fn compare_semver(current: &str, remote: &str) -> Ordering {
    let a = parse_semver(current);
    let b = parse_semver(remote);

    let max_core = a.core.len().max(b.core.len());
    for i in 0..max_core {
        let av = a.core.get(i).copied().unwrap_or(0);
        let bv = b.core.get(i).copied().unwrap_or(0);
        if av != bv {
            return av.cmp(&bv);
        }
    }

    match (a.prerelease.is_empty(), b.prerelease.is_empty()) {
        (true, true) => Ordering::Equal,
        (false, true) => Ordering::Less,
        (true, false) => Ordering::Greater,
        (false, false) => {
            let min_len = a.prerelease.len().min(b.prerelease.len());
            for i in 0..min_len {
                let ai = &a.prerelease[i];
                let bi = &b.prerelease[i];
                if ai == bi {
                    continue;
                }
                let ord = match (is_ascii_digits(ai), is_ascii_digits(bi)) {
                    (true, true) => cmp_numeric_str(ai, bi),
                    (true, false) => Ordering::Less,
                    (false, true) => Ordering::Greater,
                    (false, false) => ai.cmp(bi),
                };
                if ord != Ordering::Equal {
                    return ord;
                }
            }
            a.prerelease.len().cmp(&b.prerelease.len())
        }
    }
}

pub fn version_has_prerelease(version: &str) -> bool {
    !parse_semver(version).prerelease.is_empty()
}

pub fn extract_tag_from_release_url(url: &str) -> Option<String> {
    let marker = "/releases/tag/";
    let idx = url.find(marker)?;
    let rest = &url[idx + marker.len()..];
    let tag = rest.split(['?', '#', '/']).next()?.trim();
    (!tag.is_empty()).then(|| tag.to_string())
}

pub fn build_tag_version_json_url(tag: &str) -> String {
    format!("https://github.com/{GITHUB_REPO}/releases/download/{tag}/version.json")
}

fn sanitize_filename_token(raw: &str, fallback: &str) -> String {
    let cleaned: String = raw
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' || c == '.' {
                c
            } else {
                '_'
            }
        })
        .collect();
    let trimmed = cleaned.trim_matches('.');
    if trimmed.is_empty() {
        fallback.to_string()
    } else {
        trimmed.to_string()
    }
}

fn user_agent(current_version: &str) -> String {
    format!("WatchGame/{current_version} (Windows x64)")
}

fn normalize_proxy_url(raw: &str) -> String {
    let t = raw.trim();
    if let Some(pos) = t.find("://") {
        let scheme = t[..pos].to_ascii_lowercase();
        let rest = &t[pos + 3..];
        let norm_scheme = match scheme.as_str() {
            "https" => "http",
            "socks5h" => "socks5",
            "http" | "socks" | "socks4" | "socks4a" | "socks5" => scheme.as_str(),
            _ => scheme.as_str(),
        };
        format!("{norm_scheme}://{rest}")
    } else {
        format!("http://{t}")
    }
}

fn env_proxy_fallback() -> Option<String> {
    for key in [
        "HTTPS_PROXY",
        "https_proxy",
        "HTTP_PROXY",
        "http_proxy",
        "ALL_PROXY",
        "all_proxy",
    ] {
        if let Ok(val) = std::env::var(key) {
            let t = val.trim();
            if !t.is_empty() {
                return Some(normalize_proxy_url(t));
            }
        }
    }
    None
}

#[cfg(windows)]
fn detect_system_proxy_url() -> Option<String> {
    use windows::Win32::Foundation::{GlobalFree, HGLOBAL};
    use windows::Win32::Networking::WinHttp::{
        WinHttpGetIEProxyConfigForCurrentUser, WINHTTP_CURRENT_USER_IE_PROXY_CONFIG,
    };

    let mut cfg = WINHTTP_CURRENT_USER_IE_PROXY_CONFIG::default();
    if unsafe { WinHttpGetIEProxyConfigForCurrentUser(&mut cfg) }.is_err() {
        return env_proxy_fallback();
    }

    let proxy_str = unsafe {
        let parsed = if !cfg.lpszProxy.is_null() {
            cfg.lpszProxy.to_string().ok()
        } else {
            None
        };
        if !cfg.lpszAutoConfigUrl.is_null() {
            let _ = GlobalFree(HGLOBAL(cfg.lpszAutoConfigUrl.0 as _));
        }
        if !cfg.lpszProxy.is_null() {
            let _ = GlobalFree(HGLOBAL(cfg.lpszProxy.0 as _));
        }
        if !cfg.lpszProxyBypass.is_null() {
            let _ = GlobalFree(HGLOBAL(cfg.lpszProxyBypass.0 as _));
        }
        parsed
    };

    if let Some(raw) = proxy_str {
        let raw = raw.trim();
        if !raw.is_empty() {
            if raw.contains('=') {
                let mut picked = None;
                for part in raw.split(';') {
                    let p = part.trim();
                    if let Some(v) = p.strip_prefix("https=") {
                        picked = Some(normalize_proxy_url(v));
                        break;
                    }
                    if let Some(v) = p.strip_prefix("http=") {
                        picked = Some(normalize_proxy_url(v));
                    }
                    if let Some(v) = p.strip_prefix("socks=") {
                        if picked.is_none() {
                            picked = Some(format!("socks5://{}", v.trim()));
                        }
                    }
                }
                if picked.is_some() {
                    return picked;
                }
            } else {
                return Some(normalize_proxy_url(raw));
            }
        }
    }

    env_proxy_fallback()
}

#[cfg(not(windows))]
fn detect_system_proxy_url() -> Option<String> {
    env_proxy_fallback()
}

pub fn resolve_proxy_url(cfg: &UpdateConfig) -> Result<Option<String>, String> {
    match cfg.proxy_mode {
        ProxyMode::Direct => Ok(None),
        ProxyMode::System => Ok(detect_system_proxy_url()),
        ProxyMode::Custom => {
            let raw = cfg.custom_proxy_url.trim();
            if raw.is_empty() {
                return Err("已选择自定义代理，但代理地址为空".to_string());
            }
            let normalized = normalize_proxy_url(raw);
            ureq::Proxy::new(&normalized)
                .map_err(|err| format!("自定义代理地址无效 ({normalized}): {err}"))?;
            Ok(Some(normalized))
        }
    }
}

pub fn build_ureq_agent(
    cfg: &UpdateConfig,
    connect_timeout_secs: u64,
    read_timeout_secs: u64,
) -> Result<ureq::Agent, String> {
    let connect = connect_timeout_secs.max(1);
    let read = read_timeout_secs.max(1);
    let mut builder = ureq::AgentBuilder::new()
        .timeout_connect(Duration::from_secs(connect))
        .timeout_read(Duration::from_secs(read))
        .timeout_write(Duration::from_secs(read))
        .redirects(10);

    if let Some(url) = resolve_proxy_url(cfg)? {
        let proxy = ureq::Proxy::new(&url).map_err(|err| format!("代理配置无效 ({url}): {err}"))?;
        builder = builder.proxy(proxy);
    }
    Ok(builder.build())
}

fn read_http_string_capped(resp: ureq::Response, max_bytes: u64) -> Result<String, String> {
    let mut buf = Vec::new();
    resp.into_reader()
        .take(max_bytes.saturating_add(1))
        .read_to_end(&mut buf)
        .map_err(|err| format!("读取响应失败: {err}"))?;
    if (buf.len() as u64) > max_bytes {
        return Err(format!("响应体积超过上限 ({max_bytes} bytes)"));
    }
    String::from_utf8(buf).map_err(|err| format!("响应不是有效 UTF-8: {err}"))
}

fn normalize_sha256_opt(raw: Option<&str>) -> Option<String> {
    raw.map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| s.to_ascii_lowercase())
}

pub fn parse_version_json_info(json_text: &str, current_version: &str) -> Result<UpdateInfo, String> {
    let clean = json_text.trim_start_matches('\u{feff}');
    let obj: Value = serde_json::from_str(clean)
        .map_err(|_| "解析 version.json 失败（JSON 格式错误）".to_string())?;
    let raw_ver = obj
        .get("version")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim();
    if raw_ver.is_empty() {
        return Err("version.json 缺少 version 字段".to_string());
    }
    let version = raw_ver.trim_start_matches(['v', 'V']).to_string();
    let tag_name = obj
        .get("tagName")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string)
        .unwrap_or_else(|| format!("v{version}"));
    let asset_name = obj
        .get("zipName")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string)
        .unwrap_or_else(|| format!("WatchGame-{tag_name}-windows-x64.zip"));
    let download_url = obj
        .get("zipUrl")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string)
        .unwrap_or_else(|| {
            format!("https://github.com/{GITHUB_REPO}/releases/download/{tag_name}/{asset_name}")
        });
    let size_bytes = obj.get("sizeBytes").and_then(Value::as_u64).unwrap_or(0);
    let sha256 = normalize_sha256_opt(obj.get("sha256").and_then(Value::as_str));
    let release_notes = obj
        .get("notes")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    let published_at = obj
        .get("publishedAt")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    let is_prerelease = obj
        .get("prerelease")
        .and_then(Value::as_bool)
        .unwrap_or_else(|| version_has_prerelease(&version));
    let has_update = compare_semver(current_version, &version) == Ordering::Less;

    Ok(UpdateInfo {
        version,
        tag_name: tag_name.clone(),
        title: format!("WatchGame {tag_name}"),
        release_notes,
        published_at,
        asset_name,
        size_bytes,
        download_url,
        sha256,
        is_prerelease,
        has_update,
    })
}

#[cfg(test)]
pub fn parse_version_json(
    json_text: &str,
    current_version: &str,
    include_prerelease: bool,
) -> Result<CheckOutcome, String> {
    let info = parse_version_json_info(json_text, current_version)?;
    if !include_prerelease && info.is_prerelease {
        return Ok(CheckOutcome::UpToDate);
    }
    if info.has_update {
        Ok(CheckOutcome::UpdateAvailable(Box::new(info)))
    } else {
        Ok(CheckOutcome::UpToDate)
    }
}

fn parse_github_release_object(obj: &Value, current_version: &str) -> Option<UpdateInfo> {
    if obj.get("draft").and_then(Value::as_bool).unwrap_or(false) {
        return None;
    }
    let tag_name = obj
        .get("tag_name")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())?
        .to_string();
    let version = tag_name.trim_start_matches(['v', 'V']).to_string();
    let is_prerelease = obj
        .get("prerelease")
        .and_then(Value::as_bool)
        .unwrap_or_else(|| version_has_prerelease(&version));
    let has_update = compare_semver(current_version, &version) == Ordering::Less;
    let title = obj
        .get("name")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string)
        .unwrap_or_else(|| format!("WatchGame {tag_name}"));
    let release_notes = obj
        .get("body")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    let published_at = obj
        .get("published_at")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();

    let mut asset_name = String::new();
    let mut size_bytes = 0u64;
    let mut download_url = String::new();
    let mut sha256 = None;

    if let Some(assets) = obj.get("assets").and_then(Value::as_array) {
        let mut fallback_zip: Option<(String, u64, String, Option<String>)> = None;
        for asset in assets {
            let name = asset.get("name").and_then(Value::as_str).unwrap_or("");
            let low = name.to_ascii_lowercase();
            let digest = asset
                .get("digest")
                .and_then(Value::as_str)
                .and_then(|d| d.strip_prefix("sha256:").or(Some(d)));
            let url = asset
                .get("browser_download_url")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            let size = asset.get("size").and_then(Value::as_u64).unwrap_or(0);

            if low.contains("watchgame-") && low.ends_with("-windows-x64.zip") {
                asset_name = name.to_string();
                size_bytes = size;
                download_url = url;
                sha256 = normalize_sha256_opt(digest);
                break;
            }
            if fallback_zip.is_none() && low.ends_with(".zip") {
                fallback_zip = Some((name.to_string(), size, url, normalize_sha256_opt(digest)));
            }
        }
        if download_url.is_empty() {
            if let Some((name, size, url, digest)) = fallback_zip {
                asset_name = name;
                size_bytes = size;
                download_url = url;
                sha256 = digest;
            }
        }
    }

    Some(UpdateInfo {
        version,
        tag_name,
        title,
        release_notes,
        published_at,
        asset_name,
        size_bytes,
        download_url,
        sha256,
        is_prerelease,
        has_update,
    })
}

pub fn select_best_release_from_api_list(
    items: &[Value],
    current_version: &str,
    include_prerelease: bool,
) -> Option<UpdateInfo> {
    let mut best: Option<UpdateInfo> = None;
    for item in items {
        let Some(candidate) = parse_github_release_object(item, current_version) else {
            continue;
        };
        if !include_prerelease && candidate.is_prerelease {
            continue;
        }
        let replace = match &best {
            None => true,
            Some(prev) => compare_semver(&prev.version, &candidate.version) == Ordering::Less,
        };
        if replace {
            best = Some(candidate);
        }
    }
    best
}

fn merge_update_info(primary: UpdateInfo, secondary: UpdateInfo) -> UpdateInfo {
    let mut merged = primary;
    if merged.title.trim().is_empty() {
        merged.title = secondary.title;
    }
    if merged.release_notes.trim().is_empty() {
        merged.release_notes = secondary.release_notes;
    }
    if merged.published_at.trim().is_empty() {
        merged.published_at = secondary.published_at;
    }
    if merged.asset_name.trim().is_empty() {
        merged.asset_name = secondary.asset_name;
    }
    if merged.size_bytes == 0 {
        merged.size_bytes = secondary.size_bytes;
    }
    if merged.download_url.trim().is_empty() {
        merged.download_url = secondary.download_url;
    }
    if merged.sha256.is_none() {
        merged.sha256 = secondary.sha256;
    }
    merged.is_prerelease = merged.is_prerelease || secondary.is_prerelease;
    merged
}

fn pick_higher_candidate(current_best: Option<UpdateInfo>, candidate: UpdateInfo) -> Option<UpdateInfo> {
    match current_best {
        None => Some(candidate),
        Some(prev) => match compare_semver(&prev.version, &candidate.version) {
            Ordering::Less => Some(candidate),
            Ordering::Greater => Some(prev),
            Ordering::Equal => Some(merge_update_info(prev, candidate)),
        },
    }
}

fn fetch_tag_version_json(
    agent: &ureq::Agent,
    ua: &str,
    tag: &str,
    current_version: &str,
) -> Option<UpdateInfo> {
    let url = build_tag_version_json_url(tag);
    let resp = agent
        .get(&url)
        .set("User-Agent", ua)
        .set("Cache-Control", "no-cache")
        .call()
        .ok()?;
    let text = read_http_string_capped(resp, MAX_JSON_BYTES).ok()?;
    parse_version_json_info(&text, current_version).ok()
}

fn enrich_release_notes_best_effort(agent: &ureq::Agent, ua: &str, info: &mut UpdateInfo) {
    let url = format!("{GITHUB_API_TAG_PREFIX}{}", info.tag_name);
    let Ok(resp) = agent
        .get(&url)
        .set("User-Agent", ua)
        .set("Accept", "application/vnd.github.v3+json")
        .call()
    else {
        return;
    };
    let Ok(text) = read_http_string_capped(resp, MAX_JSON_BYTES) else {
        return;
    };
    let Ok(obj) = serde_json::from_str::<Value>(&text) else {
        return;
    };
    if let Some(parsed) = parse_github_release_object(&obj, &info.version) {
        if info.release_notes.trim().is_empty() && !parsed.release_notes.trim().is_empty() {
            info.release_notes = parsed.release_notes;
        }
        if !parsed.title.trim().is_empty() {
            info.title = parsed.title;
        }
        if info.published_at.trim().is_empty() && !parsed.published_at.trim().is_empty() {
            info.published_at = parsed.published_at;
        }
        if info.sha256.is_none() {
            info.sha256 = parsed.sha256;
        }
        if info.size_bytes == 0 {
            info.size_bytes = parsed.size_bytes;
        }
    }
}

fn map_ureq_status_error(err: ureq::Error) -> (Option<u16>, String) {
    match err {
        ureq::Error::Status(code, _) => {
            let msg = match code {
                404 => "未发现远端发布版本 (HTTP 404)".to_string(),
                403 => "GitHub API 访问受限 (HTTP 403)".to_string(),
                _ => format!("HTTP {code}"),
            };
            (Some(code), msg)
        }
        other => (None, format!("{other}")),
    }
}

fn check_tier1_redirect(
    agent: &ureq::Agent,
    ua: &str,
    current_version: &str,
) -> Result<UpdateInfo, String> {
    let resp = agent
        .get(GITHUB_RELEASES_LATEST_WEB)
        .set("User-Agent", ua)
        .set("Cache-Control", "no-cache")
        .set("Pragma", "no-cache")
        .call()
        .map_err(|err| format!("网页重定向检测失败: {err}"))?;
    let final_url = resp.get_url().to_string();
    let tag = extract_tag_from_release_url(&final_url)
        .ok_or_else(|| format!("未能从重定向 URL 解析版本标签: {final_url}"))?;

    if let Some(info) = fetch_tag_version_json(agent, ua, &tag, current_version) {
        return Ok(info);
    }

    let version = tag.trim_start_matches(['v', 'V']).to_string();
    let asset_name = format!("WatchGame-{tag}-windows-x64.zip");
    let download_url = format!(
        "https://github.com/{GITHUB_REPO}/releases/download/{tag}/{asset_name}"
    );
    let is_prerelease = version_has_prerelease(&version);
    let has_update = compare_semver(current_version, &version) == Ordering::Less;
    Ok(UpdateInfo {
        version,
        tag_name: tag.clone(),
        title: format!("WatchGame {tag}"),
        release_notes: String::new(),
        published_at: String::new(),
        asset_name,
        size_bytes: 0,
        download_url,
        sha256: None,
        is_prerelease,
        has_update,
    })
}

fn check_tier2_cdn_json(
    agent: &ureq::Agent,
    ua: &str,
    current_version: &str,
) -> Result<UpdateInfo, String> {
    let ts = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs();
    let url = format!("{GITHUB_VERSION_JSON_CDN}?ts={ts}");
    let resp = agent
        .get(&url)
        .set("User-Agent", ua)
        .set("Cache-Control", "no-cache")
        .set("Pragma", "no-cache")
        .call()
        .map_err(|err| format!("CDN version.json 不可达: {err}"))?;
    let text = read_http_string_capped(resp, MAX_JSON_BYTES)?;
    parse_version_json_info(&text, current_version)
}

fn check_tier3_api_list(
    agent: &ureq::Agent,
    ua: &str,
    current_version: &str,
    include_prerelease: bool,
) -> Result<Option<UpdateInfo>, String> {
    let resp = agent
        .get(GITHUB_API_RELEASES_LIST)
        .set("User-Agent", ua)
        .set("Accept", "application/vnd.github.v3+json")
        .call()
        .map_err(|err| map_ureq_status_error(err).1)?;
    let text = read_http_string_capped(resp, MAX_JSON_BYTES)?;
    let list: Value = serde_json::from_str(&text)
        .map_err(|_| "解析 GitHub releases 列表失败（JSON 格式错误）".to_string())?;
    let items = list
        .as_array()
        .ok_or_else(|| "GitHub releases 响应不是数组".to_string())?;
    Ok(select_best_release_from_api_list(
        items,
        current_version,
        include_prerelease,
    ))
}

fn check_tier3_api_latest_then_list(
    agent: &ureq::Agent,
    ua: &str,
    current_version: &str,
    include_prerelease: bool,
) -> Result<Option<UpdateInfo>, String> {
    if include_prerelease {
        let list_res = check_tier3_api_list(agent, ua, current_version, true);
        if let Ok(best) = list_res {
            return Ok(best);
        }
        let err_list = list_res.err().unwrap_or_default();
        let latest_res = agent
            .get(GITHUB_API_LATEST)
            .set("User-Agent", ua)
            .set("Accept", "application/vnd.github.v3+json")
            .call()
            .map_err(map_ureq_status_error)
            .and_then(|resp| {
                read_http_string_capped(resp, MAX_JSON_BYTES).map_err(|e| (None, e))
            })
            .and_then(|text| {
                serde_json::from_str::<Value>(&text)
                    .map_err(|_| (None, "解析 GitHub latest release 失败".to_string()))
            })
            .map(|obj| parse_github_release_object(&obj, current_version));
        match latest_res {
            Ok(info) => return Ok(info),
            Err((_, err_latest)) => {
                return Err(format!("releases 列表失败({err_list}); latest 失败({err_latest})"));
            }
        }
    }

    match agent
        .get(GITHUB_API_LATEST)
        .set("User-Agent", ua)
        .set("Accept", "application/vnd.github.v3+json")
        .call()
    {
        Ok(resp) => {
            let text = read_http_string_capped(resp, MAX_JSON_BYTES)?;
            let obj: Value = serde_json::from_str(&text)
                .map_err(|_| "解析 GitHub latest release 失败（JSON 格式错误）".to_string())?;
            if let Some(info) = parse_github_release_object(&obj, current_version) {
                if !info.is_prerelease {
                    return Ok(Some(info));
                }
            }
            check_tier3_api_list(agent, ua, current_version, false)
        }
        Err(err) => {
            let (status, msg) = map_ureq_status_error(err);
            if status == Some(404) {
                check_tier3_api_list(agent, ua, current_version, false)
            } else {
                Err(msg)
            }
        }
    }
}

fn finalize_check_outcome(
    agent: &ureq::Agent,
    ua: &str,
    mut info: UpdateInfo,
    current_version: &str,
    include_prerelease: bool,
) -> Result<CheckOutcome, String> {
    if !include_prerelease && info.is_prerelease {
        return Ok(CheckOutcome::UpToDate);
    }
    let has_update = compare_semver(current_version, &info.version) == Ordering::Less;
    info.has_update = has_update;
    if !has_update {
        return Ok(CheckOutcome::UpToDate);
    }
    if info.download_url.trim().is_empty() {
        return Err(format!(
            "发现新版本 v{}，但未找到可用的 Windows 更新包",
            info.version
        ));
    }
    if info.release_notes.trim().is_empty() {
        enrich_release_notes_best_effort(agent, ua, &mut info);
        if info.release_notes.trim().is_empty() {
            info.release_notes = format!(
                "发现新版本 WatchGame {}，可前往 GitHub Releases 查看完整更新说明。",
                info.tag_name
            );
        }
    }
    Ok(CheckOutcome::UpdateAvailable(Box::new(info)))
}

/// Perform a 3-tier update check against GitHub Releases.
pub fn check_for_updates(
    cfg: &UpdateConfig,
    current_version: &str,
) -> Result<CheckOutcome, String> {
    let agent = build_ureq_agent(cfg, 10, 12)?;
    let ua = user_agent(current_version);
    let mut best_candidate: Option<UpdateInfo> = None;

    // When prerelease updates are enabled, query the Releases API list first to avoid
    // guaranteed 404 probes on `/releases/latest` for prerelease-only repositories.
    if cfg.include_prerelease {
        let tier3_err = match check_tier3_api_latest_then_list(
            &agent,
            &ua,
            current_version,
            true,
        ) {
            Ok(Some(info)) => {
                return finalize_check_outcome(&agent, &ua, info, current_version, true);
            }
            Ok(None) => return Ok(CheckOutcome::UpToDate),
            Err(err) => {
                tracing::debug!(error = %err, "updater tier 3 prerelease list failed; falling back");
                err
            }
        };

        let tier1_err = match check_tier1_redirect(&agent, &ua, current_version) {
            Ok(info) => {
                best_candidate = pick_higher_candidate(best_candidate, info);
                String::new()
            }
            Err(err) => {
                tracing::debug!(error = %err, "updater tier 1 skipped/failed in prerelease fallback");
                err
            }
        };

        let tier2_err = match check_tier2_cdn_json(&agent, &ua, current_version) {
            Ok(info) => {
                best_candidate = pick_higher_candidate(best_candidate, info);
                String::new()
            }
            Err(err) => {
                tracing::debug!(error = %err, "updater tier 2 skipped/failed in prerelease fallback");
                err
            }
        };

        if let Some(info) = best_candidate {
            return finalize_check_outcome(&agent, &ua, info, current_version, true);
        }
        return Err(format!(
            "检查更新失败（已尝试 3 条通道）：\n1) {tier1_err}\n2) {tier2_err}\n3) {tier3_err}"
        ));
    }

    let tier1_err = match check_tier1_redirect(&agent, &ua, current_version) {
        Ok(info) => {
            return finalize_check_outcome(&agent, &ua, info, current_version, false);
        }
        Err(err) => {
            warn!(error = %err, "updater tier 1 failed");
            err
        }
    };

    let tier2_err = match check_tier2_cdn_json(&agent, &ua, current_version) {
        Ok(info) => {
            return finalize_check_outcome(&agent, &ua, info, current_version, false);
        }
        Err(err) => {
            warn!(error = %err, "updater tier 2 failed");
            err
        }
    };

    let tier3_err = match check_tier3_api_latest_then_list(
        &agent,
        &ua,
        current_version,
        false,
    ) {
        Ok(Some(info)) => {
            best_candidate = pick_higher_candidate(best_candidate, info);
            String::new()
        }
        Ok(None) => {
            if best_candidate.is_none() {
                return Ok(CheckOutcome::UpToDate);
            }
            String::new()
        }
        Err(err) => {
            warn!(error = %err, "updater tier 3 failed");
            err
        }
    };

    if let Some(info) = best_candidate {
        return finalize_check_outcome(
            &agent,
            &ua,
            info,
            current_version,
            false,
        );
    }

    Err(format!(
        "检查更新失败（已尝试 3 条通道）：\n1) {tier1_err}\n2) {tier2_err}\n3) {tier3_err}"
    ))
}

fn sha256_hex_file(path: &Path) -> Result<String, String> {
    let mut file = File::open(path).map_err(|err| format!("打开更新包失败: {err}"))?;
    let mut hasher = Sha256::new();
    let mut buf = [0u8; DOWNLOAD_CHUNK_BYTES];
    loop {
        let n = file
            .read(&mut buf)
            .map_err(|err| format!("读取更新包计算校验失败: {err}"))?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    let digest = hasher.finalize();
    let mut out = String::with_capacity(64);
    for byte in digest {
        out.push_str(&format!("{byte:02x}"));
    }
    Ok(out)
}

pub fn verify_file_sha256(path: &Path, expected_hex: &str) -> Result<(), String> {
    let expected = expected_hex.trim().to_ascii_lowercase();
    if expected.len() != 64 || !expected.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(format!("更新元数据中的 SHA-256 格式无效: {expected_hex}"));
    }
    let actual = sha256_hex_file(path)?;
    if actual != expected {
        return Err(format!(
            "SHA-256 校验不匹配（期望 {expected}，实际 {actual}）"
        ));
    }
    Ok(())
}

/// Validate zip integrity, entry count, uncompressed size cap, Zip Slip safety, and presence of
/// a non-empty root `WatchGame.exe`.
pub fn validate_update_zip(zip_path: &Path) -> Result<(), String> {
    let file = File::open(zip_path).map_err(|err| format!("无法打开更新包: {err}"))?;
    let mut archive =
        zip::ZipArchive::new(file).map_err(|err| format!("更新包不是有效 ZIP: {err}"))?;
    if archive.len() > MAX_UPDATE_ZIP_ENTRIES {
        return Err(format!(
            "更新包条目数超限 ({} > {MAX_UPDATE_ZIP_ENTRIES})",
            archive.len()
        ));
    }

    let mut total_uncompressed = 0u64;
    let mut found_exe = false;
    for i in 0..archive.len() {
        let entry = archive
            .by_index(i)
            .map_err(|err| format!("读取 ZIP 条目 #{i} 失败: {err}"))?;
        let Some(safe_path) = entry.enclosed_name() else {
            return Err(format!("更新包包含非法路径（疑似 Zip Slip）: {}", entry.name()));
        };
        total_uncompressed = total_uncompressed
            .checked_add(entry.size())
            .ok_or_else(|| "更新包声明大小溢出".to_string())?;
        if total_uncompressed > MAX_UPDATE_ZIP_BYTES {
            return Err(format!(
                "更新包解压大小超过上限 ({total_uncompressed} > {MAX_UPDATE_ZIP_BYTES})"
            ));
        }
        if !entry.is_dir() && entry.size() > 0 {
            let mut comps = safe_path.components();
            if let (Some(first), None) = (comps.next(), comps.next()) {
                if first
                    .as_os_str()
                    .to_string_lossy()
                    .eq_ignore_ascii_case("WatchGame.exe")
                {
                    found_exe = true;
                }
            }
        }
    }

    if !found_exe {
        return Err("更新包根目录缺少非空 WatchGame.exe".to_string());
    }
    Ok(())
}

pub fn download_and_verify_update_zip<F>(
    info: &UpdateInfo,
    cfg: &UpdateConfig,
    current_version: &str,
    cancel: &Arc<AtomicBool>,
    mut on_progress: F,
) -> Result<PathBuf, String>
where
    F: FnMut(u64, u64, f32),
{
    let url = info.download_url.trim();
    if url.is_empty() || !(url.starts_with("https://") || url.starts_with("http://")) {
        return Err("未找到有效的更新包下载地址".to_string());
    }

    let safe_ver = sanitize_filename_token(&info.version, "latest");
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    let zip_path = std::env::temp_dir().join(format!(
        "watchgame_update_{safe_ver}_{}_{stamp}.zip",
        std::process::id()
    ));
    let _ = fs::remove_file(&zip_path);

    let agent = build_ureq_agent(cfg, 15, 30)?;
    let resp = agent
        .get(url)
        .set("User-Agent", &user_agent(current_version))
        .call()
        .map_err(|err| format!("下载更新包请求失败: {err}"))?;

    let header_len = resp
        .header("content-length")
        .and_then(|v| v.parse::<u64>().ok())
        .unwrap_or(0);
    let total_bytes = info.size_bytes.max(header_len);
    if total_bytes > MAX_UPDATE_ZIP_BYTES {
        return Err(format!("更新包体积超过上限 ({total_bytes} bytes)"));
    }

    let mut reader = resp.into_reader();
    let mut file = File::create(&zip_path).map_err(|err| format!("创建临时更新包失败: {err}"))?;
    let mut buf = [0u8; DOWNLOAD_CHUNK_BYTES];
    let mut downloaded = 0u64;
    let started = Instant::now();
    let mut last_report = started;

    let download_res: Result<(), String> = (|| {
        loop {
            if cancel.load(AtomicOrdering::Acquire) {
                return Err("已取消下载".to_string());
            }
            let n = reader
                .read(&mut buf)
                .map_err(|err| format!("下载流读取失败: {err}"))?;
            if n == 0 {
                break;
            }
            downloaded = downloaded
                .checked_add(n as u64)
                .ok_or_else(|| "下载字节计数溢出".to_string())?;
            if downloaded > MAX_UPDATE_ZIP_BYTES {
                return Err(format!("更新包体积超过上限 ({MAX_UPDATE_ZIP_BYTES} bytes)"));
            }
            file.write_all(&buf[..n])
                .map_err(|err| format!("写入临时更新包失败: {err}"))?;

            let now = Instant::now();
            if now.duration_since(last_report) >= PROGRESS_INTERVAL {
                let elapsed_s = now.duration_since(started).as_secs_f32().max(0.001);
                let speed_kb_s = (downloaded as f32 / 1024.0) / elapsed_s;
                on_progress(downloaded, total_bytes.max(downloaded), speed_kb_s);
                last_report = now;
            }
        }
        file.sync_all()
            .map_err(|err| format!("刷新临时更新包失败: {err}"))?;
        Ok(())
    })();

    drop(file);
    if let Err(err) = download_res {
        let _ = fs::remove_file(&zip_path);
        return Err(err);
    }

    if let Some(expected_sha) = info.sha256.as_deref().filter(|s| !s.trim().is_empty()) {
        if let Err(err) = verify_file_sha256(&zip_path, expected_sha) {
            let _ = fs::remove_file(&zip_path);
            return Err(err);
        }
    }

    if let Err(err) = validate_update_zip(&zip_path) {
        let _ = fs::remove_file(&zip_path);
        return Err(err);
    }

    let elapsed_s = started.elapsed().as_secs_f32().max(0.001);
    let speed_kb_s = (downloaded as f32 / 1024.0) / elapsed_s;
    on_progress(downloaded, total_bytes.max(downloaded), speed_kb_s);
    Ok(zip_path)
}

pub(crate) fn format_updater_cmd_raw_arg(
    bat_path: &Path,
    parent_pid: u32,
    zip_path: &Path,
    app_dir: &Path,
    extract_dir: &Path,
) -> String {
    format!(
        "/c \"\"{}\" {} \"{}\" \"{}\" \"{}\"\"",
        bat_path.display(),
        parent_pid,
        zip_path.display(),
        app_dir.display(),
        extract_dir.display()
    )
}

pub(crate) fn generate_updater_batch_script() -> &'static str {
    concat!(
        "@echo off\r\n",
        "chcp 65001 >nul\r\n",
        "title WatchGame Auto Updater\r\n\r\n",
        "set OLD_PID=%~1\r\n",
        "set ZIP_FILE=%~2\r\n",
        "set TARGET_DIR=%~3\r\n",
        "set EXTRACT_DIR=%~4\r\n",
        "set LOG_FILE=%TEMP%\\watchgame_updater_last.log\r\n",
        "echo [WatchGame Updater] %DATE% %TIME% PID=%OLD_PID% TARGET=%TARGET_DIR% > \"%LOG_FILE%\"\r\n\r\n",
        "if \"%OLD_PID%\"==\"\" goto close_dir_procs\r\n",
        "if \"%OLD_PID%\"==\"0\" goto close_dir_procs\r\n",
        "set WAIT_COUNT=0\r\n",
        ":wait_pid\r\n",
        "if %WAIT_COUNT% geq 5 goto close_dir_procs\r\n",
        "set /a WAIT_COUNT+=1\r\n",
        "tasklist /fi \"PID eq %OLD_PID%\" 2>nul | findstr /i \"%OLD_PID%\" >nul\r\n",
        "if %ERRORLEVEL% equ 0 (\r\n",
        "    timeout /t 1 /nobreak >nul\r\n",
        "    goto wait_pid\r\n",
        ")\r\n",
        ":close_dir_procs\r\n",
        "set \"WG_TARGET_EXE=%TARGET_DIR%\\WatchGame.exe\"\r\n",
        "echo [WatchGame Updater] Closing residual processes for %WG_TARGET_EXE% >> \"%LOG_FILE%\"\r\n",
        "powershell.exe -NoProfile -NonInteractive -ExecutionPolicy Bypass -Command \"$t = [System.IO.Path]::GetFullPath($env:WG_TARGET_EXE); Get-Process -Name WatchGame -ErrorAction SilentlyContinue | Where-Object { $_.Path -and ([System.IO.Path]::GetFullPath($_.Path) -ieq $t) } | Stop-Process -Force -ErrorAction SilentlyContinue\" >> \"%LOG_FILE%\" 2>&1\r\n",
        "timeout /t 1 /nobreak >nul\r\n\r\n",
        "if exist \"%EXTRACT_DIR%\" rmdir /s /q \"%EXTRACT_DIR%\"\r\n",
        "mkdir \"%EXTRACT_DIR%\"\r\n",
        "tar.exe -xf \"%ZIP_FILE%\" -C \"%EXTRACT_DIR%\" >> \"%LOG_FILE%\" 2>&1\r\n",
        "if %ERRORLEVEL% neq 0 (\r\n",
        "    echo [WatchGame Updater] tar failed, falling back to Expand-Archive >> \"%LOG_FILE%\"\r\n",
        "    powershell.exe -NoProfile -NonInteractive -Command \"Expand-Archive -LiteralPath '%ZIP_FILE%' -DestinationPath '%EXTRACT_DIR%' -Force\" >> \"%LOG_FILE%\" 2>&1\r\n",
        ")\r\n\r\n",
        "if not exist \"%EXTRACT_DIR%\\WatchGame.exe\" (\r\n",
        "    echo [!] Missing WatchGame.exe in extracted archive >> \"%LOG_FILE%\"\r\n",
        "    exit /b 1\r\n",
        ")\r\n\r\n",
        "robocopy \"%EXTRACT_DIR%\" \"%TARGET_DIR%\" /E /XD \"data\" \"config\" \"logs\" /XF \"*.toml\" \"*.db*\" \"*.log\" \"portable.flag\" /R:5 /W:1 >> \"%LOG_FILE%\" 2>&1\r\n",
        "set RC=%ERRORLEVEL%\r\n",
        "echo [WatchGame Updater] robocopy RC=%RC% >> \"%LOG_FILE%\"\r\n",
        "if %RC% GEQ 8 (\r\n",
        "    echo [WatchGame Updater] Retry closing locked exe and copy /Y >> \"%LOG_FILE%\"\r\n",
        "    powershell.exe -NoProfile -NonInteractive -ExecutionPolicy Bypass -Command \"$t = [System.IO.Path]::GetFullPath($env:WG_TARGET_EXE); Get-Process -Name WatchGame -ErrorAction SilentlyContinue | Where-Object { $_.Path -and ([System.IO.Path]::GetFullPath($_.Path) -ieq $t) } | Stop-Process -Force -ErrorAction SilentlyContinue\" >> \"%LOG_FILE%\" 2>&1\r\n",
        "    timeout /t 1 /nobreak >nul\r\n",
        "    copy /Y \"%EXTRACT_DIR%\\WatchGame.exe\" \"%TARGET_DIR%\\WatchGame.exe\" >> \"%LOG_FILE%\" 2>&1\r\n",
        ")\r\n",
        "echo [WatchGame Updater] Relaunching %TARGET_DIR%\\WatchGame.exe >> \"%LOG_FILE%\"\r\n",
        "start \"\" explorer.exe \"%TARGET_DIR%\\WatchGame.exe\"\r\n",
        "rmdir /s /q \"%EXTRACT_DIR%\" 2>nul\r\n",
        "del \"%ZIP_FILE%\" 2>nul\r\n",
        "(goto) 2>nul & del \"%~f0\"\r\n",
    )
}

pub fn execute_updater_and_restart(zip_path: &Path, parent_pid: u32) -> Result<(), String> {
    if !zip_path.is_file() {
        return Err(format!("找不到已下载的更新包: {}", zip_path.display()));
    }
    let app_dir_raw = exe_dir();
    let app_dir_str = app_dir_raw
        .to_string_lossy()
        .trim_end_matches(['\\', '/'])
        .to_string();
    let app_dir = PathBuf::from(&app_dir_str);
    let need_elevate = !probe_dir_writable(&app_dir);

    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis();
    let temp = std::env::temp_dir();
    let extract_dir = temp.join(format!("watchgame_update_unpack_{stamp}"));
    let bat_path = temp.join(format!("watchgame_updater_{stamp}.bat"));

    fs::write(&bat_path, generate_updater_batch_script().as_bytes())
        .map_err(|err| format!("创建升级脚本失败: {err}"))?;

    let params = format_updater_cmd_raw_arg(&bat_path, parent_pid, zip_path, &app_dir, &extract_dir);
    if need_elevate {
        #[cfg(windows)]
        {
            use windows::core::PCWSTR;
            use windows::Win32::Foundation::{GetLastError, ERROR_CANCELLED};
            use windows::Win32::UI::Shell::{
                ShellExecuteExW, SEE_MASK_FLAG_NO_UI, SHELLEXECUTEINFOW,
            };
            use windows::Win32::UI::WindowsAndMessaging::SW_HIDE;

            let verb_w: Vec<u16> = "runas\0".encode_utf16().collect();
            let file_w: Vec<u16> = "cmd.exe\0".encode_utf16().collect();
            let params_w: Vec<u16> = params.encode_utf16().chain(std::iter::once(0)).collect();
            let mut sei = SHELLEXECUTEINFOW {
                cbSize: std::mem::size_of::<SHELLEXECUTEINFOW>() as u32,
                fMask: SEE_MASK_FLAG_NO_UI,
                lpVerb: PCWSTR(verb_w.as_ptr()),
                lpFile: PCWSTR(file_w.as_ptr()),
                lpParameters: PCWSTR(params_w.as_ptr()),
                nShow: SW_HIDE.0,
                ..Default::default()
            };
            if unsafe { ShellExecuteExW(&mut sei) }.is_err() {
                let _ = fs::remove_file(&bat_path);
                let err = unsafe { GetLastError() };
                return if err == ERROR_CANCELLED {
                    Err("安装目录需要管理员权限才能写入，您已取消 UAC 授权，更新未执行。".to_string())
                } else {
                    Err(format!("请求管理员权限执行升级脚本失败 (错误码 {})", err.0))
                };
            }
            info!(target = %app_dir.display(), "launched elevated updater script");
            return Ok(());
        }
    }

    let mut cmd = std::process::Command::new("cmd.exe");
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.raw_arg(&params);
        cmd.creation_flags(0x0800_0000);
    }
    #[cfg(not(windows))]
    {
        cmd.arg("/c")
            .arg(&bat_path)
            .arg(parent_pid.to_string())
            .arg(zip_path)
            .arg(&app_dir)
            .arg(&extract_dir);
    }
    cmd.spawn().map_err(|err| {
        let _ = fs::remove_file(&bat_path);
        format!("启动外部升级脚本失败 (cmd.exe): {err}")
    })?;
    info!(target = %app_dir.display(), "launched updater script");
    Ok(())
}

/// Thread-safe update state machine owned by the daemon.
pub struct UpdateManager {
    current_version: String,
    is_portable: bool,
    status: Arc<Mutex<UpdateStatus>>,
    cancel_download: Arc<AtomicBool>,
}

impl UpdateManager {
    pub fn new(current_version: impl Into<String>, is_portable: bool) -> Self {
        Self {
            current_version: current_version.into(),
            is_portable,
            status: Arc::new(Mutex::new(UpdateStatus::Idle)),
            cancel_download: Arc::new(AtomicBool::new(false)),
        }
    }

    pub fn snapshot(&self) -> UpdateStateSnapshot {
        let status = self.status.lock().unwrap_or_else(|e| e.into_inner()).clone();
        UpdateStateSnapshot {
            current_version: self.current_version.clone(),
            is_portable: self.is_portable,
            status,
        }
    }

    pub fn cancel_active(&self) {
        self.cancel_download.store(true, AtomicOrdering::Release);
    }

    pub fn start_check(&self, cfg: UpdateConfig) -> UpdateStateSnapshot {
        {
            let mut guard = self.status.lock().unwrap_or_else(|e| e.into_inner());
            if matches!(
                *guard,
                UpdateStatus::Checking | UpdateStatus::Downloading { .. } | UpdateStatus::Applying
            ) {
                return UpdateStateSnapshot {
                    current_version: self.current_version.clone(),
                    is_portable: self.is_portable,
                    status: guard.clone(),
                };
            }
            *guard = UpdateStatus::Checking;
        }

        let status = Arc::clone(&self.status);
        let current_version = self.current_version.clone();
        let spawn_res = thread::Builder::new()
            .name("wg-update-check".to_string())
            .spawn(move || {
                let next = match check_for_updates(&cfg, &current_version) {
                    Ok(CheckOutcome::UpToDate) => UpdateStatus::UpToDate {
                        checked_at_unix: Utc::now().timestamp(),
                    },
                    Ok(CheckOutcome::UpdateAvailable(info)) => UpdateStatus::Available(*info),
                    Err(err) => UpdateStatus::Error(err),
                };
                *status.lock().unwrap_or_else(|e| e.into_inner()) = next;
            });

        if let Err(err) = spawn_res {
            let mut guard = self.status.lock().unwrap_or_else(|e| e.into_inner());
            *guard = UpdateStatus::Error(format!("启动更新检查线程失败: {err}"));
        }
        self.snapshot()
    }

    pub fn start_download(&self, cfg: UpdateConfig) -> Result<UpdateStateSnapshot, String> {
        let info = {
            let mut guard = self.status.lock().unwrap_or_else(|e| e.into_inner());
            match &*guard {
                UpdateStatus::Available(info) => {
                    let cloned = info.clone();
                    self.cancel_download.store(false, AtomicOrdering::Release);
                    *guard = UpdateStatus::Downloading {
                        version: cloned.version.clone(),
                        downloaded_bytes: 0,
                        total_bytes: cloned.size_bytes,
                        speed_kb_s: 0.0,
                    };
                    cloned
                }
                UpdateStatus::Downloading { .. } => {
                    return Ok(UpdateStateSnapshot {
                        current_version: self.current_version.clone(),
                        is_portable: self.is_portable,
                        status: guard.clone(),
                    });
                }
                _ => return Err("当前没有可供下载的更新版本".to_string()),
            }
        };

        let status = Arc::clone(&self.status);
        let cancel = Arc::clone(&self.cancel_download);
        let current_version = self.current_version.clone();
        let ver_for_progress = info.version.clone();

        let spawn_res = thread::Builder::new()
            .name("wg-update-download".to_string())
            .spawn(move || {
                let res = download_and_verify_update_zip(
                    &info,
                    &cfg,
                    &current_version,
                    &cancel,
                    |downloaded_bytes, total_bytes, speed_kb_s| {
                        let mut guard = status.lock().unwrap_or_else(|e| e.into_inner());
                        if matches!(*guard, UpdateStatus::Downloading { .. }) {
                            *guard = UpdateStatus::Downloading {
                                version: ver_for_progress.clone(),
                                downloaded_bytes,
                                total_bytes,
                                speed_kb_s,
                            };
                        }
                    },
                );

                let mut guard = status.lock().unwrap_or_else(|e| e.into_inner());
                *guard = match res {
                    Ok(zip_path) => UpdateStatus::ReadyToInstall {
                        info,
                        zip_path: zip_path.to_string_lossy().to_string(),
                    },
                    Err(err) if cancel.load(AtomicOrdering::Acquire) || err == "已取消下载" => {
                        UpdateStatus::Available(info)
                    }
                    Err(err) => UpdateStatus::Error(err),
                };
            });

        if let Err(err) = spawn_res {
            let mut guard = self.status.lock().unwrap_or_else(|e| e.into_inner());
            *guard = UpdateStatus::Error(format!("启动更新下载线程失败: {err}"));
            return Err(format!("启动更新下载线程失败: {err}"));
        }

        Ok(self.snapshot())
    }

    pub fn cancel_download(&self) -> UpdateStateSnapshot {
        self.cancel_download.store(true, AtomicOrdering::Release);
        self.snapshot()
    }

    pub fn apply_downloaded(&self, current_pid: u32) -> Result<UpdateStateSnapshot, String> {
        let (info, zip_path) = {
            let mut guard = self.status.lock().unwrap_or_else(|e| e.into_inner());
            match &*guard {
                UpdateStatus::ReadyToInstall { info, zip_path } => {
                    let pair = (info.clone(), PathBuf::from(zip_path));
                    *guard = UpdateStatus::Applying;
                    pair
                }
                _ => return Err("当前没有已完成下载、可安装的更新包".to_string()),
            }
        };

        if let Err(err) = execute_updater_and_restart(&zip_path, current_pid) {
            let mut guard = self.status.lock().unwrap_or_else(|e| e.into_inner());
            *guard = UpdateStatus::ReadyToInstall {
                info,
                zip_path: zip_path.to_string_lossy().to_string(),
            };
            return Err(err);
        }
        Ok(self.snapshot())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use zip::write::SimpleFileOptions;

    fn unique_temp_path(name: &str) -> PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        std::env::temp_dir().join(format!("wg_updater_test_{}_{nanos}_{name}", std::process::id()))
    }

    fn write_test_zip(path: &Path, entries: &[(&str, &[u8])]) {
        let file = File::create(path).expect("create test zip");
        let mut writer = zip::ZipWriter::new(file);
        let opts = SimpleFileOptions::default();
        for (name, data) in entries {
            writer.start_file(*name, opts).expect("start zip entry");
            writer.write_all(data).expect("write zip entry");
        }
        writer.finish().expect("finish zip");
    }

    #[test]
    fn compare_semver_enforces_full_prerelease_order() {
        let ordered = [
            "1.0.0-1",
            "1.0.0-alpha",
            "1.0.0-alpha.1",
            "1.0.0-beta",
            "1.0.0-beta.2",
            "1.0.0-beta.10",
            "1.0.0-rc.1",
            "1.0.0",
            "1.0.1",
            "1.1.0-beta",
            "1.1.0",
        ];
        for i in 0..ordered.len() {
            assert_eq!(compare_semver(ordered[i], ordered[i]), Ordering::Equal);
            for j in (i + 1)..ordered.len() {
                assert_eq!(
                    compare_semver(ordered[i], ordered[j]),
                    Ordering::Less,
                    "expected {} < {}",
                    ordered[i],
                    ordered[j]
                );
                assert_eq!(
                    compare_semver(ordered[j], ordered[i]),
                    Ordering::Greater,
                    "expected {} > {}",
                    ordered[j],
                    ordered[i]
                );
            }
        }
        assert_eq!(compare_semver("v1.0.0-beta", "1.0.0-beta"), Ordering::Equal);
        assert_eq!(
            compare_semver("1.0.0-beta+build.1", "1.0.0-beta+build.9"),
            Ordering::Equal
        );
    }

    #[test]
    fn parse_version_json_supports_bom_sha256_and_prerelease_filter() {
        let json = "\u{feff}{\
            \"version\":\"1.0.0-beta.2\",\
            \"tagName\":\"v1.0.0-beta.2\",\
            \"zipName\":\"WatchGame-v1.0.0-beta.2-windows-x64.zip\",\
            \"zipUrl\":\"https://example.com/wg.zip\",\
            \"sha256\":\"ABCDEF0123456789ABCDEF0123456789ABCDEF0123456789ABCDEF0123456789\",\
            \"sizeBytes\":42,\
            \"notes\":\"beta 2\",\
            \"prerelease\":true\
        }";

        match parse_version_json(json, "1.0.0-beta", true) {
            Ok(CheckOutcome::UpdateAvailable(info)) => {
                assert_eq!(info.version, "1.0.0-beta.2");
                assert_eq!(info.tag_name, "v1.0.0-beta.2");
                assert_eq!(info.asset_name, "WatchGame-v1.0.0-beta.2-windows-x64.zip");
                assert_eq!(info.download_url, "https://example.com/wg.zip");
                assert_eq!(
                    info.sha256.as_deref(),
                    Some("abcdef0123456789abcdef0123456789abcdef0123456789abcdef0123456789")
                );
                assert!(info.is_prerelease);
                assert!(info.has_update);
            }
            other => panic!("unexpected result: {other:?}"),
        }

        // Hidden when include_prerelease is false.
        assert_eq!(
            parse_version_json(json, "0.9.0", false),
            Ok(CheckOutcome::UpToDate)
        );
        // Same version is up to date.
        assert_eq!(
            parse_version_json(json, "1.0.0-beta.2", true),
            Ok(CheckOutcome::UpToDate)
        );
        // Release beats beta.
        let stable = r#"{"version":"1.0.0","tagName":"v1.0.0","prerelease":false}"#;
        assert!(matches!(
            parse_version_json(stable, "1.0.0-beta", false),
            Ok(CheckOutcome::UpdateAvailable(_))
        ));
        assert!(parse_version_json("{}", "1.0.0-beta", true).is_err());
    }

    #[test]
    fn select_best_release_filters_draft_and_prerelease() {
        let items = vec![
            serde_json::json!({"tag_name":"v2.0.0","draft":true,"prerelease":false,"assets":[]}),
            serde_json::json!({"tag_name":"v1.0.0-beta.2","draft":false,"prerelease":true,"assets":[{"name":"WatchGame-v1.0.0-beta.2-windows-x64.zip","size":10,"browser_download_url":"https://example.com/b2.zip","digest":"sha256:0000000000000000000000000000000000000000000000000000000000000000"}]}),
            serde_json::json!({"tag_name":"v1.0.0-beta","draft":false,"prerelease":true,"assets":[]}),
            serde_json::json!({"tag_name":"v0.9.0","draft":false,"prerelease":false,"assets":[]}),
        ];

        let with_pre = select_best_release_from_api_list(&items, "1.0.0-beta", true)
            .expect("expected release");
        assert_eq!(with_pre.version, "1.0.0-beta.2");
        assert!(with_pre.has_update);
        assert_eq!(
            with_pre.sha256.as_deref(),
            Some("0000000000000000000000000000000000000000000000000000000000000000")
        );

        let stable_only = select_best_release_from_api_list(&items, "1.0.0-beta", false)
            .expect("expected stable release");
        assert_eq!(stable_only.version, "0.9.0");
        assert!(!stable_only.has_update);
    }

    #[test]
    fn validate_zip_rejects_zip_slip_and_missing_exe_and_checks_sha256() {
        let valid_zip = unique_temp_path("valid.zip");
        write_test_zip(
            &valid_zip,
            &[("WatchGame.exe", b"MZ-test"), ("portable.flag", b"")],
        );
        assert!(validate_update_zip(&valid_zip).is_ok());

        let actual_sha = sha256_hex_file(&valid_zip).expect("hash valid zip");
        assert!(verify_file_sha256(&valid_zip, &actual_sha.to_ascii_uppercase()).is_ok());
        assert!(verify_file_sha256(
            &valid_zip,
            "ffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffff"
        )
        .is_err());

        let slip_zip = unique_temp_path("slip.zip");
        write_test_zip(
            &slip_zip,
            &[("WatchGame.exe", b"MZ"), ("../evil.txt", b"boom")],
        );
        assert!(validate_update_zip(&slip_zip).is_err());

        let no_exe_zip = unique_temp_path("noexe.zip");
        write_test_zip(&no_exe_zip, &[("sub/WatchGame.exe", b"MZ")]);
        assert!(validate_update_zip(&no_exe_zip).is_err());

        let _ = fs::remove_file(&valid_zip);
        let _ = fs::remove_file(&slip_zip);
        let _ = fs::remove_file(&no_exe_zip);
    }

    #[test]
    fn batch_script_and_cmd_args_enforce_safety_rules() {
        let bat = generate_updater_batch_script();
        assert!(bat.contains("WAIT_COUNT"));
        assert!(bat.contains("geq 5"));
        assert!(bat.contains("WG_TARGET_EXE"));
        assert!(bat.contains("/XD \"data\" \"config\" \"logs\""));
        assert!(bat.contains("/XF \"*.toml\" \"*.db*\" \"*.log\" \"portable.flag\""));
        assert!(bat.contains("tar.exe -xf"));
        assert!(bat.contains("Expand-Archive"));
        assert!(bat.contains("start \"\" explorer.exe \"%TARGET_DIR%\\WatchGame.exe\""));
        assert!(!bat.to_ascii_lowercase().contains("taskkill /im"));

        let arg = format_updater_cmd_raw_arg(
            Path::new(r"C:\Temp Dir\updater.bat"),
            1234,
            Path::new(r"C:\Temp Dir\WatchGame.zip"),
            Path::new(r"D:\Apps\WatchGame"),
            Path::new(r"C:\Temp Dir\unpack"),
        );
        assert_eq!(
            arg,
            r#"/c ""C:\Temp Dir\updater.bat" 1234 "C:\Temp Dir\WatchGame.zip" "D:\Apps\WatchGame" "C:\Temp Dir\unpack"""#
        );
    }
}
