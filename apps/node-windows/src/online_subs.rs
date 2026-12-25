//! Online Chinese subtitle search & download (zero-key Xunlei primary + optional Assrt token).

use crate::media;
use serde::Serialize;
use serde_json::Value;
use std::collections::HashSet;
use std::net::IpAddr;
use std::process::Command;
use sub_core::{calibrate_subtitles, export_srt_utf8_bom, parse_srt};
use sub_translate::winhttp_client::http_request;

#[cfg(windows)]
use std::os::windows::process::CommandExt;

#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct OnlineSubtitleItem {
    pub id: String,
    pub source: String,
    pub title: String,
    pub language_label: String,
    pub ext: String,
    pub download_url: String,
    pub is_bilingual: bool,
    pub is_zh: bool,
    pub score: i32,
    pub duration_ms: u64,
}

fn new_hidden_cmd(program: &str) -> Command {
    let mut cmd = Command::new(program);
    #[cfg(windows)]
    cmd.creation_flags(CREATE_NO_WINDOW);
    cmd
}

fn percent_encode_query(s: &str) -> String {
    let mut out = String::with_capacity(s.len() * 2);
    for b in s.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(b as char);
            }
            b' ' => out.push_str("%20"),
            _ => out.push_str(&format!("%{:02X}", b)),
        }
    }
    out
}

fn strip_brackets(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut depth_sq = 0usize;
    let mut depth_pa = 0usize;
    for ch in input.chars() {
        match ch {
            '[' => depth_sq += 1,
            ']' => {
                if depth_sq > 0 {
                    depth_sq -= 1;
                }
                out.push(' ');
            }
            '(' => depth_pa += 1,
            ')' => {
                if depth_pa > 0 {
                    depth_pa -= 1;
                }
                out.push(' ');
            }
            _ if depth_sq == 0 && depth_pa == 0 => out.push(ch),
            _ => {}
        }
    }
    out
}

fn extract_episode_tag(lower: &str) -> Option<(u32, u32)> {
    let bytes = lower.as_bytes();
    let len = bytes.len();

    // Match S01E04 / s2e1
    let mut i = 0;
    while i + 3 < len {
        let prev_ok = i == 0 || !bytes[i - 1].is_ascii_alphanumeric();
        if prev_ok && bytes[i] == b's' {
            let mut j = i + 1;
            let mut s_val: u32 = 0;
            let mut s_digits = 0;
            while j < len && bytes[j].is_ascii_digit() && s_digits < 2 {
                s_val = s_val * 10 + (bytes[j] - b'0') as u32;
                j += 1;
                s_digits += 1;
            }
            if s_digits > 0 && j < len && bytes[j] == b'e' {
                j += 1;
                let mut e_val: u32 = 0;
                let mut e_digits = 0;
                while j < len && bytes[j].is_ascii_digit() && e_digits < 3 {
                    e_val = e_val * 10 + (bytes[j] - b'0') as u32;
                    j += 1;
                    e_digits += 1;
                }
                let next_ok = j >= len || !bytes[j].is_ascii_alphanumeric();
                if e_digits > 0 && next_ok && s_val > 0 && e_val > 0 {
                    return Some((s_val, e_val));
                }
            }
        }
        i += 1;
    }

    // Match 2x01 / 01x04
    let mut i = 0;
    while i + 2 < len {
        let prev_ok = i == 0 || !bytes[i - 1].is_ascii_alphanumeric();
        if prev_ok && bytes[i].is_ascii_digit() {
            let mut j = i;
            let mut s_val: u32 = 0;
            let mut s_digits = 0;
            while j < len && bytes[j].is_ascii_digit() && s_digits < 2 {
                s_val = s_val * 10 + (bytes[j] - b'0') as u32;
                j += 1;
                s_digits += 1;
            }
            if s_digits > 0 && j < len && bytes[j] == b'x' {
                j += 1;
                let mut e_val: u32 = 0;
                let mut e_digits = 0;
                while j < len && bytes[j].is_ascii_digit() && e_digits < 3 {
                    e_val = e_val * 10 + (bytes[j] - b'0') as u32;
                    j += 1;
                    e_digits += 1;
                }
                let next_ok = j >= len || !bytes[j].is_ascii_alphanumeric();
                if e_digits > 0 && next_ok && s_val > 0 && s_val <= 30 && e_val > 0 && e_val <= 200 {
                    return Some((s_val, e_val));
                }
            }
        }
        i += 1;
    }
    None
}

