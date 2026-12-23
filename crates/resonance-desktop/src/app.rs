use std::time::Duration;

use eframe::egui;
use resonance_core::{
    Config, DEFAULT_BASE_URL, DISCORD_APP_ID, DiscordStatus, EngineCommand, EngineHandle,
    EngineSnapshot, LogBuffer, TrackSnapshot, UpdateState, autostart, config, current_version,
    open_url, platform_supports_domain_filtering,
};
use tokio::sync::{oneshot, watch};

use crate::background;
use crate::icons_ui;
use crate::theme::{
    self, ACCENT_AMBER, ACCENT_DISCORD, ACCENT_GREEN, ACCENT_RED, BG_BASE, BG_ELEVATED, BORDER,
    TEXT_MUTED, TEXT_PRIMARY, TEXT_SECONDARY,
};
use crate::tray::{TrayAction, TrayHandle, TrayState};

pub const DASHBOARD_SIZE: [f32; 2] = [408.0, 256.0];
pub const MINI_SIZE: [f32; 2] = [200.0, 200.0];
pub const SETTINGS_SIZE: [f32; 2] = [640.0, 740.0];

pub struct ResonanceApp {
    engine: EngineHandle,
    engine_thread: Option<std::thread::JoinHandle<()>>,
    engine_stop: Option<oneshot::Sender<()>>,
    snap_rx: watch::Receiver<EngineSnapshot>,
    snap: EngineSnapshot,
    logs: LogBuffer,
    tray: TrayHandle,

    mini_mode: bool,
    settings_open: bool,
    settings_theme_applied: bool,
    last_applied_mini: Option<bool>,
    window_visible: bool,
    allow_close: bool,

    // Decoded album art cache
    art_key: Option<(String, String, String)>,
    art_tex: Option<egui::TextureHandle>,
    art_aspect: f32,

    // Cached log lines so Settings doesn't clone 200 strings every frame
    cached_log_version: u64,
    cached_log_lines: Vec<String>,

    // Login form state
    login_base_url: String,
    login_username: String,
    login_password: String,
    show_login_server: bool,

    // Settings form state
    domain_input: String,
    domain_error: Option<String>,
    discord_app_id_input: String,
    base_url_input: String,
    advanced_error: Option<String>,
    advanced_saved_msg: Option<String>,
    autostart_error: Option<String>,
    logs_copied_feedback: bool,
}

impl ResonanceApp {
    pub fn new(
        cc: &eframe::CreationContext<'_>,
        engine: EngineHandle,
        engine_thread: std::thread::JoinHandle<()>,
        engine_stop: oneshot::Sender<()>,
        snap_rx: watch::Receiver<EngineSnapshot>,
        logs: LogBuffer,
        tray: TrayHandle,
    ) -> Self {
        theme::apply_dark_theme(&cc.egui_ctx);
        let snap = snap_rx.borrow().clone();
        let mini_mode = snap.config.mini_mode;
        let login_base_url = snap.config.effective_base_url().to_string();
        let discord_app_id_input = snap.config.effective_discord_app_id().to_string();
        let base_url_input = snap.config.effective_base_url().to_string();

        Self {
            engine,
            engine_thread: Some(engine_thread),
            engine_stop: Some(engine_stop),
            snap_rx,
            snap,
            logs,
            tray,
            mini_mode,
            settings_open: false,
            settings_theme_applied: false,
            last_applied_mini: None,
            window_visible: true,
            allow_close: false,
            art_key: None,
            art_tex: None,
            art_aspect: 1.0,
            cached_log_version: u64::MAX,
            cached_log_lines: Vec::new(),
            login_base_url,
            login_username: String::new(),
            login_password: String::new(),
            show_login_server: false,
            domain_input: String::new(),
            domain_error: None,
            discord_app_id_input,
            base_url_input,
            advanced_error: None,
            advanced_saved_msg: None,
            autostart_error: None,
            logs_copied_feedback: false,
        }
    }

    fn set_mini_mode(&mut self, ctx: &egui::Context, next_mini: bool) {
        if self.mini_mode == next_mini {
            return;
        }
        // Persist the new mode synchronously and relaunch into a fresh window so
        // Wayland compositors (like niri) open the mini-player at an exact 200x200
        // square and the dashboard at its exact compact 408x224 size.
        let mut cfg = self.snap.config.clone();
        cfg.mini_mode = next_mini;
        let _ = config::write_config(&cfg);
        self.allow_close = true;
        self.shutdown_engine_blocking();
        if let Err(err) = background::spawn_gui_process() {
            log::error!("Failed to reopen Resonance in new window mode: {err}");
        }
        ctx.send_viewport_cmd(egui::ViewportCommand::Close);
    }

    fn apply_main_viewport(&mut self, ctx: &egui::Context) {
        let (size, min_size, decorations, level) = if self.mini_mode {
            (
                egui::vec2(MINI_SIZE[0], MINI_SIZE[1]),
                egui::vec2(100.0, 100.0),
                false,
                egui::WindowLevel::AlwaysOnTop,
            )
        } else {
            (
                egui::vec2(DASHBOARD_SIZE[0], DASHBOARD_SIZE[1]),
                egui::vec2(320.0, 248.0),
                true,
                egui::WindowLevel::Normal,
            )
        };
        ctx.send_viewport_cmd(egui::ViewportCommand::Decorations(decorations));
        ctx.send_viewport_cmd(egui::ViewportCommand::WindowLevel(level));
        ctx.send_viewport_cmd(egui::ViewportCommand::Resizable(true));
        ctx.send_viewport_cmd(egui::ViewportCommand::MinInnerSize(min_size));
        ctx.send_viewport_cmd(egui::ViewportCommand::InnerSize(size));
        self.last_applied_mini = Some(self.mini_mode);
    }

    fn open_settings(&mut self) {
        if !self.settings_open {
            self.settings_open = true;
            self.settings_theme_applied = false;
            self.discord_app_id_input = self.snap.config.effective_discord_app_id().to_string();
            self.base_url_input = self.snap.config.effective_base_url().to_string();
            self.advanced_error = None;
            self.advanced_saved_msg = None;
            self.domain_error = None;
            self.logs_copied_feedback = false;
            self.engine.send(EngineCommand::RefreshSources);
            self.engine.send(EngineCommand::SetDiagnosticsActive(true));
        }
    }

    fn close_settings(&mut self) {
        if self.settings_open {
            self.settings_open = false;
            self.settings_theme_applied = false;
            self.engine.send(EngineCommand::SetDiagnosticsActive(false));
        }
    }

    fn push_config(&mut self, cfg: Config) {
        self.snap.config = cfg.clone();
        self.engine.send(EngineCommand::UpdateConfig(cfg));
    }

