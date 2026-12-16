//! Windows Sleep / Hibernate wake detector using `PowerRegisterSuspendResumeNotification`
//! (`DEVICE_NOTIFY_CALLBACK`) plus wall-clock jump detection as a fallback.

use std::ffi::c_void;
use std::ptr;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant, SystemTime};

use windows::Win32::Foundation::HANDLE;
use windows::Win32::System::Power::{
    DEVICE_NOTIFY_SUBSCRIBE_PARAMETERS, HPOWERNOTIFY, PowerRegisterSuspendResumeNotification,
    PowerUnregisterSuspendResumeNotification,
};
use windows::Win32::UI::WindowsAndMessaging::{
    DEVICE_NOTIFY_CALLBACK, PBT_APMRESUMEAUTOMATIC, PBT_APMRESUMESUSPEND,
};

static WAKE_PENDING: AtomicBool = AtomicBool::new(false);

struct WakeCallbackCtx {
    wake_ui: Box<dyn Fn() + Send + Sync>,
}

unsafe extern "system" fn suspend_resume_cb(
    context: *const c_void,
    event_type: u32,
    _setting: *const c_void,
) -> u32 {
    if event_type == PBT_APMRESUMEAUTOMATIC || event_type == PBT_APMRESUMESUSPEND {
        WAKE_PENDING.store(true, Ordering::SeqCst);
        if !context.is_null() {
            let ctx = unsafe { &*(context as *const WakeCallbackCtx) };
            (ctx.wake_ui)();
        }
    }
    0
}

pub struct PowerWatcher {
    reg_handle: *mut c_void,
    _params: Box<DEVICE_NOTIFY_SUBSCRIBE_PARAMETERS>,
    _ctx: Box<WakeCallbackCtx>,
    last_wall: SystemTime,
    last_mono: Instant,
}

impl PowerWatcher {
    pub fn start(wake_ui: impl Fn() + Send + Sync + 'static) -> Self {
        let mut ctx = Box::new(WakeCallbackCtx {
            wake_ui: Box::new(wake_ui),
        });
        let mut params = Box::new(DEVICE_NOTIFY_SUBSCRIBE_PARAMETERS {
            Callback: Some(suspend_resume_cb),
            Context: (&raw mut *ctx).cast(),
        });
        let mut reg_handle: *mut c_void = ptr::null_mut();
        let err = unsafe {
            PowerRegisterSuspendResumeNotification(
                DEVICE_NOTIFY_CALLBACK,
                HANDLE((&raw mut *params).cast()),
                &mut reg_handle,
            )
        };
        if err.is_err() {
            log::warn!("PowerRegisterSuspendResumeNotification failed: {:?}", err);
            reg_handle = ptr::null_mut();
        }
        Self {
            reg_handle,
            _params: params,
            _ctx: ctx,
            last_wall: SystemTime::now(),
            last_mono: Instant::now(),
        }
    }

    /// Returns `true` once after the system wakes from Sleep or Hibernate.
    pub fn take_wake_event(&mut self) -> bool {
        let mut woke = WAKE_PENDING.swap(false, Ordering::SeqCst);

        // Belt-and-suspenders: also catch hibernate / S4 clock jumps if OS callback was missed.
        let now_wall = SystemTime::now();
        let now_mono = Instant::now();
        let mono_dt = now_mono.duration_since(self.last_mono);
        if let Ok(wall_dt) = now_wall.duration_since(self.last_wall)
            && wall_dt > mono_dt.saturating_add(Duration::from_secs(15))
        {
            woke = true;
        }
        self.last_wall = now_wall;
        self.last_mono = now_mono;
        woke
    }
}

impl Drop for PowerWatcher {
    fn drop(&mut self) {
        if !self.reg_handle.is_null() {
            unsafe {
                let _ = PowerUnregisterSuspendResumeNotification(HPOWERNOTIFY(
                    self.reg_handle as isize,
                ));
            }
            self.reg_handle = ptr::null_mut();
        }
    }
}
