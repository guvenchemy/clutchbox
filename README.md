# ClutchBox

Ultra-lightweight, zero-bloat Windows auto-clipper for **Counter-Strike 2** and **League of Legends**, written in Rust.

## Why ClutchBox?
- **No Electron bloat in-game:** Background daemon runs purely in Rust (~10–25 MB + RAM ring buffer). Viewer/trimmer runs as a completely separate process (0 MB RAM while gaming).
- **Zero SSD wear while gaming:** Continuous replay ring buffer lives in RAM and writes to disk only when a clip triggers.
- **Official zero-ban-risk APIs only:** Uses Valve CS2 Game State Integration (GSI) and Riot LoL Live Client Data API. Zero memory reading, zero DLL injection.
- **Multi-GPU hardware encoding:** Targets Windows Media Foundation Hardware MFTs (NVIDIA NVENC RTX 30/40/50+, AMD AMF, Intel QuickSync) with automatic codec detection (`Auto` / `H.264` / `HEVC` / `AV1`).
- **Smart Event Chaining:** Dynamic `pre_roll` + `post_roll` + multi-event merging so a 3K/Ace or LoL teamfight produces one continuous clip with timeline markers instead of overlapping duplicates.
- **CS2 4:3 Stretched ready:** GPU-side 16:9 stretch option without black bars or CPU overhead.
- **Multi-track audio without virtual drivers:** Planned Windows Process Loopback capture for separate Game, Discord/App, and Microphone tracks.

## Roadmap
- [x] **Stage 1 (Current):** Core Rust workspace, `config.toml`, GOP-aligned RAM ring buffer, smart event chainer, CS2 GSI HTTP server + Steam auto-installer, LoL Live Client poller, Windows hardware diagnostics (`--diagnose`), GitHub Actions Windows CI.
- [ ] **Stage 2:** Windows GPU capture (`WGC` / `DXGI`), D3D11 4:3 stretch, Media Foundation HW MFT encoder (`NVENC`/`AMF`/`QSV`), MP4 muxer, global manual replay hotkey.
- [ ] **Stage 3:** Multi-track WASAPI Process Loopback audio (Game + Discord + Mic) & Windows system tray.
- [ ] **Stage 4:** Separate Viewer & Trimmer desktop app (Tauri v2) with gallery, timeline event markers, live 3-track audio mixer, and FFmpeg export.

## Quick Start (Windows)
1. Download `clutchbox-daemon.exe` from GitHub Actions artifacts (or build with `cargo build --release`).
2. Run hardware & environment diagnostics:
   ```powershell
   .\clutchbox-daemon.exe --diagnose
   ```
3. Automatically install the CS2 Game State Integration config into your Steam CS2 directory:
   ```powershell
   .\clutchbox-daemon.exe --install-gsi
   ```
4. Test live CS2 & LoL event detection + smart clip chaining:
   ```powershell
   .\clutchbox-daemon.exe --listen-events
   ```
