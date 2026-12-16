//! ytm-rs-styled dark glass UI for Surround 5.1 / 7.1: warm obsidian canvas (#0C0A0E),
//! crimson accent (#FF3048), Segoe UI typography, hand-painted animated pill switches,
//! slim sliders with double-click reset, dynamic 6- or 8-channel vertical visualizer,
//! multi-device support, and Windows Update resilience.

use std::sync::Arc;
use std::time::{Duration, Instant};

use egui::{
    Align, Align2, Color32, CornerRadius, FontData, FontDefinitions, FontFamily, FontId, Frame,
    Layout, Margin, Rect, Response, Sense, Stroke, StrokeKind, Ui, ViewportCommand, pos2, vec2,
};
use raw_window_handle::{HasWindowHandle, RawWindowHandle};
use surround51_apo::shared::{ApoTelemetry, MappedState, SHARED_STATE_PATH};
use windows::Win32::Foundation::HWND;
use windows::Win32::Graphics::Dwm::{
    DWMWA_BORDER_COLOR, DWMWA_CAPTION_COLOR, DWMWA_USE_IMMERSIVE_DARK_MODE, DwmSetWindowAttribute,
};
use windows::Win32::UI::WindowsAndMessaging::{SW_RESTORE, SetForegroundWindow, ShowWindow};

use crate::apo_install;
use crate::config::{AppConfig, UpmixMode};
use crate::meter::{self, SpeakerMonitor, SurroundChannelPair, SystemAudioState};
use crate::policy_config;
use crate::power::PowerWatcher;
use crate::startup;
use crate::tray::{self, TrayCmd, TrayController};

const BG: Color32 = Color32::from_rgb(12, 10, 14);
const TEXT: Color32 = Color32::from_rgb(242, 240, 245);
const TEXT_DIM: Color32 = Color32::from_rgb(178, 172, 186);
const TEXT_FAINT: Color32 = Color32::from_rgb(130, 124, 140);
const ACCENT: Color32 = Color32::from_rgb(255, 48, 72);
const ACCENT_SOFT: Color32 = Color32::from_rgb(255, 98, 118);
const EMERALD: Color32 = Color32::from_rgb(52, 211, 153);
const AMBER: Color32 = Color32::from_rgb(251, 191, 36);

fn glass(alpha: f32) -> Color32 {
    Color32::from_rgba_unmultiplied(255, 255, 255, (alpha.clamp(0.0, 1.0) * 255.0).round() as u8)
}

fn shade(alpha: f32) -> Color32 {
    Color32::from_rgba_unmultiplied(0, 0, 0, (alpha.clamp(0.0, 1.0) * 255.0).round() as u8)
}

fn with_alpha(c: Color32, alpha: f32) -> Color32 {
    Color32::from_rgba_unmultiplied(
        c.r(),
        c.g(),
        c.b(),
        (c.a() as f32 * alpha.clamp(0.0, 1.0)).round() as u8,
    )
}

fn lerp_color(a: Color32, b: Color32, t: f32) -> Color32 {
    let t = t.clamp(0.0, 1.0);
    let mix = |x: u8, y: u8| (x as f32 + (y as f32 - x as f32) * t).round() as u8;
    Color32::from_rgba_unmultiplied(
        mix(a.r(), b.r()),
        mix(a.g(), b.g()),
        mix(a.b(), b.b()),
        mix(a.a(), b.a()),
    )
}

fn regular(size: f32) -> FontId {
    FontId::new(size, FontFamily::Proportional)
}

fn semibold(size: f32) -> FontId {
    FontId::new(size, FontFamily::Name("semibold".into()))
}

pub struct SurroundApp {
    config: AppConfig,
    shared: Option<MappedState>,
    monitor: SpeakerMonitor,
    power: PowerWatcher,
    tray: Option<TrayController>,
    hwnd: Option<isize>,
    wake_refresh_at: Vec<(Instant, bool)>,
    visible: bool,
    start_hidden_pending: bool,
    quitting: bool,
    action_error: Option<String>,
    startup_error: Option<String>,
    smooth_peaks: [f32; 8],
    peak_hold: [f32; 8],
}

impl SurroundApp {
    pub fn new(
        cc: &eframe::CreationContext<'_>,
        mut config: AppConfig,
        start_minimized: bool,
    ) -> Self {
        install_fonts(&cc.egui_ctx);
        apply_ytm_theme(&cc.egui_ctx);
        let hwnd = style_native_titlebar(cc);

        let mut startup_error = None;
        if config.launch_at_startup {
            if let Err(e) = startup::set_enabled(true) {
                log::warn!("Could not register Windows startup: {e:#}");
                startup_error = Some(e.to_string());
                config.launch_at_startup = false;
            }
        } else {
            config.launch_at_startup = startup::is_enabled();
        }

        let snap = config.to_snapshot();
        let shared = MappedState::open_or_create_writable(SHARED_STATE_PATH, &snap);
        let monitor = SpeakerMonitor::start(!start_minimized, config.selected_endpoint_id.clone());

        let power_wake_ctx = cc.egui_ctx.clone();
        let power = PowerWatcher::start(move || power_wake_ctx.request_repaint());

        let wake_ctx = cc.egui_ctx.clone();
        let tray = match TrayController::new(
            config.enabled,
            config.mode,
            config.launch_at_startup,
            move || wake_ctx.request_repaint(),
        ) {
            Ok(t) => Some(t),
            Err(e) => {
                log::warn!("Tray icon unavailable: {e:#}");
                None
            }
        };

        Self {
            config,
            shared,
            monitor,
            power,
            tray,
            hwnd,
            wake_refresh_at: Vec::new(),
            visible: !start_minimized,
            start_hidden_pending: start_minimized,
            quitting: false,
            action_error: None,
            startup_error,
            smooth_peaks: [0.0; 8],
            peak_hold: [0.0; 8],
        }
    }

    fn push_shared_state(&mut self) {
        let snap = self.config.to_snapshot();
        if self.shared.is_none() {
            self.shared = MappedState::open_or_create_writable(SHARED_STATE_PATH, &snap);
        } else if let Some(ref m) = self.shared {
            m.write(&snap);
        }
    }

