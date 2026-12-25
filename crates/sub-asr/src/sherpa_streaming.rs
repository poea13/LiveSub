//! True word-by-word streaming ASR powered by `sherpa-onnx` Online Zipformer-EN (int8, CPU).
//! Zero GPU memory usage, ~150ms first-word latency, directly portable to Android Phone & TV.

use crate::dynlib::{open_dynlib, DynLib};
use crate::sherpa_ffi::{
    FnCreateOnlineRecognizer, FnCreateOnlineStream, FnDecodeOnlineStream,
    FnDestroyOnlineRecognizer, FnDestroyOnlineRecognizerResult, FnDestroyOnlineStream,
    FnGetOnlineStreamResult, FnGetVersionStr, FnIsOnlineStreamReady,
    FnOnlineStreamAcceptWaveform, FnOnlineStreamIsEndpoint, FnOnlineStreamReset,
    SherpaOnnxFeatureConfig, SherpaOnnxOnlineModelConfig, SherpaOnnxOnlineRecognizer,
    SherpaOnnxOnlineRecognizerConfig, SherpaOnnxOnlineStream,
    SherpaOnnxOnlineTransducerModelConfig,
};
use std::ffi::{CStr, CString};
use std::mem::zeroed;
use std::path::{Path, PathBuf};

const ENC_NAME: &str = "encoder-epoch-99-avg-1-chunk-16-left-128.int8.onnx";
const DEC_NAME: &str = "decoder-epoch-99-avg-1-chunk-16-left-128.int8.onnx";
const JOIN_NAME: &str = "joiner-epoch-99-avg-1-chunk-16-left-128.int8.onnx";
const TOK_NAME: &str = "tokens.txt";

const SOFT_CUT_WORDS: usize = 18;

pub fn discover_streaming_zipformer_dir(configured: Option<&str>) -> Option<PathBuf> {
    let mut candidates = Vec::new();
    if let Some(c) = configured.map(str::trim).filter(|s| !s.is_empty()) {
        candidates.push(PathBuf::from(c));
    }
    if let Ok(env_dir) = std::env::var("LIVESUB_STREAMING_ASR_DIR") {
        let trimmed = env_dir.trim();
        if !trimmed.is_empty() {
            candidates.push(PathBuf::from(trimmed));
        }
    }
    #[cfg(target_os = "windows")]
    if let Ok(local) = std::env::var("LOCALAPPDATA") {
        candidates.push(
            PathBuf::from(local)
                .join("LiveSub")
                .join("models")
                .join("streaming-zipformer-en"),
        );
    }
    candidates.into_iter().find(|p| {
        p.join(ENC_NAME).exists()
            && p.join(DEC_NAME).exists()
            && p.join(JOIN_NAME).exists()
            && p.join(TOK_NAME).exists()
    })
}

#[derive(Debug, Clone)]
pub struct StreamingUpdate {
    pub text: String,
    pub is_endpoint: bool,
}

pub struct StreamingZipformerEngine {
    _ort_lib: Option<DynLib>,
    _lib: DynLib,
    recognizer: *const SherpaOnnxOnlineRecognizer,
    stream: *const SherpaOnnxOnlineStream,
    fn_destroy_recognizer: FnDestroyOnlineRecognizer,
    fn_destroy_stream: FnDestroyOnlineStream,
    fn_accept: FnOnlineStreamAcceptWaveform,
    fn_is_ready: FnIsOnlineStreamReady,
    fn_decode: FnDecodeOnlineStream,
    fn_get_result: FnGetOnlineStreamResult,
    fn_destroy_result: FnDestroyOnlineRecognizerResult,
    fn_is_endpoint: FnOnlineStreamIsEndpoint,
    fn_reset: FnOnlineStreamReset,
    version: String,
    last_emitted: String,
}

unsafe impl Send for StreamingZipformerEngine {}

