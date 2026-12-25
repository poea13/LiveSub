use serde::{Deserialize, Serialize};
use std::fs;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AudioSource {
    Loopback,
    Microphone,
}

impl Default for AudioSource {
    fn default() -> Self {
        Self::Loopback
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AsrBackend {
    Auto,
    StreamingZipformer,
    Qwen3Vulkan,
    SenseVoice,
    Disabled,
}

impl Default for AsrBackend {
    fn default() -> Self {
        Self::Auto
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TranslateBackend {
    LocalOpusMt,
    GoogleFree,
    Ollama,
    OpenAiCompat,
    None,
}

impl Default for TranslateBackend {
    fn default() -> Self {
        Self::LocalOpusMt
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct OverlayConfig {
    pub font_size: f32,
    pub bg_alpha: u8,
    pub bilingual: bool,
    pub click_through: bool,
    pub width: i32,
    pub x: Option<i32>,
    pub y: Option<i32>,
}

impl Default for OverlayConfig {
    fn default() -> Self {
        Self {
            font_size: 24.0,
            bg_alpha: 185,
            bilingual: true,
            click_through: false,
            width: 960,
            x: None,
            y: None,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct AppConfig {
    pub config_version: u32,
    pub audio_source: AudioSource,
    pub audio_device_id: Option<String>,
    pub source_lang: String,
    pub target_lang: String,
    pub asr_backend: AsrBackend,
    pub model_dir: Option<String>,
    pub sherpa_lib_dir: Option<String>,
    pub llama_cpp_dir: Option<String>,
    pub ort_dll_path: Option<String>,
    pub asr_threads: i32,
    pub translate_backend: TranslateBackend,
    pub llm_base_url: String,
    pub llm_model: String,
    /// Optional API key read from user-local config only; env var LIVESUB_API_KEY takes precedence.
    pub llm_api_key: Option<String>,
    /// Local loopback HTTP port for OBS Browser Source (`http://127.0.0.1:<port>/obs`).
    pub obs_port: u16,
    /// True = fast follow (2.2s max segment), false = longer phrases (3.6s max segment).
    pub fast_mode: bool,
    pub overlay: OverlayConfig,
}

impl Default for AppConfig {
    fn default() -> Self {
        Self {
            config_version: 3,
            audio_source: AudioSource::Loopback,
            audio_device_id: None,
            source_lang: "auto".to_string(),
            target_lang: "zh".to_string(),
            asr_backend: AsrBackend::Auto,
            model_dir: None,
            sherpa_lib_dir: None,
            llama_cpp_dir: None,
            ort_dll_path: None,
            asr_threads: 3,
            translate_backend: TranslateBackend::LocalOpusMt,
            llm_base_url: "http://127.0.0.1:11434/v1".to_string(),
            llm_model: "gemma4:e2b".to_string(),
            llm_api_key: None,
            obs_port: 18765,
            fast_mode: true,
            overlay: OverlayConfig::default(),
        }
    }
}

impl AppConfig {
    pub fn app_data_dir() -> PathBuf {
        #[cfg(target_os = "windows")]
        {
            if let Ok(local) = std::env::var("LOCALAPPDATA") {
                return PathBuf::from(local).join("LiveSub");
            }
        }
        if let Ok(home) = std::env::var("HOME") {
            return PathBuf::from(home).join(".config").join("livesub");
        }
        PathBuf::from(".").join("livesub_data")
    }

    pub fn config_path() -> PathBuf {
        Self::app_data_dir().join("config.json")
    }

    pub fn models_dir() -> PathBuf {
        Self::app_data_dir().join("models")
    }

    pub fn load_from(path: &Path) -> Self {
        if let Ok(content) = fs::read_to_string(path) {
            let raw_version = serde_json::from_str::<serde_json::Value>(&content)
                .ok()
                .and_then(|v| v.get("config_version").and_then(|n| n.as_u64()))
                .unwrap_or(0) as u32;
            if let Ok(mut cfg) = serde_json::from_str::<AppConfig>(&content) {
                let mut dirty = false;
                if raw_version < 2 {
                    if cfg.translate_backend == TranslateBackend::Ollama {
                        cfg.translate_backend = TranslateBackend::LocalOpusMt;
                    }
                    cfg.overlay.click_through = false;
                    dirty = true;
                }
                if raw_version < 3 {
                    cfg.config_version = 3;
                    cfg.asr_backend = AsrBackend::Auto;
                    if matches!(
                        cfg.translate_backend,
                        TranslateBackend::GoogleFree | TranslateBackend::Ollama
                    ) {
                        cfg.translate_backend = TranslateBackend::LocalOpusMt;
                    }
                    dirty = true;
                }
                if dirty {
                    let _ = Self::save_to(path, &cfg);
                }
                return cfg;
            }
        }
        Self::default()
    }

    pub fn load_or_default() -> Self {
        Self::load_from(&Self::config_path())
    }

    pub fn save(&self) -> Result<(), String> {
        let path = Self::config_path();
        Self::save_to(&path, self)
    }

    pub fn save_to(path: &Path, cfg: &AppConfig) -> Result<(), String> {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)
                .map_err(|e| format!("failed to create config dir {}: {}", parent.display(), e))?;
        }
        let json = serde_json::to_string_pretty(cfg)
            .map_err(|e| format!("failed to serialize config: {}", e))?;
        fs::write(path, json)
            .map_err(|e| format!("failed to write config {}: {}", path.display(), e))
    }

    /// Resolve API key without ever hardcoding secrets.
    pub fn effective_api_key(&self) -> Option<String> {
        if let Ok(val) = std::env::var("LIVESUB_API_KEY") {
            let trimmed = val.trim();
            if !trimmed.is_empty() {
                return Some(trimmed.to_string());
            }
        }
        self.llm_api_key
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToString::to_string)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn migrates_legacy_config_without_version() {
        let tmp = std::env::temp_dir().join("livesub_cfg_migrate_test.json");
        let legacy = r#"{
            "audio_source": "loopback",
            "translate_backend": "ollama",
            "overlay": { "click_through": true, "font_size": 26.0 }
        }"#;
        fs::write(&tmp, legacy).unwrap();
        let cfg = AppConfig::load_from(&tmp);
        assert_eq!(cfg.config_version, 3);
        assert_eq!(cfg.asr_backend, AsrBackend::Auto);
        assert_eq!(cfg.translate_backend, TranslateBackend::LocalOpusMt);
        assert!(!cfg.overlay.click_through);
        assert_eq!(cfg.overlay.font_size, 26.0);
        let _ = fs::remove_file(&tmp);
    }
}
