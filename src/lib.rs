//! Native Windows Audio Processing Object (APO) COM DLL (`surround51_apo.dll`)
//! with full Microsoft COM Aggregation support for Windows Audio Engine (`audiodg.exe`).
//!
//! Runs directly inside `audiodg.exe` on `Speakers (Realtek(R) Audio)` with zero
//! external software, zero virtual cables, and ~0 ms latency.

pub mod dsp;
pub mod shared;

use std::cell::UnsafeCell;
use std::ffi::c_void;
use std::ptr;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicUsize, Ordering};

use windows::Win32::Foundation::{
    CLASS_E_CLASSNOTAVAILABLE, CLASS_E_NOAGGREGATION, E_INVALIDARG, E_NOINTERFACE, E_POINTER,
    HANDLE, HMODULE, S_FALSE, S_OK,
};
use windows::Win32::Media::Audio::Apo::{
    APO_CONNECTION_DESCRIPTOR, APO_CONNECTION_PROPERTY, APO_FLAG,
    APO_FLAG_BITSPERSAMPLE_MUST_MATCH, APO_FLAG_FRAMESPERSECOND_MUST_MATCH, APO_FLAG_INPLACE,
    APO_FLAG_SAMPLESPERFRAME_MUST_MATCH, APO_REG_PROPERTIES, AUDIO_SYSTEMEFFECT,
    AUDIO_SYSTEMEFFECT_STATE, BUFFER_VALID, IAudioMediaType, IAudioProcessingObject,
    IAudioProcessingObject_Vtbl, IAudioProcessingObjectConfiguration,
    IAudioProcessingObjectConfiguration_Vtbl, IAudioProcessingObjectRT,
    IAudioProcessingObjectRT_Vtbl, IAudioSystemEffects, IAudioSystemEffects_Vtbl,
    IAudioSystemEffects2, IAudioSystemEffects2_Vtbl, IAudioSystemEffects3,
    IAudioSystemEffects3_Vtbl, UNCOMPRESSEDAUDIOFORMAT,
};
use windows::Win32::System::Com::{
    CoTaskMemAlloc, IClassFactory, IClassFactory_Impl,
};
use windows::Win32::System::LibraryLoader::DisableThreadLibraryCalls;
use windows::Win32::System::SystemServices::DLL_PROCESS_ATTACH;
use windows_core::{BOOL, Error, GUID, HRESULT, IUnknown, IUnknown_Vtbl, Interface, Ref, implement};

use crate::dsp::SurroundUpmixer;
use crate::shared::{APO_CLSID, DspSnapshot, MappedState, SHARED_STATE_PATH};

const KSDATAFORMAT_SUBTYPE_IEEE_FLOAT: GUID =
    GUID::from_u128(0x0000_0003_0000_0010_8000_00aa_0038_9b71);
const APOERR_ALREADY_INITIALIZED: HRESULT = HRESULT(0x887D_0001u32 as i32);
const APOERR_NOT_INITIALIZED: HRESULT = HRESULT(0x887D_0002u32 as i32);
const APOERR_ALREADY_UNLOCKED: HRESULT = HRESULT(0x887D_0003u32 as i32);
const APOERR_NUM_CONNECTIONS_INVALID: HRESULT = HRESULT(0x887D_0004u32 as i32);
const APOERR_FORMAT_NOT_SUPPORTED: HRESULT = HRESULT(0x887D_0006u32 as i32);

static OBJECT_COUNT: AtomicUsize = AtomicUsize::new(0);
static LOCK_COUNT: AtomicUsize = AtomicUsize::new(0);
static DIAG_LINES: AtomicUsize = AtomicUsize::new(0);

fn diag_log(msg: &str) {
    if DIAG_LINES.fetch_add(1, Ordering::Relaxed) >= 50 {
        return;
    }
    if let Ok(mut f) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(r"C:\ProgramData\Surround51\apo_diag.txt")
    {
        use std::io::Write;
        let _ = writeln!(f, "{msg}");
    }
}

fn fmt_guid(g: &GUID) -> String {
    format!(
        "{{{:08X}-{:04X}-{:04X}-{:02X}{:02X}-{:02X}{:02X}{:02X}{:02X}{:02X}{:02X}}}",
        g.data1, g.data2, g.data3, g.data4[0], g.data4[1], g.data4[2], g.data4[3], g.data4[4],
        g.data4[5], g.data4[6], g.data4[7],
    )
}

/// Returns all 6 COM interface IIDs supported by our APO.
pub fn apo_interface_iids() -> [GUID; 6] {
    [
        IAudioProcessingObject::IID,
        IAudioProcessingObjectRT::IID,
        IAudioProcessingObjectConfiguration::IID,
        IAudioSystemEffects::IID,
        IAudioSystemEffects2::IID,
        IAudioSystemEffects3::IID,
    ]
}

