use anyhow::Result;
use std::path::{Path, PathBuf};

#[cfg(windows)]
const RUN_KEY_PATH: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";
#[cfg(windows)]
const VALUE_NAME: &str = "ClutchBox";

/// Resolves the `clutchbox-daemon` executable path next to the current executable.
pub fn resolve_daemon_exe_path() -> Option<PathBuf> {
    let exe_name = if cfg!(windows) {
        "clutchbox-daemon.exe"
    } else {
        "clutchbox-daemon"
    };

    let current_exe = std::env::current_exe().ok()?;
    let dir = current_exe.parent()?;
    let candidate = dir.join(exe_name);
    candidate.is_file().then_some(candidate)
}

/// Formats the daemon executable path as a quoted command string for the Windows Run key.
pub fn format_run_command(daemon_path: &Path) -> String {
    format!("\"{}\"", daemon_path.display())
}

/// Synchronizes the Windows per-user Run registry entry with `enabled`.
#[cfg(windows)]
pub fn sync_windows_autostart(enabled: bool) -> Result<()> {
    use anyhow::Context;
    use std::io::ErrorKind;
    use winreg::enums::HKEY_CURRENT_USER;
    use winreg::RegKey;

    let hkcu = RegKey::predef(HKEY_CURRENT_USER);
    let (run_key, _) = hkcu
        .create_subkey(RUN_KEY_PATH)
        .with_context(|| format!("failed to open or create HKCU\\{RUN_KEY_PATH}"))?;

    if enabled {
        let daemon_path = resolve_daemon_exe_path()
            .or_else(|| {
                std::env::var_os("LOCALAPPDATA").map(|base| {
                    PathBuf::from(base)
                        .join("Programs")
                        .join("ClutchBox")
                        .join("clutchbox-daemon.exe")
                })
            })
            .context("could not resolve clutchbox-daemon.exe path for Windows startup")?;
        let command = format_run_command(&daemon_path);
        run_key
            .set_value(VALUE_NAME, &command)
            .with_context(|| format!("failed to set Run value {VALUE_NAME}"))?;
    } else {
        match run_key.delete_value(VALUE_NAME) {
            Ok(()) => {}
            Err(err) if err.kind() == ErrorKind::NotFound => {}
            Err(err) => {
                return Err(err).with_context(|| format!("failed to delete Run value {VALUE_NAME}"));
            }
        }
    }

    Ok(())
}

/// No-op on non-Windows platforms; logs a debug message and returns `Ok(())`.
#[cfg(not(windows))]
pub fn sync_windows_autostart(enabled: bool) -> Result<()> {
    tracing::debug!(
        enabled,
        "Skipping Windows startup registry sync on non-Windows platform"
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn format_run_command_quotes_path() {
        let path = Path::new(r"C:\Program Files\ClutchBox\clutchbox-daemon.exe");
        assert_eq!(
            format_run_command(path),
            r#""C:\Program Files\ClutchBox\clutchbox-daemon.exe""#
        );
    }

    #[cfg(not(windows))]
    #[test]
    fn sync_windows_autostart_is_noop_on_non_windows() {
        assert!(sync_windows_autostart(true).is_ok());
        assert!(sync_windows_autostart(false).is_ok());
    }
}
