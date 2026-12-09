use crate::audio::{TRACK_COMMS, TRACK_MIC};
use clutchbox_core::config::{HypeDetectorConfig, HypeSensitivity};
use std::collections::VecDeque;

const WINDOW_MS: u64 = 3_500;
const CHANNEL_ACTIVE_TIMEOUT_MS: u64 = 10_000;
const MIN_ABSOLUTE_ACTIVE_MS: u64 = 600;
const DIP_REARM_MS: u64 = 40;
const MODULATION_DB_SWING: f64 = 3.0;
const ACTIVE_PRESENCE_DB: f64 = -44.0;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HypeTrigger {
    pub occurred_at_ms: u64,
    pub detail: String,
}

#[derive(Debug, Clone, Copy)]
struct SensitivityParams {
    delta_db: f64,
    min_abs_db: f64,
    min_active_ms: u64,
    min_bursts: u32,
}

fn sensitivity_params(sensitivity: HypeSensitivity) -> SensitivityParams {
    match sensitivity {
        HypeSensitivity::High => SensitivityParams {
            delta_db: 10.0,
            min_abs_db: -34.0,
            min_active_ms: 1_100,
            min_bursts: 2,
        },
        HypeSensitivity::Medium => SensitivityParams {
            delta_db: 12.5,
            min_abs_db: -30.0,
            min_active_ms: 1_500,
            min_bursts: 3,
        },
        HypeSensitivity::Low => SensitivityParams {
            delta_db: 15.5,
            min_abs_db: -26.0,
            min_active_ms: 2_000,
            min_bursts: 4,
        },
    }
}

#[derive(Debug, Clone, Copy)]
struct FrameRecord {
    ts_ms: u64,
    dur_ms: u64,
    excited: bool,
    is_burst: bool,
}

#[derive(Debug)]
struct ChannelState {
    floor_db: f64,
    last_seen_active_ms: Option<u64>,
    in_excited: bool,
    non_excited_accum_ms: u64,
    peak_excited_db: f64,
    local_min_db: f64,
    dipped_in_excited: bool,
    window: VecDeque<FrameRecord>,
}

impl Default for ChannelState {
    fn default() -> Self {
        Self {
            floor_db: -55.0,
            last_seen_active_ms: None,
            in_excited: false,
            non_excited_accum_ms: DIP_REARM_MS,
            peak_excited_db: -100.0,
            local_min_db: -100.0,
            dipped_in_excited: false,
            window: VecDeque::with_capacity(200),
        }
    }
}

impl ChannelState {
    fn reset_window(&mut self) {
        self.window.clear();
        self.in_excited = false;
        self.non_excited_accum_ms = DIP_REARM_MS;
        self.peak_excited_db = -100.0;
        self.local_min_db = -100.0;
        self.dipped_in_excited = false;
    }

    fn was_active_recently(&self, now_ms: u64) -> bool {
        self.last_seen_active_ms
            .is_some_and(|t| now_ms.saturating_sub(t) <= CHANNEL_ACTIVE_TIMEOUT_MS)
    }

    fn prune(&mut self, now_ms: u64) {
        let cutoff = now_ms.saturating_sub(WINDOW_MS);
        while let Some(front) = self.window.front() {
            if front.ts_ms < cutoff {
                self.window.pop_front();
            } else {
                break;
            }
        }
    }

    fn push_frame(&mut self, stereo_f32: &[f32], dur_ms: u64, now_ms: u64, params: SensitivityParams) {
        let db = compute_rms_dbfs(stereo_f32);
        if db > ACTIVE_PRESENCE_DB {
            self.last_seen_active_ms = Some(now_ms);
        }

        let excited = db >= (self.floor_db + params.delta_db) && db >= params.min_abs_db;
        if !excited {
            // Time-aware noise-floor EMA (~1s time constant) with ceiling at -34 dBFS so
            // continuous speech doesn't lock out genuine laughter/shouts.
            let dt_s = (dur_ms.max(1) as f64) / 1000.0;
            let alpha = (1.0 - (-dt_s).exp()).clamp(0.005, 0.25);
            self.floor_db = (self.floor_db * (1.0 - alpha) + db * alpha).clamp(-65.0, -34.0);
        }

        let mut is_burst = false;
        if excited {
            if !self.in_excited {
                if self.non_excited_accum_ms >= DIP_REARM_MS {
                    is_burst = true;
                }
                self.in_excited = true;
                self.non_excited_accum_ms = 0;
                self.peak_excited_db = db;
                self.local_min_db = db;
                self.dipped_in_excited = false;
            } else {
                if db > self.peak_excited_db {
                    self.peak_excited_db = db;
                }
                if db < self.local_min_db {
                    self.local_min_db = db;
                }
                if db <= self.peak_excited_db - MODULATION_DB_SWING {
                    self.dipped_in_excited = true;
                }
                if self.dipped_in_excited && db >= self.local_min_db + MODULATION_DB_SWING {
                    is_burst = true;
                    self.dipped_in_excited = false;
                    self.peak_excited_db = db;
                    self.local_min_db = db;
                }
            }
        } else {
            self.in_excited = false;
            self.non_excited_accum_ms = self.non_excited_accum_ms.saturating_add(dur_ms);
            self.dipped_in_excited = false;
        }

        self.window.push_back(FrameRecord {
            ts_ms: now_ms,
            dur_ms,
            excited,
            is_burst,
        });
        self.prune(now_ms);
    }

