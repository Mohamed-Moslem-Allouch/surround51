//! Windows Core Audio `IPolicyConfig` speaker-layout refresh (`5.1 -> 7.1 -> 5.1` or `7.1 -> 5.1 -> 7.1`).
//!
//! Realtek HDAudio codecs (such as ALC1220 / UAD drivers) frequently wake from Windows Sleep
//! or Hibernate with their analog Rear / Center / Subwoofer pins stuck in 2.0 stereo mode
//! even though Windows still reports the endpoint as 5.1. Restarting `Audiosrv` alone keeps
//! the same `0x3F` channel mask so the kernel driver never re-programs the hardware jacks.
//!
//! Bouncing `PKEY_AudioEndpoint_PhysicalSpeakers` + `SetDeviceFormat` through an alternate
//! channel mask (7.1, falling back to 2.0) and immediately back to the exact original 5.1/7.1
//! format sends `KSPROPERTY_AUDIO_CHANNEL_CONFIG` straight to the audio driver — identical
//! to switching `5.1 -> 7.1 -> 5.1` in Realtek Audio Console, with zero UAC prompt.

use std::ffi::c_void;
use std::ptr;
use std::sync::Mutex;
use std::thread;
use std::time::Duration;

static BOUNCE_LOCK: Mutex<()> = Mutex::new(());

use anyhow::{Context, Result, bail};
use windows::Win32::Foundation::PROPERTYKEY;
use windows::Win32::Media::Audio::{WAVEFORMATEX, WAVEFORMATEXTENSIBLE};
use windows::Win32::Media::KernelStreaming::WAVE_FORMAT_EXTENSIBLE;
use windows::Win32::System::Com::{
    CLSCTX_ALL, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx, CoTaskMemFree,
    CoUninitialize,
};
use windows::core::{GUID, HRESULT, IUnknown_Vtbl, PCWSTR};

const CLSID_POLICY_CONFIG_CLIENT: GUID =
    GUID::from_u128(0x870a_f99c_171d_4f9e_af0d_e63d_f40c_2bc9);
const IID_POLICY_CONFIG: GUID = GUID::from_u128(0xf867_9f50_850a_41cf_9c72_430f_2902_90c8);

/// `PKEY_AudioEndpoint_PhysicalSpeakers` (`{1da5d803-d492-4edd-8c23-e0c0ffee7f0e}, 3`).
const PKEY_PHYSICAL_SPEAKERS: PROPERTYKEY = PROPERTYKEY {
    fmtid: GUID::from_u128(0x1da5_d803_d492_4edd_8c23_e0c0_ffee_7f0e),
    pid: 3,
};

const VT_UI4: u16 = 19;
const SPEAKER_MASK_STEREO: u32 = 0x0000_0003;
const SPEAKER_MASK_5POINT1: u32 = 0x0000_003F;
const SPEAKER_MASK_7POINT1: u32 = 0x0000_063F;

#[repr(C)]
#[derive(Clone, Copy)]
struct RawPropVariantU32 {
    vt: u16,
    reserved1: u16,
    reserved2: u16,
    reserved3: u16,
    val: u32,
    _pad: [u32; 3],
}

impl RawPropVariantU32 {
    fn new(val: u32) -> Self {
        Self {
            vt: VT_UI4,
            reserved1: 0,
            reserved2: 0,
            reserved3: 0,
            val,
            _pad: [0; 3],
        }
    }

    fn empty() -> Self {
        Self {
            vt: 0,
            reserved1: 0,
            reserved2: 0,
            reserved3: 0,
            val: 0,
            _pad: [0; 3],
        }
    }
}

