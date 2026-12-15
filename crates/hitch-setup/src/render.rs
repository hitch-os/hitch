//! Software 2D renderer (`tiny-skia` + `ab_glyph`) for `hitch-setup`.
//!
//! Uses Hitch's Paper (Light) brand palette (`#F7F7F5` canvas, `#FFFFFF` card, `#18181B` ink,
//! `#0F766E` teal accent, `#E4E4E0` hairline border) and the exact vector `hitch` wordmark.

use std::path::Path;

use ab_glyph::{Font, FontVec, PxScale, ScaleFont};
use anyhow::{Context, Result};
use tiny_skia::{Color, FillRule, Paint, PathBuilder, Pixmap, Rect as SkRect, Stroke, Transform};

use crate::state::{Field, FormState, HitRegions, Rect};

// Brand palette (from assets/brand/README.md)
const PAPER: [u8; 4] = [0xF7, 0xF7, 0xF5, 0xFF];
const CARD_BG: [u8; 4] = [0xFF, 0xFF, 0xFF, 0xFF];
const BORDER: [u8; 4] = [0xE4, 0xE4, 0xE0, 0xFF];
const INPUT_BORDER: [u8; 4] = [0xD4, 0xD4, 0xD0, 0xFF];
const INK: [u8; 4] = [0x18, 0x18, 0x1B, 0xFF];
const LABEL: [u8; 4] = [0x3F, 0x3F, 0x46, 0xFF];
const MUTED: [u8; 4] = [0x71, 0x71, 0x7A, 0xFF];
const PLACEHOLDER: [u8; 4] = [0xA1, 0xA1, 0xAA, 0xFF];
const PILL_BG: [u8; 4] = [0xF4, 0xF4, 0xF1, 0xFF];
const PILL_TEXT: [u8; 4] = [0x52, 0x52, 0x5B, 0xFF];
const TEAL: [u8; 4] = [0x0F, 0x76, 0x6E, 0xFF];
const TEAL_SOFT: [u8; 4] = [0xE6, 0xF4, 0xF1, 0xFF];
const ERR_BG: [u8; 4] = [0xFE, 0xF2, 0xF2, 0xFF];
const ERR_BORDER: [u8; 4] = [0xFE, 0xCA, 0xCA, 0xFF];
const ERR_TEXT: [u8; 4] = [0xB9, 0x1C, 0x1C, 0xFF];
const WHITE: [u8; 4] = [0xFF, 0xFF, 0xFF, 0xFF];

pub struct Fonts {
    pub regular: FontVec,
    pub bold: Option<FontVec>,
}

impl Fonts {
    pub fn bold_or_regular(&self) -> &FontVec {
        self.bold.as_ref().unwrap_or(&self.regular)
    }

