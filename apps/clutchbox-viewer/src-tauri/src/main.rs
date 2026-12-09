#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod media_server;

use clutchbox_core::config::AppConfig;
use clutchbox_viewer_core::{
    exporter::{
        cleanup_preview_cache_for_clip, export_trimmed_clip, extract_preview_audio_tracks,
        PreviewAudioTrack, TrimExportRequest, TrimExportResult,
    },
    library::{
        self, compute_storage_summary, scan_clips, BulkDeleteResult, ClipEntry, StorageSummary,
    },
    settings_api::{
        self, collect_system_info, load_settings, SettingsPayload, SystemInfoPayload,
    },
};
use std::{
    collections::HashSet,
    path::PathBuf,
    sync::{Arc, RwLock},
};
use tauri::{Manager, State};
use tracing::{error, info, warn};
use tracing_subscriber::EnvFilter;

struct AppState {
    config_path: PathBuf,
    clips_dir: Arc<RwLock<PathBuf>>,
    cache_dir: PathBuf,
    media_server_url: String,
}

impl AppState {
    fn current_clips_dir(&self) -> PathBuf {
        self.clips_dir
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
    }
}

#[tauri::command]
async fn get_system_info(state: State<'_, AppState>) -> Result<SystemInfoPayload, String> {
    let media_server_url = state.media_server_url.clone();
    tokio::task::spawn_blocking(move || collect_system_info(media_server_url))
        .await
        .map_err(|err| format!("Failed to collect system info: {err}"))
}

#[tauri::command]
async fn list_clips(state: State<'_, AppState>) -> Result<Vec<ClipEntry>, String> {
    let clips_dir = state.current_clips_dir();
    tokio::task::spawn_blocking(move || scan_clips(&clips_dir))
        .await
        .map_err(|err| format!("Clip scan task failed: {err}"))?
        .map_err(|err| err.to_string())
}

#[tauri::command]
async fn delete_clip(clip_id: String, state: State<'_, AppState>) -> Result<(), String> {
    let clips_dir = state.current_clips_dir();
    let cache_dir = state.cache_dir.clone();
    tokio::task::spawn_blocking(move || {
        library::delete_clip(&clips_dir, &clip_id)?;
        cleanup_preview_cache_for_clip(&cache_dir, &clip_id);
        Ok::<(), anyhow::Error>(())
    })
    .await
    .map_err(|err| format!("Delete clip task failed: {err}"))?
    .map_err(|err| err.to_string())
}

#[tauri::command]
async fn set_clip_favorite(
    clip_id: String,
    favorite: bool,
    state: State<'_, AppState>,
) -> Result<ClipEntry, String> {
    let clips_dir = state.current_clips_dir();
    tokio::task::spawn_blocking(move || library::set_clip_favorite(&clips_dir, &clip_id, favorite))
        .await
        .map_err(|err| format!("Set clip favorite task failed: {err}"))?
        .map_err(|err| err.to_string())
}

#[tauri::command]
async fn rename_clip_title(
    clip_id: String,
    title: Option<String>,
    state: State<'_, AppState>,
) -> Result<ClipEntry, String> {
    let clips_dir = state.current_clips_dir();
    tokio::task::spawn_blocking(move || library::rename_clip_title(&clips_dir, &clip_id, title))
        .await
        .map_err(|err| format!("Rename clip title task failed: {err}"))?
        .map_err(|err| err.to_string())
}

#[tauri::command]
async fn delete_clips_bulk(
    clip_ids: Vec<String>,
    state: State<'_, AppState>,
) -> Result<BulkDeleteResult, String> {
    let clips_dir = state.current_clips_dir();
    let cache_dir = state.cache_dir.clone();
    tokio::task::spawn_blocking(move || {
        let res = library::delete_clips_bulk(&clips_dir, &clip_ids);
        let failed_ids: HashSet<&str> = res
            .failed
            .iter()
            .filter_map(|msg| msg.split(':').next())
            .collect();
        for id in &clip_ids {
            if !failed_ids.contains(id.as_str()) {
                cleanup_preview_cache_for_clip(&cache_dir, id);
            }
        }
        res
    })
    .await
    .map_err(|err| format!("Bulk delete clips task failed: {err}"))
}

#[tauri::command]
async fn get_storage_summary(state: State<'_, AppState>) -> Result<StorageSummary, String> {
    let clips_dir = state.current_clips_dir();
    tokio::task::spawn_blocking(move || {
        let clips = scan_clips(&clips_dir).map_err(|err| err.to_string())?;
        Ok(compute_storage_summary(&clips))
    })
    .await
    .map_err(|err| format!("Storage summary task failed: {err}"))?
}

#[tauri::command]
async fn prepare_audio_tracks(
    clip_id: String,
    state: State<'_, AppState>,
) -> Result<Vec<PreviewAudioTrack>, String> {
    let clips_dir = state.current_clips_dir();
    let cache_dir = state.cache_dir.clone();

    tokio::task::spawn_blocking(move || {
        let clips = scan_clips(&clips_dir).map_err(|err| err.to_string())?;
        let clip = clips
            .into_iter()
            .find(|c| c.id == clip_id)
            .ok_or_else(|| format!("Clip not found: {clip_id}"))?;

        extract_preview_audio_tracks(&clips_dir, &cache_dir, &clip_id, &clip.audio_tracks)
            .map_err(|err| err.to_string())
    })
    .await
    .map_err(|err| format!("Audio track extraction task failed: {err}"))?
}