struct RtState {
    channels: usize,
    sample_rate: f32,
    upmixer: SurroundUpmixer,
    mapped: Option<MappedState>,
}

/// Textbook COM-aggregatable APO object.
///
/// Layout: 5 consecutive vtable pointers (`slot 0..=4`) so any interface pointer can
/// recover `&AggregatedApo` via simple pointer subtraction, with slot 0 serving as the
/// non-delegating `IUnknown` when aggregated by `audiodg.exe`.
#[repr(C)]
struct AggregatedApo {
    vtbl_nd_unk: *const IUnknown_Vtbl,                       // slot 0: Non-delegating IUnknown
    vtbl_apo: *const IAudioProcessingObject_Vtbl,            // slot 1: IAudioProcessingObject
    vtbl_rt: *const IAudioProcessingObjectRT_Vtbl,           // slot 2: IAudioProcessingObjectRT
    vtbl_cfg: *const IAudioProcessingObjectConfiguration_Vtbl, // slot 3: IAudioProcessingObjectConfiguration
    vtbl_fx3: *const IAudioSystemEffects3_Vtbl,              // slot 4: IAudioSystemEffects / 2 / 3
    ref_count: AtomicU32,
    /// Raw `IUnknown*` of the controlling outer object (null if not aggregated; never AddRef'd).
    outer: *mut c_void,
    initialized: AtomicBool,
    locked: AtomicBool,
    rt: UnsafeCell<RtState>,
}

// SAFETY: Follows Windows APO threading contract (non-RT setup before LockForProcess;
// APOProcess exclusively on the RT audio thread while locked).
unsafe impl Send for AggregatedApo {}
unsafe impl Sync for AggregatedApo {}

impl AggregatedApo {
    fn alloc(outer: *mut c_void) -> *mut Self {
        OBJECT_COUNT.fetch_add(1, Ordering::Relaxed);
        Box::into_raw(Box::new(Self {
            vtbl_nd_unk: &VTBL_ND_UNK,
            vtbl_apo: &VTBL_APO,
            vtbl_rt: &VTBL_RT,
            vtbl_cfg: &VTBL_CFG,
            vtbl_fx3: &VTBL_FX3,
            ref_count: AtomicU32::new(1),
            outer,
            initialized: AtomicBool::new(false),
            locked: AtomicBool::new(false),
            rt: UnsafeCell::new(RtState {
                channels: 6,
                sample_rate: 48_000.0,
                upmixer: SurroundUpmixer::new(48_000.0),
                mapped: MappedState::open_for_apo(SHARED_STATE_PATH),
            }),
        }))
    }

    #[inline]
    unsafe fn from_slot<'a>(this: *mut c_void, slot: usize) -> &'a Self {
        unsafe { &*((this as *const *const c_void).sub(slot) as *const Self) }
    }

    #[inline]
    fn slot_ptr(&self, slot: usize) -> *mut c_void {
        unsafe { (self as *const Self as *const *const c_void).add(slot) as *mut c_void }
    }

    #[inline]
    fn nd_addref(&self) -> u32 {
        self.ref_count.fetch_add(1, Ordering::Relaxed) + 1
    }

    #[inline]
    unsafe fn nd_release(&self) -> u32 {
        let prev = self.ref_count.fetch_sub(1, Ordering::Release);
        if prev == 1 {
            std::sync::atomic::fence(Ordering::Acquire);
            OBJECT_COUNT.fetch_sub(1, Ordering::Relaxed);
            unsafe {
                drop(Box::from_raw(self as *const Self as *mut Self));
            }
            0
        } else {
            prev - 1
        }
    }

    #[inline]
    unsafe fn delegating_addref(&self) -> u32 {
        if !self.outer.is_null() {
            unsafe {
                let vtbl = *(self.outer as *const *const IUnknown_Vtbl);
                ((*vtbl).AddRef)(self.outer)
            }
        } else {
            self.nd_addref()
        }
    }

    #[inline]
    unsafe fn delegating_release(&self) -> u32 {
        if !self.outer.is_null() {
            unsafe {
                let vtbl = *(self.outer as *const *const IUnknown_Vtbl);
                ((*vtbl).Release)(self.outer)
            }
        } else {
            unsafe { self.nd_release() }
        }
    }

    unsafe fn delegating_qi(&self, riid: *const GUID, ppv: *mut *mut c_void) -> HRESULT {
        if !self.outer.is_null() {
            unsafe {
                let vtbl = *(self.outer as *const *const IUnknown_Vtbl);
                ((*vtbl).QueryInterface)(self.outer, riid, ppv)
            }
        } else {
            unsafe { self.nd_qi(riid, ppv) }
        }
    }

