#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod app;
mod background;
mod icon;
mod icons_ui;
mod theme;
mod tray;

use std::sync::mpsc;

use app::{DASHBOARD_SIZE, MINI_SIZE, ResonanceApp};
use resonance_core::{config, init_logging, spawn_engine};
use tray::{TrayHandle, TrayState};

fn main() -> eframe::Result<()> {
    let args: Vec<String> = std::env::args().collect();
    if args.len() == 3 && args[1] == "--export-icon" {
        let size = 256;
        let rgba = icon::generate_rgba_icon(size);
        let img = image::RgbaImage::from_raw(size, size, rgba).expect("valid icon buffer");
        img.save(&args[2]).expect("failed to save icon PNG");
        return Ok(());
    }

    // Headless background tray + scrobbler mode (zero GPU/OpenGL memory).
    if args.iter().any(|a| a == "--background") {
        background::run_background_daemon();
        return Ok(());
    }

    // Stop any running background daemon so the GUI window takes over seamlessly.
    background::stop_existing_background();

    let logs = init_logging();
    let initial_cfg = config::read_config().unwrap_or_default();
    let (initial_size, min_size) = if initial_cfg.mini_mode {
        (MINI_SIZE, [100.0, 100.0])
    } else {
        (DASHBOARD_SIZE, [320.0, 248.0])
    };

    let mut viewport = egui::ViewportBuilder::default()
        .with_title("Resonance")
        .with_app_id("resonance-desktop")
        .with_inner_size(initial_size)
        .with_min_inner_size(min_size)
        .with_resizable(true)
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
            let (ready_tx, ready_rx) = mpsc::channel();
            let (stop_tx, stop_rx) = tokio::sync::oneshot::channel::<()>();

            // Dedicated single-threaded Tokio runtime for minimal RAM and CPU overhead.
            let engine_thread = std::thread::Builder::new()
                .name("resonance-engine".to_string())
                .spawn(move || {
                    let rt = tokio::runtime::Builder::new_current_thread()
                        .enable_all()
                        .build()
                        .expect("failed to initialize Tokio runtime");
                    let wake_engine = {
                        let ctx = egui_ctx;
                        move || ctx.request_repaint()
                    };
                    let (engine, snap_rx) = spawn_engine(rt.handle(), wake_engine);
                    let shutdown_handle = engine.clone();
                    let _ = ready_tx.send((engine, snap_rx));

                    rt.block_on(async move {
                        let _ = stop_rx.await;
                        shutdown_handle.shutdown().await;
                    });
                })
                .expect("failed to spawn engine thread");

            let (engine, snap_rx) = ready_rx.recv().expect("engine failed to start");

            let wake_tray = {
                let ctx = cc.egui_ctx.clone();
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
                cc,
                engine,
                engine_thread,
                stop_tx,
                snap_rx,
                logs,
                tray,
            )))
        }),
    )
}
