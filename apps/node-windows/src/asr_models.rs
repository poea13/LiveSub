//! ASR model catalog, hardware-tiered recommendations, Whisper.cpp auto-installer/downloader,
//! local Whisper CLI transcription, and OpenAI-compatible cloud ASR API client.

use crate::models::{PullProgress, PullProgressMap};
use crate::worker::NodeState;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::fs;
use std::io::{BufRead, BufReader, Read};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Instant, SystemTime, UNIX_EPOCH};
use sub_asr::{discover_llama_cpp_dir, discover_ort_dll, discover_qwen3_model_dir, discover_silero_vad_onnx};
use sub_core::{parse_srt, SubtitleEntry};

#[cfg(windows)]
use std::os::windows::process::CommandExt;

#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

const WHISPER_FALLBACK_ZIP_URL: &str =
    "https://github.com/ggml-org/whisper.cpp/releases/download/b5907/whisper-bin-x64.zip";

fn new_hidden_cmd(program: &str) -> Command {
    let mut cmd = Command::new(program);
    #[cfg(windows)]
    cmd.creation_flags(CREATE_NO_WINDOW);
    cmd
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AsrRecommendation {
    pub default_model: String,
    pub alt_model: String,
    pub reason: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct AsrCatalogEntry {
    pub id: String,
    pub name: String,
    pub size_label: String,
    pub description: String,
    pub tag: String,
    pub engine: String, // "qwen3" | "whisper"
    pub recommended: bool,
    pub installed: bool,
    pub active: bool,
    pub builtin: bool,
    pub pull_state: Option<PullProgress>,
}

struct PresetAsrSpec {
    id: &'static str,
    name: &'static str,
    filename: &'static str,
    size_label: &'static str,
    description: &'static str,
    tag: &'static str,
    engine: &'static str,
}

const PRESET_ASR_MODELS: &[PresetAsrSpec] = &[
    PresetAsrSpec {
        id: "qwen3-asr-1.7b",
        name: "Qwen3-ASR 1.7B (Vulkan)",
        filename: "",
        size_label: "本机内置",
        description: "中英日韩多语种与口音均衡，复用本机模型零重复下载，4GB 核显稳健运行。",
        tag: "多语均衡",
        engine: "qwen3",
    },
    PresetAsrSpec {
        id: "whisper-large-v3-turbo-q5",
        name: "Whisper Large v3 Turbo (Q5)",
        filename: "ggml-large-v3-turbo-q5_0.bin",
        size_label: "约 574 MB",
        description: "欧美影视与嘈杂英文 VLOG 抗噪与自然断句极强，自带精准时间戳，4GB 核显/轻薄本轻松运行。",
        tag: "欧美抗噪推荐",
        engine: "whisper",
    },
    PresetAsrSpec {
        id: "whisper-large-v3-turbo",
        name: "Whisper Large v3 Turbo (全量)",
        filename: "ggml-large-v3-turbo.bin",
        size_label: "约 1.62 GB",
        description: "更高精度的全量 Turbo 版本，适合 ≥16 GB 内存或 8 GB+ 独显。",
        tag: "高精快译",
        engine: "whisper",
    },
    PresetAsrSpec {
        id: "whisper-large-v3-q5",
        name: "Whisper Large v3 (Q5)",
        filename: "ggml-large-v3-q5_0.bin",
        size_label: "约 1.08 GB",
        description: "大参数版量化模型，应对强背景音乐、赛场欢呼与低声对白更稳健。",
        tag: "重度抗噪",
        engine: "whisper",
    },
    PresetAsrSpec {
        id: "whisper-medium-q5",
        name: "Whisper Medium (Q5)",
        filename: "ggml-medium-q5_0.bin",
        size_label: "约 539 MB",
        description: "经典轻量多语种模型，CPU 也能稳定流畅运行。",
        tag: "轻量多语",
        engine: "whisper",
    },
];

pub fn asr_api_presets_json() -> Value {
    json!([
        {
            "id": "groq",
            "label": "Groq Whisper (极速)",
            "base_url": "https://api.groq.com/openai/v1",
            "model": "whisper-large-v3-turbo",
            "requires_key": true
        },
        {
            "id": "siliconflow",
            "label": "SiliconFlow (硅基流动)",
            "base_url": "https://api.siliconflow.cn/v1",
            "model": "FunAudioLLM/SenseVoiceSmall",
            "requires_key": true
        },
        {
            "id": "openai",
            "label": "OpenAI Whisper",
            "base_url": "https://api.openai.com/v1",
            "model": "whisper-1",
            "requires_key": true
        },
        {
            "id": "custom",
            "label": "自定义 OpenAI 兼容 ASR",
            "base_url": "",
            "model": "",
            "requires_key": true
        }
    ])
}

pub fn asr_base_dir() -> PathBuf {
    let base = std::env::var("LOCALAPPDATA")
        .map(PathBuf::from)
        .unwrap_or_else(|_| std::env::temp_dir());
    base.join("LiveSub").join("asr")
}

pub fn asr_models_dir() -> PathBuf {
    asr_base_dir().join("models")
}

pub fn whisper_bin_dir() -> PathBuf {
    asr_base_dir().join("whisper-bin")
}

pub fn is_valid_asr_model_id(model_id: &str) -> bool {
    PRESET_ASR_MODELS.iter().any(|s| s.id == model_id)
}

fn find_spec(model_id: &str) -> Option<&'static PresetAsrSpec> {
    PRESET_ASR_MODELS.iter().find(|s| s.id == model_id)
}

pub fn qwen3_local_ready() -> bool {
    discover_qwen3_model_dir(None).is_some()
        && discover_llama_cpp_dir(None).is_some()
        && discover_ort_dll(None).is_some()
        && discover_silero_vad_onnx().is_some()
}

pub fn whisper_model_path(model_id: &str) -> Option<PathBuf> {
    let spec = find_spec(model_id)?;
    if spec.engine != "whisper" || spec.filename.is_empty() {
        return None;
    }
    let path = asr_models_dir().join(spec.filename);
    if path.is_file() && fs::metadata(&path).map(|m| m.len() > 10_000_000).unwrap_or(false) {
        Some(path)
    } else {
        None
    }
}

fn find_exe_recursive(dir: &Path, depth: u8) -> Option<PathBuf> {
    if depth > 2 || !dir.is_dir() {
        return None;
    }
    let entries = fs::read_dir(dir).ok()?;
    let mut subdirs = Vec::new();
    for entry in entries.flatten() {
        let p = entry.path();
        if p.is_file() {
            let name = p
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or("")
                .to_ascii_lowercase();
            if name == "whisper-cli.exe" || name == "main.exe" {
                return Some(p);
            }
        } else if p.is_dir() {
            subdirs.push(p);
        }
    }
    for sub in subdirs {
        if let Some(found) = find_exe_recursive(&sub, depth + 1) {
            return Some(found);
        }
    }
    None
}

pub fn discover_whisper_cli() -> Option<PathBuf> {
    if let Some(p) = find_exe_recursive(&whisper_bin_dir(), 0) {
        return Some(p);
    }
    for name in ["whisper-cli", "whisper-cli.exe"] {
        if new_hidden_cmd(name)
            .arg("--help")
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .is_ok()
        {
            return Some(PathBuf::from(name));
        }
    }
    None
}

pub fn is_asr_model_installed(model_id: &str) -> bool {
    if model_id == "qwen3-asr-1.7b" {
        qwen3_local_ready()
    } else {
        whisper_model_path(model_id).is_some()
    }
}

pub fn recommend_asr_for_hardware(
    ram_gb: f64,
    gpu_vram_gb: f64,
    vulkan_available: bool,
) -> AsrRecommendation {
    let vk_hint = if vulkan_available {
        "（Vulkan 已就绪）"
    } else {
        "（未检测到 Vulkan 加速库）"
    };
    if gpu_vram_gb >= 8.0 {
        AsrRecommendation {
            default_model: "whisper-large-v3-turbo".to_string(),
            alt_model: "qwen3-asr-1.7b".to_string(),
            reason: format!(
                "检测到 {:.0} GB 显存 / {:.1} GB 内存{}：推荐 Whisper Large v3 Turbo 全量版（欧美抗噪与精准断句最强），多语混杂也可自由切回 Qwen3-ASR 1.7B。",
                gpu_vram_gb, ram_gb, vk_hint
            ),
        }
    } else {
        AsrRecommendation {
            default_model: "qwen3-asr-1.7b".to_string(),
            alt_model: "whisper-large-v3-turbo-q5".to_string(),
            reason: format!(
                "检测到 {:.1} GB 内存 / {:.1} GB 显存{}：推荐默认零重复下载的 Qwen3-ASR 1.7B；若常看嘈杂英文 VLOG 或欧美生肉，可下载 Whisper Large v3 Turbo (Q5) 自由切换。",
                ram_gb, gpu_vram_gb, vk_hint
            ),
        }
    }
}

pub fn build_asr_catalog_payload(state: &NodeState) -> Value {
    let hw = &state.hardware;
    let rec = recommend_asr_for_hardware(hw.ram_gb, hw.gpu_vram_gb, hw.vulkan_available);
    let active_asr = state
        .user_config
        .selected_asr
        .clone()
        .filter(|s| is_valid_asr_model_id(s) && is_asr_model_installed(s))
        .unwrap_or_else(|| "qwen3-asr-1.7b".to_string());
    let pull_map = state.model_pulls.lock().unwrap().clone();
    let cli_ready = discover_whisper_cli().is_some();

    let entries: Vec<AsrCatalogEntry> = PRESET_ASR_MODELS
        .iter()
        .map(|spec| {
            let installed = is_asr_model_installed(spec.id);
            let recommended =
                rec.default_model == spec.id || rec.alt_model == spec.id;
            let pull_key = format!("asr:{}", spec.id);
            AsrCatalogEntry {
                id: spec.id.to_string(),
                name: spec.name.to_string(),
                size_label: spec.size_label.to_string(),
                description: spec.description.to_string(),
                tag: spec.tag.to_string(),
                engine: spec.engine.to_string(),
                recommended,
                installed,
                active: state.user_config.asr_backend == "local" && active_asr == spec.id,
                builtin: spec.engine == "qwen3",
                pull_state: pull_map.get(&pull_key).cloned(),
            }
        })
        .collect();

    json!({
        "hardware": hw,
        "recommendation": rec,
        "asr_backend": state.user_config.asr_backend,
        "active_model": active_asr,
        "whisper_cli_ready": cli_ready,
        "models": entries
    })
}

fn set_pull_state(pulls: &PullProgressMap, key: &str, status: &str, percent: u8, detail: impl Into<String>) {
    if let Ok(mut map) = pulls.lock() {
        map.insert(
            key.to_string(),
            PullProgress {
                target: key.to_string(),
                status: status.to_string(),
                percent: percent.min(100),
                detail: detail.into(),
            },
        );
    }
}

fn resolve_latest_whisper_zip_url() -> String {
    let api = "https://api.github.com/repos/ggml-org/whisper.cpp/releases?per_page=8";
    if let Ok(out) = new_hidden_cmd("curl.exe")
        .args(["-sSL", "--max-time", "10", "-A", "LiveSub/0.5", api])
        .output()
    {
        if out.status.success() {
            if let Ok(Value::Array(rels)) = serde_json::from_slice::<Value>(&out.stdout) {
                for rel in rels {
                    if let Some(assets) = rel.get("assets").and_then(Value::as_array) {
                        for a in assets {
                            let name = a.get("name").and_then(Value::as_str).unwrap_or("");
                            if name == "whisper-bin-x64.zip" {
                                if let Some(url) = a.get("browser_download_url").and_then(Value::as_str) {
                                    if url.starts_with("https://") {
                                        return url.to_string();
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }
    }
    WHISPER_FALLBACK_ZIP_URL.to_string()
}

pub fn ensure_whisper_cli_installed(pulls: &PullProgressMap, pull_key: &str) -> Result<PathBuf, String> {
    if let Some(cli) = discover_whisper_cli() {
        return Ok(cli);
    }
    set_pull_state(pulls, pull_key, "running", 4, "正在下载 Whisper.cpp 运行库...");
    let bin_dir = whisper_bin_dir();
    fs::create_dir_all(&bin_dir).map_err(|e| format!("创建 Whisper 运行目录失败: {}", e))?;
    let zip_url = resolve_latest_whisper_zip_url();
    let zip_path = bin_dir.join("whisper-bin-x64.zip");

    let dl = new_hidden_cmd("curl.exe")
        .args(["-sSL", "--fail", "--max-time", "180", "-o"])
        .arg(&zip_path)
        .arg(&zip_url)
        .output()
        .map_err(|e| format!("启动 curl.exe 失败: {}", e))?;
    if !dl.status.success() {
        let _ = fs::remove_file(&zip_path);
        return Err("下载 Whisper.cpp 运行库失败，请检查网络或代理".to_string());
    }

    set_pull_state(pulls, pull_key, "running", 14, "正在解压 Whisper.cpp 运行库...");
    let unzip = new_hidden_cmd("tar.exe")
        .arg("-xf")
        .arg(&zip_path)
        .arg("-C")
        .arg(&bin_dir)
        .output()
        .map_err(|e| format!("启动 tar.exe 解压失败: {}", e))?;
    let _ = fs::remove_file(&zip_path);
    if !unzip.status.success() {
        let err = String::from_utf8_lossy(&unzip.stderr);
        return Err(format!("解压 Whisper.cpp 失败: {}", err.trim()));
    }

    discover_whisper_cli().ok_or_else(|| "解压后未找到 whisper-cli.exe".to_string())
}

fn parse_curl_percent(chunk: &str) -> Option<u8> {
    let mut best: Option<u8> = None;
    for part in chunk.split(['\r', '\n']) {
        if let Some(pct_idx) = part.find('%') {
            let prefix = &part[..pct_idx];
            let num_str: String = prefix
                .chars()
                .rev()
                .take_while(|c| c.is_ascii_digit() || *c == '.')
                .collect::<String>()
                .chars()
                .rev()
                .collect();
            if let Ok(val) = num_str.parse::<f32>() {
                if (0.0..=100.0).contains(&val) {
                    best = Some(val.round() as u8);
                }
            }
        }
    }
    best
}

fn download_file_with_progress(
    url: &str,
    dest_part: &Path,
    pulls: &PullProgressMap,
    pull_key: &str,
    label: &str,
) -> Result<(), String> {
    let mut child = new_hidden_cmd("curl.exe")
        .args(["-L", "--fail", "--progress-bar", "--max-time", "1200", "-o"])
        .arg(dest_part)
        .arg(url)
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("无法启动 curl.exe: {}", e))?;

    if let Some(mut stderr) = child.stderr.take() {
        let mut buf = [0u8; 256];
        let mut last_pct = 0u8;
        while let Ok(n) = stderr.read(&mut buf) {
            if n == 0 {
                break;
            }
            let text = String::from_utf8_lossy(&buf[..n]);
            if let Some(raw_pct) = parse_curl_percent(&text) {
                if raw_pct != last_pct {
                    last_pct = raw_pct;
                    let mapped = 20 + ((raw_pct as u16 * 78) / 100) as u8;
                    set_pull_state(
                        pulls,
                        pull_key,
                        "running",
                        mapped,
                        format!("{} {}%", label, raw_pct),
                    );
                }
            }
        }
    }

    let status = child.wait().map_err(|e| format!("等待下载进程失败: {}", e))?;
    if !status.success() {
        return Err(format!("下载失败 ({})", status));
    }
    let sz = fs::metadata(dest_part).map(|m| m.len()).unwrap_or(0);
    if sz < 10_000_000 {
        return Err("下载文件过小，可能被镜像拦截".to_string());
    }
    Ok(())
}

pub fn start_asr_model_download(state: Arc<Mutex<NodeState>>, model_id: String) -> Result<(), String> {
    let Some(spec) = find_spec(&model_id) else {
        return Err("不支持的 ASR 模型 ID".to_string());
    };
    if spec.engine != "whisper" || spec.filename.is_empty() {
        return Err("内置 Qwen3-ASR 无需下载".to_string());
    }

    let pulls = {
        let s = state.lock().unwrap();
        s.model_pulls.clone()
    };
    let pull_key = format!("asr:{}", model_id);
    if let Some(cur) = pulls.lock().unwrap().get(&pull_key) {
        if cur.status == "running" {
            return Ok(());
        }
    }

    let filename = spec.filename.to_string();
    let model_name = spec.name.to_string();
    set_pull_state(&pulls, &pull_key, "running", 1, format!("准备下载 {}...", model_name));

    thread::Builder::new()
        .name(format!("asr-pull-{}", model_id))
        .spawn(move || {
            let res: Result<(), String> = (|| {
                ensure_whisper_cli_installed(&pulls, &pull_key)?;

                let models_dir = asr_models_dir();
                fs::create_dir_all(&models_dir)
                    .map_err(|e| format!("创建模型目录失败: {}", e))?;
                let dest_final = models_dir.join(&filename);
                let dest_part = models_dir.join(format!("{}.part", filename));

                let mirror_url = format!(
                    "https://hf-mirror.com/ggerganov/whisper.cpp/resolve/main/{}",
                    filename
                );
                let origin_url = format!(
                    "https://huggingface.co/ggerganov/whisper.cpp/resolve/main/{}",
                    filename
                );

                set_pull_state(
                    &pulls,
                    &pull_key,
                    "running",
                    20,
                    format!("从国内镜像下载 {}...", model_name),
                );
                if download_file_with_progress(&mirror_url, &dest_part, &pulls, &pull_key, "镜像下载")
                    .is_err()
                {
                    let _ = fs::remove_file(&dest_part);
                    set_pull_state(
                        &pulls,
                        &pull_key,
                        "running",
                        20,
                        format!("镜像不可用，切换 HuggingFace 下载 {}...", model_name),
                    );
                    download_file_with_progress(&origin_url, &dest_part, &pulls, &pull_key, "HuggingFace 下载")?;
                }

                fs::rename(&dest_part, &dest_final)
                    .map_err(|e| format!("保存模型文件失败: {}", e))?;
                Ok(())
            })();

            match res {
                Ok(()) => {
                    set_pull_state(
                        &pulls,
                        &pull_key,
                        "done",
                        100,
                        format!("{} 下载完成，点击「设为默认」即可切换", model_name),
                    );
                    if let Ok(mut s) = state.lock() {
                        s.refresh_capabilities();
                    }
                }
                Err(e) => {
                    set_pull_state(&pulls, &pull_key, "failed", 0, e);
                }
            }
        })
        .map_err(|e| format!("启动下载线程失败: {}", e))?;

    Ok(())
}

pub fn delete_asr_model(state: &mut NodeState, model_id: &str) -> Result<(), String> {
    let Some(spec) = find_spec(model_id) else {
        return Err("未知的 ASR 模型 ID".to_string());
    };
    if spec.engine != "whisper" || spec.filename.is_empty() {
        return Err("内置 Qwen3-ASR 模型不可删除".to_string());
    }
    let path = asr_models_dir().join(spec.filename);
    if path.exists() {
        fs::remove_file(&path).map_err(|e| format!("删除模型文件失败: {}", e))?;
    }
    let part = asr_models_dir().join(format!("{}.part", spec.filename));
    let _ = fs::remove_file(part);

    if state.user_config.selected_asr.as_deref() == Some(model_id) {
        state.user_config.selected_asr = Some("qwen3-asr-1.7b".to_string());
        let _ = state.user_config.save();
    }
    state.refresh_capabilities();
    Ok(())
}

fn run_whisper_cli_once(
    cli: &Path,
    model_path: &Path,
    wav_path: &Path,
    out_prefix: &Path,
    threads: usize,
    max_line_chars: usize,
    no_gpu: bool,
    on_progress: &mut impl FnMut(u8, String),
) -> Result<(), String> {
    let mut cmd = new_hidden_cmd(&cli.to_string_lossy());
    cmd.arg("-m")
        .arg(model_path)
        .arg("-f")
        .arg(wav_path)
        .args(["-l", "auto", "-osrt", "-of"])
        .arg(out_prefix)
        .args([
            "-ml",
            &max_line_chars.clamp(28, 96).to_string(),
            "-sow",
            "-t",
            &threads.to_string(),
            "-pp",
        ]);
    if no_gpu {
        cmd.arg("--no-gpu");
    }
    cmd.stdout(Stdio::null()).stderr(Stdio::piped());

    let mut child = cmd
        .spawn()
        .map_err(|e| format!("启动 whisper-cli 失败: {}", e))?;
    if let Some(stderr) = child.stderr.take() {
        let reader = BufReader::new(stderr);
        for line in reader.lines().map_while(Result::ok) {
            if let Some(idx) = line.find("progress =") {
                let tail = &line[idx + "progress =".len()..];
                if let Some(pct_pos) = tail.find('%') {
                    if let Ok(p) = tail[..pct_pos].trim().parse::<u8>() {
                        on_progress(p.min(99), format!("Whisper 听写中 {}%", p.min(99)));
                    }
                }
            }
        }
    }
    let status = child
        .wait()
        .map_err(|e| format!("等待 whisper-cli 结束失败: {}", e))?;
    if !status.success() {
        return Err(format!("whisper-cli 退出异常 ({})", status));
    }
    Ok(())
}

/// Runs local Whisper.cpp CLI as an isolated subprocess so VRAM is 100% freed on exit.
pub fn transcribe_with_whisper_cli(
    model_path: &Path,
    wav_path: &Path,
    threads: usize,
    max_line_chars: usize,
    mut on_progress: impl FnMut(u8, String),
) -> Result<Vec<SubtitleEntry>, String> {
    let cli = discover_whisper_cli()
        .ok_or_else(|| "未找到 whisper-cli.exe，请在「本地模型」中重新下载任意 Whisper 模型".to_string())?;
    let ts = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let out_prefix = std::env::temp_dir().join(format!("livesub_whisper_{}_{}", std::process::id(), ts));
    let out_srt = PathBuf::from(format!("{}.srt", out_prefix.display()));

    let first = run_whisper_cli_once(&cli, model_path, wav_path, &out_prefix, threads.max(2), max_line_chars, false, &mut on_progress);
    if first.is_err() || !out_srt.exists() {
        on_progress(5, "Whisper GPU 模式不可用，自动切换 CPU 模式...".to_string());
        let _ = fs::remove_file(&out_srt);
        run_whisper_cli_once(&cli, model_path, wav_path, &out_prefix, threads.max(2), max_line_chars, true, &mut on_progress)?;
    }

    let raw = fs::read_to_string(&out_srt)
        .map_err(|e| format!("读取 Whisper 输出 SRT 失败: {}", e))?;
    let _ = fs::remove_file(&out_srt);
    let entries = parse_srt(&raw);
    if entries.is_empty() {
        return Err("Whisper 听写结果为空".to_string());
    }
    Ok(entries)
}

fn shift_srt_entries(mut entries: Vec<SubtitleEntry>, offset_ms: u64) -> Vec<SubtitleEntry> {
    for e in &mut entries {
        e.start_ms = e.start_ms.saturating_add(offset_ms);
        e.end_ms = e.end_ms.saturating_add(offset_ms).max(e.start_ms + 200);
    }
    entries
}

fn parse_cloud_asr_response(body: &str, chunk_offset_ms: u64, chunk_duration_ms: u64) -> Vec<SubtitleEntry> {
    let trimmed = body.trim();
    if trimmed.is_empty() {
        return Vec::new();
    }
    if trimmed.contains("-->") {
        let parsed = parse_srt(trimmed);
        if !parsed.is_empty() {
            return shift_srt_entries(parsed, chunk_offset_ms);
        }
    }
    if let Ok(json) = serde_json::from_str::<Value>(trimmed) {
        if let Some(segs) = json.get("segments").and_then(Value::as_array) {
            let mut out = Vec::new();
            for (i, seg) in segs.iter().enumerate() {
                let text = seg
                    .get("text")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .trim();
                if text.is_empty() {
                    continue;
                }
                let start_s = seg.get("start").and_then(Value::as_f64).unwrap_or(0.0);
                let end_s = seg.get("end").and_then(Value::as_f64).unwrap_or(start_s + 2.0);
                let s_ms = chunk_offset_ms + (start_s.max(0.0) * 1000.0) as u64;
                let e_ms = chunk_offset_ms + (end_s.max(start_s + 0.2) * 1000.0) as u64;
                out.push(SubtitleEntry {
                    id: (i + 1) as u64,
                    start_ms: s_ms,
                    end_ms: e_ms.max(s_ms + 200),
                    source: text.to_string(),
                    translated: String::new(),
                    lang: String::new(),
                });
            }
            if !out.is_empty() {
                return out;
            }
        }
        if let Some(text) = json.get("text").and_then(Value::as_str).map(str::trim) {
            if !text.is_empty() {
                return vec![SubtitleEntry {
                    id: 1,
                    start_ms: chunk_offset_ms,
                    end_ms: chunk_offset_ms + chunk_duration_ms.max(1000),
                    source: text.to_string(),
                    translated: String::new(),
                    lang: String::new(),
                }];
            }
        }
    }
    Vec::new()
}

fn build_transcription_endpoint(base_url: &str) -> String {
    let base = base_url.trim().trim_end_matches('/');
    if base.ends_with("/audio/transcriptions") {
        base.to_string()
    } else {
        format!("{}/audio/transcriptions", base)
    }
}

/// Calls an OpenAI-compatible `/audio/transcriptions` endpoint using 8-minute MP3 chunks.
pub fn transcribe_with_cloud_asr_api(
    base_url: &str,
    model: &str,
    api_key: &str,
    wav_path: &Path,
    total_secs: f32,
    mut on_progress: impl FnMut(u8, String),
) -> Result<Vec<SubtitleEntry>, String> {
    let endpoint = build_transcription_endpoint(base_url);
    let chunk_secs = 480u64;
    let total = total_secs.max(1.0).ceil() as u64;
    let num_chunks = ((total + chunk_secs - 1) / chunk_secs).max(1);
    let ts = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);

    let mut all_entries: Vec<SubtitleEntry> = Vec::new();
    let mut next_id = 1u64;

    for idx in 0..num_chunks {
        let start_s = idx * chunk_secs;
        let dur_s = (total.saturating_sub(start_s)).min(chunk_secs).max(1);
        let mp3_path = std::env::temp_dir().join(format!(
            "livesub_asr_chunk_{}_{}_{}.mp3",
            std::process::id(),
            ts,
            idx
        ));

        let ff = new_hidden_cmd("ffmpeg")
            .args([
                "-v",
                "error",
                "-y",
                "-ss",
                &start_s.to_string(),
                "-t",
                &dur_s.to_string(),
                "-i",
            ])
            .arg(wav_path)
            .args(["-ac", "1", "-ar", "16000", "-b:a", "48k"])
            .arg(&mp3_path)
            .output()
            .map_err(|e| format!("无法启动 ffmpeg 切片音频: {}", e))?;
        if !ff.status.success() || !mp3_path.exists() {
            let _ = fs::remove_file(&mp3_path);
            let err = String::from_utf8_lossy(&ff.stderr);
            return Err(format!("音频切片失败: {}", err.trim()));
        }

        let mut cmd = new_hidden_cmd("curl.exe");
        cmd.args(["-sS", "-m", "180", "-X", "POST", &endpoint]);
        if !api_key.trim().is_empty() {
            cmd.arg("-H").arg(format!("Authorization: Bearer {}", api_key.trim()));
        }
        cmd.arg("-F")
            .arg(format!("file=@{}", mp3_path.display()))
            .arg("-F")
            .arg(format!("model={}", model.trim()))
            .arg("-F")
            .arg("response_format=srt");

        let resp = cmd
            .output()
            .map_err(|e| format!("启动 curl.exe 调用云端 ASR 失败: {}", e));
        let _ = fs::remove_file(&mp3_path);
        let out = resp?;
        if !out.status.success() {
            let err = String::from_utf8_lossy(&out.stderr);
            return Err(format!("云端 ASR 请求失败: {}", err.trim()));
        }
        let body = String::from_utf8_lossy(&out.stdout);
        // Detect API JSON error envelope cleanly without leaking secrets.
        if let Ok(val) = serde_json::from_str::<Value>(&body) {
            if let Some(err_msg) = val.pointer("/error/message").and_then(Value::as_str) {
                return Err(format!("云端 ASR 返回错误: {}", err_msg));
            }
        }
        let mut parsed = parse_cloud_asr_response(&body, start_s * 1000, dur_s * 1000);
        for e in &mut parsed {
            e.id = next_id;
            next_id += 1;
        }
        all_entries.extend(parsed);
        let pct = (((idx + 1) * 100) / num_chunks).min(99) as u8;
        on_progress(
            pct,
            format!("API ASR 听写中 ({}/{})", idx + 1, num_chunks),
        );
    }

    if all_entries.is_empty() {
        return Err("云端 ASR 未返回任何有效字幕文本".to_string());
    }
    Ok(all_entries)
}

fn build_silence_wav_bytes(sample_rate: u32, duration_ms: u32) -> Vec<u8> {
    let num_samples = (sample_rate * duration_ms) / 1000;
    let data_len = num_samples * 2;
    let mut out = Vec::with_capacity(44 + data_len as usize);
    out.extend_from_slice(b"RIFF");
    out.extend_from_slice(&(36 + data_len).to_le_bytes());
    out.extend_from_slice(b"WAVE");
    out.extend_from_slice(b"fmt ");
    out.extend_from_slice(&16u32.to_le_bytes());
    out.extend_from_slice(&1u16.to_le_bytes()); // PCM
    out.extend_from_slice(&1u16.to_le_bytes()); // mono
    out.extend_from_slice(&sample_rate.to_le_bytes());
    out.extend_from_slice(&(sample_rate * 2).to_le_bytes()); // byte rate
    out.extend_from_slice(&2u16.to_le_bytes()); // block align
    out.extend_from_slice(&16u16.to_le_bytes()); // bits per sample
    out.extend_from_slice(b"data");
    out.extend_from_slice(&data_len.to_le_bytes());
    out.resize(44 + data_len as usize, 0u8);
    out
}

pub fn test_cloud_asr_connection(
    base_url: &str,
    model: &str,
    api_key: &str,
) -> Result<(u128, String), String> {
    let endpoint = build_transcription_endpoint(base_url);
    if !endpoint.starts_with("https://") && !endpoint.starts_with("http://") {
        return Err("Base URL 必须以 http:// 或 https:// 开头".to_string());
    }
    if model.trim().is_empty() {
        return Err("请先填写 ASR 模型名称".to_string());
    }
    let wav_bytes = build_silence_wav_bytes(16_000, 600);
    let ts = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let tmp_wav = std::env::temp_dir().join(format!("livesub_asr_ping_{}_{}.wav", std::process::id(), ts));
    fs::write(&tmp_wav, &wav_bytes).map_err(|e| format!("写入测速音频失败: {}", e))?;

    let started = Instant::now();
    let mut cmd = new_hidden_cmd("curl.exe");
    cmd.args(["-sS", "-m", "20", "-w", "\n%{http_code}", "-X", "POST", &endpoint]);
    if !api_key.trim().is_empty() {
        cmd.arg("-H").arg(format!("Authorization: Bearer {}", api_key.trim()));
    }
    cmd.arg("-F")
        .arg(format!("file=@{}", tmp_wav.display()))
        .arg("-F")
        .arg(format!("model={}", model.trim()))
        .arg("-F")
        .arg("response_format=json");

    let out = cmd.output();
    let _ = fs::remove_file(&tmp_wav);
    let out = out.map_err(|e| format!("启动 curl.exe 失败: {}", e))?;
    let latency_ms = started.elapsed().as_millis();
    if !out.status.success() {
        let err = String::from_utf8_lossy(&out.stderr);
        return Err(format!("连接 ASR API 失败: {}", err.trim()));
    }
    let raw = String::from_utf8_lossy(&out.stdout);
    let (body, code_str) = match raw.rsplit_once('\n') {
        Some((b, c)) => (b.trim(), c.trim()),
        None => ("", raw.trim()),
    };
    let status: u16 = code_str.parse().unwrap_or(0);
    if !(200..300).contains(&status) {
        let hint = serde_json::from_str::<Value>(body)
            .ok()
            .and_then(|v| v.pointer("/error/message").and_then(Value::as_str).map(String::from))
            .unwrap_or_else(|| body.chars().take(160).collect());
        return Err(format!("HTTP {} · {}", status, hint));
    }
    Ok((latency_ms, format!("接口可用，已返回响应（{} ms）", latency_ms)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn asr_hardware_recommendation_tiers() {
        let low = recommend_asr_for_hardware(27.7, 4.0, true);
        assert_eq!(low.default_model, "qwen3-asr-1.7b");
        assert_eq!(low.alt_model, "whisper-large-v3-turbo-q5");

        let high = recommend_asr_for_hardware(32.0, 12.0, true);
        assert_eq!(high.default_model, "whisper-large-v3-turbo");
        assert_eq!(high.alt_model, "qwen3-asr-1.7b");
    }

    #[test]
    fn parses_and_shifts_cloud_asr_srt_and_json() {
        let srt = "1\n00:00:01,000 --> 00:00:02,500\nHello world\n\n";
        let shifted = parse_cloud_asr_response(srt, 480_000, 10_000);
        assert_eq!(shifted.len(), 1);
        assert_eq!(shifted[0].start_ms, 481_000);
        assert_eq!(shifted[0].end_ms, 482_500);
        assert_eq!(shifted[0].source, "Hello world");

        let json_body = r#"{"text":"Testing silence"}"#;
        let from_json = parse_cloud_asr_response(json_body, 60_000, 5_000);
        assert_eq!(from_json.len(), 1);
        assert_eq!(from_json[0].start_ms, 60_000);
        assert_eq!(from_json[0].end_ms, 65_000);
        assert_eq!(from_json[0].source, "Testing silence");
    }

    #[test]
    fn builds_valid_minimal_wav_header() {
        let wav = build_silence_wav_bytes(16_000, 600);
        assert_eq!(&wav[0..4], b"RIFF");
        assert_eq!(&wav[8..12], b"WAVE");
        assert_eq!(&wav[36..40], b"data");
        assert_eq!(wav.len(), 44 + 16_000 * 600 / 1000 * 2);
    }
}
