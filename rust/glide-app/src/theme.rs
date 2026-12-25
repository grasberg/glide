//! Glide's visual design system, matching `design/tokens.json` and `assets/icon.svg`.
//!
//! Uses native Windows `Segoe UI` & `Segoe UI Semibold` fonts, flat sea-ink surfaces,
//! custom 24px-grid vector icons (zero emoji), smooth filled sea-swell audio waveform,
//! rotating beacon spinner, starboard-green pill switches, and nautical chart backdrop.

use egui::{
    vec2, Align2, Color32, CornerRadius, FontData, FontDefinitions, FontFamily, FontId, Painter,
    Pos2, Rect, Response, Sense, Shape, Stroke, Style, TextStyle, Ui, Vec2, Visuals,
};
use std::sync::Arc;

// --- Exact sea-ink & signal palette from design/tokens.json ---
#[allow(dead_code)]
pub const SURFACE_TOP: Color32 = Color32::from_rgb(17, 51, 63); // #11333f
#[allow(dead_code)]
pub const SURFACE_SOLID: Color32 = Color32::from_rgb(16, 49, 61); // #10313d
pub const SURFACE_CARD: Color32 = Color32::from_rgb(13, 41, 51); // subtle recessed card
pub const WELL: Color32 = Color32::from_rgb(6, 22, 28); // #06161c
pub const LINE: Color32 = Color32::from_rgba_premultiplied(33, 33, 33, 33); // #ffffff21
pub const FILL: Color32 = Color32::from_rgba_premultiplied(23, 23, 23, 23); // #ffffff17
pub const FILL_HOVER: Color32 = Color32::from_rgba_premultiplied(43, 43, 43, 43); // #ffffff2b
pub const OUTLINE: Color32 = Color32::from_rgba_premultiplied(128, 128, 128, 128); // #ffffff80
pub const OFF: Color32 = Color32::from_rgb(96, 120, 128); // #607880 (>=3:1 against SURFACE_TOP)

pub const TEXT: Color32 = Color32::from_rgb(243, 245, 242); // #f3f5f2 fog white
pub const TEXT_2: Color32 = Color32::from_rgb(198, 214, 216); // #c6d6d8
pub const TEXT_3: Color32 = Color32::from_rgb(166, 200, 206); // #a6c8ce
pub const ON_LIGHT: Color32 = Color32::from_rgb(11, 32, 41); // #0b2029

pub const PRIMARY: Color32 = Color32::from_rgb(245, 197, 24); // #f5c518 signal yellow
pub const KEY_FACE: Color32 = Color32::from_rgb(232, 238, 235); // #e8eeeb main button hover
pub const ACCENT: Color32 = Color32::from_rgb(19, 122, 80); // #137a50 starboard green
pub const SEA: Color32 = Color32::from_rgb(43, 143, 174); // #2b8fae mic & voice
pub const BEACON: Color32 = Color32::from_rgb(95, 211, 194); // #5fd3c2 working/listening
pub const OK: Color32 = Color32::from_rgb(98, 214, 157); // #62d69d
#[allow(dead_code)]
pub const WARN: Color32 = Color32::from_rgb(255, 175, 69); // #ffaf45
pub const PORT: Color32 = Color32::from_rgb(211, 38, 31); // #d3261f Stop square
pub const STOP: Color32 = Color32::from_rgb(255, 122, 107); // #ff7a6b
#[allow(dead_code)]
pub const STARBOARD: Color32 = Color32::from_rgb(30, 138, 76); // #1e8a4c

// --- Windows 11 radii from design/tokens.json ---
pub const RADIUS_SHEET: u8 = 8;
pub const RADIUS_CARD: u8 = 6;
pub const RADIUS_TILE: u8 = 6;
pub const RADIUS_CONTROL: u8 = 4;

pub fn semibold_family() -> FontFamily {
    FontFamily::Name("semibold".into())
}

pub fn font_regular(size: f32) -> FontId {
    FontId::new(size, FontFamily::Proportional)
}

pub fn font_semibold(size: f32) -> FontId {
    FontId::new(size, semibold_family())
}

pub fn font_mono(size: f32) -> FontId {
    FontId::new(size, FontFamily::Monospace)
}