#[repr(C)]
struct IPolicyConfigVtbl {
    base: IUnknown_Vtbl,
    get_mix_format: unsafe extern "system" fn(
        this: *mut c_void,
        wsz_device_id: PCWSTR,
        pp_format: *mut *mut WAVEFORMATEX,
    ) -> HRESULT,
    get_device_format: unsafe extern "system" fn(
        this: *mut c_void,
        wsz_device_id: PCWSTR,
        b_default: i32,
        pp_format: *mut *mut WAVEFORMATEX,
    ) -> HRESULT,
    reset_device_format:
        unsafe extern "system" fn(this: *mut c_void, wsz_device_id: PCWSTR) -> HRESULT,
    set_device_format: unsafe extern "system" fn(
        this: *mut c_void,
        wsz_device_id: PCWSTR,
        p_endpoint_format: *const WAVEFORMATEX,
        p_mix_format: *const WAVEFORMATEX,
    ) -> HRESULT,
    get_processing_period: unsafe extern "system" fn(
        this: *mut c_void,
        wsz_device_id: PCWSTR,
        b_default: i32,
        pmft_default_period: *mut i64,
        pmft_minimum_period: *mut i64,
    ) -> HRESULT,
    set_processing_period: unsafe extern "system" fn(
        this: *mut c_void,
        wsz_device_id: PCWSTR,
        pmft_period: *const i64,
    ) -> HRESULT,
    get_share_mode: unsafe extern "system" fn(
        this: *mut c_void,
        wsz_device_id: PCWSTR,
        p_mode: *mut c_void,
    ) -> HRESULT,
    set_share_mode: unsafe extern "system" fn(
        this: *mut c_void,
        wsz_device_id: PCWSTR,
        mode: *const c_void,
    ) -> HRESULT,
    get_property_value: unsafe extern "system" fn(
        this: *mut c_void,
        wsz_device_id: PCWSTR,
        b_fx_store: i32,
        key: *const PROPERTYKEY,
        pv: *mut RawPropVariantU32,
    ) -> HRESULT,
    set_property_value: unsafe extern "system" fn(
        this: *mut c_void,
        wsz_device_id: PCWSTR,
        b_fx_store: i32,
        key: *const PROPERTYKEY,
        pv: *const RawPropVariantU32,
    ) -> HRESULT,
    set_default_endpoint:
        unsafe extern "system" fn(this: *mut c_void, wsz_device_id: PCWSTR, role: u32) -> HRESULT,
    set_endpoint_visibility:
        unsafe extern "system" fn(this: *mut c_void, wsz_device_id: PCWSTR, b_visible: i32) -> HRESULT,
}

struct PolicyConfigClient {
    ptr: *mut c_void,
}

impl PolicyConfigClient {
    fn new() -> Result<Self> {
        unsafe {
            let unk: windows_core::IUnknown =
                CoCreateInstance(&CLSID_POLICY_CONFIG_CLIENT, None, CLSCTX_ALL)
                    .context("Failed to instantiate CPolicyConfigClient")?;
            let mut raw = ptr::null_mut();
            let vtbl = *(windows_core::Interface::as_raw(&unk) as *const *const IUnknown_Vtbl);
            let hr = ((*vtbl).QueryInterface)(
                windows_core::Interface::as_raw(&unk),
                &IID_POLICY_CONFIG,
                &mut raw,
            );
            if hr.is_err() || raw.is_null() {
                bail!("IPolicyConfig interface unavailable (0x{:08X})", hr.0 as u32);
            }
            Ok(Self { ptr: raw })
        }
    }

    #[inline]
    unsafe fn vtbl(&self) -> &IPolicyConfigVtbl {
        unsafe { &**(self.ptr as *const *const IPolicyConfigVtbl) }
    }

    fn get_device_format(&self, id: PCWSTR) -> Result<WAVEFORMATEXTENSIBLE> {
        unsafe {
            let mut raw: *mut WAVEFORMATEX = ptr::null_mut();
            let hr = (self.vtbl().get_device_format)(self.ptr, id, 0, &mut raw);
            if hr.is_err() || raw.is_null() {
                bail!("GetDeviceFormat failed (0x{:08X})", hr.0 as u32);
            }
            let fmt = read_extensible_and_free(raw)?;
            Ok(fmt)
        }
    }

    fn get_mix_format(&self, id: PCWSTR) -> Result<WAVEFORMATEXTENSIBLE> {
        unsafe {
            let mut raw: *mut WAVEFORMATEX = ptr::null_mut();
            let hr = (self.vtbl().get_mix_format)(self.ptr, id, &mut raw);
            if hr.is_err() || raw.is_null() {
                bail!("GetMixFormat failed (0x{:08X})", hr.0 as u32);
            }
            let fmt = read_extensible_and_free(raw)?;
            Ok(fmt)
        }
    }

    fn get_physical_speakers(&self, id: PCWSTR) -> Result<u32> {
        unsafe {
            let mut pv = RawPropVariantU32::empty();
            let hr = (self.vtbl().get_property_value)(
                self.ptr,
                id,
                0,
                &PKEY_PHYSICAL_SPEAKERS,
                &mut pv,
            );
            if hr.is_err() || pv.vt != VT_UI4 {
                bail!("GetPropertyValue(PhysicalSpeakers) failed (0x{:08X})", hr.0 as u32);
            }
            Ok(pv.val)
        }
    }