    fn persist_and_sync(&mut self) {
        self.config.save();
        self.push_shared_state();
        if let Some(t) = &mut self.tray {
            t.sync(
                self.visible,
                self.config.enabled,
                self.config.mode,
                self.config.launch_at_startup,
            );
        }
    }

    fn set_startup(&mut self, enable: bool) {
        match startup::set_enabled(enable) {
            Ok(()) => {
                self.config.launch_at_startup = enable;
                self.startup_error = None;
                self.persist_and_sync();
            }
            Err(e) => {
                self.startup_error = Some(e.to_string());
            }
        }
    }

    fn show_window(&mut self, ctx: &egui::Context) {
        self.visible = true;
        self.monitor.set_window_visible(true);
        ctx.send_viewport_cmd(ViewportCommand::Visible(true));
        ctx.send_viewport_cmd(ViewportCommand::Minimized(false));
        ctx.send_viewport_cmd(ViewportCommand::Focus);
        if let Some(raw_hwnd) = self.hwnd {
            let hwnd = HWND(raw_hwnd as *mut _);
            unsafe {
                let _ = ShowWindow(hwnd, SW_RESTORE);
                let _ = SetForegroundWindow(hwnd);
            }
        }
        if let Some(t) = &mut self.tray {
            t.sync(
                true,
                self.config.enabled,
                self.config.mode,
                self.config.launch_at_startup,
            );
        }
    }

    fn hide_window(&mut self, ctx: &egui::Context) {
        self.visible = false;
        self.monitor.set_window_visible(false);
        ctx.send_viewport_cmd(ViewportCommand::Visible(false));
        if let Some(t) = &mut self.tray {
            t.sync(
                false,
                self.config.enabled,
                self.config.mode,
                self.config.launch_at_startup,
            );
        }
    }

    fn handle_tray_commands(&mut self, ctx: &egui::Context) {
        for cmd in tray::drain() {
            match cmd {
                TrayCmd::ShowWindow => {
                    self.show_window(ctx);
                }
                TrayCmd::ShowMenu => {
                    if let Some(t) = &self.tray {
                        t.show_menu();
                    }
                }
                TrayCmd::ToggleWindow => {
                    if self.visible {
                        self.hide_window(ctx);
                    } else {
                        self.show_window(ctx);
                    }
                }
                TrayCmd::ToggleEnabled => {
                    self.config.enabled = !self.config.enabled;
                    self.persist_and_sync();
                }
                TrayCmd::SetMode(mode) => {
                    self.config.mode = mode;
                    self.config.enabled = true;
                    self.persist_and_sync();
                }
                TrayCmd::RefreshHardware => {
                    self.trigger_hardware_reprogram(ctx);
                }
                TrayCmd::ToggleStartup => {
                    self.set_startup(!self.config.launch_at_startup);
                }
                TrayCmd::OpenSoundSettings => {
                    startup::open_sound_settings();
                }
                TrayCmd::Quit => {
                    self.quitting = true;
                    ctx.send_viewport_cmd(ViewportCommand::Close);
                }
            }
        }
    }
    fn active_speaker_endpoint_id(&self) -> Option<String> {
        self.monitor
            .state()
            .speaker
            .map(|s| s.id)
            .or_else(|| self.config.selected_endpoint_id.clone())
            .or_else(|| self.config.installed_endpoint_id.clone())
    }

    fn trigger_hardware_reprogram(&mut self, ctx: &egui::Context) {
        let Some(ep_id) = self.active_speaker_endpoint_id() else {
            return;
        };
        let sel = self.config.selected_endpoint_id.clone();
        std::thread::spawn(move || {
            if let Err(e) = policy_config::reprogram_speaker_layout(&ep_id) {
                log::warn!("Manual speaker hardware refresh failed: {e:#}");
            }
            meter::poke_audio_endpoint(sel.as_deref());
        });
        let now = Instant::now();
        self.wake_refresh_at.push((now + Duration::from_secs(2), false));
        ctx.request_repaint_after(Duration::from_secs(2));
    }

    fn handle_power_resume(&mut self, ctx: &egui::Context) {
        let now = Instant::now();
        if self.power.take_wake_event() {
            log::info!("System resumed from sleep/hibernate — resyncing audio engine state");
            let snap = self.config.to_snapshot();
            self.shared = MappedState::open_or_create_writable(SHARED_STATE_PATH, &snap);
            self.monitor.force_refresh();
            self.wake_refresh_at = vec![
                (now + Duration::from_secs(2), false),
                (now + Duration::from_secs(9), true),
                (now + Duration::from_secs(12), false),
            ];
            ctx.request_repaint_after(Duration::from_secs(2));
        }

        if !self.wake_refresh_at.is_empty() {
            let mut ran = false;
            let mut should_reprogram = false;
            self.wake_refresh_at.retain(|&(deadline, reprogram)| {
                if now >= deadline {
                    ran = true;
                    should_reprogram |= reprogram;
                    false
                } else {
                    true
                }
            });
            if ran {
                let snap = self.config.to_snapshot();
                self.shared = MappedState::open_or_create_writable(SHARED_STATE_PATH, &snap);
                self.monitor.force_refresh();
                if should_reprogram {
                    let ep_id = self.active_speaker_endpoint_id();
                    let sel = self.config.selected_endpoint_id.clone();
                    std::thread::spawn(move || {
                        // Fallback bounce if the SYSTEM wake task didn't already run recently
                        // (e.g., Modern Standby wake or before Update Engine was clicked).
                        if !apo_install::wake_recovery_ran_recently()
                            && let Some(id) = ep_id
                            && let Err(e) = policy_config::reprogram_speaker_layout(&id)
                        {
                            log::warn!("User-session wake speaker bounce failed: {e:#}");
                        }
                        meter::poke_audio_endpoint(sel.as_deref());
                    });
                }
            }
            if let Some(&(next_deadline, _)) = self.wake_refresh_at.first() {
                let wait = next_deadline.saturating_duration_since(now);
                ctx.request_repaint_after(wait.max(Duration::from_millis(100)));
            }
        }
    }
}