fn is_noise_token(tok: &str) -> bool {
    let t = tok.to_ascii_lowercase();
    if t.is_empty() {
        return true;
    }
    matches!(
        t.as_str(),
        "1080p"
            | "2160p"
            | "720p"
            | "480p"
            | "4k"
            | "uhd"
            | "web"
            | "web-dl"
            | "webdl"
            | "webrip"
            | "bluray"
            | "bdrip"
            | "remux"
            | "hdtv"
            | "h264"
            | "h265"
            | "x264"
            | "x265"
            | "hevc"
            | "av1"
            | "10bit"
            | "8bit"
            | "hdr"
            | "hdr10"
            | "hdr10+"
            | "dv"
            | "dolby"
            | "vision"
            | "amzn"
            | "nf"
            | "netflix"
            | "atvp"
            | "dsnp"
            | "max"
            | "hulu"
            | "ddp"
            | "ddp5"
            | "ddp5.1"
            | "dd5.1"
            | "ac3"
            | "aac"
            | "eac3"
            | "atmos"
            | "dts"
            | "dts-hd"
            | "truehd"
            | "flac"
            | "6ch"
            | "proper"
            | "repack"
            | "extended"
            | "uncut"
            | "ita"
            | "eng"
            | "multi"
            | "dual"
    ) || t.starts_with("h264-")
        || t.starts_with("h265-")
        || t.starts_with("x264-")
        || t.starts_with("x265-")
        || t.starts_with("hevc-")
        || t.starts_with("web-")
        || t.starts_with("ddp")
}

/// Cleans a raw video filename or manual query into 1–2 concise search queries
/// and an optional normalized episode tag like `"s01e04"`.
pub fn build_search_queries(raw: &str) -> (Vec<String>, Option<String>) {
    let base_name = raw
        .rsplit(['/', '\\'])
        .next()
        .unwrap_or(raw)
        .trim();

    let lower_full = base_name.to_ascii_lowercase();
    let mut stem = base_name;
    for ext in [".mkv", ".mp4", ".avi", ".mov", ".ts", ".m2ts", ".webm", ".wmv", ".srt", ".ass"] {
        if lower_full.ends_with(ext) && base_name.len() > ext.len() {
            stem = &base_name[..base_name.len() - ext.len()];
            break;
        }
    }

    let debracketed = strip_brackets(stem);
    let ep = extract_episode_tag(&debracketed.to_ascii_lowercase());
    let ep_str = ep.map(|(s, e)| format!("s{:02}e{:02}", s, e));

    let normalized = debracketed.replace(['.', '_', '-'], " ");
    let mut core_tokens: Vec<String> = Vec::new();
    for tok in normalized.split_whitespace() {
        let lower_tok = tok.to_ascii_lowercase();
        if let Some((s, e)) = ep {
            if extract_episode_tag(&lower_tok) == Some((s, e)) {
                break;
            }
        }
        if is_noise_token(&lower_tok) {
            if !core_tokens.is_empty() {
                break;
            }
            continue;
        }
        // Strip release group markers like `h264-cakes` that slipped past split.
        if lower_tok == "h" && tok.len() == 1 {
            // Check e.g. `h 264`
            continue;
        }
        if lower_tok == "264" || lower_tok == "265" || lower_tok == "5" || lower_tok == "1" {
            if !core_tokens.is_empty() {
                continue;
            }
        }
        core_tokens.push(tok.to_string());
    }

    let core = core_tokens.join(" ").trim().to_string();
    let mut queries = Vec::new();
    if let (false, Some(ref ep_tag)) = (core.is_empty(), &ep_str) {
        let ep_upper = ep_tag.to_ascii_uppercase();
        queries.push(format!("{} {}", core, ep_upper));
        queries.push(core.clone());
    } else if !core.is_empty() {
        queries.push(core);
    } else if !stem.trim().is_empty() {
        queries.push(stem.trim().to_string());
    }

    queries.dedup();
    (queries, ep_str)
}

