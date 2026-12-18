//! format=flowed (RFC 3676). Plain text goes out with its long lines broken
//! near 72 columns, each soft break marked by the space left at the end of
//! its line: readers without the format get tidy lines, and mail apps that
//! know it join them up again and wrap to their own width. Mail that comes
//! in flowed is joined the same way, so it fits the reading pane.

use unicode_width::UnicodeWidthStr;

/// Where lines are broken when sending.
pub const WIDTH: usize = 72;

/// How a text/plain part's lines are meant.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Flow {
    /// As they are.
    #[default]
    Fixed,
    /// A line ending in a space goes on in the next.
    Flowed,
    /// Flowed, and the space before each soft break isn't part of the text
    /// (for writing without spaces between words).
    FlowedDelSp,
    /// Not known: kept before tuimail looked.
    Unknown,
}

impl Flow {
    /// From a Content-Type's format and delsp parameters.
    pub fn of(format: Option<&str>, delsp: Option<&str>) -> Flow {
        match format {
            Some(f) if f.trim().eq_ignore_ascii_case("flowed") => {
                if delsp.is_some_and(|d| d.trim().eq_ignore_ascii_case("yes")) {
                    Flow::FlowedDelSp
                } else {
                    Flow::Flowed
                }
            }
            _ => Flow::Fixed,
        }
    }

    pub fn is_flowed(self) -> bool {
        matches!(self, Flow::Flowed | Flow::FlowedDelSp)
    }

    /// The text as its sender meant it.
    pub fn apply(self, text: String) -> String {
        match self {
            Flow::Flowed => decode(&text, false),
            Flow::FlowedDelSp => decode(&text, true),
            Flow::Fixed | Flow::Unknown => text,
        }
    }

    /// As kept in the cache.
    pub fn code(self) -> &'static str {
        match self {
            Flow::Fixed => "",
            Flow::Flowed => "flowed",
            Flow::FlowedDelSp => "flowed delsp",
            Flow::Unknown => "?",
        }
    }

    pub fn from_code(s: &str) -> Flow {
        match s {
            "" => Flow::Fixed,
            "flowed" => Flow::Flowed,
            "flowed delsp" => Flow::FlowedDelSp,
            _ => Flow::Unknown,
        }
    }
}

const SIG: &str = "-- ";

/// Join flowed text's soft breaks. Quotes come out as ">> text".
pub fn decode(text: &str, delsp: bool) -> String {
    let (text, newline) = match text.strip_suffix('\n') {
        Some(t) => (t.strip_suffix('\r').unwrap_or(t), true),
        None => (text, false),
    };
    let mut out: Vec<String> = Vec::new();
    // A paragraph still going: its quote depth and text so far.
    let mut open: Option<(usize, String)> = None;
    let close = |open: &mut Option<(usize, String)>, out: &mut Vec<String>| {
        if let Some((depth, t)) = open.take() {
            out.push(quoted(depth, &t));
        }
    };
    for raw in text.split('\n') {
        let line = raw.strip_suffix('\r').unwrap_or(raw);
        let depth = line.bytes().take_while(|&b| b == b'>').count();
        let rest = &line[depth..];
        let rest = rest.strip_prefix(' ').unwrap_or(rest);
        // A paragraph goes on only at the same depth. A blank line or a
        // signature line ends one even after a soft break: senders that
        // leave a space at a paragraph's end shouldn't lose the gap.
        if open.as_ref().is_some_and(|(d, _)| *d != depth) || rest.is_empty() || rest == SIG {
            close(&mut open, &mut out);
        }
        let soft = rest.ends_with(' ') && rest != SIG;
        let piece = if soft && delsp { &rest[..rest.len() - 1] } else { rest };
        open.get_or_insert_with(|| (depth, String::new())).1.push_str(piece);
        if !soft {
            close(&mut open, &mut out);
        }
    }
    close(&mut open, &mut out);
    let mut s = out.join("\n");
    if newline {
        s.push('\n');
    }
    s
}