    unsafe fn nd_qi(&self, riid: *const GUID, ppv: *mut *mut c_void) -> HRESULT {
        if riid.is_null() || ppv.is_null() {
            return E_POINTER;
        }
        unsafe {
            *ppv = ptr::null_mut();
        }
        let iid = unsafe { *riid };

        if iid == IUnknown::IID {
            unsafe {
                *ppv = self.slot_ptr(0);
            }
            self.nd_addref();
            return S_OK;
        }

        let slot = if iid == IAudioProcessingObject::IID {
            Some(1)
        } else if iid == IAudioProcessingObjectRT::IID {
            Some(2)
        } else if iid == IAudioProcessingObjectConfiguration::IID {
            Some(3)
        } else if iid == IAudioSystemEffects::IID
            || iid == IAudioSystemEffects2::IID
            || iid == IAudioSystemEffects3::IID
        {
            Some(4)
        } else {
            None
        };

        if let Some(s) = slot {
            unsafe {
                *ppv = self.slot_ptr(s);
                self.delegating_addref();
            }
            S_OK
        } else {
            E_NOINTERFACE
        }
    }

    unsafe fn check_format(
        &self,
        opposite: *mut c_void,
        requested: *mut c_void,
        out_supported: *mut *mut c_void,
    ) -> HRESULT {
        if requested.is_null() || out_supported.is_null() {
            return E_POINTER;
        }
        unsafe {
            *out_supported = ptr::null_mut();
        }

        let req_ref: &IAudioMediaType = unsafe { &*(&requested as *const *mut c_void as *const IAudioMediaType) };
        let mut req_fmt = UNCOMPRESSEDAUDIOFORMAT::default();
        if let Err(e) = unsafe { req_ref.GetUncompressedAudioFormat(&mut req_fmt) } {
            return e.code();
        }

        let is_float32 = req_fmt.guidFormatType == KSDATAFORMAT_SUBTYPE_IEEE_FLOAT
            && req_fmt.dwBytesPerSampleContainer == 4
            && req_fmt.dwValidBitsPerSample == 32
            && req_fmt.dwSamplesPerFrame >= 1
            && req_fmt.fFramesPerSecond >= 8_000.0;

        if !is_float32 {
            diag_log(&format!(
                "check_format REJECTED ch={} sr={} bits={} bytes={} guid={}",
                req_fmt.dwSamplesPerFrame,
                req_fmt.fFramesPerSecond,
                req_fmt.dwValidBitsPerSample,
                req_fmt.dwBytesPerSampleContainer,
                fmt_guid(&req_fmt.guidFormatType)
            ));
            unsafe {
                if let Some(ref m) = (*self.rt.get()).mapped
                    && m.is_writable()
                {
                    m.layout().apo_format_reject.fetch_add(1, Ordering::Relaxed);
                }
            }
            return APOERR_FORMAT_NOT_SUPPORTED;
        }

        if !opposite.is_null() {
            let opp_ref: &IAudioMediaType =
                unsafe { &*(&opposite as *const *mut c_void as *const IAudioMediaType) };
            let mut opp_fmt = UNCOMPRESSEDAUDIOFORMAT::default();
            if let Err(e) = unsafe { opp_ref.GetUncompressedAudioFormat(&mut opp_fmt) } {
                return e.code();
            }
            let matches = opp_fmt.guidFormatType == KSDATAFORMAT_SUBTYPE_IEEE_FLOAT
                && opp_fmt.dwBytesPerSampleContainer == 4
                && opp_fmt.dwValidBitsPerSample == 32
                && opp_fmt.dwSamplesPerFrame == req_fmt.dwSamplesPerFrame
                && (opp_fmt.fFramesPerSecond - req_fmt.fFramesPerSecond).abs() < 1.0;
            if !matches {
                unsafe {
                    if let Some(ref m) = (*self.rt.get()).mapped
                        && m.is_writable()
                    {
                        m.layout().apo_format_reject.fetch_add(1, Ordering::Relaxed);
                    }
                }
                return APOERR_FORMAT_NOT_SUPPORTED;
            }
        }

        // Supported: AddRef and return the requested IAudioMediaType.
        let cloned = req_ref.clone();
        unsafe {
            *out_supported = cloned.into_raw();
            if let Some(ref m) = (*self.rt.get()).mapped
                && m.is_writable()
            {
                m.layout().apo_format_ok.fetch_add(1, Ordering::Relaxed);
            }
        }
        S_OK
    }
}

// --- Slot 0: Non-delegating IUnknown ---

unsafe extern "system" fn nd_qi(
    this: *mut c_void,
    riid: *const GUID,
    ppv: *mut *mut c_void,
) -> HRESULT {
    unsafe { AggregatedApo::from_slot(this, 0).nd_qi(riid, ppv) }
}

unsafe extern "system" fn nd_addref(this: *mut c_void) -> u32 {
    unsafe { AggregatedApo::from_slot(this, 0).nd_addref() }
}

