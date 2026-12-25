//! Pure-Rust local offline En->Zh neural machine translation powered by
//! `Xenova/opus-mt-en-zh` (ONNX int8/quantized + KV-cache). Zero GPU VRAM, zero network.

use crate::ort_ffi::{OrtRuntime, OrtSession, OrtTensorInput};
use serde_json::Value;
use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

const ENC_NAME: &str = "encoder_model_quantized.onnx";
const DEC_NAME: &str = "decoder_model_merged_quantized.onnx";
const TOK_NAME: &str = "tokenizer.json";

const NUM_LAYERS: usize = 6;
const NUM_HEADS: i64 = 8;
const HEAD_DIM: i64 = 64;
const DECODER_START_ID: i64 = 65_000;
const EOS_ID: i64 = 0;
const UNK_ID: i64 = 1;
const PAD_ID: i64 = 65_000;
const MAX_PIECE_CHARS: usize = 32;

pub fn discover_opus_mt_dir(configured: Option<&str>) -> Option<PathBuf> {
    let mut candidates = Vec::new();
    if let Some(c) = configured.map(str::trim).filter(|s| !s.is_empty()) {
        candidates.push(PathBuf::from(c));
    }
    if let Ok(env_dir) = std::env::var("LIVESUB_OPUS_MT_DIR") {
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
                .join("opus-mt-en-zh"),
        );
    }
    candidates.into_iter().find(|p| {
        p.join(ENC_NAME).exists() && p.join(DEC_NAME).exists() && p.join(TOK_NAME).exists()
    })
}

pub struct UnigramTokenizer {
    tok2id: HashMap<String, (usize, f64)>,
    id2tok: Vec<String>,
}

impl UnigramTokenizer {
    pub fn from_json_file(path: &Path) -> Result<Self, String> {
        let raw = fs::read_to_string(path)
            .map_err(|e| format!("failed to read tokenizer {}: {}", path.display(), e))?;
        let val: Value = serde_json::from_str(&raw)
            .map_err(|e| format!("failed to parse tokenizer JSON: {}", e))?;
        let vocab_arr = val
            .pointer("/model/vocab")
            .and_then(Value::as_array)
            .ok_or_else(|| "tokenizer.json missing /model/vocab".to_string())?;

        let mut tok2id = HashMap::with_capacity(vocab_arr.len());
        let mut id2tok = Vec::with_capacity(vocab_arr.len());

        for (idx, item) in vocab_arr.iter().enumerate() {
            let piece = item
                .get(0)
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            let score = item.get(1).and_then(Value::as_f64).unwrap_or(-100.0);
            tok2id.entry(piece.clone()).or_insert((idx, score));
            id2tok.push(piece);
        }

        Ok(Self { tok2id, id2tok })
    }

    pub fn encode(&self, text: &str) -> Vec<i64> {
        let mut ids = Vec::new();
        for word in text.split_whitespace() {
            let mut piece = String::with_capacity(word.len() + 4);
            piece.push('\u{2581}');
            piece.push_str(word);

            let chars: Vec<(usize, char)> = piece.char_indices().collect();
            let n = chars.len();
            if n == 0 {
                continue;
            }
            let byte_end = |ci: usize| -> usize {
                if ci < n {
                    chars[ci].0
                } else {
                    piece.len()
                }
            };

            let mut dp = vec![-1e18f64; n + 1];
            let mut back = vec![0usize; n + 1];
            let mut bt = vec![UNK_ID; n + 1];
            dp[0] = 0.0;

            for i in 0..n {
                if dp[i] < -1e17 {
                    continue;
                }
                let max_j = (i + MAX_PIECE_CHARS).min(n);
                let bi = byte_end(i);
                for j in (i + 1)..=max_j {
                    let bj = byte_end(j);
                    if let Some(&(tid, score)) = self.tok2id.get(&piece[bi..bj]) {
                        let cand = dp[i] + score;
                        if cand > dp[j] {
                            dp[j] = cand;
                            back[j] = i;
                            bt[j] = tid as i64;
                        }
                    }
                }
                // Single-char fallback so OOV characters don't collapse the whole word.
                let next_sc = dp[i] - 50.0;
                if dp[i + 1] < -1e17 && next_sc > dp[i + 1] {
                    dp[i + 1] = next_sc;
                    back[i + 1] = i;
                    bt[i + 1] = UNK_ID;
                }
            }

            if dp[n] < -1e17 {
                ids.push(UNK_ID);
            } else {
                let mut tmp = Vec::new();
                let mut cur = n;
                while cur > 0 {
                    tmp.push(bt[cur]);
                    cur = back[cur];
                }
                tmp.reverse();
                ids.extend(tmp);
            }
        }
        ids.push(EOS_ID);
        ids
    }

