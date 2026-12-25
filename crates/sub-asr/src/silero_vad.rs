//! Pure-Rust Silero VAD v5 ONNX segmenter reusing existing local `silero_vad.onnx`
//! (zero extra downloads, zero GPU memory usage, 1 CPU thread).

use crate::ort_ffi::{OrtRuntime, OrtSession};
use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use sub_core::SpeechSegment;

const SAMPLE_RATE: usize = 16_000;
const CHUNK_SAMPLES: usize = 512; // 32ms @ 16kHz
const CONTEXT_SAMPLES: usize = 64;
const CHUNK_MS: u32 = 32;
const STATE_LEN: usize = 2 * 1 * 128;

pub fn discover_silero_vad_onnx() -> Option<PathBuf> {
    for var in ["LIVESUB_SILERO_VAD", "LIVESUB_SILERO_ONNX"] {
        if let Ok(env_path) = std::env::var(var) {
            let trimmed = env_path.trim();
            if !trimmed.is_empty() {
                let p = PathBuf::from(trimmed);
                if p.exists() {
                    return Some(p);
                }
            }
        }
    }
    let mut candidates: Vec<PathBuf> = Vec::new();
    if let Ok(exe) = std::env::current_exe() {
        if let Some(parent) = exe.parent() {
            candidates.push(parent.join("runtime").join("silero_vad.onnx"));
            candidates.push(parent.join("models").join("silero_vad.onnx"));
            candidates.push(parent.join("silero_vad.onnx"));
        }
    }
    #[cfg(target_os = "windows")]
    if let Ok(local) = std::env::var("LOCALAPPDATA") {
        let base = PathBuf::from(local);
        candidates.push(base.join("LiveSub").join("runtime").join("silero_vad.onnx"));
        candidates.push(base.join("LiveSub").join("models").join("silero_vad.onnx"));
        candidates.push(base.join("LocalVoicePC").join("runtime").join("silero_vad.onnx"));
        candidates.push(base.join("LocalVoicePC").join("models").join("silero_vad.onnx"));
    }
    candidates.into_iter().find(|p| p.exists())
}

pub struct SileroVadSegmenter {
    ort: OrtRuntime,
    session: OrtSession,
    state: Vec<f32>,
    context: [f32; CONTEXT_SAMPLES],
    pending: Vec<f32>,
    pre_roll: VecDeque<f32>,
    current: Vec<f32>,
    in_speech: bool,
    silence_ms: u32,
    start_threshold: f32,
    end_threshold: f32,
    min_speech_ms: u32,
    min_silence_ms: u32,
    max_segment_ms: u32,
    pre_roll_samples: usize,
    split_overlap_samples: usize,
}

impl SileroVadSegmenter {
    pub fn load(ort_dll: &Path, model_path: &Path, max_segment_ms: u32) -> Result<Self, String> {
        let ort = OrtRuntime::new(ort_dll)?;
        let session = ort.load_session(model_path, 1)?;
        let pre_roll_samples = (160 * SAMPLE_RATE) / 1000;
        let split_overlap_samples = (80 * SAMPLE_RATE) / 1000;
        Ok(Self {
            ort,
            session,
            state: vec![0.0f32; STATE_LEN],
            context: [0.0f32; CONTEXT_SAMPLES],
            pending: Vec::with_capacity(CHUNK_SAMPLES * 4),
            pre_roll: VecDeque::with_capacity(pre_roll_samples),
            current: Vec::with_capacity(SAMPLE_RATE * 4),
            in_speech: false,
            silence_ms: 0,
            start_threshold: 0.42,
            end_threshold: 0.28,
            min_speech_ms: 250,
            min_silence_ms: 260,
            max_segment_ms: max_segment_ms.max(1_000),
            pre_roll_samples,
            split_overlap_samples,
        })
    }

    pub fn set_max_segment_ms(&mut self, ms: u32) {
        self.max_segment_ms = ms.max(1_000);
    }