impl eframe::App for SurroundApp {
    fn clear_color(&self, _visuals: &egui::Visuals) -> [f32; 4] {
        BG.to_normalized_gamma_f32()
    }

    fn logic(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        if self.shared.is_none() {
            self.push_shared_state();
        }

        self.handle_power_resume(ctx);

        // Surface any error written by the elevated installer helper.
        if let Some(err) = apo_install::take_last_install_error() {
            self.action_error = Some(err);
        }

        // Remember when the APO is confirmed installed so we can detect future Windows Update resets.
        let state = self.monitor.state();
        if let Some(sp) = &state.speaker
            && sp.driver_installed
            && self.config.installed_endpoint_id.as_deref() != Some(sp.id.as_str())
        {
            self.config.installed_endpoint_id = Some(sp.id.clone());
            self.config.save();
        }

        if self.start_hidden_pending {
            self.start_hidden_pending = false;
            self.hide_window(ctx);
        }

        self.handle_tray_commands(ctx);

        if ctx.input(|i| i.viewport().close_requested())
            && !self.quitting
            && self.config.close_to_tray
            && self.tray.is_some()
        {
            ctx.send_viewport_cmd(ViewportCommand::CancelClose);
            self.hide_window(ctx);
        }

        if self.visible {
            ctx.request_repaint_after(Duration::from_millis(33));
        }
    }

    fn ui(&mut self, ui: &mut Ui, _frame: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        let state = self.monitor.state();
        let raw_peaks = self.monitor.peaks();
        let telem = self
            .shared
            .as_ref()
            .map(MappedState::telemetry)
            .unwrap_or_default();

        for ((smooth, hold), &target) in self
            .smooth_peaks
            .iter_mut()
            .zip(&mut self.peak_hold)
            .zip(&raw_peaks)
        {
            if target >= *smooth {
                *smooth = target;
            } else {
                *smooth = (*smooth * 0.82).max(target);
                if *smooth < 1e-4 {
                    *smooth = 0.0;
                }
            }
            if target >= *hold {
                *hold = target;
            } else {
                *hold = (*hold - 0.010).max(*smooth);
            }
        }

        egui::CentralPanel::default()
            .frame(Frame::new().fill(BG).inner_margin(Margin::symmetric(24, 20)))
            .show(ui, |ui| {
                paint_ambient_glow(ui, self.config.enabled);

                egui::ScrollArea::vertical()
                    .auto_shrink([false, false])
                    .show(ui, |ui| {
                        self.draw_header(ui, &state, telem);
                        ui.add_space(12.0);

                        if self.draw_multi_device_picker(ui, &state) {
                            ui.add_space(12.0);
                        }

                        if self.draw_driver_banner(ui, &state) {
                            ui.add_space(14.0);
                        }

                        self.draw_visualizer(ui, &state, telem);
                        ui.add_space(16.0);

                        self.draw_mode_section(ui);
                        divider(ui);

                        self.draw_balance_section(ui, telem);
                        divider(ui);

                        self.draw_system_section(ui);
                        ui.add_space(16.0);

                        self.draw_footer(ui, &ctx, &state);
                    });
            });
    }
}

