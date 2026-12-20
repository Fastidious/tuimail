//! New mail, said to the desktop through the terminal: OSC 9 (iTerm2,
//! WezTerm, Ghostty and most others), OSC 777 (foot, urxvt, Ghostty) or
//! OSC 99 (kitty). Inside tmux it passes through when tmux allows it
//! (`set -g allow-passthrough on`).
//!
//! Only mail that just came: unread, in an Inbox, from someone else, and
//! not during an account's first sync. A muted Inbox says nothing. An encrypted message's subject is
//! never shown, and `notifications = "private"` leaves out who and what.

use std::time::{Duration, Instant};

use crate::app::App;
use crate::data::Role;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum Mode {
    /// Who it's from and what it's about.
    #[default]
    On,
    /// Only that there's mail.
    Private,
    Off,
}

impl Mode {
    pub fn parse(s: &str) -> Option<Mode> {
        match s.trim().to_ascii_lowercase().as_str() {
            "on" | "yes" | "true" => Some(Mode::On),
            "private" | "quiet" => Some(Mode::Private),
            "off" | "no" | "false" => Some(Mode::Off),
            _ => None,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Osc {
    Nine,
    SevenSevenSeven,
    NinetyNine,
}

/// What this terminal understands, from what it calls itself.
pub fn osc_for(term: &str, program: &str) -> Option<Osc> {
    let term = term.to_ascii_lowercase();
    let program = program.to_ascii_lowercase();
    if term == "linux" || term == "dumb" || term.is_empty() && program.is_empty() {
        // The Linux console prints an unknown OSC as text.
        return None;
    }
    if term.contains("kitty") {
        return Some(Osc::NinetyNine);
    }
    if term.starts_with("foot") || term.starts_with("rxvt") || program == "ghostty" || term.contains("ghostty") {
        return Some(Osc::SevenSevenSeven);
    }
    if program == "apple_terminal" || program == "vscode" {
        return None;
    }
    Some(Osc::Nine)
}

/// Text safe inside an escape sequence: no control characters (which could
/// end it early and write to the terminal), short, on one line.
pub fn clean(text: &str, max: usize) -> String {
    let flat: String =
        text.chars().map(|c| if c.is_control() || c == '\u{2028}' || c == '\u{2029}' { ' ' } else { c }).collect();
    let flat = flat.split_whitespace().collect::<Vec<_>>().join(" ");
    if flat.chars().count() > max {
        let mut cut: String = flat.chars().take(max.saturating_sub(1)).collect();
        cut.push('…');
        cut
    } else {
        flat
    }
}

pub fn sequence(osc: Osc, title: &str, body: &str, tmux: bool) -> String {
    let title = clean(title, 60).replace(';', ",");
    let body = clean(body, 180);
    let seq = match osc {
        Osc::Nine => format!("\x1b]9;{title}: {body}\x07"),
        Osc::SevenSevenSeven => format!("\x1b]777;notify;{title};{body}\x07"),
        Osc::NinetyNine => {
            format!("\x1b]99;i=tuimail:d=0:p=title;{title}\x1b\\\x1b]99;i=tuimail:d=1:p=body;{body}\x1b\\")
        }
    };
    if tmux { format!("\x1bPtmux;{}\x1b\\", seq.replace('\x1b', "\x1b\x1b")) } else { seq }
}

/// The words: "Ada Lindqvist: Saturday?", or "3 new messages: …".
pub fn words(news: &[(String, Option<String>)], mode: Mode) -> (String, String) {
    let n = news.len();
    let title = if n == 1 { "New mail".to_string() } else { format!("{n} new messages") };
    if mode == Mode::Private {
        return ("tuimail".into(), title);
    }
    if n == 1 {
        let (who, what) = &news[0];
        let what = what.as_deref().unwrap_or("an encrypted message");
        return (who.clone(), what.to_string());
    }
    let mut names: Vec<&str> = Vec::new();
    for (who, _) in news {
        if !names.contains(&who.as_str()) {
            names.push(who);
        }
    }
    let shown = names.iter().take(2).copied().collect::<Vec<_>>().join(", ");
    let body = if names.len() > 2 { format!("{shown} and {} more", names.len() - 2) } else { shown };
    (title, format!("from {body}"))
}

/// How recently a key or click counts as you looking at tuimail, when the
/// terminal doesn't report focus.
const LOOKING: Duration = Duration::from_secs(60);

impl App {
    /// Messages that just arrived; a notification if they're news.
    pub fn tell_new(&mut self, ids: &[usize]) {
        if self.settings.notifications == Mode::Off || self.osc.is_none() {
            return;
        }
        let looking = match self.focused {
            Some(f) => f,
            None => self.last_input.is_some_and(|t| t.elapsed() < LOOKING),
        };
        if looking {
            return;
        }
        let recent = self.store.now - chrono::Duration::days(2);
        let news: Vec<(String, Option<String>)> = ids
            .iter()
            .map(|&i| &self.store.messages[i])
            .filter(|m| m.folder == Role::Inbox && m.unread && !m.mine && !m.deleted && m.date > recent)
            .filter(|m| !self.store.inbox_muted(m.account))
            .map(|m| {
                let who = if m.from.name.is_empty() { m.from.addr.clone() } else { m.from.name.clone() };
                // Encrypted: what the subject really is stays inside.
                let what = crate::crypt::kind_of(m).is_none().then(|| m.subject.clone());
                (who, what)
            })
            .collect();
        if news.is_empty() {
            return;
        }
        let (title, body) = words(&news, self.settings.notifications);
        let osc = self.osc.expect("checked above");
        self.notices.push(sequence(osc, &title, &body, self.in_tmux));
        crate::note!("told the terminal about {} new messages", news.len());
    }

    /// What to write to the terminal between frames.
    pub fn take_notices(&mut self) -> Vec<String> {
        std::mem::take(&mut self.notices)
    }

    pub fn on_focus(&mut self, gained: bool) {
        self.focused = Some(gained);
    }

    pub fn touched(&mut self) {
        self.last_input = Some(Instant::now());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_terminal_gets_its_own() {
        assert_eq!(osc_for("xterm-ghostty", "ghostty"), Some(Osc::SevenSevenSeven));
        assert_eq!(osc_for("xterm-kitty", ""), Some(Osc::NinetyNine));
        assert_eq!(osc_for("xterm-256color", "iTerm.app"), Some(Osc::Nine));
        assert_eq!(osc_for("foot", ""), Some(Osc::SevenSevenSeven));
        assert_eq!(osc_for("linux", ""), None);
        assert_eq!(osc_for("xterm-256color", "Apple_Terminal"), None);
        assert_eq!(osc_for("tmux-256color", ""), Some(Osc::Nine));
    }

    #[test]
    fn nothing_a_sender_writes_escapes() {
        let s = sequence(Osc::Nine, "Ada", "hi\x1b]52;c;aGk=\x07 there\u{9c}", false);
        assert_eq!(s, "\x1b]9;Ada: hi ]52;c;aGk= there\x07");
        let s = sequence(Osc::SevenSevenSeven, "A;B", "x;y", false);
        assert_eq!(s, "\x1b]777;notify;A,B;x;y\x07");
        let t = sequence(Osc::Nine, "Ada", "hi", true);
        assert_eq!(t, "\x1bPtmux;\x1b\x1b]9;Ada: hi\x07\x1b\\");
        assert_eq!(clean(&"é".repeat(300), 10).chars().count(), 10);
    }

    #[test]
    fn the_words() {
        let one = vec![("Ada".to_string(), Some("Saturday?".to_string()))];
        assert_eq!(words(&one, Mode::On), ("Ada".into(), "Saturday?".into()));
        assert_eq!(words(&one, Mode::Private), ("tuimail".into(), "New mail".into()));
        let sealed = vec![("Jonas".to_string(), None)];
        assert_eq!(words(&sealed, Mode::On).1, "an encrypted message");
        let many: Vec<_> =
            ["Ada", "Priya", "Ada", "Jonas", "Sam"].iter().map(|w| (w.to_string(), Some("x".into()))).collect();
        assert_eq!(words(&many, Mode::On), ("5 new messages".into(), "from Ada, Priya and 2 more".into()));
    }
}