pub fn apply_theme(ctx: &egui::Context) {
    install_windows_fonts(ctx);
    // Glide is always sea ink. Without this, egui uses its light colors when
    // Windows is light, and what people type becomes unreadable.
    ctx.set_theme(egui::Theme::Dark);

    let mut style = Style::default();
    let mut visuals = Visuals::dark();

    visuals.window_fill = SURFACE_TOP;
    visuals.panel_fill = SURFACE_TOP;
    visuals.faint_bg_color = SURFACE_CARD;
    visuals.extreme_bg_color = WELL;
    // Not an override: that would make hints look like typed text.
    visuals.widgets.open.fg_stroke = Stroke::new(1.0_f32, TEXT);

    visuals.window_corner_radius = CornerRadius::same(RADIUS_SHEET);
    visuals.menu_corner_radius = CornerRadius::same(RADIUS_TILE);
    visuals.window_stroke = Stroke::new(1.0_f32, LINE);

    visuals.widgets.noninteractive.bg_fill = Color32::TRANSPARENT;
    visuals.widgets.noninteractive.fg_stroke = Stroke::new(1.0_f32, TEXT);
    visuals.widgets.noninteractive.bg_stroke = Stroke::NONE;
    visuals.widgets.noninteractive.corner_radius = CornerRadius::same(RADIUS_CONTROL);

    visuals.widgets.inactive.bg_fill = FILL;
    visuals.widgets.inactive.weak_bg_fill = FILL;
    visuals.widgets.inactive.fg_stroke = Stroke::new(1.0_f32, TEXT);
    visuals.widgets.inactive.bg_stroke = Stroke::NONE;
    visuals.widgets.inactive.corner_radius = CornerRadius::same(RADIUS_CONTROL);

    visuals.widgets.hovered.bg_fill = FILL_HOVER;
    visuals.widgets.hovered.weak_bg_fill = FILL_HOVER;
    visuals.widgets.hovered.fg_stroke = Stroke::new(1.0_f32, TEXT);
    visuals.widgets.hovered.bg_stroke = Stroke::NONE;
    visuals.widgets.hovered.corner_radius = CornerRadius::same(RADIUS_CONTROL);

    visuals.widgets.active.bg_fill = FILL_HOVER;
    visuals.widgets.active.fg_stroke = Stroke::new(1.0_f32, TEXT);
    visuals.widgets.active.bg_stroke = Stroke::new(1.5_f32, PRIMARY);
    visuals.widgets.active.corner_radius = CornerRadius::same(RADIUS_CONTROL);

    visuals.selection.bg_fill = Color32::from_rgba_unmultiplied(43, 143, 174, 130);
    visuals.selection.stroke = Stroke::new(1.5_f32, BEACON);

    style.visuals = visuals;
    style.spacing.item_spacing = vec2(8.0, 6.0);
    style.spacing.button_padding = vec2(12.0, 7.0);
    style.spacing.interact_size.y = 30.0;

    // Type scale
    style.text_styles.insert(TextStyle::Small, font_regular(13.0));
    style.text_styles.insert(TextStyle::Body, font_regular(14.5));
    style.text_styles.insert(TextStyle::Button, font_semibold(14.0));
    style.text_styles.insert(TextStyle::Heading, font_semibold(17.0));
    style.text_styles.insert(TextStyle::Monospace, font_mono(13.5));

    ctx.set_style(style);
}

fn install_windows_fonts(ctx: &egui::Context) {
    let mut fonts = FontDefinitions::default();
    let win_dir = std::env::var_os("WINDIR")
        .or_else(|| std::env::var_os("SystemRoot"))
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| std::path::PathBuf::from(r"C:\Windows"));
    let fonts_dir = win_dir.join("Fonts");

    let load = |name: &str| -> Option<Arc<FontData>> {
        std::fs::read(fonts_dir.join(name))
            .ok()
            .map(|b| Arc::new(FontData::from_owned(b)))
    };

    if let Some(regular) = load("segoeui.ttf") {
        fonts.font_data.insert("segoe_ui".into(), regular);
        fonts
            .families
            .entry(FontFamily::Proportional)
            .or_default()
            .insert(0, "segoe_ui".into());
    }

    if let Some(semibold) = load("seguisb.ttf") {
        fonts.font_data.insert("segoe_ui_sb".into(), semibold);
        let mut sb_list = vec!["segoe_ui_sb".to_string()];
        if fonts.font_data.contains_key("segoe_ui") {
            sb_list.push("segoe_ui".to_string());
        }
        sb_list.extend(
            fonts
                .families
                .get(&FontFamily::Proportional)
                .cloned()
                .unwrap_or_default(),
        );
        fonts.families.insert(semibold_family(), sb_list);
    } else {
        let fallback = fonts
            .families
            .get(&FontFamily::Proportional)
            .cloned()
            .unwrap_or_default();
        fonts.families.insert(semibold_family(), fallback);
    }

    if let Some(mono) = load("consola.ttf") {
        fonts.font_data.insert("consolas".into(), mono);
        fonts
            .families
            .entry(FontFamily::Monospace)
            .or_default()
            .insert(0, "consolas".into());
    }

    ctx.set_fonts(fonts);
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WaveMode {
    Idle,
    Listening,
    Thinking,
    Speaking,
    Acting,
}

// ============================================================================
// Crisp Vector Icons (matching assets/icon.svg, on a 24px / 1.8px grid)
// ============================================================================

