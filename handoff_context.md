# ClutchBox — Handoff Context

- **Last updated:** 2026-12-09
- **Repo:** `/home/guvenchemy/everythig/projects/clutchbox` → `https://github.com/guvenchemy/clutchbox` (private, branch `main`)
- **Status:** `v0.2.0` complete (Stages 1–4 + `v0.1.1` hardening + `v0.2.0` feature upgrade: WGC game-window privacy mode, multi-monitor selection, automatic map/champion/weapon metadata & search, library favorites/rename/bulk-delete/storage-summary, Discord `<10 MB` export preset, pure-DSP laughter/hype voice auto-clipping). Waiting for real RTX 5070 Windows desktop testing after exams (Jan 12).

## Architecture Summary
- **Workspace crates (`Cargo.toml`, 54/54 unit tests passing):**
  - `crates/clutchbox-core`: `config.toml` schema (`VideoPreset`, `VideoCodec`, `CaptureSourceMode` Display/GameWindow, `monitor_index`, per-game `ScalingMode`, `HypeDetectorConfig`, 16 CS2 + 18 LoL event toggles, audio track config, live RAM ring buffer estimator), `EventChainer` (propagating `map_name`/`champion`/`weapons`/`match_info`), GOP-aligned `RamRingBuffer` with persistent H.264 SPS/PPS header caching across ring evictions, `ClipMetadata` (including `title`, `favorite`, `map_name`, `champion`, `weapons`, `match_info`), Steam `libraryfolders.vdf` + CS2 GSI installer.
  - `crates/clutchbox-games`: CS2 GSI HTTP server (`127.0.0.1:47321/cs2/gsi`, filters out spectated teammates, extracts prettified map name, weapon, and CT-T score) + LoL Live Client Data API poller (`https://127.0.0.1:2999`, Riot ID normalization, Shutdown streak tracking, active champion, map name, and `MM:SS` match time).
  - `crates/clutchbox-capture`: Multi-monitor DXGI enumeration (`list_monitors()` + `monitor_index`), optional Windows.Graphics.Capture (`WgcWindowCapturer` for Alt-Tab desktop privacy with seamless DXGI fallback), universal GPU `ScalingMode`, D3D11VideoProcessor + 4-slot NV12 pool + Media Foundation H.264 HW MFT (NVENC/AMF/QSV), WASAPI Process Loopback (Game + Discord root PID + Mic) + pure-Rust DSP + MF AAC-LC encoder + pure-DSP Laughter/Hype voice moment detector (`hype_detector.rs`, ~0 MB RAM, <0.05% CPU, dual-channel Comms+Mic awareness + cooldown), 4-track MP4 muxer with cached SPS/PPS fallback + A/V PTS alignment & AAC silence gap padding + `.json` sidecar, global manual hotkey (`Alt+F10`).
  - `crates/clutchbox-viewer-core`: Clip library scanner, favorite toggle, inline title rename, bulk delete + freed-bytes report, storage summary by game, path-traversal protection, FFmpeg trim + multi-track `amix` exporter + Discord `<10 MB` automatic bitrate/720p budget preset + cached `.m4a` preview demuxer, Settings & System Info API (including monitors list).
  - `crates/clutchbox-daemon`: Lightweight Windows background daemon (`clutchbox-daemon.exe`) with `--diagnose` (lists monitors, capture mode, hype detector), `--record-test`, `--install-gsi`, `--listen-events`, automatic `FreeConsole()` console hiding in tray mode, 5 MiB rotating file logging (`%APPDATA%\ClutchBox\logs\clutchbox.log`), live `config.toml` hot-reload (~2s), and dynamic Windows system tray status + `"Open Logs Folder"` menu item.
- **Standalone Tauri v2 Viewer (`apps/clutchbox-viewer/`):**
  - Excluded from root workspace so Linux `cargo test --workspace` needs no `webkit2gtk`.
  - `apps/clutchbox-viewer/src-tauri/`: Tauri v2 shell + localhost HTTP `Range` (`206`) media server (`127.0.0.1:0`) with CORS + 14 IPC commands.
  - `apps/clutchbox-viewer/ui/`: Zero-npm vanilla HTML/CSS/JS dark Moments-style UI with instant search across map/champion/weapon/title, ⭐ Favorites filter & toggle, inline title rename, multi-select bulk delete, live storage summary strip, timeline event markers, dual trim handles, live Web Audio API 3-track GainNode mixer, Discord `<10 MB` export preset, WGC/Multi-Monitor/Hype Detector settings, honest H.264 codec UI, and hot-reload Settings feedback.

- **Windows 1-Click Installer (`installer/clutchbox.iss`):**
  - Inno Setup 6 per-user installer (`ClutchBox-Setup-0.2.0-x86_64.exe`, zero UAC prompt, installs to `%LOCALAPPDATA%\Programs\ClutchBox`) bundling `clutchbox-daemon.exe`, `clutchbox-viewer.exe`, and static `ffmpeg.exe` fetched during CI, published automatically on GitHub Releases (`v0.2.0`).
  - Auto-runs `--install-gsi`, registers optional Windows auto-start (`HKCU\...\Run\ClutchBox`, also synced live by Viewer Settings via `autostart.rs`), creates Desktop + Start Menu shortcuts (including 1-click Diagnostics & 10s Record Test), and cleanly stops running ClutchBox processes on upgrade/uninstall.

## Next Concrete Steps (Windows Desktop Testing — After Jan 12)
1. Download **`ClutchBox-Setup-0.2.0-x86_64.exe`** from GitHub Releases (`v0.2.0`) on the RTX 5070 Windows desktop and double-click to install.
2. Run **ClutchBox Diagnostics** and **ClutchBox 10s Record Test** from the Start Menu to verify real RTX 5070 NVENC, multi-monitor listing, WASAPI loopback/mic capture, and 4-track MP4 playback.
3. Test **WGC Game-Window mode** (Alt-Tab privacy) and **Kahkaha/Coşku (Hype)** detector in live CS2 (4:3) and LoL matches with friends on Discord.
4. Open **ClutchBox Viewer** from desktop/tray to verify search/favorites/rename/bulk-delete, live 3-track audio mixing, Discord `<10 MB` export, and Settings hot-reload.
5. Inspect `%APPDATA%\ClutchBox\logs\clutchbox.log` (via tray **"Open Logs Folder"**) after first real hardware run and tune Media Foundation / WGC / WASAPI / Hype DSP thresholds; add HEVC/AV1 MP4 `hvcC`/`av1C` muxer support in a follow-up.