impl StreamingZipformerEngine {
    pub fn load(lib_dir: &Path, model_dir: &Path, num_threads: i32) -> Result<Self, String> {
        #[cfg(windows)]
        let dll_name = "sherpa-onnx-c-api.dll";
        #[cfg(target_os = "android")]
        let dll_name = "libsherpa-onnx-c-api.so";
        #[cfg(all(not(windows), not(target_os = "android")))]
        let dll_name = "libsherpa-onnx-c-api.dylib";

        let dll_path = lib_dir.join(dll_name);
        if !dll_path.exists() {
            return Err(format!("sherpa-onnx library not found: {}", dll_path.display()));
        }

        // Pin `lib_dir/onnxruntime.dll` (v1.28.2) BEFORE loading `sherpa-onnx-c-api.dll`
        // so Windows doesn't pick the older `C:\Windows\System32\onnxruntime.dll` (v1.17.1).
        #[cfg(windows)]
        let ort_lib = {
            let ort_path = lib_dir.join("onnxruntime.dll");
            if ort_path.exists() {
                Some(open_dynlib(&ort_path)?)
            } else {
                None
            }
        };
        #[cfg(not(windows))]
        let ort_lib: Option<DynLib> = None;

        let lib = open_dynlib(&dll_path)?;
        unsafe {
            let fn_version: FnGetVersionStr = lib.get_symbol(b"SherpaOnnxGetVersionStr\0")?;
            let ver_ptr = fn_version();
            let version = if ver_ptr.is_null() {
                "unknown".to_string()
            } else {
                CStr::from_ptr(ver_ptr).to_string_lossy().into_owned()
            };

            let fn_create_recognizer: FnCreateOnlineRecognizer =
                lib.get_symbol(b"SherpaOnnxCreateOnlineRecognizer\0")?;
            let fn_destroy_recognizer: FnDestroyOnlineRecognizer =
                lib.get_symbol(b"SherpaOnnxDestroyOnlineRecognizer\0")?;
            let fn_create_stream: FnCreateOnlineStream =
                lib.get_symbol(b"SherpaOnnxCreateOnlineStream\0")?;
            let fn_destroy_stream: FnDestroyOnlineStream =
                lib.get_symbol(b"SherpaOnnxDestroyOnlineStream\0")?;
            let fn_accept: FnOnlineStreamAcceptWaveform =
                lib.get_symbol(b"SherpaOnnxOnlineStreamAcceptWaveform\0")?;
            let fn_is_ready: FnIsOnlineStreamReady =
                lib.get_symbol(b"SherpaOnnxIsOnlineStreamReady\0")?;
            let fn_decode: FnDecodeOnlineStream =
                lib.get_symbol(b"SherpaOnnxDecodeOnlineStream\0")?;
            let fn_get_result: FnGetOnlineStreamResult =
                lib.get_symbol(b"SherpaOnnxGetOnlineStreamResult\0")?;
            let fn_destroy_result: FnDestroyOnlineRecognizerResult =
                lib.get_symbol(b"SherpaOnnxDestroyOnlineRecognizerResult\0")?;
            let fn_is_endpoint: FnOnlineStreamIsEndpoint =
                lib.get_symbol(b"SherpaOnnxOnlineStreamIsEndpoint\0")?;
            let fn_reset: FnOnlineStreamReset =
                lib.get_symbol(b"SherpaOnnxOnlineStreamReset\0")?;

            let c_enc = path_to_cstring(&model_dir.join(ENC_NAME))?;
            let c_dec = path_to_cstring(&model_dir.join(DEC_NAME))?;
            let c_join = path_to_cstring(&model_dir.join(JOIN_NAME))?;
            let c_tok = path_to_cstring(&model_dir.join(TOK_NAME))?;
            let c_provider = CString::new("cpu").unwrap();
            let c_decoding = CString::new("greedy_search").unwrap();
            let c_empty = CString::new("").unwrap();

            let mut cfg: SherpaOnnxOnlineRecognizerConfig = zeroed();
            cfg.feat_config = SherpaOnnxFeatureConfig {
                sample_rate: 16_000,
                feature_dim: 80,
            };
            cfg.model_config = SherpaOnnxOnlineModelConfig {
                transducer: SherpaOnnxOnlineTransducerModelConfig {
                    encoder: c_enc.as_ptr(),
                    decoder: c_dec.as_ptr(),
                    joiner: c_join.as_ptr(),
                },
                tokens: c_tok.as_ptr(),
                num_threads: num_threads.clamp(1, 4),
                provider: c_provider.as_ptr(),
                debug: 0,
                model_type: c_empty.as_ptr(),
                modeling_unit: c_empty.as_ptr(),
                bpe_vocab: c_empty.as_ptr(),
                ..zeroed()
            };
            cfg.decoding_method = c_decoding.as_ptr();
            cfg.max_active_paths = 4;
            cfg.enable_endpoint = 1;
            cfg.rule1_min_trailing_silence = 1.4;
            cfg.rule2_min_trailing_silence = 0.55;
            cfg.rule3_min_utterance_length = 8.0;

            let recognizer = fn_create_recognizer(&cfg);
            if recognizer.is_null() {
                return Err(format!(
                    "SherpaOnnxCreateOnlineRecognizer returned NULL for {}",
                    model_dir.display()
                ));
            }
            let stream = fn_create_stream(recognizer);
            if stream.is_null() {
                fn_destroy_recognizer(recognizer);
                return Err("SherpaOnnxCreateOnlineStream returned NULL".to_string());
            }

            Ok(Self {
                _ort_lib: ort_lib,
                _lib: lib,
                recognizer,
                stream,
                fn_destroy_recognizer,
                fn_destroy_stream,
                fn_accept,
                fn_is_ready,
                fn_decode,
                fn_get_result,
                fn_destroy_result,
                fn_is_endpoint,
                fn_reset,
                version: format!("Zipformer-EN 流式 (sherpa {})", version),
                last_emitted: String::new(),
            })
        }
    }