/// Draw the exact Glide sailboat logo (`assets/icon.svg`) inside `rect`.
pub fn draw_sail_logo(painter: &Painter, rect: Rect) {
    let s = rect.width().min(rect.height()) / 128.0;
    let ox = rect.center().x - 64.0 * s;
    let oy = rect.center().y - 64.0 * s;
    let pt = |x: f32, y: f32| Pos2::new(ox + x * s, oy + y * s);

    // Fog-white mainsail (right): curved outer edge from (66,18) to (100,94)
    let mut main_pts = vec![pt(66.0, 94.0), pt(66.0, 18.0)];
    for i in 1..=8 {
        let t = i as f32 / 8.0;
        let x = 66.0 + 34.0 * t + (t * (1.0 - t) * 8.0);
        let y = 18.0 + 76.0 * t - (t * (1.0 - t) * 10.0);
        main_pts.push(pt(x, y));
    }
    painter.add(Shape::convex_polygon(main_pts, TEXT, Stroke::NONE));

    // Signal-yellow jib (left): curved outer edge from (59,30) to (30,94)
    let mut jib_pts = vec![pt(59.0, 94.0)];
    for i in 0..=8 {
        let t = i as f32 / 8.0;
        let x = 30.0 + 29.0 * t - (t * (1.0 - t) * 7.0);
        let y = 94.0 - 64.0 * t - (t * (1.0 - t) * 6.0);
        jib_pts.push(pt(x, y));
    }
    painter.add(Shape::convex_polygon(jib_pts, PRIMARY, Stroke::NONE));

    // Sea-blue swell wave underneath
    let mut wave = Vec::with_capacity(17);
    for i in 0..=16 {
        let t = i as f32 / 16.0;
        let x = 22.0 + 84.0 * t;
        let y = 107.0 - (t * std::f32::consts::TAU).sin() * 4.5;
        wave.push(pt(x, y));
    }
    painter.add(Shape::line(wave, Stroke::new((7.0 * s).max(1.6_f32), SEA)));
}

/// The microphone with a line over it, for one that is off. `behind` is the color it lies on.
pub fn draw_mic_off_icon(painter: &Painter, center: Pos2, size: f32, color: Color32, behind: Color32) {
    draw_mic_icon(painter, center, size, color);
    let arm = vec2(7.5, 7.5) * (size / 24.0);
    let line = [center - arm, center + arm];
    painter.line_segment(line, Stroke::new(4.5_f32, behind));
    painter.line_segment(line, Stroke::new(1.6_f32, color));
}

/// Crisp vector microphone icon centered in `rect`.
pub fn draw_mic_icon(painter: &Painter, center: Pos2, size: f32, color: Color32) {
    let u = size / 24.0;
    let stroke = Stroke::new((1.8 * u).max(1.3_f32), color);
    // Capsule
    let cap = Rect::from_center_size(
        Pos2::new(center.x, center.y - 2.5 * u),
        vec2(6.5 * u, 10.5 * u),
    );
    painter.rect_stroke(
        cap,
        CornerRadius::same((3.3 * u).round() as u8),
        stroke,
        egui::StrokeKind::Middle,
    );
    // Cradle arc
    let mut arc = Vec::with_capacity(13);
    for i in 0..=12 {
        let a = std::f32::consts::PI * (i as f32 / 12.0); // 0..PI (bottom half)
        arc.push(Pos2::new(
            center.x + a.cos() * 6.2 * u,
            center.y - 1.5 * u + a.sin() * 6.2 * u,
        ));
    }
    painter.add(Shape::line(arc, stroke));
    // Stem + base
    painter.line_segment(
        [
            Pos2::new(center.x, center.y + 4.7 * u),
            Pos2::new(center.x, center.y + 8.5 * u),
        ],
        stroke,
    );
    painter.line_segment(
        [
            Pos2::new(center.x - 3.6 * u, center.y + 8.5 * u),
            Pos2::new(center.x + 3.6 * u, center.y + 8.5 * u),
        ],
        stroke,
    );
}

/// Crisp vector 2-line sliders icon (settings button in bar).
pub fn draw_sliders_icon(painter: &Painter, center: Pos2, size: f32, color: Color32) {
    let u = size / 24.0;
    let stroke = Stroke::new((1.7 * u).max(1.3_f32), color);
    let y1 = center.y - 3.2 * u;
    let y2 = center.y + 3.2 * u;
    let left = center.x - 6.5 * u;
    let right = center.x + 6.5 * u;
    let k1 = center.x - 2.0 * u;
    let k2 = center.x + 2.2 * u;
    painter.line_segment([Pos2::new(left, y1), Pos2::new(right, y1)], stroke);
    painter.line_segment([Pos2::new(left, y2), Pos2::new(right, y2)], stroke);
    painter.circle_filled(Pos2::new(k1, y1), 2.3 * u, SURFACE_TOP);
    painter.circle_stroke(Pos2::new(k1, y1), 2.3 * u, stroke);
    painter.circle_filled(Pos2::new(k2, y2), 2.3 * u, SURFACE_TOP);
    painter.circle_stroke(Pos2::new(k2, y2), 2.3 * u, stroke);
}

/// Crisp vector `×` close icon.
pub fn draw_close_icon(painter: &Painter, center: Pos2, size: f32, color: Color32) {
    let r = size * 0.24;
    let stroke = Stroke::new(1.7_f32, color);
    painter.line_segment(
        [Pos2::new(center.x - r, center.y - r), Pos2::new(center.x + r, center.y + r)],
        stroke,
    );
    painter.line_segment(
        [Pos2::new(center.x + r, center.y - r), Pos2::new(center.x - r, center.y + r)],
        stroke,
    );
}

