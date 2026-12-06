mod diagnose;
mod process_watch;

use anyhow::Result;
use chrono::Utc;
use clap::{Parser, ValueEnum};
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
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::sync::mpsc;
use tracing::{error, info, warn};
use tracing_subscriber::EnvFilter;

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

    /// Run hardware, display, encoder (NVENC/AMF/QSV) and Steam/CS2 diagnostics and exit.
    #[arg(long)]
    diagnose: bool,

    /// Automatically detect Steam CS2 installation and install gamestate_integration_clutchbox.cfg.
    #[arg(long)]
    install_gsi: bool,

    /// Event-only test mode (no GPU capture): listen to CS2 GSI + LoL Live Client events.
    #[arg(long)]
    listen_events: bool,

    /// Record a test MP4 clip of N seconds using the live GPU capture + HW encoder + RAM ring buffer.
    #[arg(long, value_name = "SECONDS")]
    record_test: Option<u64>,

    /// Optional scaling override for `--record-test` (`stretch`, `fit`, `crop`).
    #[arg(long, value_enum)]
    scaling: Option<CliScaling>,

    /// Keep capture active immediately for testing without waiting for `cs2.exe` / `League of Legends.exe`.
    #[arg(long, value_enum)]
    force_game: Option<CliGame>,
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
        let steam_roots = diagnose::discover_steam_roots();
        match steam_gsi::find_cs2_cfg_dir(&steam_roots) {
            Some(cfg_dir) => {
                let installed = steam_gsi::install_gsi_cfg_into(
                    &cfg_dir,
                    config.cs2.gsi_port,
                    &config.cs2.gsi_token,
                )?;
                println!("Installed CS2 GSI config at: {}", installed.display());
                println!("Restart CS2 if it is already running.");
            }
            None => {
                eprintln!(
                    "Could not locate Counter-Strike 2 cfg directory automatically.\n\
                     Searched Steam roots: {steam_roots:?}"
                );
                std::process::exit(1);
            }
        }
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
        manual_hotkey = %config.clipping.manual_hotkey,
        "Starting ClutchBox daemon"
    );

    let clock_start = Instant::now();
    let (ev_tx, mut ev_rx) = mpsc::channel::<GameEvent>(256);
    let (hk_tx, mut hk_rx) = mpsc::channel::<()>(16);

    if let Err(err) = spawn_global_hotkey(&config.clipping.manual_hotkey, hk_tx) {
        warn!(?err, hotkey = %config.clipping.manual_hotkey, "Global hotkey disabled");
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

    let mut active_game: Option<GameKind> = None;
    let mut active_capture: Option<CaptureHandle> = None;
    let mut chainer = EventChainer::new();

    if !cli.listen_events {
        if let Some(forced) = cli.force_game.map(GameKind::from) {
            start_game_capture(
                forced,
                &config,
                &ring_buffer,
                clock_start,
                &mut active_game,
                &mut active_capture,
            );
        }
    }

    let mut tick = tokio::time::interval(Duration::from_millis(250));
    let mut proc_tick = tokio::time::interval(Duration::from_secs(2));

    info!(
        mode = if cli.listen_events { "listen-events" } else { "live-capture" },
        "ClutchBox ready (Ctrl+C to exit)..."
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
                    handle_completed_clip(&completed, &config, &ring_buffer, active_capture.as_ref());
                }
            }
            Some(()) = hk_rx.recv() => {
                let target_game = active_game.unwrap_or(GameKind::Cs2);
                let now_ms = clock_start.elapsed().as_millis() as u64;
                info!(game = target_game.folder_name(), secs = config.clipping.manual_replay_secs, "Manual Instant Replay hotkey triggered");
                let completed = chainer.trigger_manual_replay(target_game, now_ms, &config.clipping);
                handle_completed_clip(&completed, &config, &ring_buffer, active_capture.as_ref());
            }
            _ = tick.tick() => {
                let now_ms = clock_start.elapsed().as_millis() as u64;
                if let Some(completed) = chainer.tick(now_ms) {
                    handle_completed_clip(&completed, &config, &ring_buffer, active_capture.as_ref());
                }
            }
            _ = proc_tick.tick(), if !cli.listen_events && cli.force_game.is_none() => {
                let detected = process_watch::detect_running_game();
                if detected != active_game {
                    if active_game.is_some() {
                        let now_ms = clock_start.elapsed().as_millis() as u64;
                        if let Some(completed) = chainer.flush(now_ms) {
                            handle_completed_clip(&completed, &config, &ring_buffer, active_capture.as_ref());
                        }
                        if let Some(handle) = active_capture.take() {
                            handle.stop();
                        }
                        ring_buffer.lock().expect("ring lock").clear();
                        info!("Game exited: capture stopped and RAM ring buffer released");
                        active_game = None;
                    }
                    if let Some(game) = detected {
                        start_game_capture(
                            game,
                            &config,
                            &ring_buffer,
                            clock_start,
                            &mut active_game,
                            &mut active_capture,
                        );
                    }
                }
            }
            _ = tokio::signal::ctrl_c() => {
                let now_ms = clock_start.elapsed().as_millis() as u64;
                if let Some(completed) = chainer.flush(now_ms) {
                    handle_completed_clip(&completed, &config, &ring_buffer, active_capture.as_ref());
                }
                if let Some(handle) = active_capture.take() {
                    handle.stop();
                }
                ring_buffer.lock().expect("ring lock").clear();
                info!("Shutting down ClutchBox daemon cleanly");
                break;
            }
        }
    }

    Ok(())
}

