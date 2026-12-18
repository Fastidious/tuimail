//! Themes. tuimail has one layout (Lantern's); a theme is only colour.

use ratatui::style::Color;

pub struct Palette {
    pub bg: Color,
    pub sidebar: Color,
    /// Bottom colour of the sidebar; equal to `sidebar` for a flat fill.
    pub sidebar_end: Color,
    pub list: Color,
    pub reader: Color,
    pub status: Color,
    pub fg: Color,
    pub strong: Color,
    pub dim: Color,
    pub faint: Color,
    pub rule: Color,
    pub accent: Color,
    pub link: Color,
    pub flag: Color,
    pub quote: Color,
    /// Where the selection glow starts.
    pub sel_bg: Color,
    pub sel_fg: Color,
    /// Selection in a pane that doesn't have focus; also chips and inputs.
    pub sel_idle: Color,
    /// Text colour on avatar pills.
    pub on_avatar: Color,
}

pub struct Theme {
    pub name: &'static str,
    pub blurb: &'static str,
    pub aliases: &'static [&'static str],
    pub p: Palette,
    pub italic_quotes: bool,
}

const fn rgb(hex: u32) -> Color {
    Color::Rgb((hex >> 16) as u8, ((hex >> 8) & 0xff) as u8, (hex & 0xff) as u8)
}

pub static THEMES: [Theme; 6] = [LANTERN, PAPER, MONO, MOCHA, LATTE, TOKYO];

macro_rules! palette {
    ($($field:ident: $hex:expr),* $(,)?) => { Palette { $($field: rgb($hex)),* } };
}

const LANTERN: Theme = Theme {
    name: "Lantern",
    blurb: "deep ink and amber light",
    aliases: &[],
    italic_quotes: false,
    p: palette! {
        bg: 0x11131A, sidebar: 0x181B26, sidebar_end: 0x0C0E14, list: 0x13151D, reader: 0x0F1117,
        status: 0x0A0B10, fg: 0xD6D0C2, strong: 0xF4EEE1, dim: 0x8E8879, faint: 0x68655E,
        rule: 0x262833, accent: 0xF0A33A, link: 0x6DB3A5, flag: 0xE2725B, quote: 0x8E8879,
        sel_bg: 0x3E2F1B, sel_fg: 0xF4EEE1, sel_idle: 0x1D202B, on_avatar: 0x11131A,
    },
};

const PAPER: Theme = Theme {
    name: "Paper",
    blurb: "warm paper, ink type, one vermilion accent",
    aliases: &[],
    italic_quotes: true,
    p: palette! {
        bg: 0xF3EEE5, sidebar: 0xEAE3D5, sidebar_end: 0xE4DCCC, list: 0xF3EEE5, reader: 0xFAF7F1,
        status: 0xEAE3D5, fg: 0x3B352E, strong: 0x1E1A16, dim: 0x675E53, faint: 0x877E70,
        rule: 0xDBD2C3, accent: 0xA44028, link: 0x35577D, flag: 0x886524, quote: 0x796F62,
        sel_bg: 0xE6D3BE, sel_fg: 0x1E1A16, sel_idle: 0xEAE3D7, on_avatar: 0xFAF7F1,
    },
};

const MONO: Theme = Theme {
    name: "Mono",
    blurb: "strict greys, no hue at all",
    aliases: &["monochrome"],
    italic_quotes: false,
    p: palette! {
        bg: 0x0E0E0E, sidebar: 0x141414, sidebar_end: 0x0B0B0B, list: 0x0E0E0E, reader: 0x0B0B0B,
        status: 0x080808, fg: 0xBDBDBD, strong: 0xF5F5F5, dim: 0x8A8A8A, faint: 0x626262,
        rule: 0x2C2C2C, accent: 0xF5F5F5, link: 0xDADADA, flag: 0xF5F5F5, quote: 0x7A7A7A,
        sel_bg: 0x3A3A3A, sel_fg: 0xF5F5F5, sel_idle: 0x1F1F1F, on_avatar: 0x0E0E0E,
    },
};

/// Catppuccin Mocha (catppuccin.com), mauve accent.
const MOCHA: Theme = Theme {
    name: "Catppuccin Mocha",
    blurb: "soft pastel on dark",
    aliases: &["catppuccin", "mocha"],
    italic_quotes: false,
    p: palette! {
        bg: 0x1E1E2E, sidebar: 0x181825, sidebar_end: 0x11111B, list: 0x1E1E2E, reader: 0x181825,
        status: 0x11111B, fg: 0xCDD6F4, strong: 0xEEF1FC, dim: 0x9399B2, faint: 0x6C7086,
        rule: 0x313244, accent: 0xCBA6F7, link: 0x94E2D5, flag: 0xF38BA8, quote: 0x9399B2,
        sel_bg: 0x45385E, sel_fg: 0xEEF1FC, sel_idle: 0x313244, on_avatar: 0x11111B,
    },
};

/// Catppuccin Latte, the light flavour.
const LATTE: Theme = Theme {
    name: "Catppuccin Latte",
    blurb: "soft pastel on light",
    aliases: &["latte"],
    italic_quotes: false,
    p: palette! {
        bg: 0xEFF1F5, sidebar: 0xE6E9EF, sidebar_end: 0xDCE0E8, list: 0xEFF1F5, reader: 0xF6F7FA,
        status: 0xDCE0E8, fg: 0x4C4F69, strong: 0x2C2E40, dim: 0x5E6176, faint: 0x797C8E,
        rule: 0xCCD0DA, accent: 0x7D38DA, link: 0x1C7B85, flag: 0xD20F39, quote: 0x6C6F82,
        sel_bg: 0xDDD0F5, sel_fg: 0x2C2E40, sel_idle: 0xE1E4EB, on_avatar: 0xF6F7FA,
    },
};