    pub fn push_samples(&mut self, samples: &[f32]) -> Vec<SpeechSegment> {
        self.pending.extend_from_slice(samples);
        let mut out = Vec::new();
        let mut chunk = [0.0f32; CHUNK_SAMPLES];
        let mut input_576 = [0.0f32; CONTEXT_SAMPLES + CHUNK_SAMPLES];

        while self.pending.len() >= CHUNK_SAMPLES {
            chunk.copy_from_slice(&self.pending[..CHUNK_SAMPLES]);
            self.pending.drain(..CHUNK_SAMPLES);

            input_576[..CONTEXT_SAMPLES].copy_from_slice(&self.context);
            input_576[CONTEXT_SAMPLES..].copy_from_slice(&chunk);
            self.context
                .copy_from_slice(&input_576[CHUNK_SAMPLES..CONTEXT_SAMPLES + CHUNK_SAMPLES]);

            let prob = match self
                .ort
                .run_silero_v5(&self.session, &input_576, &self.state, SAMPLE_RATE as i64)
            {
                Ok((p, next_state)) => {
                    self.state = next_state;
                    p
                }
                Err(_) => {
                    // Fallback to simple RMS check if a single step fails.
                    let rms = (chunk.iter().map(|s| s * s).sum::<f32>() / CHUNK_SAMPLES as f32).sqrt();
                    if rms >= 0.008 { 0.7 } else { 0.0 }
                }
            };

            if !self.in_speech {
                if prob >= self.start_threshold {
                    self.in_speech = true;
                    self.silence_ms = 0;
                    self.current.clear();
                    self.current.extend(self.pre_roll.iter().copied());
                    self.current.extend_from_slice(&chunk);
                    self.pre_roll.clear();
                } else {
                    for &s in &chunk {
                        if self.pre_roll.len() >= self.pre_roll_samples {
                            self.pre_roll.pop_front();
                        }
                        self.pre_roll.push_back(s);
                    }
                }
                continue;
            }

            self.current.extend_from_slice(&chunk);
            let cur_ms = (self.current.len() as u64 * 1000) / SAMPLE_RATE as u64;

            if prob >= self.end_threshold {
                self.silence_ms = 0;
            } else {
                self.silence_ms += CHUNK_MS;
            }

            if cur_ms >= self.max_segment_ms as u64 {
                let ov = self.split_overlap_samples.min(self.current.len());
                let tail = self.current[self.current.len() - ov..].to_vec();
                out.push(SpeechSegment {
                    samples: std::mem::take(&mut self.current),
                    is_final: true,
                    duration_ms: cur_ms,
                });
                self.current.extend_from_slice(&tail);
                self.silence_ms = 0;
                continue;
            }

            if self.silence_ms >= self.min_silence_ms {
                self.in_speech = false;
                self.silence_ms = 0;
                if cur_ms >= (self.min_speech_ms + self.min_silence_ms / 2) as u64 {
                    out.push(SpeechSegment {
                        samples: std::mem::take(&mut self.current),
                        is_final: true,
                        duration_ms: cur_ms,
                    });
                } else {
                    self.current.clear();
                }
            }
        }

        out
    }

    pub fn flush(&mut self) -> Option<SpeechSegment> {
        if !self.in_speech {
            self.current.clear();
            return None;
        }
        let dur = (self.current.len() as u64 * 1000) / SAMPLE_RATE as u64;
        self.in_speech = false;
        self.silence_ms = 0;
        if dur >= self.min_speech_ms as u64 {
            Some(SpeechSegment {
                samples: std::mem::take(&mut self.current),
                is_final: true,
                duration_ms: dur,
            })
        } else {
            self.current.clear();
            None
        }
    }
}

impl Drop for SileroVadSegmenter {
    fn drop(&mut self) {
        self.ort.release_session(&mut self.session);
    }
}

