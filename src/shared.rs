//! Lock-free shared-memory IPC between `Surround51.exe` (user session) and
//! `surround51_apo.dll` (running inside Windows' `audiodg.exe` as `LOCAL SERVICE`).
//!
//! Uses a 128-byte file-backed memory map at `C:\ProgramData\Surround51\live_state.bin`
//! so both processes share the exact same physical RAM page with zero syscalls on
//! the real-time audio thread, and settings survive reboots before user logon.

use std::ptr;
use std::sync::atomic::{AtomicU32, Ordering};

use windows::Win32::Foundation::{CloseHandle, GENERIC_READ, GENERIC_WRITE, HANDLE};
use windows::Win32::Storage::FileSystem::{
    CREATE_ALWAYS, CreateFileW, FILE_ATTRIBUTE_NORMAL, FILE_SHARE_DELETE, FILE_SHARE_READ,
    FILE_SHARE_WRITE, OPEN_EXISTING,
};
use windows::Win32::System::Memory::{
    CreateFileMappingW, FILE_MAP_READ, FILE_MAP_WRITE, MEMORY_MAPPED_VIEW_ADDRESS, MapViewOfFile,
    PAGE_READONLY, PAGE_READWRITE, UnmapViewOfFile,
};
use windows::core::{GUID, PCWSTR};

/// Unique COM CLSID for `surround51_apo.dll`.
pub const APO_CLSID: GUID = GUID::from_u128(0xD6A4_5101_7B2C_4E91_9A51_5051_0000_0001);
pub const APO_CLSID_STR: &str = "{D6A45101-7B2C-4E91-9A51-505100000001}";

pub const INSTALL_DIR: &str = r"C:\Program Files\Surround51";
pub const INSTALLED_DLL_PATH: &str = r"C:\Program Files\Surround51\surround51_apo.dll";
pub const PROGRAM_DATA_DIR: &str = r"C:\ProgramData\Surround51";
pub const SHARED_STATE_PATH: &str = r"C:\ProgramData\Surround51\live_state.bin";

pub const STATE_MAGIC: u32 = 0x5355_5235; // "SUR5"
pub const STATE_VERSION: u32 = 2;
pub const SHARED_MAP_BYTES: usize = 128;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u32)]
pub enum ModeCode {
    AllChannelStereo = 0,
    SurroundMatrix = 1,
    Auto = 2,
}

impl ModeCode {
    pub fn from_u32(v: u32) -> Self {
        match v {
            1 => Self::SurroundMatrix,
            2 => Self::Auto,
            _ => Self::AllChannelStereo,
        }
    }
}

#[derive(Clone, Copy, Debug)]
pub struct DspSnapshot {
    pub enabled: bool,
    pub mode: ModeCode,
    pub center_gain: f32,
    pub lfe_gain: f32,
    pub surround_gain: f32,
    pub lfe_crossover_hz: f32,
    /// Constant-power Mid/Side front width in Surround Matrix mode (0.0 = tight center, 1.0 = wide front).
    pub center_width: f32,
    /// When true, applies matching 2nd-order Butterworth HPFs at `lfe_crossover_hz` to satellite speakers.
    pub bass_management: bool,
}

impl Default for DspSnapshot {
    fn default() -> Self {
        Self {
            enabled: true,
            mode: ModeCode::AllChannelStereo,
            center_gain: 0.70,
            lfe_gain: 1.00,
            surround_gain: 1.00,
            lfe_crossover_hz: 90.0,
            center_width: 0.50,
            bass_management: false,
        }
    }
}

/// Fixed 128-byte atomic layout mapped directly into both `Surround51.exe` and `audiodg.exe`.
#[repr(C, align(64))]
pub struct SharedStateLayout {
    pub magic: AtomicU32,
    pub version: AtomicU32,
    pub enabled: AtomicU32,
    pub mode: AtomicU32,
    pub center_gain_bits: AtomicU32,
    pub lfe_gain_bits: AtomicU32,
    pub surround_gain_bits: AtomicU32,
    pub lfe_crossover_hz_bits: AtomicU32,
    // Live telemetry written by `surround51_apo.dll` inside `audiodg.exe`.
    pub apo_attach_count: AtomicU32,
    pub apo_factory_count: AtomicU32,
    pub apo_init_count: AtomicU32,
    pub apo_format_ok: AtomicU32,
    pub apo_format_reject: AtomicU32,
    pub apo_lock_count: AtomicU32,
    pub apo_locked_channels: AtomicU32,
    pub apo_process_calls: AtomicU32,
    // v2 DSP parameters and live status.
    pub center_width_bits: AtomicU32,
    pub bass_management: AtomicU32,
    pub apo_true_51_active: AtomicU32,
    pub _reserved: [AtomicU32; 13],
}

