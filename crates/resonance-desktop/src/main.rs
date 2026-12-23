#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod app;
mod icon;
mod theme;
mod tray;

use app::{DASHBOARD_SIZE, MINI_SIZE, ResonanceApp};
use resonance_core::{config, init_logging, spawn_engine};
use tray::{TrayHandle, TrayState};

fn main() -> eframe::Result<()> {
    let logs = init_logging();
    let initial_cfg = config::read_config().unwrap_or_default();
    let initial_size = if initial_cfg.mini_mode {
        MINI_SIZE
    } else {
        DASHBOARD_SIZE
    };

    let rt = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .expect("failed to initialize Tokio runtime");

    let mut viewport = egui::ViewportBuilder::default()
        .with_title("Resonance")
        .with_app_id("resonance-desktop")
        .with_inner_size(initial_size)
        .with_resizable(false)
        .with_decorations(!initial_cfg.mini_mode)
        .with_icon(icon::window_icon());
    if initial_cfg.mini_mode {
        viewport = viewport.with_always_on_top();
    }

    let native_options = eframe::NativeOptions {
        viewport,
        renderer: eframe::Renderer::Glow,
        ..Default::default()
    };

    eframe::run_native(
        "Resonance",
        native_options,
        Box::new(move |cc| {
            let egui_ctx = cc.egui_ctx.clone();
            let wake_engine = {
                let ctx = egui_ctx.clone();
                move || ctx.request_repaint()
            };
            let (engine, snap_rx) = spawn_engine(rt.handle(), wake_engine);

            let wake_tray = {
                let ctx = egui_ctx;
                move || ctx.request_repaint()
            };
            let tray = TrayHandle::try_new(
                TrayState {
                    now_playing: initial_cfg.share_now_playing,
                    discord: initial_cfg.discord_enabled,
                    mini_mode: initial_cfg.mini_mode,
                },
                wake_tray,
            );

            Ok(Box::new(ResonanceApp::new(
                cc, rt, engine, snap_rx, logs, tray,
            )))
        }),
    )
}