    fn set_physical_speakers(&self, id: PCWSTR, mask: u32) -> HRESULT {
        let pv = RawPropVariantU32::new(mask);
        unsafe {
            (self.vtbl().set_property_value)(self.ptr, id, 0, &PKEY_PHYSICAL_SPEAKERS, &pv)
        }
    }

    fn set_device_format(
        &self,
        id: PCWSTR,
        ep_fmt: &WAVEFORMATEXTENSIBLE,
        mix_fmt: &WAVEFORMATEXTENSIBLE,
    ) -> HRESULT {
        unsafe {
            (self.vtbl().set_device_format)(
                self.ptr,
                id,
                (ep_fmt as *const WAVEFORMATEXTENSIBLE).cast(),
                (mix_fmt as *const WAVEFORMATEXTENSIBLE).cast(),
            )
        }
    }
}

impl Drop for PolicyConfigClient {
    fn drop(&mut self) {
        if !self.ptr.is_null() {
            unsafe {
                let vtbl = self.vtbl();
                (vtbl.base.Release)(self.ptr);
            }
            self.ptr = ptr::null_mut();
        }
    }
}

unsafe fn read_extensible_and_free(raw: *mut WAVEFORMATEX) -> Result<WAVEFORMATEXTENSIBLE> {
    let base = unsafe { *raw };
    let tag = base.wFormatTag;
    let cb = base.cbSize;
    let result = if tag == WAVE_FORMAT_EXTENSIBLE as u16 && cb >= 22 {
        Ok(unsafe { *(raw as *const WAVEFORMATEXTENSIBLE) })
    } else {
        Err(anyhow::anyhow!(
            "Endpoint format is not WAVEFORMATEXTENSIBLE (tag=0x{tag:X})"
        ))
    };
    unsafe {
        CoTaskMemFree(Some(raw as *const _));
    }
    result
}

/// Returns a copy of `orig` adjusted cleanly to `channels` and `channel_mask`,
/// keeping the exact original sample rate, bit depth, valid bits, and subformat GUID.
pub fn adjust_waveformat_extensible(
    orig: WAVEFORMATEXTENSIBLE,
    channels: u16,
    channel_mask: u32,
) -> WAVEFORMATEXTENSIBLE {
    let mut out = orig;
    let bytes_per_sample = (orig.Format.wBitsPerSample / 8).max(1);
    let block_align = channels.saturating_mul(bytes_per_sample);
    let sample_rate = orig.Format.nSamplesPerSec;
    out.Format.nChannels = channels;
    out.Format.nBlockAlign = block_align;
    out.Format.nAvgBytesPerSec = sample_rate.saturating_mul(u32::from(block_align));
    out.dwChannelMask = channel_mask;
    out
}

/// Converts a bare endpoint GUID (`{d74bfd66-...}`) or full MMDevice ID into a full MMDevice ID.
pub fn normalize_render_endpoint_id(id_or_guid: &str) -> String {
    if id_or_guid.starts_with("{0.0.0.") {
        id_or_guid.to_owned()
    } else {
        format!("{{0.0.0.00000000}}.{id_or_guid}")
    }
}

/// Forces the audio driver (especially Realtek ALC1220 / HDAudio UAD codecs after Sleep or Hibernate)
/// to re-program its physical 5.1/7.1 jack pins by bouncing the speaker configuration through an
/// alternate layout (`5.1 -> 7.1 -> 5.1`, falling back to `5.1 -> 2.0 -> 5.1`, or `7.1 -> 5.1 -> 7.1`)
/// and restoring the exact original format, sample rate, bit depth, and speaker mask.
pub fn reprogram_speaker_layout(endpoint_id_or_guid: &str) -> Result<()> {
    if endpoint_id_or_guid.trim().is_empty() {
        bail!("Empty audio endpoint ID");
    }
    let _guard = BOUNCE_LOCK.lock().unwrap();

    let com_ok = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) }.is_ok();
    let res = reprogram_speaker_layout_inner(endpoint_id_or_guid);
    if com_ok {
        unsafe { CoUninitialize() };
    }
    res
}