/// Crisp vector chevron `>` or `<`.
pub fn draw_chevron(painter: &Painter, center: Pos2, right: bool, color: Color32) {
    let dir = if right { 1.0 } else { -1.0 };
    let dx = 3.2 * dir;
    let dy = 4.8;
    let stroke = Stroke::new(1.6_f32, color);
    let pts = vec![
        Pos2::new(center.x - dx, center.y - dy),
        Pos2::new(center.x + dx, center.y),
        Pos2::new(center.x - dx, center.y + dy),
    ];
    painter.add(Shape::line(pts, stroke));
}

/// Draw the smooth filled sea-swell audio silhouette.
pub fn draw_sea_swell(painter: &Painter, rect: Rect, time: f64, level: f32, active: bool) {
    let base_y = rect.bottom() - 2.0;
    let max_h = (rect.height() - 4.0).max(4.0);
    let w = rect.width().max(1.0);
    let amp = if active {
        (0.28 + level * 0.72).clamp(0.25, 1.0)
    } else {
        0.18
    };
    let steps = 40usize;

    // Back translucent teal swell
    let mut back_pts = Vec::with_capacity(steps + 3);
    back_pts.push(Pos2::new(rect.left(), base_y));
    for i in 0..=steps {
        let t = i as f32 / steps as f32;
        let x = rect.left() + t * w;
        let drift = 0.50 + 0.14 * ((time as f32 * 1.9).sin());
        let d = (t - drift) * 3.8;
        let bell = (-d * d).exp();
        let ripple = 1.0 + 0.15 * ((t * std::f32::consts::TAU * 2.0 - time as f32 * 4.5).sin());
        let h = bell * ripple * amp * max_h * 0.92;
        back_pts.push(Pos2::new(x, base_y - h));
    }
    back_pts.push(Pos2::new(rect.right(), base_y));

    // Front crisp fog-white sea swell
    let mut front_pts = Vec::with_capacity(steps + 3);
    front_pts.push(Pos2::new(rect.left(), base_y));
    for i in 0..=steps {
        let t = i as f32 / steps as f32;
        let x = rect.left() + t * w;
        let center = 0.52 + 0.08 * ((time as f32 * 2.4 + 0.9).sin());
        let d = (t - center) * 4.6;
        let bell = (-d * d).exp();
        let h = bell * amp * max_h;
        front_pts.push(Pos2::new(x, base_y - h));
    }
    front_pts.push(Pos2::new(rect.right(), base_y));
    // Fill via vertical strips so concave Gaussian bell renders cleanly without polygon artifacts
    let fill_col = Color32::from_rgba_unmultiplied(243, 245, 242, 235);
    let back_col = Color32::from_rgba_unmultiplied(43, 143, 174, 120);
    for i in 0..steps {
        let b0 = back_pts[i + 1];
        let b1 = back_pts[i + 2];
        painter.add(Shape::convex_polygon(
            vec![
                Pos2::new(b0.x, base_y),
                b0,
                b1,
                Pos2::new(b1.x, base_y),
            ],
            back_col,
            Stroke::NONE,
        ));
        let f0 = front_pts[i + 1];
        let f1 = front_pts[i + 2];
        painter.add(Shape::convex_polygon(
            vec![
                Pos2::new(f0.x, base_y),
                f0,
                f1,
                Pos2::new(f1.x, base_y),
            ],
            fill_col,
            Stroke::NONE,
        ));
    }
    // Crisp horizon baseline
    painter.line_segment(
        [Pos2::new(rect.left(), base_y), Pos2::new(rect.right(), base_y)],
        Stroke::new(1.0_f32, Color32::from_rgba_unmultiplied(95, 211, 194, 120)),
    );
}

/// Draw the rotating beacon-teal (`#5fd3c2`) working arc spinner.
pub fn draw_beacon_spinner(painter: &Painter, center: Pos2, radius: f32, time: f64) {
    painter.circle_stroke(
        center,
        radius,
        Stroke::new(2.2_f32, Color32::from_rgba_unmultiplied(255, 255, 255, 28)),
    );
    let start = (time as f32 * 3.8) % std::f32::consts::TAU;
    let sweep = std::f32::consts::TAU * 0.68;
    let segs = 20usize;
    let mut pts = Vec::with_capacity(segs + 1);
    for i in 0..=segs {
        let a = start + sweep * (i as f32 / segs as f32);
        pts.push(Pos2::new(center.x + a.cos() * radius, center.y + a.sin() * radius));
    }
    painter.add(Shape::line(pts, Stroke::new(2.4_f32, BEACON)));
}