impl SurroundApp {
    fn draw_header(&mut self, ui: &mut Ui, state: &SystemAudioState, telem: ApoTelemetry) {
        let speaker_name = state
            .speaker
            .as_ref()
            .map(|s| s.friendly_name.as_str())
            .unwrap_or("Speakers (Realtek(R) Audio)");

        let layout = state
            .speaker
            .as_ref()
            .map_or("5.1", |s| s.layout_label());
        let installed = state.speaker.as_ref().is_some_and(|s| s.driver_installed);
        let is_default = state.speaker.as_ref().is_some_and(|s| s.is_windows_default);
        let windows_reset = state.speaker.as_ref().is_some_and(|s| {
            !s.driver_installed
                && self.config.installed_endpoint_id.as_deref() == Some(s.id.as_str())
        });

        ui.horizontal(|ui| {
            ui.vertical(|ui| {
                ui.horizontal(|ui| {
                    ui.label(
                        egui::RichText::new(format!("Surround {layout}"))
                            .font(semibold(22.0))
                            .color(TEXT),
                    );
                    ui.add_space(6.0);
                    let (tag, col) = if windows_reset {
                        ("Re-attach needed", AMBER)
                    } else if !installed {
                        ("Ready to enable", AMBER)
                    } else if !self.config.enabled {
                        ("Off", TEXT_FAINT)
                    } else if is_default
                        && self.config.mode == UpmixMode::Auto
                        && telem.true_51_active
                    {
                        (if layout == "7.1" { "True 7.1" } else { "True 5.1" }, EMERALD)
                    } else if is_default {
                        ("Active", EMERALD)
                    } else {
                        ("Standby", TEXT_DIM)
                    };
                    status_pill(ui, tag, col);
                });
                ui.add_space(2.0);
                let detail = if let Some(sp) = &state.speaker {
                    let rate_khz = sp.sample_rate as f32 / 1000.0;
                    if sp.is_windows_default {
                        format!("{speaker_name}  ·  {} ch  ·  {rate_khz:.0} kHz", sp.channels)
                    } else if let Some(def_name) = &state.default_device_name {
                        if state.default_device_channels < 6 {
                            format!("Standby — {def_name} (2.0 stereo bypassed)")
                        } else {
                            format!("Standby — Windows is using {def_name}")
                        }
                    } else {
                        format!("Direct on {speaker_name}")
                    }
                } else {
                    "Looking for 5.1 / 7.1 speakers...".into()
                };
                ui.label(egui::RichText::new(detail).font(regular(12.5)).color(TEXT_DIM));
            });

            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                let mut on = self.config.enabled;
                if ytm_toggle(ui, &mut on, "Enable surround").changed() {
                    self.config.enabled = on;
                    self.persist_and_sync();
                }
            });
        });
    }

    /// Cleanly shows endpoint pills only when more than one 5.1/7.1 device is connected.
    fn draw_multi_device_picker(&mut self, ui: &mut Ui, state: &SystemAudioState) -> bool {
        if state.surround_devices.len() <= 1 {
            return false;
        }
        let active_id = state.speaker.as_ref().map(|s| s.id.as_str());
        ui.horizontal_wrapped(|ui| {
            for dev in &state.surround_devices {
                let selected = active_id == Some(dev.id.as_str());
                let label = format!("{} ({})", dev.friendly_name, dev.layout_label());
                if ytm_chip(ui, &label, selected).clicked() {
                    self.config.selected_endpoint_id = Some(dev.id.clone());
                    self.monitor.set_selected_endpoint(Some(dev.id.clone()));
                    self.config.save();
                }
            }
        });
        true
    }

    fn draw_driver_banner(&mut self, ui: &mut Ui, state: &SystemAudioState) -> bool {
        if let Some(err) = &self.action_error {
            glass_banner(ui, ACCENT, |ui| {
                ui.label(
                    egui::RichText::new("Audio engine setup notice")
                        .font(semibold(13.5))
                        .color(TEXT),
                );
                ui.add_space(2.0);
                ui.label(egui::RichText::new(err).font(regular(12.0)).color(TEXT_DIM));
            });
            return true;
        }

        let Some(sp) = &state.speaker else {
            return false;
        };

        if !sp.driver_installed {
            let speaker_name = sp.friendly_name.clone();
            let endpoint_id = sp.id.clone();
            let layout = sp.layout_label();
            let was_reset =
                self.config.installed_endpoint_id.as_deref() == Some(sp.id.as_str());

            let (tint, title, body, btn_label) = if was_reset {
                (
                    AMBER,
                    format!("Windows Update reset audio settings on {speaker_name}"),
                    "Your Windows audio driver properties were reset (common after feature updates). Re-attach Surround 5.1 with one click — no reboot needed.".to_owned(),
                    format!("Re-attach {layout} Engine"),
                )
            } else {
                (
                    ACCENT,
                    format!("Enable direct {layout} engine on {speaker_name}"),
                    "Installs Surround 5.1's built-in Windows audio engine directly on your speakers (no external software, no virtual cables, no reboot).".to_owned(),
                    format!("Enable Direct {layout} Engine"),
                )
            };

            glass_banner(ui, tint, |ui| {
                ui.label(egui::RichText::new(title).font(semibold(13.5)).color(TEXT));
                ui.add_space(3.0);
                ui.label(egui::RichText::new(body).font(regular(12.0)).color(TEXT_DIM));
                ui.add_space(10.0);
                if ytm_button(ui, &btn_label, true).clicked() {
                    self.config.save();
                    match apo_install::launch_elevated("--install-apo", &endpoint_id) {
                        Ok(()) => self.action_error = None,
                        Err(e) => self.action_error = Some(e.to_string()),
                    }
                }
            });
            return true;
        }

        if sp.driver_update_available {
            let endpoint_id = sp.id.clone();
            glass_banner(ui, AMBER, |ui| {
                ui.label(
                    egui::RichText::new("Audio engine update ready")
                        .font(semibold(13.5))
                        .color(TEXT),
                );
                ui.add_space(3.0);
                ui.label(
                    egui::RichText::new(
                        "A newer surround51_apo.dll is available. Click Update Engine to activate the latest DSP and automatic sleep/hibernate wake recovery.",
                    )
                    .font(regular(12.0))
                    .color(TEXT_DIM),
                );
                ui.add_space(10.0);
                if ytm_button(ui, "Update Engine Now", true).clicked() {
                    self.config.save();
                    match apo_install::launch_elevated("--install-apo", &endpoint_id) {
                        Ok(()) => self.action_error = None,
                        Err(e) => self.action_error = Some(e.to_string()),
                    }
                }
            });
            return true;
        }

        false
    }

    fn draw_visualizer(&self, ui: &mut Ui, state: &SystemAudioState, telem: ApoTelemetry) {
        let is_71 = state.speaker.as_ref().is_some_and(|s| s.channels >= 8);
        let pair = state
            .speaker
            .as_ref()
            .map(|s| s.surround_pair)
            .unwrap_or(SurroundChannelPair::Rear);
        let (sl, sr) = pair.names();

        let (count, labels, sub_labels): (usize, [&str; 8], [&str; 8]) = if is_71 {
            (
                8,
                ["FL", "FR", "C", "LFE", "BL", "BR", "SL", "SR"],
                ["Front L", "Front R", "Center", "Sub", "Back L", "Back R", "Side L", "Side R"],
            )
        } else {
            (
                6,
                ["FL", "FR", "C", "LFE", sl, sr, "", ""],
                ["Front L", "Front R", "Center", "Sub", "Rear L", "Rear R", "", ""],
            )
        };

        Frame::new()
            .fill(glass(0.04))
            .stroke(Stroke::new(1.0, glass(0.07)))
            .corner_radius(CornerRadius::same(14))
            .inner_margin(Margin::symmetric(16, 14))
            .show(ui, |ui| {
                ui.set_min_width(ui.available_width());
                ui.horizontal(|ui| {
                    ui.label(
                        egui::RichText::new(if is_71 {
                            "Live 7.1 output"
                        } else {
                            "Live 5.1 output"
                        })
                        .font(semibold(13.0))
                        .color(TEXT),
                    );
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        let mode_hint = if !self.config.enabled {
                            "Bypassed".to_owned()
                        } else if self.config.mode == UpmixMode::Auto && telem.true_51_active {
                            format!("Native discrete {} passthrough", if is_71 { "7.1" } else { "5.1" })
                        } else if telem.process_calls > 0 {
                            format!("{} · DSP live ({} ch)", self.config.mode.label(), telem.locked_channels)
                        } else {
                            self.config.mode.label().to_owned()
                        };
                        ui.label(
                            egui::RichText::new(mode_hint)
                                .font(regular(12.0))
                                .color(TEXT_FAINT),
                        );
                    });
                });
                ui.add_space(12.0);

                let avail_w = ui.available_width();
                let bar_h = 84.0;
                let total_h = bar_h + 34.0;
                let (rect, _) = ui.allocate_exact_size(vec2(avail_w, total_h), Sense::hover());
                let painter = ui.painter();

                let gap = if is_71 { 8.0 } else { 12.0 };
                let col_w = ((avail_w - gap * (count as f32 - 1.0)) / count as f32).max(24.0);
                let pill_w = (col_w * 0.42).clamp(10.0, 22.0);

                for i in 0..count {
                    let cx = rect.left() + i as f32 * (col_w + gap) + col_w * 0.5;
                    let track = Rect::from_min_size(
                        pos2(cx - pill_w * 0.5, rect.top()),
                        vec2(pill_w, bar_h),
                    );
                    let r = pill_w * 0.5;
                    painter.rect_filled(track, r, glass(0.07));

                    let norm = peak_to_meter(self.smooth_peaks[i]);
                    if norm > 0.01 {
                        let fill_h = (bar_h * norm).max(pill_w * 0.7).min(bar_h);
                        let fill = Rect::from_min_max(
                            pos2(track.left(), track.bottom() - fill_h),
                            track.max,
                        );
                        let active_col = if !self.config.enabled && i >= 2 {
                            glass(0.22)
                        } else if self.smooth_peaks[i] > 0.92 {
                            AMBER
                        } else if self.config.mode == UpmixMode::Auto && telem.true_51_active {
                            EMERALD
                        } else if i == 3 {
                            ACCENT_SOFT
                        } else {
                            ACCENT
                        };
                        painter.rect_filled(fill, r, active_col);
                    }

                    let hold = peak_to_meter(self.peak_hold[i]);
                    if hold > 0.03 {
                        let hy = track.bottom() - bar_h * hold;
                        painter.line_segment(
                            [pos2(track.left() + 2.0, hy), pos2(track.right() - 2.0, hy)],
                            Stroke::new(2.0, with_alpha(TEXT, 0.85)),
                        );
                    }

                    painter.text(
                        pos2(cx, track.bottom() + 13.0),
                        Align2::CENTER_CENTER,
                        labels[i],
                        semibold(12.0),
                        if self.config.enabled || i < 2 {
                            TEXT
                        } else {
                            TEXT_FAINT
                        },
                    );
                    painter.text(
                        pos2(cx, track.bottom() + 27.0),
                        Align2::CENTER_CENTER,
                        sub_labels[i],
                        regular(10.0),
                        TEXT_FAINT,
                    );
                }
            });
    }

    fn draw_mode_section(&mut self, ui: &mut Ui) {
        let mut changed = false;
        ui.add_space(6.0);
        ui.label(egui::RichText::new("Upmix mode").font(semibold(14.0)).color(TEXT));
        ui.add_space(6.0);
        ui.horizontal_wrapped(|ui| {
            if ytm_chip(
                ui,
                "All-Channel Stereo",
                self.config.mode == UpmixMode::AllChannelStereo,
            )
            .clicked()
            {
                self.config.mode = UpmixMode::AllChannelStereo;
                changed = true;
            }
            if ytm_chip(
                ui,
                "Surround Matrix",
                self.config.mode == UpmixMode::SurroundMatrix,
            )
            .clicked()
            {
                self.config.mode = UpmixMode::SurroundMatrix;
                changed = true;
            }
            if ytm_chip(ui, "Auto 5.1 / 7.1", self.config.mode == UpmixMode::Auto).clicked() {
                self.config.mode = UpmixMode::Auto;
                changed = true;
            }
        });
        ui.add_space(6.0);
        ui.label(
            egui::RichText::new(self.config.mode.description())
                .font(regular(12.0))
                .color(TEXT_DIM),
        );

        if self.config.mode == UpmixMode::SurroundMatrix {
            ui.add_space(4.0);
            ui.add_enabled_ui(self.config.enabled, |ui| {
                setting_row(
                    ui,
                    "Center width",
                    Some("Higher keeps the front stereo soundstage wide; lower focuses vocals in Center"),
                    225.0,
                    |ui| {
                        changed |= ytm_slider(
                            ui,
                            &mut self.config.center_width,
                            (0.0, 1.0, 0.05),
                            0.50,
                            |v| format!("{:.0}%", v * 100.0),
                            "Center width",
                        );
                    },
                );
            });
        } else {
            ui.add_space(8.0);
        }

        if changed {
            self.persist_and_sync();
        }
    }

    fn draw_balance_section(&mut self, ui: &mut Ui, telem: ApoTelemetry) {
        let mut changed = false;
        let auto_passthrough =
            self.config.enabled && self.config.mode == UpmixMode::Auto && telem.true_51_active;

        ui.add_space(10.0);
        ui.horizontal(|ui| {
            ui.label(
                egui::RichText::new("SPEAKER BALANCE & BASS MANAGEMENT")
                    .font(semibold(11.0))
                    .color(TEXT_FAINT),
            );
            let def = AppConfig::default();
            let modified = (self.config.surround_gain - def.surround_gain).abs() > 0.005
                || (self.config.center_gain - def.center_gain).abs() > 0.005
                || (self.config.lfe_gain - def.lfe_gain).abs() > 0.005
                || (self.config.lfe_crossover_hz - def.lfe_crossover_hz).abs() > 0.5
                || (self.config.center_width - def.center_width).abs() > 0.005
                || self.config.bass_management != def.bass_management;
            if modified {
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    let resp = ui
                        .add(
                            egui::Label::new(
                                egui::RichText::new("Reset")
                                    .font(semibold(12.0))
                                    .color(ACCENT_SOFT),
                            )
                            .sense(Sense::click()),
                        )
                        .on_hover_cursor(egui::CursorIcon::PointingHand);
                    if resp.clicked() {
                        self.config.reset_tuning();
                        changed = true;
                    }
                });
            }
        });
        if auto_passthrough {
            ui.add_space(4.0);
            ui.label(
                egui::RichText::new(
                    "Discrete 5.1/7.1 source detected — playing natively untouched (upmix sliders bypassed).",
                )
                .font(regular(11.5))
                .color(EMERALD),
            );
        }
        ui.add_space(2.0);

        let enabled = self.config.enabled && !auto_passthrough;
        ui.add_enabled_ui(enabled, |ui| {
            setting_row(
                ui,
                "Surround speakers",
                Some("Rear & side surround level"),
                225.0,
                |ui| {
                    changed |= ytm_slider(
                        ui,
                        &mut self.config.surround_gain,
                        (0.0, 1.5, 0.05),
                        1.0,
                        |v| format!("{:.0}%", v * 100.0),
                        "Surround level",
                    );
                },
            );
            setting_row(
                ui,
                "Center channel",
                Some("Vocals and dialog balance"),
                225.0,
                |ui| {
                    changed |= ytm_slider(
                        ui,
                        &mut self.config.center_gain,
                        (0.0, 1.5, 0.05),
                        0.70,
                        |v| format!("{:.0}%", v * 100.0),
                        "Center level",
                    );
                },
            );
            setting_row(
                ui,
                "Subwoofer (LFE)",
                Some("Dedicated low-frequency bass level"),
                225.0,
                |ui| {
                    changed |= ytm_slider(
                        ui,
                        &mut self.config.lfe_gain,
                        (0.0, 1.5, 0.05),
                        1.0,
                        |v| format!("{:.0}%", v * 100.0),
                        "Subwoofer level",
                    );
                },
            );
            setting_row(
                ui,
                "Bass crossover",
                Some("Low-pass cutoff sent to the subwoofer"),
                225.0,
                |ui| {
                    changed |= ytm_slider(
                        ui,
                        &mut self.config.lfe_crossover_hz,
                        (40.0, 200.0, 5.0),
                        90.0,
                        |v| format!("{v:.0} Hz"),
                        "Subwoofer crossover",
                    );
                },
            );
            let mut bm = self.config.bass_management;
            setting_row(
                ui,
                "Satellite bass management",
                Some("High-pass front, center, and surround speakers at the crossover to protect small speakers"),
                70.0,
                |ui| {
                    if ytm_toggle(ui, &mut bm, "Satellite bass management").changed() {
                        self.config.bass_management = bm;
                        changed = true;
                    }
                },
            );
        });

        if changed {
            self.persist_and_sync();
        }
    }

    fn draw_system_section(&mut self, ui: &mut Ui) {
        ui.add_space(10.0);
        ui.label(
            egui::RichText::new("STARTUP & TRAY")
                .font(semibold(11.0))
                .color(TEXT_FAINT),
        );
        ui.add_space(2.0);

        let mut startup_on = self.config.launch_at_startup;
        setting_row(
            ui,
            "Start with Windows",
            Some("Launches silently in the system tray when you sign in"),
            70.0,
            |ui| {
                if ytm_toggle(ui, &mut startup_on, "Start with Windows").changed() {
                    self.set_startup(startup_on);
                }
            },
        );
        if let Some(err) = &self.startup_error {
            ui.label(egui::RichText::new(err).font(regular(11.5)).color(ACCENT));
        }

        let mut close_tray = self.config.close_to_tray;
        setting_row(
            ui,
            "Close to system tray",
            Some("Keep Surround 5.1 available in the notification area"),
            70.0,
            |ui| {
                if ytm_toggle(ui, &mut close_tray, "Close to system tray").changed() {
                    self.config.close_to_tray = close_tray;
                    self.persist_and_sync();
                }
            },
        );
    }

    fn draw_footer(&mut self, ui: &mut Ui, ctx: &egui::Context, state: &SystemAudioState) {
        ui.horizontal(|ui| {
            if let Some(sp) = state.speaker.as_ref().filter(|s| s.driver_installed) {
                if ytm_button(ui, "Update Engine", false).clicked() {
                    self.config.save();
                    match apo_install::launch_elevated("--install-apo", &sp.id) {
                        Ok(()) => self.action_error = None,
                        Err(e) => self.action_error = Some(e.to_string()),
                    }
                }
                if ytm_button(ui, "Uninstall Engine", false).clicked() {
                    // Explicit user uninstall: clear saved endpoint so we don't flag it as a Windows Update reset.
                    self.config.installed_endpoint_id = None;
                    self.config.save();
                    match apo_install::launch_elevated("--uninstall-apo", &sp.id) {
                        Ok(()) => self.action_error = None,
                        Err(e) => self.action_error = Some(e.to_string()),
                    }
                }
            }
            if ytm_button(ui, "Sound Settings", false).clicked() {
                startup::open_sound_settings();
            }

            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if ytm_button(ui, "Quit", false).clicked() {
                    self.quitting = true;
                    ctx.send_viewport_cmd(ViewportCommand::Close);
                }
                if self.tray.is_some() && ytm_button(ui, "Hide", false).clicked() {
                    self.hide_window(ctx);
                }
            });
        });
    }
}

