use crate::dynlib::{open_dynlib, DynLib};
use crate::sherpa_ffi::{
    FnAcceptWaveformOffline, FnCreateOfflineRecognizer, FnCreateOfflineStream,
    FnDecodeOfflineStream, FnDestroyOfflineRecognizer, FnDestroyOfflineRecognizerResult,
    FnDestroyOfflineStream, FnGetOfflineStreamResult, FnGetVersionStr,
    SherpaOnnxOfflineRecognizer, SherpaOnnxOfflineRecognizerConfig,
};
use crate::text_clean::clean_sensevoice_text;
use std::ffi::{CStr, CString};
use std::path::{Path, PathBuf};

#[derive(Debug, Clone)]
pub struct AsrOutput {
    pub text: String,
    pub lang: String,
}

pub trait AsrEngine: Send {
    fn version(&self) -> &str;
    fn transcribe(&self, samples_16k: &[f32]) -> Result<AsrOutput, String>;
}

const SENSEVOICE_SUBDIR: &str = "sherpa-onnx-sense-voice-zh-en-ja-ko-yue-int8-2025-09-09";

fn load_sherpa_libs(lib_dir: &Path) -> Result<(Option<DynLib>, DynLib), String> {
    #[cfg(target_os = "windows")]
    let (ort_name, api_name) = ("onnxruntime.dll", "sherpa-onnx-c-api.dll");
    #[cfg(not(target_os = "windows"))]
    let (ort_name, api_name) = ("libonnxruntime.so", "libsherpa-onnx-c-api.so");

    let api_path = lib_dir.join(api_name);
    if !api_path.exists() {
        return Err(format!(
            "sherpa-onnx C API library not found: {}",
            api_path.display()
        ));
    }

    // Load onnxruntime first so dependent LoadLibrary succeeds cleanly without PATH tweaks.
    let ort_path = lib_dir.join(ort_name);
    let ort_lib = if ort_path.exists() {
        Some(open_dynlib(&ort_path)?)
    } else {
        None
    };

    let api_lib = open_dynlib(&api_path)?;
    Ok((ort_lib, api_lib))
}

pub fn probe_sherpa_version(lib_dir: &Path) -> Result<String, String> {
    let (_ort, api) = load_sherpa_libs(lib_dir)?;
    let get_ver: FnGetVersionStr = unsafe { api.get_symbol(b"SherpaOnnxGetVersionStr\0")? };
    let ptr = unsafe { get_ver() };
    if ptr.is_null() {
        return Err("SherpaOnnxGetVersionStr returned NULL".to_string());
    }
    let ver = unsafe { CStr::from_ptr(ptr) }
        .to_string_lossy()
        .into_owned();
    Ok(ver)
}

pub fn discover_sherpa_lib_dir(configured: Option<&str>) -> Option<PathBuf> {
    let mut candidates: Vec<PathBuf> = Vec::new();
    if let Some(c) = configured.map(str::trim).filter(|s| !s.is_empty()) {
        candidates.push(PathBuf::from(c));
    }
    if let Ok(env_dir) = std::env::var("LIVESUB_SHERPA_LIB_DIR") {
        let trimmed = env_dir.trim();
        if !trimmed.is_empty() {
            candidates.push(PathBuf::from(trimmed));
        }
    }
    if let Ok(exe) = std::env::current_exe() {
        if let Some(parent) = exe.parent() {
            candidates.push(parent.to_path_buf());
            candidates.push(parent.join("runtime"));
        }
    }
    #[cfg(target_os = "windows")]
    if let Ok(local) = std::env::var("LOCALAPPDATA") {
        let base = PathBuf::from(local);
        candidates.push(base.join("LiveSub").join("runtime"));
        candidates.push(base.join("LocalVoicePC").join("runtime"));
    }

    #[cfg(target_os = "windows")]
    let target_name = "sherpa-onnx-c-api.dll";
    #[cfg(not(target_os = "windows"))]
    let target_name = "libsherpa-onnx-c-api.so";

    candidates
        .into_iter()
        .find(|p| p.join(target_name).exists())
}