const _: () = assert!(std::mem::size_of::<SharedStateLayout>() == SHARED_MAP_BYTES);

#[derive(Clone, Copy, Debug, Default)]
pub struct ApoTelemetry {
    pub attach_count: u32,
    pub factory_count: u32,
    pub init_count: u32,
    pub format_ok: u32,
    pub format_reject: u32,
    pub lock_count: u32,
    pub locked_channels: u32,
    pub process_calls: u32,
    pub true_51_active: bool,
}

impl SharedStateLayout {
    pub fn write(&self, snap: &DspSnapshot) {
        self.enabled
            .store(u32::from(snap.enabled), Ordering::Relaxed);
        self.mode.store(snap.mode as u32, Ordering::Relaxed);
        self.center_gain_bits
            .store(snap.center_gain.clamp(0.0, 1.5).to_bits(), Ordering::Relaxed);
        self.lfe_gain_bits
            .store(snap.lfe_gain.clamp(0.0, 1.5).to_bits(), Ordering::Relaxed);
        self.surround_gain_bits.store(
            snap.surround_gain.clamp(0.0, 1.5).to_bits(),
            Ordering::Relaxed,
        );
        self.lfe_crossover_hz_bits.store(
            snap.lfe_crossover_hz.clamp(40.0, 200.0).to_bits(),
            Ordering::Relaxed,
        );
        self.center_width_bits.store(
            snap.center_width.clamp(0.0, 1.0).to_bits(),
            Ordering::Relaxed,
        );
        self.bass_management
            .store(u32::from(snap.bass_management), Ordering::Relaxed);
        self.version.store(STATE_VERSION, Ordering::Relaxed);
        self.magic.store(STATE_MAGIC, Ordering::Release);
    }

    #[inline]
    pub fn read(&self) -> DspSnapshot {
        if self.magic.load(Ordering::Acquire) != STATE_MAGIC {
            return DspSnapshot::default();
        }
        let ver = self.version.load(Ordering::Relaxed);
        let (center_width, bass_management) = if ver >= 2 {
            (
                f32::from_bits(self.center_width_bits.load(Ordering::Relaxed)).clamp(0.0, 1.0),
                self.bass_management.load(Ordering::Relaxed) != 0,
            )
        } else {
            (0.50, false)
        };
        DspSnapshot {
            enabled: self.enabled.load(Ordering::Relaxed) != 0,
            mode: ModeCode::from_u32(self.mode.load(Ordering::Relaxed)),
            center_gain: f32::from_bits(self.center_gain_bits.load(Ordering::Relaxed))
                .clamp(0.0, 1.5),
            lfe_gain: f32::from_bits(self.lfe_gain_bits.load(Ordering::Relaxed)).clamp(0.0, 1.5),
            surround_gain: f32::from_bits(self.surround_gain_bits.load(Ordering::Relaxed))
                .clamp(0.0, 1.5),
            lfe_crossover_hz: f32::from_bits(self.lfe_crossover_hz_bits.load(Ordering::Relaxed))
                .clamp(40.0, 200.0),
            center_width,
            bass_management,
        }
    }

    #[inline]
    pub fn telemetry(&self) -> ApoTelemetry {
        ApoTelemetry {
            attach_count: self.apo_attach_count.load(Ordering::Relaxed),
            factory_count: self.apo_factory_count.load(Ordering::Relaxed),
            init_count: self.apo_init_count.load(Ordering::Relaxed),
            format_ok: self.apo_format_ok.load(Ordering::Relaxed),
            format_reject: self.apo_format_reject.load(Ordering::Relaxed),
            lock_count: self.apo_lock_count.load(Ordering::Relaxed),
            locked_channels: self.apo_locked_channels.load(Ordering::Relaxed),
            process_calls: self.apo_process_calls.load(Ordering::Relaxed),
            true_51_active: self.apo_true_51_active.load(Ordering::Relaxed) != 0,
        }
    }
}

/// Owned memory-mapped view of `SharedStateLayout`.
pub struct MappedState {
    file: HANDLE,
    mapping: HANDLE,
    view: MEMORY_MAPPED_VIEW_ADDRESS,
    writable: bool,
}

// SAFETY: The mapped region consists exclusively of `AtomicU32` fields and lives
// for the entire lifetime of `MappedState`.
unsafe impl Send for MappedState {}
unsafe impl Sync for MappedState {}

