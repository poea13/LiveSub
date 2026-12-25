use crate::audio_wasapi::{list_render_devices, AudioDeviceInfo, WasapiCaptureHandle};
use crate::logger::log_line;
use crate::obs_server::{ObsLatestEntry, ObsPayload, ObsServer};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, SyncSender};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use sub_asr::{
    discover_llama_cpp_dir, discover_opus_mt_dir, discover_ort_dll, discover_qwen3_model_dir,
    discover_sensevoice_model_dir, discover_sherpa_lib_dir, discover_silero_vad_onnx,
    discover_streaming_zipformer_dir, AsrEngine, OpusMtEngine, Qwen3VulkanEngine,
    SherpaSenseVoiceEngine, SileroVadSegmenter, StreamingZipformerEngine,
};
use sub_core::{
    AppConfig, AsrBackend, AudioSource, EnergyVad, SubtitleEntry, SubtitleSnapshot,
    SubtitleStabilizer, TranslateBackend, VadConfig,
};
use sub_translate::google_free::GoogleFreeTranslator;
use sub_translate::openai_compat::OpenAiCompatTranslator;
use sub_translate::{NoopTranslator, TranslationCache, Translator};

pub const WM_APP_SUBTITLE_UPDATED: u32 = 0x8000 + 101;

struct OpusMtTranslator {
    engine: OpusMtEngine,
    fallback: GoogleFreeTranslator,
    cache: TranslationCache,
}

impl Translator for OpusMtTranslator {
    fn name(&self) -> &'static str {
        "opus_mt"
    }

    fn translate(
        &self,
        text: &str,
        source_lang: &str,
        target_lang: &str,
        context: &[(String, String)],
    ) -> Result<String, String> {
        let trimmed = text.trim();
        if trimmed.is_empty() {
            return Ok(String::new());
        }
        // Opus-MT model is dedicated En -> Zh; fall back cleanly for other target languages.
        if !target_lang.to_ascii_lowercase().starts_with("zh") {
            return self.fallback.translate(trimmed, source_lang, target_lang, context);
        }
        let key = format!("en|zh|{}", trimmed);
        if let Some(hit) = self.cache.get(&key) {
            return Ok(hit);
        }
        let res = self.engine.translate(trimmed)?;
        if !res.is_empty() {
            self.cache.insert(key, res.clone());
        }
        Ok(res)
    }
}

