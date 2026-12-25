//! Hardware probe, Ollama translation model catalog/download manager, and version update checker.

use crate::worker::NodeState;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::cmp::Ordering;
use std::collections::HashMap;
use std::fs;
use std::io::{BufRead, BufReader, Read};
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex};
use std::thread;
use sub_asr::{
    discover_llama_cpp_dir, discover_ort_dll, discover_qwen3_model_dir, discover_silero_vad_onnx,
};
use sub_translate::{ensure_ollama_running, probe_ollama_models};

#[cfg(windows)]
use std::os::windows::process::CommandExt;

#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

pub const APP_VERSION: &str = "0.5.1";
pub const TV_COMPANION_VERSION: &str = "0.5.0-demo";

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct NodeUserConfig {
    pub selected_llm: Option<String>,
    pub update_manifest_url: String,
    pub subtitle_pacing: String, // "compact" | "standard" | "relaxed"
    pub llm_backend: String, // "ollama" | "api"
    pub api_preset: String,
    pub api_base_url: String,
    pub api_model: String,
    pub api_keys_enc: HashMap<String, String>,
    pub asr_backend: String, // "local" | "api"
    pub selected_asr: Option<String>,
    pub asr_api_preset: String,
    pub asr_api_base_url: String,
    pub asr_api_model: String,
    pub asr_api_keys_enc: HashMap<String, String>,
    pub assrt_token_enc: Option<String>,
}

impl Default for NodeUserConfig {
    fn default() -> Self {
        Self {
            selected_llm: None,
            update_manifest_url: String::new(),
            subtitle_pacing: "standard".to_string(),
            llm_backend: "ollama".to_string(),
            api_preset: "deepseek".to_string(),
            api_base_url: "https://api.deepseek.com/v1".to_string(),
            api_model: "deepseek-chat".to_string(),
            api_keys_enc: HashMap::new(),
            asr_backend: "local".to_string(),
            selected_asr: None,
            asr_api_preset: "groq".to_string(),
            asr_api_base_url: "https://api.groq.com/openai/v1".to_string(),
            asr_api_model: "whisper-large-v3-turbo".to_string(),
            asr_api_keys_enc: HashMap::new(),
            assrt_token_enc: None,
        }
    }
}

pub fn api_presets_json() -> Value {
    json!([
        {
            "id": "deepseek",
            "label": "DeepSeek",
            "base_url": "https://api.deepseek.com/v1",
            "model": "deepseek-chat",
            "requires_key": true
        },
        {
            "id": "qwen",
            "label": "Qwen (通义百炼)",
            "base_url": "https://dashscope.aliyuncs.com/compatible-mode/v1",
            "model": "qwen-plus",
            "requires_key": true
        },
        {
            "id": "gemini",
            "label": "Gemini",
            "base_url": "https://generativelanguage.googleapis.com/v1beta/openai",
            "model": "gemini-2.5-flash",
            "requires_key": true
        },
        {
            "id": "glm",
            "label": "智谱 GLM",
            "base_url": "https://open.bigmodel.cn/api/paas/v4",
            "model": "glm-4-flash",
            "requires_key": true
        },
        {
            "id": "siliconflow",
            "label": "SiliconFlow",
            "base_url": "https://api.siliconflow.cn/v1",
            "model": "Qwen/Qwen2.5-7B-Instruct",
            "requires_key": true
        },
        {
            "id": "modelscope",
            "label": "ModelScope",
            "base_url": "https://api-inference.modelscope.cn/v1",
            "model": "Qwen/Qwen2.5-7B-Instruct",
            "requires_key": true
        },
        {
            "id": "kimi",
            "label": "Kimi (Moonshot)",
            "base_url": "https://api.moonshot.cn/v1",
            "model": "moonshot-v1-8k",
            "requires_key": true
        },
        {
            "id": "llama_cpp_local",
            "label": "本机 llama.cpp",
            "base_url": "http://127.0.0.1:8080/v1",
            "model": "gemma-4-e2b-it",
            "requires_key": false
        },
        {
            "id": "custom",
            "label": "自定义 OpenAI 兼容",
            "base_url": "",
            "model": "",
            "requires_key": true
        }
    ])
}

pub fn mask_api_key(key: &str) -> String {
    let t = key.trim();
    if t.is_empty() {
        return String::new();
    }
    let chars: Vec<char> = t.chars().collect();
    if chars.len() <= 8 {
        return "****".to_string();
    }
    let head: String = chars[..4].iter().collect();
    let tail: String = chars[chars.len() - 4..].iter().collect();
    format!("{}****{}", head, tail)
}

