//! Exact `#[repr(C)]` bindings for `llama.dll` (llama.cpp Vulkan build b10375 / ba360efe1).

#![allow(non_camel_case_types, dead_code)]

use crate::dynlib::{open_dynlib, DynLib};
use std::ffi::{c_char, c_float, c_int, c_void};
use std::path::Path;

pub type LlamaToken = i32;
pub type LlamaPos = i32;
pub type LlamaSeqId = i32;

#[repr(C)]
pub struct LlamaModelParams {
    pub devices: *mut *mut c_void,
    pub tensor_buft_overrides: *mut *mut c_void,
    pub n_gpu_layers: c_int,
    pub split_mode: c_int,
    pub load_mode: c_int,
    pub main_gpu: c_int,
    pub tensor_split: *mut c_float,
    pub progress_callback: Option<unsafe extern "C" fn(c_float, *mut c_void) -> bool>,
    pub progress_callback_user_data: *mut c_void,
    pub kv_overrides: *mut *mut c_void,
    pub vocab_only: bool,
    pub check_tensors: bool,
    pub use_extra_bufts: bool,
    pub no_host: bool,
    pub no_alloc: bool,
    pub load_mtp: bool,
}

#[repr(C)]
pub struct LlamaContextParams {
    pub n_ctx: u32,
    pub n_batch: u32,
    pub n_ubatch: u32,
    pub n_seq_max: u32,
    pub n_rs_seq: u32,
    pub n_outputs_max: u32,
    pub n_outputs_max_per_seq: u32,
    pub n_threads: c_int,
    pub n_threads_batch: c_int,
    pub ctx_type: c_int,
    pub rope_scaling_type: c_int,
    pub pooling_type: c_int,
    pub attention_type: c_int,
    pub flash_attn_type: c_int,
    pub rope_freq_base: c_float,
    pub rope_freq_scale: c_float,
    pub yarn_ext_factor: c_float,
    pub yarn_attn_factor: c_float,
    pub yarn_beta_fast: c_float,
    pub yarn_beta_slow: c_float,
    pub yarn_orig_ctx: u32,
    pub defrag_thold: c_float,
    pub cb_eval: *mut c_void,
    pub cb_eval_user_data: *mut c_void,
    pub type_k: c_int,
    pub type_v: c_int,
    pub abort_callback: *mut c_void,
    pub abort_callback_data: *mut c_void,
    pub embeddings: bool,
    pub offload_kqv: bool,
    pub no_perf: bool,
    pub op_offload: bool,
    pub swa_full: bool,
    pub kv_unified: bool,
    pub samplers: *mut *mut c_void,
    pub n_samplers: usize,
    pub ctx_other: *mut c_void,
}

#[repr(C)]
#[derive(Copy, Clone)]
pub struct LlamaBatch {
    pub n_tokens: c_int,
    pub token: *mut LlamaToken,
    pub embd: *mut c_float,
    pub pos: *mut LlamaPos,
    pub n_seq_id: *mut c_int,
    pub seq_id: *mut *mut LlamaSeqId,
    pub logits: *mut i8,
}

#[repr(C)]
pub struct LlamaSamplerChainParams {
    pub no_perf: bool,
}

type LogCallback = unsafe extern "C" fn(c_int, *const c_char, *mut c_void);

pub type FnLlamaLogSet = unsafe extern "C" fn(Option<LogCallback>, *mut c_void);
pub type FnLlamaBackendInit = unsafe extern "C" fn();
pub type FnGgmlBackendLoadAll = unsafe extern "C" fn();
pub type FnLlamaModelDefaultParams = unsafe extern "C" fn() -> LlamaModelParams;
pub type FnLlamaModelLoadFromFile =
    unsafe extern "C" fn(*const c_char, LlamaModelParams) -> *mut c_void;
pub type FnLlamaModelFree = unsafe extern "C" fn(*mut c_void);
pub type FnLlamaModelGetVocab = unsafe extern "C" fn(*mut c_void) -> *mut c_void;
pub type FnLlamaModelNEmbd = unsafe extern "C" fn(*mut c_void) -> c_int;
pub type FnLlamaContextDefaultParams = unsafe extern "C" fn() -> LlamaContextParams;
pub type FnLlamaInitFromModel =
    unsafe extern "C" fn(*mut c_void, LlamaContextParams) -> *mut c_void;