fn reprogram_speaker_layout_inner(endpoint_id_or_guid: &str) -> Result<()> {
    let full_id = normalize_render_endpoint_id(endpoint_id_or_guid);
    let wide_id: Vec<u16> = full_id.encode_utf16().chain(Some(0)).collect();
    let pcw_id = PCWSTR(wide_id.as_ptr());

    let pc = PolicyConfigClient::new()?;
    let orig_ep = pc.get_device_format(pcw_id)?;
    let orig_mix = pc.get_mix_format(pcw_id)?;
    let orig_ch = orig_ep.Format.nChannels;
    if orig_ch < 6 {
        // Never touch stereo headphones or 2.0 devices.
        return Ok(());
    }
    let orig_mask = orig_ep.dwChannelMask;
    let orig_phys = pc.get_physical_speakers(pcw_id).unwrap_or(orig_mask);

    // Pick bounce candidates: for 5.1 try 7.1 first (matches Realtek Audio Console bounce),
    // then 2.0 stereo; for 7.1 try 5.1 first, then 2.0 stereo.
    let candidates: [(u16, u32); 2] = if orig_ch >= 8 {
        [(6, SPEAKER_MASK_5POINT1), (2, SPEAKER_MASK_STEREO)]
    } else {
        [(8, SPEAKER_MASK_7POINT1), (2, SPEAKER_MASK_STEREO)]
    };

    let mut bounced = false;
    for (alt_ch, alt_mask) in candidates {
        let alt_ep = adjust_waveformat_extensible(orig_ep, alt_ch, alt_mask);
        let alt_mix = adjust_waveformat_extensible(orig_mix, alt_ch, alt_mask);
        let hr_phys = pc.set_physical_speakers(pcw_id, alt_mask);
        let hr_fmt = pc.set_device_format(pcw_id, &alt_ep, &alt_mix);
        if hr_fmt.is_ok() {
            log::info!(
                "Bounced speaker layout {} ch (0x{:X}) -> {} ch (0x{:X}) (phys_hr=0x{:X})",
                orig_ch,
                orig_mask,
                alt_ch,
                alt_mask,
                hr_phys.0 as u32
            );
            bounced = true;
            // Give Realtek HDAudio codec / RTKVHD64.sys time to actually re-program the hardware jacks.
            thread::sleep(Duration::from_millis(450));
            break;
        }
    }

    // ALWAYS restore the exact original 5.1/7.1 format and physical speaker mask.
    let _ = pc.set_physical_speakers(pcw_id, orig_phys);
    let hr_restore = pc.set_device_format(pcw_id, &orig_ep, &orig_mix);
    if hr_restore.is_err() {
        // Retry once after a short settle delay in case the driver was still switching.
        thread::sleep(Duration::from_millis(300));
        let _ = pc.set_physical_speakers(pcw_id, orig_phys);
        let hr_retry = pc.set_device_format(pcw_id, &orig_ep, &orig_mix);
        if hr_retry.is_err() {
            bail!(
                "Failed to restore original {} ch speaker layout (0x{:08X})",
                orig_ch,
                hr_retry.0 as u32
            );
        }
    }

    if bounced {
        log::info!(
            "Restored original {} ch speaker layout (0x{:X}) cleanly",
            orig_ch,
            orig_mask
        );
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn adjust_waveformat_recomputes_alignment_and_bitrate_for_71_and_51() {
        let mut base = WAVEFORMATEXTENSIBLE::default();
        base.Format.wFormatTag = WAVE_FORMAT_EXTENSIBLE as u16;
        base.Format.nChannels = 6;
        base.Format.nSamplesPerSec = 192_000;
        base.Format.wBitsPerSample = 32;
        base.Format.nBlockAlign = 24;
        base.Format.nAvgBytesPerSec = 192_000 * 24;
        base.Format.cbSize = 22;
        base.dwChannelMask = SPEAKER_MASK_5POINT1;

        let fmt_71 = adjust_waveformat_extensible(base, 8, SPEAKER_MASK_7POINT1);
        let ch71 = { fmt_71.Format.nChannels };
        let ba71 = { fmt_71.Format.nBlockAlign };
        let bps71 = { fmt_71.Format.nAvgBytesPerSec };
        let mask71 = { fmt_71.dwChannelMask };
        assert_eq!(ch71, 8);
        assert_eq!(ba71, 32);
        assert_eq!(bps71, 192_000 * 32);
        assert_eq!(mask71, SPEAKER_MASK_7POINT1);

        let fmt_20 = adjust_waveformat_extensible(base, 2, SPEAKER_MASK_STEREO);
        let ch20 = { fmt_20.Format.nChannels };
        let ba20 = { fmt_20.Format.nBlockAlign };
        let bps20 = { fmt_20.Format.nAvgBytesPerSec };
        let mask20 = { fmt_20.dwChannelMask };
        assert_eq!(ch20, 2);
        assert_eq!(ba20, 8);
        assert_eq!(bps20, 192_000 * 8);
        assert_eq!(mask20, SPEAKER_MASK_STEREO);
    }
}
