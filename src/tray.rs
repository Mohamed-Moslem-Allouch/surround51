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

/// Renders a crisp RGBA icon with ytm-rs obsidian background and crimson 5.1 speaker ring.
pub fn render_icon_rgba(size: u32, active: bool) -> Vec<u8> {
    let mut rgba = vec![0u8; (size * size * 4) as usize];
    let s = size as f32;
    let cx = s * 0.5;
    let cy = s * 0.5;
    let r_outer = s * 0.46;

    let (accent_r, accent_g, accent_b) = if active {
        (255.0f32, 48.0, 72.0) // ytm-rs crimson red
    } else {
        (130.0f32, 124.0, 140.0)
    };

    for y in 0..size {
        for x in 0..size {
            let px = x as f32 + 0.5;
            let py = y as f32 + 0.5;
            let dx = px - cx;
            let dy = py - cy;
            let dist = (dx * dx + dy * dy).sqrt();
            let idx = ((y * size + x) * 4) as usize;

            let bg_alpha = (r_outer - dist + 0.8).clamp(0.0, 1.0);
            if bg_alpha <= 0.0 {
                continue;
            }

            let mut r = 16.0f32;
            let mut g = 13.0f32;
            let mut b = 19.0f32;

            let ring_dist = (dist - r_outer * 0.84).abs();
            let ring_w = s * 0.072;
            let ring_a = (ring_w - ring_dist + 0.6).clamp(0.0, 1.0);
            if ring_a > 0.0 {
                r = r * (1.0 - ring_a) + accent_r * ring_a;
                g = g * (1.0 - ring_a) + accent_g * ring_a;
                b = b * (1.0 - ring_a) + accent_b * ring_a;
            }

            let sat_r = r_outer * 0.52;
            let dot_r = s * 0.085;
            let angles: [f32; 5] = [
                -std::f32::consts::FRAC_PI_2,
                -std::f32::consts::FRAC_PI_2 - 0.85,
                -std::f32::consts::FRAC_PI_2 + 0.85,
                -std::f32::consts::FRAC_PI_2 - 0.70,
                -std::f32::consts::FRAC_PI_2 + 0.70,
            ];
            let mut dot_hit = 0.0f32;
            for ang in angles {
                let sx = cx + sat_r * ang.cos();
                let sy = cy + sat_r * ang.sin();
                let dd = ((px - sx).powi(2) + (py - sy).powi(2)).sqrt();
                dot_hit = dot_hit.max((dot_r - dd + 0.6).clamp(0.0, 1.0));
            }
            let lfe_hit = ((s * 0.11) - dist + 0.6).clamp(0.0, 1.0);
            let fg = dot_hit.max(lfe_hit);
            if fg > 0.0 {
                let (dr, dg, db) = if lfe_hit > dot_hit && active {
                    (242.0f32, 240.0, 245.0)
                } else {
                    (accent_r, accent_g, accent_b)
                };
                r = r * (1.0 - fg) + dr * fg;
                g = g * (1.0 - fg) + dg * fg;
                b = b * (1.0 - fg) + db * fg;
            }

            rgba[idx] = r.round() as u8;
            rgba[idx + 1] = g.round() as u8;
            rgba[idx + 2] = b.round() as u8;
            rgba[idx + 3] = (bg_alpha * 255.0).round() as u8;
        }
    }

    rgba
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