    /// Load a clean sans-serif font from the installed OS (with bold if available).
    pub fn load_system() -> Result<Self> {
        let regular_candidates = [
            "/usr/share/fonts/truetype/inter/Inter-Regular.ttf",
            "/usr/share/fonts/inter/Inter-Regular.ttf",
            "/usr/share/fonts/cantarell/Cantarell-Regular.otf",
            "/usr/share/fonts/truetype/ubuntu/Ubuntu-R.ttf",
            "/usr/share/fonts/truetype/ubuntu/UbuntuSans-Regular.ttf",
            "/usr/share/fonts/google-noto/NotoSans-Regular.ttf",
            "/usr/share/fonts/truetype/noto/NotoSans-Regular.ttf",
            "/usr/share/fonts/noto/NotoSans-Regular.ttf",
            "/usr/share/fonts/liberation-sans-fonts/LiberationSans-Regular.ttf",
            "/usr/share/fonts/liberation-sans/LiberationSans-Regular.ttf",
            "/usr/share/fonts/truetype/liberation/LiberationSans-Regular.ttf",
            "/usr/share/fonts/truetype/liberation2/LiberationSans-Regular.ttf",
            "/usr/share/fonts/dejavu-sans-fonts/DejaVuSans.ttf",
            "/usr/share/fonts/truetype/dejavu/DejaVuSans.ttf",
            "/usr/share/fonts/TTF/DejaVuSans.ttf",
            // Windows (for local tests / previews)
            "C:\\Windows\\Fonts\\segoeui.ttf",
            "C:\\Windows\\Fonts\\arial.ttf",
        ];
        let bold_candidates = [
            "/usr/share/fonts/truetype/inter/Inter-SemiBold.ttf",
            "/usr/share/fonts/truetype/inter/Inter-Bold.ttf",
            "/usr/share/fonts/inter/Inter-SemiBold.ttf",
            "/usr/share/fonts/cantarell/Cantarell-Bold.otf",
            "/usr/share/fonts/truetype/ubuntu/Ubuntu-B.ttf",
            "/usr/share/fonts/google-noto/NotoSans-Bold.ttf",
            "/usr/share/fonts/truetype/noto/NotoSans-Bold.ttf",
            "/usr/share/fonts/liberation-sans-fonts/LiberationSans-Bold.ttf",
            "/usr/share/fonts/liberation-sans/LiberationSans-Bold.ttf",
            "/usr/share/fonts/truetype/liberation/LiberationSans-Bold.ttf",
            "/usr/share/fonts/truetype/liberation2/LiberationSans-Bold.ttf",
            "/usr/share/fonts/dejavu-sans-fonts/DejaVuSans-Bold.ttf",
            "/usr/share/fonts/truetype/dejavu/DejaVuSans-Bold.ttf",
            "/usr/share/fonts/TTF/DejaVuSans-Bold.ttf",
            "C:\\Windows\\Fonts\\seguisb.ttf",
            "C:\\Windows\\Fonts\\arialbd.ttf",
        ];

        let regular = load_first(&regular_candidates)
            .or_else(|| find_any_ttf(Path::new("/usr/share/fonts")))
            .context("no usable sans-serif font found in /usr/share/fonts")?;
        let bold = load_first(&bold_candidates);
        Ok(Self { regular, bold })
    }
}

fn load_first(paths: &[&str]) -> Option<FontVec> {
    for p in paths {
        if let Ok(bytes) = std::fs::read(p)
            && let Ok(font) = FontVec::try_from_vec(bytes)
        {
            return Some(font);
        }
    }
    None
}

fn find_any_ttf(dir: &Path) -> Option<FontVec> {
    let entries = std::fs::read_dir(dir).ok()?;
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            if let Some(f) = find_any_ttf(&path) {
                return Some(f);
            }
        } else if let Some(ext) = path.extension().and_then(|e| e.to_str())
            && (ext.eq_ignore_ascii_case("ttf") || ext.eq_ignore_ascii_case("otf"))
            && let Ok(bytes) = std::fs::read(&path)
            && let Ok(font) = FontVec::try_from_vec(bytes)
        {
            return Some(font);
        }
    }
    None
}

fn color(rgba: [u8; 4]) -> Color {
    Color::from_rgba8(rgba[0], rgba[1], rgba[2], rgba[3])
}

