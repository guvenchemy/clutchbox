pub mod annexb;
pub mod audio;
pub mod audio_dsp;
pub mod hotkey;
pub mod hype_detector;
pub mod mp4_muxer;
pub mod scaling;

#[cfg(windows)]
mod win_audio;
#[cfg(windows)]
mod win_pipeline;
#[cfg(not(windows))]
mod stub_pipeline;

use anyhow::Result;
use clutchbox_core::config::{AppConfig, CaptureSourceMode, ScalingMode};
use clutchbox_core::events::GameKind;
use clutchbox_core::ring_buffer::RamRingBuffer;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Instant;

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize, PartialEq, Eq)]
pub struct MonitorInfo {
    pub index: u32,
    pub name: String,
    pub width: u32,
    pub height: u32,
    pub is_primary: bool,
}

pub fn list_monitors() -> Vec<MonitorInfo> {
    #[cfg(windows)]
    {
        win_pipeline::list_monitors()
    }
    #[cfg(not(windows))]
    {
        Vec::new()
    }
}

#[derive(Debug, Clone)]
pub struct CaptureOptions {
    pub width: u32,
    pub height: u32,
    pub fps: u32,
    pub bitrate_bps: u32,
    pub keyframe_interval_secs: u32,
    pub scaling: ScalingMode,
    pub capture_mode: CaptureSourceMode,
    pub monitor_index: u32,
    pub target_game: Option<GameKind>,
}

impl CaptureOptions {
    pub fn from_config(
        config: &AppConfig,
        scaling: ScalingMode,
        target_game: Option<GameKind>,
    ) -> Self {
        let (width, height, fps) = config.video.preset.dimensions_and_fps();
        let bitrate_bps = (config.video.effective_bitrate_mbps() * 1_000_000.0)
            .clamp(1_000_000.0, 100_000_000.0) as u32;
        Self {
            width,
            height,
            fps,
            bitrate_bps,
            keyframe_interval_secs: config.video.keyframe_interval_secs.max(1),
            scaling,
            capture_mode: config.video.capture_mode,
            monitor_index: config.video.monitor_index,
            target_game,
        }
    }
}

#[derive(Debug, Default)]
pub struct CaptureCounters {
    pub frames_captured: AtomicU64,
    pub packets_encoded: AtomicU64,
    pub keyframes_encoded: AtomicU64,
}

impl CaptureCounters {
    pub fn snapshot(&self) -> (u64, u64, u64) {
        (
            self.frames_captured.load(Ordering::Relaxed),
            self.packets_encoded.load(Ordering::Relaxed),
            self.keyframes_encoded.load(Ordering::Relaxed),
        )
    }
}

#[derive(Debug, Clone)]
pub struct CaptureInfo {
    pub encoder_name: String,
    pub codec_name: String,
    pub hardware_accelerated: bool,
}

pub struct CaptureHandle {
    stop_flag: Arc<AtomicBool>,
    join_handle: Option<std::thread::JoinHandle<()>>,
    pub info: CaptureInfo,
    pub counters: Arc<CaptureCounters>,
}

impl CaptureHandle {
    pub fn stop(mut self) {
        self.stop_flag.store(true, Ordering::SeqCst);
        if let Some(handle) = self.join_handle.take() {
            let _ = handle.join();
        }
    }
}

impl Drop for CaptureHandle {
    fn drop(&mut self) {
        self.stop_flag.store(true, Ordering::SeqCst);
        if let Some(handle) = self.join_handle.take() {
            let _ = handle.join();
        }
    }
}

/// Starts the continuous GPU capture -> scaling -> HW encoder -> RAM ring buffer pipeline.
pub fn start_capture_session(
    options: CaptureOptions,
    ring_buffer: Arc<Mutex<RamRingBuffer>>,
    clock_start: Instant,
) -> Result<CaptureHandle> {
    #[cfg(windows)]
    {
        win_pipeline::start(options, ring_buffer, clock_start)
    }
    #[cfg(not(windows))]
    {
        stub_pipeline::start(options, ring_buffer, clock_start)
    }
}
