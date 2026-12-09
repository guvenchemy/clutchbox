use clutchbox_core::config::{AppConfig, VideoPreset};
use clutchbox_core::steam_gsi;
use std::fmt::Write;
use std::path::{Path, PathBuf};

pub fn discover_steam_roots() -> Vec<PathBuf> {
    let mut roots = Vec::new();

    #[cfg(windows)]
    {
        use winreg::enums::HKEY_CURRENT_USER;
        use winreg::RegKey;

        let hkcu = RegKey::predef(HKEY_CURRENT_USER);
        if let Ok(steam_key) = hkcu.open_subkey(r"Software\Valve\Steam") {
            if let Ok(path_str) = steam_key.get_value::<String, _>("SteamPath") {
                let p = PathBuf::from(path_str.replace('/', "\\"));
                if !roots.contains(&p) {
                    roots.push(p);
                }
            }
        }

        for candidate in [
            r"C:\Program Files (x86)\Steam",
            r"C:\Program Files\Steam",
            r"D:\Steam",
            r"D:\SteamLibrary",
            r"E:\Steam",
        ] {
            let p = PathBuf::from(candidate);
            if p.exists() && !roots.contains(&p) {
                roots.push(p);
            }
        }
    }

    #[cfg(not(windows))]
    {
        if let Ok(home) = std::env::var("HOME") {
            for rel in [".local/share/Steam", ".steam/steam"] {
                let p = PathBuf::from(&home).join(rel);
                if p.exists() && !roots.contains(&p) {
                    roots.push(p);
                }
            }
        }
    }

    roots
}

pub fn run_diagnostics(config: &AppConfig, config_path: &Path) -> String {
    let mut out = String::new();
    let _ = writeln!(out, "=== ClutchBox System Diagnostics ===");
    let _ = writeln!(out, "Config path : {}", config_path.display());
    let _ = writeln!(
        out,
        "Video target: {} ({:?}, {:.1} Mbps) -> Est. RAM ring buffer: {:.1} MiB",
        config.video.preset.label(),
        config.video.codec,
        config.video.effective_bitrate_mbps(),
        config.estimate_ring_buffer_mib()
    );
    let _ = writeln!(
        out,
        "Capture Mode: {} | Monitor Index: {}",
        config.video.capture_mode.label(),
        config.video.monitor_index
    );
    let _ = writeln!(
        out,
        "CS2 scaling : {} | LoL scaling: {} | GSI port: {}",
        config.cs2.scaling.label(),
        config.lol.scaling.label(),
        config.cs2.gsi_port
    );
    let _ = writeln!(
        out,
        "Audio tracks: Game={} | Comms={} ({}) | Mic={} ({}) @ {} kbps AAC",
        config.audio.game_track_enabled,
        config.audio.comms_track_enabled,
        config.audio.comms_process_name,
        config.audio.mic_track_enabled,
        config
            .audio
            .mic_device_name
            .as_deref()
            .unwrap_or("Default"),
        config.audio.track_bitrate_kbps
    );
    let _ = writeln!(
        out,
        "Hype Detector: enabled={} | sensitivity={:?} | cooldown={}s",
        config.audio.hype_detector.enabled,
        config.audio.hype_detector.sensitivity,
        config.audio.hype_detector.cooldown_secs
    );

    let monitors = clutchbox_capture::list_monitors();
    if monitors.is_empty() {
        let _ = writeln!(out, "Monitors    : none detected");
    } else {
        let _ = writeln!(out, "Monitors    :");
        for m in &monitors {
            let primary_tag = if m.is_primary { " (primary)" } else { "" };
            let _ = writeln!(
                out,
                "  [{}] {} ({}x{}){}",
                m.index, m.name, m.width, m.height, primary_tag
            );
        }
    }

    let mics = clutchbox_capture::audio::list_microphone_devices();
    if !mics.is_empty() {
        let _ = writeln!(out, "Microphones :");
        for (i, mic) in mics.iter().enumerate() {
            let _ = writeln!(out, "  [{i}] {mic}");
        }
    }

    let steam_roots = discover_steam_roots();
    match steam_gsi::find_cs2_cfg_dir(&steam_roots) {
        Some(cfg_dir) => {
            let gsi_file = cfg_dir.join(steam_gsi::GSI_FILENAME);
            let _ = writeln!(
                out,
                "CS2 cfg dir : {} (GSI installed: {})",
                cfg_dir.display(),
                gsi_file.exists()
            );
        }
        None => {
            let _ = writeln!(out, "CS2 cfg dir : Not detected (searched {steam_roots:?})");
        }
    }

    #[cfg(windows)]
    append_windows_diagnostics(&mut out);

    #[cfg(not(windows))]
    {
        let _ = writeln!(
            out,
            "\n[Non-Windows Host] GPU/DXGI and Media Foundation hardware encoder checks run on Windows."
        );
        let fallback_presets = VideoPreset::available_for_monitor(1920, 1080, 60);
        let labels: Vec<&str> = fallback_presets.iter().map(|p| p.label()).collect();
        let _ = writeln!(out, "Baseline presets: {}", labels.join(", "));
    }

    out
}