fn paint_ambient_glow(ui: &Ui, enabled: bool) {
    let rect = ui.max_rect();
    let painter = ui.painter();
    let center = pos2(rect.left() + rect.width() * 0.25, rect.top() - 20.0);
    let base = if enabled {
        ACCENT
    } else {
        Color32::from_rgb(130, 110, 150)
    };
    let steps = 8;
    for i in 0..steps {
        let frac = 1.0 - (i as f32 / steps as f32);
        let radius = rect.width() * (0.28 + 0.52 * frac);
        let alpha = (if enabled { 0.018 } else { 0.008 }) * (1.0 - frac * 0.7);
        painter.circle_filled(center, radius, with_alpha(base, alpha));
    }
}

fn setting_row(
    ui: &mut Ui,
    title: &str,
    desc: Option<&str>,
    control_w: f32,
    control: impl FnOnce(&mut Ui),
) {
    let w = ui.available_width();
    let text_w = (w - control_w - 18.0).max(160.0);
    let title_g = ui.fonts_mut(|f| {
        f.layout_job(egui::text::LayoutJob::simple(
            title.to_owned(),
            semibold(14.0),
            TEXT,
            text_w,
        ))
    });
    let desc_g = desc.map(|d| {
        ui.fonts_mut(|f| {
            f.layout_job(egui::text::LayoutJob::simple(
                d.to_owned(),
                regular(12.0),
                TEXT_DIM,
                text_w,
            ))
        })
    });

    let text_h = title_g.size().y + desc_g.as_ref().map_or(0.0, |g| g.size().y + 3.0);
    let h = (text_h + 22.0).max(52.0);
    let (rect, _) = ui.allocate_exact_size(vec2(w, h), Sense::hover());

    let fade = if ui.is_enabled() { 1.0 } else { 0.45 };
    let top = rect.center().y - text_h * 0.5;
    ui.painter()
        .galley(pos2(rect.left(), top), title_g.clone(), with_alpha(TEXT, fade));
    if let Some(g) = desc_g {
        ui.painter().galley(
            pos2(rect.left(), top + title_g.size().y + 3.0),
            g,
            with_alpha(TEXT_DIM, fade),
        );
    }

    let ctl = Rect::from_min_max(pos2(rect.left() + text_w + 18.0, rect.top()), rect.max);
    let mut cui = ui.new_child(
        egui::UiBuilder::new()
            .max_rect(ctl)
            .layout(Layout::right_to_left(Align::Center)),
    );
    control(&mut cui);
}