    fn poll_tray(&mut self, ctx: &egui::Context) {
        while let Some(action) = self.tray.try_recv() {
            match action {
                TrayAction::Show => {
                    self.window_visible = true;
                    ctx.send_viewport_cmd(egui::ViewportCommand::Visible(true));
                    ctx.send_viewport_cmd(egui::ViewportCommand::Focus);
                    if self.mini_mode {
                        self.set_mini_mode(ctx, false);
                    }
                }
                TrayAction::ToggleMini => {
                    self.window_visible = true;
                    ctx.send_viewport_cmd(egui::ViewportCommand::Visible(true));
                    self.set_mini_mode(ctx, !self.mini_mode);
                    ctx.send_viewport_cmd(egui::ViewportCommand::Focus);
                }
                TrayAction::ToggleNowPlaying => {
                    let mut cfg = self.snap.config.clone();
                    cfg.share_now_playing = !cfg.share_now_playing;
                    self.push_config(cfg);
                }
                TrayAction::ToggleDiscord => {
                    let mut cfg = self.snap.config.clone();
                    cfg.discord_enabled = !cfg.discord_enabled;
                    self.push_config(cfg);
                }
                TrayAction::Quit => {
                    self.quit_gracefully(ctx);
                }
            }
        }

        self.tray.update(TrayState {
            now_playing: self.snap.config.share_now_playing,
            discord: self.snap.config.discord_enabled,
            mini_mode: self.mini_mode,
        });
    }

    fn sync_artwork(&mut self, ctx: &egui::Context) {
        if self.snap.artwork_key == self.art_key {
            return;
        }
        self.art_key = self.snap.artwork_key.clone();
        self.art_tex = None;
        self.art_aspect = 1.0;
        if let Some(ref bytes) = self.snap.artwork_bytes
            && let Some((tex, aspect)) = decode_artwork_texture(ctx, bytes)
        {
            self.art_tex = Some(tex);
            self.art_aspect = aspect;
        }
    }

    fn shutdown_engine_blocking(&mut self) {
        if let Some(stop_tx) = self.engine_stop.take() {
            let _ = stop_tx.send(());
        }
        if let Some(handle) = self.engine_thread.take() {
            let _ = handle.join();
        }
    }

    fn close_to_background(&mut self, ctx: &egui::Context) {
        self.allow_close = true;
        self.shutdown_engine_blocking();
        if let Err(err) = background::spawn_background_process() {
            log::error!("Failed to launch background tray process: {err}");
        }
        ctx.send_viewport_cmd(egui::ViewportCommand::Close);
    }

    fn quit_gracefully(&mut self, ctx: &egui::Context) {
        self.allow_close = true;
        self.shutdown_engine_blocking();
        ctx.send_viewport_cmd(egui::ViewportCommand::Close);
    }

