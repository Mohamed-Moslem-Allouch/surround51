<p align="center">
  <img src="assets/icon.png" alt="Surround 5.1 icon" width="96" />
</p>

<h1 align="center">Surround 5.1</h1>

<p align="center">
  <strong>Turn your Windows 5.1 / 7.1 speakers into true system-wide surround sound on <em>everything</em> — YouTube, Chrome, Firefox, Spotify, music players, movies, and games — with zero external software.</strong>
</p>

<p align="center">
  <a href="https://github.com/Mohamed-Moslem-Allouch/surround51/releases/latest"><strong>⬇ Download Latest Release (Windows x64)</strong></a>
  &nbsp;·&nbsp;
  <a href="#quick-start-windows-x64">Quick Start</a>
  &nbsp;·&nbsp;
  <a href="#features">Features</a>
  &nbsp;·&nbsp;
  <a href="#security-unsigned-dll--antivirus-notes">SHA-256 & Security</a>
</p>

---

### Set it once. 5.1 on everything — automatically on Windows boot.

Tired of Windows 10 & Windows 11 only playing **2.0 stereo** out of your 5.1 or 7.1 speakers on YouTube, browsers, and music apps—or fighting with broken Realtek Speaker Fill, clunky Equalizer APO configs, and high-latency virtual audio cables?

**Surround 5.1** ships its own native, pure-Rust **Windows Audio Processing Object (APO)** (`surround51_apo.dll`) that hooks directly into your speaker driver inside Windows' own audio engine (`audiodg.exe`) at **~0 ms latency**:

- **Zero external software** — No Equalizer APO, no VB-Cable, no VoiceMeeter, no extra virtual playback devices to juggle. Just keep your normal **`Speakers (Realtek(R) Audio)`** (or HDMI AVR / USB 5.1/7.1 DAC) selected in Windows.
- **Launch once, runs automatically at boot** — On first launch, click **Enable Direct 5.1 Engine** once. Surround 5.1 registers itself to start silently in your Windows system tray at boot, and your speaker driver stays 5.1-ready immediately from Windows startup.
- **True 5.1 / 7.1 movies stay untouched** — In **Auto 5.1 / 7.1** mode, discrete 5.1/7.1 movies, games, and surround tracks play natively with zero modification (~5 ms lock), and stereo apps switch seamlessly back to full **All-Channel Stereo** (~0.25 s on pause/stop).

<p align="center">
  <img src="assets/screenshot.png" alt="Surround 5.1 Windows 11 control panel showing live 6-channel visualizer, upmix modes, speaker balance, bass crossover, and satellite bass management" width="480" />
</p>

## Why Surround 5.1?

| Capability | Surround 5.1 | Realtek Speaker Fill | Equalizer APO | Virtual Cable Bridge |
| --- | :---: | :---: | :---: | :---: |
| No external software / drivers needed | **Yes** | Yes | No | No |
| Works directly on your Windows speaker output | **Yes (~0 ms)** | Yes | Yes | No (extra device + latency) |
| All-Channel Stereo + Constant-Power Matrix + Auto True 5.1 | **Yes** | No | Manual text config | Depends |
| 64-bit `f64` 24 dB/oct Linkwitz-Riley LFE & Satellite HPF | **Yes (up to 192 kHz)** | No | Manual filters | Depends |
| Live 5.1 / 7.1 per-channel visualizer & tray app | **Yes** | No | No | Rarely |
| Automatic Windows startup & 1-click clean uninstall | **Yes** | N/A | Manual | Manual |

## Features

- **Native Windows Audio Processing Object (`surround51_apo.dll`)** — Pure-Rust COM APO with full COM aggregation support running directly inside Windows' 32-bit float MFX stage on 5.1 (`6 ch`) and 7.1 (`8 ch`) speaker outputs, automatically bypassing 2.0 stereo devices like headphones.
- **Three Real-Time Upmix Modes:**
  - **All-Channel Stereo** — Mirrors Front L/R cleanly across all surround speakers with a balanced Center channel and dedicated LFE subwoofer crossover.
  - **Surround Matrix** — Constant-power Mid/Side decoding with adjustable **Center Width** (prevents stereo music from collapsing into mono), asymmetric **all-pass phase decorrelation** + dual delay taps (`11.5 ms` / `14.5 ms`) for wide, natural rear ambiance, and an LFE crossover.
  - **Auto 5.1 / 7.1** — Locks onto discrete 5.1/7.1 movies, games, and surround audio in ~5 ms for untouched native passthrough, and switches seamlessly back to All-Channel Stereo (~0.25 s on pause/stop, ~0.40 s on direct stereo playback).
