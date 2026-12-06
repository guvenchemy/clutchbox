use thiserror::Error;
use tokio::sync::mpsc;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ParsedHotkey {
    pub alt: bool,
    pub ctrl: bool,
    pub shift: bool,
    pub win: bool,
    /// Windows Virtual-Key code (e.g. `0x79` for F10, `0x41` for 'A').
    pub vk: u32,
}

#[derive(Debug, Error)]
pub enum HotkeyError {
    #[error("hotkey string is empty")]
    Empty,
    #[error("unknown key or modifier '{0}' in hotkey")]
    UnknownToken(String),
    #[error("hotkey must contain a main key (e.g. 'Alt+F10')")]
    MissingKey,
}

/// Parses human-readable hotkey strings like `"Alt+F10"`, `"Ctrl+Shift+F9"`, `"F8"`.
pub fn parse_hotkey(spec: &str) -> Result<ParsedHotkey, HotkeyError> {
    let trimmed = spec.trim();
    if trimmed.is_empty() {
        return Err(HotkeyError::Empty);
    }

    let mut alt = false;
    let mut ctrl = false;
    let mut shift = false;
    let mut win = false;
    let mut vk: Option<u32> = None;

    for raw_part in trimmed.split('+') {
        let part = raw_part.trim();
        if part.is_empty() {
            continue;
        }
        match part.to_ascii_uppercase().as_str() {
            "ALT" => alt = true,
            "CTRL" | "CONTROL" => ctrl = true,
            "SHIFT" => shift = true,
            "WIN" | "SUPER" | "META" => win = true,
            key => {
                vk = Some(parse_vk(key).ok_or_else(|| HotkeyError::UnknownToken(part.to_string()))?);
            }
        }
    }

    Ok(ParsedHotkey {
        alt,
        ctrl,
        shift,
        win,
        vk: vk.ok_or(HotkeyError::MissingKey)?,
    })
}

fn parse_vk(key: &str) -> Option<u32> {
    if let Some(num) = key.strip_prefix('F') {
        if let Ok(n) = num.parse::<u32>() {
            if (1..=24).contains(&n) {
                return Some(0x70 + (n - 1)); // VK_F1..VK_F24
            }
        }
    }
    if key.len() == 1 {
        let b = key.as_bytes()[0];
        if b.is_ascii_uppercase() || b.is_ascii_digit() {
            return Some(u32::from(b));
        }
    }
    match key {
        "INSERT" | "INS" => Some(0x2D),
        "DELETE" | "DEL" => Some(0x2E),
        "HOME" => Some(0x24),
        "END" => Some(0x23),
        "PAGEUP" | "PGUP" => Some(0x21),
        "PAGEDOWN" | "PGDN" => Some(0x22),
        "PAUSE" => Some(0x13),
        "SPACE" => Some(0x20),
        _ => None,
    }
}

/// Spawns a global OS hotkey listener that sends `()` on `tx` whenever the hotkey is pressed.
pub fn spawn_global_hotkey(spec: &str, tx: mpsc::Sender<()>) -> Result<(), HotkeyError> {
    let parsed = parse_hotkey(spec)?;

    #[cfg(windows)]
    {
        let label = spec.to_string();
        std::thread::Builder::new()
            .name("clutchbox-hotkey".into())
            .spawn(move || run_windows_hotkey_loop(parsed, &label, tx))
            .ok();
    }

    #[cfg(not(windows))]
    {
        let _ = (parsed, tx);
        tracing::debug!(hotkey = spec, "Global hotkey listener is Windows-only; skipped on non-Windows host");
    }

    Ok(())
}

/// Plays a subtle system notification chime when a clip is saved.
pub fn play_clip_chime() {
    #[cfg(windows)]
    unsafe {
        use windows::Win32::System::Diagnostics::Debug::MessageBeep;
        // MB_OK (0x00000000) gentle system chime
        let _ = MessageBeep(windows::Win32::UI::WindowsAndMessaging::MESSAGEBOX_STYLE(0));
    }
}

#[cfg(windows)]
fn run_windows_hotkey_loop(hk: ParsedHotkey, label: &str, tx: mpsc::Sender<()>) {
    use windows::Win32::UI::Input::KeyboardAndMouse::{
        RegisterHotKey, UnregisterHotKey, HOT_KEY_MODIFIERS, MOD_ALT, MOD_CONTROL, MOD_NOREPEAT,
        MOD_SHIFT, MOD_WIN,
    };
    use windows::Win32::UI::WindowsAndMessaging::{GetMessageW, MSG, WM_HOTKEY};

    const HOTKEY_ID: i32 = 1;

    let mut mods = MOD_NOREPEAT;
    if hk.alt {
        mods |= MOD_ALT;
    }
    if hk.ctrl {
        mods |= MOD_CONTROL;
    }
    if hk.shift {
        mods |= MOD_SHIFT;
    }
    if hk.win {
        mods |= MOD_WIN;
    }
    let mods = HOT_KEY_MODIFIERS(mods.0);

    unsafe {
        if let Err(err) = RegisterHotKey(None, HOTKEY_ID, mods, hk.vk) {
            tracing::warn!(hotkey = label, ?err, "Failed to register global hotkey");
            return;
        }
        tracing::info!(hotkey = label, "Global manual replay hotkey registered");

        let mut msg = MSG::default();
        while GetMessageW(&mut msg, None, 0, 0).as_bool() {
            if msg.message == WM_HOTKEY && msg.wParam.0 == HOTKEY_ID as usize {
                if tx.blocking_send(()).is_err() {
                    break;
                }
            }
        }
        let _ = UnregisterHotKey(None, HOTKEY_ID);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_common_hotkeys() {
        let h1 = parse_hotkey("Alt+F10").unwrap();
        assert!(h1.alt && !h1.ctrl && !h1.shift);
        assert_eq!(h1.vk, 0x79); // VK_F10

        let h2 = parse_hotkey("Ctrl + Shift + K").unwrap();
        assert!(h2.ctrl && h2.shift && !h2.alt);
        assert_eq!(h2.vk, u32::from(b'K'));

        assert!(parse_hotkey("Alt+").is_err());
        assert!(parse_hotkey("").is_err());
    }
}
