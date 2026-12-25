//! Serial job queue & two-stage GPU relay worker:
//! Stage 1: Qwen3-ASR-1.7B Vulkan (multilingual / code-switching) -> explicit `drop()` frees iGPU VRAM.
//! Stage 2: Local Ollama `gemma4:e2b` batch context translation (`think: false`).

use crate::media;
use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Sender};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Instant, SystemTime, UNIX_EPOCH};
use sub_asr::{
    discover_llama_cpp_dir, discover_ort_dll, discover_qwen3_model_dir, discover_silero_vad_onnx,
    segment_pcm_with_timestamps, AsrEngine, Qwen3VulkanEngine,
};
use sub_core::{calibrate_subtitles, export_srt_utf8_bom, parse_srt, split_long_subtitles, SubtitleEntry};
use sub_sync::{JobInfo, JobStage, NodeBeacon, NodeCapabilities, NodeKind};
use sub_translate::{
    ensure_ollama_running, probe_ollama_models, OllamaBatchTranslator, OpenAiBatchTranslator,
    DEFAULT_OLLAMA_MODEL, DEFAULT_OLLAMA_URL,
};

#[derive(Debug, Clone)]
pub enum JobRequest {
    TranslateSrt {
        title: String,
        srt_text: String,
        target_lang: String,
        bilingual: bool,
        source_path: Option<String>,
        client_ip: Option<String>,
    },
    FromAudioFile {
        title: String,
        file_path: PathBuf,
        target_lang: String,
        bilingual: bool,
        delete_after: bool,
        source_path: Option<String>,
        client_ip: Option<String>,
    },
    FromLocalPath {
        path: PathBuf,
        target_lang: String,
        bilingual: bool,
        write_sidecar: bool,
    },
    FromLanUrl {
        title: String,
        url: String,
        target_lang: String,
        bilingual: bool,
        source_path: Option<String>,
        client_ip: Option<String>,
    },
}

