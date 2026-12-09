use crate::library::resolve_clip_path;
use anyhow::{bail, Context, Result};
use chrono::Utc;
use clutchbox_core::clip_meta::AudioTrackMeta;
use serde::{Deserialize, Serialize};
use std::fmt::Write as _;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AudioMixTrack {
    pub track_index: u8,
    #[serde(default)]
    pub stream_index: Option<u8>,
    pub gain: f32,
    pub muted: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TrimExportRequest {
    pub clip_id: String,
    pub start_secs: f64,
    pub end_secs: f64,
    pub tracks: Vec<AudioMixTrack>,
    pub reencode_video: bool,
    pub output_name: Option<String>,
    #[serde(default)]
    pub target_max_mb: Option<f64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TrimExportResult {
    pub output_path: String,
    pub size_bytes: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PreviewAudioTrack {
    pub track_index: u8,
    pub stream_index: u8,
    pub name: String,
    pub filename: String,
}

fn ffmpeg_command(ffmpeg: &Path) -> Command {
    #[allow(unused_mut)]
    let mut cmd = Command::new(ffmpeg);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    cmd
}

/// Locates `ffmpeg` next to the running executable first, then falls back to `PATH`.
pub fn find_ffmpeg() -> Option<PathBuf> {
    let exe_name = if cfg!(windows) {
        "ffmpeg.exe"
    } else {
        "ffmpeg"
    };

    if let Ok(current_exe) = std::env::current_exe() {
        if let Some(dir) = current_exe.parent() {
            let candidate = dir.join(exe_name);
            if candidate.is_file() {
                return Some(candidate);
            }
        }
    }

    if let Some(path_var) = std::env::var_os("PATH") {
        for dir in std::env::split_paths(&path_var) {
            let candidate = dir.join(exe_name);
            if candidate.is_file() {
                return Some(candidate);
            }
        }
    }

    None
}

/// Builds the `ffmpeg` CLI argument list for trimming and optionally mixing multi-track audio.
pub fn build_ffmpeg_trim_mix_args(
    input: &Path,
    output: &Path,
    req: &TrimExportRequest,
) -> Result<Vec<String>> {
    if !req.start_secs.is_finite()
        || !req.end_secs.is_finite()
        || req.start_secs < 0.0
        || req.end_secs <= req.start_secs
    {
        bail!(
            "invalid trim time range: start={} end={}",
            req.start_secs,
            req.end_secs
        );
    }

    let mut args = vec![
        "-y".to_string(),
        "-ss".to_string(),
        format!("{:.3}", req.start_secs),
        "-to".to_string(),
        format!("{:.3}", req.end_secs),
        "-i".to_string(),
        input.to_string_lossy().into_owned(),
        "-map".to_string(),
        "0:v:0".to_string(),
    ];

    let active: Vec<&AudioMixTrack> = req
        .tracks
        .iter()
        .filter(|t| !t.muted && t.gain.is_finite() && t.gain > 0.001)
        .collect();

    let budget_audio_kbps = if let Some(raw_mb) = req.target_max_mb {
        if !raw_mb.is_finite() || raw_mb <= 0.5 {
            bail!("invalid target_max_mb: {raw_mb}");
        }
        let max_mb = raw_mb.clamp(1.0, 500.0);
        let duration = (req.end_secs - req.start_secs).max(0.5);
        let has_audio = req.tracks.is_empty() || !active.is_empty();
        let audio_kbps: u32 = if !has_audio {
            0
        } else if max_mb <= 10.5 && duration >= 150.0 {
            64
        } else if max_mb <= 10.5 && duration >= 40.0 {
            96
        } else {
            128
        };

        let total_kbps = (max_mb * 0.94 * 8192.0) / duration;
        let video_kbps = (total_kbps - f64::from(audio_kbps))
            .clamp(120.0, 25_000.0)
            .round() as u32;
        let maxrate_kbps = ((video_kbps as f64) * 1.2).round() as u32;
        let bufsize_kbps = video_kbps.saturating_mul(2);

        args.extend([
            "-c:v".to_string(),
            "libx264".to_string(),
            "-preset".to_string(),
            "fast".to_string(),
            "-b:v".to_string(),
            format!("{video_kbps}k"),
            "-maxrate".to_string(),
            format!("{maxrate_kbps}k"),
            "-bufsize".to_string(),
            format!("{bufsize_kbps}k"),
            "-pix_fmt".to_string(),
            "yuv420p".to_string(),
        ]);

        if video_kbps < 500 && duration >= 30.0 {
            args.extend([
                "-vf".to_string(),
                "scale=-2:min(480\\,ih)".to_string(),
            ]);
        } else if video_kbps < 1400 && duration >= 30.0 {
            args.extend([
                "-vf".to_string(),
                "scale=-2:min(720\\,ih)".to_string(),
            ]);
        }

        Some(audio_kbps)
    } else {
        if req.reencode_video {
            args.extend([
                "-c:v".to_string(),
                "libx264".to_string(),
                "-preset".to_string(),
                "veryfast".to_string(),
                "-crf".to_string(),
                "18".to_string(),
                "-pix_fmt".to_string(),
                "yuv420p".to_string(),
            ]);
        } else {
            args.extend(["-c:v".to_string(), "copy".to_string()]);
        }
        None
    };

    if req.tracks.is_empty() {
        if let Some(audio_kbps) = budget_audio_kbps {
            args.extend([
                "-map".to_string(),
                "0:a:0?".to_string(),
                "-c:a".to_string(),
                "aac".to_string(),
                "-b:a".to_string(),
                format!("{audio_kbps}k"),
            ]);
        } else {
            args.extend([
                "-map".to_string(),
                "0:a?".to_string(),
                "-c:a".to_string(),
                "copy".to_string(),
            ]);
        }
    } else {
        let audio_bitrate = format!("{}k", budget_audio_kbps.unwrap_or(192));

        match active.len() {
            0 => {
                args.push("-an".to_string());
            }
            1 => {
                let t = active[0];
                let sidx = t.stream_index.unwrap_or(t.track_index);
                let filter = format!("[0:a:{sidx}]volume={:.3}[aout]", t.gain);
                args.extend([
                    "-filter_complex".to_string(),
                    filter,
                    "-map".to_string(),
                    "[aout]".to_string(),
                    "-c:a".to_string(),
                    "aac".to_string(),
                    "-b:a".to_string(),
                    audio_bitrate,
                ]);
            }
            n => {
                let mut filter = String::new();
                let mut mix_inputs = String::new();
                for (k, t) in active.iter().enumerate() {
                    let sidx = t.stream_index.unwrap_or(t.track_index);
                    let _ = write!(filter, "[0:a:{sidx}]volume={:.3}[a{k}];", t.gain);
                    let _ = write!(mix_inputs, "[a{k}]");
                }
                let _ = write!(
                    filter,
                    "{mix_inputs}amix=inputs={n}:duration=longest:normalize=0[aout]"
                );

                args.extend([
                    "-filter_complex".to_string(),
                    filter,
                    "-map".to_string(),
                    "[aout]".to_string(),
                    "-c:a".to_string(),
                    "aac".to_string(),
                    "-b:a".to_string(),
                    audio_bitrate,
                ]);
            }
        }
    }

    args.extend([
        "-movflags".to_string(),
        "+faststart".to_string(),
        output.to_string_lossy().into_owned(),
    ]);

    Ok(args)
}

/// Safely resolves the source clip, trims/mixes it via `ffmpeg`, and writes into `clips_dir/Exports/`.
pub fn export_trimmed_clip(clips_dir: &Path, req: &TrimExportRequest) -> Result<TrimExportResult> {
    let input_path = resolve_clip_path(clips_dir, &req.clip_id)?;
    let ffmpeg = find_ffmpeg()
        .context("ffmpeg executable not found next to app binary or on PATH")?;

    let exports_dir = clips_dir.join("Exports");
    fs::create_dir_all(&exports_dir)
        .with_context(|| format!("failed to create Exports directory {}", exports_dir.display()))?;

    let filename = build_export_filename(&input_path, req.output_name.as_deref());
    let output_path = exports_dir.join(&filename);

    let args = build_ffmpeg_trim_mix_args(&input_path, &output_path, req)?;
    let output = ffmpeg_command(&ffmpeg)
        .args(&args)
        .output()
        .with_context(|| format!("failed to invoke ffmpeg at {}", ffmpeg.display()))?;

    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        bail!("ffmpeg trim/export failed ({}): {}", output.status, stderr.trim());
    }

    let size_bytes = fs::metadata(&output_path)
        .with_context(|| format!("exported file missing at {}", output_path.display()))?
        .len();

    Ok(TrimExportResult {
        output_path: output_path.to_string_lossy().into_owned(),
        size_bytes,
    })
}

/// Extracts each discrete audio track of a clip into `cache_dir` as `.m4a` files for synchronized
/// multi-track playback in the viewer. Skips extraction when a cached `.m4a` is newer than the `.mp4`.
pub fn extract_preview_audio_tracks(
    clips_dir: &Path,
    cache_dir: &Path,
    clip_id: &str,
    track_metas: &[AudioTrackMeta],
) -> Result<Vec<PreviewAudioTrack>> {
    let input_path = resolve_clip_path(clips_dir, clip_id)?;
    fs::create_dir_all(cache_dir)
        .with_context(|| format!("failed to create audio cache directory {}", cache_dir.display()))?;

    let clip_hash = stable_clip_hash(clip_id);
    let input_mtime = fs::metadata(&input_path).and_then(|m| m.modified()).ok();
    let mut ffmpeg_bin: Option<PathBuf> = None;
    let mut results = Vec::with_capacity(track_metas.len());

    for (pos, meta) in track_metas.iter().enumerate() {
        let stream_idx = meta.stream_index.unwrap_or(pos as u8);
        let filename = format!("{clip_hash}_track_{}_s{stream_idx}.m4a", meta.track_index);
        let cached_path = cache_dir.join(&filename);

        let cache_fresh = match (fs::metadata(&cached_path), input_mtime) {
            (Ok(cache_meta), Some(in_time)) => {
                cache_meta.len() > 0
                    && cache_meta
                        .modified()
                        .is_ok_and(|cache_time| cache_time >= in_time)
            }
            (Ok(cache_meta), None) => cache_meta.len() > 0,
            _ => false,
        };

        if !cache_fresh {
            let ffmpeg = match &ffmpeg_bin {
                Some(path) => path.clone(),
                None => {
                    let found = find_ffmpeg()
                        .context("ffmpeg executable not found next to app binary or on PATH")?;
                    ffmpeg_bin = Some(found.clone());
                    found
                }
            };

            let stream_spec = format!("0:a:{stream_idx}");
            let output = ffmpeg_command(&ffmpeg)
                .args(["-y", "-i"])
                .arg(&input_path)
                .args(["-vn", "-map", &stream_spec, "-c:a", "copy"])
                .arg(&cached_path)
                .output()
                .with_context(|| format!("failed to invoke ffmpeg at {}", ffmpeg.display()))?;

            if !output.status.success() {
                let stderr = String::from_utf8_lossy(&output.stderr);
                tracing::warn!(
                    track_index = meta.track_index,
                    stream_index = stream_idx,
                    name = %meta.name,
                    status = %output.status,
                    stderr = %stderr.trim(),
                    "Skipping preview audio track after ffmpeg extraction error"
                );
                let _ = fs::remove_file(&cached_path);
                continue;
            }
        }

        results.push(PreviewAudioTrack {
            track_index: meta.track_index,
            stream_index: stream_idx,
            name: meta.name.clone(),
            filename,
        });
    }

    Ok(results)
}

/// Removes cached preview audio `.m4a` files belonging to `clip_id` from `cache_dir`.
pub fn cleanup_preview_cache_for_clip(cache_dir: &Path, clip_id: &str) {
    if !cache_dir.is_dir() {
        return;
    }
    let prefix = format!("{}_track_", stable_clip_hash(clip_id));
    let Ok(entries) = fs::read_dir(cache_dir) else {
        return;
    };
    for entry in entries.flatten() {
        let file_name = entry.file_name();
        let name = file_name.to_string_lossy();
        if name.starts_with(&prefix) && name.ends_with(".m4a") {
            if let Err(err) = fs::remove_file(entry.path()) {
                tracing::warn!(
                    ?err,
                    path = %entry.path().display(),
                    "Failed to remove orphaned preview audio cache file"
                );
            }
        }
    }
}

fn build_export_filename(input_path: &Path, requested_name: Option<&str>) -> String {
    if let Some(raw) = requested_name {
        let sanitized: String = raw
            .trim()
            .chars()
            .map(|c| match c {
                '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|' | '\0' => '_',
                _ => c,
            })
            .collect();
        let trimmed = sanitized.trim_matches('.').trim();
        if !trimmed.is_empty() {
            return if trimmed.to_ascii_lowercase().ends_with(".mp4") {
                trimmed.to_string()
            } else {
                format!("{trimmed}.mp4")
            };
        }
    }

    let stem = input_path
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("clip");
    let ts = Utc::now().format("%Y%m%d_%H%M%S");
    format!("{stem}_trim_{ts}.mp4")
}

fn stable_clip_hash(clip_id: &str) -> String {
    // 64-bit FNV-1a deterministic hash across Rust versions and platforms.
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for byte in clip_id.as_bytes() {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x0100_0000_01b3);
    }
    format!("{hash:016x}")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn base_req(tracks: Vec<AudioMixTrack>, reencode_video: bool) -> TrimExportRequest {
        TrimExportRequest {
            clip_id: "CS2/clip.mp4".to_string(),
            start_secs: 2.5,
            end_secs: 12.75,
            tracks,
            reencode_video,
            output_name: None,
            target_max_mb: None,
        }
    }

    #[test]
    fn builds_single_track_stream_copy_args() {
        let req = base_req(
            vec![
                AudioMixTrack {
                    track_index: 0,
                    stream_index: None,
                    gain: 1.25,
                    muted: false,
                },
                AudioMixTrack {
                    track_index: 1,
                    stream_index: None,
                    gain: 1.0,
                    muted: true,
                },
            ],
            false,
        );

        let args = build_ffmpeg_trim_mix_args(
            Path::new("/clips/CS2/clip.mp4"),
            Path::new("/clips/Exports/out.mp4"),
            &req,
        )
        .unwrap();

        assert_eq!(args[0..7], ["-y", "-ss", "2.500", "-to", "12.750", "-i", "/clips/CS2/clip.mp4"]);
        assert!(args.windows(2).any(|w| w == ["-c:v", "copy"]));
        assert!(args.windows(2).any(|w| w == ["-filter_complex", "[0:a:0]volume=1.250[aout]"]));
        assert!(args.windows(2).any(|w| w == ["-map", "[aout]"]));
        assert!(args.windows(2).any(|w| w == ["-b:a", "192k"]));
        assert!(args.windows(2).any(|w| w == ["-movflags", "+faststart"]));
        assert_eq!(args.last().unwrap(), "/clips/Exports/out.mp4");
    }

    #[test]
    fn builds_three_track_mix_reencode_args() {
        let req = base_req(
            vec![
                AudioMixTrack {
                    track_index: 0,
                    stream_index: None,
                    gain: 1.0,
                    muted: false,
                },
                AudioMixTrack {
                    track_index: 1,
                    stream_index: None,
                    gain: 0.75,
                    muted: false,
                },
                AudioMixTrack {
                    track_index: 2,
                    stream_index: None,
                    gain: 0.5,
                    muted: false,
                },
            ],
            true,
        );

        let args = build_ffmpeg_trim_mix_args(
            Path::new("in.mp4"),
            Path::new("out.mp4"),
            &req,
        )
        .unwrap();

        assert!(args.windows(2).any(|w| w == ["-c:v", "libx264"]));
        assert!(args.windows(2).any(|w| w == ["-preset", "veryfast"]));
        assert!(args.windows(2).any(|w| w == ["-crf", "18"]));
        assert!(args.windows(2).any(|w| w == ["-pix_fmt", "yuv420p"]));

        let fc_idx = args.iter().position(|a| a == "-filter_complex").unwrap();
        assert_eq!(
            args[fc_idx + 1],
            "[0:a:0]volume=1.000[a0];[0:a:1]volume=0.750[a1];[0:a:2]volume=0.500[a2];[a0][a1][a2]amix=inputs=3:duration=longest:normalize=0[aout]"
        );
    }

    #[test]
    fn builds_all_muted_args() {
        let req = base_req(
            vec![
                AudioMixTrack {
                    track_index: 0,
                    stream_index: None,
                    gain: 1.0,
                    muted: true,
                },
                AudioMixTrack {
                    track_index: 1,
                    stream_index: None,
                    gain: 0.0,
                    muted: false,
                },
            ],
            false,
        );

        let args = build_ffmpeg_trim_mix_args(
            Path::new("in.mp4"),
            Path::new("out.mp4"),
            &req,
        )
        .unwrap();

        assert!(args.contains(&"-an".to_string()));
        assert!(!args.contains(&"-filter_complex".to_string()));
    }

    #[test]
    fn preserves_original_audio_when_tracks_empty() {
        let req = base_req(Vec::new(), false);
        let args = build_ffmpeg_trim_mix_args(Path::new("in.mp4"), Path::new("out.mp4"), &req).unwrap();
        assert!(args.windows(2).any(|w| w == ["-map", "0:a?"]));
        assert!(args.windows(2).any(|w| w == ["-c:a", "copy"]));
    }

    #[test]
    fn rejects_invalid_time_ranges() {
        let mut req = base_req(Vec::new(), false);
        req.start_secs = -1.0;
        assert!(build_ffmpeg_trim_mix_args(Path::new("in.mp4"), Path::new("out.mp4"), &req).is_err());

        req.start_secs = 10.0;
        req.end_secs = 10.0;
        assert!(build_ffmpeg_trim_mix_args(Path::new("in.mp4"), Path::new("out.mp4"), &req).is_err());

        req.start_secs = 12.0;
        req.end_secs = 5.0;
        assert!(build_ffmpeg_trim_mix_args(Path::new("in.mp4"), Path::new("out.mp4"), &req).is_err());

        req.start_secs = f64::NAN;
        assert!(build_ffmpeg_trim_mix_args(Path::new("in.mp4"), Path::new("out.mp4"), &req).is_err());
    }

    #[test]
    fn builds_discord_10mb_budget_args_for_short_clip() {
        let mut req = base_req(Vec::new(), false);
        req.start_secs = 0.0;
        req.end_secs = 15.0;
        req.target_max_mb = Some(10.0);

        let args = build_ffmpeg_trim_mix_args(Path::new("in.mp4"), Path::new("out.mp4"), &req)
            .unwrap();

        assert!(args.windows(2).any(|w| w == ["-c:v", "libx264"]));
        assert!(args.windows(2).any(|w| w == ["-preset", "fast"]));
        assert!(args.windows(2).any(|w| w == ["-b:v", "5006k"]));
        assert!(args.windows(2).any(|w| w == ["-maxrate", "6007k"]));
        assert!(args.windows(2).any(|w| w == ["-bufsize", "10012k"]));
        assert!(args.windows(2).any(|w| w == ["-pix_fmt", "yuv420p"]));
        assert!(!args.contains(&"-vf".to_string()));
        assert!(args.windows(2).any(|w| w == ["-map", "0:a:0?"]));
        assert!(args.windows(2).any(|w| w == ["-c:a", "aac"]));
        assert!(args.windows(2).any(|w| w == ["-b:a", "128k"]));
    }

    #[test]
    fn builds_discord_10mb_budget_args_scales_720p_for_long_clip() {
        let mut req = base_req(
            vec![AudioMixTrack {
                track_index: 0,
                stream_index: None,
                gain: 1.0,
                muted: false,
            }],
            false,
        );
        req.start_secs = 0.0;
        req.end_secs = 60.0;
        req.target_max_mb = Some(10.0);

        let args = build_ffmpeg_trim_mix_args(Path::new("in.mp4"), Path::new("out.mp4"), &req)
            .unwrap();

        assert!(args.windows(2).any(|w| w == ["-c:v", "libx264"]));
        assert!(args.windows(2).any(|w| w == ["-preset", "fast"]));
        assert!(args.windows(2).any(|w| w == ["-b:v", "1187k"]));
        assert!(args.windows(2).any(|w| w == ["-maxrate", "1424k"]));
        assert!(args.windows(2).any(|w| w == ["-bufsize", "2374k"]));
        assert!(args
            .windows(2)
            .any(|w| w == ["-vf", "scale=-2:min(720\\,ih)"]));
        assert!(args.windows(2).any(|w| w == ["-b:a", "96k"]));
    }

    #[test]
    fn maps_sparse_logical_track_via_stream_index() {
        let req = base_req(
            vec![AudioMixTrack {
                track_index: 2,
                stream_index: Some(0),
                gain: 1.0,
                muted: false,
            }],
            false,
        );

        let args = build_ffmpeg_trim_mix_args(Path::new("in.mp4"), Path::new("out.mp4"), &req)
            .unwrap();

        assert!(args
            .windows(2)
            .any(|w| w == ["-filter_complex", "[0:a:0]volume=1.000[aout]"]));
    }

    #[test]
    fn builds_discord_10mb_budget_args_stays_under_limit_for_260s_clip() {
        let mut req = base_req(
            vec![AudioMixTrack {
                track_index: 0,
                stream_index: Some(0),
                gain: 1.0,
                muted: false,
            }],
            false,
        );
        req.start_secs = 0.0;
        req.end_secs = 260.0;
        req.target_max_mb = Some(10.0);

        let args = build_ffmpeg_trim_mix_args(Path::new("in.mp4"), Path::new("out.mp4"), &req)
            .unwrap();

        let bv_idx = args.iter().position(|a| a == "-b:v").unwrap();
        let video_kbps: f64 = args[bv_idx + 1].trim_end_matches('k').parse().unwrap();
        let ba_idx = args.iter().position(|a| a == "-b:a").unwrap();
        let audio_kbps: f64 = args[ba_idx + 1].trim_end_matches('k').parse().unwrap();

        assert_eq!(audio_kbps, 64.0);
        assert!(args
            .windows(2)
            .any(|w| w == ["-vf", "scale=-2:min(480\\,ih)"]));
        let estimated_mb = (video_kbps + audio_kbps) * 260.0 / 8192.0;
        assert!(
            estimated_mb <= 10.0,
            "expected estimated size <= 10.0 MB, got {estimated_mb:.3} MB"
        );
    }

    #[test]
    fn cleanup_preview_cache_removes_only_matching_clip_files() {
        let dir = std::env::temp_dir().join(format!(
            "clutchbox_exporter_cleanup_{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();

        let target_hash = stable_clip_hash("CS2/ace.mp4");
        let other_hash = stable_clip_hash("LoL/penta.mp4");
        let f1 = dir.join(format!("{target_hash}_track_0_s0.m4a"));
        let f2 = dir.join(format!("{target_hash}_track_2_s1.m4a"));
        let keep = dir.join(format!("{other_hash}_track_0_s0.m4a"));
        fs::write(&f1, b"a").unwrap();
        fs::write(&f2, b"b").unwrap();
        fs::write(&keep, b"c").unwrap();

        cleanup_preview_cache_for_clip(&dir, "CS2/ace.mp4");

        assert!(!f1.exists());
        assert!(!f2.exists());
        assert!(keep.exists());

        let _ = fs::remove_dir_all(&dir);
    }
}
