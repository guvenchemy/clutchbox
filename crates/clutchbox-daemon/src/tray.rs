use std::path::PathBuf;
use tokio::sync::mpsc;

#[cfg_attr(not(windows), allow(dead_code))]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TrayAction {
    ManualReplay,
    OpenClipsDir,
    OpenConfig,
    InstallCs2Gsi,
    OpenViewer,
    Quit,
}

#[cfg_attr(not(windows), allow(dead_code))]
#[derive(Debug, Clone)]
pub struct TrayInit {
    pub manual_hotkey: String,
    pub clips_dir: PathBuf,
    pub config_path: PathBuf,
}

/// Spawns the lightweight native Windows system tray on a dedicated Win32 message thread.
/// On non-Windows hosts this is a clean no-op.
pub fn spawn_system_tray(init: TrayInit, tx: mpsc::Sender<TrayAction>) {
    #[cfg(windows)]
    {
        let _ = std::thread::Builder::new()
            .name("clutchbox-tray".into())
            .spawn(move || run_windows_tray(init, tx));
    }

    #[cfg(not(windows))]
    {
        let _ = (init, tx);
        tracing::debug!("System tray is Windows-only; skipped on non-Windows host");
    }
}

/// Generates a crisp 32x32 RGBA icon (dark rounded square + emerald clutch ring + red rec dot)
/// so the single-file daemon `.exe` never depends on external `.ico` assets.
pub fn generate_tray_icon_rgba() -> (Vec<u8>, u32, u32) {
    const SIZE: u32 = 32;
    let mut rgba = vec![0u8; (SIZE * SIZE * 4) as usize];

    let cx = 15.5f32;
    let cy = 15.5f32;

    for y in 0..SIZE {
        for x in 0..SIZE {
            let idx = ((y * SIZE + x) * 4) as usize;
            let dx = x as f32 - cx;
            let dy = y as f32 - cy;
            let dist = (dx * dx + dy * dy).sqrt();

            // Rounded background badge
            let in_badge = (x >= 2 && x <= 29 && y >= 2 && y <= 29) && dist <= 17.5;
            if !in_badge {
                continue;
            }

            // Default dark slate background (#121826)
            let mut color = [18u8, 24, 38, 255];

            // Outer emerald ring ("C" shape open on the right)
            if (7.2..=11.5).contains(&dist) && !(dx > 3.5 && dy.abs() < 4.5) {
                color = [16, 185, 129, 255]; // emerald-500
            }

            // Center recording indicator dot (crimson red)
            if dist <= 3.6 {
                color = [239, 68, 68, 255]; // red-500
            }

            rgba[idx..idx + 4].copy_from_slice(&color);
        }
    }

    (rgba, SIZE, SIZE)
}

#[cfg(windows)]
fn run_windows_tray(init: TrayInit, tx: mpsc::Sender<TrayAction>) {
    use tray_icon::menu::{Menu, MenuEvent, MenuItem, PredefinedMenuItem};
    use tray_icon::{Icon, TrayIconBuilder};
    use windows::Win32::UI::WindowsAndMessaging::{
        DispatchMessageW, GetMessageW, TranslateMessage, MSG,
    };

    let (rgba, w, h) = generate_tray_icon_rgba();
    let icon = match Icon::from_rgba(rgba, w, h) {
        Ok(i) => i,
        Err(err) => {
            tracing::warn!(?err, "Failed to build tray icon");
            return;
        }
    };

    let status_item = MenuItem::new("ClutchBox — Monitoring CS2 & LoL", false, None);
    let replay_item = MenuItem::new(
        format!("Save Instant Replay ({})", init.manual_hotkey),
        true,
        None,
    );
    let clips_item = MenuItem::new("Open Clips Folder", true, None);
    let viewer_item = MenuItem::new("Open Clip Viewer", true, None);
    let config_item = MenuItem::new("Edit config.toml", true, None);
    let gsi_item = MenuItem::new("Install / Repair CS2 GSI", true, None);
    let quit_item = MenuItem::new("Quit ClutchBox", true, None);

    let replay_id = replay_item.id().clone();
    let clips_id = clips_item.id().clone();
    let viewer_id = viewer_item.id().clone();
    let config_id = config_item.id().clone();
    let gsi_id = gsi_item.id().clone();
    let quit_id = quit_item.id().clone();

    let menu = Menu::new();
    let _ = menu.append(&status_item);
    let _ = menu.append(&PredefinedMenuItem::separator());
    let _ = menu.append(&replay_item);
    let _ = menu.append(&clips_item);
    let _ = menu.append(&viewer_item);
    let _ = menu.append(&PredefinedMenuItem::separator());
    let _ = menu.append(&config_item);
    let _ = menu.append(&gsi_item);
    let _ = menu.append(&PredefinedMenuItem::separator());
    let _ = menu.append(&quit_item);

    let _tray = match TrayIconBuilder::new()
        .with_id("clutchbox-daemon-tray")
        .with_menu(Box::new(menu))
        .with_icon(icon)
        .with_tooltip("ClutchBox — Lightweight CS2 & LoL Auto-Clipper")
        .build()
    {
        Ok(t) => t,
        Err(err) => {
            tracing::warn!(?err, "Failed to create Windows system tray icon");
            return;
        }
    };

    tracing::info!(
        clips = %init.clips_dir.display(),
        config = %init.config_path.display(),
        "Windows system tray initialized"
    );

    // Forward tray menu clicks from `tray_icon`'s crossbeam channel into Tokio.
    let menu_tx = tx.clone();
    std::thread::Builder::new()
        .name("clutchbox-tray-events".into())
        .spawn(move || {
            let receiver = MenuEvent::receiver();
            while let Ok(event) = receiver.recv() {
                let action = if event.id == replay_id {
                    Some(TrayAction::ManualReplay)
                } else if event.id == clips_id {
                    Some(TrayAction::OpenClipsDir)
                } else if event.id == viewer_id {
                    Some(TrayAction::OpenViewer)
                } else if event.id == config_id {
                    Some(TrayAction::OpenConfig)
                } else if event.id == gsi_id {
                    Some(TrayAction::InstallCs2Gsi)
                } else if event.id == quit_id {
                    Some(TrayAction::Quit)
                } else {
                    None
                };

                if let Some(act) = action {
                    let is_quit = act == TrayAction::Quit;
                    if menu_tx.blocking_send(act).is_err() || is_quit {
                        break;
                    }
                }
            }
        })
        .ok();

    // Standard Win32 message loop required for Shell_NotifyIconW tray menu events.
    unsafe {
        let mut msg = MSG::default();
        while GetMessageW(&mut msg, None, 0, 0).as_bool() {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn generates_valid_32x32_rgba_tray_icon() {
        let (rgba, w, h) = generate_tray_icon_rgba();
        assert_eq!((w, h), (32, 32));
        assert_eq!(rgba.len(), 32 * 32 * 4);
        // Center pixel should be opaque red dot
        let center = ((16 * 32 + 16) * 4) as usize;
        assert_eq!(rgba[center + 3], 255);
        assert!(rgba[center] > 200);
    }
}
