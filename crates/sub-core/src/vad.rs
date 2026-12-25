use std::collections::VecDeque;

const SAMPLE_RATE: u32 = 16_000;
const FRAME_SAMPLES: usize = 320; // 20ms at 16kHz
const FRAME_MS: u32 = 20;

#[derive(Debug, Clone)]
pub struct VadConfig {
    pub speech_threshold: f32,
    pub min_speech_ms: u32,
    pub min_silence_ms: u32,
    pub max_segment_ms: u32,
    pub draft_interval_ms: u32,
    pub pre_roll_ms: u32,
    pub split_overlap_ms: u32,
}

impl Default for VadConfig {
    fn default() -> Self {
        Self {
            speech_threshold: 0.0025,
            min_speech_ms: 250,
            min_silence_ms: 260,
            max_segment_ms: 2_200,
            draft_interval_ms: 0,
            pre_roll_ms: 160,
            split_overlap_ms: 80,
        }
    }
}

#[derive(Debug, Clone)]
pub struct SpeechSegment {
    pub samples: Vec<f32>,
    pub is_final: bool,
    pub duration_ms: u64,
}

pub struct EnergyVad {
    cfg: VadConfig,
    pending: Vec<f32>,
    pre_roll: VecDeque<f32>,
    current: Vec<f32>,
    in_speech: bool,
    silence_ms: u32,
    since_draft_ms: u32,
    noise_floor: f32,
    speech_rms_ema: f32,
    pre_roll_max_samples: usize,
    split_overlap_samples: usize,
}

impl EnergyVad {
    pub fn new(cfg: VadConfig) -> Self {
        let pre_roll_max_samples = ((cfg.pre_roll_ms as usize) * SAMPLE_RATE as usize) / 1000;
        let split_overlap_samples =
            ((cfg.split_overlap_ms as usize) * SAMPLE_RATE as usize) / 1000;
        Self {
            cfg,
            pending: Vec::with_capacity(FRAME_SAMPLES * 4),
            pre_roll: VecDeque::with_capacity(pre_roll_max_samples.max(FRAME_SAMPLES)),
            current: Vec::with_capacity(SAMPLE_RATE as usize * 4),
            in_speech: false,
            silence_ms: 0,
            since_draft_ms: 0,
            noise_floor: 0.0005,
            speech_rms_ema: 0.01,
            pre_roll_max_samples,
            split_overlap_samples,
        }
    }

    pub fn set_max_segment_ms(&mut self, ms: u32) {
        self.cfg.max_segment_ms = ms.max(1_000);
    }

    pub fn push_samples(&mut self, samples: &[f32]) -> Vec<SpeechSegment> {
        self.pending.extend_from_slice(samples);
        let mut out = Vec::new();

        while self.pending.len() >= FRAME_SAMPLES {
            let frame: Vec<f32> = self.pending.drain(..FRAME_SAMPLES).collect();
            self.process_frame(&frame, &mut out);
        }

        out
    }

    pub fn flush(&mut self) -> Option<SpeechSegment> {
        if !self.in_speech {
            self.current.clear();
            return None;
        }
        let duration_ms = samples_to_ms(self.current.len());
        self.in_speech = false;
        self.silence_ms = 0;
        self.since_draft_ms = 0;
        if duration_ms >= self.cfg.min_speech_ms as u64 {
            let seg = SpeechSegment {
                samples: std::mem::take(&mut self.current),
                is_final: true,
                duration_ms,
            };
            Some(seg)
        } else {
            self.current.clear();
            None
        }
    }

    pub fn reset(&mut self) {
        self.pending.clear();
        self.pre_roll.clear();
        self.current.clear();
        self.in_speech = false;
        self.silence_ms = 0;
        self.since_draft_ms = 0;
        self.noise_floor = 0.0005;
        self.speech_rms_ema = 0.01;
    }