enum MediaSource<'a> {
    LocalPath(&'a Path),
    LanUrl(&'a str),
}

struct StoredJob {
    info: JobInfo,
    result_srt: Option<Vec<u8>>,
    started_at: Instant,
}

pub struct NodeState {
    pub node_id: String,
    pub node_name: String,
    pub http_port: u16,
    pub lan_ips: Vec<String>,
    pub capabilities: NodeCapabilities,
    pub ollama_model: String,
    pub ollama_url: String,
    pub ollama_models: Vec<String>,
    pub hardware: crate::models::HardwareProfile,
    pub user_config: crate::models::NodeUserConfig,
    pub model_pulls: crate::models::PullProgressMap,
    pub smb_config: crate::smb::SmbConfig,
    pub last_tv_ip: Option<String>,
    pub active_job: Option<String>,
    jobs: HashMap<String, StoredJob>,
    order: Vec<String>,
    seq: u64,
}

impl NodeState {
    pub fn new(node_id: String, node_name: String, http_port: u16) -> Self {
        let user_config = crate::models::NodeUserConfig::load();
        let initial_model = user_config
            .selected_llm
            .clone()
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| DEFAULT_OLLAMA_MODEL.to_string());
        let ffmpeg_ok = media::probe_ffmpeg_available();
        let hardware = crate::models::detect_hardware_profile(DEFAULT_OLLAMA_URL, ffmpeg_ok);
        let mut s = Self {
            node_id,
            node_name,
            http_port,
            lan_ips: sub_sync::detect_lan_ipv4s(),
            capabilities: NodeCapabilities::default(),
            ollama_model: initial_model,
            ollama_url: DEFAULT_OLLAMA_URL.to_string(),
            ollama_models: Vec::new(),
            hardware,
            user_config,
            model_pulls: Arc::new(Mutex::new(HashMap::new())),
            smb_config: crate::smb::SmbConfig::load(),
            last_tv_ip: None,
            active_job: None,
            jobs: HashMap::new(),
            order: Vec::new(),
            seq: 0,
        };
        s.refresh_capabilities();
        s
    }

    pub fn refresh_capabilities(&mut self) {
        self.lan_ips = sub_sync::detect_lan_ipv4s();
        let mut asr = Vec::new();
        let qwen_ok = discover_qwen3_model_dir(None).is_some();
        let vk_ok = discover_llama_cpp_dir(None).is_some() && discover_ort_dll(None).is_some();
        let vad_ok = discover_silero_vad_onnx().is_some();
        let qwen_ready = qwen_ok && vk_ok && vad_ok;

        if self.user_config.asr_backend == "api"
            && !self.user_config.asr_api_base_url.trim().is_empty()
            && !self.user_config.asr_api_model.trim().is_empty()
        {
            asr.push(format!("api:{}", self.user_config.asr_api_model.trim()));
        }
        if let Some(sel_asr) = self.user_config.selected_asr.as_deref() {
            if sel_asr.starts_with("whisper-") && crate::asr_models::is_asr_model_installed(sel_asr) {
                asr.push(sel_asr.to_string());
            }
        }
        if qwen_ready {
            asr.push("qwen3-asr-1.7b-vulkan".to_string());
        }
        for extra in [
            "whisper-large-v3-turbo-q5",
            "whisper-large-v3-turbo",
            "whisper-large-v3-q5",
            "whisper-medium-q5",
        ] {
            if crate::asr_models::is_asr_model_installed(extra)
                && !asr.iter().any(|x| x == extra)
            {
                asr.push(extra.to_string());
            }
        }

        let ffmpeg_ok = media::probe_ffmpeg_available();
        self.hardware.vulkan_available = vk_ok;
        self.hardware.qwen3_ready = qwen_ok;
        self.hardware.silero_vad_ready = vad_ok;
        self.hardware.ffmpeg_ready = ffmpeg_ok;
        self.hardware.ollama_installed = crate::models::probe_ollama_installed();

        let mut translate = Vec::new();
        let is_api_active = self.user_config.llm_backend == "api"
            && !self.user_config.api_base_url.trim().is_empty()
            && !self.user_config.api_model.trim().is_empty();
        if is_api_active {
            translate.push(format!("api:{}", self.user_config.api_model.trim()));
        }

        match probe_ollama_models(&self.ollama_url) {
            Ok(models) => {
                self.hardware.ollama_running = true;
                self.ollama_models = models.clone();
                if !models.is_empty() {
                    let user_pick_present = self
                        .user_config
                        .selected_llm
                        .as_deref()
                        .map(|sel| models.iter().any(|m| m.eq_ignore_ascii_case(sel)))
                        .unwrap_or(false);
                    if user_pick_present {
                        self.ollama_model = self.user_config.selected_llm.clone().unwrap();
                    } else if let Some(m) = pick_preferred_model(&models) {
                        self.ollama_model = m.clone();
                    }
                    for m in models {
                        translate.push(format!("ollama:{}", m));
                    }
                } else {
                    translate.push(format!("ollama:{}(standby)", self.ollama_model));
                }
            }
            Err(_) => {
                self.hardware.ollama_running = false;
                self.ollama_models.clear();
                // Report configured default as standby so clients know Ollama can auto-start.
                translate.push(format!("ollama:{}(standby)", self.ollama_model));
            }
        }

        self.capabilities = NodeCapabilities {
            asr,
            translate,
            extract_media: ffmpeg_ok,
        };
    }

    pub fn beacon(&self) -> NodeBeacon {
        NodeBeacon {
            msg_type: "beacon".to_string(),
            protocol: sub_sync::SUBNODE_PROTOCOL.to_string(),
            node_id: self.node_id.clone(),
            node_name: self.node_name.clone(),
            node_kind: NodeKind::Pc,
            http_port: self.http_port,
            lan_ips: self.lan_ips.clone(),
            capabilities: self.capabilities.clone(),
            status: if self.active_job.is_some() {
                "busy".to_string()
            } else {
                "idle".to_string()
            },
            active_job: self.active_job.clone(),
        }
    }

    fn create_job(&mut self, title: String, mode: &str) -> String {
        self.seq += 1;
        let ts = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);
        let id = format!("job-{}-{}", ts, self.seq);
        let info = JobInfo {
            job_id: id.clone(),
            title,
            mode: mode.to_string(),
            stage: JobStage::Queued,
            progress: 0,
            detail: "排队中".to_string(),
            elapsed_ms: 0,
            subtitle_count: 0,
            sidecar_path: None,
            error: None,
        };
        self.jobs.insert(
            id.clone(),
            StoredJob {
                info,
                result_srt: None,
                started_at: Instant::now(),
            },
        );
        self.order.push(id.clone());
        if self.order.len() > 64 {
            let old = self.order.remove(0);
            self.jobs.remove(&old);
        }
        id
    }

    fn update_job(&mut self, job_id: &str, stage: JobStage, progress: u8, detail: impl Into<String>) {
        if let Some(j) = self.jobs.get_mut(job_id) {
            j.info.stage = stage;
            j.info.progress = progress.min(100);
            j.info.detail = detail.into();
            j.info.elapsed_ms = j.started_at.elapsed().as_millis() as u64;
        }
    }

    fn finish_job(
        &mut self,
        job_id: &str,
        result_srt: Vec<u8>,
        subtitle_count: usize,
        sidecar_path: Option<String>,
        detail: String,
    ) {
        if let Some(j) = self.jobs.get_mut(job_id) {
            j.info.stage = JobStage::Done;
            j.info.progress = 100;
            j.info.detail = detail;
            j.info.subtitle_count = subtitle_count;
            j.info.sidecar_path = sidecar_path;
            j.info.elapsed_ms = j.started_at.elapsed().as_millis() as u64;
            j.result_srt = Some(result_srt);
        }
        if self.active_job.as_deref() == Some(job_id) {
            self.active_job = None;
        }
    }

    fn fail_job(&mut self, job_id: &str, err: String) {
        if let Some(j) = self.jobs.get_mut(job_id) {
            j.info.stage = JobStage::Failed;
            j.info.detail = format!("失败: {}", err);
            j.info.error = Some(err);
            j.info.elapsed_ms = j.started_at.elapsed().as_millis() as u64;
        }
        if self.active_job.as_deref() == Some(job_id) {
            self.active_job = None;
        }
    }

    pub fn get_job(&self, job_id: &str) -> Option<JobInfo> {
        self.jobs.get(job_id).map(|j| {
            let mut info = j.info.clone();
            if !matches!(info.stage, JobStage::Done | JobStage::Failed) {
                info.elapsed_ms = j.started_at.elapsed().as_millis() as u64;
            }
            info
        })
    }

    pub fn list_jobs(&self) -> Vec<JobInfo> {
        self.order
            .iter()
            .rev()
            .filter_map(|id| self.get_job(id))
            .collect()
    }

    pub fn get_result_srt(&self, job_id: &str) -> Option<(String, Vec<u8>)> {
        let j = self.jobs.get(job_id)?;
        let bytes = j.result_srt.clone()?;
        Some((j.info.title.clone(), bytes))
    }
}

