#![cfg_attr(all(not(debug_assertions), not(feature = "console")), windows_subsystem = "windows")]

mod audio_wasapi;
mod logger;
mod obs_server;
mod overlay;
mod pipeline;
mod tray;

use std::fs;
use std::path::Path;
use std::time::Instant;
use sub_asr::{
    discover_llama_cpp_dir, discover_opus_mt_dir, discover_ort_dll, discover_qwen3_model_dir,
    discover_sensevoice_model_dir, discover_sherpa_lib_dir, discover_silero_vad_onnx,
    discover_streaming_zipformer_dir, probe_sherpa_version, AsrEngine, OpusMtEngine,
    Qwen3VulkanEngine, SherpaSenseVoiceEngine, SileroVadSegmenter, StreamingZipformerEngine,
};
use sub_core::{mix_to_mono_and_resample, AppConfig, AudioSource, EnergyVad, VadConfig};
use sub_translate::google_free::GoogleFreeTranslator;
use sub_translate::Translator;

fn read_wav_16k_mono(path: &Path) -> Result<Vec<f32>, String> {
    let data = fs::read(path).map_err(|e| format!("failed to read WAV {}: {}", path.display(), e))?;
    if data.len() < 44 || &data[0..4] != b"RIFF" || &data[8..12] != b"WAVE" {
        return Err("invalid WAV header".to_string());
    }
    let mut pos = 12usize;
    let mut audio_format = 1u16;
    let mut channels = 1u16;
    let mut sample_rate = 16_000u32;
    let mut bits = 16u16;
    let mut pcm_bytes: Option<&[u8]> = None;

    while pos + 8 <= data.len() {
        let id = &data[pos..pos + 4];
        let size = u32::from_le_bytes([data[pos + 4], data[pos + 5], data[pos + 6], data[pos + 7]]) as usize;
        pos += 8;
        if pos + size > data.len() {
            break;
        }
        if id == b"fmt " && size >= 16 {
            audio_format = u16::from_le_bytes([data[pos], data[pos + 1]]);
            channels = u16::from_le_bytes([data[pos + 2], data[pos + 3]]);
            sample_rate = u32::from_le_bytes([data[pos + 4], data[pos + 5], data[pos + 6], data[pos + 7]]);
            bits = u16::from_le_bytes([data[pos + 14], data[pos + 15]]);
        } else if id == b"data" {
            pcm_bytes = Some(&data[pos..pos + size]);
            break;
        }
        pos += size + (size & 1);
    }

    let raw = pcm_bytes.ok_or_else(|| "WAV missing data chunk".to_string())?;
    let mut samples = Vec::new();
    if audio_format == 1 && bits == 16 {
        for chunk in raw.chunks_exact(2) {
            let s = i16::from_le_bytes([chunk[0], chunk[1]]);
            samples.push(s as f32 / 32768.0);
        }
    } else if audio_format == 3 && bits == 32 {
        for chunk in raw.chunks_exact(4) {
            samples.push(f32::from_le_bytes([chunk[0], chunk[1], chunk[2], chunk[3]]));
        }
    } else {
        return Err(format!("unsupported WAV format={} bits={}", audio_format, bits));
    }

    Ok(mix_to_mono_and_resample(
        &samples,
        channels as usize,
        sample_rate,
        16_000,
    ))
}

fn load_best_asr(cfg: &AppConfig) -> Result<Box<dyn AsrEngine>, String> {
    if let (Some(model_dir), Some(llama_dir), Some(ort_dll)) = (
        discover_qwen3_model_dir(cfg.model_dir.as_deref()),
        discover_llama_cpp_dir(cfg.llama_cpp_dir.as_deref()),
        discover_ort_dll(cfg.ort_dll_path.as_deref()),
    ) {
        let t0 = Instant::now();
        let engine = Qwen3VulkanEngine::load(&model_dir, &llama_dir, &ort_dll, true, cfg.asr_threads)?;
        println!(
            "[OK] Qwen3-ASR-1.7B Vulkan loaded from {} (llama={}) in {}ms ({})",
            model_dir.display(),
            llama_dir.display(),
            t0.elapsed().as_millis(),
            engine.version()
        );
        return Ok(Box::new(engine));
    }
    if let Some(lib_dir) = discover_sherpa_lib_dir(cfg.sherpa_lib_dir.as_deref()) {
        let ver = probe_sherpa_version(&lib_dir)?;
        println!("[OK] sherpa-onnx loaded from {} (version={})", lib_dir.display(), ver);
        if let Some(model_dir) = discover_sensevoice_model_dir(cfg.model_dir.as_deref()) {
            let engine = SherpaSenseVoiceEngine::load(
                &lib_dir,
                &model_dir,
                &cfg.source_lang,
                cfg.asr_threads,
            )?;
            return Ok(Box::new(engine));
        }
    }
    Err("no usable local ASR model found".to_string())
}

