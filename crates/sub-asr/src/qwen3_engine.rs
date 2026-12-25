//! Pure-Rust hybrid Qwen3-ASR-1.7B engine reusing local ONNX encoders
//! + llama.cpp Vulkan GGUF decoder (zero duplicate model downloads).

use crate::gguf_emb::GgufTokenEmbedding;
use crate::llama_ffi::{LlamaApi, LlamaToken};
use crate::mel::{feat_output_lengths, WhisperMel, N_MELS};
use crate::ort_ffi::{OrtRuntime, OrtSession};
use crate::sherpa_engine::{AsrEngine, AsrOutput};
use std::ffi::{c_char, c_void, CString};
use std::path::{Path, PathBuf};
use std::sync::Mutex;

const FE_FILENAME: &str = "qwen3_asr_encoder_frontend.int8.onnx";
const BE_FILENAME: &str = "qwen3_asr_encoder_backend.int8.onnx";
const GGUF_FILENAME: &str = "qwen3_asr_llm.q8_0.gguf";

pub fn discover_qwen3_model_dir(configured: Option<&str>) -> Option<PathBuf> {
    let mut candidates: Vec<PathBuf> = Vec::new();
    if let Some(c) = configured.map(str::trim).filter(|s| !s.is_empty()) {
        candidates.push(PathBuf::from(c));
    }
    if let Ok(env_dir) = std::env::var("LIVESUB_QWEN3_DIR") {
        let trimmed = env_dir.trim();
        if !trimmed.is_empty() {
            candidates.push(PathBuf::from(trimmed));
        }
    }
    if let Ok(exe) = std::env::current_exe() {
        if let Some(parent) = exe.parent() {
            candidates.push(parent.join("models").join("qwen3_17b_vulkan"));
            candidates.push(parent.join("models"));
        }
    }
    #[cfg(target_os = "windows")]
    if let Ok(local) = std::env::var("LOCALAPPDATA") {
        let base = PathBuf::from(local);
        candidates.push(base.join("LiveSub").join("models").join("qwen3_17b_vulkan"));
        candidates.push(base.join("LocalVoicePC").join("models").join("qwen3_17b_vulkan"));
    }

    candidates.into_iter().find(|p| {
        p.join(FE_FILENAME).exists()
            && p.join(BE_FILENAME).exists()
            && p.join(GGUF_FILENAME).exists()
    })
}

pub fn discover_llama_cpp_dir(configured: Option<&str>) -> Option<PathBuf> {
    let mut candidates: Vec<PathBuf> = Vec::new();
    if let Some(c) = configured.map(str::trim).filter(|s| !s.is_empty()) {
        candidates.push(PathBuf::from(c));
    }
    if let Ok(env_dir) = std::env::var("LIVESUB_LLAMA_CPP_DIR") {
        let trimmed = env_dir.trim();
        if !trimmed.is_empty() {
            candidates.push(PathBuf::from(trimmed));
        }
    }
    if let Ok(exe) = std::env::current_exe() {
        if let Some(parent) = exe.parent() {
            candidates.push(parent.join("runtime"));
            candidates.push(parent.to_path_buf());
        }
    }
    #[cfg(target_os = "windows")]
    if let Ok(local) = std::env::var("LOCALAPPDATA") {
        let base = PathBuf::from(local);
        candidates.push(base.join("LiveSub").join("runtime"));
        candidates.push(base.join("LocalVoicePC").join("runtime"));
    }

    candidates
        .into_iter()
        .find(|p| p.join("llama.dll").exists() && p.join("ggml.dll").exists())
}