fn pick_preferred_model(models: &[String]) -> Option<String> {
    if let Some(m) = models.iter().find(|m| m.eq_ignore_ascii_case("gemma4:e2b")) {
        return Some(m.clone());
    }
    if let Some(m) = models
        .iter()
        .find(|m| m.to_ascii_lowercase().contains("gemma4"))
    {
        return Some(m.clone());
    }
    models
        .iter()
        .find(|m| !m.to_ascii_lowercase().contains("embed"))
        .cloned()
}

pub fn sidecar_zh_srt_path(media_path: &Path) -> PathBuf {
    let parent = media_path.parent().unwrap_or_else(|| Path::new("."));
    let stem = media_path
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("subtitle");
    parent.join(format!("{}.zh.srt", stem))
}

#[derive(Clone)]
pub struct WorkerHandle {
    pub state: Arc<Mutex<NodeState>>,
    tx: Sender<(String, JobRequest)>,
}

impl WorkerHandle {
    pub fn start(state: Arc<Mutex<NodeState>>) -> Self {
        let (tx, rx) = mpsc::channel::<(String, JobRequest)>();
        let worker_state = state.clone();
        thread::Builder::new()
            .name("subnode-worker".to_string())
            .spawn(move || {
                while let Ok((job_id, req)) = rx.recv() {
                    if let Ok(mut s) = worker_state.lock() {
                        s.active_job = Some(job_id.clone());
                    }
                    let res = execute_job(&worker_state, &job_id, req);
                    if let Err(err) = res {
                        eprintln!("[Job {}] ERROR: {}", job_id, err);
                        if let Ok(mut s) = worker_state.lock() {
                            s.fail_job(&job_id, err);
                        }
                    }
                }
            })
            .expect("spawn subnode worker");
        Self { state, tx }
    }