fn run_test_wav(wav_path: &Path) -> Result<(), String> {
    let cfg = AppConfig::load_or_default();
    println!("[LiveSub Route A WAV End-to-End Test]");
    println!("wav: {}", wav_path.display());

    let pcm = read_wav_16k_mono(wav_path)?;
    println!("pcm_16k_samples: {} ({:.2}s)", pcm.len(), pcm.len() as f32 / 16_000.0);

    // Prefer Route A: Streaming Zipformer + Local Opus-MT
    if let (Some(lib_dir), Some(zip_dir)) = (
        discover_sherpa_lib_dir(cfg.sherpa_lib_dir.as_deref()),
        discover_streaming_zipformer_dir(None),
    ) {
        let t_load = Instant::now();
        let mut stream_asr = StreamingZipformerEngine::load(&lib_dir, &zip_dir, 4)?;
        println!(
            "[OK] {} loaded in {}ms",
            stream_asr.version(),
            t_load.elapsed().as_millis()
        );

        let opus = if let (Some(ort), Some(opus_dir)) = (
            discover_ort_dll(cfg.ort_dll_path.as_deref()),
            discover_opus_mt_dir(None),
        ) {
            let t_o = Instant::now();
            let eng = OpusMtEngine::load(&ort, &opus_dir, 4)?;
            println!(
                "[OK] {} loaded in {}ms",
                eng.version(),
                t_o.elapsed().as_millis()
            );
            Some(eng)
        } else {
            None
        };

        // Feed in real-time 160ms chunks (+ 1.2s trailing silence to flush endpoint).
        let mut padded = pcm.clone();
        padded.extend(vec![0.0f32; 19_200]);
        let chunk_len = 2_560usize; // 160ms
        let mut step_idx = 0usize;
        for chunk in padded.chunks(chunk_len) {
            step_idx += 1;
            if let Some(upd) = stream_asr.accept_and_decode(chunk) {
                let tag = if upd.is_endpoint { "FINAL" } else { "LIVE " };
                let t_tr = Instant::now();
                let tr_str = if let Some(ref o) = opus {
                    o.translate(&upd.text).unwrap_or_default()
                } else {
                    String::new()
                };
                println!(
                    "[{} @{:4}ms] EN='{}'  |  ZH({}ms)='{}'",
                    tag,
                    step_idx * 160,
                    upd.text,
                    t_tr.elapsed().as_millis(),
                    tr_str
                );
            }
        }
        println!("[PASS] Route A streaming WAV test completed.");
        return Ok(());
    }

    let max_ms = if cfg.fast_mode { 2_200 } else { 3_600 };
    let segs = if let (Some(ort), Some(model)) = (
        discover_ort_dll(cfg.ort_dll_path.as_deref()),
        discover_silero_vad_onnx(),
    ) {
        let mut sv = SileroVadSegmenter::load(&ort, &model, max_ms)?;
        println!("[OK] VAD: Silero v5 ONNX ({})", model.display());
        let mut out = sv.push_samples(&pcm);
        if let Some(tail) = sv.flush() {
            out.push(tail);
        }
        out
    } else {
        let mut vad = EnergyVad::new(VadConfig {
            max_segment_ms: max_ms,
            ..VadConfig::default()
        });
        let mut out = vad.push_samples(&pcm);
        if let Some(tail) = vad.flush() {
            out.push(tail);
        }
        out
    };
    let finals: Vec<_> = segs.into_iter().filter(|s| s.is_final).collect();
    if finals.is_empty() {
        return Err("VAD emitted 0 final segments for test WAV".to_string());
    }
    println!("[OK] VAD emitted {} final segment(s)", finals.len());

    let engine = load_best_asr(&cfg)?;
    let translator = GoogleFreeTranslator::new();

    for (idx, seg) in finals.iter().enumerate() {
        let t0 = Instant::now();
        let out = engine.transcribe(&seg.samples)?;
        let asr_ms = t0.elapsed().as_millis();
        println!(
            "[OK] Segment #{} ASR ({}ms, audio={}ms, lang={}): {}",
            idx + 1,
            asr_ms,
            seg.duration_ms,
            out.lang,
            out.text
        );
        if !out.text.is_empty() {
            let t1 = Instant::now();
            let tr = translator.translate(&out.text, if out.lang.is_empty() { "auto" } else { &out.lang }, &cfg.target_lang, &[])?;
            println!(
                "[OK] Segment #{} TR  ({}ms): {}",
                idx + 1,
                t1.elapsed().as_millis(),
                tr
            );
        }
    }
    println!("[PASS] WAV end-to-end test completed.");
    Ok(())
}

