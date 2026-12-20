//! HTML mail laid out for the reader, in tuimail's own style: the same
//! quote bars as plain text, headings in the accent, links underlined and
//! clickable, and tables as quiet aligned columns.

use ratatui::{
    style::{Modifier, Style},
    text::{Line, Span},
};

use super::{bold, fg, fmt, is_mono, italic, paint};
use crate::app::Target;
use crate::glyphs::Glyphs;
use crate::html::{self, BOLD, CODE, DIM, ITALIC, Kind, Picture, Run, STRIKE, Table, UNDER, WARN};
use crate::reading::{Copies, Join};
use crate::theme::{Palette, Theme};

/// Lines plus, for each, the clickable spans on it (column, width, target)
/// and how it's copied.
#[derive(Default)]
pub(super) struct Doc {
    pub lines: Vec<Line<'static>>,
    pub targets: Vec<Vec<(u16, u16, Target)>>,
    pub copies: Vec<Copies>,
    /// Pictures drawn over the text: (first line, column, rows, which).
    pub pictures: Vec<Slot>,
}

pub(super) struct Slot {
    pub line: usize,
    pub col: u16,
    pub rows: u16,
    pub key: String,
}

impl Doc {
    pub fn push(&mut self, l: Line<'static>) {
        self.push_with(l, Vec::new());
    }
    pub fn push_with(&mut self, l: Line<'static>, t: Vec<(u16, u16, Target)>) {
        self.lines.push(l);
        self.targets.push(t);
        self.copies.push(Copies::default());
    }
    /// A line that's only there to be looked at.
    pub fn push_decor(&mut self, l: Line<'static>) {
        self.push(l);
        self.copied_as("");
    }
    /// The last line is copied as this, whatever of it is selected.
    pub fn copied_as(&mut self, text: &'static str) {
        if let Some(c) = self.copies.last_mut() {
            c.instead = Some(text);
        }
    }
    /// The lines from `from` on are `source` wrapped. Their first `decor`
    /// columns (quote bars) aren't text, and neither is anything before
    /// `lead` after the first, where they were indented to match.
    pub fn wrapped(&mut self, from: usize, decor: usize, lead: usize, source: &str) {
        if let [only] = &mut self.copies[from..] {
            only.decor = decor as u16;
            return;
        }
        let rows: Vec<String> = self.lines[from..]
            .iter()
            .map(|l| fmt::skip_cols(&l.spans.iter().map(|s| s.content.as_ref()).collect::<String>(), lead))
            .collect();
        for (i, (c, join)) in self.copies[from..].iter_mut().zip(fmt::joins(source, &rows)).enumerate() {
            c.decor = if i == 0 || join == Join::Break { decor } else { lead } as u16;
            c.join = join;
        }
    }
    pub fn blank(&mut self) {
        self.push(Line::default());
    }
    fn last_blank(&self) -> bool {
        self.lines.last().is_none_or(|l| l.spans.iter().all(|s| s.content.trim().is_empty()))
    }
}

/// How a picture can be shown, as the reader knows it now.
pub(super) enum Shown {
    /// Drawn, taking this many rows and columns.
    Drawn { rows: u16, cols: u16, key: String },
    /// Coming from the message or the web.
    Loading,
    /// From the web and not loaded: only its words.
    Withheld,
    /// Couldn't be shown.
    Broken,
}

pub(super) struct Ctx<'a> {
    pub theme: &'a Theme,
    pub g: &'a Glyphs,
    pub width: usize,
    /// How each picture stands, by its address.
    pub picture: &'a dyn Fn(&Picture, usize) -> Shown,
}

fn s(text: impl Into<String>, style: Style) -> Span<'static> {
    Span::styled(text.into(), style)
}