enum TranslateJob {
    Draft {
        source: String,
        source_lang: String,
        target_lang: String,
    },
    Final {
        entry_id: u64,
        source: String,
        source_lang: String,
        target_lang: String,
        context: Vec<(String, String)>,
    },
    SwapTranslator(Arc<dyn Translator>),
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

pub fn build_translator(cfg: &AppConfig) -> Arc<dyn Translator> {
    match cfg.translate_backend {
        TranslateBackend::LocalOpusMt => {
            if let (Some(ort), Some(model_dir)) = (
                discover_ort_dll(cfg.ort_dll_path.as_deref()),
                discover_opus_mt_dir(None),
            ) {
                let t0 = Instant::now();
                match OpusMtEngine::load(&ort, &model_dir, cfg.asr_threads.clamp(2, 4)) {
                    Ok(engine) => {
                        log_line(&format!(
                            "Loaded local {} in {}ms from {}",
                            engine.version(),
                            t0.elapsed().as_millis(),
                            model_dir.display()
                        ));
                        return Arc::new(OpusMtTranslator {
                            engine,
                            fallback: GoogleFreeTranslator::new(),
                            cache: TranslationCache::new(128),
                        });
                    }
                    Err(e) => {
                        log_line(&format!(
                            "Local Opus-MT load failed ({}), falling back to GoogleFree",
                            e
                        ));
                    }
                }
            } else {
                log_line("Local Opus-MT model not found, falling back to GoogleFree");
            }
            Arc::new(GoogleFreeTranslator::new())
        }
        TranslateBackend::GoogleFree => Arc::new(GoogleFreeTranslator::new()),
        TranslateBackend::Ollama => Arc::new(OpenAiCompatTranslator::new(
            cfg.llm_base_url.clone(),
            cfg.llm_model.clone(),
            cfg.effective_api_key(),
            "ollama",
        )),
        TranslateBackend::OpenAiCompat => Arc::new(OpenAiCompatTranslator::new(
            cfg.llm_base_url.clone(),
            cfg.llm_model.clone(),
            cfg.effective_api_key(),
            "openai_compat",
        )),
        TranslateBackend::None => Arc::new(NoopTranslator),
    }
}

fn short_device_name(name: &str) -> String {
    let trimmed = name.trim();
    if trimmed.is_empty() {
        return "默认设备".to_string();
    }
    if trimmed.chars().count() <= 16 {
        return trimmed.to_string();
    }
    let mut s: String = trimmed.chars().take(15).collect();
    s.push('…');
    s
}

fn meter_glyph(rms: f32, silent_ms: u64) -> String {
    if rms >= 0.06 {
        "[▃▅█]".to_string()
    } else if rms >= 0.015 {
        "[▃▅ ]".to_string()
    } else if rms >= 0.0025 {
        "[▁▃ ]".to_string()
    } else if rms >= 0.0008 {
        "[▁  ]".to_string()
    } else if silent_ms >= 3_000 {
        "[静音-右键换设备]".to_string()
    } else {
        "[   ]".to_string()
    }
}

pub fn status_summary(
    cfg: &AppConfig,
    model_state: &str,
    device_name: &str,
    rms: f32,
    silent_ms: u64,
    paused: bool,
    transient_err: Option<&str>,
) -> String {
    if paused {
        return "已暂停识别  [Ctrl+Alt+S 恢复]".to_string();
    }
    let src = match cfg.audio_source {
        AudioSource::Loopback => short_device_name(device_name),
        AudioSource::Microphone => "麦克风".to_string(),
    };
    let tr = match cfg.translate_backend {
        TranslateBackend::LocalOpusMt => "离线Opus-MT",
        TranslateBackend::GoogleFree => "在线译",
        TranslateBackend::Ollama => "Ollama-CPU",
        TranslateBackend::OpenAiCompat => "LLM",
        TranslateBackend::None => "仅原文",
    };
    let base = format!(
        "● {} {} · {} · {}→{}",
        src,
        meter_glyph(rms, silent_ms),
        model_state,
        tr,
        cfg.target_lang
    );
    if let Some(err) = transient_err {
        format!("{} · {}", base, err)
    } else {
        format!("{}  [Ctrl+Alt+T 穿透]", base)
    }
}

enum LoadedAsr {
    Streaming(StreamingZipformerEngine),
    Segmented {
        engine: Box<dyn AsrEngine>,
    },
    None,
}

pub struct LivePipeline {
    pub config: Arc<Mutex<AppConfig>>,
    pub stabilizer: Arc<Mutex<SubtitleStabilizer>>,
    paused: Arc<AtomicBool>,
    model_state: Arc<Mutex<String>>,
    active_device: Arc<Mutex<String>>,
    audio_rms: Arc<AtomicU32>,
    last_audio_ms: Arc<AtomicU64>,
    sub_version: Arc<AtomicU64>,
    vad_max_ms: Arc<AtomicU32>,
    asr_reload_flag: Arc<AtomicBool>,
    obs_url: Arc<Mutex<String>>,
    obs_server: Mutex<Option<ObsServer>>,
    last_tr_err: Arc<Mutex<Option<(Instant, String)>>>,
    notify_ui: Arc<dyn Fn() + Send + Sync>,
    audio_tx: SyncSender<Vec<f32>>,
    translate_tx: SyncSender<TranslateJob>,
    capture: Mutex<Option<WasapiCaptureHandle>>,
}

impl LivePipeline {
    pub fn start(cfg: AppConfig, notify_ui: Arc<dyn Fn() + Send + Sync>) -> Arc<Self> {
        let paused = Arc::new(AtomicBool::new(false));
        let model_state = Arc::new(Mutex::new("正在加载模型...".to_string()));
        let active_device = Arc::new(Mutex::new("检测设备...".to_string()));
        let audio_rms = Arc::new(AtomicU32::new(0.0f32.to_bits()));
        let last_audio_ms = Arc::new(AtomicU64::new(now_ms()));
        let sub_version = Arc::new(AtomicU64::new(1));
        let last_sub_update_ms = Arc::new(AtomicU64::new(0));
        let vad_max_ms = Arc::new(AtomicU32::new(if cfg.fast_mode { 2_200 } else { 3_600 }));
        let asr_reload_flag = Arc::new(AtomicBool::new(false));
        let obs_url = Arc::new(Mutex::new(String::new()));
        let last_tr_err = Arc::new(Mutex::new(None));
        let init_status = status_summary(
            &cfg,
            "正在加载模型...",
            "检测设备...",
            0.0,
            0,
            false,
            None,
        );

        let stabilizer = Arc::new(Mutex::new(SubtitleStabilizer::new(init_status)));
        let config = Arc::new(Mutex::new(cfg.clone()));

        let (audio_tx, audio_rx) = mpsc::sync_channel::<Vec<f32>>(128);
        let (translate_tx, translate_rx) = mpsc::sync_channel::<TranslateJob>(12);

        // Start built-in localhost HTTP server for OBS Browser Source.
        let obs_cfg = Arc::clone(&config);
        let obs_stab = Arc::clone(&stabilizer);
        let obs_paused = Arc::clone(&paused);
        let obs_ver = Arc::clone(&sub_version);
        let obs_ts = Arc::clone(&last_sub_update_ms);
        let obs_server = match ObsServer::start(
            cfg.obs_port,
            Arc::new(move || {
                let c = obs_cfg.lock().unwrap().clone();
                let snap = obs_stab.lock().unwrap().snapshot(2);
                let latest = snap.recent_final.last().map(|e| ObsLatestEntry {
                    id: e.id,
                    source: e.source.clone(),
                    translated: e.translated.clone(),
                    lang: e.lang.clone(),
                });
                let prev = if snap.recent_final.len() >= 2 {
                    snap.recent_final
                        .get(snap.recent_final.len() - 2)
                        .map(|e| ObsLatestEntry {
                            id: e.id,
                            source: e.source.clone(),
                            translated: e.translated.clone(),
                            lang: e.lang.clone(),
                        })
                } else {
                    None
                };
                let last_ms = obs_ts.load(Ordering::Relaxed);
                let age_ms = if last_ms == 0 {
                    u64::MAX
                } else {
                    now_ms().saturating_sub(last_ms)
                };
                ObsPayload {
                    version: obs_ver.load(Ordering::Relaxed),
                    paused: obs_paused.load(Ordering::Relaxed),
                    bilingual: c.overlay.bilingual,
                    target_lang: c.target_lang,
                    age_ms,
                    draft_source: snap.draft_source,
                    draft_translated: snap.draft_translated,
                    latest,
                    prev,
                }
            }),
        ) {
            Ok(srv) => {
                let url = srv.url();
                log_line(&format!("OBS Browser Source ready at {}", url));
                *obs_url.lock().unwrap() = url;
                Some(srv)
            }
            Err(err) => {
                log_line(&format!("OBS Browser Source failed to start: {}", err));
                None
            }
        };

        let pipeline = Arc::new(Self {
            config: Arc::clone(&config),
            stabilizer: Arc::clone(&stabilizer),
            paused: Arc::clone(&paused),
            model_state: Arc::clone(&model_state),
            active_device: Arc::clone(&active_device),
            audio_rms: Arc::clone(&audio_rms),
            last_audio_ms: Arc::clone(&last_audio_ms),
            sub_version: Arc::clone(&sub_version),
            vad_max_ms: Arc::clone(&vad_max_ms),
            asr_reload_flag: Arc::clone(&asr_reload_flag),
            obs_url: Arc::clone(&obs_url),
            obs_server: Mutex::new(obs_server),
            last_tr_err: Arc::clone(&last_tr_err),
            notify_ui: Arc::clone(&notify_ui),
            audio_tx: audio_tx.clone(),
            translate_tx: translate_tx.clone(),
            capture: Mutex::new(None),
        });

        // Start translation worker thread (async load so UI opens instantaneously).
        let tr_cfg_init = cfg.clone();
        let tr_stab = Arc::clone(&stabilizer);
        let tr_err = Arc::clone(&last_tr_err);
        let tr_ver = Arc::clone(&sub_version);
        let tr_ts = Arc::clone(&last_sub_update_ms);
        let tr_notify = Arc::clone(&notify_ui);
        thread::Builder::new()
            .name("livesub-translate".to_string())
            .spawn(move || {
                let initial_translator = build_translator(&tr_cfg_init);
                run_translate_loop(
                    initial_translator,
                    translate_rx,
                    tr_stab,
                    tr_err,
                    tr_ver,
                    tr_ts,
                    tr_notify,
                )
            })
            .expect("failed to spawn translate thread");

        // Start async ASR loader + true-streaming worker thread.
        let asr_cfg = Arc::clone(&config);
        let asr_stab = Arc::clone(&stabilizer);
        let asr_model_state = Arc::clone(&model_state);
        let asr_ver = Arc::clone(&sub_version);
        let asr_ts = Arc::clone(&last_sub_update_ms);
        let asr_vad_max = Arc::clone(&vad_max_ms);
        let asr_reload = Arc::clone(&asr_reload_flag);
        let asr_notify = Arc::clone(&notify_ui);
        let asr_tr_tx = translate_tx.clone();
        thread::Builder::new()
            .name("livesub-asr".to_string())
            .spawn(move || {
                run_asr_loop(
                    asr_cfg,
                    audio_rx,
                    asr_stab,
                    asr_model_state,
                    asr_ver,
                    asr_ts,
                    asr_vad_max,
                    asr_reload,
                    asr_tr_tx,
                    asr_notify,
                )
            })
            .expect("failed to spawn asr thread");

        // Start WASAPI capture immediately.
        pipeline.restart_capture(cfg.audio_source, cfg.audio_device_id.clone());
        pipeline
    }

