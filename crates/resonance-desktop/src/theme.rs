use egui::{Color32, CornerRadius, Margin, Stroke, Style, Visuals};

pub const BG_BASE: Color32 = Color32::from_rgb(15, 15, 18);
pub const BG_CARD: Color32 = Color32::from_rgb(23, 23, 28);
pub const BG_ELEVATED: Color32 = Color32::from_rgb(31, 31, 38);
pub const BG_HOVER: Color32 = Color32::from_rgb(39, 39, 48);
pub const BORDER: Color32 = Color32::from_rgb(42, 42, 52);

pub const TEXT_PRIMARY: Color32 = Color32::from_rgb(242, 242, 245);
pub const TEXT_SECONDARY: Color32 = Color32::from_rgb(148, 148, 162);
pub const TEXT_MUTED: Color32 = Color32::from_rgb(100, 100, 114);

pub const ACCENT_GREEN: Color32 = Color32::from_rgb(52, 211, 153);
pub const ACCENT_DISCORD: Color32 = Color32::from_rgb(129, 140, 248);
pub const ACCENT_AMBER: Color32 = Color32::from_rgb(251, 191, 36);
pub const ACCENT_RED: Color32 = Color32::from_rgb(248, 113, 113);

pub fn apply_dark_theme(ctx: &egui::Context) {
    let mut visuals = Visuals::dark();
    visuals.panel_fill = BG_BASE;
    visuals.window_fill = BG_CARD;
    visuals.extreme_bg_color = BG_BASE;
    visuals.faint_bg_color = BG_CARD;
    visuals.override_text_color = Some(TEXT_PRIMARY);
    visuals.window_stroke = Stroke::new(1.0_f32, BORDER);
    visuals.window_corner_radius = CornerRadius::same(10);

    visuals.widgets.noninteractive.bg_fill = BG_CARD;
    visuals.widgets.noninteractive.weak_bg_fill = BG_CARD;
    visuals.widgets.noninteractive.bg_stroke = Stroke::new(1.0_f32, BORDER);
    visuals.widgets.noninteractive.fg_stroke = Stroke::new(1.0_f32, TEXT_PRIMARY);
    visuals.widgets.noninteractive.corner_radius = CornerRadius::same(8);

    visuals.widgets.inactive.bg_fill = BG_ELEVATED;
    visuals.widgets.inactive.weak_bg_fill = BG_ELEVATED;
    visuals.widgets.inactive.bg_stroke = Stroke::new(1.0_f32, BORDER);
    visuals.widgets.inactive.fg_stroke = Stroke::new(1.0_f32, TEXT_PRIMARY);
    visuals.widgets.inactive.corner_radius = CornerRadius::same(8);

    visuals.widgets.hovered.bg_fill = BG_HOVER;
    visuals.widgets.hovered.weak_bg_fill = BG_HOVER;
    visuals.widgets.hovered.bg_stroke = Stroke::new(1.0_f32, Color32::from_rgb(66, 66, 80));
    visuals.widgets.hovered.fg_stroke = Stroke::new(1.0_f32, TEXT_PRIMARY);
    visuals.widgets.hovered.corner_radius = CornerRadius::same(8);

    visuals.widgets.active.bg_fill = Color32::from_rgb(48, 48, 60);
    visuals.widgets.active.weak_bg_fill = Color32::from_rgb(48, 48, 60);
    visuals.widgets.active.bg_stroke = Stroke::new(1.0_f32, ACCENT_GREEN);
    visuals.widgets.active.fg_stroke = Stroke::new(1.0_f32, TEXT_PRIMARY);
    visuals.widgets.active.corner_radius = CornerRadius::same(8);

    visuals.selection.bg_fill = Color32::from_rgba_unmultiplied(52, 211, 153, 55);
    visuals.selection.stroke = Stroke::new(1.0_f32, ACCENT_GREEN);

    let mut style = Style {
        visuals,
        ..Default::default()
    };
    style.spacing.item_spacing = egui::vec2(8.0, 6.0);
    style.spacing.button_padding = egui::vec2(10.0, 5.0);
    style.spacing.window_margin = Margin::same(12);
    ctx.set_style(style);
}

pub fn card_frame() -> egui::Frame {
    egui::Frame::new()
        .fill(BG_CARD)
        .stroke(Stroke::new(1.0_f32, BORDER))
        .corner_radius(CornerRadius::same(10))
        .inner_margin(Margin::same(12))
}

pub fn pill_button(ui: &mut egui::Ui, label: &str, active: bool, accent: Color32) -> egui::Response {
    let fill = if active {
        Color32::from_rgba_unmultiplied(accent.r(), accent.g(), accent.b(), 36)
    } else {
        BG_ELEVATED
    };
    let stroke = if active {
        Stroke::new(1.0_f32, Color32::from_rgba_unmultiplied(accent.r(), accent.g(), accent.b(), 150))
    } else {
        Stroke::new(1.0_f32, BORDER)
    };
    let text_color = if active { accent } else { TEXT_SECONDARY };
    let button = egui::Button::new(egui::RichText::new(label).size(12.0).color(text_color))
        .fill(fill)
        .stroke(stroke)
        .corner_radius(CornerRadius::same(14));
    ui.add(button)
}

pub fn status_dot(ui: &mut egui::Ui, color: Color32, radius: f32, tooltip: &str) {
    let (rect, resp) = ui.allocate_exact_size(egui::vec2(radius * 2.0 + 2.0, radius * 2.0 + 2.0), egui::Sense::hover());
    ui.painter().circle_filled(rect.center(), radius, color);
    if !tooltip.is_empty() {
        resp.on_hover_text(tooltip);
    }
}