pub fn discover_ort_dll(configured: Option<&str>) -> Option<PathBuf> {
    let mut candidates: Vec<PathBuf> = Vec::new();
    if let Some(c) = configured.map(str::trim).filter(|s| !s.is_empty()) {
        candidates.push(PathBuf::from(c));
    }
    if let Ok(env_dll) = std::env::var("LIVESUB_ORT_DLL") {
        let trimmed = env_dll.trim();
        if !trimmed.is_empty() {
            candidates.push(PathBuf::from(trimmed));
        }
    }
    if let Ok(exe) = std::env::current_exe() {
        if let Some(parent) = exe.parent() {
            candidates.push(parent.join("runtime").join("onnxruntime.dll"));
            candidates.push(parent.join("onnxruntime.dll"));
        }
    }
    #[cfg(target_os = "windows")]
    if let Ok(local) = std::env::var("LOCALAPPDATA") {
        let base = PathBuf::from(local);
        candidates.push(base.join("LiveSub").join("runtime").join("onnxruntime.dll"));
        candidates.push(base.join("LocalVoicePC").join("runtime").join("onnxruntime.dll"));
    }
    candidates.into_iter().find(|p| p.exists())
}

struct Qwen3State {
    ort: OrtRuntime,
    sess_fe: OrtSession,
    sess_be: OrtSession,
    llama: LlamaApi,
    model: *mut c_void,
    vocab: *mut c_void,
    ctx: *mut c_void,
    sampler: *mut c_void,
    emb_table: GgufTokenEmbedding,
    mel: WhisperMel,
    n_embd: usize,
    eos_token: LlamaToken,
    id_im_end: LlamaToken,
    pre_toks: Vec<LlamaToken>,
    suf_toks: Vec<LlamaToken>,
}

unsafe impl Send for Qwen3State {}

impl Qwen3State {
    fn tokenize(&self, text: &str) -> Result<Vec<LlamaToken>, String> {
        let raw = text.as_bytes();
        let mut cap = (raw.len() + 8).max(16);
        let mut buf = vec![0 as LlamaToken; cap];
        let mut n = unsafe {
            (self.llama.tokenize)(
                self.vocab,
                raw.as_ptr() as *const c_char,
                raw.len() as i32,
                buf.as_mut_ptr(),
                cap as i32,
                false,
                true,
            )
        };
        if n < 0 {
            cap = (-n as usize) + 4;
            buf.resize(cap, 0);
            n = unsafe {
                (self.llama.tokenize)(
                    self.vocab,
                    raw.as_ptr() as *const c_char,
                    raw.len() as i32,
                    buf.as_mut_ptr(),
                    cap as i32,
                    false,
                    true,
                )
            };
        }
        buf.truncate(n.max(0) as usize);
        Ok(buf)
    }

    fn token_bytes(&self, tok: LlamaToken) -> Vec<u8> {
        let mut buf = vec![0u8; 128];
        let n = unsafe {
            (self.llama.token_to_piece)(
                self.vocab,
                tok,
                buf.as_mut_ptr() as *mut c_char,
                buf.len() as i32,
                0,
                true,
            )
        };
        if n > 0 {
            buf.truncate(n as usize);
            return buf;
        }
        if n < 0 {
            let need = (-n) as usize;
            buf.resize(need, 0);
            let n2 = unsafe {
                (self.llama.token_to_piece)(
                    self.vocab,
                    tok,
                    buf.as_mut_ptr() as *mut c_char,
                    need as i32,
                    0,
                    true,
                )
            };
            if n2 > 0 {
                buf.truncate(n2 as usize);
                return buf;
            }
        }
        Vec::new()
    }