    pub fn version(&self) -> &str {
        &self.version
    }

    pub fn accept_and_decode(&mut self, samples_16k: &[f32]) -> Option<StreamingUpdate> {
        if samples_16k.is_empty() {
            return None;
        }
        unsafe {
            (self.fn_accept)(
                self.stream,
                16_000,
                samples_16k.as_ptr(),
                samples_16k.len() as i32,
            );
            while (self.fn_is_ready)(self.recognizer, self.stream) != 0 {
                (self.fn_decode)(self.recognizer, self.stream);
            }

            let res_ptr = (self.fn_get_result)(self.recognizer, self.stream);
            let raw_text = if !res_ptr.is_null() && !(*res_ptr).text.is_null() {
                CStr::from_ptr((*res_ptr).text).to_string_lossy().into_owned()
            } else {
                String::new()
            };
            if !res_ptr.is_null() {
                (self.fn_destroy_result)(res_ptr);
            }

            let normalized = normalize_streaming_en_case(&raw_text);
            let word_count = normalized.split_whitespace().count();
            let hw_endpoint = (self.fn_is_endpoint)(self.recognizer, self.stream) != 0;
            let is_endpoint = hw_endpoint || word_count >= SOFT_CUT_WORDS;

            if is_endpoint {
                (self.fn_reset)(self.recognizer, self.stream);
                let final_text = if !normalized.is_empty() {
                    normalized
                } else {
                    std::mem::take(&mut self.last_emitted)
                };
                self.last_emitted.clear();
                if final_text.is_empty() {
                    return None;
                }
                return Some(StreamingUpdate {
                    text: final_text,
                    is_endpoint: true,
                });
            }

            if !normalized.is_empty() && normalized != self.last_emitted {
                self.last_emitted = normalized.clone();
                return Some(StreamingUpdate {
                    text: normalized,
                    is_endpoint: false,
                });
            }
            None
        }
    }

    pub fn reset(&mut self) {
        self.last_emitted.clear();
        unsafe {
            (self.fn_reset)(self.recognizer, self.stream);
        }
    }
}

impl Drop for StreamingZipformerEngine {
    fn drop(&mut self) {
        unsafe {
            if !self.stream.is_null() {
                (self.fn_destroy_stream)(self.stream);
                self.stream = std::ptr::null();
            }
            if !self.recognizer.is_null() {
                (self.fn_destroy_recognizer)(self.recognizer);
                self.recognizer = std::ptr::null();
            }
        }
    }
}

fn path_to_cstring(p: &Path) -> Result<CString, String> {
    CString::new(p.to_string_lossy().as_bytes())
        .map_err(|_| format!("path contains NUL byte: {}", p.display()))
}

/// Convert Zipformer ALL-CAPS output into natural sentence casing for better NMT quality.
pub fn normalize_streaming_en_case(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    let mut out = String::with_capacity(trimmed.len());
    for (idx, word) in trimmed.split_whitespace().enumerate() {
        if idx > 0 {
            out.push(' ');
        }
        let lower = word.to_ascii_lowercase();
        let formatted = if lower == "i" {
            "I".to_string()
        } else if lower.starts_with("i'") {
            let mut c = lower.chars();
            let first = c.next().unwrap().to_ascii_uppercase();
            format!("{}{}", first, c.as_str())
        } else if idx == 0 {
            let mut c = lower.chars();
            if let Some(first) = c.next() {
                format!("{}{}", first.to_ascii_uppercase(), c.as_str())
            } else {
                lower
            }
        } else {
            lower
        };
        out.push_str(&formatted);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalizes_all_caps_streaming_english() {
        assert_eq!(
            normalize_streaming_en_case("HELLO EVERYONE I'M TESTING LIVE SUBTITLES"),
            "Hello everyone I'm testing live subtitles"
        );
        assert_eq!(normalize_streaming_en_case("  "), "");
    }
}