/// Draw smooth organic Swedish archipelago depth contours for Welcome & Setup.
pub fn draw_sea_chart_bg(painter: &Painter, rect: Rect) {
    painter.rect_filled(
        rect,
        CornerRadius::same(RADIUS_SHEET),
        Color32::from_rgb(12, 39, 49),
    );

    let w = rect.width();
    let h = rect.height();
    let p = |fx: f32, fy: f32| Pos2::new(rect.left() + fx * w, rect.top() + fy * h);

    // Helper: smooth organic closed bathymetric contour loop (36 segments)
    let draw_contour = |cx: f32, cy: f32, rx: f32, ry: f32, seed: f32, stroke: Stroke| {
        let n = 40usize;
        let mut pts = Vec::with_capacity(n + 1);
        for i in 0..=n {
            let a = (i as f32 / n as f32) * std::f32::consts::TAU;
            let wobble = 1.0
                + 0.19 * (2.0 * a + seed).sin()
                + 0.13 * (3.0 * a - seed * 1.7).cos()
                + 0.08 * (5.0 * a + seed * 0.6).sin();
            let fx = cx + a.cos() * rx * wobble;
            let fy = cy + a.sin() * ry * wobble;
            pts.push(p(fx.clamp(0.0, 1.0), fy.clamp(0.0, 1.0)));
        }
        painter.add(Shape::line(pts, stroke));
    };

    let outer = Stroke::new(1.0_f32, Color32::from_rgba_unmultiplied(64, 152, 174, 48));
    let mid = Stroke::new(1.0_f32, Color32::from_rgba_unmultiplied(82, 176, 192, 62));
    let inner = Stroke::new(1.1_f32, Color32::from_rgba_unmultiplied(120, 200, 208, 72));

    // Archipelago cluster top-right (Furusundsleden feel)
    draw_contour(0.84, 0.22, 0.24, 0.26, 0.4, outer);
    draw_contour(0.85, 0.21, 0.17, 0.19, 0.5, mid);
    draw_contour(0.86, 0.20, 0.10, 0.12, 0.6, inner);

    // Archipelago shoals center-bottom
    draw_contour(0.41, 0.60, 0.18, 0.22, 2.1, outer);
    draw_contour(0.42, 0.59, 0.12, 0.15, 2.3, mid);
    draw_contour(0.42, 0.58, 0.06, 0.08, 2.4, inner);

    // Small northern skerry
    draw_contour(0.18, 0.20, 0.11, 0.13, 4.0, outer);
    draw_contour(0.18, 0.20, 0.06, 0.07, 4.2, mid);

    // Dashed fairway track across the chart
    let fairway_stroke = Stroke::new(1.1_f32, Color32::from_rgba_unmultiplied(243, 245, 242, 52));
    let mut t = 0.04_f32;
    while t < 0.88 {
        let a = p(0.24 + t * 0.58, 0.03 + t * 0.56);
        let b = p(0.24 + (t + 0.016) * 0.58, 0.03 + (t + 0.016) * 0.56);
        painter.line_segment([a, b], fairway_stroke);
        t += 0.032;
    }

    // Left vertical fairway track with cardinal diamond
    let mut ty = 0.18_f32;
    while ty < 0.84 {
        painter.line_segment([p(0.06, ty), p(0.06, (ty + 0.014).min(0.84))], fairway_stroke);
        ty += 0.028;
    }

    // Small nautical marks: starboard green triangle, port red squares, yellow cardinal diamond
    let tri_c = p(0.52, 0.22);
    painter.add(Shape::convex_polygon(
        vec![
            Pos2::new(tri_c.x, tri_c.y - 5.0),
            Pos2::new(tri_c.x + 4.5, tri_c.y + 4.0),
            Pos2::new(tri_c.x - 4.5, tri_c.y + 4.0),
        ],
        Color32::from_rgba_unmultiplied(30, 138, 76, 175),
        Stroke::new(1.0_f32, OK),
    ));

    for &(rx, ry) in &[(0.40_f32, 0.06_f32), (0.66_f32, 0.27_f32)] {
        painter.rect_filled(
            Rect::from_center_size(p(rx, ry), vec2(7.0, 9.0)),
            CornerRadius::same(1),
            Color32::from_rgba_unmultiplied(211, 38, 31, 175),
        );
    }

    let card_c = p(0.06, 0.26);
    painter.add(Shape::convex_polygon(
        vec![
            Pos2::new(card_c.x, card_c.y - 5.5),
            Pos2::new(card_c.x + 5.5, card_c.y),
            Pos2::new(card_c.x, card_c.y + 5.5),
            Pos2::new(card_c.x - 5.5, card_c.y),
        ],
        PRIMARY,
        Stroke::NONE,
    ));
}

// ============================================================================
// Reusable Pixel-Faithful Glide Controls
// ============================================================================

/// Circular 30×30 icon button (`SEA` for mic, `FILL` for sliders & close).
pub fn circle_button(
    ui: &mut Ui,
    size: f32,
    fill: Color32,
    hover_fill: Color32,
    tooltip: &str,
    paint_icon: impl FnOnce(&Painter, Pos2),
) -> Response {
    let (rect, resp) = ui.allocate_exact_size(vec2(size, size), Sense::click());
    let bg = if resp.hovered() { hover_fill } else { fill };
    ui.painter().circle_filled(rect.center(), size * 0.5, bg);
    if resp.has_focus() {
        ui.painter()
            .circle_stroke(rect.center(), size * 0.5 + 2.0, Stroke::new(2.0_f32, PRIMARY));
    }
    paint_icon(ui.painter(), rect.center());
    resp.widget_info(|| egui::WidgetInfo::labeled(egui::WidgetType::Button, true, tooltip));
    resp.on_hover_text(tooltip)
}