/// Render the full setup screen into `pixmap` and return interactive hit regions (in pixels).
pub fn draw(
    pixmap: &mut Pixmap,
    fonts: &Fonts,
    state: &FormState,
    os_name: Option<&str>,
) -> HitRegions {
    let w = pixmap.width() as f32;
    let h = pixmap.height() as f32;

    // Scale cleanly for 768p, 1080p, 1440p, and 4K displays.
    let scale = (h / 820.0).clamp(0.85, 2.2);
    let s = |v: f32| v * scale;

    pixmap.fill(color(PAPER));

    let mut regions = HitRegions::default();

    let card_w = s(436.0).min(w - s(32.0));
    let pad_x = s(30.0);
    let pad_y = s(28.0);
    let inner_w = card_w - pad_x * 2.0;

    let card_h = if state.done.is_some() {
        s(240.0)
    } else {
        let base = s(555.0);
        if state.error.is_some() {
            base + s(48.0)
        } else {
            base
        }
    };

    let card_x = ((w - card_w) * 0.5).round();
    let card_y = ((h - card_h) * 0.5 - s(10.0)).max(s(16.0)).round();

    // Soft card shadow
    fill_rounded_rect(
        pixmap,
        card_x,
        card_y + s(8.0),
        card_w,
        card_h,
        s(18.0),
        [0x18, 0x18, 0x1B, 0x10],
    );
    fill_rounded_rect(
        pixmap,
        card_x,
        card_y + s(3.0),
        card_w,
        card_h,
        s(16.0),
        [0x18, 0x18, 0x1B, 0x0C],
    );

    // Card surface + hairline border
    draw_rounded_box(
        pixmap,
        card_x,
        card_y,
        card_w,
        card_h,
        s(16.0),
        s(1.0).max(1.0),
        CARD_BG,
        BORDER,
    );

    let x0 = card_x + pad_x;
    let mut y = card_y + pad_y;

    // Header row: authentic `hitch` wordmark + pill
    draw_wordmark(pixmap, x0, y, s(22.0));

    let pill_label = os_name.unwrap_or("First start");
    let pill_font = s(12.0);
    let pill_tw = measure_text(&fonts.regular, pill_label, pill_font).min(inner_w * 0.55);
    let pill_w = pill_tw + s(20.0);
    let pill_h = s(24.0);
    let pill_x = x0 + inner_w - pill_w;
    let pill_y = y + (s(22.0) - pill_h) * 0.5;
    fill_rounded_rect(
        pixmap,
        pill_x,
        pill_y,
        pill_w,
        pill_h,
        pill_h * 0.5,
        PILL_BG,
    );
    draw_text_clipped(
        pixmap,
        &fonts.regular,
        pill_label,
        pill_x + s(10.0),
        pill_y + s(16.0),
        pill_font,
        PILL_TEXT,
        pill_tw + s(2.0),
    );

    y += s(44.0);

    if let Some(done) = &state.done {
        let cx = card_x + card_w * 0.5;
        let cy = y + s(38.0);
        fill_circle(pixmap, cx, cy, s(24.0), TEAL_SOFT);
        draw_checkmark(pixmap, cx, cy, s(11.0), s(2.6), TEAL);

        let heading = format!("Welcome, {}", done.display_name);
        let hw = measure_text(fonts.bold_or_regular(), &heading, s(20.0));
        draw_text(
            pixmap,
            fonts.bold_or_regular(),
            &heading,
            cx - hw * 0.5,
            cy + s(54.0),
            s(20.0),
            INK,
        );

        let sub = format!(
            "Created account \"{}\". Starting the desktop...",
            done.username
        );
        let sw = measure_text(&fonts.regular, &sub, s(13.0));
        draw_text(
            pixmap,
            &fonts.regular,
            &sub,
            cx - sw * 0.5,
            cy + s(78.0),
            s(13.0),
            MUTED,
        );
    } else {
        // Title & subtitle
        draw_text(
            pixmap,
            fonts.bold_or_regular(),
            "Create your account",
            x0,
            y + s(18.0),
            s(21.0),
            INK,
        );
        y += s(26.0);
        draw_text(
            pixmap,
            &fonts.regular,
            "Set up the user you will sign in with on this drive.",
            x0,
            y + s(12.0),
            s(12.5),
            MUTED,
        );
        y += s(28.0);

        let field_h = s(36.0);
        let field_gap = s(14.0);
        let label_sz = s(12.5);
        let input_sz = s(14.0);

        // 1. Full name
        regions.full_name = draw_field(
            pixmap,
            fonts,
            x0,
            &mut y,
            inner_w,
            field_h,
            label_sz,
            input_sz,
            s,
            "Your name",
            &state.full_name,
            "Ada Lovelace",
            false,
            state.focus == Field::FullName,
            None,
        );
        y += field_gap;

        // 2. Username
        regions.username = draw_field(
            pixmap,
            fonts,
            x0,
            &mut y,
            inner_w,
            field_h,
            label_sz,
            input_sz,
            s,
            "Username",
            &state.username,
            "ada",
            false,
            state.focus == Field::Username,
            None,
        );
        y += field_gap;

        // 3. Computer name
        regions.hostname = draw_field(
            pixmap,
            fonts,
            x0,
            &mut y,
            inner_w,
            field_h,
            label_sz,
            input_sz,
            s,
            "Computer name",
            &state.hostname,
            "hitch",
            false,
            state.focus == Field::Hostname,
            None,
        );
        y += field_gap;

        // 4. Password (with Show/Hide button on label row)
        let toggle_label = if state.show_password { "Hide" } else { "Show" };
        let toggle_w = measure_text(&fonts.regular, toggle_label, label_sz);
        regions.toggle_pw = Rect {
            x: x0 + inner_w - toggle_w - s(8.0),
            y: y - s(2.0),
            w: toggle_w + s(12.0),
            h: s(20.0),
        };
        regions.password = draw_field(
            pixmap,
            fonts,
            x0,
            &mut y,
            inner_w,
            field_h,
            label_sz,
            input_sz,
            s,
            "Password",
            &state.password,
            "Enter a password",
            !state.show_password,
            state.focus == Field::Password,
            Some((toggle_label, TEAL)),
        );
        y += field_gap;

        // 5. Confirm password
        regions.confirm = draw_field(
            pixmap,
            fonts,
            x0,
            &mut y,
            inner_w,
            field_h,
            label_sz,
            input_sz,
            s,
            "Confirm password",
            &state.confirm,
            "Repeat your password",
            !state.show_password,
            state.focus == Field::Confirm,
            None,
        );
        y += s(16.0);

        // Optional error banner
        if let Some(err) = &state.error {
            let eh = s(34.0);
            draw_rounded_box(
                pixmap,
                x0,
                y,
                inner_w,
                eh,
                s(8.0),
                s(1.0).max(1.0),
                ERR_BG,
                ERR_BORDER,
            );
            draw_text_clipped(
                pixmap,
                &fonts.regular,
                err,
                x0 + s(11.0),
                y + s(21.0),
                s(12.0),
                ERR_TEXT,
                inner_w - s(22.0),
            );
            y += eh + s(14.0);
        }

        // Primary teal submit button
        let btn_h = s(40.0);
        if state.focus == Field::Submit {
            draw_rounded_box(
                pixmap,
                x0 - s(3.0),
                y - s(3.0),
                inner_w + s(6.0),
                btn_h + s(6.0),
                s(11.0),
                s(2.0).max(1.5),
                CARD_BG,
                TEAL,
            );
        }
        fill_rounded_rect(pixmap, x0, y, inner_w, btn_h, s(9.0), TEAL);
        let btn_text = "Create account & continue";
        let bw = measure_text(fonts.bold_or_regular(), btn_text, s(14.0));
        draw_text(
            pixmap,
            fonts.bold_or_regular(),
            btn_text,
            x0 + (inner_w - bw) * 0.5,
            y + s(25.0),
            s(14.0),
            WHITE,
        );
        regions.submit = Rect {
            x: x0,
            y,
            w: inner_w,
            h: btn_h,
        };
        y += btn_h + s(16.0);

        // Keyboard hint
        draw_text(
            pixmap,
            &fonts.regular,
            "Tab to move   |   Enter to continue",
            x0,
            y + s(10.0),
            s(11.5),
            MUTED,
        );
    }

    // Subtle footer below card
    let foot = "Passwords are hashed locally and never stored in plain text.";
    let fw = measure_text(&fonts.regular, foot, s(12.0));
    draw_text(
        pixmap,
        &fonts.regular,
        foot,
        (w - fw) * 0.5,
        card_y + card_h + s(28.0),
        s(12.0),
        PLACEHOLDER,
    );

    // Mouse pointer (if mouse input has moved)
    if let Some((mx, my)) = state.mouse {
        draw_cursor(pixmap, mx, my, s(1.0));
    }

    regions
}

