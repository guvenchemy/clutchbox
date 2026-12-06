# ClutchBox

Ultra-lightweight, zero-bloat Windows auto-clipper for **Counter-Strike 2** and **League of Legends**, written in Rust.

## Why ClutchBox?
- **No Electron bloat in-game:** Background daemon runs purely in Rust (~10–25 MB + RAM ring buffer). Viewer/trimmer runs as a completely separate process (0 MB RAM while gaming).
- **Zero SSD wear while gaming:** Continuous replay ring buffer lives in RAM and writes to disk only when a clip triggers.
- **Official zero-ban-risk APIs only:** Uses Valve CS2 Game State Integration (GSI) and Riot LoL Live Client Data API. Zero memory reading, zero DLL injection.
- **Multi-GPU hardware encoding:** Targets Windows Media Foundation Hardware MFTs (NVIDIA NVENC RTX 30/40/50+, AMD AMF, Intel QuickSync) with automatic codec detection (`Auto` / `H.264` / `HEVC` / `AV1`).
- **Smart Event Chaining:** Dynamic `pre_roll` + `post_roll` + multi-event merging so a 3K/Ace or LoL teamfight produces one continuous clip with timeline markers instead of overlapping duplicates.
- **Flexible GPU aspect scaling:** Supports `stretch_to_fill` (stretches 4:3, 1:1, 5:4, 16:10 to full output with zero black bars), `fit_letterbox`, and `crop_to_fill` per game on GPU with 0% CPU cost.
- **Multi-track audio without virtual drivers:** Windows Process Loopback captures Game (`cs2.exe`/`League of Legends.exe`), Comms (`Discord.exe`), and Microphone as discrete 48 kHz AAC-LC tracks inside a single `.mp4`.

## Roadmap
- [x] **Stage 1:** Core Rust workspace, `config.toml`, GOP-aligned RAM ring buffer, smart event chainer, CS2 GSI HTTP server + Steam auto-installer, LoL Live Client poller, Windows hardware diagnostics (`--diagnose`), GitHub Actions Windows CI.
- [x] **Stage 2:** Windows GPU capture (`DXGI Desktop Duplication` + auto-recovery on fullscreen resolution switch), GPU D3D11 scaling (`4:3` / `1:1` / `16:10` / `21:9` → Stretch/Fit/Crop), Media Foundation HW MFT H.264 encoder (NVENC/AMF/QSV), pure-Rust MP4 muxer + `.json` sidecar, global manual replay hotkey (`Alt+F10`), and `--record-test <seconds>`.
- [x] **Stage 3:** Multi-track WASAPI Process Loopback audio (Game + Discord/Comms + Mic), pure-Rust DSP/resampler, Windows Media Foundation AAC-LC encoder, 4-track MP4 muxing (Video + 3 discrete audio streams), microphone diagnostics, and native Windows system tray.
- [x] **Stage 4 (Current):** Separate Viewer & Trimmer desktop app (`clutchbox-viewer.exe`, Tauri v2 + pure HTML/CSS/JS, 0 MB RAM in-game) with Moments-style gallery, timeline event markers, draggable trim handles, live 3-track Web Audio API mixer, FFmpeg trim+mix export, and full Settings editor (`config.toml` + live RAM estimator + CS2 GSI installer).

## Quick Start (Windows)
1. Download `clutchbox-windows-x86_64` from GitHub Actions artifacts (contains both `clutchbox-daemon.exe` and `clutchbox-viewer.exe` — keep them in the same folder).
2. Run hardware, GPU encoder, microphone, and CS2 diagnostics:
   ```powershell
   .\clutchbox-daemon.exe --diagnose
   ```
3. Test 10 seconds of GPU capture + HW encoding + multi-track audio + MP4 output:
   ```powershell
   .\clutchbox-daemon.exe --record-test 10 --scaling stretch
   ```
4. Install CS2 Game State Integration (or click the button in `clutchbox-viewer.exe` → Ayarlar):
   ```powershell
   .\clutchbox-daemon.exe --install-gsi
   ```
5. Run the background auto-clipper daemon (`clutchbox-daemon.exe`); open `clutchbox-viewer.exe` anytime from the system tray (*"Open Clip Viewer"*) to watch, mix audio tracks, trim, and export clips.
   - *(Note: Place `ffmpeg.exe` in PATH or next to `clutchbox-viewer.exe` for multi-track preview demuxing and trimmed `.mp4` export.)*
