//! Dates, names and text wrapping.

use chrono::{DateTime, Datelike, Local};
use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

use crate::reading::Join;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Bucket {
    Today,
    Yesterday,
    ThisWeek,
    ThisMonth,
    Month(u32, i32),
}

pub fn bucket(d: &DateTime<Local>, now: &DateTime<Local>) -> Bucket {
    let (dd, nd) = (d.date_naive(), now.date_naive());
    let days = (nd - dd).num_days();
    if days <= 0 {
        Bucket::Today
    } else if days == 1 {
        Bucket::Yesterday
    } else if days < 7 {
        Bucket::ThisWeek
    } else if dd.month() == nd.month() && dd.year() == nd.year() {
        Bucket::ThisMonth
    } else {
        Bucket::Month(dd.month(), dd.year())
    }
}

const MONTHS: [&str; 12] = [
    "January",
    "February",
    "March",
    "April",
    "May",
    "June",
    "July",
    "August",
    "September",
    "October",
    "November",
    "December",
];

impl Bucket {
    pub fn label(&self, now: &DateTime<Local>) -> String {
        match self {
            Bucket::Today => "Today".into(),
            Bucket::Yesterday => "Yesterday".into(),
            Bucket::ThisWeek => "This week".into(),
            Bucket::ThisMonth => format!("Earlier in {}", MONTHS[now.month0() as usize]),
            Bucket::Month(m, y) if *y == now.year() => MONTHS[(*m as usize).saturating_sub(1)].into(),
            Bucket::Month(m, y) => format!("{} {}", MONTHS[(*m as usize).saturating_sub(1)], y),
        }
    }
}

/// Short time for lists that already show day headers: 09:41, Tue, 14 Dec.
pub fn grouped_time(d: &DateTime<Local>, now: &DateTime<Local>) -> String {
    match bucket(d, now) {
        Bucket::Today | Bucket::Yesterday => d.format("%H:%M").to_string(),
        Bucket::ThisWeek => d.format("%a").to_string(),
        Bucket::Month(_, y) if y != now.year() => d.format("%b %y").to_string(),
        _ => d.format("%-d %b").to_string(),
    }
}

/// At most six columns, for rows that may sit under another day's header
/// (threads are grouped by their newest message): 09:41, Tue, 14 Dec.
pub fn compact_date(d: &DateTime<Local>, now: &DateTime<Local>) -> String {
    match bucket(d, now) {
        Bucket::Today => d.format("%H:%M").to_string(),
        Bucket::Yesterday | Bucket::ThisWeek => d.format("%a").to_string(),
        Bucket::Month(_, y) if y != now.year() => d.format("%b %y").to_string(),
        _ => d.format("%-d %b").to_string(),
    }
}

/// The full date and time, for the reader: Wednesday 16 December 2026, 09:02.
pub fn long_date(d: &DateTime<Local>) -> String {
    d.format("%A %-d %B %Y, %H:%M").to_string()
}

/// The same, shorter, for when the full one doesn't fit: Wed 16 Dec 2026, 09:02.
pub fn medium_date(d: &DateTime<Local>) -> String {
    d.format("%a %-d %b %Y, %H:%M").to_string()
}

pub fn initials(name: &str) -> String {
    let words: Vec<&str> =
        name.split_whitespace().filter(|w| w.chars().next().is_some_and(char::is_alphanumeric)).collect();
    let mut out: String = match words.as_slice() {
        [] => "?".into(),
        [one] => one.chars().take(2).collect(),
        [first, .., last] => [first, last].iter().filter_map(|w| w.chars().next()).collect(),
    };
    out = out.to_uppercase();
    // The badge is two cells: one wide character (李) fills it.
    let mut cut = String::new();
    for c in out.chars() {
        if width(&format!("{cut}{c}")) > 2 {
            break;
        }
        cut.push(c);
    }
    let mut out = cut;
    while width(&out) < 2 {
        out.push(' ');
    }
    out
}

/// Stable hue for a sender, so the same person always gets the same colour.
pub fn hue_of(s: &str) -> f32 {
    let mut h: u32 = 0x811c9dc5;
    for b in s.bytes() {
        h ^= b as u32;
        h = h.wrapping_mul(0x01000193);
    }
    (h % 360) as f32
}

pub fn width(s: &str) -> usize {
    s.width()
}

pub fn truncate(s: &str, max: usize) -> String {
    let mut out = String::new();
    let mut w = 0;
    for ch in s.chars() {
        let cw = ch.width().unwrap_or(0);
        if w + cw > max {
            break;
        }
        w += cw;
        out.push(ch);
    }
    out
}

/// Fit text into `max` columns, ending with an ellipsis when cut.
pub fn fit(s: &str, max: usize) -> String {
    if s.width() <= max {
        s.to_string()
    } else if max == 0 {
        String::new()
    } else {
        format!("{}…", truncate(s, max - 1))
    }
}

/// Drop the first `cols` display columns of a string (for inputs that
/// scroll sideways).
pub fn skip_cols(s: &str, cols: usize) -> String {
    let mut w = 0;
    s.chars()
        .skip_while(|c| {
            let skip = w < cols;
            w += c.width().unwrap_or(0);
            skip
        })
        .collect()
}

