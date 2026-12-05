use clutchbox_core::events::GameKind;

/// Checks whether a supported game (`cs2.exe` or `League of Legends.exe`) is currently running.
#[cfg(windows)]
pub fn detect_running_game() -> Option<GameKind> {
    use std::mem::size_of;
    use windows::Win32::Foundation::CloseHandle;
    use windows::Win32::System::Diagnostics::ToolHelp::{
        CreateToolhelp32Snapshot, Process32FirstW, Process32NextW, PROCESSENTRY32W,
        TH32CS_SNAPPROCESS,
    };

    unsafe {
        let snapshot = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0).ok()?;
        let mut entry = PROCESSENTRY32W {
            dwSize: size_of::<PROCESSENTRY32W>() as u32,
            ..Default::default()
        };

        let mut found = None;
        if Process32FirstW(snapshot, &mut entry).is_ok() {
            loop {
                let end = entry
                    .szExeFile
                    .iter()
                    .position(|&c| c == 0)
                    .unwrap_or(entry.szExeFile.len());
                let exe = String::from_utf16_lossy(&entry.szExeFile[..end]);
                if exe.eq_ignore_ascii_case("cs2.exe") {
                    found = Some(GameKind::Cs2);
                    break;
                }
                if exe.eq_ignore_ascii_case("League of Legends.exe") {
                    found = Some(GameKind::Lol);
                    break;
                }
                if Process32NextW(snapshot, &mut entry).is_err() {
                    break;
                }
            }
        }
        let _ = CloseHandle(snapshot);
        found
    }
}

#[cfg(not(windows))]
pub fn detect_running_game() -> Option<GameKind> {
    None
}
