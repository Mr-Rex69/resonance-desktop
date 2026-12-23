/// Procedurally generate a crisp minimalist Resonance icon as RGBA pixels.
pub fn generate_rgba_icon(size: u32) -> Vec<u8> {
    let mut pixels = vec![0u8; (size * size * 4) as usize];
    let s = size as f32;
    let center = (s - 1.0) * 0.5;
    let corner_r = s * 0.24;

    for y in 0..size {
        for x in 0..size {
            let fx = x as f32 - center;
            let fy = y as f32 - center;

            // Signed distance to rounded square background.
            let half = s * 0.46;
            let qx = fx.abs() - (half - corner_r);
            let qy = fy.abs() - (half - corner_r);
            let dist_sq = qx.max(0.0).powi(2) + qy.max(0.0).powi(2);
            let sd_box = dist_sq.sqrt() + qx.max(qy).min(0.0) - corner_r;

            let bg_alpha = (0.5 - sd_box).clamp(0.0, 1.0);
            if bg_alpha <= 0.0 {
                continue;
            }

            // Dark charcoal rounded square.
            let mut r = 20.0_f32;
            let mut g = 20.0_f32;
            let mut b = 26.0_f32;

            // Concentric emerald resonance rings + center dot.
            let dist = (fx * fx + fy * fy).sqrt();
            let dot_a = (s * 0.095 - dist + 0.5).clamp(0.0, 1.0);
            let ring1_a = (1.0 - ((dist - s * 0.21).abs() / (s * 0.042))).clamp(0.0, 1.0);
            let ring2_a = (1.0 - ((dist - s * 0.34).abs() / (s * 0.036))).clamp(0.0, 1.0) * 0.72;
            let glyph_a = dot_a.max(ring1_a).max(ring2_a);

            if glyph_a > 0.0 {
                // #34D399 emerald
                r = r * (1.0 - glyph_a) + 52.0 * glyph_a;
                g = g * (1.0 - glyph_a) + 211.0 * glyph_a;
                b = b * (1.0 - glyph_a) + 153.0 * glyph_a;
            }

            let idx = ((y * size + x) * 4) as usize;
            pixels[idx] = r.round().clamp(0.0, 255.0) as u8;
            pixels[idx + 1] = g.round().clamp(0.0, 255.0) as u8;
            pixels[idx + 2] = b.round().clamp(0.0, 255.0) as u8;
            pixels[idx + 3] = (bg_alpha * 255.0).round().clamp(0.0, 255.0) as u8;
        }
    }
    pixels
}

pub fn window_icon() -> egui::IconData {
    let size = 64;
    egui::IconData {
        rgba: generate_rgba_icon(size),
        width: size,
        height: size,
    }
}
