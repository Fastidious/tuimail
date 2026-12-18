//! Markdown for outgoing mail: a styled preview in the terminal, and the
//! HTML part that goes alongside your plain text when you send.

use pulldown_cmark::{Event, HeadingLevel, Options, Parser, Tag, TagEnd};
use ratatui::{
    style::{Modifier, Style},
    text::{Line, Span},
};
use unicode_width::UnicodeWidthStr;

use crate::theme::Palette;

const SIG: &str = "\n-- \n";

/// Split a body into (message, signature).
pub fn split_signature(body: &str) -> (&str, Option<&str>) {
    let (main, sig, _) = parts(body);
    (main, sig)
}

/// Split a body into (message, signature, quoted tail). A top-posted reply
/// has the quote below the signature; the quote is not signature.
pub fn parts(body: &str) -> (&str, Option<&str>, &str) {
    let (main, rest) = if let Some(rest) = body.strip_prefix("-- \n") {
        ("", rest)
    } else {
        match body.find(SIG) {
            Some(i) => (&body[..i], &body[i + SIG.len()..]),
            None => return (body, None, ""),
        }
    };
    let mut at = 0;
    for line in rest.split_inclusive('\n') {
        let l = line.trim_end();
        let quoted = l.starts_with('>')
            || (l.starts_with("On ") && l.ends_with("wrote:"))
            || l.starts_with("---------- Forwarded message");
        if quoted {
            return (main, Some(rest[..at].trim_end()), &rest[at..]);
        }
        at += line.len();
    }
    (main, Some(rest), "")
}

fn options() -> Options {
    Options::ENABLE_STRIKETHROUGH | Options::ENABLE_TABLES | Options::ENABLE_TASKLISTS
}

/// Markdown events fit to send: HTML written in the text (or in a message
/// being quoted) shows as text, and links only go to the web or to mail.
fn safe(text: &str) -> impl Iterator<Item = Event<'_>> {
    Parser::new_ext(text, options()).map(|ev| match ev {
        Event::Html(h) | Event::InlineHtml(h) => Event::Text(h),
        Event::Start(Tag::Link { link_type, dest_url, title, id }) if !safe_url(&dest_url) => {
            Event::Start(Tag::Link { link_type, dest_url: "".into(), title, id })
        }
        // Pictures become links: nothing loads from elsewhere when it's read.
        Event::Start(Tag::Image { link_type, dest_url, title, id }) => {
            let dest_url = if safe_url(&dest_url) { dest_url } else { "".into() };
            Event::Start(Tag::Link { link_type, dest_url, title, id })
        }
        Event::End(TagEnd::Image) => Event::End(TagEnd::Link),
        other => other,
    })
}

fn safe_url(url: &str) -> bool {
    let lower = url.trim().to_ascii_lowercase();
    ["http://", "https://", "mailto:"].iter().any(|p| lower.starts_with(p))
}

pub fn to_html(body: &str) -> String {
    let (main, sig, tail) = parts(body);
    let mut html = String::from("<!DOCTYPE html><html><head><meta charset=\"utf-8\"></head><body>\n");
    pulldown_cmark::html::push_html(&mut html, safe(main));
    if let Some(sig) = sig {
        html.push_str("<div class=\"signature\">-- <br>\n");
        for line in sig.lines() {
            html.push_str(&escape(line));
            html.push_str("<br>\n");
        }
        html.push_str("</div>\n");
    }
    if !tail.is_empty() {
        html.push_str("<br>\n");
        pulldown_cmark::html::push_html(&mut html, safe(tail));
    }
    html.push_str("</body></html>\n");
    html
}

fn escape(s: &str) -> String {
    s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;")
}

struct Builder<'p> {
    p: &'p Palette,
    width: usize,
    out: Vec<Line<'static>>,
    runs: Vec<(String, Style)>,
    styles: Vec<Style>,
    /// Prefix for the first line of the current block, and for the rest.
    lists: Vec<Option<u64>>,
    quote: usize,
    item_marker: Option<String>,
    in_code: bool,
    link: Option<String>,
}

impl<'p> Builder<'p> {
    fn style(&self) -> Style {
        self.styles.iter().fold(Style::new().fg(self.p.fg), |a, b| a.patch(*b))
    }

