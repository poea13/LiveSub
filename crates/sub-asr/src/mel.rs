//! Pure-Rust 128-bin Slaney Mel spectrogram extractor matching Qwen3-ASR frontend
//! (`_FastWhisperMel` in `localvoice_pc/qwen3_17b_vulkan.py`).

use rustfft::num_complex::Complex;
use rustfft::{Fft, FftPlanner};
use std::f32::consts::TAU;
use std::sync::Arc;

pub const N_MELS: usize = 128;
pub const SAMPLE_RATE: usize = 16_000;
pub const N_FFT: usize = 400;
pub const HOP_LENGTH: usize = 160;
pub const N_FREQS: usize = N_FFT / 2 + 1;

pub struct WhisperMel {
    window: Vec<f32>,
    /// Row-major `[N_MELS * N_FREQS]`, representing `filters.T` for fast dot product.
    filters_t: Vec<f32>,
    fft: Arc<dyn Fft<f32>>,
}

impl Default for WhisperMel {
    fn default() -> Self {
        Self::new()
    }
}

impl WhisperMel {
    pub fn new() -> Self {
        let window: Vec<f32> = (0..N_FFT)
            .map(|i| 0.5 - 0.5 * (TAU * i as f32 / N_FFT as f32).cos())
            .collect();
        let filters_t = build_slaney_filters_t(SAMPLE_RATE, N_FFT, N_MELS, 0.0, 8000.0);
        let mut planner = FftPlanner::<f32>::new();
        let fft = planner.plan_fft_forward(N_FFT);
        Self {
            window,
            filters_t,
            fft,
        }
    }

    /// Compute log-Mel spectrogram returning `(n_frames, data)` with row-major layout `[N_MELS, n_frames]`.
    pub fn extract(&self, audio: &[f32]) -> (usize, Vec<f32>) {
        let n_out = audio.len() / HOP_LENGTH;
        if n_out == 0 {
            return (0, Vec::new());
        }

        let pad_len = N_FFT / 2; // 200
        let padded = reflect_pad(audio, pad_len);
        let num_frames = 1 + (padded.len() - N_FFT) / HOP_LENGTH;
        let frames_to_keep = n_out.min(num_frames);

        // Compute power spectra `[num_frames, N_FREQS]`
        let mut fft_buf = vec![Complex::new(0.0f32, 0.0f32); N_FFT];
        let mut mel = vec![0.0f32; N_MELS * n_out];
        let mut global_max = f32::NEG_INFINITY;

        for t in 0..frames_to_keep {
            let offset = t * HOP_LENGTH;
            for k in 0..N_FFT {
                fft_buf[k] = Complex::new(padded[offset + k] * self.window[k], 0.0);
            }
            self.fft.process(&mut fft_buf);

            let mut mag = [0.0f32; N_FREQS];
            for f in 0..N_FREQS {
                let c = fft_buf[f];
                mag[f] = c.re * c.re + c.im * c.im;
            }

            for m in 0..N_MELS {
                let row = &self.filters_t[m * N_FREQS..(m + 1) * N_FREQS];
                let mut acc = 0.0f32;
                for f in 0..N_FREQS {
                    acc += row[f] * mag[f];
                }
                let lv = acc.max(1e-10).log10();
                if lv > global_max {
                    global_max = lv;
                }
                mel[m * n_out + t] = lv;
            }
        }

        if !global_max.is_finite() {
            global_max = -10.0;
        }
        let clamp_min = global_max - 8.0;
        for m in 0..N_MELS {
            for t in 0..frames_to_keep {
                let idx = m * n_out + t;
                let v = mel[idx].max(clamp_min);
                mel[idx] = (v + 4.0) * 0.25;
            }
            for t in frames_to_keep..n_out {
                mel[m * n_out + t] = (clamp_min + 4.0) * 0.25;
            }
        }

        (n_out, mel)
    }
}