    fn render_dashboard(&mut self, ui: &mut egui::Ui, ctx: &egui::Context) {
        // Slim top bar: left title + empty middle area are draggable;
        // right-side action buttons stay completely unobstructed.
        ui.horizontal(|ui| {
            let dot_color = if self.snap.logged_in {
                ACCENT_GREEN
            } else {
                ACCENT_AMBER
            };
            theme::status_dot(
                ui,
                dot_color,
                5.0,
                if self.snap.logged_in {
                    "Signed in to Resonance"
                } else {
                    "Not signed in"
                },
            );
            let title_resp = ui.add(
                egui::Label::new(
                    egui::RichText::new("Resonance")
                        .size(16.5)
                        .strong()
                        .color(TEXT_PRIMARY),
                )
                .sense(egui::Sense::drag()),
            );
            let ver_resp = ui.add(
                egui::Label::new(
                    egui::RichText::new(format!("v{}", current_version()))
                        .size(11.5)
                        .color(TEXT_MUTED),
                )
                .sense(egui::Sense::drag()),
            );
            if title_resp.drag_started() || ver_resp.drag_started() {
                ctx.send_viewport_cmd(egui::ViewportCommand::StartDrag);
            }

            // Reserve dedicated right-side slot for action buttons + optional queue badge.
            let has_update = matches!(
                self.snap.update_state,
                UpdateState::Available(_) | UpdateState::Ready { .. }
            );
            let buttons_w = if has_update { 108.0 } else { 72.0 }
                + if self.snap.queued_count > 0 { 68.0 } else { 0.0 };
            let gap_w = (ui.available_width() - buttons_w).max(0.0);
            if gap_w > 4.0 {
                let (_, gap_resp) =
                    ui.allocate_exact_size(egui::vec2(gap_w, 30.0), egui::Sense::drag());
                if gap_resp.drag_started() {
                    ctx.send_viewport_cmd(egui::ViewportCommand::StartDrag);
                }
            }

            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if icons_ui::icon_button(
                    ui,
                    "btn_settings",
                    30.0,
                    "Open Settings window",
                    icons_ui::draw_gear,
                )
                .clicked()
                {
                    self.open_settings();
                }
                if icons_ui::icon_button(
                    ui,
                    "btn_mini",
                    30.0,
                    "Album art mini-player",
                    icons_ui::draw_mini_icon,
                )
                .clicked()
                {
                    self.set_mini_mode(ctx, true);
                }
                if has_update
                    && icons_ui::icon_button(
                        ui,
                        "btn_update_dot",
                        30.0,
                        "Update available — open Settings",
                        |p, r, _| icons_ui::draw_update_arrow(p, r, ACCENT_GREEN),
                    )
                    .clicked()
                {
                    self.open_settings();
                }
                if self.snap.queued_count > 0 {
                    ui.label(
                        egui::RichText::new(format!("{} queued", self.snap.queued_count))
                            .size(12.0)
                            .color(ACCENT_AMBER),
                    );
                }
            });
        });

        ui.add_space(6.0);

        self.render_update_banner(ui, ctx);

        if !self.snap.logged_in {
            self.render_login_card(ui);
            return;
        }

        // Hero Now Playing card.
        theme::card_frame().inner_margin(egui::Margin::same(12)).show(ui, |ui| {
            ui.set_min_height(124.0);
            if let Some(track) = self.snap.current_track.clone() {
                self.render_now_playing_hero(ui, &track);
            } else {
                ui.vertical_centered(|ui| {
                    ui.add_space(24.0);
                    if let Some(ref err) = self.snap.media_error {
                        ui.label(
                            egui::RichText::new("Media watcher unavailable")
                                .size(15.0)
                                .strong()
                                .color(ACCENT_RED),
                        );
                        ui.add_space(4.0);
                        ui.label(egui::RichText::new(err).size(12.0).color(TEXT_MUTED));
                    } else if self.snap.config.allowed_players.is_empty() {
                        ui.label(
                            egui::RichText::new("No sources selected")
                                .size(15.0)
                                .strong()
                                .color(TEXT_PRIMARY),
                        );
                        ui.add_space(4.0);
                        ui.label(
                            egui::RichText::new(
                                "Pick a music player in Settings to start scrobbling.",
                            )
                            .size(12.5)
                            .color(TEXT_SECONDARY),
                        );
                        ui.add_space(8.0);
                        if ui.button("Open Settings").clicked() {
                            self.open_settings();
                        }
                    } else {
                        ui.label(
                            egui::RichText::new("Nothing playing")
                                .size(15.5)
                                .strong()
                                .color(TEXT_PRIMARY),
                        );
                        ui.add_space(4.0);
                        ui.label(
                            egui::RichText::new(format!(
                                "Watching as {}",
                                self.snap.config.username.as_deref().unwrap_or("-")
                            ))
                            .size(12.5)
                            .color(TEXT_MUTED),
                        );
                    }
                    ui.add_space(16.0);
                });
            }
        });

        ui.add_space(6.0);

        // Quick-toggle bottom strip.
        ui.horizontal(|ui| {
            let np_on = self.snap.config.share_now_playing;
            if theme::pill_button(ui, "Now Playing", np_on, ACCENT_GREEN)
                .on_hover_text("Toggle live website Now Playing")
                .clicked()
            {
                let mut cfg = self.snap.config.clone();
                cfg.share_now_playing = !np_on;
                self.push_config(cfg);
            }

            let dc_on = self.snap.config.discord_enabled;
            let dc_color = match self.snap.discord_status {
                DiscordStatus::Connected => ACCENT_DISCORD,
                DiscordStatus::Error(_) => ACCENT_AMBER,
                _ => ACCENT_DISCORD,
            };
            let dc_tip = match &self.snap.discord_status {
                DiscordStatus::Disabled => "Discord Rich Presence is off".to_string(),
                DiscordStatus::Connected => "Discord Rich Presence connected".to_string(),
                DiscordStatus::Disconnected => "Waiting for Discord desktop app".to_string(),
                DiscordStatus::Error(e) => e.clone(),
            };
            if theme::pill_button(ui, "Discord", dc_on, dc_color)
                .on_hover_text(&dc_tip)
                .clicked()
            {
                let mut cfg = self.snap.config.clone();
                cfg.discord_enabled = !dc_on;
                self.push_config(cfg);
            }

            if theme::pill_button(ui, "Mini", false, ACCENT_GREEN)
                .on_hover_text("Switch to album art mini-player")
                .clicked()
            {
                self.set_mini_mode(ctx, true);
            }

            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                let dc_dot = match &self.snap.discord_status {
                    DiscordStatus::Connected => ACCENT_DISCORD,
                    DiscordStatus::Error(_) => ACCENT_AMBER,
                    _ => TEXT_MUTED,
                };
                ui.label(egui::RichText::new("DC").size(11.5).color(dc_dot))
                    .on_hover_text(&dc_tip);
                theme::status_dot(ui, dc_dot, 3.5, &dc_tip);

                ui.add_space(4.0);
                let np_dot = if self.snap.now_playing_active {
                    ACCENT_GREEN
                } else {
                    TEXT_MUTED
                };
                let np_tip = if self.snap.now_playing_active {
                    "Live on Resonance"
                } else {
                    "Not broadcasting Now Playing"
                };
                ui.label(egui::RichText::new("RS").size(11.5).color(np_dot))
                    .on_hover_text(np_tip);
                theme::status_dot(ui, np_dot, 3.5, np_tip);
            });
        });
    }

    fn render_update_banner(&mut self, ui: &mut egui::Ui, ctx: &egui::Context) {
        let state = self.snap.update_state.clone();
        match state {
            UpdateState::Available(info) => {
                egui::Frame::new()
                    .fill(egui::Color32::from_rgba_unmultiplied(52, 211, 153, 24))
                    .stroke(egui::Stroke::new(
                        1.0_f32,
                        egui::Color32::from_rgba_unmultiplied(52, 211, 153, 100),
                    ))
                    .corner_radius(egui::CornerRadius::same(8))
                    .inner_margin(egui::Margin::symmetric(10, 6))
                    .show(ui, |ui| {
                        ui.horizontal(|ui| {
                            ui.label(
                                egui::RichText::new(format!("Update v{} available", info.version))
                                    .size(12.5)
                                    .color(ACCENT_GREEN),
                            );
                            ui.with_layout(
                                egui::Layout::right_to_left(egui::Align::Center),
                                |ui| {
                                    if info.asset.is_some() {
                                        if ui.small_button("Download").clicked() {
                                            self.engine.send(EngineCommand::DownloadUpdate);
                                        }
                                    } else if ui.small_button("Open release").clicked() {
                                        open_url(&info.release_url);
                                    }
                                },
                            );
                        });
                    });
                ui.add_space(6.0);
            }
            UpdateState::Ready { version, .. } => {
                egui::Frame::new()
                    .fill(egui::Color32::from_rgba_unmultiplied(52, 211, 153, 28))
                    .stroke(egui::Stroke::new(1.0_f32, ACCENT_GREEN))
                    .corner_radius(egui::CornerRadius::same(8))
                    .inner_margin(egui::Margin::symmetric(10, 6))
                    .show(ui, |ui| {
                        ui.horizontal(|ui| {
                            ui.label(
                                egui::RichText::new(format!("v{version} ready to install"))
                                    .size(12.5)
                                    .color(ACCENT_GREEN),
                            );
                            ui.with_layout(
                                egui::Layout::right_to_left(egui::Align::Center),
                                |ui| {
                                    if ui.small_button("Install & restart").clicked() {
                                        self.trigger_install_update(ctx);
                                    }
                                },
                            );
                        });
                    });
                ui.add_space(6.0);
            }
            _ => {}
        }
    }

    fn trigger_install_update(&mut self, ctx: &egui::Context) {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build();
        if let Ok(rt) = rt
            && let Ok(should_quit) = rt.block_on(self.engine.install_update())
            && should_quit
        {
            self.quit_gracefully(ctx);
        }
    }

    fn render_now_playing_hero(&self, ui: &mut egui::Ui, track: &TrackSnapshot) {
        ui.horizontal_top(|ui| {
            draw_artwork_cover(
                ui,
                self.art_tex.as_ref(),
                self.art_aspect,
                egui::vec2(72.0, 72.0),
                9.0,
            );
            ui.add_space(4.0);
            ui.vertical(|ui| {
                ui.add(
                    egui::Label::new(
                        egui::RichText::new(&track.title)
                            .size(16.0)
                            .strong()
                            .color(TEXT_PRIMARY),
                    )
                    .truncate(),
                );
                ui.add(
                    egui::Label::new(
                        egui::RichText::new(&track.artist)
                            .size(13.5)
                            .color(TEXT_SECONDARY),
                    )
                    .truncate(),
                );
                if !track.album.is_empty() {
                    ui.add(
                        egui::Label::new(
                            egui::RichText::new(&track.album)
                                .size(12.0)
                                .color(TEXT_MUTED),
                        )
                        .truncate(),
                    );
                }
                ui.add_space(4.0);
                ui.horizontal(|ui| {
                    let state_color = if track.playing {
                        ACCENT_GREEN
                    } else {
                        TEXT_MUTED
                    };
                    theme::status_dot(ui, state_color, 3.5, "");
                    let source_label = if !track.identity.is_empty() {
                        &track.identity
                    } else {
                        &track.player
                    };
                    ui.label(
                        egui::RichText::new(format!(
                            "{} · {}",
                            if track.playing { "Playing" } else { "Paused" },
                            source_label
                        ))
                        .size(11.5)
                        .color(TEXT_MUTED),
                    );
                });
            });
        });

        ui.add_space(10.0);

        let pos_ms = track.interpolated_position_ms();
        let dur_ms = track.duration_ms;
        let progress = if dur_ms > 0 {
            (pos_ms as f32 / dur_ms as f32).clamp(0.0, 1.0)
        } else {
            0.0
        };
        draw_thin_progress(ui, progress, 5.0, ACCENT_GREEN);

        ui.add_space(5.0);
        ui.horizontal(|ui| {
            let time_text = if dur_ms > 0 {
                format!("{} / {}", format_ms(pos_ms), format_ms(dur_ms))
            } else {
                format_ms(pos_ms)
            };
            ui.label(egui::RichText::new(time_text).size(12.0).color(TEXT_MUTED));

            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if track.submitted {
                    ui.label(
                        egui::RichText::new("Scrobbled")
                            .size(12.0)
                            .color(ACCENT_GREEN),
                    );
                    let (rect, _) =
                        ui.allocate_exact_size(egui::vec2(13.0, 13.0), egui::Sense::hover());
                    icons_ui::draw_check(ui.painter(), rect, ACCENT_GREEN);
                } else {
                    let elapsed = track.interpolated_elapsed_secs();
                    let rem = (track.threshold_secs - elapsed).max(0.0).ceil() as i64;
                    ui.label(
                        egui::RichText::new(format!("Scrobble in {}", format_secs(rem)))
                            .size(12.0)
                            .color(TEXT_SECONDARY),
                    );
                }
            });
        });
    }

    /// Album-art-only mini player filling the entire window edge-to-edge.
    /// Dragging anywhere moves the window; controls appear only on hover.
    fn render_mini(&mut self, ui: &mut egui::Ui, ctx: &egui::Context) {
        let full_rect = ui.max_rect();

        // Draw album art edge-to-edge with object-fit: cover cropping.
        paint_artwork_in_rect(
            ui.painter(),
            full_rect,
            self.art_tex.as_ref(),
            self.art_aspect,
            0.0,
        );

        // Show subtle expand/close buttons only when hovered over the mini window.
        let hovered = ui.rect_contains_pointer(full_rect);
        let controls_rect = egui::Rect::from_min_max(
            egui::pos2(full_rect.right() - 72.0, full_rect.top() + 8.0),
            egui::pos2(full_rect.right() - 8.0, full_rect.top() + 36.0),
        );
        let over_controls = hovered && ui.rect_contains_pointer(controls_rect);

        if hovered {
            ui.allocate_new_ui(egui::UiBuilder::new().max_rect(controls_rect), |ui| {
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if icons_ui::overlay_icon_button(
                        ui,
                        28.0,
                        "Close",
                        icons_ui::draw_close_x,
                    )
                    .clicked()
                    {
                        if self.snap.config.minimize_to_tray {
                            self.close_to_background(ctx);
                        } else {
                            self.quit_gracefully(ctx);
                        }
                    }
                    if icons_ui::overlay_icon_button(
                        ui,
                        28.0,
                        "Expand to dashboard",
                        icons_ui::draw_expand_icon,
                    )
                    .clicked()
                    {
                        self.set_mini_mode(ctx, false);
                    }
                });
            });
        }

        // 8-direction edge/corner mouse resize handles on the borderless mini-player.
        let resize_dir = if !over_controls {
            detect_resize_direction(ctx, full_rect, 8.0)
        } else {
            None
        };
        if let Some(dir) = resize_dir {
            ctx.set_cursor_icon(resize_cursor(dir));
            if ctx.input(|i| i.pointer.primary_pressed()) {
                ctx.send_viewport_cmd(egui::ViewportCommand::BeginResize(dir));
            }
        } else if !over_controls {
            // Only start dragging when dragging the artwork itself.
            let drag_resp = ui.interact(
                full_rect,
                egui::Id::new("mini_art_drag"),
                egui::Sense::drag(),
            );
            if drag_resp.drag_started() {
                ctx.send_viewport_cmd(egui::ViewportCommand::StartDrag);
            }
        }
    }

    fn render_login_card(&mut self, ui: &mut egui::Ui) {
        theme::card_frame().show(ui, |ui| {
            ui.label(
                egui::RichText::new("Sign in to Resonance")
                    .size(16.0)
                    .strong()
                    .color(TEXT_PRIMARY),
            );
            ui.add_space(6.0);

            ui.add(
                egui::TextEdit::singleline(&mut self.login_username)
                    .hint_text("Username")
                    .desired_width(f32::INFINITY),
            );
            ui.add(
                egui::TextEdit::singleline(&mut self.login_password)
                    .hint_text("Password")
                    .password(true)
                    .desired_width(f32::INFINITY),
            );

            ui.checkbox(&mut self.show_login_server, "Custom server");
            if self.show_login_server {
                ui.add(
                    egui::TextEdit::singleline(&mut self.login_base_url)
                        .hint_text(DEFAULT_BASE_URL)
                        .desired_width(f32::INFINITY),
                );
            }

            if let Some(ref err) = self.snap.last_auth_error {
                ui.label(egui::RichText::new(err).size(12.5).color(ACCENT_RED));
            }

            ui.add_space(4.0);
            let can_submit = !self.snap.auth_busy
                && !self.login_username.trim().is_empty()
                && !self.login_password.is_empty();
            let btn_text = if self.snap.auth_busy {
                "Signing in..."
            } else {
                "Sign in"
            };
            if ui
                .add_enabled(can_submit, egui::Button::new(btn_text))
                .clicked()
            {
                let base = if self.show_login_server {
                    self.login_base_url.trim().to_string()
                } else {
                    DEFAULT_BASE_URL.to_string()
                };
                self.engine.send(EngineCommand::Login {
                    base_url: base,
                    username: self.login_username.trim().to_string(),
                    password: std::mem::take(&mut self.login_password),
                });
            }
        });
    }

    fn show_settings_window(&mut self, root_ctx: &egui::Context) {
        if !self.settings_open {
            return;
        }
        let vp_id = egui::ViewportId::from_hash_of("resonance_settings_window");
        let builder = egui::ViewportBuilder::default()
            .with_title("Resonance Settings")
            .with_app_id("resonance-desktop-settings")
            .with_inner_size(SETTINGS_SIZE)
            .with_min_inner_size([460.0, 400.0])
            .with_decorations(true)
            .with_resizable(true);

        root_ctx.show_viewport_immediate(vp_id, builder, |settings_ctx, _class| {
            if !self.settings_theme_applied {
                theme::apply_dark_theme(settings_ctx);
                self.settings_theme_applied = true;
            }
            if settings_ctx.input(|i| i.viewport().close_requested()) {
                self.close_settings();
                return;
            }

            egui::CentralPanel::default()
                .frame(egui::Frame::new().fill(BG_BASE).inner_margin(egui::Margin::same(18)))
                .show(settings_ctx, |ui| {
                    ui.label(
                        egui::RichText::new("Settings")
                            .size(20.0)
                            .strong()
                            .color(TEXT_PRIMARY),
                    );
                    ui.add_space(10.0);

                    egui::ScrollArea::vertical()
                        .auto_shrink([false, false])
                        .show(ui, |ui| {
                            self.render_settings_updates(ui, settings_ctx);
                            ui.add_space(12.0);
                            self.render_settings_account(ui);
                            ui.add_space(12.0);
                            self.render_settings_sources(ui);
                            ui.add_space(12.0);
                            self.render_settings_domains(ui);
                            ui.add_space(12.0);
                            self.render_settings_queue(ui);
                            ui.add_space(12.0);
                            self.render_settings_integrations(ui);
                            ui.add_space(12.0);
                            self.render_settings_general(ui);
                            ui.add_space(12.0);
                            self.render_settings_diagnostics(ui, settings_ctx);
                            ui.add_space(12.0);
                        });
                });
        });
    }

    fn render_settings_updates(&mut self, ui: &mut egui::Ui, ctx: &egui::Context) {
        theme::card_frame().show(ui, |ui| {
            let state = self.snap.update_state.clone();
            ui.horizontal(|ui| {
                section_heading(ui, "Updates");
                ui.label(
                    egui::RichText::new(format!("v{}", current_version()))
                        .size(12.0)
                        .color(TEXT_MUTED),
                );
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    let busy = matches!(
                        state,
                        UpdateState::Checking | UpdateState::Downloading { .. }
                    );
                    if ui
                        .add_enabled(!busy, egui::Button::new("Check for updates"))
                        .clicked()
                    {
                        self.engine.send(EngineCommand::CheckForUpdates);
                    }
                });
            });

            match state {
                UpdateState::Idle => {
                    ui.label(
                        egui::RichText::new("Checks GitHub releases automatically.")
                            .size(12.5)
                            .color(TEXT_MUTED),
                    );
                }
                UpdateState::Checking => {
                    ui.label(
                        egui::RichText::new("Checking GitHub...")
                            .size(12.5)
                            .color(TEXT_SECONDARY),
                    );
                }
                UpdateState::UpToDate => {
                    ui.horizontal(|ui| {
                        let (rect, _) =
                            ui.allocate_exact_size(egui::vec2(14.0, 14.0), egui::Sense::hover());
                        icons_ui::draw_check(ui.painter(), rect, ACCENT_GREEN);
                        ui.label(
                            egui::RichText::new("You are on the latest version.")
                                .size(12.5)
                                .color(ACCENT_GREEN),
                        );
                    });
                }
                UpdateState::Available(info) => {
                    ui.label(
                        egui::RichText::new(format!("Version {} is available.", info.version))
                            .size(13.5)
                            .strong()
                            .color(ACCENT_GREEN),
                    );
                    if let Some(ref notes) = info.notes {
                        let preview: String = notes.chars().take(240).collect();
                        ui.label(
                            egui::RichText::new(preview)
                                .size(12.0)
                                .color(TEXT_SECONDARY),
                        );
                    }
                    ui.add_space(4.0);
                    ui.horizontal(|ui| {
                        if info.asset.is_some() && ui.button("Download update").clicked() {
                            self.engine.send(EngineCommand::DownloadUpdate);
                        }
                        if ui.button("Open release page").clicked() {
                            open_url(&info.release_url);
                        }
                    });
                }
                UpdateState::Downloading { version, fraction } => {
                    ui.label(
                        egui::RichText::new(format!(
                            "Downloading v{} ({:.0}%)...",
                            version,
                            fraction * 100.0
                        ))
                        .size(12.5)
                        .color(TEXT_SECONDARY),
                    );
                    draw_thin_progress(ui, fraction, 6.0, ACCENT_GREEN);
                }
                UpdateState::Ready { version, .. } => {
                    ui.horizontal(|ui| {
                        ui.label(
                            egui::RichText::new(format!("v{version} downloaded and verified."))
                                .size(12.5)
                                .color(ACCENT_GREEN),
                        );
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            if ui.button("Install & restart").clicked() {
                                self.trigger_install_update(ctx);
                            }
                        });
                    });
                }
                UpdateState::Failed(msg) => {
                    ui.label(egui::RichText::new(msg).size(12.0).color(ACCENT_RED));
                }
            }
        });
    }

    fn render_settings_account(&mut self, ui: &mut egui::Ui) {
        theme::card_frame().show(ui, |ui| {
            section_heading(ui, "Account");
            if self.snap.logged_in {
                ui.horizontal(|ui| {
                    ui.vertical(|ui| {
                        ui.label(
                            egui::RichText::new(
                                self.snap.config.username.as_deref().unwrap_or("-"),
                            )
                            .size(15.0)
                            .strong(),
                        );
                        ui.label(
                            egui::RichText::new(self.snap.config.effective_base_url())
                                .size(12.0)
                                .color(TEXT_MUTED),
                        );
                    });
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if ui.button("Sign out").clicked() {
                            self.engine.send(EngineCommand::Logout);
                        }
                    });
                });
            } else {
                self.render_login_card(ui);
            }
        });
    }

    fn render_settings_sources(&mut self, ui: &mut egui::Ui) {
        theme::card_frame().show(ui, |ui| {
            ui.horizontal(|ui| {
                section_heading(ui, "Sources");
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if ui.button("Refresh").clicked() {
                        self.engine.send(EngineCommand::RefreshSources);
                    }
                });
            });

            let mut allow_any = self.snap.config.allowed_players.iter().any(|p| p == "*");
            if ui.checkbox(&mut allow_any, "Allow any player (*)").changed() {
                let mut cfg = self.snap.config.clone();
                if allow_any {
                    cfg.allowed_players = vec!["*".to_string()];
                } else {
                    cfg.allowed_players.retain(|p| p != "*");
                }
                self.push_config(cfg);
            }

            if !allow_any {
                let sources = self.snap.available_sources.clone();
                if sources.is_empty() {
                    ui.label(
                        egui::RichText::new("No active media players detected right now.")
                            .size(12.5)
                            .color(TEXT_MUTED),
                    );
                } else {
                    for src in sources {
                        let mut enabled = self.snap.config.allowed_players.contains(&src.id);
                        let label = if src.is_browser {
                            format!("{} (browser)", src.display_name)
                        } else {
                            src.display_name.clone()
                        };
                        if ui.checkbox(&mut enabled, label).changed() {
                            let mut cfg = self.snap.config.clone();
                            if enabled {
                                cfg.allowed_players.push(src.id);
                            } else {
                                cfg.allowed_players.retain(|p| p != &src.id);
                            }
                            cfg.allowed_players = config::sorted_unique(cfg.allowed_players);
                            self.push_config(cfg);
                        }
                    }
                }
            }
        });
    }

    fn render_settings_domains(&mut self, ui: &mut egui::Ui) {
        theme::card_frame().show(ui, |ui| {
            section_heading(ui, "Browser Domains");
            if !platform_supports_domain_filtering() {
                ui.label(
                    egui::RichText::new(
                        "Note: Windows SMTC does not expose browser tab URLs, so filtering on Windows is app-level only.",
                    )
                    .size(12.0)
                    .color(ACCENT_AMBER),
                );
            } else {
                ui.label(
                    egui::RichText::new(
                        "Browsers that omit tab URLs (e.g. Helium/Chromium) allow tracks with album metadata (YouTube Music) and block plain videos.",
                    )
                    .size(11.5)
                    .color(TEXT_MUTED),
                );
            }

            let domains = self.snap.config.allowed_domains.clone();
            for domain in domains {
                ui.horizontal(|ui| {
                    ui.label(
                        egui::RichText::new(&domain)
                            .size(13.0)
                            .color(TEXT_SECONDARY),
                    );
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if ui.button("Remove").clicked() {
                            let mut cfg = self.snap.config.clone();
                            cfg.allowed_domains.retain(|d| d != &domain);
                            self.push_config(cfg);
                        }
                    });
                });
            }

            ui.add_space(4.0);
            ui.horizontal(|ui| {
                let edit = ui.add(
                    egui::TextEdit::singleline(&mut self.domain_input)
                        .hint_text("e.g. music.youtube.com or *")
                        .desired_width((ui.available_width() - 68.0).max(140.0)),
                );
                let add_clicked = ui.button("Add").clicked()
                    || (edit.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)));
                if add_clicked {
                    match config::normalize_domain(&self.domain_input) {
                        Ok(d) => {
                            let mut cfg = self.snap.config.clone();
                            cfg.allowed_domains.push(d);
                            cfg.allowed_domains = config::sorted_unique(cfg.allowed_domains);
                            self.push_config(cfg);
                            self.domain_input.clear();
                            self.domain_error = None;
                        }
                        Err(err) => {
                            self.domain_error = Some(err.to_string());
                        }
                    }
                }
            });
            if let Some(ref err) = self.domain_error {
                ui.label(egui::RichText::new(err).size(12.0).color(ACCENT_RED));
            }
        });
    }

    fn render_settings_queue(&mut self, ui: &mut egui::Ui) {
        theme::card_frame().show(ui, |ui| {
            ui.horizontal(|ui| {
                section_heading(ui, &format!("Queue ({})", self.snap.queued_count));
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if ui
                        .add_enabled(self.snap.queued_count > 0, egui::Button::new("Retry now"))
                        .clicked()
                    {
                        self.engine.send(EngineCommand::RetryQueueNow);
                    }
                });
            });

            if self.snap.queued_items.is_empty() {
                ui.label(
                    egui::RichText::new("No pending scrobbles.")
                        .size(12.5)
                        .color(TEXT_MUTED),
                );
            } else {
                egui::ScrollArea::vertical()
                    .id_salt("queue_scroll")
                    .max_height(140.0)
                    .show(ui, |ui| {
                        for item in &self.snap.queued_items {
                            ui.horizontal(|ui| {
                                ui.add(
                                    egui::Label::new(
                                        egui::RichText::new(format!(
                                            "{} — {}",
                                            item.title, item.artist
                                        ))
                                        .size(12.5)
                                        .color(TEXT_PRIMARY),
                                    )
                                    .truncate(),
                                );
                                ui.with_layout(
                                    egui::Layout::right_to_left(egui::Align::Center),
                                    |ui| {
                                        ui.label(
                                            egui::RichText::new(format!("{}x", item.attempts))
                                                .size(11.5)
                                                .color(TEXT_MUTED),
                                        );
                                    },
                                );
                            });
                        }
                    });
            }
        });
    }

    fn render_settings_integrations(&mut self, ui: &mut egui::Ui) {
        theme::card_frame().show(ui, |ui| {
            section_heading(ui, "Integrations");

            let mut np = self.snap.config.share_now_playing;
            if ui
                .checkbox(&mut np, "Share live Now Playing on Resonance")
                .changed()
            {
                let mut cfg = self.snap.config.clone();
                cfg.share_now_playing = np;
                self.push_config(cfg);
            }

            let mut dc = self.snap.config.discord_enabled;
            if ui.checkbox(&mut dc, "Discord Rich Presence").changed() {
                let mut cfg = self.snap.config.clone();
                cfg.discord_enabled = dc;
                self.push_config(cfg);
            }

            let (dc_msg, dc_col) = match &self.snap.discord_status {
                DiscordStatus::Disabled => ("Disabled".to_string(), TEXT_MUTED),
                DiscordStatus::Disconnected => ("Waiting for Discord...".to_string(), TEXT_MUTED),
                DiscordStatus::Connected => ("Connected".to_string(), ACCENT_DISCORD),
                DiscordStatus::Error(e) => (e.clone(), ACCENT_AMBER),
            };
            ui.label(egui::RichText::new(dc_msg).size(12.0).color(dc_col));
        });
    }

    fn render_settings_general(&mut self, ui: &mut egui::Ui) {
        theme::card_frame().show(ui, |ui| {
            section_heading(ui, "General & Advanced");

            let mut auto = autostart::is_enabled();
            if ui.checkbox(&mut auto, "Launch at login").changed() {
                match autostart::set_enabled(auto) {
                    Ok(()) => {
                        self.autostart_error = None;
                        let mut cfg = self.snap.config.clone();
                        cfg.launch_at_login = auto;
                        self.push_config(cfg);
                    }
                    Err(err) => {
                        self.autostart_error = Some(err.to_string());
                    }
                }
            }
            if let Some(ref err) = self.autostart_error {
                ui.label(egui::RichText::new(err).size(12.0).color(ACCENT_RED));
            }

            let mut tray_close = self.snap.config.minimize_to_tray;
            if ui
                .checkbox(&mut tray_close, "Keep running in background (system tray) on close")
                .changed()
            {
                let mut cfg = self.snap.config.clone();
                cfg.minimize_to_tray = tray_close;
                self.push_config(cfg);
            }

            ui.add_space(6.0);
            ui.label(
                egui::RichText::new("Discord App ID")
                    .size(12.5)
                    .color(TEXT_SECONDARY),
            );
            ui.add(
                egui::TextEdit::singleline(&mut self.discord_app_id_input)
                    .hint_text(DISCORD_APP_ID)
                    .desired_width(f32::INFINITY),
            );

            ui.add_space(4.0);
            ui.label(
                egui::RichText::new("Resonance Base URL")
                    .size(12.5)
                    .color(TEXT_SECONDARY),
            );
            ui.add(
                egui::TextEdit::singleline(&mut self.base_url_input)
                    .hint_text(DEFAULT_BASE_URL)
                    .desired_width(f32::INFINITY),
            );

            ui.add_space(6.0);
            ui.horizontal(|ui| {
                if ui.button("Save advanced").clicked() {
                    match config::normalize_base_url(&self.base_url_input) {
                        Ok(normalized_url) => {
                            let app_id = self.discord_app_id_input.trim();
                            let mut cfg = self.snap.config.clone();
                            cfg.base_url = normalized_url;
                            cfg.discord_app_id = if app_id.is_empty() {
                                DISCORD_APP_ID.to_string()
                            } else {
                                app_id.to_string()
                            };
                            self.base_url_input = cfg.base_url.clone();
                            self.discord_app_id_input = cfg.discord_app_id.clone();
                            self.push_config(cfg);
                            self.advanced_error = None;
                            self.advanced_saved_msg = Some("Saved.".to_string());
                        }
                        Err(err) => {
                            self.advanced_error = Some(err.to_string());
                            self.advanced_saved_msg = None;
                        }
                    }
                }
                if ui.button("Reset defaults").clicked() {
                    self.base_url_input = DEFAULT_BASE_URL.to_string();
                    self.discord_app_id_input = DISCORD_APP_ID.to_string();
                    let mut cfg = self.snap.config.clone();
                    cfg.base_url = DEFAULT_BASE_URL.to_string();
                    cfg.discord_app_id = DISCORD_APP_ID.to_string();
                    self.push_config(cfg);
                    self.advanced_error = None;
                    self.advanced_saved_msg = Some("Reset to defaults.".to_string());
                }
                if let Some(ref msg) = self.advanced_saved_msg {
                    ui.label(egui::RichText::new(msg).size(12.0).color(ACCENT_GREEN));
                }
            });
            if let Some(ref err) = self.advanced_error {
                ui.label(egui::RichText::new(err).size(12.0).color(ACCENT_RED));
            }
        });
    }

    fn render_settings_diagnostics(&mut self, ui: &mut egui::Ui, ctx: &egui::Context) {
        let log_ver = self.logs.version();
        if log_ver != self.cached_log_version {
            self.cached_log_lines = self.logs.snapshot();
            self.cached_log_version = log_ver;
        }
        theme::card_frame().show(ui, |ui| {
            ui.horizontal(|ui| {
                section_heading(ui, "Diagnostics");
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if ui.button("Clear").clicked() {
                        self.logs.clear();
                        self.cached_log_lines.clear();
                        self.cached_log_version = self.logs.version();
                        self.logs_copied_feedback = false;
                    }
                    let copy_label = if self.logs_copied_feedback {
                        "Copied"
                    } else {
                        "Copy logs"
                    };
                    if ui.button(copy_label).clicked() {
                        ctx.copy_text(self.cached_log_lines.join("\n"));
                        self.logs_copied_feedback = true;
                    }
                });
            });

            let rss_mb = self.snap.memory_bytes as f64 / (1024.0 * 1024.0);
            let priv_mb = self.snap.private_memory_bytes as f64 / (1024.0 * 1024.0);
            ui.horizontal(|ui| {
                let mem_text = if self.snap.private_memory_bytes > 0 {
                    format!("RSS: {rss_mb:.1} MB (Heap: {priv_mb:.1} MB)")
                } else {
                    format!("RAM: {rss_mb:.1} MB")
                };
                ui.label(egui::RichText::new(mem_text).size(12.0).color(TEXT_SECONDARY));
                ui.label(egui::RichText::new("·").color(TEXT_MUTED));
                ui.label(
                    egui::RichText::new(format!("CPU: {:.1}%", self.snap.cpu_percent))
                        .size(12.0)
                        .color(TEXT_SECONDARY),
                );
                ui.label(egui::RichText::new("·").color(TEXT_MUTED));
                ui.label(
                    egui::RichText::new(format!("Up: {}", format_uptime(self.snap.uptime_secs)))
                        .size(12.0)
                        .color(TEXT_SECONDARY),
                );
            });
            if self.snap.private_memory_bytes > 0 {
                ui.label(
                    egui::RichText::new(
                        "Note: RSS includes shared OpenGL/Mesa driver libraries mapped by the window.",
                    )
                    .size(11.0)
                    .color(TEXT_MUTED),
                );
            }

            ui.add_space(4.0);
            egui::Frame::new()
                .fill(BG_BASE)
                .stroke(egui::Stroke::new(1.0_f32, BORDER))
                .corner_radius(egui::CornerRadius::same(8))
                .inner_margin(egui::Margin::same(8))
                .show(ui, |ui| {
                    egui::ScrollArea::vertical()
                        .id_salt("logs_scroll")
                        .max_height(165.0)
                        .stick_to_bottom(true)
                        .show(ui, |ui| {
                            if self.cached_log_lines.is_empty() {
                                ui.label(
                                    egui::RichText::new("No log entries yet.")
                                        .size(11.5)
                                        .monospace()
                                        .color(TEXT_MUTED),
                                );
                            } else {
                                for line in &self.cached_log_lines {
                                    ui.label(
                                        egui::RichText::new(line)
                                            .size(11.5)
                                            .monospace()
                                            .color(TEXT_SECONDARY),
                                    );
                                }
                            }
                        });
                });
        });
    }
}

