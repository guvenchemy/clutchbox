use crate::annexb::{annexb_to_avcc, h264_nal_type, split_annexb_nals};
use anyhow::{bail, Context, Result};
use bytes::Bytes;
use clutchbox_core::clip_meta::{AudioTrackMeta, ClipMetadata};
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
const AAC_SILENCE_48KHZ_STEREO: [u8; 6] = [0x21, 0x10, 0x04, 0x60, 0x8C, 0x1C];
const AUDIO_GAP_TOLERANCE_TICKS: u64 = AAC_SAMPLES_PER_FRAME as u64;
const MAX_SILENCE_PAD_FRAMES_PER_GAP: usize = 14_062;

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

    let (packet_sps, packet_pps) =
        extract_packet_sps_pps(snapshot.video_packets.iter().map(|p| p.payload.as_slice()));
    let sps = packet_sps
        .or_else(|| snapshot.cached_sps.clone().filter(|v| !v.is_empty()))
        .context("H.264 SPS header not found in snapshot packets or cache")?;
    let pps = packet_pps
        .or_else(|| snapshot.cached_pps.clone().filter(|v| !v.is_empty()))
        .context("H.264 PPS header not found in snapshot packets or cache")?;

    if sps.len() < 4 {
        bail!("invalid H.264 SPS header (< 4 bytes)");
    }

    if let Some(parent) = mp4_path.parent() {
        fs::create_dir_all(parent)?;
    }

    let tmp_mp4_path = mp4_path.with_extension("mp4.tmp");
    let mp4_audio_track_map = match write_mp4_to_path(
        &tmp_mp4_path,
        snapshot,
        width,
        height,
        fps,
        audio_bitrate_bps,
        sps,
        pps,
    ) {
        Ok(map) => map,
        Err(err) => {
            let _ = fs::remove_file(&tmp_mp4_path);
            return Err(err);
        }
    };

    if let Err(err) = fs::rename(&tmp_mp4_path, mp4_path) {
        let _ = fs::remove_file(&tmp_mp4_path);
        return Err(err).with_context(|| {
            format!(
                "failed to finalize MP4 file {} -> {}",
                tmp_mp4_path.display(),
                mp4_path.display()
            )
        });
    }

    let mut final_meta = metadata.clone();
    final_meta.audio_tracks = mp4_audio_track_map
        .iter()
        .enumerate()
        .map(|(pos, &(ring_track_id, _mp4_track_id))| {
            let existing = metadata
                .audio_tracks
                .iter()
                .find(|t| t.track_index == ring_track_id);
            let (default_name, default_source) = match ring_track_id {
                crate::audio::TRACK_GAME => ("Game", "System Loopback"),
                crate::audio::TRACK_COMMS => ("Comms", "Comms"),
                crate::audio::TRACK_MIC => ("Microphone", "Default Microphone"),
                _ => ("Audio", "Unknown"),
            };
            AudioTrackMeta {
                track_index: ring_track_id,
                stream_index: Some(pos as u8),
                name: existing
                    .map(|t| t.name.clone())
                    .unwrap_or_else(|| default_name.to_string()),
                source: existing
                    .map(|t| t.source.clone())
                    .unwrap_or_else(|| default_source.to_string()),
            }
        })
        .collect();

    let sidecar_path = mp4_path.with_extension("json");
    let tmp_sidecar_path = mp4_path.with_extension("json.tmp");
    if let Err(err) = final_meta.save_json(&tmp_sidecar_path) {
        let _ = fs::remove_file(&tmp_sidecar_path);
        return Err(err).context("failed to write temporary sidecar JSON");
    }
    if let Err(err) = fs::rename(&tmp_sidecar_path, &sidecar_path) {
        let _ = fs::remove_file(&tmp_sidecar_path);
        return Err(err).with_context(|| {
            format!(
                "failed to finalize sidecar JSON {} -> {}",
                tmp_sidecar_path.display(),
                sidecar_path.display()
            )
        });
    }

    Ok((mp4_path.to_path_buf(), sidecar_path))
}