/// Exact match of Python `_feat_output_lengths(input_lengths)` using Euclidean floor division.
pub fn feat_output_lengths(input_lengths: usize) -> usize {
    let rem = (input_lengths % 100) as isize;
    let feat = (rem - 1).div_euclid(2) + 1;
    let out_rem = ((feat - 1).div_euclid(2) + 1 - 1).div_euclid(2) + 1;
    (out_rem + (input_lengths / 100) as isize * 13).max(0) as usize
}

fn reflect_pad(input: &[f32], pad_len: usize) -> Vec<f32> {
    // Ensure source has at least `pad_len + 1` samples so reflection indices stay in bounds.
    let owned_padded;
    let src = if input.len() <= pad_len {
        let mut tmp = vec![0.0f32; pad_len + 1];
        tmp[..input.len()].copy_from_slice(input);
        owned_padded = tmp;
        &owned_padded[..]
    } else {
        input
    };

    let n = src.len();
    let mut out = Vec::with_capacity(n + pad_len * 2);
    for i in (1..=pad_len).rev() {
        out.push(src[i]);
    }
    out.extend_from_slice(src);
    for i in 1..=pad_len {
        out.push(src[n - 1 - i]);
    }
    out
}

fn hz_to_mel(freq: f64) -> f64 {
    let f_sp = 200.0 / 3.0;
    let min_log_hz = 1000.0;
    let logstep = 6.4f64.ln() / 27.0;
    let min_log_mel = min_log_hz / f_sp;
    if freq >= min_log_hz {
        min_log_mel + (freq / min_log_hz).ln() / logstep
    } else {
        freq / f_sp
    }
}

fn mel_to_hz(mel: f64) -> f64 {
    let f_sp = 200.0 / 3.0;
    let min_log_hz = 1000.0;
    let logstep = 6.4f64.ln() / 27.0;
    let min_log_mel = min_log_hz / f_sp;
    if mel >= min_log_mel {
        min_log_hz * (logstep * (mel - min_log_mel)).exp()
    } else {
        f_sp * mel
    }
}

fn linspace(start: f64, end: f64, count: usize) -> Vec<f64> {
    if count <= 1 {
        return vec![start; count];
    }
    let step = (end - start) / (count - 1) as f64;
    (0..count).map(|i| start + step * i as f64).collect()
}

fn build_slaney_filters_t(
    sr: usize,
    n_fft: usize,
    n_mels: usize,
    f_min: f64,
    f_max: f64,
) -> Vec<f32> {
    let n_freqs = n_fft / 2 + 1;
    let all_freqs = linspace(0.0, sr as f64 / 2.0, n_freqs);
    let m_pts = linspace(hz_to_mel(f_min), hz_to_mel(f_max), n_mels + 2);
    let f_pts: Vec<f64> = m_pts.into_iter().map(mel_to_hz).collect();
    let f_diff: Vec<f64> = f_pts.windows(2).map(|w| w[1] - w[0]).collect();

    let mut filters_t = vec![0.0f32; n_mels * n_freqs];
    for m in 0..n_mels {
        let enorm = 2.0 / (f_pts[m + 2] - f_pts[m]);
        for f in 0..n_freqs {
            let freq = all_freqs[f];
            let down = (freq - f_pts[m]) / f_diff[m];
            let up = (f_pts[m + 2] - freq) / f_diff[m + 1];
            let val = 0.0f64.max(down.min(up)) * enorm;
            filters_t[m * n_freqs + f] = val as f32;
        }
    }
    filters_t
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn feat_output_lengths_matches_python() {
        assert_eq!(feat_output_lengths(100), 13);
        assert_eq!(feat_output_lengths(200), 26);
        assert_eq!(feat_output_lengths(150), 20);
        assert_eq!(feat_output_lengths(50), 7);
    }

    #[test]
    fn mel_shape_and_finite_values() {
        let mel = WhisperMel::new();
        let audio: Vec<f32> = (0..16_000)
            .map(|i| (TAU * 440.0 * i as f32 / 16_000.0).sin() * 0.25)
            .collect();
        let (n_frames, data) = mel.extract(&audio);
        assert_eq!(n_frames, 100);
        assert_eq!(data.len(), N_MELS * n_frames);
        assert!(data.iter().all(|v| v.is_finite()));
    }
}