/// Iconic port-red (`#d3261f`) rounded square Stop button (30×30, radius 4px, white centered square).
pub fn stop_square_button(ui: &mut Ui, tooltip: &str) -> Response {
    let (rect, resp) = ui.allocate_exact_size(vec2(30.0, 30.0), Sense::click());
    let bg = if resp.hovered() {
        Color32::from_rgb(228, 52, 45)
    } else {
        PORT
    };
    ui.painter()
        .rect_filled(rect, CornerRadius::same(RADIUS_CONTROL), bg);
    ui.painter().rect_filled(
        Rect::from_center_size(rect.center(), vec2(8.0, 8.0)),
        CornerRadius::same(1),
        TEXT,
    );
    resp.widget_info(|| egui::WidgetInfo::labeled(egui::WidgetType::Button, true, tooltip));
    resp.on_hover_text(tooltip)
}

/// A button is never narrower than its text, whatever the language.
fn fit(ui: &Ui, label: &str, size: Vec2) -> Vec2 {
    let text = ui.painter().layout_no_wrap(label.to_string(), font_semibold(14.5), TEXT);
    vec2(size.x.max(text.size().x + 20.0), size.y)
}

/// One line of text that ends in … when it doesn't fit.
pub fn text_line(painter: &Painter, pos: Pos2, align: Align2, text: &str, font: FontId, color: Color32, width: f32) {
    let mut job = egui::text::LayoutJob::simple_singleline(text.to_string(), font, color);
    job.wrap = egui::text::TextWrapping {
        max_width: width.max(1.0),
        max_rows: 1,
        break_anywhere: true,
        ..Default::default()
    };
    let galley = painter.layout_job(job);
    let rect = align.anchor_size(pos, galley.size());
    painter.galley(rect.min, galley, color);
}

/// Signal-yellow primary action button (`#f5c518` with `#0b2029` text, Rule 1).
pub fn primary_button(ui: &mut Ui, label: &str, size: Vec2, enabled: bool) -> Response {
    let size = fit(ui, label, size);
    let (rect, resp) = ui.allocate_exact_size(
        size,
        if enabled { Sense::click() } else { Sense::hover() },
    );
    let bg = if !enabled {
        OFF
    } else if resp.hovered() {
        KEY_FACE
    } else {
        PRIMARY
    };
    let fg = if enabled { ON_LIGHT } else { TEXT_3 };
    ui.painter()
        .rect_filled(rect, CornerRadius::same(RADIUS_CONTROL), bg);
    if resp.has_focus() {
        ui.painter().rect_stroke(
            rect.expand(1.5),
            CornerRadius::same(RADIUS_CONTROL),
            Stroke::new(2.0_f32, BEACON),
            egui::StrokeKind::Outside,
        );
    }
    ui.painter().text(
        rect.center(),
        Align2::CENTER_CENTER,
        label,
        font_semibold(14.5),
        fg,
    );
    resp.widget_info(|| egui::WidgetInfo::labeled(egui::WidgetType::Button, enabled, label));
    resp
}

/// Quiet secondary button (`#ffffff17`, hover `#ffffff2b`, fog-white text).
pub fn quiet_button(ui: &mut Ui, label: &str, size: Vec2) -> Response {
    let size = fit(ui, label, size);
    let (rect, resp) = ui.allocate_exact_size(size, Sense::click());
    let bg = if resp.hovered() { FILL_HOVER } else { FILL };
    ui.painter()
        .rect_filled(rect, CornerRadius::same(RADIUS_CONTROL), bg);
    if resp.has_focus() {
        ui.painter().rect_stroke(
            rect.expand(1.5),
            CornerRadius::same(RADIUS_CONTROL),
            Stroke::new(2.0_f32, BEACON),
            egui::StrokeKind::Outside,
        );
    }
    ui.painter().text(
        rect.center(),
        Align2::CENTER_CENTER,
        label,
        font_semibold(14.5),
        TEXT,
    );
    resp.widget_info(|| egui::WidgetInfo::labeled(egui::WidgetType::Button, true, label));
    resp
}

/// Crisp underlined hyperlink button (`BEACON` -> `TEXT` on hover) with URL tooltip.
pub fn link_button(ui: &mut Ui, label: &str, url: &str) -> Response {
    let resp = ui
        .add(
            egui::Label::new(
                egui::RichText::new(label)
                    .color(BEACON)
                    .font(font_semibold(13.0))
                    .underline(),
            )
            .sense(Sense::click()),
        )
        .on_hover_cursor(egui::CursorIcon::PointingHand)
        .on_hover_text(url);
    if resp.hovered() {
        let line_y = resp.rect.bottom() - 1.0;
        ui.painter().line_segment(
            [
                Pos2::new(resp.rect.left(), line_y),
                Pos2::new(resp.rect.right(), line_y),
            ],
            Stroke::new(1.0_f32, TEXT),
        );
    }
    resp
}

/// Starboard-green pill toggle switch (42×24).
pub fn draw_pill_switch(painter: &Painter, rect: Rect, on: bool) {
    let r = rect.height() * 0.5;
    let bg = if on { ACCENT } else { OFF };
    painter.rect_filled(rect, CornerRadius::same(r.round() as u8), bg);
    let thumb_r = r - 3.0;
    let cx = if on {
        rect.right() - r
    } else {
        rect.left() + r
    };
    painter.circle_filled(Pos2::new(cx, rect.center().y), thumb_r, TEXT);
}