fn divider(ui: &mut Ui) {
    let (rect, _) = ui.allocate_exact_size(vec2(ui.available_width(), 1.0), Sense::hover());
    ui.painter().rect_filled(rect, 0.0, glass(0.07));
}

fn glass_banner(ui: &mut Ui, tint: Color32, add_contents: impl FnOnce(&mut Ui)) {
    Frame::new()
        .fill(with_alpha(tint, 0.10))
        .stroke(Stroke::new(1.0, with_alpha(tint, 0.30)))
        .corner_radius(CornerRadius::same(12))
        .inner_margin(Margin::symmetric(14, 12))
        .show(ui, |ui| {
            ui.set_min_width(ui.available_width());
            add_contents(ui);
        });
}

fn status_pill(ui: &mut Ui, text: &str, color: Color32) {
    Frame::new()
        .fill(with_alpha(color, 0.14))
        .stroke(Stroke::new(1.0, with_alpha(color, 0.45)))
        .corner_radius(CornerRadius::same(10))
        .inner_margin(Margin::symmetric(8, 2))
        .show(ui, |ui| {
            ui.label(egui::RichText::new(text).font(semibold(11.0)).color(color));
        });
}

fn ytm_toggle(ui: &mut Ui, on: &mut bool, name: &str) -> Response {
    let (tw, th) = (44.0f32, 26.0f32);
    let (rect, mut resp) = ui.allocate_exact_size(vec2(tw, th), Sense::click());
    if resp.clicked() {
        *on = !*on;
        resp.mark_changed();
    }
    let val = *on;
    resp.widget_info(|| egui::WidgetInfo::selected(egui::Role::CheckBox, ui.is_enabled(), val, name));
    let resp = resp.on_hover_cursor(egui::CursorIcon::PointingHand);

    let t = ui.ctx().animate_bool_with_time(resp.id.with("t"), val, 0.16);
    let h = ui
        .ctx()
        .animate_bool_with_time(resp.id.with("h"), resp.hovered(), 0.12);
    let fade = if ui.is_enabled() { 1.0 } else { 0.4 };

    let track_off = glass(0.16 + 0.06 * h);
    let track_col = with_alpha(lerp_color(track_off, ACCENT, t), fade);
    ui.painter().rect_filled(rect, th * 0.5, track_col);

    let knob_r = 10.0;
    let kx = egui::lerp((rect.left() + th * 0.5)..=(rect.right() - th * 0.5), t);
    let knob = pos2(kx, rect.center().y);
    ui.painter()
        .circle_filled(knob + vec2(0.0, 1.0), knob_r, shade(0.28 * fade));
    ui.painter()
        .circle_filled(knob, knob_r, with_alpha(Color32::WHITE, fade));
    resp
}