    pub fn submit(&self, req: JobRequest) -> String {
        let (title, mode) = match &req {
            JobRequest::TranslateSrt { title, .. } => (title.clone(), "srt_translate"),
            JobRequest::FromAudioFile { title, .. } => (title.clone(), "audio_asr_translate"),
            JobRequest::FromLocalPath { path, .. } => {
                let t = path
                    .file_name()
                    .and_then(|n| n.to_str())
                    .unwrap_or("video")
                    .to_string();
                (t, "path_auto")
            }
            JobRequest::FromLanUrl { title, .. } => (title.clone(), "lan_direct"),
        };
        let job_id = self.state.lock().unwrap().create_job(title, mode);
        let _ = self.tx.send((job_id.clone(), req));
        job_id
    }
}

fn translate_with_ollama(
    state: &Arc<Mutex<NodeState>>,
    job_id: &str,
    entries: &mut [SubtitleEntry],
    target_lang: &str,
    base_progress: u8,
    span_progress: u8,
) -> Result<String, String> {
    let (ollama_url, configured_model, user_cfg) = {
        let s = state.lock().unwrap();
        (s.ollama_url.clone(), s.ollama_model.clone(), s.user_config.clone())
    };

    // Route to OpenAI-compatible API backend when enabled by the user.
    if user_cfg.llm_backend == "api"
        && !user_cfg.api_base_url.trim().is_empty()
        && !user_cfg.api_model.trim().is_empty()
    {
        let api_key = user_cfg
            .api_keys_enc
            .get(&user_cfg.api_preset)
            .and_then(|enc| crate::models::dpapi_decrypt_key(enc).ok())
            .unwrap_or_default();
        let label = format!("API:{}", user_cfg.api_model.trim());
        {
            let mut s = state.lock().unwrap();
            s.update_job(
                job_id,
                JobStage::Translating,
                base_progress,
                format!("正在调用 {} 批翻...", label),
            );
        }
        let translator = OpenAiBatchTranslator::new(
            &user_cfg.api_base_url,
            &user_cfg.api_model,
            &api_key,
        );
        translator.translate_entries_with_progress(entries, target_lang, |done, tot| {
            let pct = if tot == 0 {
                100
            } else {
                base_progress as usize + (done * span_progress as usize) / tot
            };
            if let Ok(mut s) = state.lock() {
                s.update_job(
                    job_id,
                    JobStage::Translating,
                    pct.min(99) as u8,
                    format!("{} 精翻中 {}/{}", label, done, tot),
                );
            }
        })?;
        return Ok(label);
    }

    {
        let mut s = state.lock().unwrap();
        s.update_job(job_id, JobStage::Translating, base_progress, "正在连接本地 Ollama...");
    }

    let models = ensure_ollama_running(&ollama_url)?;
    let user_pick_present = user_cfg
        .selected_llm
        .as_deref()
        .map(|sel| models.iter().any(|m| m.eq_ignore_ascii_case(sel)))
        .unwrap_or(false);
    let chosen_model = if user_pick_present {
        user_cfg.selected_llm.clone().unwrap()
    } else {
        pick_preferred_model(&models).unwrap_or(configured_model)
    };
    {
        let mut s = state.lock().unwrap();
        s.ollama_model = chosen_model.clone();
        s.refresh_capabilities();
    }

    let translator = OllamaBatchTranslator::new(&ollama_url, &chosen_model);
    let total = entries.len();
    println!(
        "[Job {}] Stage 2 translating {} lines via Ollama '{}'...",
        job_id, total, chosen_model
    );
    translator.translate_entries_with_progress(entries, target_lang, |done, tot| {
        let pct = if tot == 0 {
            100
        } else {
            base_progress as usize + (done * span_progress as usize) / tot
        };
        if let Ok(mut s) = state.lock() {
            s.update_job(
                job_id,
                JobStage::Translating,
                pct.min(99) as u8,
                format!("{} 精翻中 {}/{}", chosen_model, done, tot),
            );
        }
    })?;
    translator.unload_model();
    Ok(chosen_model)
}

