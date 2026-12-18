//! Colour depth: looks are written in 24-bit colour and folded down to 256 or
//! 16 colours for terminals that can't show more.

use ratatui::{buffer::Buffer, style::Color};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Depth {
    True,
    Ansi256,
    Ansi16,
}

impl Depth {
    pub fn detect() -> Self {
        let env = |k: &str| std::env::var(k).unwrap_or_default().to_ascii_lowercase();
        let colorterm = env("COLORTERM");
        if colorterm.contains("truecolor") || colorterm.contains("24bit") {
            return Self::True;
        }
        let program = env("TERM_PROGRAM");
        if ["ghostty", "iterm.app", "wezterm", "vscode", "rio", "tabby"].iter().any(|p| program == *p) {
            return Self::True;
        }
        let term = env("TERM");
        if ["kitty", "ghostty", "alacritty", "wezterm", "foot", "direct"].iter().any(|t| term.contains(t)) {
            return Self::True;
        }
        if term.contains("256") || program == "apple_terminal" {
            return Self::Ansi256;
        }
        Self::Ansi16
    }

    pub fn parse(s: &str) -> Option<Self> {
        match s.to_ascii_lowercase().as_str() {
            "truecolor" | "24bit" | "true" | "rgb" => Some(Self::True),
            "256" | "ansi256" => Some(Self::Ansi256),
            "16" | "ansi16" | "ansi" => Some(Self::Ansi16),
            _ => None,
        }
    }

    pub fn next(self) -> Self {
        match self {
            Self::True => Self::Ansi256,
            Self::Ansi256 => Self::Ansi16,
            Self::Ansi16 => Self::True,
        }
    }

    /// As the config file and --color spell it.
    pub fn config_name(self) -> &'static str {
        match self {
            Self::True => "truecolor",
            Self::Ansi256 => "256",
            Self::Ansi16 => "16",
        }
    }
    pub fn label(self) -> &'static str {
        match self {
            Self::True => "truecolor",
            Self::Ansi256 => "256 colours",
            Self::Ansi16 => "16 colours",
        }
    }
}

/// WCAG contrast between two colours, 1 to 21; None unless both are RGB.
pub fn contrast(a: Color, b: Color) -> Option<f64> {
    let lum = |c: Color| {
        let Color::Rgb(r, g, b) = c else { return None };
        let ch = |v: u8| {
            let v = v as f64 / 255.0;
            if v <= 0.03928 { v / 12.92 } else { ((v + 0.055) / 1.055).powf(2.4) }
        };
        Some(0.2126 * ch(r) + 0.7152 * ch(g) + 0.0722 * ch(b))
    };
    let (x, y) = (lum(a)?, lum(b)?);
    let (hi, lo) = if x > y { (x, y) } else { (y, x) };
    Some((hi + 0.05) / (lo + 0.05))
}

/// Rewrite every RGB colour in the frame for the target depth.
pub fn adapt(buf: &mut Buffer, depth: Depth) {
    if depth == Depth::True {
        return;
    }
    let conv = |c: Color| match c {
        Color::Rgb(r, g, b) => match depth {
            Depth::Ansi256 => Color::Indexed(to_256(r, g, b)),
            _ => to_16(r, g, b),
        },
        other => other,
    };
    for cell in buf.content.iter_mut() {
        cell.fg = conv(cell.fg);
        cell.bg = conv(cell.bg);
        cell.underline_color = conv(cell.underline_color);
    }
}

fn dist(a: (i32, i32, i32), b: (i32, i32, i32)) -> i32 {
    // Weighted towards green, roughly how eyes weigh it.
    let (dr, dg, db) = (a.0 - b.0, a.1 - b.1, a.2 - b.2);
    2 * dr * dr + 4 * dg * dg + 3 * db * db
}

pub fn to_256(r: u8, g: u8, b: u8) -> u8 {
    const LEVELS: [i32; 6] = [0, 95, 135, 175, 215, 255];
    let near = |v: u8| (0..6).min_by_key(|&i| (LEVELS[i] - v as i32).abs()).unwrap_or(0);
    let (ri, gi, bi) = (near(r), near(g), near(b));
    let cube = (LEVELS[ri], LEVELS[gi], LEVELS[bi]);
    let src = (r as i32, g as i32, b as i32);
    let cube_idx = 16 + 36 * ri + 6 * gi + bi;

    let avg = (r as i32 + g as i32 + b as i32) / 3;
    let gi = ((avg - 3).max(0) / 10).min(23);
    let gray = 8 + 10 * gi;
    let gray_idx = 232 + gi as usize;

    if dist(src, (gray, gray, gray)) < dist(src, cube) { gray_idx as u8 } else { cube_idx as u8 }
}

pub fn to_16(r: u8, g: u8, b: u8) -> Color {
    let (ri, gi, bi) = (r as i32, g as i32, b as i32);
    let max = ri.max(gi).max(bi);
    let min = ri.min(gi).min(bi);
    // Low saturation: pick from the grey ramp by lightness.
    if max - min < 40 {
        let l = (max + min) / 2;
        return match l {
            0..=50 => Color::Black,
            51..=150 => Color::DarkGray,
            151..=215 => Color::Gray,
            _ => Color::White,
        };
    }
    const TABLE: [(Color, (i32, i32, i32)); 12] = [
        (Color::Red, (205, 0, 0)),
        (Color::Green, (0, 205, 0)),
        (Color::Yellow, (205, 205, 0)),
        (Color::Blue, (0, 0, 238)),
        (Color::Magenta, (205, 0, 205)),
        (Color::Cyan, (0, 205, 205)),
        (Color::LightRed, (255, 85, 85)),
        (Color::LightGreen, (85, 255, 85)),
        (Color::LightYellow, (255, 255, 85)),
        (Color::LightBlue, (92, 92, 255)),
        (Color::LightMagenta, (255, 85, 255)),
        (Color::LightCyan, (85, 255, 255)),
    ];
    TABLE.iter().min_by_key(|(_, c)| dist((ri, gi, bi), *c)).map(|(c, _)| *c).unwrap_or(Color::Gray)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn greys_map_to_grey_ramp() {
        assert_eq!(to_256(0x0E, 0x0E, 0x0E), 233);
        assert!(to_256(0xF5, 0xF5, 0xF5) >= 232);
    }

    #[test]
    fn pure_colours_map_to_cube() {
        assert_eq!(to_256(255, 0, 0), 196);
        assert!(matches!(to_16(0xB0, 0x43, 0x2A), Color::Red | Color::LightRed));
    }
}