    fn encode_audio(&self, samples: &[f32]) -> Result<(usize, Vec<f32>), String> {
        let (t_orig, mut mel_data) = self.mel.extract(samples);
        if t_orig == 0 {
            return Ok((0, Vec::new()));
        }

        let pad = (100 - (t_orig % 100)) % 100;
        let t_padded = t_orig + pad;
        if pad > 0 {
            let mut padded = vec![0.0f32; N_MELS * t_padded];
            for m in 0..N_MELS {
                let src = &mel_data[m * t_orig..(m + 1) * t_orig];
                let dst = &mut padded[m * t_padded..m * t_padded + t_orig];
                dst.copy_from_slice(src);
            }
            mel_data = padded;
        }

        let num_chunks = t_padded / 100;
        let mut chunk_buf = vec![0.0f32; N_MELS * 100];
        let mut hidden_all = Vec::with_capacity(num_chunks * 13 * 1024);
        let mut fe_hidden_dim = 1024usize;
        let mut fe_frames_total = 0usize;

        for c in 0..num_chunks {
            for m in 0..N_MELS {
                let src = &mel_data[m * t_padded + c * 100..m * t_padded + (c + 1) * 100];
                let dst = &mut chunk_buf[m * 100..(m + 1) * 100];
                dst.copy_from_slice(src);
            }
            let shape = [1i64, N_MELS as i64, 100];
            let (out_dims, out_data) = self.ort.run_f32(
                &self.sess_fe,
                &[("chunk_mel", &shape, &chunk_buf)],
                "chunk_out",
            )?;
            let chunk_t = out_dims.get(1).copied().unwrap_or(13) as usize;
            fe_hidden_dim = out_dims.get(2).copied().unwrap_or(1024) as usize;
            fe_frames_total += chunk_t;
            hidden_all.extend_from_slice(&out_data);
        }

        let t_out = feat_output_lengths(t_orig).min(fe_frames_total);
        if t_out == 0 {
            return Ok((0, Vec::new()));
        }
        hidden_all.truncate(t_out * fe_hidden_dim);

        let hs_shape = [1i64, t_out as i64, fe_hidden_dim as i64];
        let mask_shape = [1i64, 1i64, t_out as i64, t_out as i64];
        let mask = vec![0.0f32; t_out * t_out];

        let (be_dims, be_data) = self.ort.run_f32(
            &self.sess_be,
            &[
                ("hidden_states", &hs_shape, &hidden_all),
                ("attention_mask", &mask_shape, &mask),
            ],
            "last_hidden_state",
        )?;

        let out_seq = be_dims.get(1).copied().unwrap_or(t_out as i64) as usize;
        Ok((out_seq, be_data))
    }