#[allow(clippy::too_many_arguments)]
fn draw_field(
    pixmap: &mut Pixmap,
    fonts: &Fonts,
    x: f32,
    y: &mut f32,
    w: f32,
    h: f32,
    label_sz: f32,
    input_sz: f32,
    s: impl Fn(f32) -> f32,
    label: &str,
    value: &str,
    placeholder: &str,
    masked: bool,
    focused: bool,
    right_action: Option<(&str, [u8; 4])>,
) -> Rect {
    draw_text(
        pixmap,
        fonts.bold_or_regular(),
        label,
        x,
        *y + s(12.0),
        label_sz,
        LABEL,
    );
    if let Some((txt, col)) = right_action {
        let tw = measure_text(&fonts.regular, txt, label_sz);
        draw_text(
            pixmap,
            &fonts.regular,
            txt,
            x + w - tw,
            *y + s(12.0),
            label_sz,
            col,
        );
    }
    *y += s(18.0);

    let box_y = *y;
    let (bcol, bw) = if focused {
        (TEAL, s(1.8).max(1.5))
    } else {
        (INPUT_BORDER, s(1.0).max(1.0))
    };
    draw_rounded_box(pixmap, x, box_y, w, h, s(8.0), bw, WHITE, bcol);

    let text_x = x + s(11.0);
    let text_y = box_y + h * 0.5 + input_sz * 0.34;
    let max_tw = w - s(22.0);

    let display_owned: String;
    let (shown, col) = if value.is_empty() {
        (placeholder, PLACEHOLDER)
    } else if masked {
        display_owned = "\u{2022}".repeat(value.chars().count());
        (display_owned.as_str(), INK)
    } else {
        (value, INK)
    };

    let drawn_w = draw_text_clipped(
        pixmap,
        &fonts.regular,
        shown,
        text_x,
        text_y,
        input_sz,
        col,
        max_tw,
    );

    if focused {
        let caret_x = if value.is_empty() {
            text_x
        } else {
            (text_x + drawn_w + s(1.5)).min(x + w - s(10.0))
        };
        let caret_top = box_y + s(8.0);
        let caret_h = h - s(16.0);
        fill_rect(pixmap, caret_x, caret_top, s(1.6), caret_h, TEAL);
    }

    *y += h;
    Rect { x, y: box_y, w, h }
}

