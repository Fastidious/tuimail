//! Low-level drawing into the frame buffer, always clipped to a rectangle.

use ratatui::{
    buffer::Buffer,
    layout::Rect,
    style::{Color, Style},
    text::Line,
};

use super::fmt;

pub fn fill(buf: &mut Buffer, r: Rect, bg: Color) {
    let r = r.intersection(buf.area);
    for y in r.top()..r.bottom() {
        for x in r.left()..r.right() {
            if let Some(c) = buf.cell_mut((x, y)) {
                c.reset();
                c.bg = bg;
            }
        }
    }
}

/// Vertical gradient fill (top colour to bottom colour).
pub fn fill_v(buf: &mut Buffer, r: Rect, top: Color, bottom: Color) {
    let h = r.height.max(2) as f32 - 1.0;
    for (i, y) in (r.top()..r.bottom()).enumerate() {
        fill(buf, Rect::new(r.x, y, r.width, 1), lerp(top, bottom, i as f32 / h));
    }
}

/// Horizontal glow: `from` at the left edge easing out to `to`.
pub fn glow(buf: &mut Buffer, r: Rect, from: Color, to: Color) {
    let r = r.intersection(buf.area);
    let w = r.width.max(2) as f32 - 1.0;
    for x in r.left()..r.right() {
        let t = ((x - r.x) as f32 / w).powf(0.55);
        let c = lerp(from, to, t);
        for y in r.top()..r.bottom() {
            if let Some(cell) = buf.cell_mut((x, y)) {
                cell.bg = c;
            }
        }
    }
}

/// Draw a string; returns the x after it.
pub fn put(buf: &mut Buffer, clip: Rect, x: u16, y: u16, s: &str, style: Style) -> u16 {
    let clip = clip.intersection(buf.area);
    if y < clip.top() || y >= clip.bottom() || x < clip.left() || x >= clip.right() {
        return x;
    }
    let max = (clip.right() - x) as usize;
    buf.set_stringn(x, y, s, max, style).0
}

/// Draw a string cut to `max` columns with an ellipsis.
pub fn put_fit(buf: &mut Buffer, clip: Rect, x: u16, y: u16, s: &str, max: u16, style: Style) -> u16 {
    if max == 0 {
        return x;
    }
    put(buf, clip, x, y, &fmt::fit(s, max as usize), style)
}

/// Draw a string so that it ends just before `right`; returns its start x.
pub fn put_right(buf: &mut Buffer, clip: Rect, right: u16, y: u16, s: &str, style: Style) -> u16 {
    let w = fmt::width(s) as u16;
    let x = right.saturating_sub(w).max(clip.left());
    put(buf, clip, x, y, s, style);
    x
}

pub fn put_line(buf: &mut Buffer, clip: Rect, x: u16, y: u16, line: &Line<'_>) {
    let clip = clip.intersection(buf.area);
    if y < clip.top() || y >= clip.bottom() || x < clip.left() || x >= clip.right() {
        return;
    }
    buf.set_line(x, y, line, clip.right() - x);
}

pub fn hline(buf: &mut Buffer, clip: Rect, x: u16, y: u16, w: u16, sym: &str, style: Style) {
    for i in 0..w {
        put(buf, clip, x.saturating_add(i), y, sym, style);
    }
}

pub fn vline(buf: &mut Buffer, clip: Rect, x: u16, y: u16, h: u16, sym: &str, style: Style) {
    for i in 0..h {
        put(buf, clip, x, y.saturating_add(i), sym, style);
    }
}

pub fn lerp(a: Color, b: Color, t: f32) -> Color {
    let t = t.clamp(0.0, 1.0);
    match (a, b) {
        (Color::Rgb(r1, g1, b1), Color::Rgb(r2, g2, b2)) => {
            let m = |x: u8, y: u8| (x as f32 + (y as f32 - x as f32) * t).round() as u8;
            Color::Rgb(m(r1, r2), m(g1, g2), m(b1, b2))
        }
        _ if t < 0.5 => a,
        _ => b,
    }
}

pub fn hsl(h: f32, s: f32, l: f32) -> Color {
    let c = (1.0 - (2.0 * l - 1.0).abs()) * s;
    let hp = (h.rem_euclid(360.0)) / 60.0;
    let x = c * (1.0 - (hp % 2.0 - 1.0).abs());
    let (r, g, b) = match hp as u32 {
        0 => (c, x, 0.0),
        1 => (x, c, 0.0),
        2 => (0.0, c, x),
        3 => (0.0, x, c),
        4 => (x, 0.0, c),
        _ => (c, 0.0, x),
    };
    let m = l - c / 2.0;
    let to = |v: f32| ((v + m) * 255.0).round().clamp(0.0, 255.0) as u8;
    Color::Rgb(to(r), to(g), to(b))
}