pub fn discover_sensevoice_model_dir(configured: Option<&str>) -> Option<PathBuf> {
    let mut candidates: Vec<PathBuf> = Vec::new();
    if let Some(c) = configured.map(str::trim).filter(|s| !s.is_empty()) {
        candidates.push(PathBuf::from(c));
    }
    #[cfg(target_os = "windows")]
    if let Ok(local) = std::env::var("LOCALAPPDATA") {
        let base = PathBuf::from(local);
        candidates.push(base.join("LiveSub").join("models").join(SENSEVOICE_SUBDIR));
        candidates.push(
            base.join("LocalVoicePC")
                .join("models")
                .join(SENSEVOICE_SUBDIR),
        );
    }
    if let Ok(home) = std::env::var("USERPROFILE").or_else(|_| std::env::var("HOME")) {
        candidates.push(
            PathBuf::from(home)
                .join(".gemini")
                .join("antigravity")
                .join("scratch")
                .join("local-voice-ime")
                .join(".model_cache")
                .join("extracted")
                .join(SENSEVOICE_SUBDIR),
        );
    }
    candidates.push(PathBuf::from("models").join(SENSEVOICE_SUBDIR));

    candidates.into_iter().find(|p| {
        (p.join("model.int8.onnx").exists() || p.join("model.onnx").exists())
            && p.join("tokens.txt").exists()
    })
}

pub struct SherpaSenseVoiceEngine {
    // Keep libraries alive strictly longer than recognizer pointer.
    _ort_lib: Option<DynLib>,
    _api_lib: DynLib,
    recognizer: *const SherpaOnnxOfflineRecognizer,
    version: String,

    fn_destroy_recognizer: FnDestroyOfflineRecognizer,
    fn_create_stream: FnCreateOfflineStream,
    fn_destroy_stream: FnDestroyOfflineStream,
    fn_accept_waveform: FnAcceptWaveformOffline,
    fn_decode_stream: FnDecodeOfflineStream,
    fn_get_result: FnGetOfflineStreamResult,
    fn_destroy_result: FnDestroyOfflineRecognizerResult,
}

unsafe impl Send for SherpaSenseVoiceEngine {}

impl SherpaSenseVoiceEngine {
    pub fn load(
        lib_dir: &Path,
        model_dir: &Path,
        language: &str,
        num_threads: i32,
    ) -> Result<Self, String> {
        let model_path = if model_dir.join("model.int8.onnx").exists() {
            model_dir.join("model.int8.onnx")
        } else {
            model_dir.join("model.onnx")
        };
        let tokens_path = model_dir.join("tokens.txt");
        if !model_path.exists() {
            return Err(format!("model file not found: {}", model_path.display()));
        }
        if !tokens_path.exists() {
            return Err(format!("tokens.txt not found: {}", tokens_path.display()));
        }

        let (ort_lib, api_lib) = load_sherpa_libs(lib_dir)?;

        let get_ver: FnGetVersionStr = unsafe { api_lib.get_symbol(b"SherpaOnnxGetVersionStr\0")? };
        let fn_create_recognizer: FnCreateOfflineRecognizer =
            unsafe { api_lib.get_symbol(b"SherpaOnnxCreateOfflineRecognizer\0")? };
        let fn_destroy_recognizer: FnDestroyOfflineRecognizer =
            unsafe { api_lib.get_symbol(b"SherpaOnnxDestroyOfflineRecognizer\0")? };
        let fn_create_stream: FnCreateOfflineStream =
            unsafe { api_lib.get_symbol(b"SherpaOnnxCreateOfflineStream\0")? };
        let fn_destroy_stream: FnDestroyOfflineStream =
            unsafe { api_lib.get_symbol(b"SherpaOnnxDestroyOfflineStream\0")? };
        let fn_accept_waveform: FnAcceptWaveformOffline =
            unsafe { api_lib.get_symbol(b"SherpaOnnxAcceptWaveformOffline\0")? };
        let fn_decode_stream: FnDecodeOfflineStream =
            unsafe { api_lib.get_symbol(b"SherpaOnnxDecodeOfflineStream\0")? };
        let fn_get_result: FnGetOfflineStreamResult =
            unsafe { api_lib.get_symbol(b"SherpaOnnxGetOfflineStreamResult\0")? };
        let fn_destroy_result: FnDestroyOfflineRecognizerResult =
            unsafe { api_lib.get_symbol(b"SherpaOnnxDestroyOfflineRecognizerResult\0")? };

        let ver_ptr = unsafe { get_ver() };
        let version = if ver_ptr.is_null() {
            "unknown".to_string()
        } else {
            unsafe { CStr::from_ptr(ver_ptr) }
                .to_string_lossy()
                .into_owned()
        };

        // Keep all CStrings alive across SherpaOnnxCreateOfflineRecognizer call.
        let c_model = CString::new(model_path.to_string_lossy().as_bytes())
            .map_err(|_| "model path contains NUL byte".to_string())?;
        let c_tokens = CString::new(tokens_path.to_string_lossy().as_bytes())
            .map_err(|_| "tokens path contains NUL byte".to_string())?;
        let c_lang = CString::new(if language.trim().is_empty() {
            "auto"
        } else {
            language.trim()
        })
        .map_err(|_| "language contains NUL byte".to_string())?;
        let c_provider = CString::new("cpu").unwrap();
        let c_decoding = CString::new("greedy_search").unwrap();

        let mut cfg: SherpaOnnxOfflineRecognizerConfig = unsafe { std::mem::zeroed() };
        cfg.feat_config.sample_rate = 16_000;
        cfg.feat_config.feature_dim = 80;
        cfg.model_config.sense_voice.model = c_model.as_ptr();
        cfg.model_config.sense_voice.language = c_lang.as_ptr();
        cfg.model_config.sense_voice.use_itn = 1;
        cfg.model_config.tokens = c_tokens.as_ptr();
        cfg.model_config.num_threads = num_threads.max(1);
        cfg.model_config.debug = 0;
        cfg.model_config.provider = c_provider.as_ptr();
        cfg.decoding_method = c_decoding.as_ptr();

        let recognizer = unsafe { fn_create_recognizer(&cfg) };
        if recognizer.is_null() {
            return Err(format!(
                "SherpaOnnxCreateOfflineRecognizer returned NULL (sherpa-onnx {}, model {})",
                version,
                model_path.display()
            ));
        }

        Ok(Self {
            _ort_lib: ort_lib,
            _api_lib: api_lib,
            recognizer,
            version,
            fn_destroy_recognizer,
            fn_create_stream,
            fn_destroy_stream,
            fn_accept_waveform,
            fn_decode_stream,
            fn_get_result,
            fn_destroy_result,
        })
    }
}

