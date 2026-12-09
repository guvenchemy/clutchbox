use clutchbox_core::clip_meta::AudioTrackMeta;
use clutchbox_core::config::AudioConfig;
use clutchbox_core::events::{GameEvent, GameKind};
use clutchbox_core::ring_buffer::RamRingBuffer;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Instant;

pub const TRACK_GAME: u8 = 0;
pub const TRACK_COMMS: u8 = 1;
pub const TRACK_MIC: u8 = 2;

#[cfg(windows)]
#[derive(Clone)]
pub(crate) struct HypeContext {
    pub game: GameKind,
    pub detector: Arc<Mutex<crate::hype_detector::HypeDetector>>,
    pub tx: tokio::sync::mpsc::Sender<GameEvent>,
}

/// Snaps any configured AAC bitrate (kbps) to the exact set supported by Windows MF AAC Encoder
/// (`96`, `128`, `160`, `192` kbps) and returns bytes/sec.
pub fn snap_mf_aac_bytes_per_sec(kbps: u32) -> u32 {
    let snapped_kbps = if kbps <= 112 {
        96
    } else if kbps <= 144 {
        128
    } else if kbps <= 176 {
        160
    } else {
        192
    };
    (snapped_kbps * 1000) / 8
}

/// Builds the expected `AudioTrackMeta` descriptors for clip sidecar `.json` files.
pub fn describe_audio_tracks(config: &AudioConfig, game: Option<GameKind>) -> Vec<AudioTrackMeta> {
    let mut tracks = Vec::new();
    if config.game_track_enabled {
        let src = match game {
            Some(GameKind::Cs2) => "cs2.exe",
            Some(GameKind::Lol) => "League of Legends.exe",
            None => "System Loopback",
        };
        tracks.push(AudioTrackMeta {
            track_index: TRACK_GAME,
            stream_index: None,
            name: "Game".into(),
            source: src.into(),
        });
    }
    if config.comms_track_enabled {
        tracks.push(AudioTrackMeta {
            track_index: TRACK_COMMS,
            stream_index: None,
            name: "Comms".into(),
            source: config.comms_process_name.clone(),
        });
    }
    if config.mic_track_enabled {
        tracks.push(AudioTrackMeta {
            track_index: TRACK_MIC,
            stream_index: None,
            name: "Microphone".into(),
            source: config
                .mic_device_name
                .clone()
                .unwrap_or_else(|| "Default Microphone".into()),
        });
    }
    tracks
}

pub struct AudioCaptureHandle {
    stop_flag: Arc<AtomicBool>,
    threads: Vec<std::thread::JoinHandle<()>>,
    pub active_tracks: Vec<AudioTrackMeta>,
}

impl AudioCaptureHandle {
    pub fn stop(mut self) {
        self.stop_flag.store(true, Ordering::SeqCst);
        for h in self.threads.drain(..) {
            let _ = h.join();
        }
    }
}

impl Drop for AudioCaptureHandle {
    fn drop(&mut self) {
        self.stop_flag.store(true, Ordering::SeqCst);
        for h in self.threads.drain(..) {
            let _ = h.join();
        }
    }
}

/// Starts all enabled audio capture tracks (Game Process Loopback, Comms Process Loopback, Mic)
/// encoding each track to 48 kHz stereo AAC-LC into the shared `RamRingBuffer`.
pub fn start_audio_capture(
    config: &AudioConfig,
    game: Option<GameKind>,
    ring_buffer: Arc<Mutex<RamRingBuffer>>,
    clock_start: Instant,
    hype_tx: Option<tokio::sync::mpsc::Sender<GameEvent>>,
) -> AudioCaptureHandle {
    let stop_flag = Arc::new(AtomicBool::new(false));
    let active_tracks = describe_audio_tracks(config, game);

    #[cfg(windows)]
    let threads = {
        let hype_ctx = match (config.hype_detector.enabled, game, hype_tx) {
            (true, Some(g), Some(tx)) => Some(HypeContext {
                game: g,
                detector: Arc::new(Mutex::new(crate::hype_detector::HypeDetector::new(
                    config.hype_detector.clone(),
                ))),
                tx,
            }),
            _ => None,
        };
        crate::win_audio::spawn_audio_threads(
            config,
            game,
            ring_buffer,
            clock_start,
            Arc::clone(&stop_flag),
            hype_ctx,
        )
    };

    #[cfg(not(windows))]
    let threads = {
        let _ = (ring_buffer, clock_start, hype_tx);
        tracing::debug!("WASAPI multi-track audio capture is Windows-only; skipped on non-Windows host");
        Vec::new()
    };

    AudioCaptureHandle {
        stop_flag,
        threads,
        active_tracks,
    }
}

/// Lists available microphone (capture) device friendly names on Windows for `--diagnose` and Settings.
pub fn list_microphone_devices() -> Vec<String> {
    #[cfg(windows)]
    {
        crate::win_audio::list_capture_devices()
    }
    #[cfg(not(windows))]
    {
        Vec::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn snaps_aac_bitrate_to_valid_mf_values() {
        assert_eq!(snap_mf_aac_bytes_per_sec(96), 12_000);
        assert_eq!(snap_mf_aac_bytes_per_sec(128), 16_000);
        assert_eq!(snap_mf_aac_bytes_per_sec(160), 20_000);
        assert_eq!(snap_mf_aac_bytes_per_sec(192), 24_000);
        assert_eq!(snap_mf_aac_bytes_per_sec(320), 24_000);
    }

    #[test]
    fn describes_three_enabled_tracks() {
        let cfg = AudioConfig::default();
        let meta = describe_audio_tracks(&cfg, Some(GameKind::Cs2));
        assert_eq!(meta.len(), 3);
        assert_eq!(meta[0].name, "Game");
        assert_eq!(meta[0].source, "cs2.exe");
        assert_eq!(meta[1].name, "Comms");
        assert_eq!(meta[1].source, "Discord.exe");
        assert_eq!(meta[2].name, "Microphone");
    }
}
