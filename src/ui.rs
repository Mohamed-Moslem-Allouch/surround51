//! ytm-rs-styled dark glass UI for Surround 5.1: warm obsidian canvas (#0C0A0E),
//! crimson accent (#FF3048), Segoe UI typography, hand-painted animated pill switches,
//! slim sliders with double-click reset, vertical 6-channel visualizer, and built-in
//! 1-click native Windows APO installation (zero external software).

use std::sync::Arc;
use std::time::Duration;

use egui::{
    Align, Align2, Color32, CornerRadius, FontData, FontDefinitions, FontFamily, FontId, Frame,
    Layout, Margin, Rect, Response, Sense, Stroke, StrokeKind, Ui, ViewportCommand, pos2, vec2,
};
use raw_window_handle::{HasWindowHandle, RawWindowHandle};
use surround51_apo::shared::{MappedState, SHARED_STATE_PATH};
use windows::Win32::Foundation::HWND;
use windows::Win32::Graphics::Dwm::{
    DWMWA_BORDER_COLOR, DWMWA_CAPTION_COLOR, DWMWA_USE_IMMERSIVE_DARK_MODE, DwmSetWindowAttribute,
};

use crate::apo_install;
use crate::config::{AppConfig, UpmixMode};
use crate::meter::{SpeakerMonitor, SurroundChannelPair, SystemAudioState};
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
    tray: Option<TrayController>,
    visible: bool,
    start_hidden_pending: bool,
    quitting: bool,
    action_error: Option<String>,
    startup_error: Option<String>,
    smooth_peaks: [f32; 6],
    peak_hold: [f32; 6],
}

impl SurroundApp {
    pub fn new(
        cc: &eframe::CreationContext<'_>,
        mut config: AppConfig,
        start_minimized: bool,
    ) -> Self {
        install_fonts(&cc.egui_ctx);
        apply_ytm_theme(&cc.egui_ctx);
        style_native_titlebar(cc);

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
        let monitor = SpeakerMonitor::start(!start_minimized);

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
            tray,
            visible: !start_minimized,
            start_hidden_pending: start_minimized,
            quitting: false,
            action_error: None,
            startup_error,
            smooth_peaks: [0.0; 6],
            peak_hold: [0.0; 6],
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
}

impl eframe::App for SurroundApp {
    fn clear_color(&self, _visuals: &egui::Visuals) -> [f32; 4] {
        BG.to_normalized_gamma_f32()
    }

    fn logic(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        if self.shared.is_none() {
            self.push_shared_state();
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
                        self.draw_header(ui, &state);
                        ui.add_space(14.0);

                        if self.draw_driver_banner(ui, &state) {
                            ui.add_space(16.0);
                        }

                        self.draw_visualizer(ui, &state);
                        ui.add_space(18.0);

                        self.draw_mode_section(ui);
                        divider(ui);

                        self.draw_balance_section(ui);
                        divider(ui);

                        self.draw_system_section(ui);
                        ui.add_space(16.0);

                        self.draw_footer(ui, &ctx, &state);
                    });
            });
    }
}