pub(super) fn body(out: &mut Doc, d: &html::Doc, c: &Ctx<'_>) {
    let p = &c.theme.p;
    let bar = if is_mono(p) { fg(p.faint) } else { fg(paint::lerp(p.accent, p.reader, 0.55)) };
    let quote = if c.theme.italic_quotes { italic(p.quote) } else { fg(p.quote) };
    let mut first = true;
    for b in &d.blocks {
        if b.gap && !first && !out.last_blank() {
            out.blank();
        }
        let level = b.quote as usize;
        let mut lead: Vec<Span<'static>> = (0..level).map(|_| s(format!("{} ", c.g.quote), bar)).collect();
        let indent = b.indent.saturating_sub(1) as usize * 3;
        if indent > 0 {
            lead.push(s(" ".repeat(indent), Style::new()));
        }
        let bars = level * (fmt::width(c.g.quote) + 1);
        let lead_w = bars + indent;
        let from = out.lines.len();
        let avail = c.width.saturating_sub(lead_w).max(8);
        let base = if level > 0 { quote } else { fg(p.fg) };
        match &b.kind {
            Kind::Para if b.runs.is_empty() => {
                if !out.last_blank() {
                    out.push(Line::from(lead.clone()));
                }
            }
            Kind::Para => {
                lines(out, &lead, lead_w, &html::wrap(&b.runs, avail), base, p);
                out.wrapped(from, bars, lead_w, &html::plain(&b.runs));
            }
            Kind::Heading(n) => {
                let style = if *n <= 2 { bold(p.accent) } else { bold(p.strong) };
                lines(out, &lead, lead_w, &html::wrap(&b.runs, avail), style, p);
                out.wrapped(from, bars, lead_w, &html::plain(&b.runs));
            }
            Kind::Item(n) => {
                let mark = match n {
                    Some(n) => format!("{n}. "),
                    None => format!("{} ", bullet(c.g, b.indent)),
                };
                let mw = fmt::width(&mark);
                let wrapped = html::wrap(&b.runs, avail.saturating_sub(mw).max(4));
                for (i, l) in wrapped.iter().enumerate() {
                    let mut pre = lead.clone();
                    pre.push(if i == 0 { s(mark.clone(), fg(p.dim)) } else { s(" ".repeat(mw), Style::new()) });
                    lines(out, &pre, lead_w + mw, std::slice::from_ref(l), base, p);
                }
                out.wrapped(from, bars, lead_w + mw, &html::plain(&b.runs));
            }
            Kind::Pre => {
                let code = fg(code_colour(p));
                for raw in html::plain(&b.runs).split('\n') {
                    let run = [Run { text: raw.replace('\t', "    "), style: 0, link: None }];
                    let cut = cut_lines(&run, avail);
                    let first = out.lines.len();
                    lines(out, &lead, lead_w, &cut, code, p);
                    for c in &mut out.copies[first + 1..] {
                        *c = Copies { decor: lead_w as u16, join: Join::Exact, instead: None };
                    }
                }
            }
            Kind::Rule => {
                let n = avail / fmt::width(c.g.rule).max(1);
                let mut l = lead.clone();
                l.push(s(c.g.rule.repeat(n), fg(p.rule)));
                out.push_decor(Line::from(l));
            }
            Kind::Picture(pic) => picture(out, &lead, lead_w, avail, pic, c),
            Kind::Table(t) => table(out, &lead, lead_w, avail, t, base, p),
        }
        for c in &mut out.copies[from..] {
            c.decor = c.decor.max(bars as u16);
        }
        first = false;
    }
}

fn bullet(g: &Glyphs, depth: u8) -> &'static str {
    let ascii = g.quote == "|";
    match (ascii, depth % 3) {
        (true, 1) => "*",
        (true, 2) => "-",
        (true, _) => "+",
        (false, 1) => "•",
        (false, 2) => "◦",
        (false, _) => "▪",
    }
}

pub(super) fn code_colour(p: &Palette) -> ratatui::style::Color {
    if is_mono(p) { p.dim } else { paint::lerp(p.fg, p.accent, 0.4) }
}