    fn decode_audio(&mut self, samples: &[f32], max_new_tokens: usize) -> Result<AsrOutput, String> {
        if samples.is_empty() {
            return Ok(AsrOutput {
                text: String::new(),
                lang: String::new(),
            });
        }

        // Silence skip + automatic gain control (AGC) for quiet web audio / external DACs.
        let mut peak = 0.0f32;
        let mut sum_sq = 0.0f64;
        for &s in samples {
            let a = s.abs();
            if a > peak {
                peak = a;
            }
            sum_sq += (s as f64) * (s as f64);
        }
        let rms = (sum_sq / samples.len() as f64).sqrt() as f32;
        if rms < 0.0006 || peak < 0.0015 {
            return Ok(AsrOutput {
                text: String::new(),
                lang: String::new(),
            });
        }
        let boosted: Vec<f32>;
        let audio_in: &[f32] = if peak < 0.35 {
            let gain = (0.55 / peak).min(18.0);
            boosted = samples
                .iter()
                .map(|&s| (s * gain).clamp(-0.98, 0.98))
                .collect();
            &boosted
        } else {
            samples
        };

        let (mut n_a, mut aud_emb) = self.encode_audio(audio_in)?;
        if n_a == 0 {
            return Ok(AsrOutput {
                text: String::new(),
                lang: String::new(),
            });
        }

        let n_p = self.pre_toks.len();
        let n_s = self.suf_toks.len();
        if n_p + n_a + n_s > 540 {
            let keep = 540usize.saturating_sub(n_p + n_s).max(1);
            n_a = n_a.min(keep);
            aud_emb.truncate(n_a * self.n_embd);
        }
        let total = n_p + n_a + n_s;

        let pre_emb = self.emb_table.lookup(&self.pre_toks)?;
        let suf_emb = self.emb_table.lookup(&self.suf_toks)?;

        let mut full = Vec::with_capacity(total * self.n_embd);
        full.extend_from_slice(&pre_emb);
        full.extend_from_slice(&aud_emb);
        full.extend_from_slice(&suf_emb);

        let mut pos_arr = vec![0i32; total * 4];
        for i in 0..total {
            pos_arr[i] = i as i32;
            pos_arr[total + i] = i as i32;
            pos_arr[total * 2 + i] = i as i32;
        }

        unsafe {
            let mem = (self.llama.get_memory)(self.ctx);
            (self.llama.memory_clear)(mem, true);

            let batch_cap = (total * 4).max(512) as i32;
            let mut batch = (self.llama.batch_init)(batch_cap, self.n_embd as i32, 1);
            batch.n_tokens = total as i32;
            std::ptr::copy_nonoverlapping(full.as_ptr(), batch.embd, full.len());
            std::ptr::copy_nonoverlapping(pos_arr.as_ptr(), batch.pos, pos_arr.len());
            for i in 0..total {
                *batch.n_seq_id.add(i) = 1;
                let seq_ptr = *batch.seq_id.add(i);
                *seq_ptr = 0;
                *batch.logits.add(i) = if i == total - 1 { 1 } else { 0 };
            }
            let rc = (self.llama.decode)(self.ctx, batch);
            (self.llama.batch_free)(batch);
            if rc != 0 {
                return Err(format!("llama_decode prefill failed with code {}", rc));
            }

            let mut tok = (self.llama.sampler_sample)(self.sampler, self.ctx, -1);
            let mut out_bytes = Vec::new();
            let mut gen_toks: Vec<LlamaToken> = Vec::with_capacity(max_new_tokens);
            let mut one_tok = [0 as LlamaToken; 1];
            let mut looped = false;

            for _ in 0..max_new_tokens {
                if tok == self.eos_token || tok == self.id_im_end {
                    break;
                }
                gen_toks.push(tok);
                if has_repetition_loop(&gen_toks) {
                    looped = true;
                    break;
                }
                out_bytes.extend_from_slice(&self.token_bytes(tok));
                one_tok[0] = tok;
                let one_batch = (self.llama.batch_get_one)(one_tok.as_mut_ptr(), 1);
                if (self.llama.decode)(self.ctx, one_batch) != 0 {
                    break;
                }
                tok = (self.llama.sampler_sample)(self.sampler, self.ctx, -1);
            }

            if looped && gen_toks.len() <= 16 {
                return Ok(AsrOutput {
                    text: String::new(),
                    lang: String::new(),
                });
            }
            let raw = String::from_utf8_lossy(&out_bytes).into_owned();
            Ok(parse_qwen3_output(&raw))
        }
    }
}

impl Drop for Qwen3State {
    fn drop(&mut self) {
        unsafe {
            if !self.sampler.is_null() {
                (self.llama.sampler_free)(self.sampler);
                self.sampler = std::ptr::null_mut();
            }
            if !self.ctx.is_null() {
                (self.llama.free)(self.ctx);
                self.ctx = std::ptr::null_mut();
            }
            if !self.model.is_null() {
                (self.llama.model_free)(self.model);
                self.model = std::ptr::null_mut();
            }
        }
        self.ort.release_session(&mut self.sess_fe);
        self.ort.release_session(&mut self.sess_be);
    }
}

fn has_repetition_loop(toks: &[LlamaToken]) -> bool {
    let n = toks.len();
    // Single token repeated >= 5 times consecutively
    if n >= 5 {
        let last = toks[n - 1];
        if toks[n - 5..n].iter().all(|&t| t == last) {
            return true;
        }
    }
    // Phrase n-gram (len 2..=4) repeated >= 4 times consecutively
    for k in 2..=4 {
        if n >= k * 4 {
            let tail = &toks[n - k..n];
            let mut ok = true;
            for rep in 1..4 {
                let start = n - k * (rep + 1);
                if &toks[start..start + k] != tail {
                    ok = false;
                    break;
                }
            }
            if ok {
                return true;
            }
        }
    }
    false
}

