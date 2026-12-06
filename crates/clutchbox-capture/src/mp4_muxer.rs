use crate::annexb::{annexb_to_avcc, extract_h264_sps_pps};
use anyhow::{bail, Context, Result};
use bytes::Bytes;
use clutchbox_core::clip_meta::ClipMetadata;
use clutchbox_core::ring_buffer::ClipSnapshot;
use mp4::{
    AacConfig, AudioObjectType, AvcConfig, ChannelConfig, MediaConfig, Mp4Config, Mp4Sample,
    Mp4Writer, SampleFreqIndex, TrackConfig, TrackType,
};
use std::fs::{self, File};
use std::io::BufWriter;
use std::path::{Path, PathBuf};

const VIDEO_TIMESCALE: u32 = 90_000;
const AUDIO_TIMESCALE: u32 = 48_000;
const AAC_SAMPLES_PER_FRAME: u32 = 1024;

/// Muxes a keyframe-aligned H.264 Annex-B + multi-track AAC `ClipSnapshot` from RAM directly into a
/// standards-compliant `.mp4` (zero re-encoding) and writes its companion `.json` sidecar file.
///
/// Track layout inside the MP4:
/// - Track 1: H.264 Video
/// - Track 2..N: Discrete AAC-LC 48 kHz Stereo audio tracks (sorted by `track_id`: 0=Game, 1=Comms, 2=Mic)
pub fn write_h264_mp4_and_sidecar(
    mp4_path: &Path,
    snapshot: &ClipSnapshot,
    width: u32,
    height: u32,
    fps: u32,
    audio_bitrate_bps: u32,
    metadata: &ClipMetadata,
) -> Result<(PathBuf, PathBuf)> {
    if snapshot.video_packets.is_empty() {
        bail!("cannot export clip: snapshot contains no video packets");
    }

    let (sps, pps) = extract_h264_sps_pps(snapshot.video_packets.iter().map(|p| p.payload.as_slice()))
        .context("H.264 SPS/PPS headers not found in snapshot packets")?;

    if let Some(parent) = mp4_path.parent() {
        fs::create_dir_all(parent)?;
    }

    let file = File::create(mp4_path)
        .with_context(|| format!("failed to create MP4 file {}", mp4_path.display()))?;
    let writer_buf = BufWriter::new(file);

    let mp4_config = Mp4Config {
        major_brand: str::parse("isom").expect("valid FourCC"),
        minor_version: 512,
        compatible_brands: vec![
            str::parse("isom").expect("valid FourCC"),
            str::parse("iso2").expect("valid FourCC"),
            str::parse("avc1").expect("valid FourCC"),
            str::parse("mp41").expect("valid FourCC"),
        ],
        timescale: 1000,
    };

    let mut mp4_writer = Mp4Writer::write_start(writer_buf, &mp4_config)?;
    mp4_writer.add_track(&TrackConfig {
        track_type: TrackType::Video,
        timescale: VIDEO_TIMESCALE,
        language: "und".to_string(),
        media_conf: MediaConfig::AvcConfig(AvcConfig {
            width: width as u16,
            height: height as u16,
            seq_param_set: sps,
            pic_param_set: pps,
        }),
    })?;

    // Register one discrete MP4 audio track per populated audio stream in deterministic order.
    let mut sorted_audio_ids: Vec<u8> = snapshot
        .audio_tracks
        .iter()
        .filter(|(_, pkts)| !pkts.is_empty())
        .map(|(&id, _)| id)
        .collect();
    sorted_audio_ids.sort_unstable();

    let mut mp4_audio_track_map: Vec<(u8, u32)> = Vec::new();
    for (idx, &ring_track_id) in sorted_audio_ids.iter().enumerate() {
        let mp4_track_id = (idx as u32) + 2; // Track 1 is video
        mp4_writer.add_track(&TrackConfig {
            track_type: TrackType::Audio,
            timescale: AUDIO_TIMESCALE,
            language: "und".to_string(),
            media_conf: MediaConfig::AacConfig(AacConfig {
                bitrate: audio_bitrate_bps.clamp(64_000, 320_000),
                profile: AudioObjectType::AacLowComplexity,
                freq_index: SampleFreqIndex::Freq48000,
                chan_conf: ChannelConfig::Stereo,
            }),
        })?;
        mp4_audio_track_map.push((ring_track_id, mp4_track_id));
    }

    let default_frame_ticks = (VIDEO_TIMESCALE / fps.max(1)).max(1);
    let base_pts_us = snapshot.video_packets[0].pts_us;

    let mut written_video_samples = 0usize;
    for idx in 0..snapshot.video_packets.len() {
        let pkt = &snapshot.video_packets[idx];
        let avcc = annexb_to_avcc(&pkt.payload);
        if avcc.is_empty() {
            continue;
        }

        let rel_us = pkt.pts_us.saturating_sub(base_pts_us);
        let start_time = us_to_ticks(rel_us, VIDEO_TIMESCALE);

        let duration = if idx + 1 < snapshot.video_packets.len() {
            let next_rel_us = snapshot.video_packets[idx + 1]
                .pts_us
                .saturating_sub(base_pts_us);
            let next_ticks = us_to_ticks(next_rel_us, VIDEO_TIMESCALE);
            next_ticks
                .saturating_sub(start_time)
                .clamp(1, u64::from(VIDEO_TIMESCALE) * 2) as u32
        } else {
            default_frame_ticks
        };

        let sample = Mp4Sample {
            start_time,
            duration,
            rendering_offset: 0,
            is_sync: pkt.is_keyframe,
            bytes: Bytes::from(avcc),
        };
        mp4_writer.write_sample(1, &sample)?;
        written_video_samples += 1;
    }

    if written_video_samples == 0 {
        bail!("snapshot contained no video slice NALs after AVCC conversion");
    }

    // Write each discrete AAC audio track.
    for (ring_track_id, mp4_track_id) in mp4_audio_track_map {
        if let Some(packets) = snapshot.audio_tracks.get(&ring_track_id) {
            let mut running_ticks: u64 = 0;
            for pkt in packets {
                if pkt.payload.is_empty() {
                    continue;
                }
                let sample = Mp4Sample {
                    start_time: running_ticks,
                    duration: AAC_SAMPLES_PER_FRAME,
                    rendering_offset: 0,
                    is_sync: true,
                    bytes: Bytes::copy_from_slice(&pkt.payload),
                };
                mp4_writer.write_sample(mp4_track_id, &sample)?;
                running_ticks = running_ticks.saturating_add(u64::from(AAC_SAMPLES_PER_FRAME));
            }
        }
    }

    mp4_writer.write_end()?;

    let sidecar_path = mp4_path.with_extension("json");
    metadata.save_json(&sidecar_path)?;

    Ok((mp4_path.to_path_buf(), sidecar_path))
}