fn start_game_capture(
    game: GameKind,
    config: &AppConfig,
    ring_buffer: &Arc<Mutex<RamRingBuffer>>,
    clock_start: Instant,
    active_game: &mut Option<GameKind>,
    active_capture: &mut Option<CaptureHandle>,
) {
    let scaling = match game {
        GameKind::Cs2 => config.cs2.scaling,
        GameKind::Lol => config.lol.scaling,
    };
    let opts = CaptureOptions::from_config(config, scaling);
    match start_capture_session(opts, Arc::clone(ring_buffer), clock_start) {
        Ok(handle) => {
            info!(
                game = game.display_name(),
                encoder = %handle.info.encoder_name,
                hw = handle.info.hardware_accelerated,
                scaling = scaling.label(),
                "Active GPU capture + RAM ring buffer started"
            );
            *active_game = Some(game);
            *active_capture = Some(handle);
        }
        Err(err) => {
            error!(?err, game = game.display_name(), "Failed to start GPU capture session");
        }
    }
}

fn handle_completed_clip(
    clip: &CompletedClipRequest,
    config: &AppConfig,
    ring_buffer: &Arc<Mutex<RamRingBuffer>>,
    capture: Option<&CaptureHandle>,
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
    let codec = capture
        .map(|c| c.info.codec_name.clone())
        .unwrap_or_else(|| "H.264".into());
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
        audio_tracks: vec![], // Populated in Stage 3 (WASAPI Process Loopback)
        markers: clip.markers.clone(),
    };

    let out_path = config
        .general
        .clips_dir
        .join(clip.game.folder_name())
        .join(clip.suggested_filename());
    let play_chime = config.general.play_sound_on_clip;

    tokio::task::spawn_blocking(move || {
        match write_h264_mp4_and_sidecar(&out_path, &snapshot, width, height, fps, &metadata) {
            Ok((mp4_file, json_file)) => {
                info!(
                    mp4 = %mp4_file.display(),
                    sidecar = %json_file.display(),
                    packets = snapshot.video_packets.len(),
                    duration_secs = format!("{:.1}", actual_duration_ms as f64 / 1000.0),
                    "Saved clip to disk"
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
    let handle = start_capture_session(opts, Arc::clone(&ring_buffer), clock_start)?;

    println!("=== ClutchBox Stage 2 Record Test ===");
    println!(
        "Encoder : {} (HW: {})",
        handle.info.encoder_name, handle.info.hardware_accelerated
    );
    println!("Target  : {}x{} @ {} FPS | Scaling: {}", width, height, fps, scaling.label());
    println!("Recording {secs}s into RAM ring buffer...");

    tokio::time::sleep(Duration::from_secs(secs)).await;

    let (frames, packets, keyframes) = handle.counters.snapshot();
    let ram_mib = {
        let rb = ring_buffer.lock().expect("ring lock");
        rb.current_bytes() as f64 / (1024.0 * 1024.0)
    };
    let codec_name = handle.info.codec_name.clone();
    handle.stop();

    println!(
        "Captured: {frames} frames | Encoded: {packets} packets ({keyframes} keyframes) | Ring RAM: {ram_mib:.2} MiB"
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
                audio_tracks: vec![],
                markers: vec![ClipMarker {
                    offset_ms: 0,
                    kind: EventKind::ManualReplay,
                    label: "Record Test".into(),
                    detail: Some(scaling.label().into()),
                }],
            };
            let (mp4_file, json_file) =
                write_h264_mp4_and_sidecar(&mp4_path, &snapshot, width, height, fps, &meta)?;
            println!("Saved MP4    : {}", mp4_file.display());
            println!("Saved Sidecar: {}", json_file.display());
        }
        None => {
            println!("No encoded video packets produced (expected on non-Windows hosts).");
        }
    }

    Ok(())
}