#[allow(clippy::too_many_arguments)]
fn write_mp4_to_path(
    target_path: &Path,
    snapshot: &ClipSnapshot,
    width: u32,
    height: u32,
    fps: u32,
    audio_bitrate_bps: u32,
    sps: Vec<u8>,
    pps: Vec<u8>,
) -> Result<Vec<(u8, u32)>> {
    let non_empty_video: Vec<(u64, bool, Vec<u8>)> = snapshot
        .video_packets
        .iter()
        .filter_map(|pkt| {
            let avcc = annexb_to_avcc(&pkt.payload);
            if avcc.is_empty() {
                None
            } else {
                Some((pkt.pts_us, pkt.is_keyframe, avcc))
            }
        })
        .collect();

    if non_empty_video.is_empty() {
        bail!("snapshot contained no video slice NALs after AVCC conversion");
    }

    let file = File::create(target_path)
        .with_context(|| format!("failed to create MP4 file {}", target_path.display()))?;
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

    let default_frame_ticks = (VIDEO_TIMESCALE / fps.max(1)).max(1);
    let base_pts_us = non_empty_video[0].0;

    // Register one discrete MP4 audio track per stream that has at least one in-window packet.
    let mut sorted_audio_ids: Vec<u8> = snapshot
        .audio_tracks
        .iter()
        .filter(|(_, pkts)| {
            pkts.iter()
                .any(|p| !p.payload.is_empty() && p.pts_us.saturating_add(21_333) >= base_pts_us)
        })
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

    let mut video_iter = non_empty_video.into_iter().peekable();
    while let Some((pts_us, is_keyframe, avcc)) = video_iter.next() {
        let rel_us = pts_us.saturating_sub(base_pts_us);
        let start_time = us_to_ticks(rel_us, VIDEO_TIMESCALE);

        let duration = if let Some(&(next_pts_us, _, _)) = video_iter.peek() {
            let next_rel_us = next_pts_us.saturating_sub(base_pts_us);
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
            is_sync: is_keyframe,
            bytes: Bytes::from(avcc),
        };
        mp4_writer.write_sample(1, &sample)?;
    }

    // Write each discrete AAC audio track with timestamp alignment & silence gap padding.
    let frame_ticks = u64::from(AAC_SAMPLES_PER_FRAME);
    let silence_bytes = Bytes::from_static(&AAC_SILENCE_48KHZ_STEREO);
    for &(ring_track_id, mp4_track_id) in &mp4_audio_track_map {
        if let Some(packets) = snapshot.audio_tracks.get(&ring_track_id) {
            let mut sorted_packets: Vec<&_> = packets.iter().collect();
            sorted_packets.sort_by_key(|p| p.pts_us);

            let mut running_ticks: u64 = 0;
            for pkt in sorted_packets {
                if pkt.payload.is_empty() {
                    continue;
                }
                if pkt.pts_us.saturating_add(21_333) < base_pts_us {
                    continue;
                }

                let rel_us = pkt.pts_us.saturating_sub(base_pts_us);
                let target_ticks = us_to_ticks(rel_us, AUDIO_TIMESCALE);
                if target_ticks > running_ticks.saturating_add(AUDIO_GAP_TOLERANCE_TICKS) {
                    let gap_ticks = target_ticks - running_ticks;
                    let pad_frames = (gap_ticks.saturating_add(frame_ticks / 2) / frame_ticks)
                        .min(MAX_SILENCE_PAD_FRAMES_PER_GAP as u64)
                        as usize;

                    for _ in 0..pad_frames {
                        let silence_sample = Mp4Sample {
                            start_time: running_ticks,
                            duration: AAC_SAMPLES_PER_FRAME,
                            rendering_offset: 0,
                            is_sync: true,
                            bytes: silence_bytes.clone(),
                        };
                        mp4_writer.write_sample(mp4_track_id, &silence_sample)?;
                        running_ticks = running_ticks.saturating_add(frame_ticks);
                    }
                }

                let sample = Mp4Sample {
                    start_time: running_ticks,
                    duration: AAC_SAMPLES_PER_FRAME,
                    rendering_offset: 0,
                    is_sync: true,
                    bytes: Bytes::copy_from_slice(&pkt.payload),
                };
                mp4_writer.write_sample(mp4_track_id, &sample)?;
                running_ticks = running_ticks.saturating_add(frame_ticks);
            }
        }
    }

    mp4_writer.write_end()?;
    Ok(mp4_audio_track_map)
}