impl eframe::App for ResonanceApp {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        if self.last_applied_mini.is_none() {
            self.apply_main_viewport(ctx);
        }

        if self.snap_rx.has_changed().unwrap_or(false) {
            self.snap = self.snap_rx.borrow_and_update().clone();
            self.sync_artwork(ctx);
        }

        self.poll_tray(ctx);

        // Handle main window close -> spawn headless background tray daemon and close GUI cleanly.
        if ctx.input(|i| i.viewport().close_requested()) && !self.allow_close {
            if self.snap.config.minimize_to_tray {
                self.close_to_background(ctx);
            } else {
                self.allow_close = true;
                self.shutdown_engine_blocking();
            }
        }

        let frame = if self.mini_mode {
            egui::Frame::new().fill(BG_BASE)
        } else {
            egui::Frame::new()
                .fill(BG_BASE)
                .inner_margin(egui::Margin::symmetric(12, 10))
        };

        egui::CentralPanel::default().frame(frame).show(ctx, |ui| {
            if self.mini_mode {
                self.render_mini(ui, ctx);
            } else {
                self.render_dashboard(ui, ctx);
                // Measure resize zones against the true window border (`screen_rect`),
                // not the inner padded panel rect.
                if let Some(dir) = detect_resize_direction(ctx, ctx.screen_rect(), 6.0) {
                    ctx.set_cursor_icon(resize_cursor(dir));
                    if ctx.input(|i| i.pointer.primary_pressed()) {
                        ctx.send_viewport_cmd(egui::ViewportCommand::BeginResize(dir));
                    }
                }
            }
        });