unsafe extern "system" fn nd_release(this: *mut c_void) -> u32 {
    unsafe { AggregatedApo::from_slot(this, 0).nd_release() }
}

static VTBL_ND_UNK: IUnknown_Vtbl = IUnknown_Vtbl {
    QueryInterface: nd_qi,
    AddRef: nd_addref,
    Release: nd_release,
};

// --- Delegating IUnknown thunks for slots 1..=4 ---

unsafe extern "system" fn del_qi<const SLOT: usize>(
    this: *mut c_void,
    riid: *const GUID,
    ppv: *mut *mut c_void,
) -> HRESULT {
    unsafe { AggregatedApo::from_slot(this, SLOT).delegating_qi(riid, ppv) }
}

unsafe extern "system" fn del_addref<const SLOT: usize>(this: *mut c_void) -> u32 {
    unsafe { AggregatedApo::from_slot(this, SLOT).delegating_addref() }
}

unsafe extern "system" fn del_release<const SLOT: usize>(this: *mut c_void) -> u32 {
    unsafe { AggregatedApo::from_slot(this, SLOT).delegating_release() }
}

const fn delegating_unk<const SLOT: usize>() -> IUnknown_Vtbl {
    IUnknown_Vtbl {
        QueryInterface: del_qi::<SLOT>,
        AddRef: del_addref::<SLOT>,
        Release: del_release::<SLOT>,
    }
}

// --- Slot 1: IAudioProcessingObject ---

unsafe extern "system" fn apo_reset(this: *mut c_void) -> HRESULT {
    let me = unsafe { AggregatedApo::from_slot(this, 1) };
    if !me.locked.load(Ordering::Acquire) {
        unsafe {
            (*me.rt.get()).upmixer.reset();
        }
    }
    S_OK
}

unsafe extern "system" fn apo_get_latency(_this: *mut c_void, pltime: *mut i64) -> HRESULT {
    if pltime.is_null() {
        return E_POINTER;
    }
    unsafe {
        *pltime = 0;
    }
    S_OK
}

unsafe extern "system" fn apo_get_reg_props(
    _this: *mut c_void,
    ppregprops: *mut *mut APO_REG_PROPERTIES,
) -> HRESULT {
    if ppregprops.is_null() {
        return E_POINTER;
    }
    let iids = apo_interface_iids();
    let extra_bytes = (iids.len().saturating_sub(1)) * std::mem::size_of::<GUID>();
    let total_size = std::mem::size_of::<APO_REG_PROPERTIES>() + extra_bytes;

    unsafe {
        let raw = CoTaskMemAlloc(total_size) as *mut APO_REG_PROPERTIES;
        if raw.is_null() {
            *ppregprops = ptr::null_mut();
            return E_POINTER;
        }
        ptr::write_bytes(raw as *mut u8, 0, total_size);

        let props = &mut *raw;
        props.clsid = APO_CLSID;
        props.Flags = APO_FLAG(
            APO_FLAG_INPLACE.0
                | APO_FLAG_SAMPLESPERFRAME_MUST_MATCH.0
                | APO_FLAG_FRAMESPERSECOND_MUST_MATCH.0
                | APO_FLAG_BITSPERSAMPLE_MUST_MATCH.0,
        );
        write_utf16(&mut props.szFriendlyName, "Surround 5.1 Audio Engine");
        write_utf16(&mut props.szCopyrightInfo, "Surround 5.1");
        props.u32MajorVersion = 1;
        props.u32MinorVersion = 0;
        props.u32MinInputConnections = 1;
        props.u32MaxInputConnections = 1;
        props.u32MinOutputConnections = 1;
        props.u32MaxOutputConnections = 1;
        props.u32MaxInstances = u32::MAX;
        props.u32NumAPOInterfaces = iids.len() as u32;

        let list_ptr = props.iidAPOInterfaceList.as_mut_ptr();
        for (idx, iid) in iids.iter().enumerate() {
            ptr::write(list_ptr.add(idx), *iid);
        }

        *ppregprops = raw;
    }
    S_OK
}

unsafe extern "system" fn apo_initialize(
    this: *mut c_void,
    cbdatasize: u32,
    _pbydata: *const u8,
) -> HRESULT {
    let me = unsafe { AggregatedApo::from_slot(this, 1) };
    if me.initialized.swap(true, Ordering::AcqRel) {
        return APOERR_ALREADY_INITIALIZED;
    }
    unsafe {
        let rt = &mut *me.rt.get();
        if rt.mapped.is_none() {
            rt.mapped = MappedState::open_for_apo(SHARED_STATE_PATH);
        }
        if let Some(ref m) = rt.mapped
            && m.is_writable()
        {
            m.layout().apo_init_count.fetch_add(1, Ordering::Relaxed);
        }
    }
    diag_log(&format!("Initialize OK cbDataSize={cbdatasize}"));
    S_OK
}

