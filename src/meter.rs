//! Lightweight Windows Core Audio endpoint detector and live 5.1/7.1 peak meter.
//!
//! Discovers all active multi-channel (5.1 / 7.1) speakers directly via `IMMDeviceEnumerator`
//! and reads up to 8 real-time channel peaks via `IAudioMeterInformation` — zero virtual
//! cables, zero loopback capture, and near-0% CPU.

use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use windows::Win32::Devices::FunctionDiscovery::PKEY_Device_FriendlyName;
use windows::Win32::Media::Audio::Endpoints::IAudioMeterInformation;
use windows::Win32::Media::Audio::{
    AUDCLNT_BUFFERFLAGS_SILENT, AUDCLNT_SHAREMODE_SHARED, DEVICE_STATE_ACTIVE, IAudioClient,
    IAudioRenderClient, IMMDevice, IMMDeviceEnumerator, MMDeviceEnumerator, WAVEFORMATEX,
    WAVEFORMATEXTENSIBLE, eConsole, eRender,
};
use windows::Win32::Media::KernelStreaming::WAVE_FORMAT_EXTENSIBLE;
use windows::Win32::System::Com::{
    CLSCTX_ALL, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx, CoTaskMemFree,
    CoUninitialize, STGM_READ,
};

use crate::apo_install;

const SPEAKER_SIDE_LEFT: u32 = 0x200;
const SPEAKER_BACK_LEFT: u32 = 0x10;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SurroundChannelPair {
    Rear,
    Side,
}

impl SurroundChannelPair {
    pub fn names(self) -> (&'static str, &'static str) {
        match self {
            Self::Rear => ("RL", "RR"),
            Self::Side => ("SL", "SR"),
        }
    }
}

#[derive(Clone, Debug)]
pub struct SpeakerInfo {
    pub id: String,
    pub friendly_name: String,
    pub channels: u16,
    pub sample_rate: u32,
    pub surround_pair: SurroundChannelPair,
    pub is_windows_default: bool,
    pub driver_installed: bool,
    pub driver_update_available: bool,
}

impl SpeakerInfo {
    pub fn layout_label(&self) -> &'static str {
        if self.channels >= 8 {
            "7.1"
        } else if self.channels >= 6 {
            "5.1"
        } else {
            "2.0"
        }
    }
}

#[derive(Clone, Debug, Default)]
pub struct SystemAudioState {
    /// Currently targeted speaker endpoint (user-selected or highest-priority 5.1/7.1 device).
    pub speaker: Option<SpeakerInfo>,
    /// All active multi-channel (>= 6 ch) speaker endpoints on the system.
    pub surround_devices: Vec<SpeakerInfo>,
    /// Currently active Windows default playback device name (e.g., if user switched to headphones).
    pub default_device_name: Option<String>,
    pub default_device_channels: u16,
}

/// Lock-free 8-channel peak meter readings (FL, FR, C, LFE, RL/BL, RR/BR, SL, SR).
pub struct LivePeaks {
    vals: [AtomicU32; 8],
}

impl Default for LivePeaks {
    fn default() -> Self {
        Self {
            vals: std::array::from_fn(|_| AtomicU32::new(0.0f32.to_bits())),
        }
    }
}

impl LivePeaks {
    pub fn store(&self, v: [f32; 8]) {
        for (slot, x) in self.vals.iter().zip(v) {
            slot.store(x.to_bits(), Ordering::Relaxed);
        }
    }

    pub fn load(&self) -> [f32; 8] {
        std::array::from_fn(|i| f32::from_bits(self.vals[i].load(Ordering::Relaxed)))
    }
}

pub struct SpeakerMonitor {
    stop: Arc<AtomicBool>,
    visible: Arc<AtomicBool>,
    refresh_requested: Arc<AtomicBool>,
    selected_id: Arc<Mutex<Option<String>>>,
    state: Arc<Mutex<SystemAudioState>>,
    peaks: Arc<LivePeaks>,
    worker: Option<JoinHandle<()>>,
}

