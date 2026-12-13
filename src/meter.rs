//! Lightweight Windows Core Audio endpoint detector and live 6-channel peak meter.
//!
//! Reads the user's real 5.1 speaker endpoint (e.g. `Speakers (Realtek(R) Audio)`) directly
//! via `IMMDeviceEnumerator` and `IAudioMeterInformation` — zero virtual cables, zero
//! loopback capture, and near-0% CPU.

use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use windows::Win32::Devices::FunctionDiscovery::PKEY_Device_FriendlyName;
use windows::Win32::Media::Audio::Endpoints::IAudioMeterInformation;
use windows::Win32::Media::Audio::{
    DEVICE_STATE_ACTIVE, IAudioClient, IMMDevice, IMMDeviceEnumerator, MMDeviceEnumerator,
    WAVEFORMATEX, WAVEFORMATEXTENSIBLE, eConsole, eRender,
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
}

#[derive(Clone, Debug, Default)]
pub struct SystemAudioState {
    pub speaker: Option<SpeakerInfo>,
}

/// Lock-free 6-channel peak meter readings (FL, FR, C, LFE, RL/SL, RR/SR).
pub struct LivePeaks {
    vals: [AtomicU32; 6],
}

impl Default for LivePeaks {
    fn default() -> Self {
        Self {
            vals: std::array::from_fn(|_| AtomicU32::new(0.0f32.to_bits())),
        }
    }
}

impl LivePeaks {
    pub fn store(&self, v: [f32; 6]) {
        for (slot, x) in self.vals.iter().zip(v) {
            slot.store(x.to_bits(), Ordering::Relaxed);
        }
    }

    pub fn load(&self) -> [f32; 6] {
        std::array::from_fn(|i| f32::from_bits(self.vals[i].load(Ordering::Relaxed)))
    }
}

pub struct SpeakerMonitor {
    stop: Arc<AtomicBool>,
    visible: Arc<AtomicBool>,
    state: Arc<Mutex<SystemAudioState>>,
    peaks: Arc<LivePeaks>,
    worker: Option<JoinHandle<()>>,
}

impl SpeakerMonitor {
    pub fn start(initially_visible: bool) -> Self {
        let stop = Arc::new(AtomicBool::new(false));
        let visible = Arc::new(AtomicBool::new(initially_visible));
        let state = Arc::new(Mutex::new(SystemAudioState::default()));
        let peaks = Arc::new(LivePeaks::default());

        let stop_c = Arc::clone(&stop);
        let vis_c = Arc::clone(&visible);
        let state_c = Arc::clone(&state);
        let peaks_c = Arc::clone(&peaks);

        let worker = thread::Builder::new()
            .name("surround51-meter".into())
            .spawn(move || monitor_thread(stop_c, vis_c, state_c, peaks_c))
            .expect("failed to spawn speaker monitor thread");

        Self {
            stop,
            visible,
            state,
            peaks,
            worker: Some(worker),
        }
    }

    pub fn set_window_visible(&self, is_visible: bool) {
        self.visible.store(is_visible, Ordering::Relaxed);
    }

    pub fn state(&self) -> SystemAudioState {
        self.state.lock().unwrap().clone()
    }

    pub fn peaks(&self) -> [f32; 6] {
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
    state: Arc<Mutex<SystemAudioState>>,
    peaks: Arc<LivePeaks>,
) {
    let com_ok = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) }.is_ok();
    let mut meter: Option<(String, IAudioMeterInformation)> = None;
    let mut last_scan = Instant::now() - Duration::from_secs(10);

    while !stop.load(Ordering::Relaxed) {
        let is_vis = visible.load(Ordering::Relaxed);

        let scan_interval = if is_vis {
            Duration::from_millis(1200)
        } else {
            Duration::from_secs(5)
        };

        if last_scan.elapsed() >= scan_interval {
            last_scan = Instant::now();
            if let Ok((new_state, active_dev)) = probe_system_audio() {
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
                        let mut out = [0.0f32; 6];
                        for (dst, &src) in out.iter_mut().zip(raw.iter()) {
                            *dst = src.clamp(0.0, 1.0);
                        }
                        peaks.store(out);
                    } else {
                        // Audiosrv may have restarted after APO install/uninstall; drop handle to reacquire.
                        meter = None;
                    }
                }
            } else {
                peaks.store([0.0; 6]);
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

fn probe_system_audio() -> Result<(SystemAudioState, Option<(String, IMMDevice)>)> {
    let enumerator: IMMDeviceEnumerator =
        unsafe { CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL) }
            .context("Failed to create MMDeviceEnumerator")?;

    let default_dev = unsafe { enumerator.GetDefaultAudioEndpoint(eRender, eConsole) }.ok();
    let default_id = default_dev.as_ref().and_then(|d| read_id(d).ok());

    let collection = unsafe { enumerator.EnumAudioEndpoints(eRender, DEVICE_STATE_ACTIVE) }?;
    let count = unsafe { collection.GetCount() }?;

    let mut best: Option<(SpeakerInfo, IMMDevice, i32)> = None;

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

        let mut score = 0i32;
        if channels >= 6 {
            score += 100;
        }
        if lower.contains("realtek") && lower.contains("speakers") {
            score += 30;
        } else if lower.contains("speakers") {
            score += 15;
        }
        if is_default {
            score += 10;
        }

        let info = SpeakerInfo {
            id,
            friendly_name: friendly,
            channels,
            sample_rate,
            surround_pair,
            is_windows_default: is_default,
            driver_installed,
        };

        let replace = best.as_ref().is_none_or(|(_, _, s)| score > *s);
        if replace {
            best = Some((info, dev, score));
        }
    }

    let (speaker, dev_pair) = match best {
        Some((info, dev, _)) => {
            let id = info.id.clone();
            (Some(info), Some((id, dev)))
        }
        None => (None, None),
    };

    Ok((SystemAudioState { speaker }, dev_pair))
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
