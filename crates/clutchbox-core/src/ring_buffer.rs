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
    pub cached_sps: Option<Vec<u8>>,
    pub cached_pps: Option<Vec<u8>>,
}

/// Zero-SSD-wear in-memory GOP-aligned ring buffer for encoded video and multi-track audio packets.
#[derive(Debug)]
pub struct RamRingBuffer {
    max_duration_us: u64,
    max_bytes: usize,
    current_bytes: usize,
    video: VecDeque<VideoPacket>,
    audio: HashMap<u8, VecDeque<AudioPacket>>,
    cached_sps: Option<Vec<u8>>,
    cached_pps: Option<Vec<u8>>,
}

impl RamRingBuffer {
    pub fn new(max_duration_secs: u32, max_bytes: usize) -> Self {
        Self {
            max_duration_us: u64::from(max_duration_secs) * 1_000_000,
            max_bytes,
            current_bytes: 0,
            video: VecDeque::new(),
            audio: HashMap::new(),
            cached_sps: None,
            cached_pps: None,
        }
    }

    pub fn set_codec_headers(&mut self, sps: Vec<u8>, pps: Vec<u8>) {
        self.cache_sps_pps(sps, pps);
    }

    pub fn cache_sps_pps(&mut self, sps: Vec<u8>, pps: Vec<u8>) {
        if sps.len() >= 4 && !pps.is_empty() {
            self.cached_sps = Some(sps);
            self.cached_pps = Some(pps);
        }
    }

    pub fn cached_headers(&self) -> (Option<&[u8]>, Option<&[u8]>) {
        (self.cached_sps.as_deref(), self.cached_pps.as_deref())
    }

    pub fn push_video(&mut self, packet: VideoPacket) {
        if packet.is_keyframe || self.cached_sps.is_none() || self.cached_pps.is_none() {
            let (sps, pps) = extract_annexb_sps_pps_from_packet(&packet.payload);
            if let Some(sps) = sps {
                self.cached_sps = Some(sps);
            }
            if let Some(pps) = pps {
                self.cached_pps = Some(pps);
            }
        }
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
        self.cached_sps = None;
        self.cached_pps = None;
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
            cached_sps: self.cached_sps.clone(),
            cached_pps: self.cached_pps.clone(),
        })
    }

    fn drop_leading_non_keyframes_if_another_kf_exists(&mut self) {
        if self.video.iter().any(|p| p.is_keyframe) {
            while let Some(front) = self.video.front() {
                if front.is_keyframe {
                    break;
                }
                if let Some(removed) = self.video.pop_front() {
                    self.current_bytes = self.current_bytes.saturating_sub(removed.payload.len());
                }
            }
        }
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
            if over_mem {
                self.drop_leading_non_keyframes_if_another_kf_exists();
            }
        }

        let earliest_video_pts = self.video.front().map(|p| p.pts_us).unwrap_or(cutoff_us);
        let audio_cutoff_us = earliest_video_pts.max(cutoff_us);
        for queue in self.audio.values_mut() {
            while let Some(front) = queue.front() {
                if front.pts_us < audio_cutoff_us {
                    if let Some(removed) = queue.pop_front() {
                        self.current_bytes = self.current_bytes.saturating_sub(removed.payload.len());
                    }
                } else {
                    break;
                }
            }
        }

        // Hard memory enforcement: drop oldest audio packets across all tracks first,
        // then oldest video packets if no audio packets remain.
        while self.current_bytes > self.max_bytes {
            let oldest_track = self
                .audio
                .iter()
                .filter_map(|(&track_id, q)| q.front().map(|p| (p.pts_us, track_id)))
                .min_by_key(|&(pts, _)| pts)
                .map(|(_, track_id)| track_id);

            if let Some(track_id) = oldest_track {
                if let Some(removed) = self.audio.get_mut(&track_id).and_then(|q| q.pop_front()) {
                    self.current_bytes = self.current_bytes.saturating_sub(removed.payload.len());
                }
            } else if self.video.len() > 1 {
                if let Some(removed) = self.video.pop_front() {
                    self.current_bytes = self.current_bytes.saturating_sub(removed.payload.len());
                }
                self.drop_leading_non_keyframes_if_another_kf_exists();
            } else {
                break;
            }
        }
    }
}