fn fill_rect(pixmap: &mut Pixmap, x: f32, y: f32, w: f32, h: f32, rgba: [u8; 4]) {
    let Some(rect) =
        SkRect::from_xywh(x.round(), y.round(), w.round().max(1.0), h.round().max(1.0))
    else {
        return;
    };
    let mut paint = Paint::default();
    paint.set_color(color(rgba));
    paint.anti_alias = false;
    pixmap.fill_rect(rect, &paint, Transform::identity(), None);
}

fn rounded_rect_path(x: f32, y: f32, w: f32, h: f32, r: f32) -> Option<tiny_skia::Path> {
    let r = r.min(w * 0.5).min(h * 0.5).max(0.0);
    let k = r * 0.552_284_8;
    let mut pb = PathBuilder::new();
    pb.move_to(x + r, y);
    pb.line_to(x + w - r, y);
    pb.cubic_to(x + w - r + k, y, x + w, y + r - k, x + w, y + r);
    pb.line_to(x + w, y + h - r);
    pb.cubic_to(x + w, y + h - r + k, x + w - r + k, y + h, x + w - r, y + h);
    pb.line_to(x + r, y + h);
    pb.cubic_to(x + r - k, y + h, x, y + h - r + k, x, y + h - r);
    pb.line_to(x, y + r);
    pb.cubic_to(x, y + r - k, x + r - k, y, x + r, y);
    pb.close();
    pb.finish()
}

fn fill_rounded_rect(pixmap: &mut Pixmap, x: f32, y: f32, w: f32, h: f32, r: f32, rgba: [u8; 4]) {
    let Some(path) = rounded_rect_path(x, y, w, h, r) else {
        return;
    };
    let mut paint = Paint::default();
    paint.set_color(color(rgba));
    paint.anti_alias = true;
    pixmap.fill_path(
        &path,
        &paint,
        FillRule::Winding,
        Transform::identity(),
        None,
    );
}

#[allow(clippy::too_many_arguments)]
fn draw_rounded_box(
    pixmap: &mut Pixmap,
    x: f32,
    y: f32,
    w: f32,
    h: f32,
    r: f32,
    border_w: f32,
    fill_rgba: [u8; 4],
    border_rgba: [u8; 4],
) {
    fill_rounded_rect(pixmap, x, y, w, h, r, border_rgba);
    let inset = border_w.max(1.0);
    if w > inset * 2.0 && h > inset * 2.0 {
        fill_rounded_rect(
            pixmap,
            x + inset,
            y + inset,
            w - inset * 2.0,
            h - inset * 2.0,
            (r - inset).max(0.0),
            fill_rgba,
        );
    }
}

fn fill_circle(pixmap: &mut Pixmap, cx: f32, cy: f32, r: f32, rgba: [u8; 4]) {
    let Some(path) = PathBuilder::from_circle(cx, cy, r) else {
        return;
    };
    let mut paint = Paint::default();
    paint.set_color(color(rgba));
    paint.anti_alias = true;
    pixmap.fill_path(
        &path,
        &paint,
        FillRule::Winding,
        Transform::identity(),
        None,
    );
}