unsafe extern "system" fn apo_is_input_supported(
    this: *mut c_void,
    popposite: *mut c_void,
    prequested: *mut c_void,
    ppsupported: *mut *mut c_void,
) -> HRESULT {
    unsafe { AggregatedApo::from_slot(this, 1).check_format(popposite, prequested, ppsupported) }
}

unsafe extern "system" fn apo_is_output_supported(
    this: *mut c_void,
    popposite: *mut c_void,
    prequested: *mut c_void,
    ppsupported: *mut *mut c_void,
) -> HRESULT {
    unsafe { AggregatedApo::from_slot(this, 1).check_format(popposite, prequested, ppsupported) }
}

unsafe extern "system" fn apo_get_input_channels(
    this: *mut c_void,
    pcount: *mut u32,
) -> HRESULT {
    if pcount.is_null() {
        return E_POINTER;
    }
    let me = unsafe { AggregatedApo::from_slot(this, 1) };
    if !me.locked.load(Ordering::Acquire) {
        return APOERR_ALREADY_UNLOCKED;
    }
    unsafe {
        *pcount = (*me.rt.get()).channels as u32;
    }
    S_OK
}

static VTBL_APO: IAudioProcessingObject_Vtbl = IAudioProcessingObject_Vtbl {
    base__: delegating_unk::<1>(),
    Reset: apo_reset,
    GetLatency: apo_get_latency,
    GetRegistrationProperties: apo_get_reg_props,
    Initialize: apo_initialize,
    IsInputFormatSupported: apo_is_input_supported,
    IsOutputFormatSupported: apo_is_output_supported,
    GetInputChannelCount: apo_get_input_channels,
};

// --- Slot 2: IAudioProcessingObjectRT ---

unsafe extern "system" fn rt_process(
    this: *mut c_void,
    u32numinputconnections: u32,
    ppinputconnections: *const *const APO_CONNECTION_PROPERTY,
    u32numoutputconnections: u32,
    ppoutputconnections: *mut *mut APO_CONNECTION_PROPERTY,
) {
    if u32numinputconnections == 0
        || u32numoutputconnections == 0
        || ppinputconnections.is_null()
        || ppoutputconnections.is_null()
    {
        return;
    }

    let me = unsafe { AggregatedApo::from_slot(this, 2) };
    unsafe {
        let in_ptr = *ppinputconnections;
        let out_ptr = *ppoutputconnections;
        if in_ptr.is_null() || out_ptr.is_null() {
            return;
        }
        let in_prop = &*in_ptr;
        let out_prop = &mut *out_ptr;

        let frames = in_prop.u32ValidFrameCount as usize;
        out_prop.u32ValidFrameCount = in_prop.u32ValidFrameCount;
        out_prop.u32BufferFlags = in_prop.u32BufferFlags;

        if in_prop.u32BufferFlags != BUFFER_VALID
            || frames == 0
            || in_prop.pBuffer == 0
            || out_prop.pBuffer == 0
        {
            return;
        }

        let rt = &mut *me.rt.get();
        let channels = rt.channels;
        let total_samples = frames.saturating_mul(channels);
        if total_samples == 0 {
            return;
        }

        let dst = out_prop.pBuffer as *mut f32;
        if in_prop.pBuffer != out_prop.pBuffer {
            let src = in_prop.pBuffer as *const f32;
            ptr::copy_nonoverlapping(src, dst, total_samples);
        }

        if channels >= 6 {
            let cfg = if let Some(ref m) = rt.mapped {
                if m.is_writable() {
                    m.layout().apo_process_calls.fetch_add(1, Ordering::Relaxed);
                }
                m.read()
            } else {
                DspSnapshot::default()
            };
            let out_slice = std::slice::from_raw_parts_mut(dst, total_samples);
            rt.upmixer.process_buffer(out_slice, channels, &cfg);
        }
    }
}

unsafe extern "system" fn rt_calc_in(_this: *mut c_void, out_frames: u32) -> u32 {
    out_frames
}

unsafe extern "system" fn rt_calc_out(_this: *mut c_void, in_frames: u32) -> u32 {
    in_frames
}

static VTBL_RT: IAudioProcessingObjectRT_Vtbl = IAudioProcessingObjectRT_Vtbl {
    base__: delegating_unk::<2>(),
    APOProcess: rt_process,
    CalcInputFrames: rt_calc_in,
    CalcOutputFrames: rt_calc_out,
};

// --- Slot 3: IAudioProcessingObjectConfiguration ---

