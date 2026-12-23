use egui::{Color32, Pos2, Rect, Response, Sense, Stroke, Ui, pos2, vec2};

/// A clean clickable icon button with a subtle hover background and custom vector painter.
pub fn icon_button(
    ui: &mut Ui,
    id_salt: &str,
    box_size: f32,
    tooltip: &str,
    draw: impl FnOnce(&egui::Painter, Rect, Color32),
) -> Response {
    let (rect, resp) = ui.allocate_exact_size(vec2(box_size, box_size), Sense::click());
    let id = ui.make_persistent_id(id_salt);
    let _ = id;
    let color = if resp.hovered() || resp.is_pointer_button_down_on() {
        ui.painter()
            .rect_filled(rect, 7.0, Color32::from_rgb(38, 38, 48));
        Color32::from_rgb(242, 242, 245)
    } else {
        Color32::from_rgb(164, 164, 180)
    };
    draw(ui.painter(), rect.shrink(box_size * 0.2), color);
    if tooltip.is_empty() {
        resp
    } else {
        resp.on_hover_text(tooltip)
    }
}

/// Clean gear icon (settings).
pub fn draw_gear(painter: &egui::Painter, rect: Rect, color: Color32) {
    let c = rect.center();
    let r = rect.width().min(rect.height()) * 0.5;
    let outer = r * 0.96;
    let inner = r * 0.66;
    let teeth = 8;
    let tooth_stroke = Stroke::new((r * 0.28).max(2.0), color);
    for i in 0..teeth {
        let angle = (i as f32) * std::f32::consts::TAU / (teeth as f32);
        let dir = vec2(angle.cos(), angle.sin());
        painter.line_segment([c + dir * (inner * 0.78), c + dir * outer], tooth_stroke);
    }
    painter.circle_stroke(c, r * 0.58, Stroke::new((r * 0.28).max(2.0), color));
}

/// Picture-in-picture icon (switch to floating mini-player).
pub fn draw_mini_icon(painter: &egui::Painter, rect: Rect, color: Color32) {
    let stroke = Stroke::new(1.7_f32, color);
    painter.rect_stroke(rect, 2.5, stroke, egui::StrokeKind::Inside);
    let pip = Rect::from_min_max(
        pos2(rect.center().x, rect.center().y),
        pos2(rect.right() - 2.5, rect.bottom() - 2.5),
    );
    painter.rect_filled(pip, 1.5, color);
}

/// Diagonal expand icon (leave mini-player back to dashboard).
pub fn draw_expand_icon(painter: &egui::Painter, rect: Rect, color: Color32) {
    let stroke = Stroke::new(1.8_f32, color);
    let p_tr = pos2(rect.right() - 1.0, rect.top() + 1.0);
    let p_bl = pos2(rect.left() + 1.0, rect.bottom() - 1.0);
    painter.line_segment([p_bl, p_tr], stroke);
    let wing = rect.width() * 0.34;
    // Top-right arrowhead
    painter.line_segment([p_tr, pos2(p_tr.x - wing, p_tr.y)], stroke);
    painter.line_segment([p_tr, pos2(p_tr.x, p_tr.y + wing)], stroke);
    // Bottom-left arrowhead
    painter.line_segment([p_bl, pos2(p_bl.x + wing, p_bl.y)], stroke);
    painter.line_segment([p_bl, pos2(p_bl.x, p_bl.y - wing)], stroke);
}

/// Crisp checkmark icon (scrobbled / up to date).
pub fn draw_check(painter: &egui::Painter, rect: Rect, color: Color32) {
    let stroke = Stroke::new(2.0_f32, color);
    let p1 = pos2(rect.left() + rect.width() * 0.12, rect.top() + rect.height() * 0.56);
    let p2 = pos2(rect.left() + rect.width() * 0.42, rect.bottom() - rect.height() * 0.14);
    let p3 = pos2(rect.right() - rect.width() * 0.08, rect.top() + rect.height() * 0.18);
    painter.line_segment([p1, p2], stroke);
    painter.line_segment([p2, p3], stroke);
}

/// Download arrow icon (update available).
pub fn draw_update_arrow(painter: &egui::Painter, rect: Rect, color: Color32) {
    let stroke = Stroke::new(1.8_f32, color);
    let cx = rect.center().x;
    let top = rect.top() + 1.0;
    let tip = pos2(cx, rect.bottom() - rect.height() * 0.28);
    let wing = rect.width() * 0.28;
    painter.line_segment([pos2(cx, top), tip], stroke);
    painter.line_segment([tip, pos2(cx - wing, tip.y - wing)], stroke);
    painter.line_segment([tip, pos2(cx + wing, tip.y - wing)], stroke);
    painter.line_segment(
        [
            Pos2::new(rect.left() + 1.0, rect.bottom() - 1.0),
            Pos2::new(rect.right() - 1.0, rect.bottom() - 1.0),
        ],
        stroke,
    );
}

/// Crisp X close icon.
pub fn draw_close_x(painter: &egui::Painter, rect: Rect, color: Color32) {
    let stroke = Stroke::new(1.9_f32, color);
    let r = rect.shrink(rect.width() * 0.14);
    painter.line_segment([r.left_top(), r.right_bottom()], stroke);
    painter.line_segment([r.right_top(), r.left_bottom()], stroke);
}

/// Translucent overlay icon button used on the hover bar in mini-player mode.
pub fn overlay_icon_button(
    ui: &mut Ui,
    box_size: f32,
    tooltip: &str,
    draw: impl FnOnce(&egui::Painter, Rect, Color32),
) -> Response {
    let (rect, resp) = ui.allocate_exact_size(vec2(box_size, box_size), Sense::click());
    let bg = if resp.hovered() || resp.is_pointer_button_down_on() {
        Color32::from_rgba_unmultiplied(28, 28, 36, 235)
    } else {
        Color32::from_rgba_unmultiplied(15, 15, 18, 185)
    };
    ui.painter().rect_filled(rect, 7.0, bg);
    ui.painter().rect_stroke(
        rect,
        7.0,
        Stroke::new(1.0_f32, Color32::from_rgba_unmultiplied(255, 255, 255, 38)),
        egui::StrokeKind::Inside,
    );
    draw(
        ui.painter(),
        rect.shrink(box_size * 0.24),
        Color32::from_rgb(244, 244, 247),
    );
    if tooltip.is_empty() {
        resp
    } else {
        resp.on_hover_text(tooltip)
    }
}
