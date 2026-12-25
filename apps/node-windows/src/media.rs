//! Thin `ffprobe` / `ffmpeg` wrapper for inspecting/extracting embedded soft subtitles,
//! normalizing downloaded subtitles to UTF-8 SRT, and decoding audio to 16kHz mono PCM/WAV.

use serde::Serialize;
use serde_json::Value;
use std::ffi::OsStr;
use std::fs;
use std::path::Path;
use std::process::{Command, Stdio};
use std::time::{SystemTime, UNIX_EPOCH};

#[cfg(windows)]
use std::os::windows::process::CommandExt;

#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

fn new_cmd(program: &str) -> Command {
    let mut cmd = Command::new(program);
    #[cfg(windows)]
    cmd.creation_flags(CREATE_NO_WINDOW);
    cmd
}

pub fn probe_ffmpeg_available() -> bool {
    let ff = new_cmd("ffmpeg")
        .arg("-version")
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .map(|s| s.success())
        .unwrap_or(false);
    let ffp = new_cmd("ffprobe")
        .arg("-version")
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .map(|s| s.success())
        .unwrap_or(false);
    ff && ffp
}

fn is_text_subtitle_codec(codec: &str) -> bool {
    matches!(
        codec.to_ascii_lowercase().as_str(),
        "subrip" | "srt" | "ass" | "ssa" | "mov_text" | "webvtt" | "text"
    )
}

fn is_zh_lang(lang: &str, title_lower: &str) -> bool {
    let l = lang.to_ascii_lowercase();
    matches!(
        l.as_str(),
        "zh" | "zho" | "chi" | "cmn" | "zh-cn" | "zh-tw" | "zh-hans" | "zh-hant" | "chs" | "cht"
    ) || title_lower.contains("chinese")
        || title_lower.contains("mandarin")
        || title_lower.contains("cantonese")
        || title_lower.contains("中文")
        || title_lower.contains("简体")
        || title_lower.contains("繁体")
        || title_lower.contains("简中")
        || title_lower.contains("繁中")
        || title_lower.contains("中字")
        || title_lower.contains("国语")
        || title_lower.contains("chs")
        || title_lower.contains("cht")
}