        // Separate, larger OS window for Settings.
        self.show_settings_window(ctx);

        // Only repaint gently while visible and playing (or when Settings is open for live stats).
        if self.window_visible
            && !self.mini_mode
            && self
                .snap
                .current_track
                .as_ref()
                .is_some_and(|t| t.playing)
        {
            ctx.request_repaint_after(Duration::from_secs(1));
        }
    }

    fn on_exit(&mut self, _gl: Option<&eframe::glow::Context>) {
        if !self.allow_close {
            self.shutdown_engine_blocking();
        }
    }
}

fn detect_resize_direction(
    ctx: &egui::Context,
    rect: egui::Rect,
    edge: f32,
) -> Option<egui::ResizeDirection> {
    let pos = ctx.input(|i| i.pointer.hover_pos())?;
    if !rect.contains(pos) {
        return None;
    }
    let left = pos.x <= rect.left() + edge;
    let right = pos.x >= rect.right() - edge;
    let top = pos.y <= rect.top() + edge;
    let bottom = pos.y >= rect.bottom() - edge;

    use egui::ResizeDirection::*;
    match (left, right, top, bottom) {
        (true, _, true, _) => Some(NorthWest),
        (_, true, true, _) => Some(NorthEast),
        (true, _, _, true) => Some(SouthWest),
        (_, true, _, true) => Some(SouthEast),
        (true, _, _, _) => Some(West),
        (_, true, _, _) => Some(East),
        (_, _, true, _) => Some(North),
        (_, _, _, true) => Some(South),
        _ => None,
    }
}

