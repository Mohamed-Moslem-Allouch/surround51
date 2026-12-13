//! Windows system tray icon (ytm-rs crimson palette) and quick context menu.

use std::sync::{Mutex, Once};

use anyhow::Result;
use tray_icon::menu::{CheckMenuItem, Menu, MenuEvent, MenuItem, PredefinedMenuItem};
use tray_icon::{Icon, MouseButton, MouseButtonState, TrayIcon, TrayIconBuilder, TrayIconEvent};

use crate::config::UpmixMode;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TrayCmd {
    ToggleWindow,
    ToggleEnabled,
    SetMode(UpmixMode),
    ToggleStartup,
    OpenSoundSettings,
    Quit,
}

static PENDING: Mutex<Vec<TrayCmd>> = Mutex::new(Vec::new());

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
            let w1 = wake.clone();
            TrayIconEvent::set_event_handler(Some(move |ev: TrayIconEvent| {
                if let TrayIconEvent::Click {
                    button: MouseButton::Left,
                    button_state: MouseButtonState::Up,
                    ..
                } = ev
                {
                    push(TrayCmd::ToggleWindow, &w1);
                }
            }));

            MenuEvent::set_event_handler(Some(move |ev: MenuEvent| match ev.id.as_ref() {
                "toggle_window" => push(TrayCmd::ToggleWindow, &wake),
                "enabled" => push(TrayCmd::ToggleEnabled, &wake),
                "mode_all" => push(TrayCmd::SetMode(UpmixMode::AllChannelStereo), &wake),
                "mode_matrix" => push(TrayCmd::SetMode(UpmixMode::SurroundMatrix), &wake),
                "mode_auto" => push(TrayCmd::SetMode(UpmixMode::Auto), &wake),
                "startup" => push(TrayCmd::ToggleStartup, &wake),
                "sound_settings" => push(TrayCmd::OpenSoundSettings, &wake),
                "quit" => push(TrayCmd::Quit, &wake),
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
        menu.append(&startup_item)?;
        menu.append(&sound_settings)?;
        menu.append(&PredefinedMenuItem::separator())?;
        menu.append(&quit)?;

        let icon = Icon::from_rgba(render_icon_rgba(32, enabled), 32, 32)?;
        let tray = TrayIconBuilder::new()
            .with_icon(icon)
            .with_tooltip(tooltip_text(enabled, mode))
            .with_menu(Box::new(menu))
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