const B64_TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

fn base64_encode(input: &[u8]) -> String {
    let mut out = String::with_capacity(((input.len() + 2) / 3) * 4);
    let mut i = 0;
    while i < input.len() {
        let b0 = input[i] as u32;
        let b1 = if i + 1 < input.len() { input[i + 1] as u32 } else { 0 };
        let b2 = if i + 2 < input.len() { input[i + 2] as u32 } else { 0 };
        let triple = (b0 << 16) | (b1 << 8) | b2;
        out.push(B64_TABLE[((triple >> 18) & 0x3F) as usize] as char);
        out.push(B64_TABLE[((triple >> 12) & 0x3F) as usize] as char);
        out.push(if i + 1 < input.len() {
            B64_TABLE[((triple >> 6) & 0x3F) as usize] as char
        } else {
            '='
        });
        out.push(if i + 2 < input.len() {
            B64_TABLE[(triple & 0x3F) as usize] as char
        } else {
            '='
        });
        i += 3;
    }
    out
}

fn b64_val(b: u8) -> Option<u32> {
    match b {
        b'A'..=b'Z' => Some((b - b'A') as u32),
        b'a'..=b'z' => Some((b - b'a' + 26) as u32),
        b'0'..=b'9' => Some((b - b'0' + 52) as u32),
        b'+' => Some(62),
        b'/' => Some(63),
        _ => None,
    }
}

fn base64_decode(input: &str) -> Result<Vec<u8>, String> {
    let bytes: Vec<u8> = input
        .bytes()
        .filter(|b| !b.is_ascii_whitespace())
        .collect();
    if bytes.is_empty() {
        return Ok(Vec::new());
    }
    if bytes.len() % 4 != 0 {
        return Err("base64 长度非法".to_string());
    }
    let mut out = Vec::with_capacity((bytes.len() / 4) * 3);
    let mut i = 0;
    while i < bytes.len() {
        let a = b64_val(bytes[i]).ok_or_else(|| "base64 字符非法".to_string())?;
        let b = b64_val(bytes[i + 1]).ok_or_else(|| "base64 字符非法".to_string())?;
        let c_pad = bytes[i + 2] == b'=';
        let d_pad = bytes[i + 3] == b'=';
        let c = if c_pad { 0 } else { b64_val(bytes[i + 2]).ok_or_else(|| "base64 字符非法".to_string())? };
        let d = if d_pad { 0 } else { b64_val(bytes[i + 3]).ok_or_else(|| "base64 字符非法".to_string())? };
        let triple = (a << 18) | (b << 12) | (c << 6) | d;
        out.push(((triple >> 16) & 0xFF) as u8);
        if !c_pad {
            out.push(((triple >> 8) & 0xFF) as u8);
        }
        if !d_pad {
            out.push((triple & 0xFF) as u8);
        }
        i += 4;
    }
    Ok(out)
}

#[cfg(windows)]
pub fn dpapi_encrypt_key(plain: &str) -> Result<String, String> {
    use std::ptr;
    use windows::core::PCWSTR;
    use windows::Win32::Foundation::{HLOCAL, LocalFree};
    use windows::Win32::Security::Cryptography::{CryptProtectData, CRYPT_INTEGER_BLOB};

    let bytes = plain.as_bytes();
    let in_blob = CRYPT_INTEGER_BLOB {
        cbData: bytes.len() as u32,
        pbData: bytes.as_ptr() as *mut u8,
    };
    let mut out_blob = CRYPT_INTEGER_BLOB {
        cbData: 0,
        pbData: ptr::null_mut(),
    };
    let ok = unsafe {
        CryptProtectData(
            &in_blob,
            PCWSTR::null(),
            None,
            None,
            None,
            0,
            &mut out_blob,
        )
    };
    if let Err(e) = ok {
        return Err(format!("DPAPI 加密失败: {}", e));
    }
    let slice = unsafe { std::slice::from_raw_parts(out_blob.pbData, out_blob.cbData as usize) };
    let encoded = format!("dpapi:{}", base64_encode(slice));
    unsafe {
        let _ = LocalFree(HLOCAL(out_blob.pbData as _));
    }
    Ok(encoded)
}