fn run_asr_and_translate(
    state: &Arc<Mutex<NodeState>>,
    job_id: &str,
    media_path: &Path,
    target_lang: &str,
    bilingual: bool,
) -> Result<(Vec<u8>, usize, String), String> {
    run_asr_and_translate_source(
        state,
        job_id,
        MediaSource::LocalPath(media_path),
        target_lang,
        bilingual,
    )
}

fn pacing_profile(pacing: &str) -> (u32, u32, usize, u64, usize) {
    match pacing.trim().to_ascii_lowercase().as_str() {
        "compact" => (3_600, 200, 40, 3_500, 38),
        "relaxed" => (7_000, 320, 76, 6_500, 68),
        _ => (4_500, 240, 48, 4_200, 44),
    }
}

fn run_asr_and_translate_source(
    state: &Arc<Mutex<NodeState>>,
    job_id: &str,
    source: MediaSource<'_>,
    target_lang: &str,
    bilingual: bool,
) -> Result<(Vec<u8>, usize, String), String> {
    let user_cfg = { state.lock().unwrap().user_config.clone() };
    let (vad_max_ms, vad_min_sil_ms, split_chars, split_dur_ms, whisper_ml) =
        pacing_profile(&user_cfg.subtitle_pacing);

    // Layer 1 (L1): Zero-cost extraction if the container already carries a complete official Chinese track.
    let probe_msg = match source {
        MediaSource::LocalPath(_) => "检查内嵌中文字幕 / 音轨...",
        MediaSource::LanUrl(_) => "局域网直读：检查内嵌中文字幕 / 音轨...",
    };
    {
        let mut s = state.lock().unwrap();
        s.update_job(job_id, JobStage::Extracting, 5, probe_msg);
    }
    let embedded_zh = match source {
        MediaSource::LocalPath(p) => media::extract_embedded_zh_srt(p),
        MediaSource::LanUrl(u) => media::extract_embedded_zh_srt_url(u),
    };
    if let Some(zh_srt) = embedded_zh {
        let mut entries = parse_srt(&zh_srt);
        if !entries.is_empty() {
            println!(
                "[Job {}] L1 official ZH fast-extract: {} cues (zero AI cost)",
                job_id,
                entries.len()
            );
            calibrate_subtitles(&mut entries);
            let out = export_srt_utf8_bom(&entries, false);
            return Ok((
                out,
                entries.len(),
                format!("已提取内嵌官方中文字幕 (零翻译耗时, {} 条)", entries.len()),
            ));
        }
    }

    // Layer 2 (L3a): Reuse embedded FOREIGN text subtitle track inside MKV/MP4 if present.
    let embedded = match source {
        MediaSource::LocalPath(p) => media::extract_embedded_srt(p),
        MediaSource::LanUrl(u) => media::extract_embedded_srt_url(u),
    };
    if let Some(embedded_srt) = embedded {
        let mut entries = parse_srt(&embedded_srt);
        if !entries.is_empty() {
            println!(
                "[Job {}] Fast path: extracted {} embedded foreign subtitle cues",
                job_id,
                entries.len()
            );
            split_long_subtitles(&mut entries, split_chars * 4 / 3, split_dur_ms + 1_500);
            let model = translate_with_ollama(state, job_id, &mut entries, target_lang, 12, 86)?;
            calibrate_subtitles(&mut entries);
            let out = export_srt_utf8_bom(&entries, bilingual);
            return Ok((out, entries.len(), format!("内嵌字幕快通道 ({}, {} 条)", model, entries.len())));
        }
    }

    // Layer 3 (L3b): Raw audio ASR (Cloud API / local Whisper CLI / default Qwen3-ASR-1.7B Vulkan)
    let selected_asr = user_cfg.selected_asr.clone().unwrap_or_else(|| "qwen3-asr-1.7b".to_string());
    let use_cloud_asr = user_cfg.asr_backend == "api"
        && !user_cfg.asr_api_base_url.trim().is_empty()
        && !user_cfg.asr_api_model.trim().is_empty();
    let whisper_ready_path = if !use_cloud_asr && selected_asr.starts_with("whisper-") {
        crate::asr_models::whisper_model_path(&selected_asr)
            .filter(|_| crate::asr_models::discover_whisper_cli().is_some())
    } else {
        None
    };

    if use_cloud_asr || whisper_ready_path.is_some() {
        let ts = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let tmp_wav = std::env::temp_dir().join(format!(
            "livesub_asr_src_{}_{}.wav",
            std::process::id(),
            ts
        ));
        let (src_os, is_http) = match source {
            MediaSource::LocalPath(p) => (p.as_os_str(), false),
            MediaSource::LanUrl(u) => (std::ffi::OsStr::new(u), true),
        };
        {
            let mut s = state.lock().unwrap();
            s.update_job(job_id, JobStage::Extracting, 10, "正在提取 16kHz 标准音轨...");
        }
        let wav_secs = media::extract_audio_16k_mono_wav(src_os, is_http, &tmp_wav)?;

        let asr_res = if use_cloud_asr {
            let key = user_cfg
                .asr_api_keys_enc
                .get(&user_cfg.asr_api_preset)
                .and_then(|enc| crate::models::dpapi_decrypt_key(enc).ok())
                .unwrap_or_default();
            let label = format!("API ASR:{}", user_cfg.asr_api_model.trim());
            {
                let mut s = state.lock().unwrap();
                s.update_job(
                    job_id,
                    JobStage::Transcribing,
                    16,
                    format!("正在调用 {} 听写 ({:.0}s)...", label, wav_secs),
                );
            }
            let st = state.clone();
            let jid = job_id.to_string();
            let out = crate::asr_models::transcribe_with_cloud_asr_api(
                &user_cfg.asr_api_base_url,
                &user_cfg.asr_api_model,
                &key,
                &tmp_wav,
                wav_secs,
                move |p, msg| {
                    let mapped = 16 + ((p as usize * 42) / 100);
                    if let Ok(mut s) = st.lock() {
                        s.update_job(&jid, JobStage::Transcribing, mapped.min(58) as u8, msg);
                    }
                },
            );
            out.map(|e| (e, label))
        } else {
            let w_path = whisper_ready_path.unwrap();
            let threads = thread::available_parallelism().map(|n| n.get()).unwrap_or(4);
            let label = selected_asr.clone();
            {
                let mut s = state.lock().unwrap();
                s.update_job(
                    job_id,
                    JobStage::Transcribing,
                    16,
                    format!("正在启动 {} 听写 ({:.0}s)...", label, wav_secs),
                );
            }
            let st = state.clone();
            let jid = job_id.to_string();
            let out = crate::asr_models::transcribe_with_whisper_cli(
                &w_path,
                &tmp_wav,
                threads,
                whisper_ml,
                move |p, msg| {
                    let mapped = 16 + ((p as usize * 42) / 100);
                    if let Ok(mut s) = st.lock() {
                        s.update_job(&jid, JobStage::Transcribing, mapped.min(58) as u8, msg);
                    }
                },
            );
            out.map(|e| (e, label))
        };

        let _ = fs::remove_file(&tmp_wav);
        let (mut entries, asr_label) = asr_res?;
        split_long_subtitles(&mut entries, split_chars, split_dur_ms);
        let model = translate_with_ollama(state, job_id, &mut entries, target_lang, 60, 38)?;
        calibrate_subtitles(&mut entries);
        let out = export_srt_utf8_bom(&entries, bilingual);
        return Ok((
            out,
            entries.len(),
            format!("{} + {} 完成 ({} 条)", asr_label, model, entries.len()),
        ));
    }

    // Default local Stage 1: ffmpeg -> Silero VAD -> Qwen3-ASR-1.7B Vulkan -> drop() to free VRAM.
    let pcm = match source {
        MediaSource::LocalPath(p) => media::extract_audio_16k_mono_pcm(p)?,
        MediaSource::LanUrl(u) => media::extract_audio_16k_mono_pcm_url(u)?,
    };
    let audio_sec = pcm.len() as f32 / 16_000.0;
    let ort_dll = discover_ort_dll(None).ok_or_else(|| "未找到 onnxruntime.dll".to_string())?;
    let silero_onnx =
        discover_silero_vad_onnx().ok_or_else(|| "未找到 silero_vad.onnx".to_string())?;
    let qwen_dir =
        discover_qwen3_model_dir(None).ok_or_else(|| "未找到 Qwen3-ASR-1.7B 模型".to_string())?;
    let llama_dir =
        discover_llama_cpp_dir(None).ok_or_else(|| "未找到 llama.cpp Vulkan 运行库".to_string())?;

    {
        let mut s = state.lock().unwrap();
        s.update_job(
            job_id,
            JobStage::Extracting,
            12,
            format!("人声断句切分中 ({:.0}s 音频)...", audio_sec),
        );
    }
    let segments = segment_pcm_with_timestamps(&ort_dll, &silero_onnx, &pcm, vad_max_ms, vad_min_sil_ms)?;
    drop(pcm);
    if segments.is_empty() {
        return Err("音频中未检测到有效人声".to_string());
    }

    let mut entries = Vec::with_capacity(segments.len());
    {
        let mut s = state.lock().unwrap();
        s.update_job(
            job_id,
            JobStage::Transcribing,
            18,
            format!("正在加载 Qwen3-ASR-1.7B Vulkan ({} 段)...", segments.len()),
        );
    }
    let engine = Qwen3VulkanEngine::load(&qwen_dir, &llama_dir, &ort_dll, true, 4)?;
    let total_segs = segments.len();
    println!(
        "[Job {}] Stage 1 transcribing {} natural segments via {}...",
        job_id,
        total_segs,
        engine.version()
    );
    let mut next_id = 1u64;
    for (i, seg) in segments.into_iter().enumerate() {
        let out = engine.transcribe(&seg.samples)?;
        let text = out.text.trim().to_string();
        if !text.is_empty() {
            entries.push(SubtitleEntry {
                id: next_id,
                start_ms: seg.start_ms,
                end_ms: seg.end_ms.max(seg.start_ms + 200),
                source: text,
                translated: String::new(),
                lang: out.lang,
            });
            next_id += 1;
        }
        let pct = 18 + ((i + 1) * 40) / total_segs;
        if let Ok(mut s) = state.lock() {
            s.update_job(
                job_id,
                JobStage::Transcribing,
                pct.min(58) as u8,
                format!("Qwen3 听写中 {}/{}", i + 1, total_segs),
            );
        }
    }
    // CRITICAL (4 GB iGPU safety): unload Qwen3 VRAM completely before waking Ollama!
    drop(engine);
    println!("[Job {}] Stage 1 complete, Qwen3 Vulkan unloaded", job_id);

    if entries.is_empty() {
        return Err("听写结果为空".to_string());
    }

    split_long_subtitles(&mut entries, split_chars, split_dur_ms);

    // Stage 2: Ollama Gemma4 context-aware batch translation.
    let model = translate_with_ollama(state, job_id, &mut entries, target_lang, 60, 38)?;
    calibrate_subtitles(&mut entries);
    let out = export_srt_utf8_bom(&entries, bilingual);
    Ok((
        out,
        entries.len(),
        format!("Qwen3 + {} 完成 ({} 条)", model, entries.len()),
    ))
}

