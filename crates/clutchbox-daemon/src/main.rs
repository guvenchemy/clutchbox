mod diagnose;
mod process_watch;
mod tray;

use anyhow::Result;
use chrono::Utc;
use clap::{Parser, ValueEnum};
use clutchbox_capture::audio::{start_audio_capture, AudioCaptureHandle};
use clutchbox_capture::hotkey::{play_clip_chime, spawn_global_hotkey};
use clutchbox_capture::mp4_muxer::write_h264_mp4_and_sidecar;
use clutchbox_capture::{start_capture_session, CaptureHandle, CaptureOptions};
use clutchbox_core::chainer::{CompletedClipRequest, EventChainer};
use clutchbox_core::clip_meta::{ClipMarker, ClipMetadata};
use clutchbox_core::config::{AppConfig, ScalingMode};
use clutchbox_core::events::{EventKind, GameEvent, GameKind};
use clutchbox_core::ring_buffer::RamRingBuffer;
use clutchbox_core::steam_gsi;
use clutchbox_games::{cs2_gsi, lol_live};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::sync::mpsc;
use tracing::{error, info, warn};
use tracing_subscriber::EnvFilter;
use tray::{spawn_system_tray, TrayAction, TrayInit};

#[derive(Debug, Clone, Copy, ValueEnum)]
enum CliScaling {
    Stretch,
    Fit,
    Crop,
}

impl From<CliScaling> for ScalingMode {
    fn from(value: CliScaling) -> Self {
        match value {
            CliScaling::Stretch => ScalingMode::StretchToFill,
            CliScaling::Fit => ScalingMode::FitLetterbox,
            CliScaling::Crop => ScalingMode::CropToFill,
        }
    }
}

#[derive(Debug, Clone, Copy, ValueEnum)]
enum CliGame {
    Cs2,
    Lol,
}

impl From<CliGame> for GameKind {
    fn from(value: CliGame) -> Self {
        match value {
            CliGame::Cs2 => GameKind::Cs2,
            CliGame::Lol => GameKind::Lol,
        }
    }
}

#[derive(Debug, Parser)]
#[command(
    name = "clutchbox-daemon",
    version,
    about = "Lightweight Rust auto-clipper daemon for CS2 and League of Legends"
)]
struct Cli {
    /// Custom path to config.toml (defaults to OS app config directory).
    #[arg(long)]
    config: Option<PathBuf>,

    /// Run hardware, display, encoder (NVENC/AMF/QSV), audio, and Steam/CS2 diagnostics and exit.
    #[arg(long)]
    diagnose: bool,

    /// Automatically detect Steam CS2 installation and install gamestate_integration_clutchbox.cfg.
    #[arg(long)]
    install_gsi: bool,

    /// Event-only test mode (no GPU capture): listen to CS2 GSI + LoL Live Client events.
    #[arg(long)]
    listen_events: bool,

    /// Record a test MP4 clip (video + multi-track audio) of N seconds via the live RAM ring buffer.
    #[arg(long, value_name = "SECONDS")]
    record_test: Option<u64>,

    /// Optional scaling override for `--record-test` (`stretch`, `fit`, `crop`).
    #[arg(long, value_enum)]
    scaling: Option<CliScaling>,

    /// Keep capture active immediately for testing without waiting for `cs2.exe` / `League of Legends.exe`.
    #[arg(long, value_enum)]
    force_game: Option<CliGame>,

    /// Disable the Windows system tray icon (headless console mode).
    #[arg(long)]
    no_tray: bool,
}

struct ActiveSession {
    game: GameKind,
    video: CaptureHandle,
    audio: AudioCaptureHandle,
}

impl ActiveSession {
    fn stop(self) {
        self.audio.stop();
        self.video.stop();
    }
}