/// Strict SSRF & scheme guard for online subtitle downloads: HTTPS only, public hosts only.
pub fn validate_public_https_url(url: &str) -> Result<(), String> {
    let trimmed = url.trim();
    if trimmed.is_empty() || trimmed.bytes().any(|b| b <= 0x20 || b == 0x7F) {
        return Err("无效的字幕下载 URL".to_string());
    }
    let Some(rest) = trimmed.strip_prefix("https://") else {
        return Err("出于安全考虑，仅允许下载 HTTPS 在线字幕".to_string());
    };
    let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
    if authority.is_empty() {
        return Err("字幕 URL 缺少主机名".to_string());
    }
    // Strip optional userinfo or port
    let host_port = authority.rsplit('@').next().unwrap_or(authority);
    let host = if host_port.starts_with('[') {
        host_port
            .trim_start_matches('[')
            .split(']')
            .next()
            .unwrap_or("")
    } else {
        host_port.split(':').next().unwrap_or("")
    };
    let host_lower = host.trim().to_ascii_lowercase();
    if host_lower.is_empty()
        || host_lower == "localhost"
        || host_lower.ends_with(".local")
        || host_lower.ends_with(".localhost")
    {
        return Err("拒绝访问本机或内网地址".to_string());
    }

    if let Ok(ip) = host_lower.parse::<IpAddr>() {
        let blocked = match ip {
            IpAddr::V4(v4) => {
                let oct = v4.octets();
                v4.is_loopback()
                    || v4.is_private()
                    || v4.is_link_local()
                    || v4.is_unspecified()
                    || v4.is_multicast()
                    || oct[0] == 0
                    || (oct[0] == 100 && (oct[1] & 0xC0) == 64)
            }
            IpAddr::V6(v6) => {
                let seg0 = v6.segments()[0];
                v6.is_loopback()
                    || v6.is_unspecified()
                    || v6.is_multicast()
                    || (seg0 & 0xFE00) == 0xFC00
                    || (seg0 & 0xFFC0) == 0xFE80
            }
        };
        if blocked {
            return Err("拒绝下载指向私网或本机 IP 的字幕 URL".to_string());
        }
    }
    Ok(())
}

fn classify_zh_and_bilingual(title: &str, languages_joined: &str) -> (bool, bool, String) {
    let combined = format!("{} {}", languages_joined, title).to_ascii_lowercase();
    let has_bi_hint = combined.contains("简体&英语")
        || combined.contains("繁体&英语")
        || combined.contains("中英")
        || combined.contains("简英")
        || combined.contains("繁英")
        || combined.contains("双语")
        || combined.contains("chs&eng")
        || combined.contains("chs.eng")
        || combined.contains("cht&eng")
        || combined.contains("eng&chs")
        || combined.contains("en&chs")
        || combined.contains("en.chs")
        || combined.contains("chs_eng")
        || combined.contains("bilingual");
    if has_bi_hint {
        let label = if combined.contains("繁体") || combined.contains("繁英") || combined.contains("cht") {
            "繁英双语"
        } else {
            "简英双语"
        };
        return (true, true, label.to_string());
    }

    let has_simp = combined.contains("简体")
        || combined.contains("简中")
        || combined.contains("chs")
        || combined.contains("zh-cn")
        || combined.contains("中文")
        || combined.contains(".chi.")
        || combined.contains("chi.srt");
    if has_simp {
        return (true, false, "简体中文".to_string());
    }

    let has_trad = combined.contains("繁体") || combined.contains("繁中") || combined.contains("cht") || combined.contains("zh-tw");
    if has_trad {
        return (true, false, "繁体中文".to_string());
    }

    if combined.contains("英语") || combined.contains("english") || combined.contains(".eng.") {
        return (false, false, "英文".to_string());
    }
    (false, false, "未知语言".to_string())
}

fn score_candidate(
    title: &str,
    simple_name: &str,
    ext: &str,
    is_zh: bool,
    is_bilingual: bool,
    is_trad: bool,
    target_ep: Option<(u32, u32)>,
) -> i32 {
    let mut score = 0i32;
    let combined_lower = format!("{} {}", title, simple_name).to_ascii_lowercase();

    if let Some((ts, te)) = target_ep {
        match extract_episode_tag(&combined_lower) {
            Some((cs, ce)) if cs == ts && ce == te => score += 80,
            Some(_) => score -= 120,
            None => {}
        }
    }

    if is_bilingual {
        score += 60;
    } else if is_zh {
        score += if is_trad { 30 } else { 45 };
    }

    if combined_lower.contains("forced") || combined_lower.contains("特效") {
        score -= 60;
    }

    match ext.to_ascii_lowercase().as_str() {
        "srt" => score += 12,
        "ass" | "ssa" => score += 6,
        "vtt" => score += 4,
        _ => {}
    }

    score
}