    pub fn list_render_devices(&self) -> Vec<AudioDeviceInfo> {
        list_render_devices()
    }

    pub fn restart_capture(&self, source: AudioSource, device_id: Option<String>) {
        let mut guard = self.capture.lock().unwrap();
        *guard = None;
        self.last_audio_ms.store(now_ms(), Ordering::Relaxed);
        self.audio_rms.store(0.0f32.to_bits(), Ordering::Relaxed);

        let stab = Arc::clone(&self.stabilizer);
        let dev_slot = Arc::clone(&self.active_device);
        let notify = Arc::clone(&self.notify_ui);
        let handle = WasapiCaptureHandle::start(
            source,
            device_id,
            Arc::clone(&self.paused),
            self.audio_tx.clone(),
            Arc::clone(&self.audio_rms),
            Arc::clone(&self.last_audio_ms),
            move |dev_name| {
                if let Ok(mut d) = dev_slot.lock() {
                    *d = dev_name;
                }
                notify();
            },
            {
                let notify2 = Arc::clone(&self.notify_ui);
                move |msg| {
                    if let Ok(mut s) = stab.lock() {
                        if s.set_status(msg) {
                            notify2();
                        }
                    }
                }
            },
        );
        *guard = Some(handle);
        self.refresh_status();
    }