fn ytm_slider(
    ui: &mut Ui,
    v: &mut f32,
    (lo, hi, step): (f32, f32, f32),
    home: f32,
    fmt: impl Fn(f32) -> String,
    name: &str,
) -> bool {
    let val_g = ui.fonts_mut(|f| f.layout_no_wrap(fmt(*v), semibold(12.5), TEXT));
    let (val_rect, _) = ui.allocate_exact_size(vec2(48.0, 26.0), Sense::hover());
    let fade = if ui.is_enabled() { 1.0 } else { 0.45 };
    ui.painter().galley(
        pos2(
            val_rect.right() - val_g.size().x,
            val_rect.center().y - val_g.size().y * 0.5,
        ),
        val_g,
        with_alpha(TEXT, fade),
    );
    ui.add_space(6.0);

    let track_w = (ui.available_width()).clamp(90.0, 165.0);
    let (rect, mut resp) = ui.allocate_exact_size(vec2(track_w, 26.0), Sense::click_and_drag());
    let track = Rect::from_center_size(rect.center(), vec2(rect.width() - 16.0, 4.0));
    let old = *v;
    if resp.double_clicked() {
        *v = home;
    } else if let Some(p) = resp.interact_pointer_pos()
        && (resp.dragged() || resp.clicked())
    {
        let frac = ((p.x - track.left()) / track.width()).clamp(0.0, 1.0);
        *v = (((lo + frac * (hi - lo)) / step).round() * step).clamp(lo, hi);
    }
    let changed = (*v - old).abs() > 1e-5;
    if changed {
        resp.mark_changed();
    }
    resp.widget_info(|| egui::WidgetInfo::slider(ui.is_enabled(), *v as f64, name));
    let resp = resp.on_hover_cursor(egui::CursorIcon::PointingHand);

    let h = ui
        .ctx()
        .animate_bool_with_time(resp.id.with("h"), resp.hovered() || resp.dragged(), 0.12);
    let frac = ((*v - lo) / (hi - lo)).clamp(0.0, 1.0);
    let kx = egui::lerp(track.left()..=track.right(), frac);
    let knob = pos2(kx, track.center().y);

    ui.painter().rect_filled(track, 2.0, glass(0.15 * fade));
    let active_rect = Rect::from_min_max(track.min, pos2(kx, track.max.y));
    ui.painter()
        .rect_filled(active_rect, 2.0, with_alpha(ACCENT, fade));
    ui.painter()
        .circle_filled(knob + vec2(0.0, 1.0), 7.0 + h * 1.2, shade(0.30 * fade));
    ui.painter()
        .circle_filled(knob, 7.0 + h * 1.2, with_alpha(Color32::WHITE, fade));
    changed
}