fn parse_xunlei_items(json: &Value, target_ep: Option<(u32, u32)>) -> Vec<OnlineSubtitleItem> {
    let Some(arr) = json.get("data").and_then(Value::as_array) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for entry in arr {
        let url = entry.get("url").and_then(Value::as_str).unwrap_or("").trim();
        if url.is_empty() || validate_public_https_url(url).is_err() {
            continue;
        }
        let raw_ext = entry
            .get("ext")
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim()
            .trim_start_matches('.')
            .to_ascii_lowercase();
        let ext = match raw_ext.as_str() {
            "srt" | "ass" | "ssa" | "vtt" => raw_ext,
            _ => continue,
        };
        let title = entry
            .get("name")
            .and_then(Value::as_str)
            .filter(|s| !s.trim().is_empty())
            .or_else(|| entry.get("simple_name").and_then(Value::as_str))
            .unwrap_or("字幕")
            .trim()
            .to_string();
        let simple_name = entry
            .get("simple_name")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        let langs_joined = entry
            .get("languages")
            .and_then(Value::as_array)
            .map(|list| {
                list.iter()
                    .filter_map(Value::as_str)
                    .collect::<Vec<_>>()
                    .join(" ")
            })
            .unwrap_or_default();

        let (is_zh, is_bilingual, language_label) =
            classify_zh_and_bilingual(&format!("{} {}", title, simple_name), &langs_joined);
        let is_trad = language_label.contains("繁");
        let score = score_candidate(&title, &simple_name, &ext, is_zh, is_bilingual, is_trad, target_ep);
        let id = entry
            .get("cid")
            .or_else(|| entry.get("gcid"))
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .unwrap_or(url)
            .to_string();
        let duration_ms = entry.get("duration").and_then(Value::as_u64).unwrap_or(0);

        out.push(OnlineSubtitleItem {
            id,
            source: "xunlei".to_string(),
            title,
            language_label,
            ext,
            download_url: url.to_string(),
            is_bilingual,
            is_zh,
            score,
            duration_ms,
        });
    }
    out
}

fn search_xunlei(query: &str, target_ep: Option<(u32, u32)>) -> Vec<OnlineSubtitleItem> {
    let url = format!(
        "https://api-shoulei-ssl.xunlei.com/oracle/subtitle?name={}",
        percent_encode_query(query)
    );
    let Ok(resp) = http_request("GET", &url, &[("User-Agent", "LiveSub/0.5")], None, 10_000) else {
        return Vec::new();
    };
    if !(200..300).contains(&resp.status) {
        return Vec::new();
    }
    let Ok(json) = serde_json::from_str::<Value>(&resp.body) else {
        return Vec::new();
    };
    parse_xunlei_items(&json, target_ep)
}

fn search_assrt(query: &str, token: &str, target_ep: Option<(u32, u32)>) -> Vec<OnlineSubtitleItem> {
    let url = format!(
        "https://api.assrt.net/v1/sub/search?token={}&q={}&cnt=8&no_muxer=1",
        percent_encode_query(token),
        percent_encode_query(query)
    );
    let Ok(resp) = http_request("GET", &url, &[("User-Agent", "LiveSub/0.5")], None, 10_000) else {
        return Vec::new();
    };
    if !(200..300).contains(&resp.status) {
        return Vec::new();
    }
    let Ok(json) = serde_json::from_str::<Value>(&resp.body) else {
        return Vec::new();
    };
    let Some(subs) = json.pointer("/sub/subs").and_then(Value::as_array) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for s in subs {
        let Some(id_num) = s.get("id").and_then(Value::as_u64) else {
            continue;
        };
        let title = s
            .get("native_name")
            .and_then(Value::as_str)
            .filter(|v| !v.trim().is_empty())
            .or_else(|| s.get("videoname").and_then(Value::as_str))
            .unwrap_or("伪射手字幕")
            .trim()
            .to_string();
        let subtype = s.get("subtype").and_then(Value::as_str).unwrap_or("srt");
        let ext = if subtype.to_ascii_lowercase().contains("ass") {
            "ass"
        } else {
            "srt"
        };
        let lang_desc = s
            .pointer("/lang/desc")
            .and_then(Value::as_str)
            .unwrap_or("");
        let (is_zh, is_bilingual, language_label) =
            classify_zh_and_bilingual(&title, lang_desc);
        let is_trad = language_label.contains("繁");
        let score = score_candidate(&title, lang_desc, ext, is_zh, is_bilingual, is_trad, target_ep) + 5;
        out.push(OnlineSubtitleItem {
            id: format!("assrt-{}", id_num),
            source: "assrt".to_string(),
            title,
            language_label,
            ext: ext.to_string(),
            download_url: format!("assrt://{}", id_num),
            is_bilingual,
            is_zh,
            score,
            duration_ms: 0,
        });
    }
    out
}