fn maybe_smb_writeback(
    state: &Arc<Mutex<NodeState>>,
    job_id: &str,
    source_path: Option<&str>,
    client_ip: Option<&str>,
    srt_bytes: &[u8],
) -> (Option<String>, String) {
    let Some(sp) = source_path.map(str::trim).filter(|s| !s.is_empty()) else {
        return (None, String::new());
    };
    let (cfg, fallback_ip) = {
        let s = state.lock().unwrap();
        (s.smb_config.clone(), s.last_tv_ip.clone())
    };
    let target_ip = client_ip.or(fallback_ip.as_deref());
    match crate::smb::try_writeback_subtitle(&cfg, target_ip, sp, srt_bytes) {
        crate::smb::SmbWritebackOutcome::Written(dest) => {
            println!("[Job {}] SMB writeback OK -> {}", job_id, dest.display());
            (
                Some(dest.to_string_lossy().into_owned()),
                " · 已 SMB 直写原盘".to_string(),
            )
        }
        crate::smb::SmbWritebackOutcome::Skipped(msg) => {
            println!("[Job {}] SMB writeback skipped: {}", job_id, msg);
            (None, String::new())
        }
        crate::smb::SmbWritebackOutcome::Failed(err) => {
            println!("[Job {}] SMB writeback failed: {}", job_id, err);
            (None, String::new())
        }
    }
}

