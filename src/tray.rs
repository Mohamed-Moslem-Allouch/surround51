//! Windows system tray icon (ytm-rs crimson palette) and quick context menu.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, Once};
use std::time::{Duration, Instant};

use anyhow::Result;
use tray_icon::menu::{CheckMenuItem, Menu, MenuEvent, MenuItem, PredefinedMenuItem};
use tray_icon::{Icon, MouseButton, MouseButtonState, TrayIcon, TrayIconBuilder, TrayIconEvent};

use crate::config::UpmixMode;

/// Short debounce window to distinguish a single left-click (open quick menu) from a
/// left double-click (open and focus the main window).
const SINGLE_CLICK_DELAY: Duration = Duration::from_millis(230);
/// Ignore the trailing `WM_LBUTTONUP` Windows sends right after `WM_LBUTTONDBLCLK`.
const DBLCLK_UP_SUPPRESS: Duration = Duration::from_millis(400);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TrayCmd {
    ShowWindow,
    ShowMenu,
    ToggleWindow,
    ToggleEnabled,
    SetMode(UpmixMode),
    RefreshHardware,
    ToggleStartup,
    OpenSoundSettings,
    Quit,
}

static PENDING: Mutex<Vec<TrayCmd>> = Mutex::new(Vec::new());
static CLICK_GEN: AtomicU64 = AtomicU64::new(0);
static LAST_DBLCLK: Mutex<Option<Instant>> = Mutex::new(None);

fn push(cmd: TrayCmd, wake: &(dyn Fn() + Send + Sync)) {
    PENDING.lock().unwrap().push(cmd);
    wake();
}

pub fn drain() -> Vec<TrayCmd> {
    std::mem::take(&mut *PENDING.lock().unwrap())
}

const EMBEDDED_ICON_PNG: &[u8] = include_bytes!("../assets/icon.png");

/// Decodes our embedded custom app icon at `size x size` RGBA, dimming/desaturating it when bypassed.
pub fn render_icon_rgba(size: u32, active: bool) -> Vec<u8> {
    if let Ok(img) = image::load_from_memory(EMBEDDED_ICON_PNG) {
        let resized = img
            .resize_exact(size, size, image::imageops::FilterType::Lanczos3)
            .to_rgba8();
        let mut rgba = resized.into_raw();
        if !active {
            for px in rgba.as_chunks_mut::<4>().0 {
                let lum = ((0.299 * px[0] as f32) + (0.587 * px[1] as f32) + (0.114 * px[2] as f32))
                    * 0.72;
                let v = lum.round().clamp(0.0, 255.0) as u8;
                px[0] = v;
                px[1] = v;
                px[2] = v;
            }
        }
        return rgba;
    }
    vec![0u8; (size * size * 4) as usize]
}

pub struct TrayController {
    tray: TrayIcon,
    toggle_window: MenuItem,
    enabled_item: CheckMenuItem,
    mode_all_ch: CheckMenuItem,
    mode_matrix: CheckMenuItem,
    mode_auto: CheckMenuItem,
    startup_item: CheckMenuItem,
    last_active: bool,
}