impl SpeakerMonitor {
    pub fn start(initially_visible: bool, initial_selected: Option<String>) -> Self {
        let stop = Arc::new(AtomicBool::new(false));
        let visible = Arc::new(AtomicBool::new(initially_visible));
        let refresh_requested = Arc::new(AtomicBool::new(false));
        let selected_id = Arc::new(Mutex::new(initial_selected));
        let state = Arc::new(Mutex::new(SystemAudioState::default()));
        let peaks = Arc::new(LivePeaks::default());

        let stop_c = Arc::clone(&stop);
        let vis_c = Arc::clone(&visible);
        let ref_c = Arc::clone(&refresh_requested);
        let sel_c = Arc::clone(&selected_id);
        let state_c = Arc::clone(&state);
        let peaks_c = Arc::clone(&peaks);

        let worker = thread::Builder::new()
            .name("surround51-meter".into())
            .spawn(move || monitor_thread(stop_c, vis_c, ref_c, sel_c, state_c, peaks_c))
            .expect("failed to spawn speaker monitor thread");

        Self {
            stop,
            visible,
            refresh_requested,
            selected_id,
            state,
            peaks,
            worker: Some(worker),
        }
    }

    pub fn set_window_visible(&self, is_visible: bool) {
        self.visible.store(is_visible, Ordering::Relaxed);
    }

    /// Drops cached COM audio meter handles and immediately re-enumerates endpoints
    /// (used after Sleep / Hibernate wake or `Audiosrv` restart).
    pub fn force_refresh(&self) {
        self.refresh_requested.store(true, Ordering::SeqCst);
    }

    pub fn set_selected_endpoint(&self, id: Option<String>) {
        *self.selected_id.lock().unwrap() = id;
    }

    pub fn state(&self) -> SystemAudioState {
        self.state.lock().unwrap().clone()
    }

    pub fn peaks(&self) -> [f32; 8] {
        self.peaks.load()
    }
}

impl Drop for SpeakerMonitor {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(h) = self.worker.take() {
            let _ = h.join();
        }
    }
}

fn monitor_thread(
    stop: Arc<AtomicBool>,
    visible: Arc<AtomicBool>,
    refresh_requested: Arc<AtomicBool>,
    selected_id: Arc<Mutex<Option<String>>>,
    state: Arc<Mutex<SystemAudioState>>,
    peaks: Arc<LivePeaks>,
) {
    let com_ok = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) }.is_ok();
    let mut meter: Option<(String, IAudioMeterInformation)> = None;
    let mut last_scan = Instant::now() - Duration::from_secs(10);
    let mut last_sel: Option<String> = None;

    while !stop.load(Ordering::Relaxed) {
        let is_vis = visible.load(Ordering::Relaxed);
        let forced = refresh_requested.swap(false, Ordering::SeqCst);
        if forced {
            meter = None;
            peaks.store([0.0; 8]);
        }
        let cur_sel = selected_id.lock().unwrap().clone();
        let sel_changed = cur_sel != last_sel;

        let scan_interval = if is_vis {
            Duration::from_millis(1200)
        } else {
            Duration::from_secs(5)
        };

        if forced || sel_changed || last_scan.elapsed() >= scan_interval {
            last_scan = Instant::now();
            last_sel = cur_sel.clone();
            if let Ok((new_state, active_dev)) = probe_system_audio(cur_sel.as_deref()) {
                let target_id = new_state.speaker.as_ref().map(|s| s.id.clone());
                let need_new_meter = match (&meter, &target_id) {
                    (Some((cur_id, _)), Some(tid)) => cur_id != tid,
                    (None, Some(_)) => true,
                    (_, None) => true,
                };
                if need_new_meter {
                    meter = active_dev.and_then(|(id, dev)| {
                        let m: IAudioMeterInformation =
                            unsafe { dev.Activate(CLSCTX_ALL, None) }.ok()?;
                        Some((id, m))
                    });
                }
                *state.lock().unwrap() = new_state;
            }
        }

        if is_vis {
            if let Some((_, ref m)) = meter {
                let count = unsafe { m.GetMeteringChannelCount() }.unwrap_or(0) as usize;
                if count > 0 {
                    let mut raw = vec![0.0f32; count];
                    if unsafe { m.GetChannelsPeakValues(&mut raw) }.is_ok() {
                        let mut out = [0.0f32; 8];
                        for (dst, &src) in out.iter_mut().zip(raw.iter()) {
                            *dst = src.clamp(0.0, 1.0);
                        }
                        peaks.store(out);
                    } else {
                        meter = None;
                    }
                }
            } else {
                peaks.store([0.0; 8]);
            }
            thread::sleep(Duration::from_millis(33));
        } else {
            thread::sleep(Duration::from_millis(250));
        }
    }

    if com_ok {
        unsafe { CoUninitialize() };
    }
}