fn execute_job(state: &Arc<Mutex<NodeState>>, job_id: &str, req: JobRequest) -> Result<(), String> {
    match req {
        JobRequest::TranslateSrt {
            srt_text,
            target_lang,
            bilingual,
            source_path,
            client_ip,
            ..
        } => {
            let mut entries = parse_srt(&srt_text);
            if entries.is_empty() {
                return Err("未能解析出任何有效 SRT 字幕条目".to_string());
            }
            let model = translate_with_ollama(state, job_id, &mut entries, &target_lang, 8, 90)?;
            calibrate_subtitles(&mut entries);
            let out = export_srt_utf8_bom(&entries, bilingual);
            let (sidecar, suffix) = maybe_smb_writeback(
                state,
                job_id,
                source_path.as_deref(),
                client_ip.as_deref(),
                &out,
            );
            state.lock().unwrap().finish_job(
                job_id,
                out,
                entries.len(),
                sidecar,
                format!("{} 翻译完成 ({} 条){}", model, entries.len(), suffix),
            );
            Ok(())
        }
        JobRequest::FromAudioFile {
            file_path,
            target_lang,
            bilingual,
            delete_after,
            source_path,
            client_ip,
            ..
        } => {
            let res = run_asr_and_translate(state, job_id, &file_path, &target_lang, bilingual);
            if delete_after {
                let _ = fs::remove_file(&file_path);
            }
            let (out, count, detail) = res?;
            let (sidecar, suffix) = maybe_smb_writeback(
                state,
                job_id,
                source_path.as_deref(),
                client_ip.as_deref(),
                &out,
            );
            state
                .lock()
                .unwrap()
                .finish_job(job_id, out, count, sidecar, format!("{}{}", detail, suffix));
            Ok(())
        }
        JobRequest::FromLocalPath {
            path,
            target_lang,
            bilingual,
            write_sidecar,
        } => {
            if !path.exists() {
                return Err(format!("文件不存在: {}", path.display()));
            }
            let is_srt = path
                .extension()
                .and_then(|e| e.to_str())
                .map(|e| e.eq_ignore_ascii_case("srt"))
                .unwrap_or(false);

            let (out, count, detail) = if is_srt {
                let raw = fs::read_to_string(&path)
                    .map_err(|e| format!("读取 SRT 失败: {}", e))?;
                let mut entries = parse_srt(&raw);
                if entries.is_empty() {
                    return Err("SRT 文件无有效字幕条目".to_string());
                }
                let model =
                    translate_with_ollama(state, job_id, &mut entries, &target_lang, 8, 90)?;
                calibrate_subtitles(&mut entries);
                let bytes = export_srt_utf8_bom(&entries, bilingual);
                (
                    bytes,
                    entries.len(),
                    format!("{} 翻译完成 ({} 条)", model, entries.len()),
                )
            } else {
                run_asr_and_translate(state, job_id, &path, &target_lang, bilingual)?
            };

            let sidecar = if write_sidecar {
                let dest = sidecar_zh_srt_path(&path);
                fs::write(&dest, &out).map_err(|e| format!("写入字幕失败 {}: {}", dest.display(), e))?;
                Some(dest.to_string_lossy().into_owned())
            } else {
                None
            };

            state
                .lock()
                .unwrap()
                .finish_job(job_id, out, count, sidecar, detail);
            Ok(())
        }
        JobRequest::FromLanUrl {
            url,
            target_lang,
            bilingual,
            source_path,
            client_ip,
            ..
        } => {
            let (out, count, detail) = run_asr_and_translate_source(
                state,
                job_id,
                MediaSource::LanUrl(&url),
                &target_lang,
                bilingual,
            )?;
            let (sidecar, suffix) = maybe_smb_writeback(
                state,
                job_id,
                source_path.as_deref(),
                client_ip.as_deref(),
                &out,
            );
            state
                .lock()
                .unwrap()
                .finish_job(job_id, out, count, sidecar, format!("{}{}", detail, suffix));
            Ok(())
        }
    }
}