impl MappedState {
    /// Opens the shared state file read/write (or read-only fallback) inside `audiodg.exe`.
    pub fn open_for_apo(path: &str) -> Option<Self> {
        let wide: Vec<u16> = path.encode_utf16().chain(Some(0)).collect();
        let map_len = SHARED_MAP_BYTES as u32;
        unsafe {
            if let Ok(file) = CreateFileW(
                PCWSTR(wide.as_ptr()),
                GENERIC_READ.0 | GENERIC_WRITE.0,
                FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
                None,
                OPEN_EXISTING,
                FILE_ATTRIBUTE_NORMAL,
                None,
            ) {
                if let Ok(mapping) =
                    CreateFileMappingW(file, None, PAGE_READWRITE, 0, map_len, PCWSTR::null())
                {
                    let view = MapViewOfFile(mapping, FILE_MAP_WRITE, 0, 0, SHARED_MAP_BYTES);
                    if !view.Value.is_null() {
                        return Some(Self {
                            file,
                            mapping,
                            view,
                            writable: true,
                        });
                    }
                    let _ = CloseHandle(mapping);
                }
                let _ = CloseHandle(file);
            }
            Self::open_readonly(path)
        }
    }

    /// Opens the shared state file read-only.
    pub fn open_readonly(path: &str) -> Option<Self> {
        let wide: Vec<u16> = path.encode_utf16().chain(Some(0)).collect();
        let map_len = SHARED_MAP_BYTES as u32;
        unsafe {
            let file = CreateFileW(
                PCWSTR(wide.as_ptr()),
                GENERIC_READ.0,
                FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
                None,
                OPEN_EXISTING,
                FILE_ATTRIBUTE_NORMAL,
                None,
            )
            .ok()?;

            let mapping = CreateFileMappingW(file, None, PAGE_READONLY, 0, map_len, PCWSTR::null());
            let Ok(mapping) = mapping else {
                let _ = CloseHandle(file);
                return None;
            };

            let view = MapViewOfFile(mapping, FILE_MAP_READ, 0, 0, SHARED_MAP_BYTES);
            if view.Value.is_null() {
                let _ = CloseHandle(mapping);
                let _ = CloseHandle(file);
                return None;
            }

            Some(Self {
                file,
                mapping,
                view,
                writable: false,
            })
        }
    }

    /// Opens or creates the shared state file read/write (used by `Surround51.exe`).
    pub fn open_or_create_writable(path: &str, initial: &DspSnapshot) -> Option<Self> {
        if let Some(parent) = std::path::Path::new(path).parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        let wide: Vec<u16> = path.encode_utf16().chain(Some(0)).collect();
        let map_len = SHARED_MAP_BYTES as u32;
        unsafe {
            let file = CreateFileW(
                PCWSTR(wide.as_ptr()),
                GENERIC_READ.0 | GENERIC_WRITE.0,
                FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
                None,
                OPEN_EXISTING,
                FILE_ATTRIBUTE_NORMAL,
                None,
            )
            .or_else(|_| {
                CreateFileW(
                    PCWSTR(wide.as_ptr()),
                    GENERIC_READ.0 | GENERIC_WRITE.0,
                    FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
                    None,
                    CREATE_ALWAYS,
                    FILE_ATTRIBUTE_NORMAL,
                    None,
                )
            })
            .ok()?;

            let mapping =
                CreateFileMappingW(file, None, PAGE_READWRITE, 0, map_len, PCWSTR::null());
            let Ok(mapping) = mapping else {
                let _ = CloseHandle(file);
                return None;
            };

            let view = MapViewOfFile(mapping, FILE_MAP_WRITE, 0, 0, SHARED_MAP_BYTES);
            if view.Value.is_null() {
                let _ = CloseHandle(mapping);
                let _ = CloseHandle(file);
                return None;
            }

            let mapped = Self {
                file,
                mapping,
                view,
                writable: true,
            };
            mapped.write(initial);
            Some(mapped)
        }
    }

    #[inline]
    pub fn layout(&self) -> &SharedStateLayout {
        // SAFETY: `view.Value` is a non-null 128-byte page-aligned mapping of `SharedStateLayout`.
        unsafe { &*(self.view.Value as *const SharedStateLayout) }
    }

    #[inline]
    pub fn is_writable(&self) -> bool {
        self.writable
    }

    #[inline]
    pub fn read(&self) -> DspSnapshot {
        self.layout().read()
    }

    #[inline]
    pub fn telemetry(&self) -> ApoTelemetry {
        self.layout().telemetry()
    }

    pub fn write(&self, snap: &DspSnapshot) {
        if self.writable {
            self.layout().write(snap);
        }
    }
}

impl Drop for MappedState {
    fn drop(&mut self) {
        unsafe {
            if !self.view.Value.is_null() {
                let _ = UnmapViewOfFile(self.view);
                self.view.Value = ptr::null_mut();
            }
            if !self.mapping.is_invalid() {
                let _ = CloseHandle(self.mapping);
            }
            if !self.file.is_invalid() {
                let _ = CloseHandle(self.file);
            }
        }
    }
}