fn parse_qwen3_output(raw: &str) -> AsrOutput {
    let mut s = raw.trim().to_string();
    let mut lang = String::new();

    if let Some(pos) = s.find("<asr_text>") {
        let prefix = s[..pos].trim();
        if let Some(l) = prefix.strip_prefix("language ") {
            lang = normalize_qwen_lang(l.trim());
        }
        s = s[pos + "<asr_text>".len()..].trim().to_string();
    } else if let Some(rest) = s.strip_prefix("language ") {
        if let Some(nl) = rest.find('\n') {
            lang = normalize_qwen_lang(rest[..nl].trim());
            s = rest[nl + 1..].trim().to_string();
        }
    }

    // Remove residual special tags if any leaked through
    for tag in ["<|im_end|>", "<|endoftext|>", "<asr_text>"] {
        s = s.replace(tag, "");
    }
    AsrOutput {
        text: s.trim().to_string(),
        lang,
    }
}

fn normalize_qwen_lang(name: &str) -> String {
    match name.to_ascii_lowercase().as_str() {
        "chinese" | "mandarin" | "zh" => "zh".to_string(),
        "english" | "en" => "en".to_string(),
        "spanish" | "es" => "es".to_string(),
        "french" | "fr" => "fr".to_string(),
        "german" | "de" => "de".to_string(),
        "russian" | "ru" => "ru".to_string(),
        "italian" | "it" => "it".to_string(),
        "portuguese" | "pt" => "pt".to_string(),
        "japanese" | "ja" => "ja".to_string(),
        "korean" | "ko" => "ko".to_string(),
        "cantonese" | "yue" => "yue".to_string(),
        other => other.to_string(),
    }
}

pub struct Qwen3VulkanEngine {
    state: Mutex<Qwen3State>,
    version: String,
}