/// Lines of preformatted text: cut, not wrapped at spaces.
fn cut_lines(runs: &[Run], width: usize) -> Vec<Vec<Run>> {
    let text = html::plain(runs);
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut w = 0;
    for ch in text.chars() {
        let cw = fmt::width(ch.encode_utf8(&mut [0; 4]));
        if w + cw > width && w > 0 {
            out.push(vec![Run { text: std::mem::take(&mut cur), style: 0, link: None }]);
            w = 0;
        }
        cur.push(ch);
        w += cw;
    }
    out.push(vec![Run { text: cur, style: 0, link: None }]);
    out
}

pub(super) fn run_style(r: &Run, base: Style, p: &Palette) -> Style {
    let mut st = base;
    if r.style & BOLD != 0 {
        st = st.add_modifier(Modifier::BOLD);
        if base.fg == Some(p.fg) {
            st = st.fg(p.strong);
        }
    }
    if r.style & ITALIC != 0 {
        st = st.add_modifier(Modifier::ITALIC);
    }
    if r.style & CODE != 0 {
        st = st.fg(code_colour(p));
    }
    if r.style & STRIKE != 0 {
        st = st.add_modifier(Modifier::CROSSED_OUT);
    }
    if r.style & UNDER != 0 {
        st = st.add_modifier(Modifier::UNDERLINED);
    }
    if r.style & DIM != 0 {
        st = st.fg(p.faint).add_modifier(Modifier::ITALIC);
    }
    if r.link.is_some() {
        st = st.fg(p.link).add_modifier(Modifier::UNDERLINED);
    }
    if r.style & WARN != 0 {
        st = st.fg(p.flag);
    }
    st
}