#[tokio::main]
async fn main() -> Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(
            EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info")),
        )
        .init();

    let cli = Cli::parse();
    let cfg_path = match cli.config {
        Some(p) => p,
        None => AppConfig::default_config_path()?,
    };
    let config = AppConfig::load_or_create(&cfg_path)?;

    if cli.diagnose {
        let report = diagnose::run_diagnostics(&config, &cfg_path);
        println!("{report}");
        return Ok(());
    }

    if cli.install_gsi {
        install_cs2_gsi_cli(&config)?;
        return Ok(());
    }

    if let Some(secs) = cli.record_test {
        let scaling = cli
            .scaling
            .map(ScalingMode::from)
            .unwrap_or(config.cs2.scaling);
        run_record_test(&config, secs.clamp(2, 60), scaling).await?;
        return Ok(());
    }

    info!(
        config_path = %cfg_path.display(),
        preset = config.video.preset.label(),
        codec = ?config.video.codec,
        est_ring_buffer_mib = format!("{:.1}", config.estimate_ring_buffer_mib()),
        cs2_scaling = config.cs2.scaling.label(),
        lol_scaling = config.lol.scaling.label(),
        audio_tracks = config.audio.enabled_track_count(),
        manual_hotkey = %config.clipping.manual_hotkey,
        "Starting ClutchBox daemon"
    );

    let clock_start = Instant::now();
    let (ev_tx, mut ev_rx) = mpsc::channel::<GameEvent>(256);
    let (hk_tx, mut hk_rx) = mpsc::channel::<()>(16);
    let (tray_tx, mut tray_rx) = mpsc::channel::<TrayAction>(16);

    if let Err(err) = spawn_global_hotkey(&config.clipping.manual_hotkey, hk_tx) {
        warn!(?err, hotkey = %config.clipping.manual_hotkey, "Global hotkey disabled");
    }

    if !cli.no_tray && !cli.listen_events {
        spawn_system_tray(
            TrayInit {
                manual_hotkey: config.clipping.manual_hotkey.clone(),
                clips_dir: config.general.clips_dir.clone(),
                config_path: cfg_path.clone(),
            },
            tray_tx,
        );
    }

    if config.cs2.enabled {
        let cs2_tx = ev_tx.clone();
        let port = config.cs2.gsi_port;
        let token = config.cs2.gsi_token.clone();
        tokio::spawn(async move {
            if let Err(err) = cs2_gsi::run_cs2_gsi_server(port, token, cs2_tx, clock_start).await {
                error!(?err, "CS2 GSI server exited with error");
            }
        });
    }

    if config.lol.enabled {
        let lol_tx = ev_tx.clone();
        let poll_ms = config.lol.poll_interval_ms;
        tokio::spawn(async move {
            if let Err(err) = lol_live::run_lol_live_poller(poll_ms, lol_tx, clock_start).await {
                error!(?err, "LoL Live Client poller exited with error");
            }
        });
    }

    let buffer_secs = config.clipping.required_buffer_secs();
    let max_bytes = ((config.estimate_ring_buffer_mib() * 1.35) * 1024.0 * 1024.0) as usize;
    let ring_buffer = Arc::new(Mutex::new(RamRingBuffer::new(buffer_secs, max_bytes)));

    let mut active_session: Option<ActiveSession> = None;
    let mut chainer = EventChainer::new();

    if !cli.listen_events {
        if let Some(forced) = cli.force_game.map(GameKind::from) {
            active_session = start_game_session(forced, &config, &ring_buffer, clock_start);
        }
    }

    let mut tick = tokio::time::interval(Duration::from_millis(250));
    let mut proc_tick = tokio::time::interval(Duration::from_secs(2));

    info!(
        mode = if cli.listen_events { "listen-events" } else { "live-capture" },
        "ClutchBox ready (Ctrl+C or tray Quit to exit)..."
    );

    loop {
        tokio::select! {
            maybe_ev = ev_rx.recv() => {
                let Some(ev) = maybe_ev else { break };
                let enabled = ev.kind.is_enabled(&config);
                info!(
                    game = ev.game.folder_name(),
                    event = ev.kind.label(),
                    detail = ev.detail.as_deref().unwrap_or("-"),
                    enabled,
                    "Game event received"
                );
                if let Some(completed) = chainer.on_event(ev, &config) {
                    handle_completed_clip(&completed, &config, &ring_buffer, active_session.as_ref());
                }
            }
            Some(()) = hk_rx.recv() => {
                let target_game = active_session.as_ref().map(|s| s.game).unwrap_or(GameKind::Cs2);
                let now_ms = clock_start.elapsed().as_millis() as u64;
                info!(game = target_game.folder_name(), secs = config.clipping.manual_replay_secs, "Manual Instant Replay hotkey triggered");
                let completed = chainer.trigger_manual_replay(target_game, now_ms, &config.clipping);
                handle_completed_clip(&completed, &config, &ring_buffer, active_session.as_ref());
            }
            Some(action) = tray_rx.recv() => {
                match action {
                    TrayAction::ManualReplay => {
                        let target_game = active_session.as_ref().map(|s| s.game).unwrap_or(GameKind::Cs2);
                        let now_ms = clock_start.elapsed().as_millis() as u64;
                        let completed = chainer.trigger_manual_replay(target_game, now_ms, &config.clipping);
                        handle_completed_clip(&completed, &config, &ring_buffer, active_session.as_ref());
                    }
                    TrayAction::OpenClipsDir => {
                        let _ = std::fs::create_dir_all(&config.general.clips_dir);
                        open_in_shell(&config.general.clips_dir);
                    }
                    TrayAction::OpenConfig => {
                        open_in_shell(&cfg_path);
                    }
                    TrayAction::InstallCs2Gsi => {
                        if let Err(err) = install_cs2_gsi_cli(&config) {
                            warn!(?err, "CS2 GSI install from tray failed");
                        }
                    }
                    TrayAction::OpenViewer => {
                        launch_viewer_companion();
                    }
                    TrayAction::Quit => {
                        info!("Quit requested from system tray");
                        break;
                    }
                }
            }
            _ = tick.tick() => {
                let now_ms = clock_start.elapsed().as_millis() as u64;
                if let Some(completed) = chainer.tick(now_ms) {
                    handle_completed_clip(&completed, &config, &ring_buffer, active_session.as_ref());
                }
            }
            _ = proc_tick.tick(), if !cli.listen_events && cli.force_game.is_none() => {
                let detected = process_watch::detect_running_game();
                let current_game = active_session.as_ref().map(|s| s.game);
                if detected != current_game {
                    if let Some(session) = active_session.take() {
                        let now_ms = clock_start.elapsed().as_millis() as u64;
                        if let Some(completed) = chainer.flush(now_ms) {
                            handle_completed_clip(&completed, &config, &ring_buffer, Some(&session));
                        }
                        session.stop();
                        ring_buffer.lock().expect("ring lock").clear();
                        info!("Game exited: video+audio capture stopped and RAM ring buffer released");
                    }
                    if let Some(game) = detected {
                        active_session = start_game_session(game, &config, &ring_buffer, clock_start);
                    }
                }
            }
            _ = tokio::signal::ctrl_c() => {
                info!("Ctrl+C received");
                break;
            }
        }
    }

    // Clean teardown on exit
    let now_ms = clock_start.elapsed().as_millis() as u64;
    if let Some(completed) = chainer.flush(now_ms) {
        handle_completed_clip(&completed, &config, &ring_buffer, active_session.as_ref());
    }
    if let Some(session) = active_session.take() {
        session.stop();
    }
    ring_buffer.lock().expect("ring lock").clear();
    info!("ClutchBox daemon shut down cleanly");

    Ok(())
}