    pub fn toggle_pause(&self) -> bool {
        let next = !self.paused.load(Ordering::Relaxed);
        self.paused.store(next, Ordering::Relaxed);
        if let Ok(mut s) = self.stabilizer.lock() {
            s.is_paused = next;
        }
        self.refresh_status();
        next
    }

    pub fn set_click_through(&self, enabled: bool) {
        {
            let mut cfg = self.config.lock().unwrap();
            cfg.overlay.click_through = enabled;
            let _ = cfg.save();
        }
        if let Ok(mut s) = self.stabilizer.lock() {
            s.click_through = enabled;
        }
        (self.notify_ui)();
    }

    pub fn set_audio_source(&self, source: AudioSource) {
        let dev_id = {
            let mut cfg = self.config.lock().unwrap();
            cfg.audio_source = source;
            let _ = cfg.save();
            cfg.audio_device_id.clone()
        };
        self.restart_capture(source, dev_id);
    }

    pub fn set_audio_device(&self, device_id: Option<String>) {
        {
            let mut cfg = self.config.lock().unwrap();
            cfg.audio_source = AudioSource::Loopback;
            cfg.audio_device_id = device_id.clone();
            let _ = cfg.save();
        }
        log_line(&format!("Switched loopback device_id={:?}", device_id));
        self.restart_capture(AudioSource::Loopback, device_id);
    }

    pub fn toggle_audio_source(&self) -> AudioSource {
        let next = {
            let cfg = self.config.lock().unwrap();
            match cfg.audio_source {
                AudioSource::Loopback => AudioSource::Microphone,
                AudioSource::Microphone => AudioSource::Loopback,
            }
        };
        self.set_audio_source(next);
        next
    }

    pub fn set_asr_backend(&self, backend: AsrBackend) {
        {
            let mut cfg = self.config.lock().unwrap();
            if cfg.asr_backend == backend {
                return;
            }
            cfg.asr_backend = backend;
            let _ = cfg.save();
        }
        *self.model_state.lock().unwrap() = "正在切换引擎...".to_string();
        self.asr_reload_flag.store(true, Ordering::Release);
        log_line(&format!("Requested ASR backend switch -> {:?}", backend));
        self.refresh_status();
    }

    pub fn set_translate_backend(&self, backend: TranslateBackend) {
        let cfg_clone = {
            let mut cfg = self.config.lock().unwrap();
            cfg.translate_backend = backend;
            let _ = cfg.save();
            cfg.clone()
        };
        let tx = self.translate_tx.clone();
        log_line(&format!("Switched translate_backend={:?}", backend));
        thread::spawn(move || {
            let translator = build_translator(&cfg_clone);
            let _ = tx.try_send(TranslateJob::SwapTranslator(translator));
        });
        self.refresh_status();
    }

    pub fn set_target_lang(&self, lang: &str) {
        {
            let mut cfg = self.config.lock().unwrap();
            cfg.target_lang = lang.to_string();
            let _ = cfg.save();
        }
        self.refresh_status();
    }

    pub fn obs_url(&self) -> String {
        self.obs_url.lock().unwrap().clone()
    }

    pub fn set_transient_notice(&self, msg: &str) {
        if let Ok(mut e) = self.last_tr_err.lock() {
            *e = Some((Instant::now(), msg.to_string()));
        }
        self.refresh_status();
    }

    pub fn set_fast_mode(&self, fast: bool) {
        let max_ms = if fast { 2_200 } else { 3_600 };
        self.vad_max_ms.store(max_ms, Ordering::Relaxed);
        {
            let mut cfg = self.config.lock().unwrap();
            cfg.fast_mode = fast;
            let _ = cfg.save();
        }
        log_line(&format!(
            "Switched pace: fast_mode={} (max_segment_ms={})",
            fast, max_ms
        ));
        self.set_transient_notice(if fast {
            "已切极速跟嘴 (2.2s)"
        } else {
            "已切完整长句 (3.6s)"
        });
    }