unsafe extern "system" fn cfg_lock(
    this: *mut c_void,
    u32numinputconnections: u32,
    ppinputconnections: *const *const APO_CONNECTION_DESCRIPTOR,
    u32numoutputconnections: u32,
    ppoutputconnections: *const *const APO_CONNECTION_DESCRIPTOR,
) -> HRESULT {
    let me = unsafe { AggregatedApo::from_slot(this, 3) };
    if !me.initialized.load(Ordering::Acquire) {
        return APOERR_NOT_INITIALIZED;
    }
    if u32numinputconnections != 1 || u32numoutputconnections != 1 {
        return APOERR_NUM_CONNECTIONS_INVALID;
    }
    if ppinputconnections.is_null() || ppoutputconnections.is_null() {
        return E_POINTER;
    }

    unsafe {
        let in_desc_ptr = *ppinputconnections;
        let out_desc_ptr = *ppoutputconnections;
        if in_desc_ptr.is_null() || out_desc_ptr.is_null() {
            return E_POINTER;
        }
        let in_desc = &*in_desc_ptr;
        let Some(ref fmt_iface) = *in_desc.pFormat else {
            return E_INVALIDARG;
        };
        let mut fmt = UNCOMPRESSEDAUDIOFORMAT::default();
        if let Err(e) = fmt_iface.GetUncompressedAudioFormat(&mut fmt) {
            return e.code();
        }

        let rt = &mut *me.rt.get();
        rt.channels = fmt.dwSamplesPerFrame as usize;
        rt.sample_rate = fmt.fFramesPerSecond;
        rt.upmixer.reconfigure(rt.sample_rate);
        if rt.mapped.is_none() {
            rt.mapped = MappedState::open_for_apo(SHARED_STATE_PATH);
        }
        if let Some(ref m) = rt.mapped
            && m.is_writable()
        {
            m.layout().apo_lock_count.fetch_add(1, Ordering::Relaxed);
            m.layout()
                .apo_locked_channels
                .store(rt.channels as u32, Ordering::Relaxed);
        }
        diag_log(&format!(
            "LockForProcess OK ch={} sr={}",
            rt.channels, rt.sample_rate
        ));
    }

    me.locked.store(true, Ordering::Release);
    S_OK
}

unsafe extern "system" fn cfg_unlock(this: *mut c_void) -> HRESULT {
    let me = unsafe { AggregatedApo::from_slot(this, 3) };
    if !me.locked.swap(false, Ordering::AcqRel) {
        return APOERR_ALREADY_UNLOCKED;
    }
    S_OK
}

static VTBL_CFG: IAudioProcessingObjectConfiguration_Vtbl =
    IAudioProcessingObjectConfiguration_Vtbl {
        base__: delegating_unk::<3>(),
        LockForProcess: cfg_lock,
        UnlockForProcess: cfg_unlock,
    };

// --- Slot 4: IAudioSystemEffects / IAudioSystemEffects2 / IAudioSystemEffects3 ---

unsafe extern "system" fn fx2_get_effects_list(
    _this: *mut c_void,
    ppeffectsids: *mut *mut GUID,
    pceffects: *mut u32,
    _event: HANDLE,
) -> HRESULT {
    if ppeffectsids.is_null() || pceffects.is_null() {
        return E_POINTER;
    }
    unsafe {
        *ppeffectsids = ptr::null_mut();
        *pceffects = 0;
    }
    S_OK
}

unsafe extern "system" fn fx3_get_controllable(
    _this: *mut c_void,
    effects: *mut *mut AUDIO_SYSTEMEFFECT,
    numeffects: *mut u32,
    _event: HANDLE,
) -> HRESULT {
    if effects.is_null() || numeffects.is_null() {
        return E_POINTER;
    }
    unsafe {
        *effects = ptr::null_mut();
        *numeffects = 0;
    }
    S_OK
}

unsafe extern "system" fn fx3_set_state(
    _this: *mut c_void,
    _effectid: GUID,
    _state: AUDIO_SYSTEMEFFECT_STATE,
) -> HRESULT {
    S_OK
}

static VTBL_FX3: IAudioSystemEffects3_Vtbl = IAudioSystemEffects3_Vtbl {
    base__: IAudioSystemEffects2_Vtbl {
        base__: IAudioSystemEffects_Vtbl {
            base__: delegating_unk::<4>(),
        },
        GetEffectsList: fx2_get_effects_list,
    },
    GetControllableSystemEffectsList: fx3_get_controllable,
    SetAudioSystemEffectState: fx3_set_state,
};

// --- COM Class Factory ---

#[implement(IClassFactory)]
struct SurroundApoFactory;

