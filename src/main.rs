#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod apo_install;
mod config;
mod meter;
mod policy_config;
mod power;
mod startup;
mod tray;
mod ui;

use std::sync::Arc;

use anyhow::Result;
use egui::{IconData, ViewportBuilder, vec2};

fn main() -> Result<()> {
    env_logger::Builder::from_env(env_logger::Env::default().default_filter_or("info")).init();

    // Handle elevated one-shot APO installer / uninstaller invocations before single-instance check.
    let args: Vec<String> = std::env::args().collect();
    if let Some(pos) = args.iter().position(|a| a == "--install-apo") {
        let endpoint = args
            .get(pos + 1)
            .map(String::as_str)
            .unwrap_or_default();
        let cfg = config::AppConfig::load();
        if let Err(e) = apo_install::install_on_endpoint(endpoint, &cfg.to_snapshot()) {
            apo_install::record_install_error(&e);
            return Err(e);
        }
        return Ok(());
    }
    if let Some(pos) = args.iter().position(|a| a == "--uninstall-apo") {
        let endpoint = args
            .get(pos + 1)
            .map(String::as_str)
            .unwrap_or_default();
        if let Err(e) = apo_install::uninstall_from_endpoint(endpoint) {
            apo_install::record_install_error(&e);
            return Err(e);
        }
        return Ok(());
    }
    if args.iter().any(|a| a == "--wake-recover") {
        if let Err(e) = apo_install::recover_after_wake() {
            log::warn!("Wake recovery failed: {e:#}");
        }
        return Ok(());
    }

    let Some(_instance_guard) = startup::SingleInstance::acquire() else {
        log::info!("Surround 5.1 is already running in the system tray.");
        return Ok(());
    };

    let start_minimized = args.iter().any(|a| a == "--minimized" || a == "--tray");
    let config = config::AppConfig::load();

    let icon_rgba = tray::render_icon_rgba(64, true);
    let icon = IconData {
        rgba: icon_rgba,
        width: 64,
        height: 64,
    };

    let viewport = ViewportBuilder::default()
        .with_title("Surround 5.1")
        .with_inner_size(vec2(510.0, 700.0))
        .with_min_inner_size(vec2(450.0, 560.0))
        .with_icon(Arc::new(icon))
        .with_visible(!start_minimized);

    let options = eframe::NativeOptions {
        viewport,
        ..Default::default()
    };

    eframe::run_native(
        "Surround 5.1",
        options,
        Box::new(move |cc| Ok(Box::new(ui::SurroundApp::new(cc, config, start_minimized)))),
    )
    .map_err(|e| anyhow::anyhow!("Failed to launch Surround 5.1: {e}"))?;

    Ok(())
}