/// Fit text into `max` columns, cutting from the start: "…/Downloads/x".
pub fn fit_left(s: &str, max: usize) -> String {
    let w = s.width();
    if w <= max {
        s.to_string()
    } else if max == 0 {
        String::new()
    } else {
        format!("…{}", skip_cols(s, w - (max - 1)))
    }
}

/// Word-wrap one line of text. Lines that already fit keep their exact
/// spacing (receipts and timetables line up); list items get a hanging indent.
pub fn wrap(line: &str, width: usize) -> Vec<String> {
    if width == 0 {
        return Vec::new();
    }
    if line.width() <= width {
        return vec![line.to_string()];
    }
    let lead = line.len() - line.trim_start().len();
    let rest = &line[lead..];
    let marker = if ["- ", "· ", "• ", "* "].iter().any(|m| rest.starts_with(m)) {
        2
    } else {
        let digits = rest.chars().take_while(char::is_ascii_digit).count();
        if digits > 0 && rest[digits..].starts_with(". ") { digits + 2 } else { 0 }
    };
    let hang = (lead + marker).min(width / 2);
    let hang_str = " ".repeat(hang);

    let mut out = Vec::new();
    let mut cur = line[..lead].to_string();
    let mut cur_w = lead;
    let mut has_word = false;
    for word in rest.split(' ').filter(|w| !w.is_empty()) {
        let ww = word.width();
        if has_word && cur_w + 1 + ww > width {
            out.push(std::mem::take(&mut cur));
            cur = hang_str.clone();
            cur_w = hang;
            has_word = false;
        }
        if ww > width.saturating_sub(cur_w) {
            // A word longer than the line: cut it.
            let mut chunk = String::new();
            let mut cw = 0;
            if has_word {
                cur.push(' ');
                cur_w += 1;
            }
            for ch in word.chars() {
                let w = ch.width().unwrap_or(0);
                if cur_w + cw + w > width {
                    cur.push_str(&chunk);
                    out.push(std::mem::take(&mut cur));
                    cur = hang_str.clone();
                    cur_w = hang;
                    chunk.clear();
                    cw = 0;
                }
                chunk.push(ch);
                cw += w;
            }
            cur.push_str(&chunk);
            cur_w += cw;
            has_word = true;
            continue;
        }
        if has_word {
            cur.push(' ');
            cur_w += 1;
        }
        cur.push_str(word);
        cur_w += ww;
        has_word = true;
    }
    if has_word || out.is_empty() {
        out.push(cur);
    }
    out
}

/// How each of `rows`, which are `source` wrapped, follows from the one
/// before it: after a break that was there, a space, or inside a word.
pub fn joins(source: &str, rows: &[String]) -> Vec<Join> {
    let mut src = source.chars().peekable();
    let mut fresh = true;
    let mut out = Vec::with_capacity(rows.len());
    for row in rows {
        let text = row.trim();
        let (mut space, mut hard) = (false, false);
        if !text.is_empty() {
            while let Some(c) = src.next_if(|c| c.is_whitespace()) {
                space = true;
                hard |= c == '\n';
            }
        }
        out.push(match (fresh || hard || text.is_empty(), space) {
            (true, _) => Join::Break,
            (_, true) => Join::Space,
            _ => Join::Word,
        });
        for _ in text.chars().filter(|c| !c.is_whitespace()) {
            while src.next_if(|c| c.is_whitespace()).is_some() {}
            src.next();
        }
        fresh = text.is_empty();
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rows_know_how_they_join() {
        use Join::*;
        let of = |text: &str, w: usize| joins(text, &wrap(text, w));
        assert_eq!(of("short", 20), [Break]);
        assert_eq!(of("one two three four", 9), [Break, Space, Space]);
        // An address longer than a row is cut inside.
        assert_eq!(wrap("see https://a.example/abc now", 12), ["see", "https://a.ex", "ample/abc", "now"]);
        assert_eq!(of("see https://a.example/abc now", 12), [Break, Space, Word, Space]);
        // The spaces a list's rows hang by aren't in the text.
        assert_eq!(of("- one two three", 9), [Break, Space]);
        // Breaks that were there stay, blank rows too.
        let rows = ["one", "two", "", "three"].map(String::from);
        assert_eq!(joins("one two\n\nthree", &rows), [Break, Space, Break, Break]);
        assert_eq!(joins("one two\nthree", &["one two", "three"].map(String::from)), [Break, Break]);
    }

    #[test]
    fn wrap_keeps_short_lines_exact() {
        assert_eq!(wrap("  Total     27.49", 40), vec!["  Total     27.49"]);
    }

    #[test]
    fn wrap_hangs_list_items() {
        let out = wrap("  1. The migration moves to February so it doesn't collide", 30);
        assert!(out.len() > 1);
        assert!(out[1].starts_with("     "));
        assert!(out.iter().all(|l| l.width() <= 30));
    }

    #[test]
    fn wrap_cuts_long_words() {
        let out = wrap("see https://example.com/a/very/long/path/that/never/ends", 20);
        assert!(out.iter().all(|l| l.width() <= 20), "{out:?}");
    }

    #[test]
    fn initials_work() {
        assert_eq!(initials("Ada Lindqvist"), "AL");
        assert_eq!(initials("Harbourworks People Team"), "HT");
        assert_eq!(initials("Prize"), "PR");
        assert_eq!(initials("李小龍"), "李");
        assert_eq!(initials("Ada 李"), "A ");
    }
}
