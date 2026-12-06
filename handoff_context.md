# ClutchBox — Handoff Context

- **Last updated:** 2026-12-06
- **Repo:** `/home/guvenchemy/everythig/projects/clutchbox` → `https://github.com/guvenchemy/clutchbox` (private, branch `main`)
- **Status:** Stages 1–4 implemented (Daemon + Viewer).

## Architecture Summary
- **Workspace crates (`Cargo.toml`):**
  - `crates/clutchbox-core`: `config.toml` schema (presets, codecs, per-game `ScalingMode`, 16 CS2 + 18 LoL event toggles, audio track config, live RAM ring buffer estimator), `EventChainer`, GOP-aligned `RamRingBuffer`, `ClipMetadata`, Steam `libraryfolders.vdf` + CS2 GSI installer.
  - `crates/clutchbox-games`: CS2 GSI HTTP server (`127.0.0.1:47321/cs2/gsi`, filters out spectated teammates) + LoL Live Client Data API poller (`https://127.0.0.1:2999`, Riot ID normalization, Shutdown streak tracking).
  - `crates/clutchbox-capture`: Universal GPU `ScalingMode` (`stretch_to_fill` / `fit_letterbox` / `crop_to_fill` for 4:3, 1:1, 5:4, 16:10, 21:9), DXGI Desktop Duplication + D3D11VideoProcessor + 4-slot NV12 pool + Media Foundation H.264 HW MFT (NVENC/AMF/QSV), WASAPI Process Loopback (Game + Discord root PID + Mic) + pure-Rust DSP + MF AAC-LC encoder, 4-track MP4 muxer + `.json` sidecar, global manual hotkey (`Alt+F10`).
  - `crates/clutchbox-viewer-core`: Clip library scanner/deleter with path-traversal protection, FFmpeg trim + multi-track `amix` exporter + cached `.m4a` preview demuxer, Settings & System Info API.
  - `crates/clutchbox-daemon`: Lightweight Windows background daemon (`clutchbox-daemon.exe`) with `--diagnose`, `--record-test`, `--install-gsi`, `--listen-events`, and native Windows system tray (`tray-icon`).
- **Standalone Tauri v2 Viewer (`apps/clutchbox-viewer/`):**
  - Excluded from root workspace so Linux `cargo test --workspace` needs no `webkit2gtk`.
  - `apps/clutchbox-viewer/src-tauri/`: Tauri v2 shell + localhost HTTP `Range` (`206`) media server (`127.0.0.1:0`) with CORS + 10 IPC commands.
  - `apps/clutchbox-viewer/ui/`: Zero-npm vanilla HTML/CSS/JS dark Moments-style UI with gallery, timeline event markers, dual trim handles, live Web Audio API 3-track GainNode mixer, and full Settings editor.

- **Windows 1-Click Installer (`installer/clutchbox.iss`):**
  - Inno Setup 6 per-user installer (`ClutchBox-Setup-0.1.0-x86_64.exe`, zero UAC prompt, installs to `%LOCALAPPDATA%\Programs\ClutchBox`) bundling `clutchbox-daemon.exe`, `clutchbox-viewer.exe`, and static `ffmpeg.exe` fetched during CI.
  - Auto-runs `--install-gsi`, registers optional Windows auto-start (`HKCU\...\Run\ClutchBox`, also synced live by Viewer Settings via `autostart.rs`), creates Desktop + Start Menu shortcuts (including 1-click Diagnostics & 10s Record Test), and cleanly stops running ClutchBox processes on upgrade/uninstall.

## Next Concrete Steps (Windows Desktop Testing)
1. Download **`ClutchBox-Setup-x86_64`** (`ClutchBox-Setup-0.1.0-x86_64.exe`) from GitHub Actions on the RTX 5070 Windows desktop and double-click to install.
2. Run **ClutchBox Diagnostics** and **ClutchBox 10s Record Test** from the Start Menu to verify real RTX 5070 NVENC, WASAPI loopback/mic capture, and 4-track MP4 playback.
3. Open **ClutchBox Viewer** from desktop/tray to verify clip playback, timeline markers, live 3-track audio mixing, trim+export (bundled `ffmpeg.exe`), and Settings save.
4. Capture any driver/runtime logs (`RUST_LOG=debug`) from first real hardware run and tune Media Foundation / WASAPI edge cases if needed; optionally add HEVC/AV1 MP4 `hvcC`/`av1C` muxer support in a follow-up.