fn extract_packet_sps_pps<'a, I>(packets: I) -> (Option<Vec<u8>>, Option<Vec<u8>>)
where
    I: IntoIterator<Item = &'a [u8]>,
{
    let mut sps: Option<Vec<u8>> = None;
    let mut pps: Option<Vec<u8>> = None;

    for pkt in packets {
        for nal in split_annexb_nals(pkt) {
            match h264_nal_type(nal) {
                Some(7) if sps.is_none() => sps = Some(nal.to_vec()),
                Some(8) if pps.is_none() => pps = Some(nal.to_vec()),
                _ => {}
            }
            if sps.is_some() && pps.is_some() {
                return (sps, pps);
            }
        }
    }

    (sps, pps)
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
            cached_sps: None,
            cached_pps: None,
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
                    stream_index: None,
                    name: "Game".into(),
                    source: "cs2.exe".into(),
                },
                AudioTrackMeta {
                    track_index: 1,
                    stream_index: None,
                    name: "Comms".into(),
                    source: "Discord.exe".into(),
                },
                AudioTrackMeta {
                    track_index: 2,
                    stream_index: None,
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
            title: None,
            favorite: false,
            map_name: None,
            champion: None,
            weapons: Vec::new(),
            match_info: None,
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

    fn test_metadata() -> ClipMetadata {
        ClipMetadata {
            version: 1,
            game: GameKind::Cs2,
            primary_tag: "test".into(),
            created_at: chrono::Utc::now(),
            duration_ms: 1000,
            width: 1920,
            height: 1080,
            fps: 60,
            codec: "H.264".into(),
            audio_tracks: vec![AudioTrackMeta {
                track_index: 1,
                stream_index: None,
                name: "Comms".into(),
                source: "Discord.exe".into(),
            }],
            markers: Vec::new(),
            title: None,
            favorite: false,
            map_name: None,
            champion: None,
            weapons: Vec::new(),
            match_info: None,
        }
    }

    #[test]
    fn muxes_valid_mp4_using_cached_sps_pps_when_packets_omit_headers() {
        let idr_slice_only = vec![0, 0, 0, 1, 0x65, 0x88, 0x84, 0x01, 0x02, 0x03];
        let p_frame = vec![0, 0, 0, 1, 0x41, 0x9A, 0x11, 0x22, 0x33];

        let snapshot = ClipSnapshot {
            actual_start_us: 1_000_000,
            actual_end_us: 1_016_667,
            video_packets: vec![
                VideoPacket {
                    pts_us: 1_000_000,
                    dts_us: 1_000_000,
                    is_keyframe: true,
                    payload: idr_slice_only,
                },
                VideoPacket {
                    pts_us: 1_016_667,
                    dts_us: 1_016_667,
                    is_keyframe: false,
                    payload: p_frame,
                },
            ],
            audio_tracks: HashMap::new(),
            cached_sps: Some(vec![0x67, 0x64, 0x00, 0x2A, 0xAC, 0xD9]),
            cached_pps: Some(vec![0x68, 0xEB, 0xE3, 0xCB]),
        };

        let tmp_dir = std::env::temp_dir().join(format!(
            "clutchbox_mp4_cached_headers_test_{}",
            std::process::id()
        ));
        let mp4_path = tmp_dir.join("cached_headers.mp4");
        let (written_mp4, _) = write_h264_mp4_and_sidecar(
            &mp4_path,
            &snapshot,
            1920,
            1080,
            60,
            192_000,
            &test_metadata(),
        )
        .expect("mux with cached SPS/PPS");

        let f = File::open(&written_mp4).expect("open mp4");
        let size = f.metadata().unwrap().len();
        let reader = Mp4Reader::read_header(BufReader::new(f), size).expect("valid mp4 header");
        assert_eq!(reader.tracks().len(), 1);
        assert_eq!(reader.sample_count(1).unwrap(), 2);

        let _ = fs::remove_dir_all(&tmp_dir);
    }

    #[test]
    fn pads_leading_offset_and_mid_clip_silence_gap_for_av_sync() {
        let mut idr_frame = Vec::new();
        idr_frame.extend_from_slice(&[0, 0, 0, 1, 0x67, 0x64, 0x00, 0x2A, 0xAC, 0xD9]);
        idr_frame.extend_from_slice(&[0, 0, 0, 1, 0x68, 0xEB, 0xE3, 0xCB]);
        idr_frame.extend_from_slice(&[0, 0, 0, 1, 0x65, 0x88, 0x84, 0x01, 0x02, 0x03]);
        let p_frame = vec![0, 0, 0, 1, 0x41, 0x9A, 0x11, 0x22, 0x33];

        let mut audio_tracks = HashMap::new();
        audio_tracks.insert(
            1u8,
            vec![
                AudioPacket {
                    track_id: 1,
                    pts_us: 11_000_000, // 1.0s leading offset after video start (10.0s)
                    payload: AAC_SILENCE_48KHZ_STEREO.to_vec(),
                },
                AudioPacket {
                    track_id: 1,
                    pts_us: 13_000_000, // ~2.0s mid-clip gap
                    payload: AAC_SILENCE_48KHZ_STEREO.to_vec(),
                },
            ],
        );

        let snapshot = ClipSnapshot {
            actual_start_us: 10_000_000,
            actual_end_us: 13_000_000,
            video_packets: vec![
                VideoPacket {
                    pts_us: 10_000_000,
                    dts_us: 10_000_000,
                    is_keyframe: true,
                    payload: idr_frame,
                },
                VideoPacket {
                    pts_us: 11_500_000,
                    dts_us: 11_500_000,
                    is_keyframe: false,
                    payload: p_frame.clone(),
                },
                VideoPacket {
                    pts_us: 13_000_000,
                    dts_us: 13_000_000,
                    is_keyframe: false,
                    payload: p_frame,
                },
            ],
            audio_tracks,
            cached_sps: None,
            cached_pps: None,
        };

        let tmp_dir = std::env::temp_dir().join(format!(
            "clutchbox_mp4_av_sync_test_{}",
            std::process::id()
        ));
        let mp4_path = tmp_dir.join("av_sync.mp4");
        let (written_mp4, _) = write_h264_mp4_and_sidecar(
            &mp4_path,
            &snapshot,
            1920,
            1080,
            60,
            192_000,
            &test_metadata(),
        )
        .expect("mux with av sync silence padding");

        let f = File::open(&written_mp4).expect("open mp4");
        let size = f.metadata().unwrap().len();
        let reader = Mp4Reader::read_header(BufReader::new(f), size).expect("valid mp4 header");
        assert_eq!(reader.tracks().len(), 2);
        let audio_samples = reader.sample_count(2).unwrap();
        assert!(
            (140..=145).contains(&audio_samples),
            "expected ~142 padded AAC samples for 3.0s span, got {audio_samples}"
        );

        let _ = fs::remove_dir_all(&tmp_dir);
    }

    #[test]
    fn rejects_short_sps_without_creating_files() {
        let idr_slice_only = vec![0, 0, 0, 1, 0x65, 0x88, 0x84, 0x01, 0x02, 0x03];
        let snapshot = ClipSnapshot {
            actual_start_us: 1_000_000,
            actual_end_us: 1_016_667,
            video_packets: vec![VideoPacket {
                pts_us: 1_000_000,
                dts_us: 1_000_000,
                is_keyframe: true,
                payload: idr_slice_only,
            }],
            audio_tracks: HashMap::new(),
            cached_sps: Some(vec![0x67, 0x64, 0x00]), // < 4 bytes
            cached_pps: Some(vec![0x68, 0xEB, 0xE3, 0xCB]),
        };

        let tmp_dir = std::env::temp_dir().join(format!(
            "clutchbox_mp4_short_sps_test_{}",
            std::process::id()
        ));
        let mp4_path = tmp_dir.join("short_sps.mp4");
        let tmp_mp4_path = mp4_path.with_extension("mp4.tmp");

        let res = write_h264_mp4_and_sidecar(
            &mp4_path,
            &snapshot,
            1920,
            1080,
            60,
            192_000,
            &test_metadata(),
        );
        assert!(res.is_err(), "short SPS (< 4 bytes) must return Err");
        assert!(!mp4_path.exists(), "mp4 file must not exist on short SPS error");
        assert!(!tmp_mp4_path.exists(), "tmp mp4 file must not exist on short SPS error");

        let _ = fs::remove_dir_all(&tmp_dir);
    }

    #[test]
    fn syncs_sidecar_stream_index_when_game_and_comms_tracks_missing() {
        let mut idr_frame = Vec::new();
        idr_frame.extend_from_slice(&[0, 0, 0, 1, 0x67, 0x64, 0x00, 0x2A, 0xAC, 0xD9]);
        idr_frame.extend_from_slice(&[0, 0, 0, 1, 0x68, 0xEB, 0xE3, 0xCB]);
        idr_frame.extend_from_slice(&[0, 0, 0, 1, 0x65, 0x88, 0x84, 0x01, 0x02, 0x03]);
        let p_frame = vec![0, 0, 0, 1, 0x41, 0x9A, 0x11, 0x22, 0x33];

        // Only Mic (track_id = 2) is present; Game (0) and Comms (1) have no packets.
        let mut audio_tracks = HashMap::new();
        audio_tracks.insert(
            2u8,
            vec![AudioPacket {
                track_id: 2,
                pts_us: 1_000_000,
                payload: AAC_SILENCE_48KHZ_STEREO.to_vec(),
            }],
        );

        let snapshot = ClipSnapshot {
            actual_start_us: 1_000_000,
            actual_end_us: 1_016_667,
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
                    payload: p_frame,
                },
            ],
            audio_tracks,
            cached_sps: None,
            cached_pps: None,
        };

        let mut meta = test_metadata();
        meta.audio_tracks = vec![
            AudioTrackMeta {
                track_index: 0,
                stream_index: None,
                name: "Game".into(),
                source: "cs2.exe".into(),
            },
            AudioTrackMeta {
                track_index: 1,
                stream_index: None,
                name: "Comms".into(),
                source: "Discord.exe".into(),
            },
            AudioTrackMeta {
                track_index: 2,
                stream_index: None,
                name: "Microphone".into(),
                source: "Blue Yeti".into(),
            },
        ];

        let tmp_dir = std::env::temp_dir().join(format!(
            "clutchbox_mp4_stream_index_test_{}",
            std::process::id()
        ));
        let mp4_path = tmp_dir.join("mic_only.mp4");
        let (_, written_json) = write_h264_mp4_and_sidecar(
            &mp4_path,
            &snapshot,
            1920,
            1080,
            60,
            192_000,
            &meta,
        )
        .expect("mux mic-only mp4");

        let loaded = ClipMetadata::load_json(&written_json).expect("load sidecar");
        assert_eq!(loaded.audio_tracks.len(), 1);
        assert_eq!(loaded.audio_tracks[0].track_index, 2);
        assert_eq!(loaded.audio_tracks[0].stream_index, Some(0));
        assert_eq!(loaded.audio_tracks[0].name, "Microphone");
        assert_eq!(loaded.audio_tracks[0].source, "Blue Yeti");

        let _ = fs::remove_dir_all(&tmp_dir);
    }
}