    fn prefix(&self, first: bool) -> (Vec<Span<'static>>, usize) {
        let mut spans = Vec::new();
        let mut w = 0;
        for _ in 0..self.quote {
            spans.push(Span::styled("▏ ", Style::new().fg(self.p.quote)));
            w += 2;
        }
        let depth = self.lists.len();
        if depth > 0 {
            let indent = "  ".repeat(depth - 1);
            match (&self.item_marker, first) {
                (Some(m), true) => {
                    let s = format!("{indent}{m}");
                    w += s.width();
                    spans.push(Span::styled(s, Style::new().fg(self.p.accent)));
                }
                _ => {
                    let m = self.item_marker.as_ref().map(|m| m.width()).unwrap_or(2);
                    let s = format!("{indent}{}", " ".repeat(m));
                    w += s.width();
                    spans.push(Span::raw(s));
                }
            }
        }
        (spans, w)
    }

    fn flush(&mut self) {
        if self.runs.is_empty() {
            return;
        }
        let runs = std::mem::take(&mut self.runs);
        let (mut line, mut used) = self.prefix(true);
        let mut empty = true;
        // Split runs into words that keep their style.
        let mut words: Vec<(String, Style, bool)> = Vec::new(); // (text, style, space_before)
        let mut space = false;
        for (text, style) in runs {
            for (i, part) in text.split(' ').enumerate() {
                if i > 0 {
                    space = true;
                }
                if part.is_empty() {
                    continue;
                }
                words.push((part.to_string(), style, space));
                space = false;
            }
        }
        for (word, style, space_before) in words {
            let ww = word.width();
            let gap = usize::from(space_before && !empty);
            if !empty && used + gap + ww > self.width {
                self.out.push(Line::from(std::mem::take(&mut line)));
                let (l, u) = self.prefix(false);
                line = l;
                used = u;
                empty = true;
            }
            if space_before && !empty {
                line.push(Span::styled(" ", style));
                used += 1;
            }
            line.push(Span::styled(word, style));
            used += ww;
            empty = false;
        }
        if !empty {
            self.out.push(Line::from(line));
        }
        self.item_marker = None;
    }

    fn blank(&mut self) {
        if self.out.last().is_some_and(|l| !l.spans.is_empty()) {
            self.out.push(Line::default());
        }
    }
}

impl Builder<'_> {
    fn markdown(&mut self, text: &str) {
        let b = self;
        let p = b.p;
        for ev in Parser::new_ext(text, options()) {
            match ev {
                Event::Start(tag) => match tag {
                    Tag::Heading { level, .. } => {
                        b.blank();
                        let mut s = Style::new().fg(p.accent).add_modifier(Modifier::BOLD);
                        if level == HeadingLevel::H1 {
                            s = s.add_modifier(Modifier::UNDERLINED);
                        }
                        b.styles.push(s);
                    }
                    Tag::Paragraph => {
                        if b.lists.is_empty() {
                            b.blank();
                        }
                    }
                    Tag::Emphasis => b.styles.push(Style::new().add_modifier(Modifier::ITALIC)),
                    Tag::Strong => b.styles.push(Style::new().add_modifier(Modifier::BOLD).fg(p.strong)),
                    Tag::Strikethrough => b.styles.push(Style::new().add_modifier(Modifier::CROSSED_OUT)),
                    Tag::Link { dest_url, .. } => {
                        b.styles.push(Style::new().fg(p.link).add_modifier(Modifier::UNDERLINED));
                        b.link = Some(dest_url.to_string());
                    }
                    Tag::BlockQuote(_) => {
                        b.flush();
                        b.blank();
                        b.quote += 1;
                        b.styles.push(Style::new().fg(p.quote));
                    }
                    Tag::List(start) => {
                        b.flush();
                        if b.lists.is_empty() {
                            b.blank();
                        }
                        b.lists.push(start);
                    }
                    Tag::Item => {
                        b.flush();
                        let marker = match b.lists.last_mut() {
                            Some(Some(n)) => {
                                let m = format!("{n}. ");
                                *n += 1;
                                m
                            }
                            _ => "• ".to_string(),
                        };
                        b.item_marker = Some(marker);
                    }
                    Tag::CodeBlock(_) => {
                        b.flush();
                        b.blank();
                        b.in_code = true;
                    }
                    _ => {}
                },
                Event::End(end) => match end {
                    TagEnd::Heading(_) => {
                        b.flush();
                        b.styles.pop();
                    }
                    TagEnd::Paragraph => b.flush(),
                    TagEnd::Emphasis | TagEnd::Strong | TagEnd::Strikethrough => {
                        b.styles.pop();
                    }
                    TagEnd::Link => {
                        b.styles.pop();
                        if let Some(url) = b.link.take() {
                            b.runs.push((format!(" ({url})"), Style::new().fg(p.faint)));
                        }
                    }
                    TagEnd::BlockQuote(_) => {
                        b.flush();
                        b.quote = b.quote.saturating_sub(1);
                        b.styles.pop();
                    }
                    TagEnd::List(_) => {
                        b.flush();
                        b.lists.pop();
                    }
                    TagEnd::Item => b.flush(),
                    TagEnd::CodeBlock => {
                        b.in_code = false;
                        b.blank();
                    }
                    _ => {}
                },
                Event::Text(t) if b.in_code => {
                    for l in t.lines() {
                        b.out.push(Line::from(vec![
                            Span::raw("  "),
                            Span::styled(l.to_string(), Style::new().fg(p.link).bg(p.sel_idle)),
                        ]));
                    }
                }
                Event::Text(t) => {
                    let s = b.style();
                    b.runs.push((t.to_string(), s));
                }
                Event::Code(t) => {
                    let s = Style::new().fg(p.link).bg(p.sel_idle);
                    b.runs.push((t.to_string(), s));
                }
                Event::SoftBreak => {
                    let s = b.style();
                    b.runs.push((" ".into(), s));
                }
                Event::HardBreak => b.flush(),
                Event::Rule => {
                    b.flush();
                    b.blank();
                    b.out.push(Line::from(Span::styled("─".repeat(b.width.min(24)), Style::new().fg(p.rule))));
                }
                Event::TaskListMarker(done) => {
                    let s = Style::new().fg(p.accent);
                    b.runs.push((if done { "☑ " } else { "☐ " }.into(), s));
                }
                _ => {}
            }
        }
    }
}