fn extract_annexb_sps_pps_from_packet(data: &[u8]) -> (Option<Vec<u8>>, Option<Vec<u8>>) {
    let mut starts: Vec<(usize, usize)> = Vec::new();
    let mut i = 0usize;

    while i + 2 < data.len() {
        if data[i] == 0x00 && data[i + 1] == 0x00 {
            if i + 3 < data.len() && data[i + 2] == 0x00 && data[i + 3] == 0x01 {
                starts.push((i, i + 4));
                i += 4;
                continue;
            } else if data[i + 2] == 0x01 {
                starts.push((i, i + 3));
                i += 3;
                continue;
            }
        }
        i += 1;
    }

    let mut sps: Option<Vec<u8>> = None;
    let mut pps: Option<Vec<u8>> = None;

    for idx in 0..starts.len() {
        let payload_start = starts[idx].1;
        let payload_end = if idx + 1 < starts.len() {
            starts[idx + 1].0
        } else {
            data.len()
        };
        if payload_start < payload_end {
            let nal = &data[payload_start..payload_end];
            match nal[0] & 0x1F {
                7 if sps.is_none() && nal.len() >= 4 => sps = Some(nal.to_vec()),
                8 if pps.is_none() => pps = Some(nal.to_vec()),
                _ => {}
            }
            if sps.is_some() && pps.is_some() {
                break;
            }
        }
    }

    (sps, pps)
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

    #[test]
    fn retains_cached_sps_pps_after_initial_keyframe_eviction() {
        let mut buf = RamRingBuffer::new(10, 10 * 1024 * 1024);

        let expected_sps = vec![0x67, 0x64, 0x00, 0x2A, 0xAC, 0xD9];
        let expected_pps = vec![0x68, 0xEB, 0xE3, 0xCB];

        let mut initial_idr = Vec::new();
        initial_idr.extend_from_slice(&[0, 0, 0, 1]);
        initial_idr.extend_from_slice(&expected_sps);
        initial_idr.extend_from_slice(&[0, 0, 1]);
        initial_idr.extend_from_slice(&expected_pps);
        initial_idr.extend_from_slice(&[0, 0, 0, 1, 0x65, 0x88, 0x84, 0x01]);

        buf.push_video(VideoPacket {
            pts_us: 0,
            dts_us: 0,
            is_keyframe: true,
            payload: initial_idr,
        });

        // Push 20s of subsequent IDR + P packets without SPS/PPS so the initial IDR is evicted.
        for sec in 1..=20u64 {
            buf.push_video(VideoPacket {
                pts_us: sec * 1_000_000,
                dts_us: sec * 1_000_000,
                is_keyframe: true,
                payload: vec![0, 0, 0, 1, 0x65, 0x88, 0x84, 0x02],
            });
            buf.push_video(VideoPacket {
                pts_us: sec * 1_000_000 + 500_000,
                dts_us: sec * 1_000_000 + 500_000,
                is_keyframe: false,
                payload: vec![0, 0, 0, 1, 0x41, 0x9A, 0x11],
            });
        }

        let snap = buf.snapshot(0, 20_000_000).expect("snapshot");
        assert!(snap.actual_start_us >= 10_000_000, "initial IDR should have been evicted");
        assert_eq!(snap.cached_sps.as_deref(), Some(expected_sps.as_slice()));
        assert_eq!(snap.cached_pps.as_deref(), Some(expected_pps.as_slice()));
        assert_eq!(
            buf.cached_headers(),
            (Some(expected_sps.as_slice()), Some(expected_pps.as_slice()))
        );

        buf.clear();
        assert_eq!(buf.cached_headers(), (None, None));
    }

    #[test]
    fn enforces_hard_byte_budget_when_video_stalls_and_audio_streams() {
        let mut buf = RamRingBuffer::new(30, 4096);
        buf.push_video(VideoPacket {
            pts_us: 0,
            dts_us: 0,
            is_keyframe: true,
            payload: vec![0xAA; 512],
        });

        for i in 0..200u64 {
            buf.push_audio(AudioPacket {
                track_id: (i % 2) as u8,
                pts_us: i * 100_000,
                payload: vec![0xBB; 256],
            });
            assert!(
                buf.current_bytes() <= 4096,
                "current_bytes {} exceeded max_bytes 4096 at step {i}",
                buf.current_bytes()
            );
        }
        assert_eq!(buf.video_packet_count(), 1);
    }

    #[test]
    fn cache_sps_pps_ignores_malformed_short_sps() {
        let mut buf = RamRingBuffer::new(10, 1024 * 1024);
        buf.cache_sps_pps(vec![0x67, 0x64, 0x00], vec![0x68, 0xEB]);
        assert_eq!(buf.cached_headers(), (None, None));

        // Short SPS inside Annex-B packet is also ignored.
        buf.push_video(VideoPacket {
            pts_us: 0,
            dts_us: 0,
            is_keyframe: true,
            payload: vec![0, 0, 0, 1, 0x67, 0x64, 0, 0, 0, 1, 0x68, 0xEB],
        });
        assert_eq!(buf.cached_headers().0, None);

        buf.cache_sps_pps(vec![0x67, 0x64, 0x00, 0x2A], vec![0x68, 0xEB]);
        assert!(buf.cached_headers().0.is_some());
        assert!(buf.cached_headers().1.is_some());
    }
}