/// Full-width clickable settings navigation row (Rule 8: whole row is a button).
pub fn settings_nav_row(
    ui: &mut Ui,
    title: &str,
    subtitle: Option<&str>,
    right_label: Option<&str>,
) -> Response {
    let h = if subtitle.is_some() { 54.0 } else { 44.0 };
    let (rect, resp) = ui.allocate_exact_size(vec2(ui.available_width(), h), Sense::click());
    if resp.hovered() {
        ui.painter()
            .rect_filled(rect, CornerRadius::same(RADIUS_CONTROL), FILL);
    }
    let left_x = rect.left() + 16.0;
    if let Some(sub) = subtitle {
        ui.painter().text(
            Pos2::new(left_x, rect.top() + 10.0),
            Align2::LEFT_TOP,
            title,
            font_semibold(14.5),
            TEXT,
        );
        text_line(
            ui.painter(),
            Pos2::new(left_x, rect.top() + 30.0),
            Align2::LEFT_TOP,
            sub,
            font_regular(13.0),
            TEXT_2,
            rect.right() - 36.0 - left_x,
        );
    } else {
        ui.painter().text(
            Pos2::new(left_x, rect.center().y),
            Align2::LEFT_CENTER,
            title,
            font_semibold(14.5),
            TEXT,
        );
    }
    if let Some(rl) = right_label {
        ui.painter().text(
            Pos2::new(rect.right() - 32.0, rect.center().y),
            Align2::RIGHT_CENTER,
            rl,
            font_regular(13.5),
            TEXT_2,
        );
    }
    draw_chevron(ui.painter(), Pos2::new(rect.right() - 18.0, rect.center().y), true, TEXT_3);
    // Hairline bottom divider
    ui.painter().line_segment(
        [
            Pos2::new(rect.left() + 16.0, rect.bottom()),
            Pos2::new(rect.right() - 16.0, rect.bottom()),
        ],
        Stroke::new(1.0_f32, LINE),
    );
    resp.widget_info(|| egui::WidgetInfo::labeled(egui::WidgetType::Button, true, title));
    resp
}

/// Full-width clickable toggle switch row (Rule 8: clicking anywhere on the row toggles).
pub fn settings_toggle_row(
    ui: &mut Ui,
    title: &str,
    subtitle: Option<&str>,
    value: &mut bool,
) -> bool {
    let h = if subtitle.is_some() { 54.0 } else { 44.0 };
    let (rect, resp) = ui.allocate_exact_size(vec2(ui.available_width(), h), Sense::click());
    if resp.hovered() {
        ui.painter()
            .rect_filled(rect, CornerRadius::same(RADIUS_CONTROL), FILL);
    }
    let clicked = resp.clicked();
    if clicked {
        *value = !*value;
    }
    let on = *value;
    resp.widget_info(|| egui::WidgetInfo::selected(egui::WidgetType::Checkbox, true, on, title));
    let left_x = rect.left() + 16.0;
    if let Some(sub) = subtitle {
        ui.painter().text(
            Pos2::new(left_x, rect.top() + 10.0),
            Align2::LEFT_TOP,
            title,
            font_semibold(14.5),
            TEXT,
        );
        text_line(
            ui.painter(),
            Pos2::new(left_x, rect.top() + 30.0),
            Align2::LEFT_TOP,
            sub,
            font_regular(13.0),
            TEXT_2,
            rect.right() - 68.0 - left_x,
        );
    } else {
        ui.painter().text(
            Pos2::new(left_x, rect.center().y),
            Align2::LEFT_CENTER,
            title,
            font_semibold(14.5),
            TEXT,
        );
    }
    let sw_rect = Rect::from_center_size(
        Pos2::new(rect.right() - 37.0, rect.center().y),
        vec2(42.0, 24.0),
    );
    draw_pill_switch(ui.painter(), sw_rect, *value);
    ui.painter().line_segment(
        [
            Pos2::new(rect.left() + 16.0, rect.bottom()),
            Pos2::new(rect.right() - 16.0, rect.bottom()),
        ],
        Stroke::new(1.0_f32, LINE),
    );
    clicked
}

/// How high a row is where someone chooses one of several things.
pub const CHOICE_H: f32 = 52.0;

/// Radio selection row.
pub fn radio_choice_row(
    ui: &mut Ui,
    selected: bool,
    title: &str,
    subtitle: &str,
    badge: Option<&str>,
) -> Response {
    let (rect, resp) = ui.allocate_exact_size(vec2(ui.available_width(), CHOICE_H), Sense::click());
    if resp.hovered() {
        ui.painter()
            .rect_filled(rect, CornerRadius::same(RADIUS_TILE), FILL);
    }
    let dot_c = Pos2::new(rect.left() + 24.0, rect.center().y);
    if selected {
        ui.painter().circle_filled(dot_c, 9.0, TEXT);
        ui.painter().circle_filled(dot_c, 3.6, SURFACE_TOP);
    } else {
        ui.painter()
            .circle_stroke(dot_c, 8.5, Stroke::new(1.5_f32, OUTLINE));
    }
    let tx = rect.left() + 44.0;
    ui.painter().text(
        Pos2::new(tx, rect.top() + 8.0),
        Align2::LEFT_TOP,
        title,
        font_semibold(14.5),
        TEXT,
    );
    let badge_w = if badge.is_some() { 96.0 } else { 8.0 };
    text_line(
        ui.painter(),
        Pos2::new(tx, rect.top() + 28.0),
        Align2::LEFT_TOP,
        subtitle,
        font_regular(13.0),
        TEXT_2,
        rect.right() - badge_w - tx,
    );
    if let Some(b) = badge {
        let pill = Rect::from_center_size(
            Pos2::new(rect.right() - 50.0, rect.center().y),
            vec2(76.0, 24.0),
        );
        ui.painter()
            .rect_filled(pill, CornerRadius::same(RADIUS_CONTROL), FILL);
        ui.painter().text(
            pill.center(),
            Align2::CENTER_CENTER,
            b,
            font_semibold(13.0),
            TEXT,
        );
    }
    resp.widget_info(|| egui::WidgetInfo::selected(egui::WidgetType::RadioButton, true, selected, title));
    resp
}

