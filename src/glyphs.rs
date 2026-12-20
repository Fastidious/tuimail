//! Glyph sets. The font belongs to the terminal; we only choose which
//! characters to ask it for.

use crate::data::Role;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum IconSet {
    Nerd,
    Unicode,
    Ascii,
}

impl IconSet {
    pub fn parse(s: &str) -> Option<Self> {
        match s.to_ascii_lowercase().as_str() {
            "nerd" | "nerdfont" | "nerd-font" => Some(Self::Nerd),
            "unicode" | "utf8" | "utf-8" => Some(Self::Unicode),
            "ascii" => Some(Self::Ascii),
            _ => None,
        }
    }
    pub fn next(self) -> Self {
        match self {
            Self::Nerd => Self::Unicode,
            Self::Unicode => Self::Ascii,
            Self::Ascii => Self::Nerd,
        }
    }
    /// As the config file and --icons spell it.
    pub fn config_name(self) -> &'static str {
        match self {
            Self::Nerd => "nerd",
            Self::Unicode => "unicode",
            Self::Ascii => "ascii",
        }
    }
    pub fn label(self) -> &'static str {
        match self {
            Self::Nerd => "nerd font",
            Self::Unicode => "unicode",
            Self::Ascii => "ascii",
        }
    }
}

#[derive(Clone, Copy)]
pub struct Glyphs {
    pub set: IconSet,
    pub flag: &'static str,
    pub replied: &'static str,
    pub attach: &'static str,
    pub search: &'static str,
    pub node: &'static str,
    pub node_unread: &'static str,
    pub node_flag: &'static str,
    pub node_sel: &'static str,
    /// A message marked to act on with others.
    pub marked: &'static str,
    pub branch: &'static str,
    pub last: &'static str,
    pub pipe: &'static str,
    pub bar: &'static str,
    pub quote: &'static str,
    pub rule: &'static str,
    pub vrule: &'static str,
    pub dot: &'static str,
    pub warn: &'static str,
    /// A muted folder, where its count would be.
    pub mute: &'static str,
    /// A picture in a message, where it isn't drawn.
    pub picture: &'static str,
    /// Encrypted, and signed.
    pub lock: &'static str,
    pub seal: &'static str,
    pub more: &'static str,
    pub cursor: &'static str,
    pub corners: [&'static str; 4],
}

pub fn glyphs(set: IconSet, round: bool) -> Glyphs {
    match set {
        IconSet::Ascii => Glyphs {
            set,
            flag: "!",
            replied: "<",
            attach: "@",
            search: "/",
            node: "o",
            node_unread: "*",
            node_flag: "!",
            node_sel: "@",
            marked: "x",
            branch: "|-",
            last: "`-",
            pipe: "| ",
            bar: "|",
            quote: "|",
            rule: "-",
            vrule: "|",
            dot: "*",
            warn: "!",
            mute: "z",
            picture: "#",
            lock: "=",
            seal: "~",
            more: "v more",
            cursor: "_",
            corners: ["+", "+", "+", "+"],
        },
        _ => Glyphs {
            set,
            flag: if set == IconSet::Nerd { "\u{f024}" } else { "★" },
            replied: if set == IconSet::Nerd { "\u{f112}" } else { "↩" },
            attach: if set == IconSet::Nerd { "\u{f0c6}" } else { "⊕" },
            search: if set == IconSet::Nerd { "\u{f002}" } else { "⌕" },
            node: "○",
            node_unread: "●",
            node_flag: "◆",
            node_sel: "◉",
            marked: if set == IconSet::Nerd { "\u{f14a}" } else { "■" },
            branch: "├─",
            last: if round { "╰─" } else { "└─" },
            pipe: "│ ",
            bar: "▍",
            quote: "▏",
            rule: "─",
            vrule: "│",
            dot: "●",
            warn: if set == IconSet::Nerd { "\u{f071}" } else { "▲" },
            // Not Font Awesome's, as the others are: it's wide, so in a font with
            // one cell for every icon it comes out tiny.
            mute: if set == IconSet::Nerd { "\u{f009b}" } else { "⊘" },
            picture: if set == IconSet::Nerd { "\u{f03e}" } else { "▣" },
            lock: if set == IconSet::Nerd { "\u{f023}" } else { "◈" },
            seal: if set == IconSet::Nerd { "\u{f0a3}" } else { "✓" },
            more: "↓ more",
            cursor: "▏",
            corners: if round { ["╭", "╮", "╰", "╯"] } else { ["┌", "┐", "└", "┘"] },
        },
    }
}

impl Glyphs {
    /// Folder icon, Nerd Font only; the other sets stay typographic.
    pub fn folder(&self, role: Role) -> &'static str {
        if self.set != IconSet::Nerd {
            return "";
        }
        match role {
            Role::AllInboxes | Role::Inbox => "\u{f01c}",
            Role::Unread => "\u{f0e0}",
            Role::Flagged => "\u{f024}",
            Role::Waiting => "\u{f017}",
            Role::Drafts => "\u{f040}",
            Role::Sent => "\u{f1d8}",
            Role::Archive => "\u{f187}",
            Role::Spam => "\u{f05e}",
            Role::Trash => "\u{f1f8}",
            Role::Label => "\u{f02b}",
            Role::Folder => "\u{f07b}",
            Role::Outbox => "\u{f1d9}",
        }
    }
}
