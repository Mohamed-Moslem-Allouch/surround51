# Surround 5.1

A lightweight, self-contained **Windows 5.1 surround upmixer** written in Rust — with its own native Windows **Audio Processing Object (APO)** DLL (`surround51_apo.dll`) that runs directly inside Windows' Audio Engine (`audiodg.exe`) at **~0 ms latency**.

**No Equalizer APO. No virtual audio cables. No extra drivers.** Just select your 5.1 speakers in Windows and enjoy full 5.1 audio across every app (YouTube, browsers, music players, Spotify, movies, and games).

<p align="center">
  <img src="assets/screenshot.png" alt="Surround 5.1 control panel" width="460" />
</p>

## Features

- **Native Windows APO (`surround51_apo.dll`)** — Pure-Rust COM Audio Processing Object with full COM aggregation support, running directly in Windows' 32-bit float MFX audio stage on your 5.1 speaker output.
- **Three Upmix Modes:**
  - **All-Channel Stereo** — Mirrors Front L/R cleanly to Rear/Surround L/R, adds a balanced Center channel, and sends deep bass through a 2nd-order Butterworth subwoofer crossover (`LFE`).
  - **Surround Matrix** — Extracts vocals to Center, feeds high-passed ambient stereo difference (`120 Hz` HPF + `12 ms` delay) to Rear/Surround L/R, and routes sub-bass to LFE.
  - **Auto 5.1** — Automatically detects true discrete 5.1 movies, games, and music and smoothly crossfades to untouched native 5.1 passthrough while upmixing 2.0 stereo apps to All-Channel Stereo.
- **Zero-Latency Real-Time Control** — Lock-free shared-memory IPC (`C:\ProgramData\Surround51\live_state.bin`) updates the live DSP inside `audiodg.exe` instantly with smooth click-free crossfades and a soft-clipper ceiling (`-0.07 dBFS`).
- **Speaker Balance & Subwoofer Tuning** — Adjust Surround, Center, and Subwoofer (LFE) levels (`0% – 150%`) and LFE crossover (`60 – 150 Hz`). Double-click any slider to reset.
- **Live 6-Channel Output Visualizer** — Reads real-time per-channel speaker peaks (`FL, FR, C, LFE, RL/SL, RR/SR`) directly via Windows Core Audio (`IAudioMeterInformation`).
- **Built-in 1-Click Install & Uninstall** — Safely backs up your original `FxProperties` EFX/MFX chain, installs `surround51_apo.dll` alongside your existing Realtek/Windows audio effects, and restarts Windows Audio immediately (no reboot required). Revert to factory state anytime with **Uninstall Engine**.
- **System Tray & Windows Startup** — Runs silently in the notification area (`--minimized`) at Windows logon with quick toggles and mode switching.

## Quick Start (Windows x64)

1. Download **`Surround51-v0.1.0-windows-x86_64.zip`** from the [Releases](../../releases) page and extract both `Surround51.exe` and `surround51_apo.dll` into the same folder.
2. Make sure your speakers are configured to **5.1 Surround** in Windows Sound Settings.
3. Run **`Surround51.exe`** and click **Enable Direct 5.1 Engine** (approve the UAC prompt once).
4. Play any video, song, or game — all 6 speakers activate immediately!

## Building from Source

Requires Rust (`edition = "2024"`) on Windows x86_64:

```powershell
cargo test
cargo clippy --all-targets -- -D warnings
cargo build --release
```

The release build outputs both:
- `target\release\surround51.exe` — Control app, system tray, and 1-click installer/uninstaller
- `target\release\surround51_apo.dll` — Native Windows Audio Processing Object COM DLL

Keep `surround51_apo.dll` beside `surround51.exe` when running the 1-click installer.

## Architecture

| File | Role |
| --- | --- |
| `src/lib.rs` | COM-aggregatable Windows APO (`IAudioProcessingObject`, `IAudioProcessingObjectRT`, `IAudioProcessingObjectConfiguration`, `IAudioSystemEffects3`, `IClassFactory`) |
| `src/dsp.rs` | Zero-allocation real-time 5.1 DSP (All-Channel Stereo, Surround Matrix, Auto True-5.1 passthrough, biquad LPF/HPF, 12 ms delay, soft-clipper) |
| `src/shared.rs` | 64-byte atomic file-backed shared-memory IPC between `Surround51.exe` and `audiodg.exe` |
| `src/apo_install.rs` | Elevated 1-click installer/uninstaller, ACL setup, `FxProperties` backup, and `Audiosrv` reload |
| `src/meter.rs` | Windows Core Audio 5.1 speaker detection and live 6-channel `IAudioMeterInformation` reader |
| `src/ui.rs` & `src/tray.rs` | Dark obsidian `egui`/`eframe` control panel, hand-painted toggles/sliders, live 6-channel visualizer, and Windows system tray |
| `src/startup.rs` | Windows logon startup (`HKCU\...\Run`) and single-instance mutex |

## License

[MIT](LICENSE)