#[cfg(windows)]
fn append_windows_diagnostics(out: &mut String) {
    use std::ffi::c_void;
    use windows::core::{GUID, PWSTR};
    use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_MODE_DESC};
    use windows::Win32::Graphics::Dxgi::{CreateDXGIFactory1, IDXGIFactory1, DXGI_ENUM_MODES};
    use windows::Win32::Media::MediaFoundation::{
        IMFActivate, MFMediaType_Video, MFShutdown, MFStartup, MFTEnumEx, MFVideoFormat_H264,
        MFVideoFormat_HEVC, MFT_CATEGORY_VIDEO_ENCODER, MFT_ENUM_FLAG_HARDWARE,
        MFT_ENUM_FLAG_SORTANDFILTER, MFT_FRIENDLY_NAME_Attribute, MFT_REGISTER_TYPE_INFO,
        MFSTARTUP_NOSOCKET, MF_VERSION,
    };
    use windows::Win32::System::Com::{CoInitializeEx, CoTaskMemFree, CoUninitialize, COINIT_MULTITHREADED};

    let _ = writeln!(out, "\n--- GPUs & Displays (DXGI) ---");
    unsafe {
        let com_ok = CoInitializeEx(None, COINIT_MULTITHREADED).is_ok();

        match CreateDXGIFactory1::<IDXGIFactory1>() {
            Ok(factory) => {
                let mut idx = 0u32;
                while let Ok(adapter) = factory.EnumAdapters1(idx) {
                    if let Ok(desc) = adapter.GetDesc1() {
                        let name = utf16_z_to_string(&desc.Description);
                        let vram_mib = desc.DedicatedVideoMemory / (1024 * 1024);
                        let vendor = match desc.VendorId {
                            0x10DE => "NVIDIA",
                            0x1002 => "AMD",
                            0x8086 => "Intel",
                            0x1414 => "Microsoft",
                            _ => "Other",
                        };
                        let _ = writeln!(
                            out,
                            "GPU #{idx}: {name} [{vendor}] — {vram_mib} MiB VRAM"
                        );

                        let mut out_idx = 0u32;
                        while let Ok(output) = adapter.EnumOutputs(out_idx) {
                            let mut mode_count = 0u32;
                            if output
                                .GetDisplayModeList(
                                    DXGI_FORMAT_B8G8R8A8_UNORM,
                                    DXGI_ENUM_MODES(0),
                                    &mut mode_count,
                                    None,
                                )
                                .is_ok()
                                && mode_count > 0
                            {
                                let mut modes = vec![DXGI_MODE_DESC::default(); mode_count as usize];
                                if output
                                    .GetDisplayModeList(
                                        DXGI_FORMAT_B8G8R8A8_UNORM,
                                        DXGI_ENUM_MODES(0),
                                        &mut mode_count,
                                        Some(modes.as_mut_ptr()),
                                    )
                                    .is_ok()
                                {
                                    let max_w = modes.iter().map(|m| m.Width).max().unwrap_or(0);
                                    let max_h = modes.iter().map(|m| m.Height).max().unwrap_or(0);
                                    let max_hz = modes
                                        .iter()
                                        .filter_map(|m| {
                                            if m.RefreshRate.Denominator > 0 {
                                                Some(
                                                    (f64::from(m.RefreshRate.Numerator)
                                                        / f64::from(m.RefreshRate.Denominator))
                                                    .round()
                                                        as u32,
                                                )
                                            } else {
                                                None
                                            }
                                        })
                                        .max()
                                        .unwrap_or(60);
                                    let presets = VideoPreset::available_for_monitor(max_w, max_h, max_hz);
                                    let preset_labels: Vec<&str> =
                                        presets.iter().map(|p| p.label()).collect();
                                    let _ = writeln!(
                                        out,
                                        "  Display #{out_idx}: max {max_w}x{max_h} @ {max_hz} Hz"
                                    );
                                    let _ = writeln!(
                                        out,
                                        "    Supported presets: {}",
                                        preset_labels.join(", ")
                                    );
                                }
                            }
                            out_idx += 1;
                        }
                    }
                    idx += 1;
                }
            }
            Err(err) => {
                let _ = writeln!(out, "DXGI factory error: {err}");
            }
        }

        let _ = writeln!(out, "\n--- Hardware Video Encoders (Media Foundation MFT) ---");
        if let Err(err) = MFStartup(MF_VERSION, MFSTARTUP_NOSOCKET) {
            let _ = writeln!(out, "MFStartup failed: {err}");
        } else {
            // Canonical MFVideoFormat_AV1 GUID (FourCC 'AV01' + Media Foundation base GUID).
            let mf_av1_guid = GUID::from_values(
                u32::from_le_bytes(*b"AV01"),
                0x0000,
                0x0010,
                [0x80, 0x00, 0x00, 0xAA, 0x00, 0x38, 0x9B, 0x71],
            );

            let codecs = [
                ("H.264", MFVideoFormat_H264),
                ("HEVC ", MFVideoFormat_HEVC),
                ("AV1  ", mf_av1_guid),
            ];

            for (label, subtype) in codecs {
                let output_type = MFT_REGISTER_TYPE_INFO {
                    guidMajorType: MFMediaType_Video,
                    guidSubtype: subtype,
                };
                let mut activates_ptr: *mut Option<IMFActivate> = std::ptr::null_mut();
                let mut count: u32 = 0;

                let res = MFTEnumEx(
                    MFT_CATEGORY_VIDEO_ENCODER,
                    MFT_ENUM_FLAG_HARDWARE | MFT_ENUM_FLAG_SORTANDFILTER,
                    None,
                    Some(&output_type),
                    &mut activates_ptr,
                    &mut count,
                );

                match res {
                    Ok(()) if count > 0 && !activates_ptr.is_null() => {
                        let slice = std::slice::from_raw_parts_mut(activates_ptr, count as usize);
                        let mut names = Vec::new();
                        for slot in slice.iter_mut() {
                            if let Some(activate) = slot.take() {
                                let mut pwstr = PWSTR::null();
                                let mut len = 0u32;
                                if activate
                                    .GetAllocatedString(
                                        &MFT_FRIENDLY_NAME_Attribute,
                                        &mut pwstr,
                                        &mut len,
                                    )
                                    .is_ok()
                                {
                                    if let Ok(s) = pwstr.to_string() {
                                        names.push(s);
                                    }
                                    CoTaskMemFree(Some(pwstr.0 as *const c_void));
                                }
                            }
                        }
                        CoTaskMemFree(Some(activates_ptr as *const c_void));
                        let _ = writeln!(out, "{label}: SUPPORTED ({})", names.join(" | "));
                    }
                    Ok(()) => {
                        let _ = writeln!(out, "{label}: Not available in hardware");
                    }
                    Err(err) => {
                        let _ = writeln!(out, "{label}: Enumeration error ({err})");
                    }
                }
            }

            let _ = MFShutdown();
        }

        if com_ok {
            CoUninitialize();
        }
    }
}

#[cfg(windows)]
fn utf16_z_to_string(buf: &[u16]) -> String {
    let end = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
    String::from_utf16_lossy(&buf[..end])
}