    pub fn set_bilingual(&self, bilingual: bool) {
        {
            let mut cfg = self.config.lock().unwrap();
            cfg.overlay.bilingual = bilingual;
            let _ = cfg.save();
        }
        self.sub_version.fetch_add(1, Ordering::Relaxed);
        (self.notify_ui)();
    }

    pub fn adjust_font_size(&self, delta: f32) {
        {
            let mut cfg = self.config.lock().unwrap();
            cfg.overlay.font_size = (cfg.overlay.font_size + delta).clamp(14.0, 48.0);
            let _ = cfg.save();
        }
        (self.notify_ui)();
    }

    pub fn save_position(&self, x: i32, y: i32) {
        let mut cfg = self.config.lock().unwrap();
        if cfg.overlay.x == Some(x) && cfg.overlay.y == Some(y) {
            return;
        }
        cfg.overlay.x = Some(x);
        cfg.overlay.y = Some(y);
        let _ = cfg.save();
    }

    pub fn snapshot(&self) -> SubtitleSnapshot {
        self.stabilizer.lock().unwrap().snapshot(2)
    }

    pub fn all_entries(&self) -> Vec<SubtitleEntry> {
        self.stabilizer.lock().unwrap().all_entries()
    }

    /// Update status line with live audio meter. Returns true if status text changed.
    pub fn format_status_with_meter(&self) -> bool {
        let cfg = self.config.lock().unwrap().clone();
        let ms = self.model_state.lock().unwrap().clone();
        let dev = self.active_device.lock().unwrap().clone();
        let rms = f32::from_bits(self.audio_rms.load(Ordering::Relaxed));
        let silent_ms = now_ms().saturating_sub(self.last_audio_ms.load(Ordering::Relaxed));
        let paused = self.paused.load(Ordering::Relaxed);

        let tr_err = self.last_tr_err.lock().unwrap().as_ref().and_then(|(t, msg)| {
            if t.elapsed() < Duration::from_secs(5) {
                Some(msg.clone())
            } else {
                None
            }
        });

        let line = status_summary(&cfg, &ms, &dev, rms, silent_ms, paused, tr_err.as_deref());
        if let Ok(mut s) = self.stabilizer.lock() {
            s.set_status(line)
        } else {
            false
        }
    }

    pub fn refresh_status(&self) {
        if self.format_status_with_meter() {
            (self.notify_ui)();
        }
    }