fn us_to_ticks(us: u64, timescale: u32) -> u64 {
    ((u128::from(us) * u128::from(timescale)) / 1_000_000) as u64
}

#[cfg(test)]
mod tests {
    use super::*;
    use clutchbox_core::clip_meta::{AudioTrackMeta, ClipMarker};
    use clutchbox_core::events::{EventKind, GameKind};
    use clutchbox_core::ring_buffer::{AudioPacket, VideoPacket};
    use mp4::Mp4Reader;
    use std::collections::HashMap;
    use std::io::BufReader;

    #[test]
    fn muxes_valid_4track_mp4_video_plus_3_discrete_aac_tracks() {
        let mut idr_frame = Vec::new();
        idr_frame.extend_from_slice(&[0, 0, 0, 1, 0x67, 0x64, 0x00, 0x2A, 0xAC, 0xD9]);
        idr_frame.extend_from_slice(&[0, 0, 0, 1, 0x68, 0xEB, 0xE3, 0xCB]);
        idr_frame.extend_from_slice(&[0, 0, 0, 1, 0x65, 0x88, 0x84, 0x01, 0x02, 0x03]);

        let p_frame = vec![0, 0, 0, 1, 0x41, 0x9A, 0x11, 0x22, 0x33];

        let mut audio_tracks = HashMap::new();
        for track_id in [0u8, 1u8, 2u8] {
            audio_tracks.insert(
                track_id,
                vec![
                    AudioPacket {
                        track_id,
                        pts_us: 1_000_000,
                        payload: vec![0x21, 0x10, 0x04, 0x60, 0x8C, 0x1C],
                    },
                    AudioPacket {
                        track_id,
                        pts_us: 1_021_333,
                        payload: vec![0x21, 0x10, 0x04, 0x60, 0x8C, 0x1C],
                    },
                ],
            );
        }

        let snapshot = ClipSnapshot {
            actual_start_us: 1_000_000,
            actual_end_us: 1_033_333,
            video_packets: vec![
                VideoPacket {
                    pts_us: 1_000_000,
                    dts_us: 1_000_000,
                    is_keyframe: true,
                    payload: idr_frame,
                },
                VideoPacket {
                    pts_us: 1_016_667,
                    dts_us: 1_016_667,
                    is_keyframe: false,
                    payload: p_frame.clone(),
                },
                VideoPacket {
                    pts_us: 1_033_333,
                    dts_us: 1_033_333,
                    is_keyframe: false,
                    payload: p_frame,
                },
            ],
            audio_tracks,
        };

        let meta = ClipMetadata {
            version: 1,
            game: GameKind::Cs2,
            primary_tag: "3k".into(),
            created_at: chrono::Utc::now(),
            duration_ms: 33,
            width: 1920,
            height: 1080,
            fps: 60,
            codec: "H.264".into(),
            audio_tracks: vec![
                AudioTrackMeta {
                    track_index: 0,
                    name: "Game".into(),
                    source: "cs2.exe".into(),
                },
                AudioTrackMeta {
                    track_index: 1,
                    name: "Comms".into(),
                    source: "Discord.exe".into(),
                },
                AudioTrackMeta {
                    track_index: 2,
                    name: "Microphone".into(),
                    source: "Default Mic".into(),
                },
            ],
            markers: vec![ClipMarker {
                offset_ms: 16,
                kind: EventKind::Cs2TripleKill,
                label: "3K".into(),
                detail: Some("AK-47".into()),
            }],
        };

        let tmp_dir = std::env::temp_dir().join(format!("clutchbox_mp4_test_{}", std::process::id()));
        let mp4_path = tmp_dir.join("test_4track.mp4");
        let (written_mp4, written_json) =
            write_h264_mp4_and_sidecar(&mp4_path, &snapshot, 1920, 1080, 60, 192_000, &meta)
                .expect("write 4-track mp4");

        let f = File::open(&written_mp4).expect("open mp4");
        let size = f.metadata().unwrap().len();
        let reader = Mp4Reader::read_header(BufReader::new(f), size).expect("valid mp4 header");
        assert_eq!(reader.tracks().len(), 4); // 1 H.264 video + 3 discrete AAC tracks!
        assert_eq!(reader.sample_count(1).unwrap(), 3);
        assert_eq!(reader.sample_count(2).unwrap(), 2);
        assert_eq!(reader.sample_count(3).unwrap(), 2);
        assert_eq!(reader.sample_count(4).unwrap(), 2);

        let loaded_meta = ClipMetadata::load_json(&written_json).expect("load sidecar");
        assert_eq!(loaded_meta.audio_tracks.len(), 3);

        let _ = fs::remove_dir_all(&tmp_dir);
    }
}