impl TrayController {
    pub fn new(
        enabled: bool,
        mode: UpmixMode,
        startup: bool,
        wake: impl Fn() + Send + Sync + Clone + 'static,
    ) -> Result<Self> {
        static HANDLERS: Once = Once::new();
        HANDLERS.call_once(|| {
            let wake_shared: Arc<dyn Fn() + Send + Sync> = Arc::new(wake);
            let w_tray = Arc::clone(&wake_shared);
            TrayIconEvent::set_event_handler(Some(move |ev: TrayIconEvent| match ev {
                TrayIconEvent::DoubleClick {
                    button: MouseButton::Left,
                    ..
                } => {
                    CLICK_GEN.fetch_add(1, Ordering::SeqCst);
                    *LAST_DBLCLK.lock().unwrap() = Some(Instant::now());
                    push(TrayCmd::ShowWindow, w_tray.as_ref());
                }
                TrayIconEvent::Click {
                    button: MouseButton::Left,
                    button_state: MouseButtonState::Up,
                    ..
                } => {
                    if let Some(t) = *LAST_DBLCLK.lock().unwrap()
                        && t.elapsed() < DBLCLK_UP_SUPPRESS
                    {
                        return;
                    }
                    let click_seq = CLICK_GEN.fetch_add(1, Ordering::SeqCst) + 1;
                    let w_timer = Arc::clone(&w_tray);
                    std::thread::spawn(move || {
                        std::thread::sleep(SINGLE_CLICK_DELAY);
                        if CLICK_GEN.load(Ordering::SeqCst) == click_seq {
                            push(TrayCmd::ShowMenu, w_timer.as_ref());
                        }
                    });
                }
                _ => {}
            }));

            let w_menu = Arc::clone(&wake_shared);
            MenuEvent::set_event_handler(Some(move |ev: MenuEvent| match ev.id.as_ref() {
                "toggle_window" => push(TrayCmd::ToggleWindow, w_menu.as_ref()),
                "enabled" => push(TrayCmd::ToggleEnabled, w_menu.as_ref()),
                "mode_all" => push(TrayCmd::SetMode(UpmixMode::AllChannelStereo), w_menu.as_ref()),
                "mode_matrix" => push(TrayCmd::SetMode(UpmixMode::SurroundMatrix), w_menu.as_ref()),
                "mode_auto" => push(TrayCmd::SetMode(UpmixMode::Auto), w_menu.as_ref()),
                "refresh_hw" => push(TrayCmd::RefreshHardware, w_menu.as_ref()),
                "startup" => push(TrayCmd::ToggleStartup, w_menu.as_ref()),
                "sound_settings" => push(TrayCmd::OpenSoundSettings, w_menu.as_ref()),
                "quit" => push(TrayCmd::Quit, w_menu.as_ref()),
                _ => {}
            }));
        });

        let toggle_window = MenuItem::with_id("toggle_window", "Show / Hide Surround 5.1", true, None);
        let enabled_item =
            CheckMenuItem::with_id("enabled", "5.1 Surround Active", true, enabled, None);
        let mode_all_ch = CheckMenuItem::with_id(
            "mode_all",
            "All-Channel Stereo",
            true,
            mode == UpmixMode::AllChannelStereo,
            None,
        );
        let mode_matrix = CheckMenuItem::with_id(
            "mode_matrix",
            "Surround Matrix",
            true,
            mode == UpmixMode::SurroundMatrix,
            None,
        );
        let mode_auto = CheckMenuItem::with_id(
            "mode_auto",
            "Auto (True 5.1 / All-Channel)",
            true,
            mode == UpmixMode::Auto,
            None,
        );
        let refresh_hw =
            MenuItem::with_id("refresh_hw", "Refresh 5.1 Hardware", true, None);
        let startup_item =
            CheckMenuItem::with_id("startup", "Start with Windows", true, startup, None);
        let sound_settings = MenuItem::with_id("sound_settings", "Sound Settings", true, None);
        let quit = MenuItem::with_id("quit", "Quit Surround 5.1", true, None);

        let menu = Menu::new();
        menu.append(&toggle_window)?;
        menu.append(&PredefinedMenuItem::separator())?;
        menu.append(&enabled_item)?;
        menu.append(&mode_all_ch)?;
        menu.append(&mode_matrix)?;
        menu.append(&mode_auto)?;
        menu.append(&PredefinedMenuItem::separator())?;
        menu.append(&refresh_hw)?;
        menu.append(&startup_item)?;
        menu.append(&sound_settings)?;
        menu.append(&PredefinedMenuItem::separator())?;
        menu.append(&quit)?;

        let icon = Icon::from_rgba(render_icon_rgba(32, enabled), 32, 32)?;
        let tray = TrayIconBuilder::new()
            .with_icon(icon)
            .with_tooltip(tooltip_text(enabled, mode))
            .with_menu(Box::new(menu))
            .with_menu_on_left_click(false)
            .with_menu_on_right_click(true)
            .build()?;

        Ok(Self {
            tray,
            toggle_window,
            enabled_item,
            mode_all_ch,
            mode_matrix,
            mode_auto,
            startup_item,
            last_active: enabled,
        })
    }

    pub fn show_menu(&self) {
        self.tray.show_menu();
    }

    pub fn sync(&mut self, visible: bool, enabled: bool, mode: UpmixMode, startup: bool) {
        self.toggle_window
            .set_text(if visible { "Hide Window" } else { "Open Surround 5.1" });
        self.enabled_item.set_checked(enabled);
        self.mode_all_ch
            .set_checked(mode == UpmixMode::AllChannelStereo);
        self.mode_matrix
            .set_checked(mode == UpmixMode::SurroundMatrix);
        self.mode_auto.set_checked(mode == UpmixMode::Auto);
        self.startup_item.set_checked(startup);
        let _ = self.tray.set_tooltip(Some(tooltip_text(enabled, mode)));
        if enabled != self.last_active {
            self.last_active = enabled;
            if let Ok(icon) = Icon::from_rgba(render_icon_rgba(32, enabled), 32, 32) {
                let _ = self.tray.set_icon(Some(icon));
            }
        }
    }
}

fn tooltip_text(enabled: bool, mode: UpmixMode) -> String {
    if enabled {
        format!("Surround 5.1 — Active ({})", mode.label())
    } else {
        "Surround 5.1 — Off".into()
    }
}