/// Render Markdown into styled lines for the compose preview.
pub fn preview(body: &str, p: &Palette, width: usize) -> Vec<Line<'static>> {
    let (main, sig, tail) = parts(body);
    let mut b = Builder {
        p,
        width: width.max(10),
        out: Vec::new(),
        runs: Vec::new(),
        styles: Vec::new(),
        lists: Vec::new(),
        quote: 0,
        item_marker: None,
        in_code: false,
        link: None,
    };
    b.markdown(main);
    b.flush();
    if let Some(sig) = sig {
        b.blank();
        b.out.push(Line::from(Span::styled("-- ", Style::new().fg(p.faint))));
        for l in sig.lines() {
            b.out.push(Line::from(Span::styled(l.to_string(), Style::new().fg(p.faint))));
        }
    }
    if !tail.is_empty() {
        b.blank();
        b.markdown(tail);
        b.flush();
    }
    while b.out.first().is_some_and(|l| l.spans.is_empty()) {
        b.out.remove(0);
    }
    b.out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::theme::THEMES;

    #[test]
    fn sent_html_is_safe() {
        let html = to_html(
            "Hi <b>there</b>\n\n> On Monday, someone wrote:\n> <img src=\"http://track.example/p.gif\">\n\n[x](javascript:alert(1)) [ok](https://ok.example) ![pic](http://img.example/a.png)",
        );
        assert!(!html.contains("<b>") && html.contains("&lt;b&gt;there&lt;/b&gt;"), "{html}");
        assert!(!html.contains("<img"), "{html}");
        assert!(!html.contains("javascript:"), "{html}");
        assert!(html.contains("<a href=\"https://ok.example\">ok</a>"), "{html}");
        assert!(html.contains("<a href=\"http://img.example/a.png\">pic</a>"), "{html}");
    }

    #[test]
    fn html_and_signature() {
        let html = to_html("Hello **there**\n\n- one\n- two\n\n-- \nAda");
        assert!(html.contains("<strong>there</strong>"));
        assert!(html.contains("<li>one</li>"));
        assert!(html.contains("class=\"signature\""));
    }

    #[test]
    fn quote_below_signature_is_not_signature() {
        let body = "Sounds good\n\n-- \nAda\n\nOn Mon, Bo wrote:\n> hi";
        let (main, sig, tail) = parts(body);
        assert_eq!(main, "Sounds good\n");
        assert_eq!(sig, Some("Ada"));
        assert!(tail.starts_with("On Mon"));
        assert!(to_html(body).contains("<blockquote>"));
    }

    #[test]
    fn preview_wraps() {
        let lines = preview(
            "# Title\n\nSome *words* that go on for a while and wrap.\n\n1. first\n2. second",
            &THEMES[0].p,
            20,
        );
        assert!(lines.len() >= 5);
        for l in &lines {
            assert!(l.width() <= 20, "{l:?}");
        }
    }
}