/// Speech segment with exact source timeline bounds (in milliseconds).
#[derive(Debug, Clone)]
pub struct TimedSpeechSegment {
    pub start_ms: u64,
    pub end_ms: u64,
    pub samples: Vec<f32>,
}

/// Offline full-track Silero VAD v5 segmentation preserving exact millisecond timestamps.
/// Designed for episode/movie ASR: waits for natural pauses (`min_silence_ms` ~420ms) and
/// splits overly long monologues at the lowest speech-probability point in the last second.
pub fn segment_pcm_with_timestamps(
    ort_dll: &Path,
    model_path: &Path,
    pcm_16k: &[f32],
    max_segment_ms: u32,
    min_silence_ms: u32,
) -> Result<Vec<TimedSpeechSegment>, String> {
    let ort = OrtRuntime::new(ort_dll)?;
    let mut session = ort.load_session(model_path, 1)?;
    let mut state = vec![0.0f32; STATE_LEN];
    let mut context = [0.0f32; CONTEXT_SAMPLES];
    let mut input_576 = [0.0f32; CONTEXT_SAMPLES + CHUNK_SAMPLES];

    let start_threshold = 0.42f32;
    let end_threshold = 0.28f32;
    let pre_roll_chunks = 5usize; // 160ms
    let min_speech_ms = 280u64;
    let max_seg_samples = (max_segment_ms.max(2_000) as usize * SAMPLE_RATE) / 1000;
    let min_silence_chunks = ((min_silence_ms.max(160) + CHUNK_MS - 1) / CHUNK_MS) as usize;

    let mut out = Vec::new();
    let mut in_speech = false;
    let mut seg_start_sample = 0usize;
    let mut speech_onset_sample = 0usize;
    let mut last_voice_end_sample = 0usize;
    let mut silence_chunks = 0usize;
    let mut chunk_probs: Vec<(usize, f32)> = Vec::new();
    let display_lead_samples = SAMPLE_RATE / 20; // 50ms visual lead before true voice onset

    let total_chunks = pcm_16k.len() / CHUNK_SAMPLES;
    let res = (|| -> Result<(), String> {
        for ci in 0..total_chunks {
            let offset = ci * CHUNK_SAMPLES;
            let chunk = &pcm_16k[offset..offset + CHUNK_SAMPLES];
            input_576[..CONTEXT_SAMPLES].copy_from_slice(&context);
            input_576[CONTEXT_SAMPLES..].copy_from_slice(chunk);
            context.copy_from_slice(&input_576[CHUNK_SAMPLES..CONTEXT_SAMPLES + CHUNK_SAMPLES]);

            let prob = match ort.run_silero_v5(&session, &input_576, &state, SAMPLE_RATE as i64) {
                Ok((p, next_state)) => {
                    state = next_state;
                    p
                }
                Err(_) => {
                    let rms =
                        (chunk.iter().map(|s| s * s).sum::<f32>() / CHUNK_SAMPLES as f32).sqrt();
                    if rms >= 0.008 { 0.7 } else { 0.0 }
                }
            };

            let chunk_end = offset + CHUNK_SAMPLES;
            if !in_speech {
                if prob >= start_threshold {
                    in_speech = true;
                    speech_onset_sample = offset;
                    seg_start_sample = offset.saturating_sub(pre_roll_chunks * CHUNK_SAMPLES);
                    last_voice_end_sample = chunk_end;
                    silence_chunks = 0;
                    chunk_probs.clear();
                    chunk_probs.push((offset, prob));
                }
                continue;
            }

            chunk_probs.push((offset, prob));
            if prob >= end_threshold {
                last_voice_end_sample = chunk_end;
                silence_chunks = 0;
            } else {
                silence_chunks += 1;
            }

            let cur_len = chunk_end.saturating_sub(seg_start_sample);
            if cur_len >= max_seg_samples {
                // Find lowest speech-probability point within the final ~1.2s for a clean cut.
                let search_from = chunk_end.saturating_sub(SAMPLE_RATE * 6 / 5);
                let mut best_cut = chunk_end;
                let mut best_prob = f32::MAX;
                for &(pos, p) in &chunk_probs {
                    if pos >= search_from && pos > seg_start_sample + SAMPLE_RATE {
                        if p < best_prob {
                            best_prob = p;
                            best_cut = pos + CHUNK_SAMPLES;
                        }
                    }
                }
                let cut_end = best_cut.min(pcm_16k.len());
                let dur_ms = ((cut_end.saturating_sub(seg_start_sample)) as u64 * 1000)
                    / SAMPLE_RATE as u64;
                if dur_ms >= min_speech_ms {
                    let display_start = speech_onset_sample
                        .saturating_sub(display_lead_samples)
                        .min(cut_end);
                    out.push(TimedSpeechSegment {
                        start_ms: (display_start as u64 * 1000) / SAMPLE_RATE as u64,
                        end_ms: (cut_end as u64 * 1000) / SAMPLE_RATE as u64,
                        samples: pcm_16k[seg_start_sample..cut_end].to_vec(),
                    });
                }
                // Advance strictly to cut_end so forced splits never overlap or duplicate words.
                seg_start_sample = cut_end;
                speech_onset_sample = cut_end;
                last_voice_end_sample = cut_end;
                silence_chunks = 0;
                chunk_probs.retain(|&(pos, _)| pos >= seg_start_sample);
                continue;
            }

            if silence_chunks >= min_silence_chunks {
                let end_sample = (last_voice_end_sample + 2 * CHUNK_SAMPLES).min(pcm_16k.len());
                let dur_ms = ((end_sample.saturating_sub(seg_start_sample)) as u64 * 1000)
                    / SAMPLE_RATE as u64;
                if dur_ms >= min_speech_ms {
                    let display_start = speech_onset_sample
                        .saturating_sub(display_lead_samples)
                        .min(end_sample);
                    out.push(TimedSpeechSegment {
                        start_ms: (display_start as u64 * 1000) / SAMPLE_RATE as u64,
                        end_ms: (end_sample as u64 * 1000) / SAMPLE_RATE as u64,
                        samples: pcm_16k[seg_start_sample..end_sample].to_vec(),
                    });
                }
                in_speech = false;
                silence_chunks = 0;
                chunk_probs.clear();
            }
        }

        if in_speech {
            let end_sample = (last_voice_end_sample + 2 * CHUNK_SAMPLES).min(pcm_16k.len());
            let dur_ms = ((end_sample.saturating_sub(seg_start_sample)) as u64 * 1000)
                / SAMPLE_RATE as u64;
            if dur_ms >= min_speech_ms {
                let display_start = speech_onset_sample
                    .saturating_sub(display_lead_samples)
                    .min(end_sample);
                out.push(TimedSpeechSegment {
                    start_ms: (display_start as u64 * 1000) / SAMPLE_RATE as u64,
                    end_ms: (end_sample as u64 * 1000) / SAMPLE_RATE as u64,
                    samples: pcm_16k[seg_start_sample..end_sample].to_vec(),
                });
            }
        }
        Ok(())
    })();

    ort.release_session(&mut session);
    res?;
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::qwen3_engine::discover_ort_dll;

    #[test]
    fn silero_vad_runs_on_silence_without_trigger() {
        let (Some(ort), Some(model)) = (discover_ort_dll(None), discover_silero_vad_onnx()) else {
            return;
        };
        let mut vad =
            SileroVadSegmenter::load(&ort, &model, 2_200).expect("Silero VAD load failed");
        let silence = vec![0.0f32; SAMPLE_RATE * 2];
        let segs = vad.push_samples(&silence);
        assert!(segs.is_empty(), "expected no speech on silence");
    }
}