fn ytm_chip(ui: &mut Ui, label: &str, selected: bool) -> Response {
    let font = semibold(12.5);
    let text_col = if selected {
        Color32::from_gray(15)
    } else {
        TEXT
    };
    let g = ui.fonts_mut(|f| f.layout_no_wrap(label.to_owned(), font, text_col));
    let size = vec2(g.size().x + 24.0, 30.0);
    let (rect, resp) = ui.allocate_exact_size(size, Sense::click());
    let resp = resp.on_hover_cursor(egui::CursorIcon::PointingHand);
    let h = ui
        .ctx()
        .animate_bool_with_time(resp.id.with("h"), resp.hovered(), 0.12);

    let fill = if selected {
        TEXT
    } else {
        glass(0.08 + 0.06 * h)
    };
    ui.painter().rect_filled(rect, 15.0, fill);
    if !selected {
        ui.painter().rect_stroke(
            rect,
            15.0,
            Stroke::new(1.0, glass(0.09 + 0.06 * h)),
            StrokeKind::Inside,
        );
    }
    ui.painter()
        .galley(rect.center() - g.size() * 0.5, g, text_col);
    resp
}

fn ytm_button(ui: &mut Ui, label: &str, primary: bool) -> Response {
    let font = semibold(12.5);
    let text_col = if primary { Color32::WHITE } else { TEXT_DIM };
    let g = ui.fonts_mut(|f| f.layout_no_wrap(label.to_owned(), font, text_col));
    let size = vec2(g.size().x + 26.0, 32.0);
    let (rect, resp) = ui.allocate_exact_size(size, Sense::click());
    let resp = resp.on_hover_cursor(egui::CursorIcon::PointingHand);
    let h = ui
        .ctx()
        .animate_bool_with_time(resp.id.with("h"), resp.hovered(), 0.12);

    let fill = if primary {
        lerp_color(ACCENT, ACCENT_SOFT, h * 0.35)
    } else {
        glass(0.06 + 0.06 * h)
    };
    ui.painter().rect_filled(rect, 16.0, fill);
    if !primary {
        ui.painter().rect_stroke(
            rect,
            16.0,
            Stroke::new(1.0, glass(0.08 + 0.06 * h)),
            StrokeKind::Inside,
        );
    }
    let fg = if primary {
        Color32::WHITE
    } else {
        lerp_color(TEXT_DIM, TEXT, h)
    };
    ui.painter().galley(rect.center() - g.size() * 0.5, g, fg);
    resp
}

fn peak_to_meter(peak: f32) -> f32 {
    if peak <= 1e-4 {
        return 0.0;
    }
    let db = 20.0 * peak.min(1.0).log10();
    ((db + 52.0) / 52.0).clamp(0.0, 1.0)
}

fn install_fonts(ctx: &egui::Context) {
    let mut defs = FontDefinitions::default();
    if let Ok(regular_bytes) = std::fs::read(r"C:\Windows\Fonts\segoeui.ttf") {
        defs.font_data.insert(
            "segoe-regular".into(),
            Arc::new(FontData::from_owned(regular_bytes)),
        );
        defs.families
            .entry(FontFamily::Proportional)
            .or_default()
            .insert(0, "segoe-regular".into());
    }
    let semibold_family = FontFamily::Name("semibold".into());
    if let Ok(semi_bytes) = std::fs::read(r"C:\Windows\Fonts\seguisb.ttf") {
        defs.font_data.insert(
            "segoe-semibold".into(),
            Arc::new(FontData::from_owned(semi_bytes)),
        );
        defs.families
            .insert(semibold_family, vec!["segoe-semibold".into()]);
    } else {
        let fallback = defs
            .families
            .get(&FontFamily::Proportional)
            .cloned()
            .unwrap_or_default();
        defs.families.insert(semibold_family, fallback);
    }
    ctx.set_fonts(defs);
}

fn apply_ytm_theme(ctx: &egui::Context) {
    let mut visuals = egui::Visuals::dark();
    visuals.window_fill = BG;
    visuals.panel_fill = BG;
    visuals.faint_bg_color = Color32::from_rgb(20, 17, 24);
    visuals.extreme_bg_color = BG;
    visuals.selection.bg_fill = with_alpha(ACCENT, 0.25);
    visuals.selection.stroke = Stroke::new(1.0, ACCENT);
    ctx.set_theme(egui::Theme::Dark);
    ctx.set_visuals_of(egui::Theme::Dark, visuals);

    let mut style = (*ctx.style_of(egui::Theme::Dark)).clone();
    style.spacing.item_spacing = vec2(8.0, 4.0);
    ctx.set_style_of(egui::Theme::Dark, style);
}

fn style_native_titlebar(cc: &eframe::CreationContext<'_>) -> Option<isize> {
    let Ok(handle) = cc.window_handle() else {
        return None;
    };
    let RawWindowHandle::Win32(win32) = handle.as_raw() else {
        return None;
    };
    let raw_hwnd = win32.hwnd.get();
    let hwnd = HWND(raw_hwnd as *mut _);
    let dark: i32 = 1;
    let caption: u32 = 0x000E_0A0C;
    let border: u32 = 0x0024_1B1F;
    unsafe {
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWA_USE_IMMERSIVE_DARK_MODE,
            (&raw const dark).cast(),
            std::mem::size_of_val(&dark) as u32,
        );
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWA_CAPTION_COLOR,
            (&raw const caption).cast(),
            std::mem::size_of_val(&caption) as u32,
        );
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWA_BORDER_COLOR,
            (&raw const border).cast(),
            std::mem::size_of_val(&border) as u32,
        );
    }
    Some(raw_hwnd)
}