    fn stats(&mut self, now_ms: u64) -> (u64, u32) {
        self.prune(now_ms);
        let mut active_ms = 0u64;
        let mut bursts = 0u32;
        for rec in &self.window {
            if rec.excited {
                active_ms = active_ms.saturating_add(rec.dur_ms);
            }
            if rec.is_burst {
                bursts = bursts.saturating_add(1);
            }
        }
        (active_ms, bursts)
    }
}

/// Pure-DSP zero-allocation laughter & voice hype detector operating on 48 kHz stereo PCM chunks.
#[derive(Debug)]
pub struct HypeDetector {
    config: HypeDetectorConfig,
    comms: ChannelState,
    mic: ChannelState,
    last_trigger_ms: Option<u64>,
}

impl HypeDetector {
    pub fn new(config: HypeDetectorConfig) -> Self {
        Self {
            config,
            comms: ChannelState::default(),
            mic: ChannelState::default(),
            last_trigger_ms: None,
        }
    }

    pub fn feed_pcm_stereo_f32(
        &mut self,
        track_id: u8,
        stereo_f32: &[f32],
        sample_rate: u32,
        now_ms: u64,
    ) -> Option<HypeTrigger> {
        if !self.config.enabled
            || (track_id != TRACK_COMMS && track_id != TRACK_MIC)
            || stereo_f32.len() < 2
            || sample_rate == 0
        {
            return None;
        }

        let params = sensitivity_params(self.config.sensitivity);
        let total_frames = stereo_f32.len() / 2;
        let max_direct_frames = ((sample_rate as usize) / 25).max(1); // ~40 ms
        let sub_frames = ((sample_rate as usize) / 50).max(1); // ~20 ms

        let mut triggered: Option<HypeTrigger> = None;

        if total_frames <= max_direct_frames {
            let dur_ms = ((total_frames as u64 * 1000) / u64::from(sample_rate)).max(1);
            let ch = if track_id == TRACK_COMMS {
                &mut self.comms
            } else {
                &mut self.mic
            };
            ch.push_frame(&stereo_f32[..total_frames * 2], dur_ms, now_ms, params);
            triggered = self.evaluate_trigger(now_ms, params);
        } else {
            let chunk_samples = sub_frames * 2;
            let mut frame_offset = 0usize;
            for chunk in stereo_f32[..total_frames * 2].chunks(chunk_samples) {
                let chunk_frames = chunk.len() / 2;
                if chunk_frames == 0 {
                    continue;
                }
                let dur_ms = ((chunk_frames as u64 * 1000) / u64::from(sample_rate)).max(1);
                let sub_now_ms =
                    now_ms.saturating_add((frame_offset as u64 * 1000) / u64::from(sample_rate));
                let ch = if track_id == TRACK_COMMS {
                    &mut self.comms
                } else {
                    &mut self.mic
                };
                ch.push_frame(chunk, dur_ms, sub_now_ms, params);
                if triggered.is_none() {
                    triggered = self.evaluate_trigger(sub_now_ms, params);
                }
                frame_offset = frame_offset.saturating_add(chunk_frames);
            }
        }

        triggered
    }