#[tauri::command]
async fn export_clip(
    request: TrimExportRequest,
    state: State<'_, AppState>,
) -> Result<TrimExportResult, String> {
    let clips_dir = state.current_clips_dir();
    tokio::task::spawn_blocking(move || export_trimmed_clip(&clips_dir, &request))
        .await
        .map_err(|err| format!("Export task failed: {err}"))?
        .map_err(|err| err.to_string())
}

#[tauri::command]
async fn get_settings(state: State<'_, AppState>) -> Result<SettingsPayload, String> {
    let config_path = state.config_path.clone();
    let clips_dir_lock = Arc::clone(&state.clips_dir);

    tokio::task::spawn_blocking(move || {
        let payload = load_settings(&config_path).map_err(|err| err.to_string())?;
        if let Ok(mut guard) = clips_dir_lock.write() {
            *guard = payload.config.general.clips_dir.clone();
        }
        Ok(payload)
    })
    .await
    .map_err(|err| format!("Load settings task failed: {err}"))?
}

#[tauri::command]
async fn save_settings(
    config: AppConfig,
    state: State<'_, AppState>,
) -> Result<SettingsPayload, String> {
    let config_path = state.config_path.clone();
    let clips_dir_lock = Arc::clone(&state.clips_dir);

    tokio::task::spawn_blocking(move || {
        let payload =
            settings_api::save_settings(&config_path, &config).map_err(|err| err.to_string())?;
        if let Ok(mut guard) = clips_dir_lock.write() {
            *guard = payload.config.general.clips_dir.clone();
        }
        Ok(payload)
    })
    .await
    .map_err(|err| format!("Save settings task failed: {err}"))?
}

#[tauri::command]
fn estimate_ram(config: AppConfig) -> f64 {
    config.estimate_ring_buffer_mib()
}

#[tauri::command]
async fn install_cs2_gsi(state: State<'_, AppState>) -> Result<String, String> {
    let config_path = state.config_path.clone();
    tokio::task::spawn_blocking(move || {
        let config = AppConfig::load_or_create(&config_path).map_err(|err| err.to_string())?;
        settings_api::install_cs2_gsi(&config).map_err(|err| err.to_string())
    })
    .await
    .map_err(|err| format!("CS2 GSI installation task failed: {err}"))?
}

#[tauri::command]
async fn open_clips_folder(state: State<'_, AppState>) -> Result<(), String> {
    let clips_dir = state.current_clips_dir();
    if let Err(err) = std::fs::create_dir_all(&clips_dir) {
        warn!(?err, path = %clips_dir.display(), "Could not pre-create clips directory");
    }

    #[cfg(windows)]
    let spawn_res = std::process::Command::new("explorer.exe")
        .arg(&clips_dir)
        .spawn();

    #[cfg(not(windows))]
    let spawn_res = std::process::Command::new("xdg-open")
        .arg(&clips_dir)
        .spawn();

    spawn_res
        .map(|_| ())
        .map_err(|err| format!("Failed to open clips folder {}: {err}", clips_dir.display()))
}

fn main() {
    tracing_subscriber::fmt()
        .with_env_filter(
            EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info")),
        )
        .init();

    let config_path = AppConfig::default_config_path().unwrap_or_else(|err| {
        warn!(?err, "Falling back to local config.toml path");
        PathBuf::from("config.toml")
    });

    let initial_config = match AppConfig::load_or_create(&config_path) {
        Ok(cfg) => cfg,
        Err(err) => {
            error!(?err, path = %config_path.display(), "Failed to load config; using defaults");
            AppConfig::default()
        }
    };

    let clips_dir = Arc::new(RwLock::new(initial_config.general.clips_dir.clone()));

    let media_runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .expect("failed to build background Tokio runtime for media server");
    let media_rt_handle = media_runtime.handle().clone();

    let app = tauri::Builder::default()
        .setup(move |app| {
            let cache_dir = app
                .path()
                .app_cache_dir()
                .unwrap_or_else(|_| std::env::temp_dir().join("clutchbox-viewer-cache"))
                .join("audio_preview");

            let media_server_url = media_rt_handle.block_on(media_server::start_media_server(
                Arc::clone(&clips_dir),
                cache_dir.clone(),
            ))?;

            info!(
                config_path = %config_path.display(),
                "ClutchBox Viewer initialized"
            );

            app.manage(AppState {
                config_path,
                clips_dir,
                cache_dir,
                media_server_url,
            });
            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            get_system_info,
            list_clips,
            delete_clip,
            set_clip_favorite,
            rename_clip_title,
            delete_clips_bulk,
            get_storage_summary,
            prepare_audio_tracks,
            export_clip,
            get_settings,
            save_settings,
            estimate_ram,
            install_cs2_gsi,
            open_clips_folder,
        ])
        .build(tauri::generate_context!())
        .expect("error while building ClutchBox Viewer");

    app.run(|_, _| {});
}