- **True Bass Management (64-bit `f64` 24 dB/oct Linkwitz-Riley Crossover)** — Precision double-precision filters accurate even at **192 kHz**: tune your subwoofer crossover (`40 – 200 Hz`) and toggle **Satellite Bass Management** to high-pass Front, Center, and Surround speakers at the exact crossover frequency—relieving small satellite speakers from low-end distortion while putting full bass control in your subwoofer.
- **Zero-Latency Live Control** — Lock-free 128-byte shared-memory IPC (`C:\ProgramData\Surround51\live_state.bin`) updates `audiodg.exe` on the very next audio sample with smooth 20 ms click-free crossfades and a soft-clipper ceiling (`-0.07 dBFS`).
- **Live 5.1 / 7.1 Visualizer & True Surround Badge** — Real-time per-channel peak bars (`FL, FR, C, LFE, RL/BL, RR/BR, SL, SR`) read directly via Windows Core Audio (`IAudioMeterInformation`), plus a live emerald **True 5.1 / True 7.1** indicator.
- **Multi-Device & Windows Update Resilience** — Automatically detects if a Windows Feature Update resets `FxProperties` and shows a 1-click **Re-attach** banner; supports hot-plug switching across multiple 5.1/7.1 devices (Realtek HDA, HDMI AVR, USB DAC) while gracefully bypassing 2.0 headphones.
- **Built-in 1-Click Install, Hot-Swap Update & Clean Uninstall** — Backs up your original `FxProperties` chain, chains cleanly alongside your vendor audio effects, restarts Windows Audio automatically (no reboot needed), and restores 100% factory driver settings anytime via **Uninstall Engine**.
- **Sleep & Hibernate Auto-Recovery** — Automatically detects Windows sleep/hibernate wake, re-syncs the audio engine, and bounces the speaker channel configuration (`5.1 → 7.1 → 5.1`, with automatic `2.0` fallback for non-7.1 devices) via standard Windows Core Audio (`IPolicyConfig`) so codecs like Realtek HDAudio re-arm all surround jacks without manual intervention or UAC prompts.
- **Automatic Windows Startup & System Tray** — Starts silently minimized in the notification area (`--minimized`) when Windows boots: single-click opens the quick menu (power, upmix mode, **Refresh 5.1 Hardware**, startup), double-click opens and focuses the control panel cleanly.

## Quick Start (Windows x64)

1. Download **`Surround51-v*-windows-x86_64.zip`** from the [Releases](https://github.com/Mohamed-Moslem-Allouch/surround51/releases/latest) page and extract both `Surround51.exe` and `surround51_apo.dll` into the same folder.
2. Confirm your speakers are set to **5.1 Surround** or **7.1 Surround** in Windows Sound Settings.
3. Run **`Surround51.exe`** and click **Enable Direct 5.1 Engine** (approve the Windows UAC prompt once).
4. That's it — play any YouTube video, song, movie, or game on your normal Windows speakers. Surround 5.1 will also start automatically in your system tray on every Windows boot.

## Security, Unsigned DLL & Antivirus Notes

Because `surround51_apo.dll` is a native Windows Audio Processing Object loaded by `audiodg.exe` and is **not signed with a paid EV code-signing certificate**, Windows SmartScreen or third-party antivirus tools may occasionally display an "Unknown publisher" or heuristic warning.

- **Verify downloads with SHA-256:** Every release ships with `SHA256SUMS.txt` generated directly by GitHub Actions. Verify locally in PowerShell:
  ```powershell
  Get-FileHash .\Surround51.exe, .\surround51_apo.dll -Algorithm SHA256
  ```
- **Or compile from source:** 100% open-source Rust with zero opaque binary blobs—build directly with `cargo build --locked --release`.
- **1-click clean uninstall:** Clicking **Uninstall Engine** removes our CLSID from `FxProperties`, deletes our COM/APO registry keys and `C:\Program Files\Surround51\surround51_apo.dll`, and restarts Windows Audio cleanly.

## Building from Source

Requires Rust (`edition = "2024"`) on Windows x86_64:

```powershell
cargo clippy --locked --all-targets -- -D warnings
cargo test --locked
cargo build --locked --release
```

The release build outputs:
- `target\release\surround51.exe` — Control panel, live visualizer, system tray, and 1-click installer/uninstaller
- `target\release\surround51_apo.dll` — Native Windows Audio Processing Object COM DLL

Keep `surround51_apo.dll` beside `surround51.exe` when running the 1-click installer.

## Architecture

| File | Role |
| --- | --- |
| `src/lib.rs` | COM-aggregatable Windows APO (`IAudioProcessingObject`, `IAudioProcessingObjectRT`, `IAudioProcessingObjectConfiguration`, `IAudioSystemEffects3`, `IClassFactory`) |
| `src/dsp.rs` | Zero-allocation real-time 5.1/7.1 DSP (All-Channel Stereo, constant-power Mid/Side Matrix, asymmetric all-pass rear decorrelation, `f64` 24 dB/oct Linkwitz-Riley LFE & satellite HPF bass management, fast-switch Auto 5.1/7.1 passthrough, soft-clipper) |
| `src/shared.rs` | 128-byte atomic file-backed shared-memory IPC between `Surround51.exe` and `audiodg.exe` |
| `src/apo_install.rs` | Elevated 1-click installer/uninstaller, hot-swap DLL updater, ACL setup, `FxProperties` backup, and `Audiosrv` reload |
| `src/meter.rs` | Multi-device Windows Core Audio 5.1/7.1 detector and live 8-channel `IAudioMeterInformation` reader |
| `src/power.rs` & `src/policy_config.rs` | Sleep/hibernate wake detection (`PowerRegisterSuspendResumeNotification`) and universal `IPolicyConfig` hardware speaker-layout bounce |
| `src/ui.rs` & `src/tray.rs` | Dark obsidian `egui`/`eframe` control panel, hand-painted toggles/sliders, dynamic 6/8-channel visualizer, and Windows system tray |
| `src/startup.rs` | Windows logon startup (`HKCU\...\Run`) and single-instance mutex |
| `build.rs` | Embeds custom multi-size app icon and Windows `VERSIONINFO` properties into both `Surround51.exe` and `surround51_apo.dll` |

## License

[MIT](LICENSE) © 2026 [Mohamed-Moslem-Allouch](https://github.com/Mohamed-Moslem-Allouch)