fn probe_system_audio(
    requested_id: Option<&str>,
) -> Result<(SystemAudioState, Option<(String, IMMDevice)>)> {
    let enumerator: IMMDeviceEnumerator =
        unsafe { CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL) }
            .context("Failed to create MMDeviceEnumerator")?;

    let default_dev = unsafe { enumerator.GetDefaultAudioEndpoint(eRender, eConsole) }.ok();
    let default_id = default_dev.as_ref().and_then(|d| read_id(d).ok());
    let default_device_name = default_dev
        .as_ref()
        .and_then(|d| read_prop(d, &PKEY_Device_FriendlyName));
    let default_device_channels = default_dev
        .as_ref()
        .and_then(|d| probe_format(d).ok())
        .map_or(2, |(c, _, _)| c);

    let collection = unsafe { enumerator.EnumAudioEndpoints(eRender, DEVICE_STATE_ACTIVE) }?;
    let count = unsafe { collection.GetCount() }?;

    let mut all: Vec<(SpeakerInfo, IMMDevice, i32)> = Vec::new();

    for i in 0..count {
        let Ok(dev) = (unsafe { collection.Item(i) }) else {
            continue;
        };
        let Ok(id) = read_id(&dev) else {
            continue;
        };
        let friendly = read_prop(&dev, &PKEY_Device_FriendlyName).unwrap_or_else(|| id.clone());
        let lower = friendly.to_ascii_lowercase();
        if lower.contains("vb-audio") || lower.contains("cable input") {
            continue;
        }

        let (channels, sample_rate, surround_pair) =
            probe_format(&dev).unwrap_or((2, 48_000, SurroundChannelPair::Rear));
        let is_default = default_id.as_deref() == Some(id.as_str());
        let driver_installed = apo_install::is_installed_on(&id);
        let driver_update_available = driver_installed && apo_install::is_dll_update_available();

        let mut score = 0i32;
        if channels >= 6 {
            score += 100;
        }
        if driver_installed {
            score += 40;
        }
        if lower.contains("realtek") && lower.contains("speakers") {
            score += 30;
        } else if lower.contains("speakers") {
            score += 15;
        }
        if is_default {
            score += 20;
        }

        let info = SpeakerInfo {
            id,
            friendly_name: friendly,
            channels,
            sample_rate,
            surround_pair,
            is_windows_default: is_default,
            driver_installed,
            driver_update_available,
        };
        all.push((info, dev, score));
    }

    let mut surround_devices: Vec<SpeakerInfo> = all
        .iter()
        .filter(|(info, _, _)| info.channels >= 6)
        .map(|(info, _, _)| info.clone())
        .collect();
    surround_devices.sort_by_key(|d| d.friendly_name.to_lowercase());

    // Pick explicitly requested endpoint if present; otherwise highest-scoring device.
    let chosen_idx = requested_id
        .and_then(|req| all.iter().position(|(info, _, _)| info.id == req))
        .or_else(|| {
            all.iter()
                .enumerate()
                .max_by_key(|(_, (_, _, s))| *s)
                .map(|(idx, _)| idx)
        });

    let (speaker, dev_pair) = match chosen_idx {
        Some(idx) => {
            let (info, dev, _) = all.swap_remove(idx);
            let id = info.id.clone();
            (Some(info), Some((id, dev)))
        }
        None => (None, None),
    };

    Ok((
        SystemAudioState {
            speaker,
            surround_devices,
            default_device_name,
            default_device_channels,
        },
        dev_pair,
    ))
}