fn draw_checkmark(pixmap: &mut Pixmap, cx: f32, cy: f32, r: f32, width: f32, rgba: [u8; 4]) {
    let mut pb = PathBuilder::new();
    pb.move_to(cx - r * 0.72, cy + r * 0.05);
    pb.line_to(cx - r * 0.18, cy + r * 0.58);
    pb.line_to(cx + r * 0.78, cy - r * 0.48);
    let Some(path) = pb.finish() else { return };
    let mut paint = Paint::default();
    paint.set_color(color(rgba));
    paint.anti_alias = true;
    let stroke = Stroke {
        width,
        line_cap: tiny_skia::LineCap::Round,
        line_join: tiny_skia::LineJoin::Round,
        ..Stroke::default()
    };
    pixmap.stroke_path(&path, &paint, &stroke, Transform::identity(), None);
}

fn draw_cursor(pixmap: &mut Pixmap, x: f32, y: f32, scale: f32) {
    let mut pb = PathBuilder::new();
    pb.move_to(x, y);
    pb.line_to(x, y + 17.0 * scale);
    pb.line_to(x + 4.5 * scale, y + 13.0 * scale);
    pb.line_to(x + 8.0 * scale, y + 19.0 * scale);
    pb.line_to(x + 10.5 * scale, y + 17.8 * scale);
    pb.line_to(x + 7.2 * scale, y + 11.8 * scale);
    pb.line_to(x + 12.5 * scale, y + 11.8 * scale);
    pb.close();
    let Some(path) = pb.finish() else { return };
    let mut fill = Paint::default();
    fill.set_color(color(INK));
    fill.anti_alias = true;
    pixmap.fill_path(&path, &fill, FillRule::Winding, Transform::identity(), None);
    let mut outline = Paint::default();
    outline.set_color(color(WHITE));
    outline.anti_alias = true;
    let stroke = Stroke {
        width: 1.4 * scale,
        line_join: tiny_skia::LineJoin::Round,
        ..Stroke::default()
    };
    pixmap.stroke_path(&path, &outline, &stroke, Transform::identity(), None);
}