fn install_cs2_gsi_cli(config: &AppConfig) -> Result<()> {
    let steam_roots = diagnose::discover_steam_roots();
    match steam_gsi::find_cs2_cfg_dir(&steam_roots) {
        Some(cfg_dir) => {
            let installed = steam_gsi::install_gsi_cfg_into(
                &cfg_dir,
                config.cs2.gsi_port,
                &config.cs2.gsi_token,
            )?;
            info!(path = %installed.display(), "Installed CS2 GSI config");
            println!("Installed CS2 GSI config at: {}", installed.display());
            println!("Restart CS2 if it is already running.");
            Ok(())
        }
        None => {
            anyhow::bail!(
                "Could not locate Counter-Strike 2 cfg directory automatically. Searched: {steam_roots:?}"
            );
        }
    }
}

fn open_in_shell(path: &Path) {
    #[cfg(windows)]
    {
        let _ = std::process::Command::new("explorer.exe")
            .arg(path)
            .spawn();
    }
    #[cfg(not(windows))]
    {
        let _ = std::process::Command::new("xdg-open").arg(path).spawn();
    }
}

fn launch_viewer_companion() {
    let Ok(exe) = std::env::current_exe() else {
        return;
    };
    let Some(dir) = exe.parent() else {
        return;
    };
    let viewer_name = if cfg!(windows) {
        "clutchbox-viewer.exe"
    } else {
        "clutchbox-viewer"
    };
    let viewer_path = dir.join(viewer_name);
    if viewer_path.exists() {
        let _ = std::process::Command::new(viewer_path).spawn();
    } else {
        warn!(
            expected = %viewer_path.display(),
            "Clip Viewer executable not found yet (Stage 4)"
        );
    }
}