fn quoted(depth: usize, text: &str) -> String {
    if depth == 0 {
        return text.to_string();
    }
    let mut s = ">".repeat(depth);
    if !text.is_empty() {
        s.push(' ');
        s.push_str(text);
    }
    s
}

/// Quote depth and what follows the marks: "> > a" and ">> a" are both
/// (2, "a").
fn quote_of(line: &str) -> (usize, &str) {
    let mut depth = 0;
    let mut rest = line;
    while let Some(r) = rest.strip_prefix('>') {
        depth += 1;
        rest = r;
        if let Some(r) = rest.strip_prefix(' ') {
            rest = r;
            if !rest.starts_with('>') {
                break;
            }
        }
    }
    (depth, rest)
}

/// Break text for sending as format=flowed (DelSp=no). Lines already short
/// stay as typed, less trailing spaces; code (fenced or indented) and table
/// rows are never broken.
pub fn encode(text: &str) -> String {
    let mut out: Vec<String> = Vec::new();
    let mut fence = false;
    for raw in text.split('\n') {
        let line = raw.strip_suffix('\r').unwrap_or(raw);
        let (depth, body) = quote_of(line);
        let body = if body == SIG { body } else { body.trim_end() };
        let code = depth == 0 && body.trim_start().starts_with("```");
        if code {
            fence = !fence;
        }
        let keep = code
            || (fence && depth == 0)
            || (depth == 0 && (body.starts_with("    ") || body.starts_with('\t')))
            || body.trim_start().starts_with('|')
            || body == SIG;
        if keep {
            out.push(put(depth, body));
            continue;
        }
        let room = WIDTH.saturating_sub(if depth == 0 { 0 } else { depth + 1 }).max(WIDTH / 2);
        for piece in wrap(body, room) {
            out.push(put(depth, piece));
        }
    }
    out.join("\n")
}

/// One line on the wire: quote marks, then the text, space-stuffed where a
/// reader could take it for something else.
fn put(depth: usize, text: &str) -> String {
    let mut s = ">".repeat(depth);
    if depth > 0 {
        if !text.is_empty() {
            s.push(' ');
        }
    } else if text.starts_with(' ') || text.starts_with('>') || text.starts_with("From ") {
        s.push(' ');
    }
    s.push_str(text);
    s
}