impl AsrEngine for SherpaSenseVoiceEngine {
    fn version(&self) -> &str {
        &self.version
    }

    fn transcribe(&self, samples_16k: &[f32]) -> Result<AsrOutput, String> {
        if samples_16k.is_empty() {
            return Ok(AsrOutput {
                text: String::new(),
                lang: String::new(),
            });
        }

        let stream = unsafe { (self.fn_create_stream)(self.recognizer) };
        if stream.is_null() {
            return Err("SherpaOnnxCreateOfflineStream returned NULL".to_string());
        }

        unsafe {
            (self.fn_accept_waveform)(
                stream,
                16_000,
                samples_16k.as_ptr(),
                samples_16k.len() as i32,
            );
            (self.fn_decode_stream)(self.recognizer, stream);
        }

        let result_ptr = unsafe { (self.fn_get_result)(stream) };
        let output = if result_ptr.is_null() {
            AsrOutput {
                text: String::new(),
                lang: String::new(),
            }
        } else {
            let res = unsafe { &*result_ptr };
            let raw_text = if res.text.is_null() {
                String::new()
            } else {
                unsafe { CStr::from_ptr(res.text) }
                    .to_string_lossy()
                    .into_owned()
            };
            let raw_lang = if res.lang.is_null() {
                String::new()
            } else {
                unsafe { CStr::from_ptr(res.lang) }
                    .to_string_lossy()
                    .into_owned()
            };
            unsafe { (self.fn_destroy_result)(result_ptr) };
            let (text, lang) = clean_sensevoice_text(&raw_text, &raw_lang);
            AsrOutput { text, lang }
        };

        unsafe { (self.fn_destroy_stream)(stream) };
        Ok(output)
    }
}

impl Drop for SherpaSenseVoiceEngine {
    fn drop(&mut self) {
        if !self.recognizer.is_null() {
            unsafe { (self.fn_destroy_recognizer)(self.recognizer) };
            self.recognizer = std::ptr::null();
        }
    }
}
