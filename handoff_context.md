# ClutchBox — Handoff Context

- **Last updated:** 2026-12-09
- **Repo:** `/home/guvenchemy/everythig/projects/clutchbox` → `https://github.com/guvenchemy/clutchbox` (private, branch `main`)
- **Status:** `v0.1.1` complete (Stages 1–4 + 6 pre-hardware hardening fixes + 1-click Windows installer). Waiting for real RTX 5070 Windows desktop testing after exams (Jan 12).

## Architecture Summary
- **Workspace crates (`Cargo.toml`, 42/42 unit tests passing):**
  - `crates/clutchbox-core`: `config.toml` schema (presets, codecs, per-game `ScalingMode`, 16 CS2 + 18 LoL event toggles, audio track config, live RAM ring buffer estimator), `EventChainer`, GOP-aligned `RamRingBuffer` with persistent H.264 SPS/PPS header caching across ring evictions, `ClipMetadata`, Steam `libraryfolders.vdf` + CS2 GSI installer.
  - `crates/clutchbox-games`: CS2 GSI HTTP server (`127.0.0.1:47321/cs2/gsi`, filters out spectated teammates) + LoL Live Client Data API poller (`https://127.0.0.1:2999`, Riot ID normalization, Shutdown streak tracking).
  - `crates/clutchbox-capture`: Universal GPU `ScalingMode` (`stretch_to_fill` / `fit_letterbox` / `crop_to_fill` for 4:3, 1:1, 5:4, 16:10, 21:9), DXGI Desktop Duplication + D3D11VideoProcessor + 4-slot NV12 pool + Media Foundation H.264 HW MFT (NVENC/AMF/QSV), WASAPI Process Loopback (Game + Discord root PID + Mic) + pure-Rust DSP + MF AAC-LC encoder, 4-track MP4 muxer with cached SPS/PPS fallback + A/V PTS alignment & AAC silence gap padding + `.json` sidecar, global manual hotkey (`Alt+F10`).
  - `crates/clutchbox-viewer-core`: Clip library scanner/deleter with path-traversal protection, FFmpeg trim + multi-track `amix` exporter + cached `.m4a` preview demuxer, Settings & System Info API.
  - `crates/clutchbox-daemon`: Lightweight Windows background daemon (`clutchbox-daemon.exe`) with `--diagnose`, `--record-test`, `--install-gsi`, `--listen-events`, automatic `FreeConsole()` console hiding in tray mode, 5 MiB rotating file logging (`%APPDATA%\ClutchBox\logs\clutchbox.log`), live `config.toml` hot-reload (~2s), and dynamic Windows system tray status + `"Open Logs Folder"` menu item.
- **Standalone Tauri v2 Viewer (`apps/clutchbox-viewer/`):**
  - Excluded from root workspace so Linux `cargo test --workspace` needs no `webkit2gtk`.
  - `apps/clutchbox-viewer/src-tauri/`: Tauri v2 shell + localhost HTTP `Range` (`206`) media server (`127.0.0.1:0`) with CORS + 10 IPC commands.
  - `apps/clutchbox-viewer/ui/`: Zero-npm vanilla HTML/CSS/JS dark Moments-style UI with gallery, timeline event markers, dual trim handles, live Web Audio API 3-track GainNode mixer, honest H.264 codec UI (HEVC/AV1 clearly marked coming soon), and hot-reload Settings feedback.

- **Windows 1-Click Installer (`installer/clutchbox.iss`):**
  - Inno Setup 6 per-user installer (`ClutchBox-Setup-0.1.1-x86_64.exe`, zero UAC prompt, installs to `%LOCALAPPDATA%\Programs\ClutchBox`) bundling `clutchbox-daemon.exe`, `clutchbox-viewer.exe`, and static `ffmpeg.exe` fetched during CI, published automatically on GitHub Releases (`v0.1.1`).
  - Auto-runs `--install-gsi`, registers optional Windows auto-start (`HKCU\...\Run\ClutchBox`, also synced live by Viewer Settings via `autostart.rs`), creates Desktop + Start Menu shortcuts (including 1-click Diagnostics & 10s Record Test), and cleanly stops running ClutchBox processes on upgrade/uninstall.

## Next Concrete Steps (Windows Desktop Testing — After Jan 12)
1. Download **`ClutchBox-Setup-0.1.1-x86_64.exe`** from GitHub Releases (`v0.1.1`) on the RTX 5070 Windows desktop and double-click to install.
2. Run **ClutchBox Diagnostics** and **ClutchBox 10s Record Test** from the Start Menu to verify real RTX 5070 NVENC, WASAPI loopback/mic capture, and 4-track MP4 playback.
3. Open **ClutchBox Viewer** from desktop/tray to verify clip playback, timeline markers, live 3-track audio mixing, trim+export (bundled `ffmpeg.exe`), and Settings hot-reload.
4. Inspect `%APPDATA%\ClutchBox\logs\clutchbox.log` (via tray **"Open Logs Folder"**) after first real hardware run and tune Media Foundation / WASAPI edge cases if needed; add HEVC/AV1 MP4 `hvcC`/`av1C` muxer support in a follow-up.