pub type FnLlamaFree = unsafe extern "C" fn(*mut c_void);
pub type FnLlamaBatchInit = unsafe extern "C" fn(c_int, c_int, c_int) -> LlamaBatch;
pub type FnLlamaBatchFree = unsafe extern "C" fn(LlamaBatch);
pub type FnLlamaBatchGetOne = unsafe extern "C" fn(*mut LlamaToken, c_int) -> LlamaBatch;
pub type FnLlamaDecode = unsafe extern "C" fn(*mut c_void, LlamaBatch) -> c_int;
pub type FnLlamaGetMemory = unsafe extern "C" fn(*mut c_void) -> *mut c_void;
pub type FnLlamaMemoryClear = unsafe extern "C" fn(*mut c_void, bool);
pub type FnLlamaTokenize = unsafe extern "C" fn(
    *mut c_void,
    *const c_char,
    c_int,
    *mut LlamaToken,
    c_int,
    bool,
    bool,
) -> c_int;
pub type FnLlamaVocabEos = unsafe extern "C" fn(*mut c_void) -> LlamaToken;
pub type FnLlamaTokenToPiece =
    unsafe extern "C" fn(*mut c_void, LlamaToken, *mut c_char, c_int, c_int, bool) -> c_int;
pub type FnLlamaSamplerChainDefaultParams = unsafe extern "C" fn() -> LlamaSamplerChainParams;
pub type FnLlamaSamplerChainInit = unsafe extern "C" fn(LlamaSamplerChainParams) -> *mut c_void;
pub type FnLlamaSamplerChainAdd = unsafe extern "C" fn(*mut c_void, *mut c_void);
pub type FnLlamaSamplerInitGreedy = unsafe extern "C" fn() -> *mut c_void;
pub type FnLlamaSamplerSample = unsafe extern "C" fn(*mut c_void, *mut c_void, c_int) -> LlamaToken;
pub type FnLlamaSamplerFree = unsafe extern "C" fn(*mut c_void);

unsafe extern "C" fn silent_log_cb(_lvl: c_int, _msg: *const c_char, _ud: *mut c_void) {}

struct DirRestoreGuard {
    prev_cwd: Option<std::path::PathBuf>,
}

impl Drop for DirRestoreGuard {
    fn drop(&mut self) {
        if let Some(prev) = self.prev_cwd.take() {
            let _ = std::env::set_current_dir(prev);
        }
        #[cfg(windows)]
        unsafe {
            use windows::core::PCWSTR;
            use windows::Win32::System::LibraryLoader::SetDllDirectoryW;
            let _ = SetDllDirectoryW(PCWSTR::null());
        }
    }
}

pub struct LlamaApi {
    _ggml_base: DynLib,
    _ggml: DynLib,
    _llama: DynLib,

    pub model_default_params: FnLlamaModelDefaultParams,
    pub model_load_from_file: FnLlamaModelLoadFromFile,
    pub model_free: FnLlamaModelFree,
    pub model_get_vocab: FnLlamaModelGetVocab,
    pub model_n_embd: FnLlamaModelNEmbd,
    pub context_default_params: FnLlamaContextDefaultParams,
    pub init_from_model: FnLlamaInitFromModel,
    pub free: FnLlamaFree,
    pub batch_init: FnLlamaBatchInit,
    pub batch_free: FnLlamaBatchFree,
    pub batch_get_one: FnLlamaBatchGetOne,
    pub decode: FnLlamaDecode,
    pub get_memory: FnLlamaGetMemory,
    pub memory_clear: FnLlamaMemoryClear,
    pub tokenize: FnLlamaTokenize,
    pub vocab_eos: FnLlamaVocabEos,
    pub token_to_piece: FnLlamaTokenToPiece,
    pub sampler_chain_default_params: FnLlamaSamplerChainDefaultParams,
    pub sampler_chain_init: FnLlamaSamplerChainInit,
    pub sampler_chain_add: FnLlamaSamplerChainAdd,
    pub sampler_init_greedy: FnLlamaSamplerInitGreedy,
    pub sampler_sample: FnLlamaSamplerSample,
    pub sampler_free: FnLlamaSamplerFree,
}

