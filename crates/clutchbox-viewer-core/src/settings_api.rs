use crate::exporter::find_ffmpeg;
use anyhow::{anyhow, Result};
use clutchbox_capture::audio::list_microphone_devices;
use clutchbox_core::config::AppConfig;
use clutchbox_core::steam_gsi;
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SettingsPayload {
    pub config: AppConfig,
    pub config_path: String,
    pub estimated_ram_mib: f64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SystemInfoPayload {
    pub ffmpeg_available: bool,
    pub ffmpeg_path: Option<String>,
    pub microphones: Vec<String>,
    pub monitors: Vec<clutchbox_capture::MonitorInfo>,
    pub cs2_cfg_dir: Option<String>,
    pub cs2_gsi_installed: bool,
    pub media_server_url: String,
}

/// Discovers candidate Steam installation roots across Windows and Linux without registry access.
pub fn discover_steam_roots() -> Vec<PathBuf> {
    let mut roots = Vec::new();

    #[cfg(windows)]
    {
        let mut candidates: Vec<PathBuf> = [
            r"C:\Program Files (x86)\Steam",
            r"C:\Program Files\Steam",
            r"D:\Steam",
            r"D:\SteamLibrary",
            r"E:\Steam",
            r"E:\SteamLibrary",
        ]
        .into_iter()
        .map(PathBuf::from)
        .collect();

        for env_key in ["PROGRAMFILES(X86)", "PROGRAMFILES", "LOCALAPPDATA"] {
            if let Some(base) = std::env::var_os(env_key) {
                candidates.push(PathBuf::from(base).join("Steam"));
            }
        }

        for p in candidates {
            if p.exists() && !roots.contains(&p) {
                roots.push(p);
            }
        }
    }

    #[cfg(not(windows))]
    {
        if let Some(home) = std::env::var_os("HOME") {
            let home_path = PathBuf::from(home);
            for rel in [
                ".local/share/Steam",
                ".steam/steam",
                ".var/app/com.valvesoftware.Steam/.local/share/Steam",
            ] {
                let p = home_path.join(rel);
                if p.exists() && !roots.contains(&p) {
                    roots.push(p);
                }
            }
        }
    }

    roots
}

/// Loads `config.toml` from `config_path` (creating defaults if absent) and returns UI payload.
pub fn load_settings(config_path: &Path) -> Result<SettingsPayload> {
    let mut config = AppConfig::load_or_create(config_path)?;
    if let Some(reg_enabled) = crate::autostart::is_windows_autostart_enabled() {
        config.general.start_with_windows = reg_enabled;
    }
    Ok(SettingsPayload {
        estimated_ram_mib: config.estimate_ring_buffer_mib(),
        config_path: config_path.to_string_lossy().into_owned(),
        config,
    })
}

/// Persists `config` to `config_path`, syncs Windows startup, and returns the refreshed `SettingsPayload`.
pub fn save_settings(config_path: &Path, config: &AppConfig) -> Result<SettingsPayload> {
    config.save(config_path)?;
    if let Err(err) = crate::autostart::sync_windows_autostart(config.general.start_with_windows) {
        tracing::warn!(
            ?err,
            enabled = config.general.start_with_windows,
            "Failed to sync Windows startup registry entry"
        );
    }
    Ok(SettingsPayload {
        config: config.clone(),
        config_path: config_path.to_string_lossy().into_owned(),
        estimated_ram_mib: config.estimate_ring_buffer_mib(),
    })
}

/// Collects host capabilities, ffmpeg availability, audio devices, and CS2 GSI installation status.
pub fn collect_system_info(media_server_url: String) -> SystemInfoPayload {
    let ffmpeg = find_ffmpeg();
    let steam_roots = discover_steam_roots();
    let cs2_cfg_dir_path = steam_gsi::find_cs2_cfg_dir(&steam_roots);
    let cs2_gsi_installed = cs2_cfg_dir_path
        .as_ref()
        .is_some_and(|dir| dir.join(steam_gsi::GSI_FILENAME).is_file());

    SystemInfoPayload {
        ffmpeg_available: ffmpeg.is_some(),
        ffmpeg_path: ffmpeg.map(|p| p.to_string_lossy().into_owned()),
        microphones: list_microphone_devices(),
        monitors: clutchbox_capture::list_monitors(),
        cs2_cfg_dir: cs2_cfg_dir_path.map(|p| p.to_string_lossy().into_owned()),
        cs2_gsi_installed,
        media_server_url,
    }
}

/// Locates CS2's `cfg` directory via `discover_steam_roots` and writes the GSI config file.
pub fn install_cs2_gsi(config: &AppConfig) -> Result<String> {
    let steam_roots = discover_steam_roots();
    let cfg_dir = steam_gsi::find_cs2_cfg_dir(&steam_roots)
        .ok_or_else(|| anyhow!(steam_gsi::GsiInstallError::Cs2NotFound))?;
    let target = steam_gsi::install_gsi_cfg_into(
        &cfg_dir,
        config.cs2.gsi_port,
        &config.cs2.gsi_token,
    )?;
    Ok(target.to_string_lossy().into_owned())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::sync::atomic::{AtomicU64, Ordering};

    static TEST_COUNTER: AtomicU64 = AtomicU64::new(0);

    #[test]
    fn load_and_save_settings_roundtrip() {
        let n = TEST_COUNTER.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "clutchbox_viewer_settings_{}_{}",
            std::process::id(),
            n
        ));
        let _ = fs::remove_dir_all(&dir);
        let cfg_path = dir.join("config.toml");

        let loaded = load_settings(&cfg_path).expect("load_settings");
        assert!(!loaded.config_path.is_empty());
        assert!(loaded.estimated_ram_mib > 0.0);
        assert!(cfg_path.is_file());

        let mut updated = loaded.config;
        updated.cs2.gsi_port = 48123;
        let saved = save_settings(&cfg_path, &updated).expect("save_settings");
        assert_eq!(saved.config.cs2.gsi_port, 48123);

        let reloaded = load_settings(&cfg_path).expect("reload");
        assert_eq!(reloaded.config.cs2.gsi_port, 48123);

        let _ = fs::remove_dir_all(&dir);
    }
}