pub fn search_online_subtitles(
    raw_query: &str,
    assrt_token: Option<&str>,
) -> (Vec<String>, Vec<OnlineSubtitleItem>) {
    let (queries, ep_str) = build_search_queries(raw_query);
    let target_ep = ep_str.as_deref().and_then(extract_episode_tag);
    let mut items = Vec::new();
    let mut seen_urls = HashSet::new();

    for q in &queries {
        for item in search_xunlei(q, target_ep) {
            if seen_urls.insert(item.download_url.clone()) {
                items.push(item);
            }
        }
        if let Some(tok) = assrt_token.map(str::trim).filter(|s| !s.is_empty()) {
            for item in search_assrt(q, tok, target_ep) {
                if seen_urls.insert(item.download_url.clone()) {
                    items.push(item);
                }
            }
        }
        // If the first episode-specific query already yielded strong Chinese/bilingual matches, skip broader fallback.
        if items.iter().filter(|i| i.is_zh && i.score >= 80).count() >= 3 {
            break;
        }
    }

    items.sort_by(|a, b| b.score.cmp(&a.score).then_with(|| a.title.cmp(&b.title)));
    items.truncate(20);
    (queries, items)
}

fn resolve_assrt_download_url(id_str: &str, token: &str) -> Result<(String, String), String> {
    let clean_id = id_str.trim();
    if clean_id.is_empty() || !clean_id.bytes().all(|b| b.is_ascii_digit()) {
        return Err("无效的 Assrt 字幕 ID".to_string());
    }
    let url = format!(
        "https://api.assrt.net/v1/sub/detail?token={}&id={}",
        percent_encode_query(token),
        clean_id
    );
    let resp = http_request("GET", &url, &[("User-Agent", "LiveSub/0.5")], None, 12_000)?;
    if !(200..300).contains(&resp.status) {
        return Err(format!("查询 Assrt 详情失败 HTTP {}", resp.status));
    }
    let json: Value = serde_json::from_str(&resp.body).map_err(|e| format!("解析 Assrt 响应失败: {}", e))?;
    let sub = json
        .pointer("/sub/subs/0")
        .ok_or_else(|| "Assrt 未返回字幕详情".to_string())?;
    if let Some(filelist) = sub.get("filelist").and_then(Value::as_array) {
        // Prefer `.srt` / `.ass` inside filelist
        let mut chosen: Option<(String, String)> = None;
        for f in filelist {
            let fname = f.get("f").and_then(Value::as_str).unwrap_or("").to_ascii_lowercase();
            let furl = f.get("url").and_then(Value::as_str).unwrap_or("").trim();
            if furl.is_empty() {
                continue;
            }
            if fname.ends_with(".srt") {
                chosen = Some((furl.to_string(), "srt".to_string()));
                break;
            }
            if chosen.is_none() && (fname.ends_with(".ass") || fname.ends_with(".ssa") || fname.ends_with(".vtt")) {
                let ext = fname.rsplit('.').next().unwrap_or("ass").to_string();
                chosen = Some((furl.to_string(), ext));
            }
        }
        if let Some(pair) = chosen {
            return Ok(pair);
        }
    }
    let fallback_url = sub
        .get("url")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim()
        .to_string();
    if fallback_url.is_empty() {
        return Err("该条 Assrt 字幕暂无直链（可能是压缩包格式，请换其他条目）".to_string());
    }
    Ok((fallback_url, "srt".to_string()))
}