/// Dark `WELL` segmented control (`Tray | Taskbar | Both`).
pub fn segmented_row(ui: &mut Ui, title: &str, options: &[&str], active: usize) -> Option<usize> {
    let (rect, _) = ui.allocate_exact_size(vec2(ui.available_width(), 48.0), Sense::hover());

    let widest = options
        .iter()
        .map(|o| ui.painter().layout_no_wrap(o.to_string(), font_semibold(13.0), TEXT).size().x)
        .fold(0.0_f32, f32::max);
    let max_seg_w = (rect.width() - 120.0).max(120.0);
    let seg_w = ((widest + 10.0) * options.len() as f32 + 6.0).max(192.0).min(max_seg_w);
    let seg_rect = Rect::from_min_size(
        Pos2::new(rect.right() - 16.0 - seg_w, rect.center().y - 15.0),
        vec2(seg_w, 30.0),
    );
    text_line(
        ui.painter(),
        Pos2::new(rect.left() + 16.0, rect.center().y),
        Align2::LEFT_CENTER,
        title,
        font_semibold(14.5),
        TEXT,
        (seg_rect.left() - rect.left() - 24.0).max(40.0),
    );
    ui.painter()
        .rect_filled(seg_rect, CornerRadius::same(RADIUS_TILE), WELL);

    let mut picked = None;
    let cell_w = (seg_w - 6.0) / (options.len().max(1) as f32);
    for (i, label) in options.iter().enumerate() {
        let cell = Rect::from_min_size(
            Pos2::new(seg_rect.left() + 3.0 + (i as f32) * cell_w, seg_rect.top() + 3.0),
            vec2(cell_w, 24.0),
        );
        let r = ui.interact(cell, ui.id().with(("seg", title, i)), Sense::click());
        if i == active {
            ui.painter()
                .rect_filled(cell, CornerRadius::same(RADIUS_CONTROL), FILL_HOVER);
        } else if r.hovered() {
            ui.painter()
                .rect_filled(cell, CornerRadius::same(RADIUS_CONTROL), FILL);
        }
        ui.painter().text(
            cell.center(),
            Align2::CENTER_CENTER,
            *label,
            if i == active {
                font_semibold(13.0)
            } else {
                font_regular(13.0)
            },
            if i == active { TEXT } else { TEXT_2 },
        );
        if r.clicked() {
            picked = Some(i);
        }
    }

    ui.painter().line_segment(
        [
            Pos2::new(rect.left() + 16.0, rect.bottom()),
            Pos2::new(rect.right() - 16.0, rect.bottom()),
        ],
        Stroke::new(1.0_f32, LINE),
    );
    picked
}

static ICON_PNG: &[u8] = include_bytes!("../../../assets/icon.png");

/// Decode embedded `assets/icon.png` into RGBA8 bytes + dimensions for window & tray icons.
pub fn decode_app_icon() -> Option<(Vec<u8>, u32, u32)> {
    let mut decoder = png::Decoder::new(ICON_PNG);
    decoder.set_transformations(png::Transformations::EXPAND | png::Transformations::STRIP_16);
    let mut reader = decoder.read_info().ok()?;
    let mut buf = vec![0u8; reader.output_buffer_size()];
    let info = reader.next_frame(&mut buf).ok()?;
    buf.truncate(info.buffer_size());

    let rgba = match info.color_type {
        png::ColorType::Rgba => buf,
        png::ColorType::Rgb => {
            let mut out = Vec::with_capacity((info.width * info.height * 4) as usize);
            for c in buf.as_chunks::<3>().0 {
                out.extend_from_slice(&[c[0], c[1], c[2], 255]);
            }
            out
        }
        png::ColorType::GrayscaleAlpha => {
            let mut out = Vec::with_capacity((info.width * info.height * 4) as usize);
            for c in buf.as_chunks::<2>().0 {
                out.extend_from_slice(&[c[0], c[0], c[0], c[1]]);
            }
            out
        }
        png::ColorType::Grayscale => {
            let mut out = Vec::with_capacity((info.width * info.height * 4) as usize);
            for &g in &buf {
                out.extend_from_slice(&[g, g, g, 255]);
            }
            out
        }
        _ => return None,
    };
    Some((rgba, info.width, info.height))
}