impl IClassFactory_Impl for SurroundApoFactory_Impl {
    fn CreateInstance(
        &self,
        punkouter: Ref<IUnknown>,
        riid: *const GUID,
        ppvobject: *mut *mut c_void,
    ) -> windows_core::Result<()> {
        if ppvobject.is_null() || riid.is_null() {
            return Err(Error::from(E_POINTER));
        }
        unsafe {
            *ppvobject = ptr::null_mut();
        }
        let iid = unsafe { *riid };

        let outer_raw = punkouter
            .as_ref()
            .map_or(ptr::null_mut(), Interface::as_raw);

        // Per COM aggregation spec, an aggregated instance MUST initially request IID_IUnknown.
        if !outer_raw.is_null() && iid != IUnknown::IID {
            return Err(Error::from(CLASS_E_NOAGGREGATION));
        }

        let obj = AggregatedApo::alloc(outer_raw);
        let hr = unsafe { (*obj).nd_qi(riid, ppvobject) };
        // Balance initial refcount=1 against the AddRef inside nd_qi.
        unsafe {
            (*obj).nd_release();
        }
        diag_log(&format!(
            "CreateInstance agg={} riid={} hr=0x{:08X}",
            !outer_raw.is_null(),
            fmt_guid(&iid),
            hr.0 as u32
        ));
        hr.ok()
    }

    fn LockServer(&self, flock: BOOL) -> windows_core::Result<()> {
        if flock.as_bool() {
            LOCK_COUNT.fetch_add(1, Ordering::Relaxed);
        } else {
            LOCK_COUNT.fetch_sub(1, Ordering::Relaxed);
        }
        Ok(())
    }
}

fn write_utf16(dst: &mut [u16], src: &str) {
    for (slot, unit) in dst.iter_mut().zip(src.encode_utf16()) {
        *slot = unit;
    }
    if let Some(last) = dst.last_mut() {
        *last = 0;
    }
}

/// Standard Win32 DLL entry point invoked by the OS loader.
///
/// # Safety
/// Must only be invoked by the Windows loader according to the `DllMain` contract.
#[unsafe(no_mangle)]
pub unsafe extern "system" fn DllMain(
    hinst: HMODULE,
    reason: u32,
    _reserved: *mut c_void,
) -> BOOL {
    if reason == DLL_PROCESS_ATTACH {
        unsafe {
            let _ = DisableThreadLibraryCalls(hinst);
        }
        if let Some(m) = MappedState::open_for_apo(SHARED_STATE_PATH)
            && m.is_writable()
        {
            m.layout().apo_attach_count.fetch_add(1, Ordering::Relaxed);
        }
    }
    BOOL(1)
}

/// Standard COM class factory entry point invoked by `audiodg.exe`.
///
/// # Safety
/// `rclsid`, `riid`, and `ppv` must be valid COM pointers when non-null.
#[unsafe(no_mangle)]
pub unsafe extern "system" fn DllGetClassObject(
    rclsid: *const GUID,
    riid: *const GUID,
    ppv: *mut *mut c_void,
) -> HRESULT {
    if rclsid.is_null() || riid.is_null() || ppv.is_null() {
        return E_POINTER;
    }
    unsafe {
        *ppv = ptr::null_mut();
        if *rclsid != APO_CLSID {
            return CLASS_E_CLASSNOTAVAILABLE;
        }
        if let Some(m) = MappedState::open_for_apo(SHARED_STATE_PATH)
            && m.is_writable()
        {
            m.layout().apo_factory_count.fetch_add(1, Ordering::Relaxed);
        }
        let factory: IClassFactory = SurroundApoFactory.into();
        let hr = factory.query(riid, ppv);
        diag_log(&format!(
            "DllGetClassObject riid={} hr=0x{:08X}",
            fmt_guid(&*riid),
            hr.0 as u32
        ));
        hr
    }
}