/// Exact `hitch` wordmark vector paths (from `assets/brand/wordmark/hitch-wordmark-ink.svg`).
fn draw_wordmark(pixmap: &mut Pixmap, x: f32, y: f32, target_height: f32) {
    // Original SVG viewBox: x=-24..503.8, y=-165.4..26.8 (h=192.2); glyph tops at -141.4, base at 0.
    let sc = target_height / 145.0;
    let xf = Transform::from_scale(sc, sc).post_translate(x - 14.6 * sc, y + 141.4 * sc);

    let mut letters = PathBuilder::new();
    // h
    letters.move_to(14.6, 0.0);
    letters.line_to(14.6, -140.0);
    letters.line_to(37.6, -140.0);
    letters.line_to(37.6, -85.8);
    letters.line_to(41.0, -85.8);
    letters.quad_to(42.6, -89.2, 46.2, -92.6);
    letters.quad_to(49.8, -96.0, 55.7, -98.2);
    letters.quad_to(61.6, -100.4, 70.6, -100.4);
    letters.quad_to(82.0, -100.4, 90.8, -95.3);
    letters.quad_to(99.6, -90.2, 104.5, -81.0);
    letters.quad_to(109.4, -71.8, 109.4, -59.2);
    letters.line_to(109.4, 0.0);
    letters.line_to(86.4, 0.0);
    letters.line_to(86.4, -57.4);
    letters.quad_to(86.4, -69.4, 80.5, -75.3);
    letters.quad_to(74.6, -81.2, 63.8, -81.2);
    letters.quad_to(51.6, -81.2, 44.6, -73.1);
    letters.quad_to(37.6, -65.0, 37.6, -50.0);
    letters.line_to(37.6, 0.0);
    letters.close();
    // i stem
    letters.move_to(131.6, 0.0);
    letters.line_to(131.6, -98.8);
    letters.line_to(154.6, -98.8);
    letters.line_to(154.6, 0.0);
    letters.close();
    // t
    letters.move_to(215.4, 0.0);
    letters.quad_to(205.8, 0.0, 200.1, -5.7);
    letters.quad_to(194.4, -11.4, 194.4, -21.2);
    letters.line_to(194.4, -79.8);
    letters.line_to(168.6, -79.8);
    letters.line_to(168.6, -98.8);
    letters.line_to(194.4, -98.8);
    letters.line_to(194.4, -130.6);
    letters.line_to(217.4, -130.6);
    letters.line_to(217.4, -98.8);
    letters.line_to(245.8, -98.8);
    letters.line_to(245.8, -79.8);
    letters.line_to(217.4, -79.8);
    letters.line_to(217.4, -25.0);
    letters.quad_to(217.4, -19.0, 223.0, -19.0);
    letters.line_to(242.8, -19.0);
    letters.line_to(242.8, 0.0);
    letters.close();
    // c
    letters.move_to(305.8, 2.8);
    letters.quad_to(291.4, 2.8, 279.8, -3.2);
    letters.quad_to(268.2, -9.2, 261.5, -20.6);
    letters.quad_to(254.8, -32.0, 254.8, -48.0);
    letters.line_to(254.8, -50.8);
    letters.quad_to(254.8, -66.8, 261.5, -78.2);
    letters.quad_to(268.2, -89.6, 279.8, -95.6);
    letters.quad_to(291.4, -101.6, 305.8, -101.6);
    letters.quad_to(320.0, -101.6, 330.1, -96.6);
    letters.quad_to(340.2, -91.6, 346.4, -82.9);
    letters.quad_to(352.6, -74.2, 354.4, -63.4);
    letters.line_to(332.2, -58.8);
    letters.quad_to(331.4, -65.0, 328.4, -70.1);
    letters.quad_to(325.4, -75.2, 319.9, -78.2);
    letters.quad_to(314.4, -81.2, 306.4, -81.2);
    letters.quad_to(298.2, -81.2, 291.7, -77.7);
    letters.quad_to(285.2, -74.2, 281.5, -67.2);
    letters.quad_to(277.8, -60.2, 277.8, -50.4);
    letters.line_to(277.8, -48.4);
    letters.quad_to(277.8, -38.6, 281.5, -31.7);
    letters.quad_to(285.2, -24.8, 291.7, -21.2);
    letters.quad_to(298.2, -17.6, 306.4, -17.6);
    letters.quad_to(318.6, -17.6, 324.9, -23.9);
    letters.quad_to(331.2, -30.2, 332.8, -40.2);
    letters.line_to(355.0, -35.0);
    letters.quad_to(352.6, -24.6, 346.4, -16.0);
    letters.quad_to(340.2, -7.4, 330.1, -2.3);
    letters.quad_to(320.0, 2.8, 305.8, 2.8);
    letters.close();
    // h
    letters.move_to(371.4, 0.0);
    letters.line_to(371.4, -140.0);
    letters.line_to(394.4, -140.0);
    letters.line_to(394.4, -85.8);
    letters.line_to(397.8, -85.8);
    letters.quad_to(399.4, -89.2, 403.0, -92.6);
    letters.quad_to(406.6, -96.0, 412.5, -98.2);
    letters.quad_to(418.4, -100.4, 427.4, -100.4);
    letters.quad_to(438.8, -100.4, 447.6, -95.3);
    letters.quad_to(456.4, -90.2, 461.3, -81.0);
    letters.quad_to(466.2, -71.8, 466.2, -59.2);
    letters.line_to(466.2, 0.0);
    letters.line_to(443.2, 0.0);
    letters.line_to(443.2, -57.4);
    letters.quad_to(443.2, -69.4, 437.3, -75.3);
    letters.quad_to(431.4, -81.2, 420.6, -81.2);
    letters.quad_to(408.4, -81.2, 401.4, -73.1);
    letters.quad_to(394.4, -65.0, 394.4, -50.0);
    letters.line_to(394.4, 0.0);
    letters.close();

    if let Some(p) = letters.finish() {
        let mut paint = Paint::default();
        paint.set_color(color(INK));
        paint.anti_alias = true;
        pixmap.fill_path(&p, &paint, FillRule::Winding, xf, None);
    }

    // Teal i-dot
    let mut dot = PathBuilder::new();
    dot.move_to(143.0, -111.4);
    dot.quad_to(136.8, -111.4, 132.3, -115.5);
    dot.quad_to(127.8, -119.6, 127.8, -126.4);
    dot.quad_to(127.8, -133.2, 132.3, -137.3);
    dot.quad_to(136.8, -141.4, 143.0, -141.4);
    dot.quad_to(149.6, -141.4, 153.9, -137.3);
    dot.quad_to(158.2, -133.2, 158.2, -126.4);
    dot.quad_to(158.2, -119.6, 153.9, -115.5);
    dot.quad_to(149.6, -111.4, 143.0, -111.4);
    dot.close();
    if let Some(p) = dot.finish() {
        let mut paint = Paint::default();
        paint.set_color(color(TEAL));
        paint.anti_alias = true;
        pixmap.fill_path(&p, &paint, FillRule::Winding, xf, None);
    }
}