fn run_self_test() -> Result<(), String> {
    let cfg = AppConfig::load_or_default();
    println!("[LiveSub Self-Test]");
    println!("config_path: {}", AppConfig::config_path().display());
    println!("config_version: {}, translate_backend: {:?}", cfg.config_version, cfg.translate_backend);

    // 1. Load ASR
    let engine = load_best_asr(&cfg)?;
    let t1 = Instant::now();
    let out = engine.transcribe(&vec![0.0f32; 24_000])?;
    println!(
        "[OK] Silence skip inference (1.5s) in {}ms (text={:?})",
        t1.elapsed().as_millis(),
        out.text
    );

    // 2. Probe WASAPI Loopback default output endpoint + enumerate all active render devices
    let info = audio_wasapi::probe_wasapi(AudioSource::Loopback)?;
    println!(
        "[OK] WASAPI {:?} ready: '{}' {} Hz, {} ch, {}-bit {}",
        info.source,
        info.device_name,
        info.sample_rate,
        info.channels,
        info.bits_per_sample,
        if info.is_float { "float" } else { "pcm" }
    );
    let devices = audio_wasapi::list_render_devices();
    println!("[OK] Render devices ({}):", devices.len());
    for d in &devices {
        println!("  - {} ({})", d.name, d.id);
    }

    // 3. Test zero-VRAM online translation (GoogleFree multi-route fallback)
    let sample = "Hello world, this is a real-time subtitle test.";
    let google = GoogleFreeTranslator::new();
    let t_g = Instant::now();
    let res = google.translate(sample, "en", "zh", &[])?;
    println!(
        "[OK] Translate (google_free) in {}ms: {}",
        t_g.elapsed().as_millis(),
        res
    );

    println!("[PASS] Core Windows pipeline self-test completed.");
    Ok(())
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    if let Some(pos) = args.iter().position(|a| a == "--test-wav") {
        let Some(p) = args.get(pos + 1) else {
            eprintln!("Usage: livesub --test-wav <path>");
            std::process::exit(2);
        };
        if let Err(err) = run_test_wav(Path::new(p)) {
            eprintln!("[FAIL] {}", err);
            std::process::exit(1);
        }
        return;
    }
    if args.iter().any(|a| a == "--self-test") {
        if let Err(err) = run_self_test() {
            eprintln!("[FAIL] {}", err);
            std::process::exit(1);
        }
        return;
    }

    logger::init_logger();
    let cfg = AppConfig::load_or_default();
    logger::log_line(&format!(
        "Config loaded: v={} source={:?} device_id={:?} translate={:?} target={} click_through={}",
        cfg.config_version,
        cfg.audio_source,
        cfg.audio_device_id,
        cfg.translate_backend,
        cfg.target_lang,
        cfg.overlay.click_through
    ));
    if let Err(err) = overlay::run_overlay(cfg) {
        logger::log_line(&format!("LiveSub failed to start: {}", err));
        eprintln!("LiveSub failed to start: {}", err);
        std::process::exit(1);
    }
}