    pub fn decode(&self, token_ids: &[i64]) -> String {
        let mut out = String::new();
        for &id in token_ids {
            if id == EOS_ID || id == PAD_ID || id == UNK_ID || id < 0 {
                continue;
            }
            if let Some(piece) = self.id2tok.get(id as usize) {
                out.push_str(piece);
            }
        }
        let cleaned = out.replace('\u{2581}', " ");
        // Compact redundant spaces between CJK characters.
        let mut final_s = String::with_capacity(cleaned.len());
        let mut prev_cjk = false;
        let mut pending_space = false;
        for ch in cleaned.trim().chars() {
            if ch == ' ' {
                pending_space = true;
                continue;
            }
            let cur_cjk = is_cjk(ch);
            if pending_space && !final_s.is_empty() && !(prev_cjk && cur_cjk) {
                final_s.push(' ');
            }
            pending_space = false;
            final_s.push(ch);
            prev_cjk = cur_cjk;
        }
        final_s.trim().to_string()
    }
}

fn is_cjk(ch: char) -> bool {
    let c = ch as u32;
    (0x3000..=0x303F).contains(&c)
        || (0x4E00..=0x9FFF).contains(&c)
        || (0xFF00..=0xFFEF).contains(&c)
}

struct OpusMtState {
    ort: OrtRuntime,
    enc: OrtSession,
    dec: OrtSession,
    tokenizer: UnigramTokenizer,
    // Pre-built constant tensor names for decoder loop.
    dec_past_names: [[String; 4]; NUM_LAYERS],
    dec_present_names: [[String; 4]; NUM_LAYERS],
    dec_only_out_names: Vec<String>,
}

unsafe impl Send for OpusMtState {}

impl Drop for OpusMtState {
    fn drop(&mut self) {
        self.ort.release_session(&mut self.enc);
        self.ort.release_session(&mut self.dec);
    }
}

pub struct OpusMtEngine {
    state: Mutex<OpusMtState>,
    version: String,
}

impl OpusMtEngine {
    pub fn load(ort_dll: &Path, model_dir: &Path, num_threads: i32) -> Result<Self, String> {
        let enc_path = model_dir.join(ENC_NAME);
        let dec_path = model_dir.join(DEC_NAME);
        let tok_path = model_dir.join(TOK_NAME);

        let tokenizer = UnigramTokenizer::from_json_file(&tok_path)?;
        let ort = OrtRuntime::new(ort_dll)?;
        let threads = num_threads.clamp(1, 4);
        let enc = ort.load_session(&enc_path, threads)?;
        let dec = ort.load_session(&dec_path, threads)?;
        let ort_ver = ort.version().to_string();

        let dec_past_names = std::array::from_fn(|l| {
            [
                format!("past_key_values.{}.decoder.key", l),
                format!("past_key_values.{}.decoder.value", l),
                format!("past_key_values.{}.encoder.key", l),
                format!("past_key_values.{}.encoder.value", l),
            ]
        });
        let dec_present_names = std::array::from_fn(|l| {
            [
                format!("present.{}.decoder.key", l),
                format!("present.{}.decoder.value", l),
                format!("present.{}.encoder.key", l),
                format!("present.{}.encoder.value", l),
            ]
        });
        let mut dec_only_out_names = Vec::with_capacity(1 + NUM_LAYERS * 2);
        dec_only_out_names.push("logits".to_string());
        for l in 0..NUM_LAYERS {
            dec_only_out_names.push(format!("present.{}.decoder.key", l));
            dec_only_out_names.push(format!("present.{}.decoder.value", l));
        }

        Ok(Self {
            state: Mutex::new(OpusMtState {
                ort,
                enc,
                dec,
                tokenizer,
                dec_past_names,
                dec_present_names,
                dec_only_out_names,
            }),
            version: format!("Opus-MT En→Zh 离线 (ORT {})", ort_ver),
        })
    }