impl SurroundApp {
    fn draw_header(&mut self, ui: &mut Ui, state: &SystemAudioState) {
        let speaker_name = state
            .speaker
            .as_ref()
            .map(|s| s.friendly_name.as_str())
            .unwrap_or("Speakers (Realtek(R) Audio)");

        let installed = state.speaker.as_ref().is_some_and(|s| s.driver_installed);
        let is_default = state.speaker.as_ref().is_some_and(|s| s.is_windows_default);

        ui.horizontal(|ui| {
            ui.vertical(|ui| {
                ui.horizontal(|ui| {
                    ui.label(
                        egui::RichText::new("Surround 5.1")
                            .font(semibold(22.0))
                            .color(TEXT),
                    );
                    ui.add_space(6.0);
                    let (tag, col) = if !installed {
                        ("Ready to enable", AMBER)
                    } else if !self.config.enabled {
                        ("Off", TEXT_FAINT)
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
                    } else {
                        format!("Direct on {speaker_name} (pick it in Windows Sound to activate)")
                    }
                } else {
                    "Looking for 5.1 speakers...".into()
                };
                ui.label(egui::RichText::new(detail).font(regular(12.5)).color(TEXT_DIM));
            });

            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                let mut on = self.config.enabled;
                if ytm_toggle(ui, &mut on, "Enable 5.1 surround").changed() {
                    self.config.enabled = on;
                    self.persist_and_sync();
                }
            });
        });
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
            glass_banner(ui, ACCENT, |ui| {
                ui.label(
                    egui::RichText::new(format!("Enable direct 5.1 engine on {speaker_name}"))
                        .font(semibold(13.5))
                        .color(TEXT),
                );
                ui.add_space(3.0);
                ui.label(
                    egui::RichText::new(
                        "Installs Surround 5.1's built-in Windows audio engine directly on your Realtek speakers (no external software, no virtual cables, no reboot).",
                    )
                    .font(regular(12.0))
                    .color(TEXT_DIM),
                );
                ui.add_space(10.0);
                if ytm_button(ui, "Enable Direct 5.1 Engine", true).clicked() {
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

    fn draw_visualizer(&self, ui: &mut Ui, state: &SystemAudioState) {
        let pair = state
            .speaker
            .as_ref()
            .map(|s| s.surround_pair)
            .unwrap_or(SurroundChannelPair::Rear);
        let (sl, sr) = pair.names();
        let labels = ["FL", "FR", "C", "LFE", sl, sr];
        let sub_labels = ["Front L", "Front R", "Center", "Sub", "Rear L", "Rear R"];

        Frame::new()
            .fill(glass(0.04))
            .stroke(Stroke::new(1.0, glass(0.07)))
            .corner_radius(CornerRadius::same(14))
            .inner_margin(Margin::symmetric(16, 14))
            .show(ui, |ui| {
                ui.set_min_width(ui.available_width());
                ui.horizontal(|ui| {
                    ui.label(
                        egui::RichText::new("Live 5.1 output")
                            .font(semibold(13.0))
                            .color(TEXT),
                    );
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        let telem = self.shared.as_ref().map(MappedState::telemetry).unwrap_or_default();
                        let mode_hint = if !self.config.enabled {
                            "Bypassed".to_owned()
                        } else if telem.process_calls > 0 {
                            format!("{} · DSP live ({} ch)", self.config.mode.label(), telem.locked_channels)
                        } else if telem.attach_count > 0 {
                            format!("Loaded (init:{} ok:{} rej:{} lock:{})", telem.init_count, telem.format_ok, telem.format_reject, telem.lock_count)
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

                let gap = 12.0;
                let col_w = ((avail_w - gap * 5.0) / 6.0).max(28.0);
                let pill_w = (col_w * 0.42).clamp(12.0, 22.0);

                for i in 0..6 {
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
                        regular(10.5),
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
            if ytm_chip(ui, "Auto 5.1", self.config.mode == UpmixMode::Auto).clicked() {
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
        ui.add_space(10.0);

        if changed {
            self.persist_and_sync();
        }
    }

    fn draw_balance_section(&mut self, ui: &mut Ui) {
        let mut changed = false;

        ui.add_space(10.0);
        ui.horizontal(|ui| {
            ui.label(
                egui::RichText::new("SPEAKER BALANCE")
                    .font(semibold(11.0))
                    .color(TEXT_FAINT),
            );
            let def = AppConfig::default();
            let modified = (self.config.surround_gain - def.surround_gain).abs() > 0.005
                || (self.config.center_gain - def.center_gain).abs() > 0.005
                || (self.config.lfe_gain - def.lfe_gain).abs() > 0.005
                || (self.config.lfe_crossover_hz - def.lfe_crossover_hz).abs() > 0.5;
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
        ui.add_space(2.0);

        let enabled = self.config.enabled;
        ui.add_enabled_ui(enabled, |ui| {
            setting_row(
                ui,
                "Surround speakers",
                Some("Rear left and right level"),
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
                        (60.0, 150.0, 5.0),
                        90.0,
                        |v| format!("{v:.0} Hz"),
                        "Subwoofer crossover",
                    );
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

fn style_native_titlebar(cc: &eframe::CreationContext<'_>) {
    let Ok(handle) = cc.window_handle() else {
        return;
    };
    let RawWindowHandle::Win32(win32) = handle.as_raw() else {
        return;
    };
    let hwnd = HWND(win32.hwnd.get() as *mut _);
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
}