fn start_game_session(
    game: GameKind,
    config: &AppConfig,
    ring_buffer: &Arc<Mutex<RamRingBuffer>>,
    clock_start: Instant,
) -> Option<ActiveSession> {
    let scaling = match game {
        GameKind::Cs2 => config.cs2.scaling,
        GameKind::Lol => config.lol.scaling,
    };
    let opts = CaptureOptions::from_config(config, scaling);
    match start_capture_session(opts, Arc::clone(ring_buffer), clock_start) {
        Ok(video) => {
            let audio = start_audio_capture(
                &config.audio,
                Some(game),
                Arc::clone(ring_buffer),
                clock_start,
            );
            info!(
                game = game.display_name(),
                encoder = %video.info.encoder_name,
                hw = video.info.hardware_accelerated,
                scaling = scaling.label(),
                audio_tracks = audio.active_tracks.len(),
                "Active GPU + multi-track audio capture started"
            );
            Some(ActiveSession { game, video, audio })
        }
        Err(err) => {
            error!(?err, game = game.display_name(), "Failed to start GPU capture session");
            None
        }
    }
}

fn handle_completed_clip(
    clip: &CompletedClipRequest,
    config: &AppConfig,
    ring_buffer: &Arc<Mutex<RamRingBuffer>>,
    session: Option<&ActiveSession>,
) {
    let marker_summary: Vec<String> = clip
        .markers
        .iter()
        .map(|m| format!("{:.1}s {}", m.offset_ms as f64 / 1000.0, m.label))
        .collect();

    let snapshot = {
        let rb = ring_buffer.lock().expect("ring buffer lock poisoned");
        rb.snapshot(
            clip.start_ms.saturating_mul(1000),
            clip.end_ms.saturating_mul(1000),
        )
    };

    let Some(snapshot) = snapshot else {
        warn!(
            filename = %clip.suggested_filename(),
            duration_secs = format!("{:.1}", clip.duration_ms() as f64 / 1000.0),
            markers = %marker_summary.join(", "),
            "Clip window completed, but RAM ring buffer has no encoded frames yet"
        );
        return;
    };

    let (width, height, fps) = config.video.preset.dimensions_and_fps();
    let codec = session
        .map(|s| s.video.info.codec_name.clone())
        .unwrap_or_else(|| "H.264".into());
    let audio_tracks = session
        .map(|s| {
            s.audio
                .active_tracks
                .iter()
                .filter(|t| snapshot.audio_tracks.contains_key(&t.track_index))
                .cloned()
                .collect()
        })
        .unwrap_or_default();

    let actual_duration_ms = snapshot
        .actual_end_us
        .saturating_sub(snapshot.actual_start_us)
        / 1000;

    let metadata = ClipMetadata {
        version: 1,
        game: clip.game,
        primary_tag: clip.primary_tag.clone(),
        created_at: clip.created_at,
        duration_ms: actual_duration_ms,
        width,
        height,
        fps,
        codec,
        audio_tracks,
        markers: clip.markers.clone(),
    };

    let out_path = config
        .general
        .clips_dir
        .join(clip.game.folder_name())
        .join(clip.suggested_filename());
    let audio_bps = config.audio.track_bitrate_kbps.saturating_mul(1000);
    let play_chime = config.general.play_sound_on_clip;

    tokio::task::spawn_blocking(move || {
        match write_h264_mp4_and_sidecar(
            &out_path,
            &snapshot,
            width,
            height,
            fps,
            audio_bps,
            &metadata,
        ) {
            Ok((mp4_file, json_file)) => {
                info!(
                    mp4 = %mp4_file.display(),
                    sidecar = %json_file.display(),
                    video_packets = snapshot.video_packets.len(),
                    audio_tracks = snapshot.audio_tracks.len(),
                    duration_secs = format!("{:.1}", actual_duration_ms as f64 / 1000.0),
                    "Saved multi-track clip to disk"
                );
                if play_chime {
                    play_clip_chime();
                }
            }
            Err(err) => {
                error!(?err, path = %out_path.display(), "Failed to mux clip to MP4");
            }
        }
    });
}