#[cfg(windows)]
pub fn dpapi_decrypt_key(stored: &str) -> Result<String, String> {
    use std::ptr;
    use windows::Win32::Foundation::{HLOCAL, LocalFree};
    use windows::Win32::Security::Cryptography::{CryptUnprotectData, CRYPT_INTEGER_BLOB};

    let b64 = stored
        .strip_prefix("dpapi:")
        .ok_or_else(|| "密钥格式非法".to_string())?;
    let raw = base64_decode(b64)?;
    let in_blob = CRYPT_INTEGER_BLOB {
        cbData: raw.len() as u32,
        pbData: raw.as_ptr() as *mut u8,
    };
    let mut out_blob = CRYPT_INTEGER_BLOB {
        cbData: 0,
        pbData: ptr::null_mut(),
    };
    let ok = unsafe {
        CryptUnprotectData(
            &in_blob,
            None,
            None,
            None,
            None,
            0,
            &mut out_blob,
        )
    };
    if let Err(e) = ok {
        return Err(format!("DPAPI 解密失败: {}", e));
    }
    let slice = unsafe { std::slice::from_raw_parts(out_blob.pbData, out_blob.cbData as usize) };
    let plain = String::from_utf8(slice.to_vec()).map_err(|e| format!("密钥编码错误: {}", e));
    unsafe {
        let _ = LocalFree(HLOCAL(out_blob.pbData as _));
    }
    plain
}

#[cfg(not(windows))]
pub fn dpapi_encrypt_key(plain: &str) -> Result<String, String> {
    Ok(format!("dpapi:{}", base64_encode(plain.as_bytes())))
}

#[cfg(not(windows))]
pub fn dpapi_decrypt_key(stored: &str) -> Result<String, String> {
    let b64 = stored
        .strip_prefix("dpapi:")
        .ok_or_else(|| "密钥格式非法".to_string())?;
    let raw = base64_decode(b64)?;
    String::from_utf8(raw).map_err(|e| e.to_string())
}

impl NodeUserConfig {
    fn config_path() -> Option<PathBuf> {
        let base = std::env::var_os("LOCALAPPDATA")?;
        Some(PathBuf::from(base).join("LiveSub").join("node_config.json"))
    }

    pub fn load() -> Self {
        let Some(path) = Self::config_path() else {
            return Self::default();
        };
        let Ok(raw) = fs::read_to_string(path) else {
            return Self::default();
        };
        serde_json::from_str::<Self>(&raw).unwrap_or_default()
    }