pub fn measure_text(font: &FontVec, text: &str, px: f32) -> f32 {
    let scaled = font.as_scaled(PxScale::from(px));
    let mut x = 0.0f32;
    let mut prev = None;
    for ch in text.chars() {
        let id = scaled.glyph_id(ch);
        if let Some(p) = prev {
            x += scaled.kern(p, id);
        }
        x += scaled.h_advance(id);
        prev = Some(id);
    }
    x
}

fn draw_text(
    pixmap: &mut Pixmap,
    font: &FontVec,
    text: &str,
    x: f32,
    baseline_y: f32,
    px: f32,
    rgba: [u8; 4],
) -> f32 {
    draw_text_clipped(pixmap, font, text, x, baseline_y, px, rgba, f32::INFINITY)
}

#[allow(clippy::too_many_arguments)]
fn draw_text_clipped(
    pixmap: &mut Pixmap,
    font: &FontVec,
    text: &str,
    x: f32,
    baseline_y: f32,
    px: f32,
    rgba: [u8; 4],
    max_width: f32,
) -> f32 {
    let scaled = font.as_scaled(PxScale::from(px));
    let pw = pixmap.width() as i32;
    let ph = pixmap.height() as i32;
    let data = pixmap.data_mut();

    let mut pen_x = 0.0f32;
    let mut prev = None;
    for ch in text.chars() {
        let id = scaled.glyph_id(ch);
        if let Some(p) = prev {
            pen_x += scaled.kern(p, id);
        }
        let adv = scaled.h_advance(id);
        if pen_x + adv > max_width {
            break;
        }
        let glyph =
            id.with_scale_and_position(PxScale::from(px), ab_glyph::point(x + pen_x, baseline_y));
        if let Some(outlined) = font.outline_glyph(glyph) {
            let bounds = outlined.px_bounds();
            let bx = bounds.min.x as i32;
            let by = bounds.min.y as i32;
            outlined.draw(|gx, gy, cov| {
                let px_x = bx + gx as i32;
                let px_y = by + gy as i32;
                if px_x < 0 || px_y < 0 || px_x >= pw || px_y >= ph {
                    return;
                }
                let a = (cov * (rgba[3] as f32 / 255.0)).clamp(0.0, 1.0);
                if a <= 0.001 {
                    return;
                }
                let idx = ((px_y * pw + px_x) * 4) as usize;
                let inv = 1.0 - a;
                // tiny-skia stores premultiplied RGBA; canvas is opaque (alpha=255).
                data[idx] = ((rgba[0] as f32) * a + (data[idx] as f32) * inv).round() as u8;
                data[idx + 1] = ((rgba[1] as f32) * a + (data[idx + 1] as f32) * inv).round() as u8;
                data[idx + 2] = ((rgba[2] as f32) * a + (data[idx + 2] as f32) * inv).round() as u8;
                data[idx + 3] = 255;
            });
        }
        pen_x += adv;
        prev = Some(id);
    }
    pen_x
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn renders_paper_light_screen() {
        let Ok(fonts) = Fonts::load_system() else {
            return;
        };
        let mut pixmap = Pixmap::new(1280, 800).unwrap();
        let mut state = FormState::new("hitch".into());
        state.full_name = "Ada Lovelace".into();
        state.username = "ada".into();
        state.password = "secret123".into();
        let regions = draw(&mut pixmap, &fonts, &state, Some("Fedora 45 KDE Plasma"));
        assert!(regions.submit.w > 100.0 && regions.submit.h > 20.0);
        // Top-left pixel is Paper (#F7F7F5)
        let d = pixmap.data();
        assert_eq!([d[0], d[1], d[2]], [0xF7, 0xF7, 0xF5]);
    }
}