    fn evaluate_trigger(&mut self, now_ms: u64, params: SensitivityParams) -> Option<HypeTrigger> {
        let cooldown_ms = u64::from(self.config.cooldown_secs).saturating_mul(1000);
        if let Some(last) = self.last_trigger_ms {
            if now_ms < last.saturating_add(cooldown_ms) {
                return None;
            }
        }

        let (comms_active_ms, comms_bursts) = self.comms.stats(now_ms);
        let (mic_active_ms, mic_bursts) = self.mic.stats(now_ms);

        let both_active = self.comms.was_active_recently(now_ms)
            && self.mic.was_active_recently(now_ms);

        let detail = if both_active && self.config.require_both_channels_when_available {
            let dual_min_ms = (((params.min_active_ms as f64) * 0.65).round() as u64)
                .max(MIN_ABSOLUTE_ACTIVE_MS);
            if comms_active_ms >= dual_min_ms
                && mic_active_ms >= dual_min_ms
                && comms_bursts.saturating_add(mic_bursts) >= params.min_bursts
            {
                Some("Discord + Mikrofon kahkaha/coşku")
            } else if mic_active_ms >= params.min_active_ms + 900
                && mic_bursts >= params.min_bursts + 2
            {
                Some("Mikrofon kahkaha/coşku")
            } else if comms_active_ms >= params.min_active_ms + 900
                && comms_bursts >= params.min_bursts + 2
            {
                Some("Discord kahkaha/coşku")
            } else {
                None
            }
        } else {
            let solo_min_ms = params.min_active_ms.max(MIN_ABSOLUTE_ACTIVE_MS);
            if mic_active_ms >= solo_min_ms && mic_bursts >= params.min_bursts {
                Some("Mikrofon kahkaha/coşku")
            } else if comms_active_ms >= solo_min_ms && comms_bursts >= params.min_bursts {
                Some("Discord kahkaha/coşku")
            } else {
                None
            }
        }?;

        self.last_trigger_ms = Some(now_ms);
        self.comms.reset_window();
        self.mic.reset_window();

        Some(HypeTrigger {
            occurred_at_ms: now_ms,
            detail: detail.to_string(),
        })
    }
}

