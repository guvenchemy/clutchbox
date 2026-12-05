use std::collections::{HashMap, VecDeque};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VideoPacket {
    /// Presentation timestamp in microseconds.
    pub pts_us: u64,
    /// Decoding timestamp in microseconds.
    pub dts_us: u64,
    /// True if this packet starts a clean IDR/keyframe that can open an MP4 clip.
    pub is_keyframe: bool,
    pub payload: Vec<u8>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AudioPacket {
    /// Track index: 0 = Game, 1 = Comms/Discord, 2 = Mic.
    pub track_id: u8,
    pub pts_us: u64,
    pub payload: Vec<u8>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClipSnapshot {
    /// Actual start timestamp (aligned to the first video keyframe <= requested start).
    pub actual_start_us: u64,
    pub actual_end_us: u64,
    pub video_packets: Vec<VideoPacket>,
    pub audio_tracks: HashMap<u8, Vec<AudioPacket>>,
}

/// Zero-SSD-wear in-memory GOP-aligned ring buffer for encoded video and multi-track audio packets.
#[derive(Debug)]
pub struct RamRingBuffer {
    max_duration_us: u64,
    max_bytes: usize,
    current_bytes: usize,
    video: VecDeque<VideoPacket>,
    audio: HashMap<u8, VecDeque<AudioPacket>>,
}

impl RamRingBuffer {
    pub fn new(max_duration_secs: u32, max_bytes: usize) -> Self {
        Self {
            max_duration_us: u64::from(max_duration_secs) * 1_000_000,
            max_bytes,
            current_bytes: 0,
            video: VecDeque::new(),
            audio: HashMap::new(),
        }
    }

    pub fn push_video(&mut self, packet: VideoPacket) {
        self.current_bytes = self.current_bytes.saturating_add(packet.payload.len());
        let latest_pts = packet.pts_us;
        self.video.push_back(packet);
        self.evict_old(latest_pts);
    }

    pub fn push_audio(&mut self, packet: AudioPacket) {
        self.current_bytes = self.current_bytes.saturating_add(packet.payload.len());
        let latest_pts = packet.pts_us;
        let track_queue = self.audio.entry(packet.track_id).or_default();
        track_queue.push_back(packet);
        self.evict_old(latest_pts);
    }

    pub fn current_bytes(&self) -> usize {
        self.current_bytes
    }

    pub fn video_packet_count(&self) -> usize {
        self.video.len()
    }

    pub fn clear(&mut self) {
        self.video.clear();
        self.audio.clear();
        self.current_bytes = 0;
    }

    /// Extracts a clean, keyframe-aligned slice covering `[requested_start_us, requested_end_us]`.
    pub fn snapshot(&self, requested_start_us: u64, requested_end_us: u64) -> Option<ClipSnapshot> {
        if self.video.is_empty() {
            return None;
        }

        // Find the last keyframe at or before requested_start_us so the exported clip decodes cleanly.
        let mut start_idx = None;
        for (idx, pkt) in self.video.iter().enumerate() {
            if pkt.is_keyframe && pkt.pts_us <= requested_start_us {
                start_idx = Some(idx);
            }
            if pkt.pts_us > requested_start_us {
                break;
            }
        }

        // If buffer doesn't go far enough back, start from the earliest available keyframe.
        let start_idx = start_idx.or_else(|| self.video.iter().position(|p| p.is_keyframe))?;
        let actual_start_us = self.video[start_idx].pts_us;

        let video_packets: Vec<VideoPacket> = self
            .video
            .iter()
            .skip(start_idx)
            .take_while(|p| p.pts_us <= requested_end_us)
            .cloned()
            .collect();

        if video_packets.is_empty() {
            return None;
        }

        let actual_end_us = video_packets.last().map(|p| p.pts_us).unwrap_or(actual_start_us);

        let mut audio_tracks = HashMap::new();
        for (&track_id, queue) in &self.audio {
            let packets: Vec<AudioPacket> = queue
                .iter()
                .filter(|p| p.pts_us >= actual_start_us && p.pts_us <= actual_end_us)
                .cloned()
                .collect();
            if !packets.is_empty() {
                audio_tracks.insert(track_id, packets);
            }
        }

        Some(ClipSnapshot {
            actual_start_us,
            actual_end_us,
            video_packets,
            audio_tracks,
        })
    }

    fn evict_old(&mut self, latest_pts_us: u64) {
        let cutoff_us = latest_pts_us.saturating_sub(self.max_duration_us);

        // Evict whole GOPs when possible so the front of the video buffer stays decodable.
        while self.video.len() > 1 {
            let over_time = self.video.front().is_some_and(|p| p.pts_us < cutoff_us);
            let over_mem = self.current_bytes > self.max_bytes;
            if !over_time && !over_mem {
                break;
            }
            // If the second packet is not a keyframe and we're only over time (not hard memory cap),
            // wait until the next keyframe passes cutoff to avoid stranding orphaned P-frames.
            if !over_mem {
                if let Some(next_kf_idx) = self.video.iter().skip(1).position(|p| p.is_keyframe) {
                    let next_kf_pts = self.video[next_kf_idx + 1].pts_us;
                    if next_kf_pts >= cutoff_us {
                        break;
                    }
                } else {
                    break;
                }
            }
            if let Some(removed) = self.video.pop_front() {
                self.current_bytes = self.current_bytes.saturating_sub(removed.payload.len());
            }
        }

        let earliest_video_pts = self.video.front().map(|p| p.pts_us).unwrap_or(cutoff_us);
        for queue in self.audio.values_mut() {
            while let Some(front) = queue.front() {
                if front.pts_us < earliest_video_pts {
                    if let Some(removed) = queue.pop_front() {
                        self.current_bytes = self.current_bytes.saturating_sub(removed.payload.len());
                    }
                } else {
                    break;
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn snapshot_aligns_to_preceding_keyframe_and_slices_audio() {
        let mut buf = RamRingBuffer::new(30, 10 * 1024 * 1024);

        // Push 10 seconds of video (1s GOP, 2 packets per sec for test simplicity)
        for sec in 0..10u64 {
            buf.push_video(VideoPacket {
                pts_us: sec * 1_000_000,
                dts_us: sec * 1_000_000,
                is_keyframe: true,
                payload: vec![1; 1024],
            });
            buf.push_video(VideoPacket {
                pts_us: sec * 1_000_000 + 500_000,
                dts_us: sec * 1_000_000 + 500_000,
                is_keyframe: false,
                payload: vec![2; 512],
            });
            buf.push_audio(AudioPacket {
                track_id: 0,
                pts_us: sec * 1_000_000,
                payload: vec![3; 128],
            });
            buf.push_audio(AudioPacket {
                track_id: 1,
                pts_us: sec * 1_000_000,
                payload: vec![4; 128],
            });
        }

        // Request from 3.6s to 7.2s -> should align back to keyframe at 3.0s
        let snap = buf.snapshot(3_600_000, 7_200_000).expect("snapshot");
        assert_eq!(snap.actual_start_us, 3_000_000);
        assert!(snap.video_packets[0].is_keyframe);
        assert_eq!(snap.actual_end_us, 7_000_000);
        assert_eq!(snap.audio_tracks.get(&0).map(Vec::len), Some(5)); // 3s..=7s
        assert_eq!(snap.audio_tracks.get(&1).map(Vec::len), Some(5));
    }

    #[test]
    fn enforces_hard_byte_budget() {
        let mut buf = RamRingBuffer::new(60, 4096);
        for i in 0..20u64 {
            buf.push_video(VideoPacket {
                pts_us: i * 1_000_000,
                dts_us: i * 1_000_000,
                is_keyframe: i % 2 == 0,
                payload: vec![0xAA; 1024],
            });
        }
        assert!(buf.current_bytes() <= 4096);
    }
}
