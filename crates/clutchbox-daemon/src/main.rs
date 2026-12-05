mod diagnose;
mod process_watch;

use anyhow::Result;
use clap::Parser;
use clutchbox_core::chainer::EventChainer;
use clutchbox_core::config::AppConfig;
use clutchbox_core::events::GameEvent;
use clutchbox_core::steam_gsi;
use clutchbox_games::{cs2_gsi, lol_live};
use std::path::PathBuf;
use std::time::{Duration, Instant};
use tokio::sync::mpsc;
use tracing::{error, info, warn};
use tracing_subscriber::EnvFilter;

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

    /// Stage 1 live test mode: run CS2 GSI + LoL Live Client detectors and smart event chaining.
    #[arg(long)]
    listen_events: bool,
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

    // Default and `--listen-events` currently run the Stage 1 live event + chainer loop.
    if !cli.listen_events {
        info!("Starting ClutchBox daemon (Stage 1: Event & Chaining Engine active; Stage 2 GPU capture coming next)");
    } else {
        info!("Starting ClutchBox in --listen-events test mode");
    }

    info!(
        config_path = %cfg_path.display(),
        preset = config.video.preset.label(),
        codec = ?config.video.codec,
        est_ring_buffer_mib = format!("{:.1}", config.estimate_ring_buffer_mib()),
        cs2_stretch_16_9 = config.cs2.stretch_to_16_9,
        "Loaded ClutchBox configuration"
    );

    let clock_start = Instant::now();
    let (tx, mut rx) = mpsc::channel::<GameEvent>(256);

    if config.cs2.enabled {
        let cs2_tx = tx.clone();
        let port = config.cs2.gsi_port;
        let token = config.cs2.gsi_token.clone();
        tokio::spawn(async move {
            if let Err(err) = cs2_gsi::run_cs2_gsi_server(port, token, cs2_tx, clock_start).await {
                error!(?err, "CS2 GSI server exited with error");
            }
        });
    }

    if config.lol.enabled {
        let lol_tx = tx.clone();
        let poll_ms = config.lol.poll_interval_ms;
        tokio::spawn(async move {
            if let Err(err) = lol_live::run_lol_live_poller(poll_ms, lol_tx, clock_start).await {
                error!(?err, "LoL Live Client poller exited with error");
            }
        });
    }

    // Process watcher loop (detects cs2.exe / League of Legends.exe on Windows).
    tokio::spawn(async move {
        let mut last_active = None;
        let mut interval = tokio::time::interval(Duration::from_secs(2));
        loop {
            interval.tick().await;
            let active = process_watch::detect_running_game();
            if active != last_active {
                match active {
                    Some(game) => info!(game = game.display_name(), "Detected active game process"),
                    None => {
                        if let Some(prev) = last_active {
                            info!(game = prev.display_name(), "Game process exited; RAM ring buffer would be freed");
                        }
                    }
                }
                last_active = active;
            }
        }
    });

    let mut chainer = EventChainer::new();
    let mut tick = tokio::time::interval(Duration::from_millis(250));

    info!("Listening for CS2 & LoL events (Ctrl+C to exit)...");

    loop {
        tokio::select! {
            maybe_ev = rx.recv() => {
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
                    log_completed_clip(&completed);
                }
            }
            _ = tick.tick() => {
                let now_ms = clock_start.elapsed().as_millis() as u64;
                if let Some(completed) = chainer.tick(now_ms) {
                    log_completed_clip(&completed);
                }
            }
            _ = tokio::signal::ctrl_c() => {
                let now_ms = clock_start.elapsed().as_millis() as u64;
                if let Some(completed) = chainer.flush(now_ms) {
                    log_completed_clip(&completed);
                }
                info!("Shutting down ClutchBox daemon cleanly");
                break;
            }
        }
    }

    Ok(())
}

fn log_completed_clip(clip: &clutchbox_core::chainer::CompletedClipRequest) {
    let marker_summary: Vec<String> = clip
        .markers
        .iter()
        .map(|m| format!("{:.1}s {}", m.offset_ms as f64 / 1000.0, m.label))
        .collect();
    warn!(
        filename = %clip.suggested_filename(),
        duration_secs = format!("{:.1}", clip.duration_ms() as f64 / 1000.0),
        markers = %marker_summary.join(", "),
        "CLIP READY (Stage 2 will flush RAM ring buffer to MP4 here)"
    );
}