impl Qwen3VulkanEngine {
    pub fn load(
        model_dir: &Path,
        llama_dir: &Path,
        ort_dll: &Path,
        use_gpu: bool,
        num_threads: i32,
    ) -> Result<Self, String> {
        let fe_path = model_dir.join(FE_FILENAME);
        let be_path = model_dir.join(BE_FILENAME);
        let gguf_path = model_dir.join(GGUF_FILENAME);

        let ort = OrtRuntime::new(ort_dll)?;
        let ort_ver = ort.version().to_string();
        let threads = num_threads.clamp(1, 3);
        let sess_fe = ort.load_session(&fe_path, threads)?;
        let sess_be = ort.load_session(&be_path, threads)?;

        let emb_table = GgufTokenEmbedding::open(&gguf_path)?;
        let llama = LlamaApi::load(llama_dir)?;

        let c_gguf = CString::new(gguf_path.to_string_lossy().as_bytes())
            .map_err(|_| "GGUF path contains NUL byte".to_string())?;

        let (model, vocab, n_embd, eos_token, ctx, sampler) = unsafe {
            let mut mp = (llama.model_default_params)();
            mp.n_gpu_layers = if use_gpu { 99 } else { 0 };
            let model = (llama.model_load_from_file)(c_gguf.as_ptr(), mp);
            if model.is_null() {
                return Err(format!(
                    "llama_model_load_from_file failed for {}",
                    gguf_path.display()
                ));
            }
            let vocab = (llama.model_get_vocab)(model);
            let n_embd = (llama.model_n_embd)(model) as usize;
            let eos_token = (llama.vocab_eos)(vocab);

            let mut cp = (llama.context_default_params)();
            cp.n_ctx = 768;
            cp.n_batch = 512;
            cp.n_ubatch = 256;
            cp.n_seq_max = 1;
            cp.n_threads = threads;
            cp.n_threads_batch = threads;
            cp.pooling_type = -1;
            cp.attention_type = -1;
            cp.embeddings = false;
            cp.offload_kqv = use_gpu;
            cp.op_offload = use_gpu;
            cp.no_perf = true;

            let ctx = (llama.init_from_model)(model, cp);
            if ctx.is_null() {
                (llama.model_free)(model);
                return Err("llama_init_from_model returned NULL".to_string());
            }

            let mut sp = (llama.sampler_chain_default_params)();
            sp.no_perf = true;
            let sampler = (llama.sampler_chain_init)(sp);
            (llama.sampler_chain_add)(sampler, (llama.sampler_init_greedy)());

            (model, vocab, n_embd, eos_token, ctx, sampler)
        };

        let mut state = Qwen3State {
            ort,
            sess_fe,
            sess_be,
            llama,
            model,
            vocab,
            ctx,
            sampler,
            emb_table,
            mel: WhisperMel::new(),
            n_embd,
            eos_token,
            id_im_end: 151645,
            pre_toks: Vec::new(),
            suf_toks: Vec::new(),
        };

        let id_im_start = *state.tokenize("<|im_start|>")?.first().unwrap_or(&151644);
        let id_im_end = *state.tokenize("<|im_end|>")?.first().unwrap_or(&151645);
        let id_aud_start = *state.tokenize("<|audio_start|>")?.first().unwrap_or(&151669);
        let id_aud_end = *state.tokenize("<|audio_end|>")?.first().unwrap_or(&151670);
        let id_asr_text = *state.tokenize("<asr_text>")?.first().unwrap_or(&151704);
        state.id_im_end = id_im_end;

        let mut pre = vec![id_im_start];
        pre.extend(state.tokenize("system\nYou are a helpful assistant.")?);
        pre.push(id_im_end);
        pre.push(id_im_start);
        pre.extend(state.tokenize("user\n")?);
        pre.push(id_aud_start);
        state.pre_toks = pre;

        let mut suf = vec![id_aud_end, id_im_end, id_im_start];
        suf.extend(state.tokenize("assistant\n")?);
        suf.push(id_asr_text);
        state.suf_toks = suf;

        // Lightweight warmup to compile Vulkan shaders once during async load.
        let _ = state.decode_audio(&vec![0.0f32; 16_000], 4);

        let backend_tag = if use_gpu { "Vulkan" } else { "CPU" };
        Ok(Self {
            state: Mutex::new(state),
            version: format!("Qwen3-1.7B {} / ORT {}", backend_tag, ort_ver),
        })
    }
}

impl AsrEngine for Qwen3VulkanEngine {
    fn version(&self) -> &str {
        &self.version
    }

    fn transcribe(&self, samples_16k: &[f32]) -> Result<AsrOutput, String> {
        let mut guard = self
            .state
            .lock()
            .map_err(|_| "Qwen3VulkanEngine mutex poisoned".to_string())?;
        let audio_sec = samples_16k.len() as f32 / 16_000.0;
        let budget = ((audio_sec * 18.0).ceil() as usize).clamp(24, 180);
        guard.decode_audio(samples_16k, budget)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_qwen3_lang_prefix() {
        let out = parse_qwen3_output("language English<asr_text>Hello world!");
        assert_eq!(out.lang, "en");
        assert_eq!(out.text, "Hello world!");

        let plain = parse_qwen3_output("你好世界<|im_end|>");
        assert_eq!(plain.text, "你好世界");
    }

    #[test]
    fn detects_token_and_ngram_repetition_loops() {
        assert!(!has_repetition_loop(&[1, 2, 3, 4]));
        assert!(has_repetition_loop(&[9, 9, 9, 9, 9]));
        assert!(!has_repetition_loop(&[1, 2, 1, 2, 1, 2]));
        assert!(has_repetition_loop(&[1, 2, 1, 2, 1, 2, 1, 2]));
        assert!(has_repetition_loop(&[10, 20, 30, 10, 20, 30, 10, 20, 30, 10, 20, 30]));
    }
}