async fn run_record_test(config: &AppConfig, secs: u64, scaling: ScalingMode) -> Result<()> {
    let (width, height, fps) = config.video.preset.dimensions_and_fps();
    let max_bytes = ((config.estimate_ring_buffer_mib() * 1.35) * 1024.0 * 1024.0) as usize;
    let ring_buffer = Arc::new(Mutex::new(RamRingBuffer::new(secs as u32 + 10, max_bytes)));
    let clock_start = Instant::now();

    let opts = CaptureOptions::from_config(config, scaling);
    let video = start_capture_session(opts, Arc::clone(&ring_buffer), clock_start)?;
    let audio = start_audio_capture(&config.audio, None, Arc::clone(&ring_buffer), clock_start);

    println!("=== ClutchBox Stage 3 Record Test ===");
    println!(
        "Encoder : {} (HW: {})",
        video.info.encoder_name, video.info.hardware_accelerated
    );
    println!("Target  : {}x{} @ {} FPS | Scaling: {}", width, height, fps, scaling.label());
    println!(
        "Audio   : {} track(s) configured ({} kbps AAC)",
        audio.active_tracks.len(),
        config.audio.track_bitrate_kbps
    );
    println!("Recording {secs}s into RAM ring buffer...");

    tokio::time::sleep(Duration::from_secs(secs)).await;

    let (frames, packets, keyframes) = video.counters.snapshot();
    let ram_mib = {
        let rb = ring_buffer.lock().expect("ring lock");
        rb.current_bytes() as f64 / (1024.0 * 1024.0)
    };
    let codec_name = video.info.codec_name.clone();
    let active_tracks = audio.active_tracks.clone();
    audio.stop();
    video.stop();

    println!(
        "Captured: {frames} frames | Encoded: {packets} video packets ({keyframes} keyframes) | Ring RAM: {ram_mib:.2} MiB"
    );

    let snap = {
        let rb = ring_buffer.lock().expect("ring lock");
        rb.snapshot(0, u64::MAX)
    };

    match snap {
        Some(snapshot) => {
            let duration_ms = snapshot
                .actual_end_us
                .saturating_sub(snapshot.actual_start_us)
                / 1000;
            let ts = Utc::now().format("%Y-%m-%d_%H-%M-%S");
            let mp4_path = config
                .general
                .clips_dir
                .join("Test")
                .join(format!("Test_{ts}_{secs}s.mp4"));
            let present_tracks = active_tracks
                .into_iter()
                .filter(|t| snapshot.audio_tracks.contains_key(&t.track_index))
                .collect();
            let meta = ClipMetadata {
                version: 1,
                game: GameKind::Cs2,
                primary_tag: "record_test".into(),
                created_at: Utc::now(),
                duration_ms,
                width,
                height,
                fps,
                codec: codec_name,
                audio_tracks: present_tracks,
                markers: vec![ClipMarker {
                    offset_ms: 0,
                    kind: EventKind::ManualReplay,
                    label: "Record Test".into(),
                    detail: Some(scaling.label().into()),
                }],
            };
            let audio_bps = config.audio.track_bitrate_kbps.saturating_mul(1000);
            let (mp4_file, json_file) =
                write_h264_mp4_and_sidecar(&mp4_path, &snapshot, width, height, fps, audio_bps, &meta)?;
            println!(
                "Audio tracks muxed: {} ({:?})",
                snapshot.audio_tracks.len(),
                snapshot.audio_tracks.keys().collect::<Vec<_>>()
            );
            println!("Saved MP4    : {}", mp4_file.display());
            println!("Saved Sidecar: {}", json_file.display());
        }
        None => {
            println!("No encoded video packets produced (expected on non-Windows hosts).");
        }
    }

    Ok(())
}
