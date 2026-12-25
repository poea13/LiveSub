pub mod dynlib;
pub mod gguf_emb;
#[cfg(windows)]
pub mod llama_ffi;
pub mod mel;
pub mod opus_mt;
pub mod ort_ffi;
#[cfg(windows)]
pub mod qwen3_engine;
pub mod sherpa_engine;
pub mod sherpa_ffi;
pub mod sherpa_streaming;
pub mod silero_vad;
pub mod text_clean;

pub use opus_mt::{discover_opus_mt_dir, OpusMtEngine};
#[cfg(windows)]
pub use qwen3_engine::{
    discover_llama_cpp_dir, discover_ort_dll, discover_qwen3_model_dir, Qwen3VulkanEngine,
};
pub use sherpa_engine::{
    discover_sensevoice_model_dir, discover_sherpa_lib_dir, probe_sherpa_version, AsrEngine,
    AsrOutput, SherpaSenseVoiceEngine,
};
pub use sherpa_streaming::{
    discover_streaming_zipformer_dir, normalize_streaming_en_case, StreamingUpdate,
    StreamingZipformerEngine,
};
pub use silero_vad::{
    discover_silero_vad_onnx, segment_pcm_with_timestamps, SileroVadSegmenter, TimedSpeechSegment,
};
pub use text_clean::clean_sensevoice_text;