/// Standard COM unload query.
///
/// # Safety
/// Safe to invoke from COM runtime threads.
#[unsafe(no_mangle)]
pub unsafe extern "system" fn DllCanUnloadNow() -> HRESULT {
    if OBJECT_COUNT.load(Ordering::Acquire) == 0 && LOCK_COUNT.load(Ordering::Acquire) == 0 {
        S_OK
    } else {
        S_FALSE
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::mem::ManuallyDrop;
    use windows::Win32::Media::Audio::Apo::{
        APO_CONNECTION_BUFFER_TYPE_EXTERNAL, IAudioMediaType_Impl, IAudioSystemEffects_Impl,
    };
    use windows::Win32::Media::Audio::WAVEFORMATEX;
    use windows::Win32::System::Com::CoTaskMemFree;

    #[implement(IAudioMediaType)]
    struct MockMediaType {
        fmt: UNCOMPRESSEDAUDIOFORMAT,
    }

    impl IAudioMediaType_Impl for MockMediaType_Impl {
        fn IsCompressedFormat(&self) -> windows_core::Result<BOOL> {
            Ok(BOOL(0))
        }
        fn IsEqual(&self, _piaudiotype: Ref<IAudioMediaType>) -> windows_core::Result<u32> {
            Ok(0)
        }
        fn GetAudioFormat(&self) -> *mut WAVEFORMATEX {
            ptr::null_mut()
        }
        fn GetUncompressedAudioFormat(
            &self,
            puncompressedaudioformat: *mut UNCOMPRESSEDAUDIOFORMAT,
        ) -> windows_core::Result<()> {
            unsafe {
                *puncompressedaudioformat = self.fmt;
            }
            Ok(())
        }
    }

    #[implement(IAudioSystemEffects)]
    struct MockOuterAggregator;
    impl IAudioSystemEffects_Impl for MockOuterAggregator_Impl {}

    #[test]
    fn com_apo_lifecycle_and_6ch_processing() {
        unsafe {
            let mut factory_raw = ptr::null_mut();
            assert_eq!(
                DllGetClassObject(&APO_CLSID, &IClassFactory::IID, &mut factory_raw),
                S_OK
            );
            let factory = IClassFactory::from_raw(factory_raw);
            let apo: IAudioProcessingObject = factory.CreateInstance(None).unwrap();

            let props = apo.GetRegistrationProperties().unwrap();
            assert_eq!((*props).clsid, APO_CLSID);
            assert_eq!((*props).u32NumAPOInterfaces, 6);
            CoTaskMemFree(Some(props as *const _));

            apo.Initialize(&[]).unwrap();
            let fmt: IAudioMediaType = MockMediaType {
                fmt: UNCOMPRESSEDAUDIOFORMAT {
                    guidFormatType: KSDATAFORMAT_SUBTYPE_IEEE_FLOAT,
                    dwSamplesPerFrame: 6,
                    dwBytesPerSampleContainer: 4,
                    dwValidBitsPerSample: 32,
                    fFramesPerSecond: 192_000.0,
                    dwChannelMask: 0x3F,
                },
            }
            .into();
            assert!(apo.IsInputFormatSupported(None, &fmt).is_ok());

            let cfg: IAudioProcessingObjectConfiguration = apo.cast().unwrap();
            let mut samples = [0.6f32, -0.4, 0.0, 0.0, 0.0, 0.0];
            let conn_desc = APO_CONNECTION_DESCRIPTOR {
                Type: APO_CONNECTION_BUFFER_TYPE_EXTERNAL,
                pBuffer: samples.as_mut_ptr() as usize,
                u32MaxFrameCount: 1,
                pFormat: ManuallyDrop::new(Some(fmt.clone())),
                u32Signature: 0,
            };
            let in_ptrs = [&conn_desc as *const APO_CONNECTION_DESCRIPTOR];
            let out_ptrs = [&conn_desc as *const APO_CONNECTION_DESCRIPTOR];
            cfg.LockForProcess(&in_ptrs, &out_ptrs).unwrap();

            let rt: IAudioProcessingObjectRT = apo.cast().unwrap();
            let in_prop = APO_CONNECTION_PROPERTY {
                pBuffer: samples.as_ptr() as usize,
                u32ValidFrameCount: 1,
                u32BufferFlags: BUFFER_VALID,
                u32Signature: 0,
            };
            let mut out_prop = in_prop;
            let in_prop_ptrs = [&in_prop as *const APO_CONNECTION_PROPERTY];
            let mut out_prop_ptrs = [&mut out_prop as *mut APO_CONNECTION_PROPERTY];
            rt.APOProcess(1, in_prop_ptrs.as_ptr(), 1, out_prop_ptrs.as_mut_ptr());

            assert!((samples[0] - 0.6).abs() < 1e-4);
            assert!((samples[1] + 0.4).abs() < 1e-4);
            assert!(samples[2].abs() > 0.05);
            assert!((samples[4] - 0.6).abs() < 1e-4);
            assert!((samples[5] + 0.4).abs() < 1e-4);

            cfg.UnlockForProcess().unwrap();
            ManuallyDrop::into_inner(conn_desc.pFormat);
        }
    }

    #[test]
    fn com_apo_supports_audiodg_aggregation() {
        unsafe {
            let mut factory_raw = ptr::null_mut();
            assert_eq!(
                DllGetClassObject(&APO_CLSID, &IClassFactory::IID, &mut factory_raw),
                S_OK
            );
            let factory = IClassFactory::from_raw(factory_raw);
            let outer: IUnknown = MockOuterAggregator.into();

            // Exact audiodg.exe call: CreateInstance(punkOuter, IID_IUnknown).
            let inner_unk: IUnknown = factory.CreateInstance(&outer).unwrap();
            let apo: IAudioProcessingObject = inner_unk.cast().unwrap();
            let _rt: IAudioProcessingObjectRT = inner_unk.cast().unwrap();
            let _cfg: IAudioProcessingObjectConfiguration = inner_unk.cast().unwrap();
            let _fx3: IAudioSystemEffects3 = inner_unk.cast().unwrap();

            apo.Initialize(&[]).unwrap();
            assert_eq!(apo.GetLatency().unwrap(), 0);
        }
    }
}