/// Downloads an online subtitle, converts encodings/formats to UTF-8 BOM SRT,
/// and returns `(utf8_bom_srt_bytes, cue_count)`.
pub fn download_online_subtitle(
    raw_url: &str,
    ext: &str,
    assrt_token: Option<&str>,
) -> Result<(Vec<u8>, usize), String> {
    let (final_url, final_ext) = if let Some(id_str) = raw_url.trim().strip_prefix("assrt://") {
        let tok = assrt_token
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| "需要配置 Assrt Token 才能下载伪射手字幕".to_string())?;
        resolve_assrt_download_url(id_str, tok)?
    } else {
        (raw_url.trim().to_string(), ext.trim().to_string())
    };

    validate_public_https_url(&final_url)?;

    let out = new_hidden_cmd("curl.exe")
        .args([
            "-sSL",
            "--fail",
            "--max-time",
            "25",
            "--max-filesize",
            "10485760",
            "-A",
            "LiveSub/0.5",
            &final_url,
        ])
        .output()
        .map_err(|e| format!("无法启动 curl.exe 下载字幕: {}", e))?;

    if !out.status.success() || out.stdout.is_empty() {
        let err = String::from_utf8_lossy(&out.stderr);
        return Err(format!("下载在线字幕失败: {}", err.trim()));
    }

    let utf8_srt = media::convert_subtitle_bytes_to_utf8_srt(&out.stdout, &final_ext)?;
    let mut entries = parse_srt(&utf8_srt);
    if entries.is_empty() {
        return Err("下载的字幕未能解析出有效条目".to_string());
    }
    calibrate_subtitles(&mut entries);
    let count = entries.len();
    // Pass `bilingual = false` because online subtitles store their original lines
    // (whether monolingual or already bilingual) in `entry.source` with empty `translated`.
    let bytes = export_srt_utf8_bom(&entries, false);
    Ok((bytes, count))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn cleans_release_filename_and_extracts_episode() {
        let (q1, ep1) = build_search_queries("blade.runner.2099.s01e04.1080p.web.h264-cakes[EZTVx.to].mkv");
        assert_eq!(ep1.as_deref(), Some("s01e04"));
        assert_eq!(q1.first().map(String::as_str), Some("blade runner 2099 S01E04"));
        assert!(q1.iter().any(|q| q == "blade runner 2099"));

        let (q2, ep2) = build_search_queries("D:\\Shows\\The.Terminal.List.S02E01.ROMULUS.2160p.AMZN.WEB-DL.mkv");
        assert_eq!(ep2.as_deref(), Some("s02e01"));
        assert_eq!(q2.first().map(String::as_str), Some("The Terminal List S02E01"));
    }

    #[test]
    fn ranks_bilingual_matching_episode_highest() {
        let payload = json!({
            "data": [
                {
                    "cid": "1",
                    "url": "https://subtitle.v.geilijiasu.com/1.srt",
                    "ext": "srt",
                    "name": "The.Terminal.List.S02E02.1080p.CHS&ENG.srt",
                    "simple_name": "中英 S02E02",
                    "languages": ["简体&英语"]
                },
                {
                    "cid": "2",
                    "url": "https://subtitle.v.geilijiasu.com/2.ass",
                    "ext": "ass",
                    "name": "The.Terminal.List.S02E01.CHS.ass",
                    "simple_name": "简体 S02E01",
                    "languages": ["简体"]
                },
                {
                    "cid": "3",
                    "url": "https://subtitle.v.geilijiasu.com/3.srt",
                    "ext": "srt",
                    "name": "The.Terminal.List.S02E01.1080p.WEB.chs&eng.srt",
                    "simple_name": "中英 S02E01",
                    "languages": ["简体&英语"]
                }
            ]
        });
        let items = parse_xunlei_items(&payload, Some((2, 1)));
        let mut sorted = items;
        sorted.sort_by(|a, b| b.score.cmp(&a.score));
        assert_eq!(sorted[0].id, "3");
        assert!(sorted[0].is_bilingual);
        assert!(sorted[0].is_zh);
        assert_eq!(sorted[1].id, "2");
        assert!(sorted[2].score < 0);
    }

    #[test]
    fn rejects_ssrf_and_non_https_urls() {
        assert!(validate_public_https_url("https://subtitle.v.geilijiasu.com/a.srt").is_ok());
        assert!(validate_public_https_url("http://subtitle.v.geilijiasu.com/a.srt").is_err());
        assert!(validate_public_https_url("https://127.0.0.1/a.srt").is_err());
        assert!(validate_public_https_url("https://192.168.1.100/a.srt").is_err());
        assert!(validate_public_https_url("https://10.0.0.1/a.srt").is_err());
        assert!(validate_public_https_url("https://localhost/a.srt").is_err());
        assert!(validate_public_https_url("file:///C:/a.srt").is_err());
    }
}