fn is_en_lang(lang: &str, title_lower: &str) -> bool {
    let l = lang.to_ascii_lowercase();
    matches!(l.as_str(), "en" | "eng" | "en-us" | "en-gb") || title_lower.contains("english")
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct EmbeddedSubtitleTrack {
    pub index: i64,
    pub lang: String,
    pub title: String,
    pub codec: String,
    pub is_zh: bool,
    pub is_en: bool,
    pub is_sdh: bool,
    pub is_forced: bool,
    pub frame_count: Option<u64>,
    pub full_likely: bool,
}

#[derive(Debug, Clone, Serialize)]
pub struct EmbeddedSubtitleInspection {
    pub duration_secs: Option<f64>,
    pub has_official_zh: bool,
    pub best_zh_index: Option<i64>,
    pub best_foreign_index: Option<i64>,
    pub tracks: Vec<EmbeddedSubtitleTrack>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct SubtitleCandidate {
    index: i64,
    lang: String,
    title: String,
    codec: String,
    is_forced: bool,
    is_commentary: bool,
    is_sdh: bool,
    is_zh: bool,
    is_en: bool,
    frame_count: Option<u64>,
}

fn parse_duration_secs(json: &Value) -> Option<f64> {
    json.pointer("/format/duration")
        .and_then(|v| {
            v.as_f64()
                .or_else(|| v.as_str().and_then(|s| s.parse::<f64>().ok()))
        })
        .filter(|d| d.is_finite() && *d > 0.0)
}

fn parse_frame_count(tags: Option<&serde_json::Map<String, Value>>) -> Option<u64> {
    let map = tags?;
    for (k, v) in map {
        if k.to_ascii_uppercase().starts_with("NUMBER_OF_FRAMES") {
            let count = v
                .as_u64()
                .or_else(|| v.as_str().and_then(|s| s.trim().parse::<u64>().ok()));
            if let Some(n) = count {
                return Some(n);
            }
        }
    }
    None
}

fn is_frame_count_full_likely(frame_count: Option<u64>, duration_secs: Option<f64>) -> bool {
    match (duration_secs, frame_count) {
        (Some(d), Some(n)) if d >= 900.0 => n >= 80,
        (Some(d), Some(n)) if d >= 300.0 => n >= 20,
        (_, Some(n)) => n >= 1,
        (_, None) => true,
    }
}

fn parse_all_subtitle_candidates(json: &Value) -> Vec<SubtitleCandidate> {
    let Some(streams) = json.get("streams").and_then(Value::as_array) else {
        return Vec::new();
    };

    let mut candidates = Vec::new();
    for s in streams {
        let codec = s.get("codec_name").and_then(Value::as_str).unwrap_or("");
        if !is_text_subtitle_codec(codec) {
            continue;
        }
        let Some(index) = s.get("index").and_then(Value::as_i64) else {
            continue;
        };
        let tags = s.get("tags").and_then(Value::as_object);
        let lang = tags
            .and_then(|t| {
                t.iter()
                    .find(|(k, _)| k.eq_ignore_ascii_case("language"))
                    .and_then(|(_, v)| v.as_str())
            })
            .unwrap_or("")
            .to_string();
        let title = tags
            .and_then(|t| {
                t.iter()
                    .find(|(k, _)| k.eq_ignore_ascii_case("title"))
                    .and_then(|(_, v)| v.as_str())
            })
            .unwrap_or("")
            .to_string();
        let title_lower = title.to_ascii_lowercase();

        let forced_disp = s
            .pointer("/disposition/forced")
            .and_then(Value::as_i64)
            .unwrap_or(0)
            == 1;
        let is_forced = forced_disp
            || title_lower.contains("forced")
            || title_lower.contains("signs")
            || title_lower.contains("songs")
            || title_lower.contains("强制")
            || title_lower.contains("特效");

        let is_commentary = title_lower.contains("commentary") || title_lower.contains("评论");

        let hi_disp = s
            .pointer("/disposition/hearing_impaired")
            .and_then(Value::as_i64)
            .unwrap_or(0)
            == 1;
        let is_sdh = hi_disp
            || title_lower.contains("sdh")
            || title_lower.contains("cc")
            || title_lower.contains("(hi)")
            || title_lower.contains(" hi")
            || title_lower.contains("[hi]");

        let is_zh = is_zh_lang(&lang, &title_lower);
        let is_en = !is_zh && is_en_lang(&lang, &title_lower);
        let frame_count = parse_frame_count(tags);

        candidates.push(SubtitleCandidate {
            index,
            lang,
            title,
            codec: codec.to_string(),
            is_forced,
            is_commentary,
            is_sdh,
            is_zh,
            is_en,
            frame_count,
        });
    }
    candidates
}

fn rank_zh_candidates(all: &[SubtitleCandidate], duration_secs: Option<f64>) -> Vec<SubtitleCandidate> {
    let mut cands: Vec<SubtitleCandidate> = all
        .iter()
        .filter(|c| c.is_zh && !c.is_forced && !c.is_commentary)
        .cloned()
        .collect();
    cands.sort_by(|a, b| {
        let key = |c: &SubtitleCandidate| {
            (
                is_frame_count_full_likely(c.frame_count, duration_secs),
                !c.is_sdh,
                c.frame_count.unwrap_or(0),
            )
        };
        key(b).cmp(&key(a)).then_with(|| a.index.cmp(&b.index))
    });
    cands
}

fn rank_foreign_candidates(all: &[SubtitleCandidate]) -> Vec<SubtitleCandidate> {
    let mut cands: Vec<SubtitleCandidate> = all
        .iter()
        .filter(|c| !c.is_zh && !c.is_forced && !c.is_commentary)
        .cloned()
        .collect();
    cands.sort_by(|a, b| {
        let key = |c: &SubtitleCandidate| {
            (
                c.frame_count.map(|n| n >= 120).unwrap_or(true),
                c.is_en,
                !c.is_sdh,
                c.frame_count.unwrap_or(0),
            )
        };
        key(b).cmp(&key(a)).then_with(|| a.index.cmp(&b.index))
    });
    cands
}

#[cfg(test)]
fn rank_subtitle_candidates(json: &Value) -> Vec<SubtitleCandidate> {
    rank_foreign_candidates(&parse_all_subtitle_candidates(json))
}

fn inspect_from_probe_json(json: &Value) -> EmbeddedSubtitleInspection {
    let duration_secs = parse_duration_secs(json);
    let all = parse_all_subtitle_candidates(json);
    let zh_ranked = rank_zh_candidates(&all, duration_secs);
    let foreign_ranked = rank_foreign_candidates(&all);

    let best_zh = zh_ranked
        .iter()
        .find(|c| is_frame_count_full_likely(c.frame_count, duration_secs))
        .map(|c| c.index);
    let best_foreign = foreign_ranked.first().map(|c| c.index);

    let tracks = all
        .into_iter()
        .map(|c| {
            let full_likely = !c.is_forced
                && !c.is_commentary
                && is_frame_count_full_likely(c.frame_count, duration_secs);
            EmbeddedSubtitleTrack {
                index: c.index,
                lang: c.lang,
                title: c.title,
                codec: c.codec,
                is_zh: c.is_zh,
                is_en: c.is_en,
                is_sdh: c.is_sdh,
                is_forced: c.is_forced,
                frame_count: c.frame_count,
                full_likely,
            }
        })
        .collect();

    EmbeddedSubtitleInspection {
        duration_secs,
        has_official_zh: best_zh.is_some(),
        best_zh_index: best_zh,
        best_foreign_index: best_foreign,
        tracks,
    }
}

fn ffprobe_subtitles_json(input: &OsStr, is_http: bool) -> Option<Value> {
    let mut probe_cmd = new_cmd("ffprobe");
    probe_cmd.args(["-v", "error"]);
    if is_http {
        probe_cmd.args(["-rw_timeout", "15000000"]);
    }
    let output = probe_cmd
        .args([
            "-select_streams",
            "s",
            "-show_entries",
            "format=duration:stream=index,codec_name:stream_disposition=forced,default,hearing_impaired:stream_tags",
            "-of",
            "json",
            "-i",
        ])
        .arg(input)
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    serde_json::from_slice(&output.stdout).ok()
}

pub fn inspect_embedded_subtitles(media_path: &Path) -> EmbeddedSubtitleInspection {
    inspect_embedded_subtitles_input(media_path.as_os_str(), false)
}

pub fn inspect_embedded_subtitles_url(url: &str) -> EmbeddedSubtitleInspection {
    inspect_embedded_subtitles_input(OsStr::new(url), true)
}

fn inspect_embedded_subtitles_input(input: &OsStr, is_http: bool) -> EmbeddedSubtitleInspection {
    match ffprobe_subtitles_json(input, is_http) {
        Some(json) => inspect_from_probe_json(&json),
        None => EmbeddedSubtitleInspection {
            duration_secs: None,
            has_official_zh: false,
            best_zh_index: None,
            best_foreign_index: None,
            tracks: Vec::new(),
        },
    }
}

pub fn is_plausible_full_subtitle(cue_count: usize, duration_secs: Option<f64>) -> bool {
    match duration_secs {
        Some(d) if d >= 900.0 => cue_count >= 80,
        Some(d) if d >= 300.0 => cue_count >= 20,
        _ => cue_count >= 1,
    }
}

pub fn extract_embedded_subtitle_by_index(
    input: &OsStr,
    is_http: bool,
    stream_index: i64,
) -> Result<String, String> {
    if stream_index < 0 {
        return Err("无效的字幕轨索引".to_string());
    }
    let map_spec = format!("0:{}", stream_index);
    let mut ff_cmd = new_cmd("ffmpeg");
    ff_cmd.args(["-v", "error"]);
    if is_http {
        ff_cmd.args([
            "-rw_timeout",
            "15000000",
            "-reconnect",
            "1",
            "-reconnect_streamed",
            "1",
            "-reconnect_at_eof",
            "1",
            "-reconnect_delay_max",
            "2",
        ]);
    }
    let srt_out = ff_cmd
        .arg("-i")
        .arg(input)
        .args(["-map", &map_spec, "-f", "srt", "pipe:1"])
        .output()
        .map_err(|e| format!("无法启动 ffmpeg 提取字幕: {}", e))?;
    if !srt_out.status.success() || srt_out.stdout.is_empty() {
        let err = String::from_utf8_lossy(&srt_out.stderr);
        return Err(format!("提取字幕轨 {} 失败: {}", stream_index, err.trim()));
    }
    Ok(String::from_utf8_lossy(&srt_out.stdout).into_owned())
}

/// Probes the container for a complete non-forced embedded Chinese soft subtitle stream.
pub fn extract_embedded_zh_srt(media_path: &Path) -> Option<String> {
    extract_embedded_zh_srt_input(media_path.as_os_str(), false)
}

/// Probes a LAN HTTP Range video URL for a complete embedded Chinese soft subtitle stream.
pub fn extract_embedded_zh_srt_url(url: &str) -> Option<String> {
    extract_embedded_zh_srt_input(OsStr::new(url), true)
}

fn extract_embedded_zh_srt_input(input: &OsStr, is_http: bool) -> Option<String> {
    let json = ffprobe_subtitles_json(input, is_http)?;
    let duration_secs = parse_duration_secs(&json);
    let all = parse_all_subtitle_candidates(&json);
    let zh_candidates = rank_zh_candidates(&all, duration_secs);
    for cand in zh_candidates {
        let Ok(srt) = extract_embedded_subtitle_by_index(input, is_http, cand.index) else {
            continue;
        };
        let cue_count = srt.matches("-->").count();
        if is_plausible_full_subtitle(cue_count, duration_secs) {
            println!(
                "[media] Found embedded official ZH subtitle index={} lang='{}' title='{}' cues={}",
                cand.index, cand.lang, cand.title, cue_count
            );
            return Some(srt);
        }
    }
    None
}

/// Probes the video container for an embedded FOREIGN text-based soft subtitle stream.
/// Skips Chinese, forced/signs/commentary tracks, prefers full English dialogue tracks over
/// other foreign tracks, and rejects implausibly short tracks.
pub fn extract_embedded_srt(media_path: &Path) -> Option<String> {
    extract_embedded_srt_input(media_path.as_os_str(), false)
}

/// Probes a LAN HTTP Range video URL for an embedded FOREIGN text-based soft subtitle stream.
pub fn extract_embedded_srt_url(url: &str) -> Option<String> {
    extract_embedded_srt_input(OsStr::new(url), true)
}

fn extract_embedded_srt_input(input: &OsStr, is_http: bool) -> Option<String> {
    let json = ffprobe_subtitles_json(input, is_http)?;
    let duration_secs = parse_duration_secs(&json);
    let all = parse_all_subtitle_candidates(&json);
    let candidates = rank_foreign_candidates(&all);
    if candidates.is_empty() {
        println!("[media] No non-forced foreign text subtitle track found; will fall back to ASR");
        return None;
    }

    for cand in candidates {
        let Ok(srt) = extract_embedded_subtitle_by_index(input, is_http, cand.index) else {
            continue;
        };
        let cue_count = srt.matches("-->").count();
        if is_plausible_full_subtitle(cue_count, duration_secs) {
            println!(
                "[media] Selected foreign subtitle stream index={} lang='{}' title='{}' cues={} duration={:?}s",
                cand.index, cand.lang, cand.title, cue_count, duration_secs
            );
            return Some(srt);
        } else {
            println!(
                "[media] Skipped sparse subtitle stream index={} lang='{}' title='{}' cues={} duration={:?}s",
                cand.index, cand.lang, cand.title, cue_count, duration_secs
            );
        }
    }

    println!("[media] All embedded text subtitle candidates were sparse/unusable; will fall back to ASR");
    None
}

fn decode_utf16_bytes(raw: &[u8]) -> Option<String> {
    if raw.len() >= 2 && raw[0] == 0xFF && raw[1] == 0xFE {
        let mut units = Vec::with_capacity((raw.len() - 2) / 2);
        for chunk in raw[2..].chunks_exact(2) {
            units.push(u16::from_le_bytes([chunk[0], chunk[1]]));
        }
        return Some(String::from_utf16_lossy(&units));
    }
    if raw.len() >= 2 && raw[0] == 0xFE && raw[1] == 0xFF {
        let mut units = Vec::with_capacity((raw.len() - 2) / 2);
        for chunk in raw[2..].chunks_exact(2) {
            units.push(u16::from_be_bytes([chunk[0], chunk[1]]));
        }
        return Some(String::from_utf16_lossy(&units));
    }
    None
}

/// Converts downloaded `.srt` / `.ass` / `.ssa` / `.vtt` bytes (including UTF-16 and GB18030)
/// into clean UTF-8 SRT text.
pub fn convert_subtitle_bytes_to_utf8_srt(raw: &[u8], ext: &str) -> Result<String, String> {
    if raw.is_empty() {
        return Err("字幕内容为空".to_string());
    }
    let clean_ext = ext
        .trim()
        .trim_start_matches('.')
        .to_ascii_lowercase();
    let safe_ext = match clean_ext.as_str() {
        "ass" | "ssa" | "vtt" | "srt" => clean_ext.as_str(),
        _ => "srt",
    };

    let utf16_text = decode_utf16_bytes(raw);
    let utf8_direct = match &utf16_text {
        Some(t) => Some(t.trim_start_matches('\u{feff}').to_string()),
        None => std::str::from_utf8(raw)
            .ok()
            .map(|s| s.trim_start_matches('\u{feff}').to_string()),
    };

    if safe_ext == "srt" {
        if let Some(ref text) = utf8_direct {
            if !sub_core::parse_srt(text).is_empty() {
                return Ok(text.clone());
            }
        }
    }

    let ts = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let tmp_path = std::env::temp_dir().join(format!(
        "livesub_conv_{}_{}.{}",
        std::process::id(),
        ts,
        safe_ext
    ));

    let write_res = if let Some(ref u16_str) = utf16_text {
        fs::write(&tmp_path, u16_str.as_bytes())
    } else {
        fs::write(&tmp_path, raw)
    };
    if let Err(e) = write_res {
        return Err(format!("写入临时字幕文件失败: {}", e));
    }

    let need_gb18030 = utf8_direct.is_none();
    let try_convert = |charenc: Option<&str>| -> Option<String> {
        let mut cmd = new_cmd("ffmpeg");
        cmd.args(["-v", "error", "-y"]);
        if let Some(enc) = charenc {
            cmd.args(["-sub_charenc", enc]);
        }
        let out = cmd
            .arg("-i")
            .arg(&tmp_path)
            .args(["-f", "srt", "pipe:1"])
            .output()
            .ok()?;
        if !out.status.success() || out.stdout.is_empty() {
            return None;
        }
        let text = String::from_utf8_lossy(&out.stdout).into_owned();
        if text.contains("-->") {
            Some(text)
        } else {
            None
        }
    };

    let converted = if need_gb18030 {
        try_convert(Some("GB18030")).or_else(|| try_convert(None))
    } else {
        try_convert(None).or_else(|| try_convert(Some("GB18030")))
    };

    let _ = fs::remove_file(&tmp_path);

    match converted {
        Some(srt) => Ok(srt),
        None => {
            if let Some(text) = utf8_direct {
                if !sub_core::parse_srt(&text).is_empty() {
                    return Ok(text);
                }
            }
            Err("无法将该字幕文件转换为标准 SRT（可能已损坏或为不支持的格式）".to_string())
        }
    }
}

/// Decodes any audio/video file directly to 16kHz mono float32 PCM via ffmpeg stdout pipe.
pub fn extract_audio_16k_mono_pcm(media_path: &Path) -> Result<Vec<f32>, String> {
    extract_audio_16k_mono_pcm_input(media_path.as_os_str(), false)
}

/// Decodes audio directly from a LAN HTTP Range video URL to 16kHz mono float32 PCM.
pub fn extract_audio_16k_mono_pcm_url(url: &str) -> Result<Vec<f32>, String> {
    extract_audio_16k_mono_pcm_input(OsStr::new(url), true)
}

fn extract_audio_16k_mono_pcm_input(input: &OsStr, is_http: bool) -> Result<Vec<f32>, String> {
    let mut cmd = new_cmd("ffmpeg");
    cmd.args(["-v", "error", "-y"]);
    if is_http {
        cmd.args([
            "-rw_timeout",
            "15000000",
            "-reconnect",
            "1",
            "-reconnect_streamed",
            "1",
            "-reconnect_at_eof",
            "1",
            "-reconnect_delay_max",
            "2",
        ]);
    }
    let output = cmd
        .arg("-i")
        .arg(input)
        .args([
            "-vn",
            "-af",
            "aresample=async=1:first_pts=0",
            "-ac",
            "1",
            "-ar",
            "16000",
            "-f",
            "f32le",
            "pipe:1",
        ])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .output()
        .map_err(|e| format!("无法启动 ffmpeg: {}", e))?;

    if !output.status.success() {
        let err = String::from_utf8_lossy(&output.stderr);
        return Err(format!("ffmpeg 解码音频失败: {}", err.trim()));
    }
    let bytes = &output.stdout;
    if bytes.len() < 4 {
        return Err("未检测到有效音轨".to_string());
    }
    let mut samples = Vec::with_capacity(bytes.len() / 4);
    for chunk in bytes.chunks_exact(4) {
        samples.push(f32::from_le_bytes([chunk[0], chunk[1], chunk[2], chunk[3]]));
    }
    Ok(samples)
}

/// Decodes audio to a 16kHz mono 16-bit PCM WAV file for Whisper CLI / cloud ASR APIs.
/// Returns the estimated duration in seconds.
pub fn extract_audio_16k_mono_wav(
    source_input: &OsStr,
    is_http: bool,
    out_wav: &Path,
) -> Result<f32, String> {
    let mut cmd = new_cmd("ffmpeg");
    cmd.args(["-v", "error", "-y"]);
    if is_http {
        cmd.args([
            "-rw_timeout",
            "15000000",
            "-reconnect",
            "1",
            "-reconnect_streamed",
            "1",
            "-reconnect_at_eof",
            "1",
            "-reconnect_delay_max",
            "2",
        ]);
    }
    let output = cmd
        .arg("-i")
        .arg(source_input)
        .args([
            "-vn",
            "-af",
            "aresample=async=1:first_pts=0",
            "-ac",
            "1",
            "-ar",
            "16000",
            "-c:a",
            "pcm_s16le",
        ])
        .arg(out_wav)
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .output()
        .map_err(|e| format!("无法启动 ffmpeg: {}", e))?;

    if !output.status.success() {
        let err = String::from_utf8_lossy(&output.stderr);
        return Err(format!("ffmpeg 提取 WAV 音轨失败: {}", err.trim()));
    }
    let meta = fs::metadata(out_wav).map_err(|e| format!("读取 WAV 文件失败: {}", e))?;
    if meta.len() <= 44 {
        return Err("未检测到有效音轨".to_string());
    }
    let audio_bytes = meta.len().saturating_sub(44);
    Ok(audio_bytes as f32 / (16_000.0 * 2.0))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn prefers_english_full_over_forced_and_sdh() {
        let probe = json!({
            "format": { "duration": "3300.0" },
            "streams": [
                {
                    "index": 3,
                    "codec_name": "subrip",
                    "disposition": { "forced": 1, "default": 1, "hearing_impaired": 0 },
                    "tags": { "language": "ita", "title": "Italian Forced", "NUMBER_OF_FRAMES": "52" }
                },
                {
                    "index": 4,
                    "codec_name": "subrip",
                    "disposition": { "forced": 0, "default": 0, "hearing_impaired": 0 },
                    "tags": { "language": "ita", "title": "Italian", "NUMBER_OF_FRAMES": "720" }
                },
                {
                    "index": 5,
                    "codec_name": "subrip",
                    "disposition": { "forced": 0, "default": 0, "hearing_impaired": 0 },
                    "tags": { "language": "eng", "title": "English", "NUMBER_OF_FRAMES": "740" }
                },
                {
                    "index": 6,
                    "codec_name": "subrip",
                    "disposition": { "forced": 0, "default": 0, "hearing_impaired": 1 },
                    "tags": { "language": "eng", "title": "English SDH", "NUMBER_OF_FRAMES": "810" }
                }
            ]
        });

        let ranked = rank_subtitle_candidates(&probe);
        assert_eq!(ranked.iter().map(|c| c.index).collect::<Vec<_>>(), vec![5, 6, 4]);
    }

    #[test]
    fn distinguishes_official_zh_from_foreign_tracks() {
        let probe = json!({
            "format": { "duration": "3200.0" },
            "streams": [
                {
                    "index": 2,
                    "codec_name": "subrip",
                    "disposition": { "forced": 1, "hearing_impaired": 0 },
                    "tags": { "language": "chi", "title": "Chinese Forced", "NUMBER_OF_FRAMES": "25" }
                },
                {
                    "index": 3,
                    "codec_name": "subrip",
                    "disposition": { "forced": 0, "hearing_impaired": 0 },
                    "tags": { "language": "chi", "title": "Simplified Chinese", "NUMBER_OF_FRAMES": "680" }
                },
                {
                    "index": 4,
                    "codec_name": "subrip",
                    "disposition": { "forced": 0, "hearing_impaired": 0 },
                    "tags": { "language": "eng", "title": "English", "NUMBER_OF_FRAMES": "710" }
                }
            ]
        });

        let info = inspect_from_probe_json(&probe);
        assert!(info.has_official_zh);
        assert_eq!(info.best_zh_index, Some(3));
        assert_eq!(info.best_foreign_index, Some(4));

        // Foreign fast-path must never pick the Chinese track.
        let foreign_ranked = rank_subtitle_candidates(&probe);
        assert_eq!(foreign_ranked.iter().map(|c| c.index).collect::<Vec<_>>(), vec![4]);
    }

    #[test]
    fn demotes_unflagged_sparse_track_below_full_track() {
        let probe = json!({
            "streams": [
                {
                    "index": 2,
                    "codec_name": "subrip",
                    "disposition": { "forced": 0, "hearing_impaired": 0 },
                    "tags": { "language": "eng", "NUMBER_OF_FRAMES-eng": "52" }
                },
                {
                    "index": 7,
                    "codec_name": "subrip",
                    "disposition": { "forced": 0, "hearing_impaired": 0 },
                    "tags": { "language": "ita", "NUMBER_OF_FRAMES-ita": "740" }
                }
            ]
        });

        let ranked = rank_subtitle_candidates(&probe);
        assert_eq!(ranked.first().map(|c| c.index), Some(7));
    }

    #[test]
    fn rejects_sparse_cues_for_full_length_episode() {
        assert!(!is_plausible_full_subtitle(52, Some(3300.0)));
        assert!(is_plausible_full_subtitle(680, Some(3300.0)));
        assert!(is_plausible_full_subtitle(2, Some(10.0)));
    }
}