fn compute_rms_dbfs(samples: &[f32]) -> f64 {
    if samples.is_empty() {
        return -100.0;
    }
    let sum_sq: f64 = samples
        .iter()
        .map(|&s| {
            let v = f64::from(s);
            v * v
        })
        .sum();
    let rms = (sum_sq / (samples.len() as f64)).sqrt();
    20.0 * rms.max(1e-5).log10()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn make_stereo_tone(frames: usize, amplitude: f32) -> Vec<f32> {
        let mut out = Vec::with_capacity(frames * 2);
        for i in 0..frames {
            // 440 Hz sine wave at 48 kHz so RMS is amplitude / sqrt(2)
            let phase = (i as f32) * 440.0 * std::f32::consts::TAU / 48_000.0;
            let sample = phase.sin() * amplitude;
            out.push(sample);
            out.push(sample);
        }
        out
    }

    fn feed_laughter_pattern(
        det: &mut HypeDetector,
        track_id: u8,
        start_ms: u64,
        cycles: usize,
    ) -> Option<HypeTrigger> {
        let frames_20ms = 960; // 20ms at 48kHz
        let loud = make_stereo_tone(frames_20ms, 0.35);
        let gap = make_stereo_tone(frames_20ms, 0.004);
        let mut t = start_ms;
        let mut trigger = None;

        for _ in 0..cycles {
            // 240ms loud syllable (12 x 20ms)
            for _ in 0..12 {
                if let Some(tr) = det.feed_pcm_stereo_f32(track_id, &loud, 48_000, t) {
                    trigger = trigger.or(Some(tr));
                }
                t += 20;
            }
            // 80ms quiet breath gap (4 x 20ms)
            for _ in 0..4 {
                if let Some(tr) = det.feed_pcm_stereo_f32(track_id, &gap, 48_000, t) {
                    trigger = trigger.or(Some(tr));
                }
                t += 20;
            }
        }
        trigger
    }

    #[test]
    fn ignores_constant_noise_and_brief_cough_spike() {
        let mut det = HypeDetector::new(HypeDetectorConfig::default());
        let frames_20ms = 960;
        let steady_noise = make_stereo_tone(frames_20ms, 0.15);
        let mut t = 0u64;

        // 4 seconds of steady constant fan/hum noise -> 0 modulation bursts after onset
        for _ in 0..200 {
            assert!(
                det.feed_pcm_stereo_f32(TRACK_MIC, &steady_noise, 48_000, t)
                    .is_none(),
                "steady constant noise should never trigger hype detector"
            );
            t += 20;
        }

        // Reset with silence, then a single brief 300ms cough spike
        let silence = vec![0.0f32; frames_20ms * 2];
        for _ in 0..200 {
            assert!(det.feed_pcm_stereo_f32(TRACK_MIC, &silence, 48_000, t).is_none());
            t += 20;
        }

        let cough = make_stereo_tone(frames_20ms, 0.7);
        for _ in 0..15 {
            assert!(
                det.feed_pcm_stereo_f32(TRACK_MIC, &cough, 48_000, t)
                    .is_none(),
                "brief 300ms cough spike should not trigger"
            );
            t += 20;
        }
    }

    #[test]
    fn triggers_on_dual_channel_discord_and_mic_laughter() {
        let mut det = HypeDetector::new(HypeDetectorConfig {
            enabled: true,
            sensitivity: HypeSensitivity::Medium,
            cooldown_secs: 60,
            require_both_channels_when_available: true,
        });

        let frames_20ms = 960;
        let loud = make_stereo_tone(frames_20ms, 0.35);
        let gap = make_stereo_tone(frames_20ms, 0.004);

        let mut t = 1_000u64;
        let mut result = None;

        // 6 cycles of dual-channel "ha-ha-ha" laughter (~1.92s)
        for _ in 0..6 {
            for _ in 0..12 {
                if let Some(tr) = det.feed_pcm_stereo_f32(TRACK_COMMS, &loud, 48_000, t) {
                    result = result.or(Some(tr));
                }
                if let Some(tr) = det.feed_pcm_stereo_f32(TRACK_MIC, &loud, 48_000, t) {
                    result = result.or(Some(tr));
                }
                t += 20;
            }
            for _ in 0..4 {
                if let Some(tr) = det.feed_pcm_stereo_f32(TRACK_COMMS, &gap, 48_000, t) {
                    result = result.or(Some(tr));
                }
                if let Some(tr) = det.feed_pcm_stereo_f32(TRACK_MIC, &gap, 48_000, t) {
                    result = result.or(Some(tr));
                }
                t += 20;
            }
        }

        let trigger = result.expect("dual-channel Discord + Mic laughter should trigger");
        assert_eq!(trigger.detail, "Discord + Mikrofon kahkaha/coşku");
    }

    #[test]
    fn enforces_cooldown_between_hype_triggers() {
        let mut det = HypeDetector::new(HypeDetectorConfig {
            enabled: true,
            sensitivity: HypeSensitivity::Medium,
            cooldown_secs: 60,
            require_both_channels_when_available: false,
        });

        // First trigger around t=0..2560ms
        let first = feed_laughter_pattern(&mut det, TRACK_MIC, 0, 8);
        assert!(first.is_some(), "first laughter episode should trigger");

        // Second episode at t=15_000ms (inside 60s cooldown) -> suppressed
        let second = feed_laughter_pattern(&mut det, TRACK_MIC, 15_000, 8);
        assert!(second.is_none(), "trigger during cooldown must be suppressed");

        // Third episode at t=65_000ms (after 60s cooldown) -> allowed
        let third = feed_laughter_pattern(&mut det, TRACK_MIC, 65_000, 8);
        assert!(third.is_some(), "trigger after cooldown expires should fire");
    }

    #[test]
    fn triggers_solo_mic_laughter_when_comms_inactive() {
        let mut det = HypeDetector::new(HypeDetectorConfig {
            enabled: true,
            sensitivity: HypeSensitivity::Medium,
            cooldown_secs: 60,
            require_both_channels_when_available: true,
        });

        // Feed digital silence on Comms (simulating Discord idle/muted)
        let silence = vec![0.0f32; 960 * 2];
        for i in 0..50 {
            assert!(det
                .feed_pcm_stereo_f32(TRACK_COMMS, &silence, 48_000, i * 20)
                .is_none());
        }

        // Solo mic laughter should still trigger cleanly
        let trigger = feed_laughter_pattern(&mut det, TRACK_MIC, 1_000, 8)
            .expect("solo mic laughter should trigger when comms is silent/inactive");
        assert_eq!(trigger.detail, "Mikrofon kahkaha/coşku");
    }

    #[test]
    fn ambient_mic_noise_does_not_force_dual_channel_mode() {
        let mut det = HypeDetector::new(HypeDetectorConfig {
            enabled: true,
            sensitivity: HypeSensitivity::Medium,
            cooldown_secs: 60,
            require_both_channels_when_available: true,
        });

        let frames_20ms = 960;
        // ~ -55 dBFS ambient room noise on mic (0.0025 * 0.707 -> -55.05 dBFS)
        let ambient_mic = make_stereo_tone(frames_20ms, 0.0025);
        let loud = make_stereo_tone(frames_20ms, 0.35);
        let gap = make_stereo_tone(frames_20ms, 0.004);

        let mut t = 0u64;
        let mut trigger = None;
        // 7 cycles = 1680ms active + 3+ bursts: passes solo threshold (1500ms),
        // would fail dual-channel solo fallback (2400ms) if ambient noise falsely activated mic.
        for _ in 0..7 {
            for _ in 0..12 {
                let _ = det.feed_pcm_stereo_f32(TRACK_MIC, &ambient_mic, 48_000, t);
                if let Some(tr) = det.feed_pcm_stereo_f32(TRACK_COMMS, &loud, 48_000, t) {
                    trigger = trigger.or(Some(tr));
                }
                t += 20;
            }
            for _ in 0..4 {
                let _ = det.feed_pcm_stereo_f32(TRACK_MIC, &ambient_mic, 48_000, t);
                if let Some(tr) = det.feed_pcm_stereo_f32(TRACK_COMMS, &gap, 48_000, t) {
                    trigger = trigger.or(Some(tr));
                }
                t += 20;
            }
        }

        let tr = trigger.expect("ambient -55 dBFS mic noise must not block solo Discord hype trigger");
        assert_eq!(tr.detail, "Discord kahkaha/coşku");
    }
}