    pub fn version(&self) -> &str {
        &self.version
    }

    pub fn translate(&self, text: &str) -> Result<String, String> {
        let trimmed = text.trim();
        if trimmed.is_empty() {
            return Ok(String::new());
        }
        let guard = self
            .state
            .lock()
            .map_err(|_| "OpusMtEngine mutex poisoned".to_string())?;

        let input_ids = guard.tokenizer.encode(trimmed);
        let enc_len = input_ids.len() as i64;
        if enc_len <= 1 {
            return Ok(String::new());
        }
        let attn_mask = vec![1i64; input_ids.len()];
        let enc_shape = [1i64, enc_len];

        let enc_outs = guard.ort.run_typed(
            &guard.enc,
            &[
                OrtTensorInput::I64("input_ids", &enc_shape, &input_ids),
                OrtTensorInput::I64("attention_mask", &enc_shape, &attn_mask),
            ],
            &["last_hidden_state"],
        )?;
        let (hs_shape, hs_data) = &enc_outs[0];

        // Initialize dummy KV tensors for step 0 (`use_cache_branch = false`).
        let dummy_kv_shape = [1i64, NUM_HEADS, 1, HEAD_DIM];
        let dummy_kv = vec![0.0f32; (NUM_HEADS * HEAD_DIM) as usize];
        let mut dec_k: Vec<(Vec<i64>, Vec<f32>)> =
            (0..NUM_LAYERS).map(|_| (dummy_kv_shape.to_vec(), dummy_kv.clone())).collect();
        let mut dec_v: Vec<(Vec<i64>, Vec<f32>)> =
            (0..NUM_LAYERS).map(|_| (dummy_kv_shape.to_vec(), dummy_kv.clone())).collect();
        let mut enc_k: Vec<(Vec<i64>, Vec<f32>)> =
            (0..NUM_LAYERS).map(|_| (dummy_kv_shape.to_vec(), dummy_kv.clone())).collect();
        let mut enc_v: Vec<(Vec<i64>, Vec<f32>)> =
            (0..NUM_LAYERS).map(|_| (dummy_kv_shape.to_vec(), dummy_kv.clone())).collect();

        let all_out_names: Vec<&str> = {
            let mut v = Vec::with_capacity(1 + NUM_LAYERS * 4);
            v.push("logits");
            for l in 0..NUM_LAYERS {
                for j in 0..4 {
                    v.push(guard.dec_present_names[l][j].as_str());
                }
            }
            v
        };
        let dec_only_refs: Vec<&str> = guard
            .dec_only_out_names
            .iter()
            .map(String::as_str)
            .collect();

        let mut cur_id: [i64; 1] = [DECODER_START_ID];
        let cur_shape = [1i64, 1i64];
        let bool_shape = [1i64];
        let max_steps = (input_ids.len() * 3).clamp(16, 64);
        let mut out_ids = Vec::with_capacity(max_steps);

        for step in 0..max_steps {
            let use_cache: [u8; 1] = [if step > 0 { 1 } else { 0 }];
            let mut inputs = Vec::with_capacity(4 + NUM_LAYERS * 4);
            inputs.push(OrtTensorInput::I64(
                "encoder_attention_mask",
                &enc_shape,
                &attn_mask,
            ));
            inputs.push(OrtTensorInput::I64("input_ids", &cur_shape, &cur_id));
            inputs.push(OrtTensorInput::F32(
                "encoder_hidden_states",
                hs_shape.as_slice(),
                hs_data.as_slice(),
            ));
            for l in 0..NUM_LAYERS {
                inputs.push(OrtTensorInput::F32(
                    guard.dec_past_names[l][0].as_str(),
                    dec_k[l].0.as_slice(),
                    dec_k[l].1.as_slice(),
                ));
                inputs.push(OrtTensorInput::F32(
                    guard.dec_past_names[l][1].as_str(),
                    dec_v[l].0.as_slice(),
                    dec_v[l].1.as_slice(),
                ));
                inputs.push(OrtTensorInput::F32(
                    guard.dec_past_names[l][2].as_str(),
                    enc_k[l].0.as_slice(),
                    enc_k[l].1.as_slice(),
                ));
                inputs.push(OrtTensorInput::F32(
                    guard.dec_past_names[l][3].as_str(),
                    enc_v[l].0.as_slice(),
                    enc_v[l].1.as_slice(),
                ));
            }
            inputs.push(OrtTensorInput::Bool(
                "use_cache_branch",
                &bool_shape,
                &use_cache,
            ));

            let out_names = if step == 0 {
                &all_out_names[..]
            } else {
                &dec_only_refs[..]
            };
            let mut outs = guard.ort.run_typed(&guard.dec, &inputs, out_names)?;

            let logits = &outs[0].1;
            let mut best_id = 0usize;
            let mut best_val = f32::NEG_INFINITY;
            for (i, &v) in logits.iter().enumerate() {
                if v > best_val && i != PAD_ID as usize {
                    best_val = v;
                    best_id = i;
                }
            }
            let next_id = best_id as i64;
            if next_id == EOS_ID {
                break;
            }
            out_ids.push(next_id);
            // Stop immediately if a token repeats 4+ times consecutively.
            if out_ids.len() >= 4 {
                let n = out_ids.len();
                if out_ids[n - 4..n].iter().all(|&t| t == next_id) {
                    out_ids.truncate(n - 3);
                    break;
                }
            }
            cur_id[0] = next_id;

            // Update KV cache with returned tensors.
            if step == 0 {
                let mut idx = 1usize;
                for l in 0..NUM_LAYERS {
                    dec_k[l] = std::mem::take(&mut outs[idx]);
                    idx += 1;
                    dec_v[l] = std::mem::take(&mut outs[idx]);
                    idx += 1;
                    enc_k[l] = std::mem::take(&mut outs[idx]);
                    idx += 1;
                    enc_v[l] = std::mem::take(&mut outs[idx]);
                    idx += 1;
                }
            } else {
                let mut idx = 1usize;
                for l in 0..NUM_LAYERS {
                    dec_k[l] = std::mem::take(&mut outs[idx]);
                    idx += 1;
                    dec_v[l] = std::mem::take(&mut outs[idx]);
                    idx += 1;
                }
            }
        }

        Ok(guard.tokenizer.decode(&out_ids))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::qwen3_engine::discover_ort_dll;

    #[test]
    fn opus_mt_translates_english_locally_when_model_present() {
        let (Some(ort), Some(model_dir)) = (discover_ort_dll(None), discover_opus_mt_dir(None))
        else {
            return;
        };
        let eng = OpusMtEngine::load(&ort, &model_dir, 4).expect("OpusMtEngine load failed");
        let zh = eng
            .translate("Hello everyone, welcome to the real-time subtitle test.")
            .expect("Opus-MT translate failed");
        assert!(
            zh.contains("大家好") && zh.contains("字幕"),
            "unexpected Opus-MT output: {:?}",
            zh
        );
    }
}
