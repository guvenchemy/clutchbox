mod diagnose;
mod logging;
mod process_watch;
mod tray;

use anyhow::Result;
use chrono::Utc;
use clap::{Parser, ValueEnum};
use clutchbox_capture::audio::{start_audio_capture, AudioCaptureHandle};
use clutchbox_capture::hotkey::{play_clip_chime, spawn_global_hotkey, HotkeyHandle};
use clutchbox_capture::mp4_muxer::write_h264_mp4_and_sidecar;
use clutchbox_capture::{start_capture_session, CaptureHandle, CaptureOptions};
use clutchbox_core::chainer::{CompletedClipRequest, EventChainer};
use clutchbox_core::clip_meta::{ClipMarker, ClipMetadata};
use clutchbox_core::config::{AppConfig, ScalingMode};
use clutchbox_core::events::{EventKind, GameContext, GameEvent, GameKind};
use clutchbox_core::ring_buffer::RamRingBuffer;
use clutchbox_core::steam_gsi;
use clutchbox_games::{cs2_gsi, lol_live};
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime};
use tokio::sync::mpsc;
use tracing::{error, info, warn};
use tray::{spawn_system_tray, TrayAction, TrayHandle, TrayInit};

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

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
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
    let cli = Cli::parse();
    let cfg_path = match cli.config {
        Some(p) => p,
        None => AppConfig::default_config_path()?,
    };
    let logs_dir = cfg_path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."))
        .join("logs");

    let is_tray_background = !cli.diagnose
        && !cli.install_gsi
        && cli.record_test.is_none()
        && !cli.listen_events
        && !cli.no_tray;

    if is_tray_background {
        logging::detach_console_if_windows();
    }

    let default_log_level = if cli.diagnose || cli.install_gsi {
        "warn"
    } else {
        "info"
    };
    let log_path =
        logging::init_logging_with_level(&logs_dir, !is_tray_background, default_log_level);

    let mut config = AppConfig::load_or_create(&cfg_path)?;
    let mut last_cfg_mtime = read_file_mtime(&cfg_path);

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

    let _single_instance = if !cli.listen_events {
        match acquire_single_instance_guard() {
            SingleInstanceResult::Acquired(guard) => guard,
            SingleInstanceResult::AlreadyRunning => {
                warn!("Another ClutchBox daemon instance is already running; exiting");
                return Ok(());
            }
        }
    } else {
        None
    };

    info!(
        config_path = %cfg_path.display(),
        log_file = %log_path.display(),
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

    let mut hotkey_handle: Option<HotkeyHandle> =
        match spawn_global_hotkey(&config.clipping.manual_hotkey, hk_tx.clone()) {
            Ok(handle) => Some(handle),
            Err(err) => {
                warn!(?err, hotkey = %config.clipping.manual_hotkey, "Global hotkey disabled");
                None
            }
        };

    let mut tray_handle = if !cli.no_tray && !cli.listen_events {
        Some(spawn_system_tray(
            TrayInit {
                manual_hotkey: config.clipping.manual_hotkey.clone(),
                clips_dir: config.general.clips_dir.clone(),
                config_path: cfg_path.clone(),
                logs_dir: logs_dir.clone(),
            },
            tray_tx,
        ))
    } else {
        None
    };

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

    let lol_active = Arc::new(AtomicBool::new(
        config.lol.enabled && (cli.listen_events || cli.force_game == Some(CliGame::Lol)),
    ));
    if config.lol.enabled {
        let lol_tx = ev_tx.clone();
        let poll_ms = config.lol.poll_interval_ms;
        let lol_flag = Arc::clone(&lol_active);
        tokio::spawn(async move {
            if let Err(err) =
                lol_live::run_lol_live_poller_gated(poll_ms, lol_tx, clock_start, lol_flag).await
            {
                error!(?err, "LoL Live Client poller exited with error");
            }
        });
    }

    let buffer_secs = config.clipping.required_buffer_secs();
    let max_bytes = calc_max_bytes(&config);
    let ring_buffer = Arc::new(Mutex::new(RamRingBuffer::new(buffer_secs, max_bytes)));

    let mut active_session: Option<ActiveSession> = None;
    let mut chainer = EventChainer::new();
    let mut latest_game_ctx: Option<GameContext> = None;

    if !cli.listen_events {
        if let Some(forced) = cli.force_game.map(GameKind::from) {
            active_session = start_game_session(forced, &config, &ring_buffer, clock_start, &ev_tx);
        }
    }
    update_tray_status(tray_handle.as_ref(), active_session.as_ref());

    let mut tick = tokio::time::interval(Duration::from_millis(250));
    let mut proc_tick = tokio::time::interval(Duration::from_secs(2));
    let mut cfg_tick = tokio::time::interval(Duration::from_secs(2));
    let mut pending_clip_writes: Vec<tokio::task::JoinHandle<()>> = Vec::new();
    let reserved_clip_paths: Arc<Mutex<HashSet<PathBuf>>> = Arc::new(Mutex::new(HashSet::new()));

    info!(
        mode = if cli.listen_events { "listen-events" } else { "live-capture" },
        "ClutchBox ready (Ctrl+C or tray Quit to exit)..."
    );

    loop {
        tokio::select! {
            maybe_ev = ev_rx.recv() => {
                let Some(ev) = maybe_ev else { break };
                let enabled = ev.kind.is_enabled(&config);
                if ev.context.is_some() {
                    latest_game_ctx = ev.context.clone();
                }
                info!(
                    game = ev.game.folder_name(),
                    event = ev.kind.label(),
                    detail = ev.detail.as_deref().unwrap_or("-"),
                    enabled,
                    "Game event received"
                );
                if let Some(completed) = chainer.on_event(ev, &config) {
                    track_clip_write(
                        &mut pending_clip_writes,
                        handle_completed_clip(
                            &completed,
                            &config,
                            &ring_buffer,
                            active_session.as_ref(),
                            latest_game_ctx.as_ref(),
                            &reserved_clip_paths,
                        ),
                    );
                }
            }
            Some(()) = hk_rx.recv() => {
                let target_game = active_session.as_ref().map(|s| s.game).unwrap_or(GameKind::Cs2);
                let now_ms = clock_start.elapsed().as_millis() as u64;
                info!(game = target_game.folder_name(), secs = config.clipping.manual_replay_secs, "Manual Instant Replay hotkey triggered");
                let completed = chainer.trigger_manual_replay(target_game, now_ms, &config.clipping);
                track_clip_write(
                    &mut pending_clip_writes,
                    handle_completed_clip(
                        &completed,
                        &config,
                        &ring_buffer,
                        active_session.as_ref(),
                        latest_game_ctx.as_ref(),
                        &reserved_clip_paths,
                    ),
                );
            }
            Some(action) = tray_rx.recv() => {
                match action {
                    TrayAction::ManualReplay => {
                        let target_game = active_session.as_ref().map(|s| s.game).unwrap_or(GameKind::Cs2);
                        let now_ms = clock_start.elapsed().as_millis() as u64;
                        let completed = chainer.trigger_manual_replay(target_game, now_ms, &config.clipping);
                        track_clip_write(
                            &mut pending_clip_writes,
                            handle_completed_clip(
                                &completed,
                                &config,
                                &ring_buffer,
                                active_session.as_ref(),
                                latest_game_ctx.as_ref(),
                                &reserved_clip_paths,
                            ),
                        );
                    }
                    TrayAction::OpenClipsDir => {
                        let _ = std::fs::create_dir_all(&config.general.clips_dir);
                        open_in_shell(&config.general.clips_dir);
                    }
                    TrayAction::OpenLogs => {
                        let _ = std::fs::create_dir_all(&logs_dir);
                        open_in_shell(&logs_dir);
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
                    track_clip_write(
                        &mut pending_clip_writes,
                        handle_completed_clip(
                            &completed,
                            &config,
                            &ring_buffer,
                            active_session.as_ref(),
                            latest_game_ctx.as_ref(),
                            &reserved_clip_paths,
                        ),
                    );
                }
            }
            _ = proc_tick.tick(), if !cli.listen_events && cli.force_game.is_none() => {
                let detected = process_watch::detect_running_game_filtered(
                    config.cs2.enabled,
                    config.lol.enabled,
                );
                lol_active.store(
                    config.lol.enabled && detected == Some(GameKind::Lol),
                    Ordering::Relaxed,
                );
                let current_game = active_session.as_ref().map(|s| s.game);
                if detected != current_game {
                    if let Some(session) = active_session.take() {
                        let now_ms = clock_start.elapsed().as_millis() as u64;
                        if let Some(completed) = chainer.flush(now_ms) {
                            track_clip_write(
                                &mut pending_clip_writes,
                                handle_completed_clip(
                                    &completed,
                                    &config,
                                    &ring_buffer,
                                    Some(&session),
                                    latest_game_ctx.as_ref(),
                                    &reserved_clip_paths,
                                ),
                            );
                        }
                        let _ = tokio::task::spawn_blocking(move || session.stop()).await;
                        ring_buffer.lock().expect("ring lock").clear();
                        while ev_rx.try_recv().is_ok() {}
                        latest_game_ctx = None;
                        info!("Game exited: video+audio capture stopped and RAM ring buffer released");
                    }
                    if let Some(game) = detected {
                        active_session = start_game_session(game, &config, &ring_buffer, clock_start, &ev_tx);
                    }
                    update_tray_status(tray_handle.as_ref(), active_session.as_ref());
                }
            }
            _ = cfg_tick.tick() => {
                let current_mtime = read_file_mtime(&cfg_path);
                if current_mtime.is_some() && current_mtime != last_cfg_mtime {
                    match AppConfig::load_or_create(&cfg_path) {
                        Ok(new_cfg) => {
                            last_cfg_mtime = current_mtime;
                            let capture_changed = capture_settings_changed(&config, &new_cfg);
                            let buffer_changed = buffer_budget_changed(&config, &new_cfg);
                            if config.clipping.manual_hotkey != new_cfg.clipping.manual_hotkey {
                                if let Some(old_hk) = hotkey_handle.take() {
                                    old_hk.stop();
                                }
                                match spawn_global_hotkey(&new_cfg.clipping.manual_hotkey, hk_tx.clone()) {
                                    Ok(handle) => {
                                        hotkey_handle = Some(handle);
                                        info!(
                                            hotkey = %new_cfg.clipping.manual_hotkey,
                                            "Hot-reloaded global manual replay hotkey"
                                        );
                                    }
                                    Err(err) => {
                                        warn!(
                                            ?err,
                                            hotkey = %new_cfg.clipping.manual_hotkey,
                                            "Failed to hot-reload global hotkey; manual hotkey disabled"
                                        );
                                    }
                                }
                            }
                            if config.cs2.gsi_port != new_cfg.cs2.gsi_port {
                                info!(
                                    gsi_port = new_cfg.cs2.gsi_port,
                                    "CS2 GSI port changed in config.toml; takes effect on next daemon restart"
                                );
                            }
                            if !new_cfg.lol.enabled {
                                lol_active.store(false, Ordering::Relaxed);
                            }
                            if capture_changed || buffer_changed {
                                if let Some(session) = active_session.take() {
                                    let now_ms = clock_start.elapsed().as_millis() as u64;
                                    if let Some(completed) = chainer.flush(now_ms) {
                                        track_clip_write(
                                            &mut pending_clip_writes,
                                            handle_completed_clip(
                                                &completed,
                                                &config,
                                                &ring_buffer,
                                                Some(&session),
                                                latest_game_ctx.as_ref(),
                                                &reserved_clip_paths,
                                            ),
                                        );
                                    }
                                    let game = session.game;
                                    let _ = tokio::task::spawn_blocking(move || session.stop()).await;
                                    config = new_cfg;
                                    *ring_buffer.lock().expect("ring lock") = RamRingBuffer::new(
                                        config.clipping.required_buffer_secs(),
                                        calc_max_bytes(&config),
                                    );
                                    active_session = start_game_session(game, &config, &ring_buffer, clock_start, &ev_tx);
                                    update_tray_status(tray_handle.as_ref(), active_session.as_ref());
                                } else {
                                    config = new_cfg;
                                    *ring_buffer.lock().expect("ring lock") = RamRingBuffer::new(
                                        config.clipping.required_buffer_secs(),
                                        calc_max_bytes(&config),
                                    );
                                }
                            } else {
                                config = new_cfg;
                            }
                            info!(
                                capture_restarted = capture_changed || buffer_changed,
                                "Hot-reloaded config.toml"
                            );
                        }
                        Err(err) => {
                            warn!(?err, "Failed to hot-reload config.toml; keeping previous settings");
                        }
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
        track_clip_write(
            &mut pending_clip_writes,
            handle_completed_clip(
                &completed,
                &config,
                &ring_buffer,
                active_session.as_ref(),
                latest_game_ctx.as_ref(),
                &reserved_clip_paths,
            ),
        );
    }
    if let Some(session) = active_session.take() {
        let _ = tokio::task::spawn_blocking(move || session.stop()).await;
    }
    for write_task in pending_clip_writes.drain(..) {
        let _ = write_task.await;
    }
    if let Some(hk) = hotkey_handle.take() {
        hk.stop();
    }
    if let Some(mut tray) = tray_handle.take() {
        tray.shutdown();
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
    ev_tx: &mpsc::Sender<GameEvent>,
) -> Option<ActiveSession> {
    let scaling = match game {
        GameKind::Cs2 => config.cs2.scaling,
        GameKind::Lol => config.lol.scaling,
    };
    let opts = CaptureOptions::from_config(config, scaling, Some(game));
    match start_capture_session(opts, Arc::clone(ring_buffer), clock_start) {
        Ok(video) => {
            let audio = start_audio_capture(
                &config.audio,
                Some(game),
                Arc::clone(ring_buffer),
                clock_start,
                Some(ev_tx.clone()),
            );
            info!(
                game = game.display_name(),
                encoder = %video.info.encoder_name,
                hw = video.info.hardware_accelerated,
                scaling = scaling.label(),
                capture_mode = config.video.capture_mode.label(),
                monitor = config.video.monitor_index,
                audio_tracks = audio.active_tracks.len(),
                hype_detector = config.audio.hype_detector.enabled,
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

fn track_clip_write(
    pending: &mut Vec<tokio::task::JoinHandle<()>>,
    handle: Option<tokio::task::JoinHandle<()>>,
) {
    pending.retain(|h| !h.is_finished());
    if let Some(h) = handle {
        pending.push(h);
    }
}

fn handle_completed_clip(
    clip: &CompletedClipRequest,
    config: &AppConfig,
    ring_buffer: &Arc<Mutex<RamRingBuffer>>,
    session: Option<&ActiveSession>,
    fallback_ctx: Option<&GameContext>,
    reserved_paths: &Arc<Mutex<HashSet<PathBuf>>>,
) -> Option<tokio::task::JoinHandle<()>> {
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
        return None;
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
                .map(|t| {
                    let mut meta = t.clone();
                    meta.stream_index = None;
                    meta
                })
                .collect()
        })
        .unwrap_or_default();

    let actual_start_ms = snapshot.actual_start_us / 1000;
    let actual_duration_ms = snapshot
        .actual_end_us
        .saturating_sub(snapshot.actual_start_us)
        / 1000;
    let markers = shift_markers_to_actual_start(clip, actual_start_ms);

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
        markers,
        title: None,
        favorite: false,
        map_name: clip
            .map_name
            .clone()
            .or_else(|| fallback_ctx.and_then(|c| c.map_name.clone())),
        champion: clip
            .champion
            .clone()
            .or_else(|| fallback_ctx.and_then(|c| c.champion.clone())),
        weapons: if !clip.weapons.is_empty() {
            clip.weapons.clone()
        } else {
            fallback_ctx
                .and_then(|c| c.weapon.clone())
                .into_iter()
                .collect()
        },
        match_info: clip
            .match_info
            .clone()
            .or_else(|| fallback_ctx.and_then(|c| c.match_info.clone())),
    };

    let game_dir = config.general.clips_dir.join(clip.game.folder_name());
    let out_path =
        unique_clip_path_reserved(&game_dir, &clip.suggested_filename(), reserved_paths);
    let audio_bps = config.audio.track_bitrate_kbps.saturating_mul(1000);
    let play_chime = config.general.play_sound_on_clip;
    let reserved_release = Arc::clone(reserved_paths);

    Some(tokio::task::spawn_blocking(move || {
        struct PathReservationGuard {
            set: Arc<Mutex<HashSet<PathBuf>>>,
            path: PathBuf,
        }
        impl Drop for PathReservationGuard {
            fn drop(&mut self) {
                if let Ok(mut guard) = self.set.lock() {
                    guard.remove(&self.path);
                }
            }
        }
        let _reservation = PathReservationGuard {
            set: reserved_release,
            path: out_path.clone(),
        };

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
    }))
}

async fn run_record_test(config: &AppConfig, secs: u64, scaling: ScalingMode) -> Result<()> {
    let (width, height, fps) = config.video.preset.dimensions_and_fps();
    let max_bytes = ((config.estimate_ring_buffer_mib() * 1.35) * 1024.0 * 1024.0) as usize;
    let ring_buffer = Arc::new(Mutex::new(RamRingBuffer::new(secs as u32 + 10, max_bytes)));
    let clock_start = Instant::now();

    let opts = CaptureOptions::from_config(config, scaling, None);
    let video = start_capture_session(opts, Arc::clone(&ring_buffer), clock_start)?;
    let audio = start_audio_capture(&config.audio, None, Arc::clone(&ring_buffer), clock_start, None);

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
                .map(|mut t| {
                    t.stream_index = None;
                    t
                })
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
                title: None,
                favorite: false,
                map_name: None,
                champion: None,
                weapons: Vec::new(),
                match_info: None,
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

fn read_file_mtime(path: &Path) -> Option<SystemTime> {
    std::fs::metadata(path).and_then(|m| m.modified()).ok()
}

fn shift_markers_to_actual_start(
    clip: &CompletedClipRequest,
    actual_start_ms: u64,
) -> Vec<ClipMarker> {
    clip.markers
        .iter()
        .cloned()
        .map(|mut m| {
            let event_ms = clip.start_ms.saturating_add(m.offset_ms);
            m.offset_ms = event_ms.saturating_sub(actual_start_ms);
            m
        })
        .collect()
}

#[cfg(test)]
fn unique_clip_path(dir: &Path, filename: &str) -> PathBuf {
    let empty = Arc::new(Mutex::new(HashSet::new()));
    unique_clip_path_reserved(dir, filename, &empty)
}

fn unique_clip_path_reserved(
    dir: &Path,
    filename: &str,
    reserved: &Arc<Mutex<HashSet<PathBuf>>>,
) -> PathBuf {
    let mut guard = reserved
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let is_available = |p: &Path, set: &HashSet<PathBuf>| {
        !set.contains(p) && !p.exists() && !p.with_extension("json").exists()
    };

    let candidate = dir.join(filename);
    if is_available(&candidate, &guard) {
        guard.insert(candidate.clone());
        return candidate;
    }
    let path = Path::new(filename);
    let stem = path
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("clip");
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("mp4");
    for n in 2..10_000u32 {
        let next = dir.join(format!("{stem}_{n}.{ext}"));
        if is_available(&next, &guard) {
            guard.insert(next.clone());
            return next;
        }
    }
    let fallback = dir.join(format!("{stem}_{}.{ext}", Utc::now().timestamp_millis()));
    guard.insert(fallback.clone());
    fallback
}

#[cfg(windows)]
struct SingleInstanceGuard(windows::Win32::Foundation::HANDLE);

#[cfg(windows)]
impl Drop for SingleInstanceGuard {
    fn drop(&mut self) {
        unsafe {
            let _ = windows::Win32::Foundation::CloseHandle(self.0);
        }
    }
}

#[cfg(not(windows))]
struct SingleInstanceGuard;

enum SingleInstanceResult {
    Acquired(#[cfg_attr(not(windows), allow(dead_code))] Option<SingleInstanceGuard>),
    #[cfg_attr(not(windows), allow(dead_code))]
    AlreadyRunning,
}

fn acquire_single_instance_guard() -> SingleInstanceResult {
    #[cfg(windows)]
    {
        use windows::core::PCWSTR;
        use windows::Win32::Foundation::{CloseHandle, GetLastError, ERROR_ALREADY_EXISTS};
        use windows::Win32::System::Threading::CreateMutexW;

        let wide: Vec<u16> = "Local\\ClutchBoxDaemonSingleInstance\0"
            .encode_utf16()
            .collect();
        unsafe {
            match CreateMutexW(None, false, PCWSTR::from_raw(wide.as_ptr())) {
                Ok(handle) => {
                    if GetLastError() == ERROR_ALREADY_EXISTS {
                        let _ = CloseHandle(handle);
                        SingleInstanceResult::AlreadyRunning
                    } else {
                        SingleInstanceResult::Acquired(Some(SingleInstanceGuard(handle)))
                    }
                }
                Err(err) => {
                    warn!(?err, "Failed to create single-instance mutex; continuing anyway");
                    SingleInstanceResult::Acquired(None)
                }
            }
        }
    }
    #[cfg(not(windows))]
    {
        SingleInstanceResult::Acquired(Some(SingleInstanceGuard))
    }
}

fn calc_max_bytes(config: &AppConfig) -> usize {
    ((config.estimate_ring_buffer_mib() * 1.35) * 1024.0 * 1024.0) as usize
}

fn update_tray_status(tray: Option<&TrayHandle>, session: Option<&ActiveSession>) {
    let Some(tray) = tray else { return };
    if let Some(session) = session {
        let msg = format!(
            "ClutchBox — Kayıtta: {} ({})",
            session.game.folder_name(),
            session.video.info.encoder_name
        );
        tray.set_status(&msg, &msg);
    } else {
        tray.set_status(
            "ClutchBox — Beklemede (CS2 & LoL)",
            "ClutchBox — Beklemede (CS2 & LoL izleniyor)",
        );
    }
}

fn capture_settings_changed(old: &AppConfig, new: &AppConfig) -> bool {
    old.video.preset != new.video.preset
        || old.video.codec != new.video.codec
        || old.video.bitrate_mbps_override != new.video.bitrate_mbps_override
        || old.video.keyframe_interval_secs != new.video.keyframe_interval_secs
        || old.video.capture_mode != new.video.capture_mode
        || old.video.monitor_index != new.video.monitor_index
        || old.audio != new.audio
        || old.cs2.scaling != new.cs2.scaling
        || old.lol.scaling != new.lol.scaling
}

fn buffer_budget_changed(old: &AppConfig, new: &AppConfig) -> bool {
    old.clipping.required_buffer_secs() != new.clipping.required_buffer_secs()
        || (old.estimate_ring_buffer_mib() - new.estimate_ring_buffer_mib()).abs() > 0.5
}

#[cfg(test)]
mod tests {
    use super::*;
    use clutchbox_core::config::{CaptureSourceMode, VideoPreset};

    #[test]
    fn capture_settings_changed_tracks_encoder_audio_and_scaling() {
        let base = AppConfig::default();
        assert!(!capture_settings_changed(&base, &base));

        let mut video_changed = base.clone();
        video_changed.video.preset = VideoPreset::P1440F60;
        assert!(capture_settings_changed(&base, &video_changed));

        let mut capture_mode_changed = base.clone();
        capture_mode_changed.video.capture_mode = CaptureSourceMode::GameWindow;
        assert!(capture_settings_changed(&base, &capture_mode_changed));

        let mut monitor_changed = base.clone();
        monitor_changed.video.monitor_index = 1;
        assert!(capture_settings_changed(&base, &monitor_changed));

        let mut audio_changed = base.clone();
        audio_changed.audio.mic_track_enabled = false;
        assert!(capture_settings_changed(&base, &audio_changed));

        let mut hype_changed = base.clone();
        hype_changed.audio.hype_detector.enabled = !base.audio.hype_detector.enabled;
        assert!(capture_settings_changed(&base, &hype_changed));

        let mut cs2_scaling_changed = base.clone();
        cs2_scaling_changed.cs2.scaling = ScalingMode::FitLetterbox;
        assert!(capture_settings_changed(&base, &cs2_scaling_changed));

        let mut lol_scaling_changed = base.clone();
        lol_scaling_changed.lol.scaling = ScalingMode::CropToFill;
        assert!(capture_settings_changed(&base, &lol_scaling_changed));

        let mut events_and_preroll_changed = base.clone();
        events_and_preroll_changed.cs2.events.kill = !base.cs2.events.kill;
        events_and_preroll_changed.lol.events.assist = !base.lol.events.assist;
        events_and_preroll_changed.clipping.pre_roll_secs += 5;
        assert!(!capture_settings_changed(&base, &events_and_preroll_changed));
    }

    #[test]
    fn buffer_budget_changed_tracks_secs_and_bitrate_estimate() {
        let base = AppConfig::default();
        assert!(!buffer_budget_changed(&base, &base));

        let mut preroll_changed = base.clone();
        preroll_changed.clipping.pre_roll_secs += 5;
        assert!(buffer_budget_changed(&base, &preroll_changed));

        let mut bitrate_changed = base.clone();
        bitrate_changed.video.bitrate_mbps_override = Some(35.0);
        assert!(buffer_budget_changed(&base, &bitrate_changed));

        let mut event_only_changed = base.clone();
        event_only_changed.cs2.events.kill = !base.cs2.events.kill;
        assert!(!buffer_budget_changed(&base, &event_only_changed));
    }

    #[test]
    fn unique_clip_path_avoids_mp4_and_json_collisions() {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("clock")
            .as_nanos();
        let dir = std::env::temp_dir().join(format!(
            "clutchbox_unique_clip_{}_{}",
            std::process::id(),
            nanos
        ));
        std::fs::create_dir_all(&dir).expect("create temp dir");

        let name = "CS2_2026-12-09_17-19-24_headshot.mp4";
        let p1 = unique_clip_path(&dir, name);
        assert_eq!(p1, dir.join(name));
        std::fs::write(&p1, b"mp4").expect("write p1");

        let p2 = unique_clip_path(&dir, name);
        assert_eq!(p2, dir.join("CS2_2026-12-09_17-19-24_headshot_2.mp4"));
        // Even if only the sidecar .json exists, it must advance to _3.
        std::fs::write(p2.with_extension("json"), b"{}").expect("write p2 json");

        let p3 = unique_clip_path(&dir, name);
        assert_eq!(p3, dir.join("CS2_2026-12-09_17-19-24_headshot_3.mp4"));

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn shift_markers_to_actual_start_aligns_offsets() {
        let clip = CompletedClipRequest {
            game: GameKind::Cs2,
            start_ms: 10_000,
            end_ms: 25_000,
            created_at: Utc::now(),
            primary_tag: "headshot".into(),
            markers: vec![ClipMarker {
                offset_ms: 10_000, // event occurred at 20_000ms
                kind: EventKind::Cs2Headshot,
                label: "Headshot".into(),
                detail: None,
            }],
            map_name: None,
            champion: None,
            weapons: Vec::new(),
            match_info: None,
        };

        // Keyframe aligned 600ms earlier (9_400ms) -> marker moves to 10_600ms
        let shifted_earlier = shift_markers_to_actual_start(&clip, 9_400);
        assert_eq!(shifted_earlier[0].offset_ms, 10_600);

        // Ring buffer trimmed 1_200ms later (11_200ms) -> marker moves to 8_800ms
        let shifted_later = shift_markers_to_actual_start(&clip, 11_200);
        assert_eq!(shifted_later[0].offset_ms, 8_800);
    }

    #[test]
    fn unique_clip_path_reserved_prevents_in_flight_same_second_collisions() {
        let dir = std::env::temp_dir().join(format!(
            "clutchbox_reserved_clip_{}",
            std::process::id()
        ));
        let reserved = Arc::new(Mutex::new(HashSet::new()));
        let name = "CS2_2026-12-09_21-45-00_manual_replay.mp4";

        // Neither file exists on disk yet; consecutive calls must still get distinct paths.
        let p1 = unique_clip_path_reserved(&dir, name, &reserved);
        let p2 = unique_clip_path_reserved(&dir, name, &reserved);
        assert_eq!(p1, dir.join(name));
        assert_eq!(p2, dir.join("CS2_2026-12-09_21-45-00_manual_replay_2.mp4"));
    }
}