    fn process_frame(&mut self, frame: &[f32], out: &mut Vec<SpeechSegment>) {
        let rms = compute_rms(frame);
        let dynamic_threshold = self.cfg.speech_threshold.max(self.noise_floor * 2.5);
        let is_voice = rms >= dynamic_threshold;

        if !self.in_speech {
            if is_voice {
                self.in_speech = true;
                self.silence_ms = 0;
                self.since_draft_ms = 0;
                self.speech_rms_ema = rms;
                self.current.clear();
                self.current.extend(self.pre_roll.iter().copied());
                self.current.extend_from_slice(frame);
                self.pre_roll.clear();
            } else {
                // Slow adaptive noise floor tracking while silent.
                self.noise_floor = self.noise_floor * 0.98 + rms.min(0.0035) * 0.02;
                self.push_pre_roll(frame);
            }
            return;
        }

        // Currently in speech.
        self.current.extend_from_slice(frame);
        let cur_ms = samples_to_ms(self.current.len());

        // Relative energy drop detection helps cut cleanly even with background music/BGM.
        let is_dip = cur_ms >= 1_000 && rms < self.speech_rms_ema * 0.28;
        if is_voice && !is_dip {
            self.silence_ms = 0;
            self.speech_rms_ema = self.speech_rms_ema * 0.9 + rms * 0.1;
        } else {
            self.silence_ms += FRAME_MS;
        }

        self.since_draft_ms += FRAME_MS;

        // Hard max-segment split with short overlap (80ms) to avoid repeating trailing words.
        if cur_ms >= self.cfg.max_segment_ms as u64 {
            let overlap_len = self.split_overlap_samples.min(self.current.len());
            let overlap: Vec<f32> = self.current[self.current.len() - overlap_len..].to_vec();
            let seg = SpeechSegment {
                samples: std::mem::take(&mut self.current),
                is_final: true,
                duration_ms: cur_ms,
            };
            out.push(seg);
            self.current.extend_from_slice(&overlap);
            self.silence_ms = 0;
            self.since_draft_ms = 0;
            return;
        }

        // End of utterance on sustained silence.
        if self.silence_ms >= self.cfg.min_silence_ms {
            self.in_speech = false;
            self.silence_ms = 0;
            self.since_draft_ms = 0;
            if cur_ms >= (self.cfg.min_speech_ms + self.cfg.min_silence_ms / 2) as u64 {
                out.push(SpeechSegment {
                    samples: std::mem::take(&mut self.current),
                    is_final: true,
                    duration_ms: cur_ms,
                });
            } else {
                self.current.clear();
            }
            return;
        }

        // Emit periodic draft snapshot for low-latency live preview when enabled.
        if self.cfg.draft_interval_ms > 0
            && self.since_draft_ms >= self.cfg.draft_interval_ms
            && cur_ms >= self.cfg.min_speech_ms as u64
            && is_voice
        {
            self.since_draft_ms = 0;
            out.push(SpeechSegment {
                samples: self.current.clone(),
                is_final: false,
                duration_ms: cur_ms,
            });
        }
    }

    fn push_pre_roll(&mut self, frame: &[f32]) {
        if self.pre_roll_max_samples == 0 {
            return;
        }
        for &s in frame {
            if self.pre_roll.len() >= self.pre_roll_max_samples {
                self.pre_roll.pop_front();
            }
            self.pre_roll.push_back(s);
        }
    }
}

fn compute_rms(samples: &[f32]) -> f32 {
    if samples.is_empty() {
        return 0.0;
    }
    let sum_sq: f32 = samples.iter().map(|&s| s * s).sum();
    (sum_sq / samples.len() as f32).sqrt()
}

fn samples_to_ms(samples: usize) -> u64 {
    (samples as u64 * 1000) / SAMPLE_RATE as u64
}

#[cfg(test)]
mod tests {
    use super::*;

    fn silence(ms: u32) -> Vec<f32> {
        vec![0.0f32; (ms as usize * SAMPLE_RATE as usize) / 1000]
    }

    fn speech(ms: u32, amp: f32) -> Vec<f32> {
        let n = (ms as usize * SAMPLE_RATE as usize) / 1000;
        (0..n)
            .map(|i| (i as f32 * 0.12).sin() * amp)
            .collect()
    }

    #[test]
    fn silence_emits_nothing() {
        let mut vad = EnergyVad::new(VadConfig::default());
        assert!(vad.push_samples(&silence(2000)).is_empty());
        assert!(vad.flush().is_none());
    }

    #[test]
    fn speech_then_pause_emits_draft_and_final() {
        let cfg = VadConfig {
            draft_interval_ms: 1_000,
            ..Default::default()
        };
        let mut vad = EnergyVad::new(cfg);
        let mut segs = Vec::new();
        segs.extend(vad.push_samples(&silence(300)));
        segs.extend(vad.push_samples(&speech(1500, 0.15)));
        segs.extend(vad.push_samples(&silence(700)));

        assert!(segs.iter().any(|s| !s.is_final), "expected at least one draft segment");
        assert!(segs.iter().any(|s| s.is_final), "expected a final segment");
    }

    #[test]
    fn low_volume_speech_triggers_final() {
        let mut vad = EnergyVad::new(VadConfig::default());
        let mut segs = Vec::new();
        segs.extend(vad.push_samples(&silence(300)));
        segs.extend(vad.push_samples(&speech(900, 0.008)));
        segs.extend(vad.push_samples(&silence(600)));

        assert!(segs.iter().any(|s| s.is_final), "expected low-volume speech to trigger final");
    }

    #[test]
    fn continuous_speech_splits_at_max_segment() {
        let cfg = VadConfig {
            max_segment_ms: 2000,
            ..Default::default()
        };
        let mut vad = EnergyVad::new(cfg);
        let segs = vad.push_samples(&speech(4500, 0.15));
        let finals = segs.iter().filter(|s| s.is_final).count();
        assert!(finals >= 2, "expected >=2 forced final splits, got {}", finals);
    }
}