fn resize_cursor(dir: egui::ResizeDirection) -> egui::CursorIcon {
    use egui::ResizeDirection::*;
    match dir {
        North => egui::CursorIcon::ResizeNorth,
        South => egui::CursorIcon::ResizeSouth,
        East => egui::CursorIcon::ResizeEast,
        West => egui::CursorIcon::ResizeWest,
        NorthEast => egui::CursorIcon::ResizeNorthEast,
        NorthWest => egui::CursorIcon::ResizeNorthWest,
        SouthEast => egui::CursorIcon::ResizeSouthEast,
        SouthWest => egui::CursorIcon::ResizeSouthWest,
    }
}

fn section_heading(ui: &mut egui::Ui, title: &str) {
    ui.label(
        egui::RichText::new(title)
            .size(14.5)
            .strong()
            .color(TEXT_PRIMARY),
    );
}

/// Draw album artwork using center-crop ("object-fit: cover") so it never distorts
/// or leaves ugly blank margins regardless of window aspect ratio.
fn paint_artwork_in_rect(
    painter: &egui::Painter,
    rect: egui::Rect,
    tex: Option<&egui::TextureHandle>,
    img_aspect: f32,
    rounding: f32,
) {
    if let Some(tex) = tex {
        let rect_aspect = (rect.width() / rect.height().max(1.0)).max(0.01);
        let (u0, v0, u1, v1) = if rect_aspect > img_aspect {
            let visible_h = (img_aspect / rect_aspect).clamp(0.0, 1.0);
            let pad = (1.0 - visible_h) * 0.5;
            (0.0, pad, 1.0, 1.0 - pad)
        } else {
            let visible_w = (rect_aspect / img_aspect).clamp(0.0, 1.0);
            let pad = (1.0 - visible_w) * 0.5;
            (pad, 0.0, 1.0 - pad, 1.0)
        };
        let uv = egui::Rect::from_min_max(egui::pos2(u0, v0), egui::pos2(u1, v1));
        painter.image(tex.id(), rect, uv, egui::Color32::WHITE);
    } else {
        painter.rect_filled(rect, rounding, BG_ELEVATED);
        if rounding > 0.0 {
            painter.rect_stroke(
                rect,
                rounding,
                egui::Stroke::new(1.0_f32, BORDER),
                egui::StrokeKind::Inside,
            );
        }
        let c = rect.center();
        let min_dim = rect.width().min(rect.height());
        painter.circle_stroke(
            c,
            min_dim * 0.28,
            egui::Stroke::new(
                (min_dim * 0.032).max(1.8),
                egui::Color32::from_rgba_unmultiplied(52, 211, 153, 95),
            ),
        );
        painter.circle_filled(
            c,
            min_dim * 0.095,
            egui::Color32::from_rgba_unmultiplied(52, 211, 153, 195),
        );
    }
}