    pub fn stop(&self) {
        let mut guard = self.capture.lock().unwrap();
        *guard = None;
        let mut srv = self.obs_server.lock().unwrap();
        *srv = None;
    }
}

fn run_translate_loop(
    mut translator: Arc<dyn Translator>,
    rx: Receiver<TranslateJob>,
    stabilizer: Arc<Mutex<SubtitleStabilizer>>,
    last_tr_err: Arc<Mutex<Option<(Instant, String)>>>,
    sub_version: Arc<AtomicU64>,
    last_sub_update_ms: Arc<AtomicU64>,
    notify_ui: Arc<dyn Fn() + Send + Sync>,
) {
    while let Ok(first) = rx.recv() {
        let mut latest_final: Option<(u64, String, String, String, Vec<(String, String)>)> = None;
        let mut latest_draft: Option<(String, String, String)> = None;

        let mut ingest = |job: TranslateJob| match job {
            TranslateJob::SwapTranslator(next) => {
                translator = next;
            }
            TranslateJob::Final {
                entry_id,
                source,
                source_lang,
                target_lang,
                context,
            } => {
                latest_final = Some((entry_id, source, source_lang, target_lang, context));
            }
            TranslateJob::Draft {
                source,
                source_lang,
                target_lang,
            } => {
                latest_draft = Some((source, source_lang, target_lang));
            }
        };

        ingest(first);
        while let Ok(extra) = rx.try_recv() {
            ingest(extra);
        }

        if let Some((entry_id, source, source_lang, target_lang, context)) = latest_final {
            let t0 = Instant::now();
            match translator.translate(&source, &source_lang, &target_lang, &context) {
                Ok(translated) => {
                    log_line(&format!(
                        "[TR:{}] {}ms '{}' -> '{}'",
                        translator.name(),
                        t0.elapsed().as_millis(),
                        source,
                        translated
                    ));
                    if let Ok(mut e) = last_tr_err.lock() {
                        *e = None;
                    }
                    if !translated.is_empty() {
                        let changed = stabilizer
                            .lock()
                            .map(|mut s| s.fill_translation(entry_id, &translated))
                            .unwrap_or(false);
                        if changed {
                            sub_version.fetch_add(1, Ordering::Relaxed);
                            last_sub_update_ms.store(now_ms(), Ordering::Relaxed);
                            notify_ui();
                        }
                    }
                }
                Err(err) => {
                    log_line(&format!("[TR:{}] ERROR: {}", translator.name(), err));
                    if let Ok(mut e) = last_tr_err.lock() {
                        *e = Some((Instant::now(), "翻译暂时失败".to_string()));
                    }
                    notify_ui();
                }
            }
        } else if let Some((source, source_lang, target_lang)) = latest_draft {
            let t0 = Instant::now();
            match translator.translate(&source, &source_lang, &target_lang, &[]) {
                Ok(translated) => {
                    if !translated.is_empty() {
                        let changed = stabilizer
                            .lock()
                            .map(|mut s| s.set_draft_translation(&source, &translated))
                            .unwrap_or(false);
                        if changed {
                            log_line(&format!(
                                "[TR-LIVE:{}] {}ms '{}' -> '{}'",
                                translator.name(),
                                t0.elapsed().as_millis(),
                                source,
                                translated
                            ));
                            sub_version.fetch_add(1, Ordering::Relaxed);
                            last_sub_update_ms.store(now_ms(), Ordering::Relaxed);
                            notify_ui();
                        }
                    }
                }
                Err(err) => {
                    log_line(&format!("[TR-LIVE:{}] ERROR: {}", translator.name(), err));
                }
            }
        }
    }
}

fn try_load_streaming_zipformer(cfg: &AppConfig) -> Result<StreamingZipformerEngine, String> {
    let lib_dir = discover_sherpa_lib_dir(cfg.sherpa_lib_dir.as_deref())
        .ok_or_else(|| "未找到 sherpa-onnx-c-api.dll".to_string())?;
    let model_dir = discover_streaming_zipformer_dir(None)
        .ok_or_else(|| "未找到 streaming-zipformer-en 模型".to_string())?;
    let t0 = Instant::now();
    let eng = StreamingZipformerEngine::load(&lib_dir, &model_dir, cfg.asr_threads.clamp(2, 4))?;
    log_line(&format!(
        "Loaded {} in {}ms from {}",
        eng.version(),
        t0.elapsed().as_millis(),
        model_dir.display()
    ));
    Ok(eng)
}

fn try_load_qwen3(cfg: &AppConfig) -> Result<Box<dyn AsrEngine>, String> {
    let model_dir = discover_qwen3_model_dir(cfg.model_dir.as_deref())
        .ok_or_else(|| "未找到 Qwen3-ASR-1.7B Vulkan 模型目录".to_string())?;
    let llama_dir = discover_llama_cpp_dir(cfg.llama_cpp_dir.as_deref())
        .ok_or_else(|| "未找到 llama.cpp Vulkan DLL 目录".to_string())?;
    let ort_dll = discover_ort_dll(cfg.ort_dll_path.as_deref())
        .ok_or_else(|| "未找到 onnxruntime.dll".to_string())?;
    let t0 = Instant::now();
    let eng = Qwen3VulkanEngine::load(&model_dir, &llama_dir, &ort_dll, true, cfg.asr_threads)?;
    log_line(&format!(
        "Qwen3-1.7B Vulkan loaded in {}ms ({})",
        t0.elapsed().as_millis(),
        eng.version()
    ));
    Ok(Box::new(eng))
}

fn try_load_sensevoice(cfg: &AppConfig) -> Result<Box<dyn AsrEngine>, String> {
    let lib_dir = discover_sherpa_lib_dir(cfg.sherpa_lib_dir.as_deref())
        .ok_or_else(|| "未找到 sherpa-onnx-c-api.dll".to_string())?;
    let model_dir = discover_sensevoice_model_dir(cfg.model_dir.as_deref())
        .ok_or_else(|| "未检测到 SenseVoice 模型".to_string())?;
    let eng = SherpaSenseVoiceEngine::load(&lib_dir, &model_dir, &cfg.source_lang, cfg.asr_threads)?;
    Ok(Box::new(eng))
}

fn load_asr_backend(cfg: &AppConfig, model_state: &Mutex<String>) -> LoadedAsr {
    match cfg.asr_backend {
        AsrBackend::Disabled => {
            *model_state.lock().unwrap() = "ASR 已禁用".to_string();
            LoadedAsr::None
        }
        AsrBackend::StreamingZipformer => match try_load_streaming_zipformer(cfg) {
            Ok(eng) => {
                *model_state.lock().unwrap() = "Zipformer流式".to_string();
                LoadedAsr::Streaming(eng)
            }
            Err(e) => {
                log_line(&format!("StreamingZipformer load failed: {}", e));
                *model_state.lock().unwrap() = "流式加载失败".to_string();
                LoadedAsr::None
            }
        },
        AsrBackend::Qwen3Vulkan => match try_load_qwen3(cfg) {
            Ok(eng) => {
                *model_state.lock().unwrap() = "Qwen3-1.7B Vulkan".to_string();
                LoadedAsr::Segmented { engine: eng }
            }
            Err(e) => {
                log_line(&format!("Qwen3 load failed: {}", e));
                *model_state.lock().unwrap() = "Qwen3加载失败".to_string();
                LoadedAsr::None
            }
        },
        AsrBackend::SenseVoice => match try_load_sensevoice(cfg) {
            Ok(eng) => {
                *model_state.lock().unwrap() = "SenseVoice".to_string();
                LoadedAsr::Segmented { engine: eng }
            }
            Err(e) => {
                log_line(&format!("SenseVoice load failed: {}", e));
                *model_state.lock().unwrap() = "缺少模型".to_string();
                LoadedAsr::None
            }
        },
        AsrBackend::Auto => match try_load_streaming_zipformer(cfg) {
            Ok(eng) => {
                *model_state.lock().unwrap() = "Zipformer流式".to_string();
                LoadedAsr::Streaming(eng)
            }
            Err(stream_err) => {
                log_line(&format!(
                    "StreamingZipformer unavailable ({}), falling back to Qwen3 Vulkan",
                    stream_err
                ));
                match try_load_qwen3(cfg) {
                    Ok(eng) => {
                        *model_state.lock().unwrap() = "Qwen3-1.7B Vulkan".to_string();
                        LoadedAsr::Segmented { engine: eng }
                    }
                    Err(qwen_err) => {
                        log_line(&format!("Qwen3 unavailable ({}), trying SenseVoice", qwen_err));
                        match try_load_sensevoice(cfg) {
                            Ok(eng) => {
                                *model_state.lock().unwrap() = "SenseVoice".to_string();
                                LoadedAsr::Segmented { engine: eng }
                            }
                            Err(_) => {
                                *model_state.lock().unwrap() = "缺少模型".to_string();
                                LoadedAsr::None
                            }
                        }
                    }
                }
            }
        },
    }
}

fn gentle_agc(samples: &mut [f32]) {
    let mut peak = 0.0f32;
    for &s in samples.iter() {
        let a = s.abs();
        if a > peak {
            peak = a;
        }
    }
    if peak > 0.002 && peak < 0.25 {
        let gain = (0.45 / peak).min(12.0);
        for s in samples.iter_mut() {
            *s = (*s * gain).clamp(-0.98, 0.98);
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn run_asr_loop(
    config: Arc<Mutex<AppConfig>>,
    audio_rx: Receiver<Vec<f32>>,
    stabilizer: Arc<Mutex<SubtitleStabilizer>>,
    model_state: Arc<Mutex<String>>,
    sub_version: Arc<AtomicU64>,
    last_sub_update_ms: Arc<AtomicU64>,
    vad_max_ms: Arc<AtomicU32>,
    asr_reload: Arc<AtomicBool>,
    translate_tx: SyncSender<TranslateJob>,
    notify_ui: Arc<dyn Fn() + Send + Sync>,
) {
    let initial_cfg = config.lock().unwrap().clone();
    let mut loaded = load_asr_backend(&initial_cfg, &model_state);
    notify_ui();

    let start_instant = Instant::now();
    let mut silero_vad: Option<SileroVadSegmenter> = None;
    let mut energy_vad = EnergyVad::new(VadConfig {
        max_segment_ms: vad_max_ms.load(Ordering::Relaxed),
        draft_interval_ms: 0,
        ..VadConfig::default()
    });
    let mut last_applied_max_ms = vad_max_ms.load(Ordering::Relaxed);
    let mut last_draft_translate = Instant::now() - Duration::from_secs(5);
    let mut stream_started_ms: u64 = 0;

    let ensure_silero = |sv: &mut Option<SileroVadSegmenter>, cfg: &AppConfig, max_ms: u32| {
        if sv.is_none() {
            if let (Some(ort), Some(model)) = (
                discover_ort_dll(cfg.ort_dll_path.as_deref()),
                discover_silero_vad_onnx(),
            ) {
                if let Ok(v) = SileroVadSegmenter::load(&ort, &model, max_ms) {
                    log_line(&format!("VAD: Silero v5 ONNX loaded (max_segment_ms={})", max_ms));
                    *sv = Some(v);
                }
            }
        }
    };

    if matches!(loaded, LoadedAsr::Segmented { .. }) {
        ensure_silero(&mut silero_vad, &initial_cfg, last_applied_max_ms);
    }

    while let Ok(mut chunk) = audio_rx.recv() {
        if asr_reload.swap(false, Ordering::AcqRel) {
            let cur_cfg = config.lock().unwrap().clone();
            loaded = load_asr_backend(&cur_cfg, &model_state);
            stream_started_ms = 0;
            if matches!(loaded, LoadedAsr::Segmented { .. }) {
                ensure_silero(&mut silero_vad, &cur_cfg, vad_max_ms.load(Ordering::Relaxed));
            }
            notify_ui();
        }

        let cfg = config.lock().unwrap().clone();

        match loaded {
            LoadedAsr::None => continue,
            LoadedAsr::Streaming(ref mut stream_asr) => {
                // Drain queued packets into a single contiguous slice for minimal latency.
                while let Ok(extra) = audio_rx.try_recv() {
                    chunk.extend_from_slice(&extra);
                }
                gentle_agc(&mut chunk);

                if let Some(upd) = stream_asr.accept_and_decode(&chunk) {
                    let now_rel_ms = start_instant.elapsed().as_millis() as u64;
                    if upd.is_endpoint {
                        let start_ms = if stream_started_ms > 0 {
                            stream_started_ms
                        } else {
                            now_rel_ms.saturating_sub(1_200)
                        };
                        stream_started_ms = 0;
                        log_line(&format!("[STREAM-END] '{}'", upd.text));

                        let (entry, context) = {
                            let mut st = stabilizer.lock().unwrap();
                            let ctx = st.recent_context(2);
                            let e = st.commit_final(start_ms, now_rel_ms, &upd.text, "en");
                            (e, ctx)
                        };
                        sub_version.fetch_add(1, Ordering::Relaxed);
                        last_sub_update_ms.store(now_ms(), Ordering::Relaxed);
                        notify_ui();

                        if cfg.translate_backend != TranslateBackend::None {
                            let _ = translate_tx.try_send(TranslateJob::Final {
                                entry_id: entry.id,
                                source: entry.source,
                                source_lang: "en".to_string(),
                                target_lang: cfg.target_lang.clone(),
                                context,
                            });
                        }
                    } else {
                        if stream_started_ms == 0 {
                            stream_started_ms = now_rel_ms;
                        }
                        let changed = stabilizer
                            .lock()
                            .map(|mut s| s.set_draft_source(&upd.text))
                            .unwrap_or(false);
                        if changed {
                            sub_version.fetch_add(1, Ordering::Relaxed);
                            last_sub_update_ms.store(now_ms(), Ordering::Relaxed);
                            notify_ui();

                            // Local Opus-MT translates live partials every 160ms with zero VRAM!
                            let draft_interval = match cfg.translate_backend {
                                TranslateBackend::LocalOpusMt => Duration::from_millis(160),
                                TranslateBackend::GoogleFree => Duration::from_millis(750),
                                _ => Duration::from_secs(3600),
                            };
                            if cfg.translate_backend != TranslateBackend::None
                                && last_draft_translate.elapsed() >= draft_interval
                            {
                                last_draft_translate = Instant::now();
                                let _ = translate_tx.try_send(TranslateJob::Draft {
                                    source: upd.text,
                                    source_lang: "en".to_string(),
                                    target_lang: cfg.target_lang.clone(),
                                });
                            }
                        }
                    }
                }
            }
            LoadedAsr::Segmented { engine: ref asr } => {
                let cur_max_ms = vad_max_ms.load(Ordering::Relaxed);
                if cur_max_ms != last_applied_max_ms {
                    last_applied_max_ms = cur_max_ms;
                    if let Some(ref mut sv) = silero_vad {
                        sv.set_max_segment_ms(cur_max_ms);
                    }
                    energy_vad.set_max_segment_ms(cur_max_ms);
                }

                let mut segs = if let Some(ref mut sv) = silero_vad {
                    sv.push_samples(&chunk)
                } else {
                    energy_vad.push_samples(&chunk)
                };
                while let Ok(extra) = audio_rx.try_recv() {
                    if let Some(ref mut sv) = silero_vad {
                        segs.extend(sv.push_samples(&extra));
                    } else {
                        segs.extend(energy_vad.push_samples(&extra));
                    }
                }
                if segs.is_empty() {
                    continue;
                }
                let latest_final = segs.into_iter().filter(|s| s.is_final).last();
                if let Some(seg) = latest_final {
                    let t0 = Instant::now();
                    if let Ok(out) = asr.transcribe(&seg.samples) {
                        log_line(&format!(
                            "[ASR] {}ms (audio={}ms, lang={}) '{}'",
                            t0.elapsed().as_millis(),
                            seg.duration_ms,
                            out.lang,
                            out.text
                        ));
                        if out.text.is_empty() {
                            continue;
                        }
                        let end_ms = start_instant.elapsed().as_millis() as u64;
                        let start_ms = end_ms.saturating_sub(seg.duration_ms);
                        let src_lang = if out.lang.is_empty() {
                            cfg.source_lang.clone()
                        } else {
                            out.lang.clone()
                        };
                        let (entry, context) = {
                            let mut st = stabilizer.lock().unwrap();
                            let ctx = st.recent_context(2);
                            let e = st.commit_final(start_ms, end_ms, &out.text, &src_lang);
                            (e, ctx)
                        };
                        sub_version.fetch_add(1, Ordering::Relaxed);
                        last_sub_update_ms.store(now_ms(), Ordering::Relaxed);
                        notify_ui();

                        if cfg.translate_backend != TranslateBackend::None {
                            let _ = translate_tx.try_send(TranslateJob::Final {
                                entry_id: entry.id,
                                source: entry.source,
                                source_lang: src_lang,
                                target_lang: cfg.target_lang.clone(),
                                context,
                            });
                        }
                    }
                }
            }
        }
    }
}