fn read_id(dev: &IMMDevice) -> Result<String> {
    unsafe {
        let raw = dev.GetId()?;
        let s = raw.to_string()?;
        CoTaskMemFree(Some(raw.0 as *const _));
        Ok(s)
    }
}

fn read_prop(dev: &IMMDevice, key: &windows::Win32::Foundation::PROPERTYKEY) -> Option<String> {
    unsafe {
        let store = dev.OpenPropertyStore(STGM_READ).ok()?;
        let prop = store.GetValue(key).ok()?;
        let s = prop.to_string();
        (!s.is_empty()).then_some(s)
    }
}

/// Opens a brief 20 ms silent shared-mode WASAPI stream on the target 5.1/7.1 endpoint
/// so Windows Audio Engine (`audiodg.exe`) immediately initializes and locks our MFX APO
/// after sleep/hibernate wake without requiring user elevation.
pub fn poke_audio_endpoint(requested_id: Option<&str>) {
    let com_ok = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) }.is_ok();
    if let Ok((_, Some((_, dev)))) = probe_system_audio(requested_id) {
        unsafe {
            if let Ok(client) = dev.Activate::<IAudioClient>(CLSCTX_ALL, None)
                && let Ok(fmt_ptr) = client.GetMixFormat()
                && !fmt_ptr.is_null()
            {
                let init_ok = client
                    .Initialize(AUDCLNT_SHAREMODE_SHARED, 0, 200_000, 0, fmt_ptr, None)
                    .is_ok();
                CoTaskMemFree(Some(fmt_ptr as *const _));
                if init_ok
                    && let Ok(buf_frames) = client.GetBufferSize()
                    && let Ok(render) = client.GetService::<IAudioRenderClient>()
                    && render.GetBuffer(buf_frames).is_ok()
                {
                    let _ = render.ReleaseBuffer(buf_frames, AUDCLNT_BUFFERFLAGS_SILENT.0 as u32);
                    if client.Start().is_ok() {
                        thread::sleep(Duration::from_millis(25));
                        let _ = client.Stop();
                    }
                }
            }
        }
    }
    if com_ok {
        unsafe { CoUninitialize() };
    }
}

fn probe_format(dev: &IMMDevice) -> Result<(u16, u32, SurroundChannelPair)> {
    unsafe {
        let client: IAudioClient = dev.Activate(CLSCTX_ALL, None)?;
        let ptr: *mut WAVEFORMATEX = client.GetMixFormat()?;
        if ptr.is_null() {
            anyhow::bail!("null mix format");
        }
        let base = *ptr;
        let pair = if base.wFormatTag == WAVE_FORMAT_EXTENSIBLE as u16 {
            let ext = *(ptr as *const WAVEFORMATEXTENSIBLE);
            let mask = ext.dwChannelMask;
            if (mask & SPEAKER_SIDE_LEFT) != 0 && (mask & SPEAKER_BACK_LEFT) == 0 {
                SurroundChannelPair::Side
            } else {
                SurroundChannelPair::Rear
            }
        } else {
            SurroundChannelPair::Rear
        };
        let channels = base.nChannels;
        let rate = base.nSamplesPerSec;
        CoTaskMemFree(Some(ptr as *const _));
        Ok((channels, rate, pair))
    }
}