fn draw_artwork_cover(
    ui: &mut egui::Ui,
    tex: Option<&egui::TextureHandle>,
    img_aspect: f32,
    size: egui::Vec2,
    rounding: f32,
) {
    let (rect, _) = ui.allocate_exact_size(size, egui::Sense::hover());
    paint_artwork_in_rect(ui.painter(), rect, tex, img_aspect, rounding);
}

fn draw_thin_progress(ui: &mut egui::Ui, fraction: f32, height: f32, fill: egui::Color32) {
    let width = ui.available_width();
    let (rect, _) = ui.allocate_exact_size(egui::vec2(width, height), egui::Sense::hover());
    ui.painter().rect_filled(rect, height * 0.5, BG_ELEVATED);
    if fraction > 0.0 {
        let clamped = fraction.clamp(0.0, 1.0);
        let fill_rect = egui::Rect::from_min_max(
            rect.min,
            egui::pos2(rect.left() + rect.width() * clamped, rect.bottom()),
        );
        ui.painter().rect_filled(fill_rect, height * 0.5, fill);
    }
}

fn decode_artwork_texture(ctx: &egui::Context, bytes: &[u8]) -> Option<(egui::TextureHandle, f32)> {
    let img = image::load_from_memory(bytes).ok()?;
    let resized = img.thumbnail(512, 512).to_rgba8();
    let w = resized.width().max(1);
    let h = resized.height().max(1);
    let aspect = w as f32 / h as f32;
    let color_image =
        egui::ColorImage::from_rgba_unmultiplied([w as usize, h as usize], resized.as_raw());
    let tex = ctx.load_texture("album_art", color_image, egui::TextureOptions::LINEAR);
    Some((tex, aspect))
}

fn format_ms(ms: i64) -> String {
    format_secs((ms.max(0)) / 1000)
}

fn format_secs(secs: i64) -> String {
    let s = secs.max(0);
    let m = s / 60;
    let rem = s % 60;
    format!("{m}:{rem:02}")
}

fn format_uptime(secs: u64) -> String {
    let h = secs / 3600;
    let m = (secs % 3600) / 60;
    let s = secs % 60;
    if h > 0 {
        format!("{h}h {m}m")
    } else if m > 0 {
        format!("{m}m {s}s")
    } else {
        format!("{s}s")
    }
}