unsafe impl Send for LlamaApi {}
unsafe impl Sync for LlamaApi {}

impl LlamaApi {
    pub fn load(lib_dir: &Path) -> Result<Self, String> {
        let base_path = lib_dir.join("ggml-base.dll");
        let ggml_path = lib_dir.join("ggml.dll");
        let llama_path = lib_dir.join("llama.dll");
        for p in [&base_path, &ggml_path, &llama_path] {
            if !p.exists() {
                return Err(format!("llama.cpp runtime DLL missing: {}", p.display()));
            }
        }

        let prev_cwd = std::env::current_dir().ok();
        let _guard = DirRestoreGuard { prev_cwd };
        let _ = std::env::set_current_dir(lib_dir);

        #[cfg(windows)]
        unsafe {
            use std::os::windows::ffi::OsStrExt;
            use windows::core::PCWSTR;
            use windows::Win32::System::LibraryLoader::SetDllDirectoryW;
            let wide: Vec<u16> = lib_dir.as_os_str().encode_wide().chain(Some(0)).collect();
            let _ = SetDllDirectoryW(PCWSTR(wide.as_ptr()));
        }

        let ggml_base = open_dynlib(&base_path)?;
        let ggml = open_dynlib(&ggml_path)?;
        if let Ok(load_all) =
            unsafe { ggml.get_symbol::<FnGgmlBackendLoadAll>(b"ggml_backend_load_all\0") }
        {
            unsafe { load_all() };
        }
        let llama = open_dynlib(&llama_path)?;

        unsafe {
            let log_set: FnLlamaLogSet = llama.get_symbol(b"llama_log_set\0")?;
            log_set(Some(silent_log_cb), std::ptr::null_mut());

            let backend_init: FnLlamaBackendInit = llama.get_symbol(b"llama_backend_init\0")?;
            backend_init();

            Ok(Self {
                model_default_params: llama.get_symbol(b"llama_model_default_params\0")?,
                model_load_from_file: llama.get_symbol(b"llama_model_load_from_file\0")?,
                model_free: llama.get_symbol(b"llama_model_free\0")?,
                model_get_vocab: llama.get_symbol(b"llama_model_get_vocab\0")?,
                model_n_embd: llama.get_symbol(b"llama_model_n_embd\0")?,
                context_default_params: llama.get_symbol(b"llama_context_default_params\0")?,
                init_from_model: llama.get_symbol(b"llama_init_from_model\0")?,
                free: llama.get_symbol(b"llama_free\0")?,
                batch_init: llama.get_symbol(b"llama_batch_init\0")?,
                batch_free: llama.get_symbol(b"llama_batch_free\0")?,
                batch_get_one: llama.get_symbol(b"llama_batch_get_one\0")?,
                decode: llama.get_symbol(b"llama_decode\0")?,
                get_memory: llama.get_symbol(b"llama_get_memory\0")?,
                memory_clear: llama.get_symbol(b"llama_memory_clear\0")?,
                tokenize: llama.get_symbol(b"llama_tokenize\0")?,
                vocab_eos: llama.get_symbol(b"llama_vocab_eos\0")?,
                token_to_piece: llama.get_symbol(b"llama_token_to_piece\0")?,
                sampler_chain_default_params: llama
                    .get_symbol(b"llama_sampler_chain_default_params\0")?,
                sampler_chain_init: llama.get_symbol(b"llama_sampler_chain_init\0")?,
                sampler_chain_add: llama.get_symbol(b"llama_sampler_chain_add\0")?,
                sampler_init_greedy: llama.get_symbol(b"llama_sampler_init_greedy\0")?,
                sampler_sample: llama.get_symbol(b"llama_sampler_sample\0")?,
                sampler_free: llama.get_symbol(b"llama_sampler_free\0")?,
                _ggml_base: ggml_base,
                _ggml: ggml,
                _llama: llama,
            })
        }
    }
}