    pub fn save(&self) -> Result<(), String> {
        let path = Self::config_path().ok_or_else(|| "无法定位 LOCALAPPDATA 目录".to_string())?;
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).map_err(|e| format!("创建配置目录失败: {}", e))?;
        }
        let body = serde_json::to_string_pretty(self).map_err(|e| e.to_string())?;
        fs::write(&path, body).map_err(|e| format!("保存节点配置失败: {}", e))
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ModelRecommendation {
    pub default_model: String,
    pub high_quality_model: String,
    pub reason: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HardwareProfile {
    pub cpu: String,
    pub logical_cores: usize,
    pub ram_gb: f64,
    pub gpu: String,
    pub gpu_vram_gb: f64,
    pub vulkan_available: bool,
    pub qwen3_ready: bool,
    pub silero_vad_ready: bool,
    pub ffmpeg_ready: bool,
    pub ollama_installed: bool,
    pub ollama_running: bool,
    pub recommendation: ModelRecommendation,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ModelCatalogEntry {
    pub id: String,
    pub name: String,
    pub size_label: String,
    pub description: String,
    pub tag: String,
    pub recommended: bool,
    pub installed: bool,
    pub active: bool,
    pub custom: bool,
    pub pull_state: Option<PullProgress>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PullProgress {
    pub target: String,
    pub status: String, // "running" | "done" | "failed"
    pub percent: u8,
    pub detail: String,
}

pub type PullProgressMap = Arc<Mutex<HashMap<String, PullProgress>>>;

struct PresetModelSpec {
    id: &'static str,
    name: &'static str,
    size_label: &'static str,
    description: &'static str,
    tag: &'static str,
}

const PRESET_LLM_MODELS: &[PresetModelSpec] = &[
    PresetModelSpec {
        id: "gemma4:e2b",
        name: "Gemma 4 E2B",
        size_label: "约 4.6 GB",
        description: "多语种影视剧翻译极速首选，低显存核显/笔记本稳健运行。",
        tag: "极速均衡",
    },
    PresetModelSpec {
        id: "gemma4:e4b",
        name: "Gemma 4 E4B",
        size_label: "约 9.6 GB",
        description: "更高上下文理解与润色质感，德语/法语等欧洲小语种与多语混说表现明显优于 2B 模型（适合 ≥24 GB 内存或 8 GB+ 独显）。",
        tag: "德语/小语种推荐",
    },
    PresetModelSpec {
        id: "qwen2.5:7b",
        name: "Qwen 2.5 7B",
        size_label: "约 4.7 GB",
        description: "中文表达自然顺口，英文转中文口语字幕表现稳定。",
        tag: "中文自然",
    },
    PresetModelSpec {
        id: "qwen3:8b",
        name: "Qwen 3 8B",
        size_label: "约 5.2 GB",
        description: "新一代多语种理解强劲，德语/法语等欧洲小语种与英西日混说剧集表现明显优于 2B 模型。",
        tag: "多语强悍",
    },
    PresetModelSpec {
        id: "gemma4:26b",
        name: "Gemma 4 26B",
        size_label: "约 17 GB",
        description: "旗舰级译制质量，建议 20 GB+ 显存或大内存桌面工作站。",
        tag: "旗舰高配",
    },
];

pub fn recommend_for_hardware(
    ram_gb: f64,
    gpu_vram_gb: f64,
    vulkan_available: bool,
) -> ModelRecommendation {
    let vk_hint = if vulkan_available {
        "（Vulkan 已就绪）"
    } else {
        "（未检测到 Vulkan 加速库）"
    };
    if gpu_vram_gb >= 20.0 {
        ModelRecommendation {
            default_model: "gemma4:e4b".to_string(),
            high_quality_model: "gemma4:26b".to_string(),
            reason: format!(
                "检测到高显存独显（{:.0} GB 显存 / {:.1} GB 内存）{}：推荐日常使用 gemma4:e4b，追求极致译制也可自由选择旗舰 gemma4:26b。",
                gpu_vram_gb, ram_gb, vk_hint
            ),
        }
    } else if gpu_vram_gb >= 8.0 || ram_gb >= 24.0 {
        ModelRecommendation {
            default_model: "gemma4:e2b".to_string(),
            high_quality_model: "gemma4:e4b".to_string(),
            reason: format!(
                "检测到 {:.1} GB 内存 / {:.1} GB 显存{}：推荐极速日常 gemma4:e2b，追求更佳翻译质感可自由切换 gemma4:e4b 或 qwen3:8b。",
                ram_gb, gpu_vram_gb, vk_hint
            ),
        }
    } else {
        ModelRecommendation {
            default_model: "gemma4:e2b".to_string(),
            high_quality_model: "gemma4:e2b".to_string(),
            reason: format!(
                "检测到 {:.1} GB 内存 / {:.1} GB 显存{}：推荐轻量极速的 gemma4:e2b，兼顾速度与内存余量防爆显存。",
                ram_gb, gpu_vram_gb, vk_hint
            ),
        }
    }
}

fn new_hidden_cmd(program: &str) -> Command {
    let mut cmd = Command::new(program);
    #[cfg(windows)]
    cmd.creation_flags(CREATE_NO_WINDOW);
    cmd
}

pub fn probe_ollama_installed() -> bool {
    new_hidden_cmd("ollama")
        .arg("--version")
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .map(|s| s.success())
        .unwrap_or(false)
}

fn detect_windows_cim_summary() -> (String, f64, String, f64) {
    let script = r#"
$ErrorActionPreference='SilentlyContinue'
$cpu = (Get-CimInstance Win32_Processor | Select-Object -First 1 -ExpandProperty Name)
$ramBytes = (Get-CimInstance Win32_ComputerSystem | Select-Object -First 1 -ExpandProperty TotalPhysicalMemory)
$gpus = @(Get-CimInstance Win32_VideoController)
$bestGpu = $gpus | Sort-Object AdapterRAM -Descending | Select-Object -First 1
$gpuName = $bestGpu.Name
$vramBytes = if ($bestGpu.AdapterRAM) { [double]$bestGpu.AdapterRAM } else { 0 }
[PSCustomObject]@{
  cpu = [string]$cpu
  ram_gb = [Math]::Round(([double]$ramBytes / 1GB), 1)
  gpu = [string]$gpuName
  vram_gb = [Math]::Round(($vramBytes / 1GB), 1)
} | ConvertTo-Json -Compress
"#;
    let out = new_hidden_cmd("powershell")
        .args(["-NoProfile", "-Command", script])
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .output();

    if let Ok(o) = out {
        if o.status.success() {
            if let Ok(v) = serde_json::from_slice::<Value>(&o.stdout) {
                let cpu = v
                    .get("cpu")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .unwrap_or("未知 CPU")
                    .to_string();
                let ram_gb = v.get("ram_gb").and_then(Value::as_f64).unwrap_or(0.0);
                let gpu = v
                    .get("gpu")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .unwrap_or("未知显卡")
                    .to_string();
                let vram_gb = v.get("vram_gb").and_then(Value::as_f64).unwrap_or(0.0);
                return (cpu, ram_gb, gpu, vram_gb);
            }
        }
    }
    ("未知 CPU".to_string(), 0.0, "未知显卡".to_string(), 0.0)
}

pub fn detect_hardware_profile(ollama_url: &str, ffmpeg_ready: bool) -> HardwareProfile {
    let logical_cores = thread::available_parallelism().map(|n| n.get()).unwrap_or(4);
    let (cpu, ram_gb, gpu, gpu_vram_gb) = detect_windows_cim_summary();
    let vulkan_available = discover_llama_cpp_dir(None).is_some() && discover_ort_dll(None).is_some();
    let qwen3_ready = discover_qwen3_model_dir(None).is_some();
    let silero_vad_ready = discover_silero_vad_onnx().is_some();
    let ollama_installed = probe_ollama_installed();
    let ollama_running = probe_ollama_models(ollama_url).is_ok();
    let recommendation = recommend_for_hardware(ram_gb, gpu_vram_gb, vulkan_available);

    HardwareProfile {
        cpu,
        logical_cores,
        ram_gb,
        gpu,
        gpu_vram_gb,
        vulkan_available,
        qwen3_ready,
        silero_vad_ready,
        ffmpeg_ready,
        ollama_installed,
        ollama_running,
        recommendation,
    }
}

pub fn build_catalog_payload(
    hw: &HardwareProfile,
    installed_models: &[String],
    active_model: &str,
    pulls: &PullProgressMap,
) -> Value {
    let pull_map = pulls.lock().unwrap().clone();
    let mut entries: Vec<ModelCatalogEntry> = Vec::new();
    let mut seen_lower: Vec<String> = Vec::new();

    for spec in PRESET_LLM_MODELS {
        let lower = spec.id.to_ascii_lowercase();
        seen_lower.push(lower.clone());
        let installed = installed_models
            .iter()
            .any(|m| m.eq_ignore_ascii_case(spec.id));
        let active = active_model.eq_ignore_ascii_case(spec.id);
        let recommended = hw
            .recommendation
            .default_model
            .eq_ignore_ascii_case(spec.id)
            || hw
                .recommendation
                .high_quality_model
                .eq_ignore_ascii_case(spec.id);
        entries.push(ModelCatalogEntry {
            id: spec.id.to_string(),
            name: spec.name.to_string(),
            size_label: spec.size_label.to_string(),
            description: spec.description.to_string(),
            tag: spec.tag.to_string(),
            recommended,
            installed,
            active,
            custom: false,
            pull_state: pull_map.get(spec.id).cloned(),
        });
    }

    // Surface any extra Ollama models already present on the user's machine.
    for m in installed_models {
        let lower = m.to_ascii_lowercase();
        if lower.contains("embed") || seen_lower.contains(&lower) {
            continue;
        }
        seen_lower.push(lower);
        entries.push(ModelCatalogEntry {
            id: m.clone(),
            name: m.clone(),
            size_label: "已在本机".to_string(),
            description: "检测到你本机 Ollama 已下载的模型，可直接设为默认翻译引擎。".to_string(),
            tag: "本机已有".to_string(),
            recommended: false,
            installed: true,
            active: active_model.eq_ignore_ascii_case(m),
            custom: true,
            pull_state: pull_map.get(m).cloned(),
        });
    }

    json!({
        "hardware": hw,
        "active_model": active_model,
        "ollama_install_state": pull_map.get("__ollama__"),
        "models": entries
    })
}

pub fn parse_pull_percent(line: &str) -> Option<u8> {
    let pct_idx = line.find('%')?;
    let prefix = &line[..pct_idx];
    let digits: String = prefix
        .chars()
        .rev()
        .take_while(|c| c.is_ascii_digit())
        .collect::<Vec<_>>()
        .into_iter()
        .rev()
        .collect();
    let val: u8 = digits.parse().ok()?;
    Some(val.min(100))
}

fn is_valid_ollama_model_name(name: &str) -> bool {
    let t = name.trim();
    !t.is_empty()
        && t.len() <= 80
        && t.chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, ':' | '.' | '_' | '-' | '/'))
}

pub fn start_ollama_pull(
    model: String,
    ollama_url: String,
    pulls: PullProgressMap,
    state: Arc<Mutex<NodeState>>,
) -> Result<(), String> {
    if !is_valid_ollama_model_name(&model) {
        return Err("模型名称格式不合法".to_string());
    }
    if !probe_ollama_installed() {
        return Err("未检测到 Ollama，请先点击「一键安装 Ollama」".to_string());
    }
    {
        let mut map = pulls.lock().unwrap();
        if let Some(cur) = map.get(&model) {
            if cur.status == "running" {
                return Err(format!("{} 正在下载中", model));
            }
        }
        map.insert(
            model.clone(),
            PullProgress {
                target: model.clone(),
                status: "running".to_string(),
                percent: 2,
                detail: "正在启动 Ollama 并连接镜像...".to_string(),
            },
        );
    }

    let m = model.clone();
    thread::Builder::new()
        .name("ollama-pull".to_string())
        .spawn(move || {
            let _ = ensure_ollama_running(&ollama_url);
            let mut cmd = new_hidden_cmd("ollama");
            cmd.args(["pull", &m])
                .stdout(Stdio::piped())
                .stderr(Stdio::piped());

            match cmd.spawn() {
                Ok(mut child) => {
                    let stderr_opt = child.stderr.take();
                    let pulls_err = pulls.clone();
                    let m_err = m.clone();
                    let err_thread = stderr_opt.map(|err_pipe| {
                        thread::spawn(move || read_pull_stream(err_pipe, &m_err, &pulls_err))
                    });
                    if let Some(out_pipe) = child.stdout.take() {
                        read_pull_stream(out_pipe, &m, &pulls);
                    }
                    let last_err = err_thread
                        .and_then(|h| h.join().ok())
                        .flatten()
                        .unwrap_or_default();
                    let status = child.wait();
                    let mut map = pulls.lock().unwrap();
                    match status {
                        Ok(s) if s.success() => {
                            map.insert(
                                m.clone(),
                                PullProgress {
                                    target: m.clone(),
                                    status: "done".to_string(),
                                    percent: 100,
                                    detail: format!("{} 下载完成，可设为默认", m),
                                },
                            );
                            drop(map);
                            if let Ok(mut st) = state.lock() {
                                st.refresh_capabilities();
                            }
                        }
                        _ => {
                            map.insert(
                                m.clone(),
                                PullProgress {
                                    target: m.clone(),
                                    status: "failed".to_string(),
                                    percent: 0,
                                    detail: if last_err.is_empty() {
                                        "下载失败，请检查网络连接或 Ollama 状态".to_string()
                                    } else {
                                        last_err
                                    },
                                },
                            );
                        }
                    }
                }
                Err(e) => {
                    pulls.lock().unwrap().insert(
                        m.clone(),
                        PullProgress {
                            target: m,
                            status: "failed".to_string(),
                            percent: 0,
                            detail: format!("无法启动 ollama pull: {}", e),
                        },
                    );
                }
            }
        })
        .map_err(|e| format!("启动下载线程失败: {}", e))?;

    Ok(())
}

fn read_pull_stream<R: Read>(pipe: R, model: &str, pulls: &PullProgressMap) -> Option<String> {
    let mut reader = BufReader::new(pipe);
    let mut buf = Vec::with_capacity(256);
    let mut last_line = None;
    loop {
        buf.clear();
        let n = reader.read_until(b'\n', &mut buf).ok()?;
        if n == 0 {
            break;
        }
        let chunk = String::from_utf8_lossy(&buf);
        for segment in chunk.split('\r') {
            let clean = strip_ansi(segment).trim().to_string();
            if clean.is_empty() {
                continue;
            }
            last_line = Some(clean.clone());
            let pct = parse_pull_percent(&clean);
            let mut map = pulls.lock().unwrap();
            let prev_pct = map.get(model).map(|p| p.percent).unwrap_or(2);
            map.insert(
                model.to_string(),
                PullProgress {
                    target: model.to_string(),
                    status: "running".to_string(),
                    percent: pct.unwrap_or(prev_pct).max(prev_pct).min(99),
                    detail: clean.chars().take(120).collect(),
                },
            );
        }
    }
    last_line
}

fn strip_ansi(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut chars = input.chars().peekable();
    while let Some(ch) = chars.next() {
        if ch == '\u{1b}' {
            while let Some(next) = chars.next() {
                if next.is_ascii_alphabetic() {
                    break;
                }
            }
        } else {
            out.push(ch);
        }
    }
    out
}

pub fn delete_ollama_model(model: &str, state: &Arc<Mutex<NodeState>>) -> Result<(), String> {
    if !is_valid_ollama_model_name(model) {
        return Err("模型名称格式不合法".to_string());
    }
    let out = new_hidden_cmd("ollama")
        .args(["rm", model])
        .output()
        .map_err(|e| format!("无法执行 ollama rm: {}", e))?;
    if !out.status.success() {
        let err = String::from_utf8_lossy(&out.stderr);
        return Err(format!("删除失败: {}", err.trim()));
    }
    if let Ok(mut st) = state.lock() {
        st.refresh_capabilities();
    }
    Ok(())
}

pub fn start_install_ollama_winget(
    pulls: PullProgressMap,
    state: Arc<Mutex<NodeState>>,
) -> Result<(), String> {
    {
        let mut map = pulls.lock().unwrap();
        if let Some(cur) = map.get("__ollama__") {
            if cur.status == "running" {
                return Err("Ollama 正在安装中".to_string());
            }
        }
        map.insert(
            "__ollama__".to_string(),
            PullProgress {
                target: "__ollama__".to_string(),
                status: "running".to_string(),
                percent: 15,
                detail: "正在通过 winget 安装 Ollama...".to_string(),
            },
        );
    }

    thread::Builder::new()
        .name("install-ollama".to_string())
        .spawn(move || {
            let out = new_hidden_cmd("winget")
                .args([
                    "install",
                    "-e",
                    "--id",
                    "Ollama.Ollama",
                    "--accept-package-agreements",
                    "--accept-source-agreements",
                ])
                .output();
            let mut map = pulls.lock().unwrap();
            match out {
                Ok(o) if o.status.success() => {
                    map.insert(
                        "__ollama__".to_string(),
                        PullProgress {
                            target: "__ollama__".to_string(),
                            status: "done".to_string(),
                            percent: 100,
                            detail: "Ollama 安装完成".to_string(),
                        },
                    );
                    drop(map);
                    if let Ok(mut st) = state.lock() {
                        st.hardware.ollama_installed = probe_ollama_installed();
                        st.refresh_capabilities();
                    }
                }
                Ok(o) => {
                    let msg = String::from_utf8_lossy(&o.stderr).trim().to_string();
                    map.insert(
                        "__ollama__".to_string(),
                        PullProgress {
                            target: "__ollama__".to_string(),
                            status: "failed".to_string(),
                            percent: 0,
                            detail: if msg.is_empty() {
                                "winget 安装未成功，可前往 ollama.com 手动安装".to_string()
                            } else {
                                msg
                            },
                        },
                    );
                }
                Err(e) => {
                    map.insert(
                        "__ollama__".to_string(),
                        PullProgress {
                            target: "__ollama__".to_string(),
                            status: "failed".to_string(),
                            percent: 0,
                            detail: format!("未找到 winget: {}", e),
                        },
                    );
                }
            }
        })
        .map_err(|e| format!("启动安装线程失败: {}", e))?;
    Ok(())
}

// ----- Version update checking -----

fn parse_semver_tuple(raw: &str) -> (u32, u32, u32) {
    let trimmed = raw
        .trim()
        .trim_start_matches(['v', 'V'])
        .split(['-', '+'])
        .next()
        .unwrap_or("0.0.0");
    let mut parts = trimmed.split('.').map(|s| s.parse::<u32>().unwrap_or(0));
    (
        parts.next().unwrap_or(0),
        parts.next().unwrap_or(0),
        parts.next().unwrap_or(0),
    )
}

pub fn compare_semver(a: &str, b: &str) -> Ordering {
    parse_semver_tuple(a).cmp(&parse_semver_tuple(b))
}

pub fn check_for_update(manifest_url: &str) -> Value {
    let url = manifest_url.trim();
    if url.is_empty() {
        return json!({
            "ok": true,
            "configured": false,
            "has_update": false,
            "current_version": APP_VERSION,
            "latest_version": APP_VERSION,
            "tv_version": TV_COMPANION_VERSION,
            "download_url": "",
            "notes": "",
            "message": format!(
                "当前为最新内测版 v{}（暂未配置远端更新源；正式发版后可填入 GitHub Releases 或 JSON 清单地址实现在线检测）",
                APP_VERSION
            )
        });
    }

    if let Err(err) = crate::online_subs::validate_public_https_url(url) {
        return json!({
            "ok": false,
            "configured": true,
            "has_update": false,
            "current_version": APP_VERSION,
            "tv_version": TV_COMPANION_VERSION,
            "message": format!("安全限制：{}", err)
        });
    }

    let ua = format!("LiveSubNode/{}", APP_VERSION);
    let resp = sub_translate::winhttp_client::http_request(
        "GET",
        url,
        &[("User-Agent", ua.as_str())],
        None,
        8_000,
    );

    match resp {
        Ok(r) if (200..300).contains(&r.status) => {
            let Ok(v) = serde_json::from_str::<Value>(&r.body) else {
                return json!({
                    "ok": false,
                    "configured": true,
                    "has_update": false,
                    "current_version": APP_VERSION,
                    "tv_version": TV_COMPANION_VERSION,
                    "message": "更新源返回内容不是有效 JSON"
                });
            };
            let latest = v
                .get("tag_name")
                .or_else(|| v.get("version"))
                .and_then(Value::as_str)
                .unwrap_or(APP_VERSION)
                .trim_start_matches(['v', 'V'])
                .to_string();
            let raw_dl = v
                .get("download_url")
                .or_else(|| v.get("html_url"))
                .and_then(Value::as_str)
                .unwrap_or("")
                .trim();
            let dl_url = if crate::online_subs::validate_public_https_url(raw_dl).is_ok() {
                raw_dl.to_string()
            } else {
                String::new()
            };
            let notes = v
                .get("notes")
                .or_else(|| v.get("body"))
                .and_then(Value::as_str)
                .unwrap_or("")
                .chars()
                .take(400)
                .collect::<String>();
            let has_update = compare_semver(&latest, APP_VERSION) == Ordering::Greater;
            let message = if has_update {
                format!("发现新版本 v{}（当前 v{}）", latest, APP_VERSION)
            } else {
                format!("已是最新版本 v{}", APP_VERSION)
            };
            json!({
                "ok": true,
                "configured": true,
                "has_update": has_update,
                "current_version": APP_VERSION,
                "latest_version": latest,
                "tv_version": TV_COMPANION_VERSION,
                "download_url": dl_url,
                "notes": notes,
                "message": message
            })
        }
        Ok(r) => json!({
            "ok": false,
            "configured": true,
            "has_update": false,
            "current_version": APP_VERSION,
            "tv_version": TV_COMPANION_VERSION,
            "message": format!("连接更新源失败: HTTP {}", r.status)
        }),
        Err(e) => json!({
            "ok": false,
            "configured": true,
            "has_update": false,
            "current_version": APP_VERSION,
            "tv_version": TV_COMPANION_VERSION,
            "message": format!("检查更新异常: {}", e)
        }),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hardware_recommendation_tiers() {
        let low = recommend_for_hardware(16.0, 4.0, true);
        assert_eq!(low.default_model, "gemma4:e2b");
        assert_eq!(low.high_quality_model, "gemma4:e2b");

        let mid = recommend_for_hardware(32.0, 4.0, true);
        assert_eq!(mid.default_model, "gemma4:e2b");
        assert_eq!(mid.high_quality_model, "gemma4:e4b");

        let high = recommend_for_hardware(64.0, 24.0, true);
        assert_eq!(high.default_model, "gemma4:e4b");
        assert_eq!(high.high_quality_model, "gemma4:26b");
    }

    #[test]
    fn compares_semver_cleanly() {
        assert_eq!(compare_semver("v0.4.1", "0.4.0"), Ordering::Greater);
        assert_eq!(compare_semver("0.4.0-demo", "v0.4.0"), Ordering::Equal);
        assert_eq!(compare_semver("0.3.9", "0.4.0"), Ordering::Less);
        assert_eq!(compare_semver("1.0.0", "0.99.9"), Ordering::Greater);
    }

    #[test]
    fn parses_ollama_pull_percentage() {
        assert_eq!(parse_pull_percent("pulling manifest 42% ▕████   ▏"), Some(42));
        assert_eq!(parse_pull_percent("100% done"), Some(100));
        assert_eq!(parse_pull_percent("verifying sha256 digest"), None);
    }

    #[test]
    fn dpapi_roundtrip_and_mask() {
        let secret = "sk-test-1234567890abcdef";
        let enc = dpapi_encrypt_key(secret).expect("dpapi encrypt");
        assert!(enc.starts_with("dpapi:"));
        assert!(!enc.contains(secret));
        let dec = dpapi_decrypt_key(&enc).expect("dpapi decrypt");
        assert_eq!(dec, secret);
        assert_eq!(mask_api_key(secret), "sk-t****cdef");
        assert_eq!(mask_api_key("short"), "****");
    }

    #[test]
    fn check_for_update_blocks_insecure_and_ssrf_urls() {
        for bad in [
            "http://example.com/latest.json",
            "https://127.0.0.1/latest.json",
            "https://192.168.1.1/latest.json",
            "https://10.0.0.1/latest.json",
        ] {
            let res = check_for_update(bad);
            assert_eq!(res.get("ok").and_then(Value::as_bool), Some(false), "should reject {bad}");
        }
    }
}