/// Push wrapped lines, each after `lead`, noting where the links are.
fn lines(out: &mut Doc, lead: &[Span<'static>], lead_w: usize, wrapped: &[Vec<Run>], base: Style, p: &Palette) {
    for l in wrapped {
        let mut spans = lead.to_vec();
        let mut targets = Vec::new();
        let mut col = lead_w as u16;
        for r in l {
            let w = fmt::width(&r.text) as u16;
            if let Some(url) = &r.link {
                let trimmed = r.text.trim_end();
                targets.push((col, fmt::width(trimmed) as u16, Target::Link(url.to_string())));
            }
            spans.push(s(r.text.clone(), run_style(r, base, p)));
            col += w;
        }
        out.push_with(Line::from(spans), targets);
    }
}

fn picture(out: &mut Doc, lead: &[Span<'static>], lead_w: usize, avail: usize, pic: &Picture, c: &Ctx<'_>) {
    let p = &c.theme.p;
    let alt = pic.alt.trim();
    let shown = (c.picture)(pic, avail);
    let words = |out: &mut Doc, note: &str| {
        let mut spans = lead.to_vec();
        let label = if alt.is_empty() { note.to_string() } else { alt.to_string() };
        let text = format!("{} {}", c.g.picture, fmt::truncate(&label, avail.saturating_sub(2)));
        let w = fmt::width(&text) as u16;
        let style = if pic.link.is_some() { fg(p.link).add_modifier(Modifier::ITALIC) } else { italic(p.faint) };
        spans.push(s(text, style));
        let targets = pic.link.iter().map(|l| (lead_w as u16, w, Target::Link(l.to_string()))).collect();
        out.push_with(Line::from(spans), targets);
    };
    match shown {
        Shown::Drawn { rows, cols, key } => {
            let first = out.lines.len();
            for _ in 0..rows {
                let targets = pic.link.iter().map(|l| (lead_w as u16, cols, Target::Link(l.to_string()))).collect();
                out.push_with(Line::from(lead.to_vec()), targets);
                out.copied_as("");
            }
            out.pictures.push(Slot { line: first, col: lead_w as u16, rows, key });
        }
        Shown::Loading => words(out, "picture · loading"),
        Shown::Broken => words(out, "picture that couldn't be shown"),
        Shown::Withheld => {
            // Words only; a picture with none says nothing.
            if !alt.is_empty() {
                words(out, "");
            }
        }
    }
}

fn is_number(t: &str) -> bool {
    let t = t.trim();
    !t.is_empty()
        && t.chars().any(|c| c.is_ascii_digit())
        && t.chars().all(|c| c.is_ascii_digit() || " .,%+-−–$€£¥×x".contains(c) || c.is_alphabetic() && t.len() <= 12)
        && t.chars().filter(|c| c.is_alphabetic()).count() <= 3
}

fn table(out: &mut Doc, lead: &[Span<'static>], lead_w: usize, avail: usize, t: &Table, base: Style, p: &Palette) {
    let cols = t.rows.iter().map(Vec::len).max().unwrap_or(0);
    if cols == 0 {
        return;
    }
    let gap = 3;
    let cell_text = |r: usize, c: usize| t.rows[r].get(c).map(|cell| html::plain(cell)).unwrap_or_default();
    let mut natural = vec![0usize; cols];
    let mut least = vec![1usize; cols];
    for (ri, row) in t.rows.iter().enumerate() {
        for ci in 0..row.len() {
            let text = cell_text(ri, ci);
            for l in text.split('\n') {
                natural[ci] = natural[ci].max(fmt::width(l));
                for w in l.split_whitespace() {
                    least[ci] = least[ci].max(fmt::width(w).min(14));
                }
            }
        }
    }
    let room = avail.saturating_sub(gap * (cols - 1));
    let widths: Vec<usize> = if natural.iter().sum::<usize>() <= room {
        natural.clone()
    } else if least.iter().sum::<usize>() <= room {
        let extra = room - least.iter().sum::<usize>();
        let want: usize = natural.iter().zip(&least).map(|(n, l)| n.saturating_sub(*l)).sum::<usize>().max(1);
        natural.iter().zip(&least).map(|(n, l)| l + extra * n.saturating_sub(*l) / want).collect()
    } else {
        // Too narrow for columns: each row as "heading: value" lines.
        stacked(out, lead, lead_w, avail, t, base, p);
        return;
    };
    let numeric: Vec<bool> = (0..cols)
        .map(|ci| {
            let mut any = false;
            let all = (t.head..t.rows.len()).all(|ri| {
                let tx = cell_text(ri, ci);
                any |= !tx.trim().is_empty();
                tx.trim().is_empty() || is_number(&tx)
            });
            all && any
        })
        .collect();
    let total: usize = widths.iter().sum::<usize>() + gap * (cols - 1);
    let tall = t.rows.iter().enumerate().any(|(ri, row)| {
        row.iter()
            .enumerate()
            .any(|(ci, cell)| html::wrap(cell, widths[ci].max(1)).len() > 1 || cell_text(ri, ci).contains('\n'))
    });
    for (ri, row) in t.rows.iter().enumerate() {
        let wrapped: Vec<Vec<Vec<Run>>> = (0..cols)
            .map(|ci| row.get(ci).map(|cell| html::wrap(cell, widths[ci].max(1))).unwrap_or_default())
            .collect();
        let height = wrapped.iter().map(Vec::len).max().unwrap_or(1).max(1);
        let head = ri < t.head;
        let style = if head { bold(p.strong) } else { base };
        for li in 0..height {
            let mut spans = lead.to_vec();
            let mut targets = Vec::new();
            let mut col = lead_w;
            for ci in 0..cols {
                let line = wrapped[ci].get(li).cloned().unwrap_or_default();
                let w = line.iter().map(|r| fmt::width(&r.text)).sum::<usize>();
                let pad = widths[ci].saturating_sub(w);
                let right = numeric[ci];
                if right && pad > 0 {
                    spans.push(s(" ".repeat(pad), Style::new()));
                }
                let mut at = col + if right { pad } else { 0 };
                for r in &line {
                    let rw = fmt::width(&r.text);
                    if let Some(url) = &r.link {
                        targets.push((at as u16, rw as u16, Target::Link(url.to_string())));
                    }
                    spans.push(s(r.text.clone(), run_style(r, style, p)));
                    at += rw;
                }
                if !right && ci + 1 < cols {
                    spans.push(s(" ".repeat(pad), Style::new()));
                }
                if ci + 1 < cols {
                    spans.push(s(" ".repeat(gap), Style::new()));
                }
                col += widths[ci] + gap;
            }
            out.push_with(Line::from(spans), targets);
        }
        let last = ri + 1 == t.rows.len();
        if (head && ri + 1 == t.head) || (tall && !last) {
            let mut spans = lead.to_vec();
            let rule = if head { "─" } else { "┄" };
            spans.push(s(rule.repeat(total), fg(p.rule)));
            out.push_decor(Line::from(spans));
        }
    }
}

fn stacked(out: &mut Doc, lead: &[Span<'static>], lead_w: usize, avail: usize, t: &Table, base: Style, p: &Palette) {
    let heads: Vec<String> = if t.head > 0 { t.rows[0].iter().map(|c| html::plain(c)).collect() } else { Vec::new() };
    for (ri, row) in t.rows.iter().enumerate().skip(t.head) {
        if ri > t.head && !out.last_blank() {
            out.push(Line::from(lead.to_vec()));
        }
        for (ci, cell) in row.iter().enumerate() {
            let mut runs = Vec::new();
            if let Some(h) = heads.get(ci).filter(|h| !h.trim().is_empty()) {
                runs.push(Run { text: format!("{}: ", h.trim()), style: BOLD, link: None });
            }
            runs.extend(cell.iter().cloned());
            if html::plain(&runs).trim().is_empty() {
                continue;
            }
            let from = out.lines.len();
            lines(out, lead, lead_w, &html::wrap(&runs, avail), base, p);
            out.wrapped(from, 0, lead_w, &html::plain(&runs));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::glyphs::{IconSet, glyphs};
    use crate::theme::THEMES;

    fn render(html: &str, width: usize) -> Vec<String> {
        let g = glyphs(IconSet::Unicode, true);
        let none = |_: &Picture, _: usize| Shown::Withheld;
        let c = Ctx { theme: &THEMES[0], g: &g, width, picture: &none };
        let mut d = Doc::default();
        body(&mut d, &html::parse(html), &c);
        d.lines
            .iter()
            .map(|l| l.spans.iter().map(|s| s.content.as_ref()).collect::<String>().trim_end().to_string())
            .collect()
    }

    #[test]
    fn tables_line_up() {
        let t = "<table><tr><th>Item</th><th>Qty</th><th>Price</th></tr>\
                 <tr><td>Notebook, dotted</td><td>2</td><td>€12.00</td></tr>\
                 <tr><td>Pens</td><td>10</td><td>€4.50</td></tr></table>";
        assert_eq!(
            render(t, 60),
            vec![
                "Item               Qty    Price",
                "───────────────────────────────",
                "Notebook, dotted     2   €12.00",
                "Pens                10    €4.50",
            ]
        );
        // Too narrow for columns: one fact per line.
        assert_eq!(render(t, 9)[..3], ["Item:", "Notebook,", "dotted"]);
    }

    #[test]
    fn lists_quotes_and_links() {
        let lines = render(
            "<p>Hello <a href=\"https://kiln.example/a\">there</a></p><ul><li>one</li><li>two<ol><li>deep</li></ol></li></ul>\
             <blockquote><p>quoted text</p></blockquote><hr>",
            40,
        );
        assert_eq!(
            lines,
            vec!["Hello there", "", "• one", "• two", "   1. deep", "", "▏ quoted text", "", &"─".repeat(40)]
        );
    }
}
