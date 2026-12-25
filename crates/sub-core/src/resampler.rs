/// Mix interleaved multi-channel PCM (`f32`) to mono and resample to `dst_rate`
/// using linear interpolation. Fast path skips interpolation when `src_rate == dst_rate`.
pub fn mix_to_mono_and_resample(
    interleaved: &[f32],
    channels: usize,
    src_rate: u32,
    dst_rate: u32,
) -> Vec<f32> {
    if interleaved.is_empty() || channels == 0 || src_rate == 0 || dst_rate == 0 {
        return Vec::new();
    }

    let frames = interleaved.len() / channels;
    if frames == 0 {
        return Vec::new();
    }

    let mut mono = Vec::with_capacity(frames);
    if channels == 1 {
        mono.extend_from_slice(&interleaved[..frames]);
    } else {
        let inv_ch = 1.0f32 / channels as f32;
        for f in 0..frames {
            let base = f * channels;
            let mut sum = 0.0f32;
            for c in 0..channels {
                sum += interleaved[base + c];
            }
            mono.push(sum * inv_ch);
        }
    }

    if src_rate == dst_rate {
        return mono;
    }

    let ratio = src_rate as f64 / dst_rate as f64;
    let out_len = ((frames as f64) / ratio).floor() as usize;
    if out_len == 0 {
        return Vec::new();
    }

    let mut out = Vec::with_capacity(out_len);
    let last_idx = frames - 1;
    for i in 0..out_len {
        let src_pos = i as f64 * ratio;
        let idx = src_pos.floor() as usize;
        if idx >= last_idx {
            out.push(mono[last_idx]);
        } else {
            let frac = (src_pos - idx as f64) as f32;
            let a = mono[idx];
            let b = mono[idx + 1];
            out.push(a + (b - a) * frac);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::f32::consts::TAU;

    #[test]
    fn resample_48k_stereo_sine_to_16k_mono() {
        let src_rate = 48_000u32;
        let dst_rate = 16_000u32;
        let frames = 4800usize; // 100ms
        let mut interleaved = Vec::with_capacity(frames * 2);
        for i in 0..frames {
            let s = (TAU * 440.0 * (i as f32) / (src_rate as f32)).sin() * 0.8;
            interleaved.push(s);
            interleaved.push(s);
        }

        let out = mix_to_mono_and_resample(&interleaved, 2, src_rate, dst_rate);
        let expected = 1600usize;
        assert!(
            out.len().abs_diff(expected) <= 1,
            "expected ~{} samples, got {}",
            expected,
            out.len()
        );
        let peak = out.iter().fold(0.0f32, |m, &v| m.max(v.abs()));
        assert!(peak > 0.75 && peak <= 0.81, "unexpected peak amplitude: {}", peak);
    }

    #[test]
    fn passthrough_same_rate_mono() {
        let input = vec![0.1, -0.2, 0.3, 0.0];
        let out = mix_to_mono_and_resample(&input, 1, 16_000, 16_000);
        assert_eq!(out, input);
    }
}
