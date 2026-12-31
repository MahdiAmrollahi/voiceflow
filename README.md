# Voxen (VoiceFlow)

A lightweight, native Windows desktop speech-to-text application written entirely in **Rust** with **GPUI** and **TinyASR** (`en-fa.tzf.gz`).

Voxen converts **Persian**, **English**, and mixed Persian–English speech into text **100% locally and offline**, streaming words live straight into your active application or clipboard.

---

## Key Features

- **100% Offline & Private** — Runs TinyASR (`en-fa.tzf` + Silero VAD) locally on CPU. No accounts, no cloud APIs, no telemetry, and no AI rewriting or translation.
- **Native Rust + GPUI** — Fast startup, GPU-accelerated native interface (DirectX 11 / DirectWrite), single self-contained Windows binary (~17 MB), and minimal idle RAM/CPU usage.
- **Live Typing While Speaking** — Streams settled words directly into whichever Windows app or text field is active using Unicode `SendInput` (preserving Persian characters and ZWNJ / نیم‌فاصله) with UTF-8 prefix diffing to minimize flicker and revert cleanly on cancel.
- **Center-Top Liquid-Glass Island** — Always-on-top, non-activating frosted pill anchored at the top-center of your screen:
  - **Collapsed (not hovered):** Minimal glass pill with status dot and fluid 7-bar reactive audio waveform (plus silence countdown when active).
  - **Hovered:** Smoothly expands with a 420ms smootherstep glide animation to reveal Start/Stop, Cancel, timer, language badge, Copy, Open, Hide, and a live RTL-aware preview with typewriter word-reveal shimmer.
- **Push-to-Talk & Toggle Recording** — Configurable global hotkeys that work even when the main window is minimized to the system tray.
- **Smart 10-Second Silence Detection** — Automatically stops and finalizes after 10 consecutive seconds of silence (configurable 5–30s) with a clear countdown warning; brief pauses between sentences do not cut you off.
- **Manual Stop & Cancel** — Visible Stop and Cancel buttons plus `Escape` cancellation while recording (cancelled sessions never insert text, copy to clipboard, or retain audio).
- **Recording History & Audio Management** — Local SQLite history (`rusqlite`, bundled) with timestamps, language badges, duration, stop reason, built-in WAV playback, WAV export, Reveal in Explorer, individual delete (removes DB entry + WAV file), and clear history.
- **User-Selectable Storage Locations** — Choose custom directories (including non-system drives) for both the **TinyASR model** and **application data/recordings**. Persisted via a tiny `%APPDATA%\VoiceFlow\bootstrap.toml` pointer so large files never need to live on `C:\`. Existing local model files are automatically detected and reused without re-downloading.
- **Windows System Integration** — Native system tray icon and menu, minimize-to-tray, launch at Windows startup, native folder/save dialogs, Dark/Light themes, and single-instance guard.

---

## Tech Stack

| Component | Technology |
|---|---|
| Language | Rust (`1.101.0`, pinned via `rust-toolchain.toml`) |
| Desktop UI | [GPUI](https://github.com/zed-industries/gpui) (`0.3.0`) |
| Speech Recognition | [TinyASR](https://github.com/dkaraush/tinyasr) (`en-fa.tzf` + Silero VAD) |
| Audio I/O & Resampling | `cpal`, `rubato`, `hound` |
| Database | SQLite via `rusqlite` (bundled) |
| Windows Integration | `windows` (`0.62`), `global-hotkey`, `arboard` |
| HTTP & Decompression | `ureq` (Windows SChannel `native-tls`), `flate2` |
| Config & Logging | `serde`, `toml`, `tracing` |
| Installer | WiX Toolset v4+ (`installer/VoiceFlow.wxs`) |

---

## Getting Started

### Prerequisites
- Windows 10 / 11 (x64)
- Rust `1.101+` (automatically selected by [rust-toolchain.toml](rust-toolchain.toml) via `rustup`)
- Visual Studio 2022 Build Tools (MSVC C++ linker)

### Build & Run

```powershell
# Run unit tests
cargo test

# Build optimized release executable
cargo build --release

# Launch
.\target\release\voiceflow.exe
```

### Build Windows MSI Installer (WiX Toolset)

```powershell
dotnet tool install --global wix
.\installer\build-installer.ps1
```

Outputs `target\VoiceFlow-0.1.0-x64.msi`.

---

## First Run & Model Download

1. Launch **VoiceFlow** and open **Settings → Storage & Model Management**.
2. Optionally choose your preferred **Model Download Location** and **Application Data & Recordings Storage** folders (on any drive).
3. Click **Download Model**. VoiceFlow downloads and decompresses:
   - `en-fa.tzf.gz` → `en-fa.tzf` (~33 MB)
   - `silero_vad.onnx.gz` → `silero_vad.onnx` (~2.1 MB)
4. Once downloaded, speech recognition works **100% offline**. If you already have `en-fa.tzf` and `silero_vad.onnx` in your chosen folder, click **Verify** to load them immediately without downloading.

---

## Default Controls

| Action | Default |
|---|---|
| Start / Stop (or hold for Push-to-Talk) | `Ctrl+Shift+Space` |
| Copy Last Transcription | `Ctrl+Shift+C` |
| Cancel Active Recording | `Escape` (only captured while recording) |

All hotkeys, recording modes, silence timeout, microphone device, insertion method, live typing toggle, startup setting, and theme can be customized in **Settings**.

---

## Project Structure

```text
src/
├── main.rs                  # Entry point, single-instance guard, GPUI window orchestration
├── config.rs                # TOML config & persistent custom storage bootstrap pointer
├── model_manager.rs         # TinyASR / Silero VAD downloader (native-tls) & loader
├── audio.rs                 # CPAL capture/playback, rubato 16kHz resampling, WAV recording
├── asr_engine.rs            # Live TinyASR session, faithful word joining & silence tracking
├── history.rs               # Bundled SQLite history database & WAV export/cleanup
├── text_output.rs           # Unicode SendInput live typing, prefix diffing & clipboard
├── windows_integration.rs   # Global hotkeys, tray icon, startup key, native dialogs, DWM
├── controller.rs            # Thread-safe state machine coordinating all subsystems
└── ui/
    ├── theme.rs             # Dark / Light design tokens
    ├── main_window.rs       # Home, History, and Settings GPUI views
    └── floating_widget.rs   # Center-top liquid-glass Dynamic Island widget
installer/
├── VoiceFlow.wxs            # WiX v4 MSI manifest
└── build-installer.ps1      # Release + MSI build helper script
```

---

## Privacy & Scope

Voxen is strictly an offline speech-to-text tool — not an AI assistant. It does not perform LLM rewriting, summarization, translation, grammar modification, or cloud processing. Audio and transcriptions stay entirely on your computer.

---

## License

Licensed under **GPL-3.0-or-later** (matching `tinyasr`).
