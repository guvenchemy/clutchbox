use crate::{CaptureCounters, CaptureHandle, CaptureInfo, CaptureOptions};
use anyhow::Result;
use clutchbox_core::ring_buffer::RamRingBuffer;
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Mutex};
use std::time::Instant;

pub fn start(
    _options: CaptureOptions,
    _ring_buffer: Arc<Mutex<RamRingBuffer>>,
    _clock_start: Instant,
) -> Result<CaptureHandle> {
    tracing::warn!("GPU capture & Media Foundation encoding are Windows-only; running no-op stub on this OS");
    Ok(CaptureHandle {
        stop_flag: Arc::new(AtomicBool::new(false)),
        join_handle: None,
        info: CaptureInfo {
            encoder_name: "Non-Windows Stub".into(),
            codec_name: "H.264".into(),
            hardware_accelerated: false,
        },
        counters: Arc::new(CaptureCounters::default()),
    })
}