/// A line's soft-broken pieces: every one but the last ends in the spaces
/// it was broken at. A word wider than the room keeps its own line.
fn wrap(body: &str, room: usize) -> Vec<&str> {
    if body.width() <= room {
        return vec![body];
    }
    // Where words start (not counting the first): a break can go there.
    let mut starts = Vec::new();
    let mut seen_word = false;
    let mut after_space = false;
    for (i, c) in body.char_indices() {
        if c != ' ' {
            if after_space && seen_word {
                starts.push(i);
            }
            seen_word = true;
        }
        after_space = c == ' ';
    }
    let mut out = Vec::new();
    let mut from = 0;
    let mut last = 0; // the furthest break that still fits
    for &at in starts.iter().chain(std::iter::once(&body.len())) {
        let fits = body[from..at].trim_end().width() <= room;
        if !fits && last > from && &body[from..last] != SIG {
            out.push(&body[from..last]);
            from = last;
        }
        last = at;
    }
    out.push(&body[from..]);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn soft_breaks_join_and_hard_ones_stay() {
        let wire = "Hello there, this is a \r\nparagraph that flows.\r\n\r\nNext one.\r\n";
        assert_eq!(decode(wire, false), "Hello there, this is a paragraph that flows.\n\nNext one.\n");
        // DelSp drops the marking space.
        assert_eq!(decode("日本語の \r\nテキスト", true), "日本語のテキスト");
        // Space-stuffing comes off; a stuffed "From " stays text.
        assert_eq!(decode(" From here\r\n  indented", false), "From here\n indented");
        // The signature line is never a soft break, nor joined to.
        assert_eq!(decode("Bye \r\n-- \r\nAda", false), "Bye \n-- \nAda");
        // A space before a blank line doesn't eat the gap.
        assert_eq!(decode("one \r\n\r\ntwo", false), "one \n\ntwo");
    }

    #[test]
    fn quotes_join_at_their_own_depth() {
        let wire = "> first half \r\n> second half\r\n>> deeper \r\n>> still\r\n> back \r\nout";
        assert_eq!(decode(wire, false), "> first half second half\n>> deeper still\n> back \nout");
    }

    #[test]
    fn long_lines_break_near_72_with_their_space() {
        let para = "The quick brown fox jumps over the lazy dog. ".repeat(5);
        let wire = encode(para.trim_end());
        let lines: Vec<&str> = wire.split('\n').collect();
        assert!(lines.len() > 1);
        for l in &lines[..lines.len() - 1] {
            assert!(l.ends_with(' '), "soft: {l:?}");
            assert!(l.trim_end().width() <= WIDTH, "{l:?}");
        }
        assert!(!lines.last().unwrap().ends_with(' '));
        assert_eq!(decode(&wire, false), para.trim_end());
    }

    #[test]
    fn what_mustnt_reflow_stays_put() {
        let url = format!("https://example.org/{}", "a".repeat(90));
        let text = format!(
            "See {url} now\n```\nlet x = {};\n```\n    indented {}\n| a | b |{}\nFrom the start\n-- \nAda",
            "1 + ".repeat(30),
            "word ".repeat(20),
            " c |".repeat(30)
        );
        let wire = encode(&text);
        assert!(wire.lines().any(|l| l == format!("{url} ")), "the URL keeps a line of its own");
        assert!(wire.contains(&format!("let x = {};", "1 + ".repeat(30))), "code isn't broken");
        assert!(wire.contains(&format!("     indented {}", "word ".repeat(20).trim_end())), "indented, stuffed");
        assert!(wire.contains(" From the start"), "stuffed");
        assert!(wire.contains("\n-- \nAda"), "the signature line keeps its space");
        assert_eq!(decode(&wire, false), text.replace("word \n", "word\n").replace("| \n", "|\n"));
    }

    #[test]
    fn quoted_replies_wrap_inside_their_marks() {
        let text =
            format!("Sure.\n\n> > {}\n> {}\n>\n> ok", "deep ".repeat(20).trim_end(), "mid ".repeat(25).trim_end());
        let wire = encode(&text);
        for l in wire.lines() {
            assert!(l.trim_end().width() <= WIDTH, "{l:?}");
        }
        assert!(wire.lines().filter(|l| l.starts_with(">> ")).count() > 1);
        assert_eq!(
            decode(&wire, false),
            format!("Sure.\n\n>> {}\n> {}\n>\n> ok", "deep ".repeat(20).trim_end(), "mid ".repeat(25).trim_end())
        );
    }

    #[test]
    fn whatever_goes_out_comes_back() {
        use rand::{Rng, SeedableRng};
        let mut rng = rand::rngs::StdRng::seed_from_u64(7);
        let bits =
            ["word", "  ", " ", ">", "> ", "From ", "-- ", "\n", "\n\n", "é", "漢字", "x".repeat(80).leak(), "```"];
        for _ in 0..3000 {
            let text: String = (0..rng.gen_range(1..60)).map(|_| bits[rng.gen_range(0..bits.len())]).collect();
            let wire = encode(&text);
            let back = decode(&wire, false);
            // Going out only drops trailing spaces and tidies quote marks.
            let tidy: Vec<String> = text
                .split('\n')
                .map(|l| {
                    let (d, b) = quote_of(l);
                    quoted(d, if b == SIG { b } else { b.trim_end() })
                })
                .collect();
            assert_eq!(back, tidy.join("\n"), "{text:?} → {wire:?}");
        }
    }
}