/// Tokyo Night, blue accent.
const TOKYO: Theme = Theme {
    name: "Tokyo Night",
    blurb: "city lights after dark",
    aliases: &["tokyo", "tokyonight"],
    italic_quotes: false,
    p: palette! {
        bg: 0x1A1B26, sidebar: 0x16161E, sidebar_end: 0x111118, list: 0x1A1B26, reader: 0x16161E,
        status: 0x111118, fg: 0xA9B1D6, strong: 0xC0CAF5, dim: 0x7B83AB, faint: 0x60688B,
        rule: 0x292E42, accent: 0x7AA2F7, link: 0x7DCFFF, flag: 0xF7768E, quote: 0x7B83AB,
        sel_bg: 0x283457, sel_fg: 0xC0CAF5, sel_idle: 0x292E42, on_avatar: 0x1A1B26,
    },
};

fn norm(s: &str) -> String {
    s.chars().filter(|c| c.is_alphanumeric()).flat_map(char::to_lowercase).collect()
}

impl Theme {
    /// As the config file and --theme spell it: "tokyo-night".
    pub fn config_name(&self) -> String {
        self.name.to_lowercase().replace(' ', "-")
    }
}

pub fn index_of(name: &str) -> Option<usize> {
    let n = norm(name);
    THEMES.iter().position(|t| norm(t.name) == n || t.aliases.iter().any(|a| norm(a) == n))
}

#[cfg(test)]
mod contrast {
    use super::*;

    fn lum(c: Color) -> Option<f64> {
        let Color::Rgb(r, g, b) = c else { return None };
        let ch = |v: u8| {
            let v = v as f64 / 255.0;
            if v <= 0.03928 { v / 12.92 } else { ((v + 0.055) / 1.055).powf(2.4) }
        };
        Some(0.2126 * ch(r) + 0.7152 * ch(g) + 0.0722 * ch(b))
    }

    pub fn ratio(a: Color, b: Color) -> Option<f64> {
        let (x, y) = (lum(a)?, lum(b)?);
        let (hi, lo) = if x > y { (x, y) } else { (y, x) };
        Some((hi + 0.05) / (lo + 0.05))
    }

    /// WCAG 2.1: 4.5:1 for text, 3:1 for hints, icons and large type.
    #[test]
    fn every_theme_reads() {
        let mut bad = Vec::new();
        for t in &THEMES {
            let p = &t.p;
            let text = [
                ("fg/list", p.fg, p.list),
                ("fg/reader", p.fg, p.reader),
                ("fg/sidebar", p.fg, p.sidebar),
                ("fg/sidebar_end", p.fg, p.sidebar_end),
                ("strong/reader", p.strong, p.reader),
                ("dim/list", p.dim, p.list),
                ("dim/reader", p.dim, p.reader),
                ("dim/sidebar", p.dim, p.sidebar),
                ("dim/status", p.dim, p.status),
                ("accent/list", p.accent, p.list),
                ("accent/sidebar", p.accent, p.sidebar),
                ("link/reader", p.link, p.reader),
                ("quote/reader", p.quote, p.reader),
                ("flag/list", p.flag, p.list),
                ("sel_fg/sel_bg", p.sel_fg, p.sel_bg),
                ("fg/sel_idle", p.fg, p.sel_idle),
            ];
            let hints = [
                ("faint/list", p.faint, p.list),
                ("faint/reader", p.faint, p.reader),
                ("faint/status", p.faint, p.status),
            ];
            for (what, a, b, min) in
                text.iter().map(|&(w, a, b)| (w, a, b, 4.5)).chain(hints.iter().map(|&(w, a, b)| (w, a, b, 3.0)))
            {
                if let Some(r) = ratio(a, b)
                    && r < min
                {
                    bad.push(format!("{:<18} {what:<16} {r:.2} (needs {min})", t.name));
                }
            }
        }
        assert!(bad.is_empty(), "too little contrast:\n{}", bad.join("\n"));
    }

    /// Initials on their pill (bold, so 3:1 would do; asked for 4.5), and
    /// account dots on the sidebar, at every hue.
    #[test]
    fn pills_and_dots_at_every_hue() {
        let mut worst: Vec<(f64, String)> = Vec::new();
        for t in &THEMES {
            let p = &t.p;
            for h in (0..360).step_by(5) {
                let pill = crate::ui::avatar_color(p, h as f32);
                if let Some(r) = ratio(p.on_avatar, pill) {
                    worst.push((r - 4.5, format!("{} pill at {h}°: {r:.2}", t.name)));
                }
                let dot = crate::ui::account_color(p, h as f32);
                if let Some(r) = ratio(dot, p.sidebar) {
                    worst.push((r - 3.0, format!("{} dot at {h}°: {r:.2}", t.name)));
                }
            }
        }
        let bad: Vec<&String> = worst.iter().filter(|(d, _)| *d < 0.0).map(|(_, w)| w).collect();
        assert!(bad.is_empty(), "{}", bad.iter().take(30).map(|s| s.as_str()).collect::<Vec<_>>().join("\n"));
    }
}
