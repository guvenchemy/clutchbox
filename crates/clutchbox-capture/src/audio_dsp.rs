pub const TARGET_SAMPLE_RATE: u32 = 48_000;
pub const TARGET_CHANNELS: u16 = 2;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SampleFormat {
    Float32,
    Int16,
    Int32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PcmInputFormat {
    pub sample_rate: u32,
    pub channels: u16,
    pub sample_format: SampleFormat,
}

/// Converts arbitrary WASAPI PCM input (mono/stereo/surround, f32/i16/i32, any sample rate)
/// into 48 kHz interleaved stereo i16 PCM ready for Windows Media Foundation AAC encoding.
pub fn convert_to_48k_stereo_i16(
    raw: &[u8],
    fmt: PcmInputFormat,
    num_frames: usize,
    is_silent: bool,
) -> Vec<i16> {
    if num_frames == 0 || fmt.channels == 0 || fmt.sample_rate == 0 {
        return Vec::new();
    }

    let out_frames = if fmt.sample_rate == TARGET_SAMPLE_RATE {
        num_frames
    } else {
        ((num_frames as u64 * u64::from(TARGET_SAMPLE_RATE)) / u64::from(fmt.sample_rate)).max(1)
            as usize
    };

    if is_silent {
        return vec![0i16; out_frames * usize::from(TARGET_CHANNELS)];
    }

    let ch = usize::from(fmt.channels);
    let bytes_per_sample = match fmt.sample_format {
        SampleFormat::Int16 => 2usize,
        SampleFormat::Float32 | SampleFormat::Int32 => 4usize,
    };
    let expected_bytes = num_frames.saturating_mul(ch).saturating_mul(bytes_per_sample);
    if raw.len() < expected_bytes {
        return vec![0i16; out_frames * usize::from(TARGET_CHANNELS)];
    }

    // Step 1: Decode and fold channels into stereo f32 frames [L, R].
    let mut stereo_in = Vec::with_capacity(num_frames * 2);
    for frame in 0..num_frames {
        let base = frame * ch * bytes_per_sample;
        let read_ch = |c: usize| -> f32 {
            let off = base + c * bytes_per_sample;
            match fmt.sample_format {
                SampleFormat::Float32 => {
                    f32::from_le_bytes([raw[off], raw[off + 1], raw[off + 2], raw[off + 3]])
                }
                SampleFormat::Int16 => {
                    f32::from(i16::from_le_bytes([raw[off], raw[off + 1]])) / 32768.0
                }
                SampleFormat::Int32 => {
                    (i32::from_le_bytes([raw[off], raw[off + 1], raw[off + 2], raw[off + 3]])
                        as f32)
                        / 2_147_483_648.0
                }
            }
        };

        let (l, r) = match ch {
            1 => {
                let m = read_ch(0);
                (m, m)
            }
            2 => (read_ch(0), read_ch(1)),
            _ => {
                // Standard surround downmix: FL/FR + 0.707 * Center (channel 2).
                let c = read_ch(2) * 0.707_106_77;
                ((read_ch(0) + c).clamp(-1.0, 1.0), (read_ch(1) + c).clamp(-1.0, 1.0))
            }
        };
        stereo_in.push(l);
        stereo_in.push(r);
    }

    // Step 2: Resample to 48 kHz (fast path when already 48 kHz) and quantize to i16.
    let mut out = Vec::with_capacity(out_frames * 2);
    if fmt.sample_rate == TARGET_SAMPLE_RATE {
        for s in stereo_in {
            out.push(f32_to_i16(s));
        }
    } else {
        let ratio = f64::from(fmt.sample_rate) / f64::from(TARGET_SAMPLE_RATE);
        for i in 0..out_frames {
            let src_pos = (i as f64) * ratio;
            let idx0 = (src_pos.floor() as usize).min(num_frames - 1);
            let idx1 = (idx0 + 1).min(num_frames - 1);
            let frac = (src_pos - idx0 as f64) as f32;

            let l = stereo_in[idx0 * 2] * (1.0 - frac) + stereo_in[idx1 * 2] * frac;
            let r = stereo_in[idx0 * 2 + 1] * (1.0 - frac) + stereo_in[idx1 * 2 + 1] * frac;
            out.push(f32_to_i16(l));
            out.push(f32_to_i16(r));
        }
    }

    out
}

fn f32_to_i16(v: f32) -> i16 {
    (v.clamp(-1.0, 1.0) * 32767.0).round() as i16
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn converts_mono_44100_float_mic_to_48k_stereo_i16() {
        let frames = 441; // 10ms at 44.1 kHz
        let mut raw = Vec::with_capacity(frames * 4);
        for _ in 0..frames {
            raw.extend_from_slice(&0.5f32.to_le_bytes());
        }
        let fmt = PcmInputFormat {
            sample_rate: 44_100,
            channels: 1,
            sample_format: SampleFormat::Float32,
        };
        let out = convert_to_48k_stereo_i16(&raw, fmt, frames, false);
        // 10ms at 48 kHz = 480 frames * 2 channels = 960 i16 samples
        assert_eq!(out.len(), 960);
        assert!((out[0] - 16384).abs() <= 2);
        assert_eq!(out[0], out[1]); // mono duplicated to L/R
    }

    #[test]
    fn handles_silent_flag_and_surround_downmix() {
        let fmt = PcmInputFormat {
            sample_rate: 48_000,
            channels: 6,
            sample_format: SampleFormat::Float32,
        };
        let silent = convert_to_48k_stereo_i16(&[], fmt, 480, true);
        assert_eq!(silent.len(), 960);
        assert!(silent.iter().all(|&s| s == 0));

        let mut frame = Vec::new();
        for ch_val in [0.25f32, -0.25, 0.5, 0.0, 0.0, 0.0] {
            frame.extend_from_slice(&ch_val.to_le_bytes());
        }
        let down = convert_to_48k_stereo_i16(&frame, fmt, 1, false);
        assert_eq!(down.len(), 2);
        assert!(down[0] > down[1]);
    }
}
