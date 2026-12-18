//! HTML mail, read into a few kinds of block that the reader lays out in
//! tuimail's own style. Nothing here fetches or runs anything: styles,
//! scripts and the sender's colours are dropped, hidden text stays hidden,
//! and pictures are only noted, for the reader to show or leave out.

use std::collections::{HashMap, HashSet};
use std::rc::Rc;

use scraper::{ElementRef, Html, node::Node};
use unicode_width::UnicodeWidthStr;

pub const BOLD: u8 = 1;
pub const ITALIC: u8 = 2;
pub const CODE: u8 = 4;
pub const STRIKE: u8 = 8;
pub const UNDER: u8 = 16;
/// A link whose text names a different site from where it goes.
pub const WARN: u8 = 32;
/// Quiet text: a picture's description.
pub const DIM: u8 = 64;

/// Past this, the rest of a message is read as plain text.
const MAX_DEPTH: usize = 200;
/// Mail bigger than this is cut, so a huge message can't stall the reader.
const MAX_HTML: usize = 2_000_000;

#[derive(Clone, Debug, PartialEq)]
pub struct Run {
    pub text: String,
    pub style: u8,
    pub link: Option<Rc<str>>,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Src {
    /// A part of the message, by Content-ID.
    Cid(String),
    /// On the web: only fetched when asked.
    Web(String),
    /// A data: URL, carried in the mail itself.
    Data(String),
}

#[derive(Clone, Debug, PartialEq)]
pub struct Picture {
    pub src: Src,
    pub alt: String,
    pub link: Option<Rc<str>>,
    pub width: Option<u32>,
    pub height: Option<u32>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Table {
    /// Rows of cells; a cell is a run of text that may hold line breaks.
    pub rows: Vec<Vec<Vec<Run>>>,
    /// How many of the first rows are headings.
    pub head: usize,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Kind {
    Para,
    Heading(u8),
    /// A list item: its number, or a bullet.
    Item(Option<u32>),
    Pre,
    Rule,
    Picture(Picture),
    Table(Table),
}

#[derive(Clone, Debug, PartialEq)]
pub struct Block {
    pub kind: Kind,
    pub runs: Vec<Run>,
    pub quote: u8,
    /// List nesting.
    pub indent: u8,
    /// Wants a blank line before it (paragraphs, headings, lists…, but not
    /// the plain divs mail apps use for each line).
    pub gap: bool,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Doc {
    pub blocks: Vec<Block>,
}

impl Doc {
    pub fn pictures(&self) -> impl Iterator<Item = &Picture> {
        self.blocks.iter().filter_map(|b| match &b.kind {
            Kind::Picture(p) => Some(p),
            _ => None,
        })
    }
}

pub fn parse(html: &str) -> Doc {
    let html = if html.len() > MAX_HTML {
        let cut = (0..=MAX_HTML).rev().find(|i| html.is_char_boundary(*i)).unwrap_or(0);
        &html[..cut]
    } else {
        html
    };
    let shallow = flatten_deep(html, DEEPEST_TAGS);
    let dom = Html::parse_document(&shallow);
    let mut w = Walk { hidden: hidden_selectors(&dom), ..Walk::default() };
    w.children(dom.root_element(), 0);
    w.flush();
    Doc { blocks: w.blocks }
}

/// Containers nested deeper than this lose their tags (not their text)
/// before parsing: the HTML parser slows down with the square of the depth,
/// and a sender chooses the depth.
const DEEPEST_TAGS: usize = 400;

/// Elements that never hold others, or whose end tags may be left out:
/// they don't make the HTML deeper.
fn shallow_tag(name: &[u8]) -> bool {
    const TAGS: &[&[u8]] = &[
        b"br",
        b"img",
        b"hr",
        b"meta",
        b"link",
        b"input",
        b"wbr",
        b"col",
        b"area",
        b"base",
        b"embed",
        b"param",
        b"source",
        b"track",
        b"p",
        b"li",
        b"dt",
        b"dd",
        b"td",
        b"th",
        b"tr",
        b"option",
        b"optgroup",
        b"tbody",
        b"thead",
        b"tfoot",
        b"colgroup",
        b"caption",
        b"rp",
        b"rt",
    ];
    TAGS.iter().any(|t| t.eq_ignore_ascii_case(name))
}

/// The HTML with tags past `limit` levels of nesting left out.
pub fn flatten_deep(html: &str, limit: usize) -> std::borrow::Cow<'_, str> {
    let b = html.as_bytes();
    // Shallow by count alone: nothing to do.
    if b.iter().filter(|&&c| c == b'<').count() <= limit {
        return std::borrow::Cow::Borrowed(html);
    }
    let mut out = String::with_capacity(html.len());
    let mut open: Vec<&[u8]> = Vec::new();
    let mut dropped: HashMap<Vec<u8>, usize> = HashMap::new();
    let (mut i, mut copied) = (0, 0);
    while let Some(off) = b[i..].iter().position(|&c| c == b'<') {
        let at = i + off;
        let rest = &b[at..];
        // Comments, doctypes and the like: passed over whole.
        if rest.starts_with(b"<!--") {
            i = html[at + 4..].find("-->").map(|e| at + 4 + e + 3).unwrap_or(b.len());
            continue;
        }
        let end_tag = rest.get(1) == Some(&b'/');
        let name_at = at + 1 + end_tag as usize;
        let name_len = b[name_at..].iter().take_while(|c| c.is_ascii_alphanumeric()).count();
        if name_len == 0 || !b[name_at].is_ascii_alphabetic() {
            i = at + 1;
            continue;
        }
        let name = &b[name_at..name_at + name_len];
        let Some(close) = b[name_at..].iter().position(|&c| c == b'>').map(|p| name_at + p + 1) else { break };
        // Script, style and the like hold text, not tags.
        for raw in [&b"script"[..], b"style", b"textarea", b"title", b"xmp"] {
            if !end_tag && raw.eq_ignore_ascii_case(name) {
                let to = (close..b.len())
                    .find(|&k| {
                        b[k] == b'<'
                            && b.get(k + 1) == Some(&b'/')
                            && b.get(k + 2..k + 2 + raw.len()).is_some_and(|n| n.eq_ignore_ascii_case(raw))
                    })
                    .unwrap_or(b.len());
                i = to;
                break;
            }
        }
        if i > close {
            continue;
        }
        let self_closing = b[close - 2] == b'/';
        let mut keep = true;
        if !shallow_tag(name) && !self_closing {
            if !end_tag {
                if open.len() >= limit {
                    *dropped.entry(name.to_ascii_lowercase()).or_default() += 1;
                    keep = false;
                } else {
                    open.push(name);
                }
            } else if let Some(n) = dropped.get_mut(&name.to_ascii_lowercase()).filter(|n| **n > 0) {
                *n -= 1;
                keep = false;
            } else if let Some(p) = open.iter().rposition(|o| o.eq_ignore_ascii_case(name)) {
                open.truncate(p);
            }
        }
        if !keep {
            out.push_str(&html[copied..at]);
            copied = close;
        }
        i = close;
    }
    out.push_str(&html[copied..]);
    std::borrow::Cow::Owned(out)
}

/// A mail's HTML made safe to open in a browser: nothing runs, and nothing
/// is fetched from the web (no tracking pixels), whatever the mail says.
pub fn for_browser(html: &str) -> String {
    const GUARD: &str = "<meta charset=\"utf-8\"><meta http-equiv=\"Content-Security-Policy\" \
        content=\"default-src 'none'; img-src data: cid:; style-src 'unsafe-inline'; font-src data:; \
        form-action 'none'; base-uri 'none'\"><meta name=\"referrer\" content=\"no-referrer\">";
    format!("{GUARD}\n{html}")
}

/// The message as plain text: for search, previews and quoting in replies.
pub fn to_text(html: &str) -> String {
    text_of(&parse(html))
}

pub fn text_of(doc: &Doc) -> String {
    let mut out = String::new();
    let mut first = true;
    for b in &doc.blocks {
        let quote = "> ".repeat(b.quote as usize);
        let indent = "  ".repeat(b.indent.saturating_sub(1) as usize);
        let lines: Vec<String> = match &b.kind {
            Kind::Rule => vec!["---".into()],
            Kind::Picture(p) if p.alt.trim().is_empty() => continue,
            Kind::Picture(p) => vec![format!("[{}]", p.alt.trim())],
            Kind::Table(t) => t
                .rows
                .iter()
                .map(|r| r.iter().map(|c| plain(c).replace('\n', " ")).collect::<Vec<_>>().join("  ·  "))
                .collect(),
            Kind::Item(n) => {
                let mark = n.map(|n| format!("{n}. ")).unwrap_or_else(|| "• ".into());
                plain(&b.runs)
                    .split('\n')
                    .enumerate()
                    .map(|(i, l)| if i == 0 { format!("{mark}{l}") } else { format!("  {l}") })
                    .collect()
            }
            _ => plain(&b.runs).split('\n').map(str::to_string).collect(),
        };
        if b.gap && !first {
            out.push_str(quote.trim_end());
            out.push('\n');
        }
        first = false;
        for l in lines {
            out.push_str(&quote);
            out.push_str(&indent);
            out.push_str(&l);
            out.push('\n');
        }
    }
    out.trim_end().to_string()
}

pub fn plain(runs: &[Run]) -> String {
    runs.iter().map(|r| r.text.as_str()).collect()
}

// ── reading the tree ─────────────────────────────────────────────────────

#[derive(Default)]
struct Walk {
    blocks: Vec<Block>,
    cur: Vec<Run>,
    kind: Option<Kind>,
    quote: u8,
    indent: u8,
    style: u8,
    link: Option<Rc<str>>,
    /// Open lists: ordered, and the next number.
    lists: Vec<(bool, u32)>,
    pre: u32,
    gap: bool,
    /// Classes and ids the mail's own style sheet hides.
    hidden: HashSet<String>,
}

impl Walk {
    fn children(&mut self, el: ElementRef<'_>, depth: usize) {
        for child in el.children() {
            match child.value() {
                Node::Text(t) => self.text(t),
                Node::Element(_) => {
                    if let Some(e) = ElementRef::wrap(child) {
                        self.element(e, depth + 1);
                    }
                }
                _ => {}
            }
        }
    }

    fn text(&mut self, t: &str) {
        let t: String = t.chars().filter(|c| !invisible(*c)).collect();
        if self.pre > 0 {
            self.push(&t);
            return;
        }
        let mut s = String::with_capacity(t.len());
        let mut space = false;
        for c in t.chars() {
            if c.is_whitespace() {
                space = true;
            } else {
                if space {
                    s.push(' ');
                }
                space = false;
                s.push(c);
            }
        }
        if space {
            s.push(' ');
        }
        if s.starts_with(' ') && self.at_line_start() {
            s.remove(0);
        }
        self.push(&s);
    }

    fn at_line_start(&self) -> bool {
        self.cur.last().is_none_or(|r| r.text.ends_with(' ') || r.text.ends_with('\n') || r.text.is_empty())
    }

    fn push(&mut self, s: &str) {
        if s.is_empty() {
            return;
        }
        if let Some(last) = self.cur.last_mut()
            && last.style == self.style
            && last.link == self.link
        {
            last.text.push_str(s);
            return;
        }
        self.cur.push(Run { text: s.to_string(), style: self.style, link: self.link.clone() });
    }

    fn line_break(&mut self) {
        if let Some(last) = self.cur.last_mut()
            && last.text.ends_with(' ')
        {
            last.text.pop();
        }
        let style = self.style;
        self.style = 0;
        self.push("\n");
        self.style = style;
    }

    /// End the block being built.
    fn flush(&mut self) {
        let kind = self.kind.take().unwrap_or(Kind::Para);
        let mut runs = std::mem::take(&mut self.cur);
        let had_break = runs.iter().any(|r| r.text.contains('\n'));
        if kind != Kind::Pre {
            // Trim the ends.
            while let Some(r) = runs.last_mut() {
                let t = r.text.trim_end().len();
                r.text.truncate(t);
                if r.text.is_empty() {
                    runs.pop();
                } else {
                    break;
                }
            }
            while let Some(r) = runs.first_mut() {
                let t = r.text.trim_start().to_string();
                r.text = t;
                if r.text.is_empty() {
                    runs.remove(0);
                } else {
                    break;
                }
            }
        } else if let Some(r) = runs.first_mut()
            && r.text.starts_with('\n')
        {
            r.text.remove(0);
        }
        if runs.iter().all(|r| r.text.trim().is_empty()) {
            // A line holding only a break is a blank line on purpose.
            if had_break && matches!(kind, Kind::Para) {
                self.blocks.push(Block { kind, runs: Vec::new(), quote: self.quote, indent: self.indent, gap: false });
            }
            return;
        }
        let gap = std::mem::take(&mut self.gap);
        self.blocks.push(Block { kind, runs, quote: self.quote, indent: self.indent, gap });
    }

    fn block(&mut self, kind: Kind) {
        let gap = self.gap;
        self.blocks.push(Block { kind, runs: Vec::new(), quote: self.quote, indent: self.indent, gap });
        self.gap = false;
    }

    fn element(&mut self, el: ElementRef<'_>, depth: usize) {
        let name = el.value().name();
        if matches!(
            name,
            "head"
                | "style"
                | "script"
                | "title"
                | "meta"
                | "link"
                | "noscript"
                | "template"
                | "svg"
                | "math"
                | "object"
                | "embed"
                | "iframe"
                | "input"
                | "select"
                | "textarea"
                | "button"
                | "audio"
                | "video"
                | "canvas"
                | "map"
        ) {
            return;
        }
        let css = Css::of(el.value().attr("style"));
        if el.value().attr("hidden").is_some() || css.hidden() || self.hidden_by_sheet(el) {
            return;
        }
        if depth > MAX_DEPTH {
            for t in el.text() {
                self.text(t);
            }
            return;
        }
        let (style0, link0) = (self.style, self.link.clone());
        self.style |= css.style();
        match name {
            "br" => self.line_break(),
            "wbr" => {}
            "hr" => {
                self.flush();
                self.gap = true;
                self.block(Kind::Rule);
                self.gap = true;
            }
            "img" => self.picture(el, &css),
            "a" => {
                self.link = el.value().attr("href").and_then(safe_link).map(Rc::from).or(link0.clone());
                let start = self.cur.len();
                let first_block = self.blocks.len();
                self.children(el, depth);
                if let Some(href) = self.link.clone().filter(|_| link0.is_none()) {
                    self.check_link(&href, start);
                    // Pictures inside the link open it.
                    for b in &mut self.blocks[first_block..] {
                        if let Kind::Picture(p) = &mut b.kind
                            && p.link.is_none()
                        {
                            p.link = Some(href.clone());
                        }
                    }
                }
            }
            "b" | "strong" => {
                self.style |= BOLD;
                self.children(el, depth);
            }
            "i" | "em" | "cite" | "var" | "dfn" => {
                self.style |= ITALIC;
                self.children(el, depth);
            }
            "code" | "kbd" | "samp" | "tt" => {
                self.style |= CODE;
                self.children(el, depth);
            }
            "s" | "strike" | "del" => {
                self.style |= STRIKE;
                self.children(el, depth);
            }
            "u" | "ins" => {
                self.style |= UNDER;
                self.children(el, depth);
            }
            "q" => {
                self.push("“");
                self.children(el, depth);
                self.push("”");
            }
            "h1" | "h2" | "h3" | "h4" | "h5" | "h6" => {
                self.flush();
                self.gap = true;
                self.kind = Some(Kind::Heading(name.as_bytes()[1] - b'0'));
                self.style |= BOLD;
                self.children(el, depth);
                self.flush();
                self.gap = true;
            }
            "p" | "figure" | "address" | "details" | "fieldset" | "dl" => {
                self.flush();
                self.gap = true;
                self.children(el, depth);
                self.flush();
                self.gap = true;
            }
            "blockquote" => {
                self.flush();
                self.gap = true;
                self.quote = self.quote.saturating_add(1);
                self.children(el, depth);
                self.flush();
                self.quote = self.quote.saturating_sub(1);
                self.gap = true;
            }
            "ul" | "ol" | "menu" => {
                self.flush();
                if self.lists.is_empty() {
                    self.gap = true;
                }
                let start = el.value().attr("start").and_then(|s| s.trim().parse().ok()).unwrap_or(1);
                self.lists.push((name == "ol", start));
                self.indent = self.indent.saturating_add(1);
                self.children(el, depth);
                self.flush();
                self.indent = self.indent.saturating_sub(1);
                self.lists.pop();
                if self.lists.is_empty() {
                    self.gap = true;
                }
            }
            "li" => {
                self.flush();
                let n = match self.lists.last_mut() {
                    Some((true, n)) => {
                        let v = el.value().attr("value").and_then(|s| s.trim().parse().ok()).unwrap_or(*n);
                        *n = v + 1;
                        Some(v)
                    }
                    _ => None,
                };
                if self.lists.is_empty() {
                    self.indent = self.indent.saturating_add(1);
                }
                self.kind = Some(Kind::Item(n));
                self.children(el, depth);
                self.flush();
                if self.lists.is_empty() {
                    self.indent = self.indent.saturating_sub(1);
                }
            }
            "dd" => {
                self.flush();
                self.indent = self.indent.saturating_add(1);
                self.children(el, depth);
                self.flush();
                self.indent = self.indent.saturating_sub(1);
            }
            "pre" | "listing" | "xmp" | "plaintext" => {
                self.flush();
                self.gap = true;
                self.kind = Some(Kind::Pre);
                self.pre += 1;
                self.style |= CODE;
                self.children(el, depth);
                self.pre -= 1;
                self.kind = Some(Kind::Pre);
                self.flush();
                self.gap = true;
            }
            "table" => self.table(el, depth),
            "div" | "section" | "article" | "header" | "footer" | "main" | "nav" | "aside" | "center"
            | "figcaption" | "form" | "summary" | "dt" | "caption" | "body" | "html" | "tr" | "td" | "th" | "tbody"
            | "thead" | "tfoot" | "legend" | "hgroup" | "search" => {
                self.flush();
                self.children(el, depth);
                self.flush();
            }
            _ => self.children(el, depth),
        }
        self.style = style0;
        self.link = link0;
    }

    fn hidden_by_sheet(&self, el: ElementRef<'_>) -> bool {
        if self.hidden.is_empty() {
            return false;
        }
        let v = el.value();
        v.id().is_some_and(|id| self.hidden.contains(&format!("#{id}")))
            || v.classes().any(|c| self.hidden.contains(&format!(".{c}")))
    }

    /// Mark a link whose words name one site but which goes to another.
    fn check_link(&mut self, href: &str, start: usize) {
        let shown: String = self.cur[start.min(self.cur.len())..].iter().map(|r| r.text.as_str()).collect();
        let Some(said) = named_host(shown.trim()) else { return };
        let Some(goes) = host_of(href) else { return };
        if !same_site(&said, &goes) {
            for r in &mut self.cur[start..] {
                r.style |= WARN;
            }
            let style = self.style;
            let link = self.link.take();
            self.style = WARN;
            self.push(&format!(" (goes to {goes})"));
            self.style = style;
            self.link = link;
        }
    }

    fn picture(&mut self, el: ElementRef<'_>, css: &Css) {
        let v = el.value();
        let dim = |attr: &str, prop: &str| {
            v.attr(attr).and_then(|s| s.trim().trim_end_matches("px").parse::<u32>().ok()).or(css.px(prop))
        };
        let (width, height) = (dim("width", "width"), dim("height", "height"));
        let alt = v.attr("alt").unwrap_or("").split_whitespace().collect::<Vec<_>>().join(" ");
        let alt: String = alt.chars().filter(|c| !invisible(*c)).collect();
        // Tracking pixels and spacers.
        if width.is_some_and(|w| w <= 3) || height.is_some_and(|h| h <= 3) {
            return;
        }
        let Some(src) = v.attr("src").map(str::trim).and_then(source) else {
            if !alt.is_empty() {
                self.push(&alt);
            }
            return;
        };
        // Icons and emoji: their words, in the line.
        let small = width.is_some_and(|w| w <= 48) && height.is_none_or(|h| h <= 48)
            || height.is_some_and(|h| h <= 24) && width.is_none_or(|w| w <= 64);
        if small {
            if !alt.is_empty() {
                let style = self.style;
                self.style |= DIM;
                self.push(&alt);
                self.style = style;
            }
            return;
        }
        self.flush();
        self.block(Kind::Picture(Picture { src, alt, link: self.link.clone(), width, height }));
    }

    fn table(&mut self, el: ElementRef<'_>, depth: usize) {
        let rows = rows_of(el);
        if is_data_table(el, &rows) {
            self.flush();
            self.gap = true;
            let mut out = Vec::new();
            let mut head = 0;
            let in_head =
                |r: &ElementRef<'_>| r.parent().and_then(ElementRef::wrap).is_some_and(|p| p.value().name() == "thead");
            for (i, r) in rows.iter().enumerate() {
                let cells = cells_of(*r);
                if head == i && (in_head(r) || cells.iter().all(|c| c.value().name() == "th")) {
                    head += 1;
                }
                let mut row = Vec::new();
                for c in cells {
                    let mut sub = Walk { hidden: std::mem::take(&mut self.hidden), ..Walk::default() };
                    sub.children(c, depth);
                    sub.flush();
                    self.hidden = std::mem::take(&mut sub.hidden);
                    let mut runs: Vec<Run> = Vec::new();
                    for b in sub.blocks {
                        if !runs.is_empty() {
                            runs.push(Run { text: "\n".into(), style: 0, link: None });
                        }
                        match b.kind {
                            Kind::Picture(p) => {
                                if !p.alt.is_empty() {
                                    runs.push(Run { text: p.alt, style: DIM, link: p.link });
                                }
                            }
                            _ => runs.extend(b.runs),
                        }
                    }
                    if c.value().name() == "th" {
                        runs.iter_mut().for_each(|r| r.style |= BOLD);
                    }
                    row.push(runs);
                }
                out.push(row);
            }
            if head == out.len() {
                head = 0;
            }
            self.block(Kind::Table(Table { rows: out, head }));
            self.gap = true;
            return;
        }
        // A table used for layout: its cells, one after another.
        self.flush();
        for r in rows {
            let cells = cells_of(r);
            let inline = cells.len() > 1 && cells.iter().all(|c| short_inline(*c));
            if inline {
                // A row of short things (links, labels): one line.
                let mut first = true;
                for c in cells {
                    if c.text().all(|t| t.trim().chars().all(invisible_or_space)) && !has_picture(c) {
                        continue;
                    }
                    if !first {
                        let style = self.style;
                        self.style = DIM;
                        self.push("  ·  ");
                        self.style = style;
                    }
                    first = false;
                    self.children(c, depth);
                }
                self.flush();
            } else {
                for c in cells {
                    self.flush();
                    self.children(c, depth);
                    self.flush();
                }
            }
        }
    }
}

fn invisible(c: char) -> bool {
    matches!(c, '\u{200B}'..='\u{200D}' | '\u{2060}'..='\u{2064}' | '\u{FEFF}' | '\u{034F}' | '\u{00AD}' | '\u{180E}' | '\u{061C}' | '\u{115F}' | '\u{1160}' | '\u{3164}' | '\u{FFA0}')
}

fn invisible_or_space(c: char) -> bool {
    invisible(c) || c.is_whitespace()
}

fn rows_of<'a>(table: ElementRef<'a>) -> Vec<ElementRef<'a>> {
    let mut rows = Vec::new();
    for c in table.child_elements() {
        match c.value().name() {
            "tr" => rows.push(c),
            "thead" | "tbody" | "tfoot" => rows.extend(c.child_elements().filter(|r| r.value().name() == "tr")),
            _ => {}
        }
    }
    rows
}

fn cells_of<'a>(row: ElementRef<'a>) -> Vec<ElementRef<'a>> {
    row.child_elements().filter(|c| matches!(c.value().name(), "td" | "th")).collect()
}

fn has_picture(el: ElementRef<'_>) -> bool {
    el.descendent_elements().any(|d| d.value().name() == "img")
}

fn short_inline(cell: ElementRef<'_>) -> bool {
    let text: String = cell.text().collect();
    let words = text.split_whitespace().count();
    words <= 5
        && !cell.descendent_elements().any(|d| {
            matches!(d.value().name(), "table" | "p" | "ul" | "ol" | "blockquote" | "pre" | "h1" | "h2" | "h3")
                || d.value().name() == "img" && {
                    let w = d.value().attr("width").and_then(|s| s.trim().trim_end_matches("px").parse::<u32>().ok());
                    w.is_none_or(|w| w > 48)
                }
        })
}

/// A table of facts (with headings, or short cells in rows and columns),
/// rather than one used to lay out a newsletter.
fn is_data_table(table: ElementRef<'_>, rows: &[ElementRef<'_>]) -> bool {
    if table.value().attr("role").is_some_and(|r| r.eq_ignore_ascii_case("presentation")) {
        return false;
    }
    if table.descendent_elements().skip(1).any(|d| d.value().name() == "table") {
        return false;
    }
    let counts: Vec<usize> = rows.iter().map(|r| cells_of(*r).len()).collect();
    let cols = counts.iter().copied().max().unwrap_or(0);
    if rows.len() < 2 || cols < 2 || counts.iter().filter(|&&n| n == cols).count() < 2 {
        return false;
    }
    let blocky = table.descendent_elements().any(|d| {
        matches!(d.value().name(), "ul" | "ol" | "blockquote" | "pre" | "h1" | "h2")
            || d.value().name() == "img" && {
                let w = d.value().attr("width").and_then(|s| s.trim().trim_end_matches("px").parse::<u32>().ok());
                w.is_none_or(|w| w > 48)
            }
    });
    if blocky {
        return false;
    }
    let marked = table.descendent_elements().any(|d| matches!(d.value().name(), "th" | "thead" | "caption"))
        || table.value().attr("border").and_then(|b| b.trim().parse::<u32>().ok()).is_some_and(|b| b > 0);
    let short =
        rows.iter().flat_map(|r| cells_of(*r)).all(|c| c.text().collect::<String>().trim().chars().count() <= 60);
    marked || short
}

/// Read a picture's address. Anything but cid:, data:image and https/http is dropped.
fn source(s: &str) -> Option<Src> {
    let lower = s.get(..12).unwrap_or(s).to_ascii_lowercase();
    if lower.starts_with("cid:") {
        let id = s[4..].trim().trim_start_matches('<').trim_end_matches('>');
        return Some(Src::Cid(percent_decode(id)));
    }
    if lower.starts_with("data:image/") {
        return Some(Src::Data(s.to_string()));
    }
    if lower.starts_with("https://") || lower.starts_with("http://") {
        return Some(Src::Web(s.to_string()));
    }
    if lower.starts_with("//") {
        return Some(Src::Web(format!("https:{s}")));
    }
    None
}

/// Decode %xx and + in a link's query.
pub fn url_decode(s: &str) -> String {
    percent_decode(&s.replace('+', " "))
}

fn percent_decode(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%'
            && let Some(v) = s.get(i + 1..i + 3).and_then(|h| u8::from_str_radix(h, 16).ok())
        {
            out.push(v);
            i += 3;
            continue;
        }
        out.push(b[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// Links the reader may open: the web and mail addresses.
pub fn safe_link(href: &str) -> Option<String> {
    let h = href.trim();
    let lower = h.get(..8).unwrap_or(h).to_ascii_lowercase();
    let ok = lower.starts_with("https://") || lower.starts_with("http://") || lower.starts_with("mailto:");
    (ok && !h.chars().any(|c| c.is_control() || c == ' ')).then(|| h.to_string())
}

pub fn host_of(url: &str) -> Option<String> {
    let rest = url.split_once("://")?.1;
    let host = rest.split(['/', '?', '#']).next()?;
    let host = host.rsplit('@').next()?;
    let host = host.split(':').next()?.trim_end_matches('.').to_ascii_lowercase();
    (!host.is_empty()).then_some(host)
}

/// The site link text names, if it looks like an address ("paypal.com",
/// "https://www.paypal.com/signin").
fn named_host(text: &str) -> Option<String> {
    if text.contains(' ') || !text.contains('.') {
        return None;
    }
    let t = text.trim_end_matches(['/', '.']);
    let t = if t.contains("://") { t.to_string() } else { format!("https://{t}") };
    let host = host_of(&t)?;
    let tld = host.rsplit('.').next()?;
    (tld.len() >= 2 && tld.chars().all(|c| c.is_ascii_alphabetic()) && host.contains('.')).then_some(host)
}

fn same_site(a: &str, b: &str) -> bool {
    let strip = |h: &str| h.strip_prefix("www.").unwrap_or(h).to_string();
    let (a, b) = (strip(a), strip(b));
    a == b || b.ends_with(&format!(".{a}")) || a.ends_with(&format!(".{b}"))
}

// ── a little CSS ─────────────────────────────────────────────────────────

struct Css(Vec<(String, String)>);

impl Css {
    fn of(style: Option<&str>) -> Css {
        Css(style.map(declarations).unwrap_or_default())
    }
    fn get(&self, prop: &str) -> Option<&str> {
        self.0.iter().rev().find(|(k, _)| k == prop).map(|(_, v)| v.as_str())
    }
    fn hidden(&self) -> bool {
        let zero = |v: Option<&str>| v.is_some_and(|v| v.trim_end_matches("px").trim() == "0");
        self.get("display") == Some("none")
            || self.get("visibility") == Some("hidden")
            || self.get("opacity").is_some_and(|v| v.parse::<f32>().is_ok_and(|o| o < 0.05))
            || zero(self.get("max-height")) && self.get("overflow") == Some("hidden")
            || zero(self.get("max-width")) && self.get("overflow") == Some("hidden")
    }
    fn style(&self) -> u8 {
        let mut s = 0;
        if let Some(w) = self.get("font-weight")
            && (w == "bold" || w == "bolder" || w.parse::<u32>().is_ok_and(|n| n >= 600))
        {
            s |= BOLD;
        }
        if self.get("font-style").is_some_and(|v| v == "italic" || v == "oblique") {
            s |= ITALIC;
        }
        if self.get("text-decoration").or(self.get("text-decoration-line")).is_some_and(|v| v.contains("line-through"))
        {
            s |= STRIKE;
        }
        s
    }
    fn px(&self, prop: &str) -> Option<u32> {
        let v = self.get(prop)?;
        v.strip_suffix("px").unwrap_or(v).trim().parse::<f32>().ok().map(|f| f as u32)
    }
}

fn declarations(s: &str) -> Vec<(String, String)> {
    s.split(';')
        .filter_map(|d| {
            let (k, v) = d.split_once(':')?;
            let v = v.trim().trim_end_matches("!important").trim().to_ascii_lowercase();
            Some((k.trim().to_ascii_lowercase(), v))
        })
        .collect()
}

/// Simple `.class` and `#id` rules in the mail's style sheets that hide
/// things, outside any @media block (preview text, mostly).
fn hidden_selectors(dom: &Html) -> HashSet<String> {
    let mut out = HashSet::new();
    for node in dom.tree.nodes() {
        let Node::Element(e) = node.value() else { continue };
        if e.name() != "style" {
            continue;
        }
        let sheet: String = node.children().filter_map(|c| c.value().as_text().map(|t| t.to_string())).collect();
        let sheet = strip_comments(&sheet);
        let mut rest = sheet.as_str();
        while let Some(open) = rest.find('{') {
            let sel = rest[..open].rsplit(';').next().unwrap_or("").trim();
            let after = &rest[open + 1..];
            if sel.starts_with('@') {
                // An @media (or other) block: skip all of it.
                let mut depth = 1;
                let mut end = after.len();
                for (i, c) in after.char_indices() {
                    match c {
                        '{' => depth += 1,
                        '}' => {
                            depth -= 1;
                            if depth == 0 {
                                end = i;
                                break;
                            }
                        }
                        _ => {}
                    }
                }
                rest = after.get(end + 1..).unwrap_or("");
                continue;
            }
            let Some(close) = after.find('}') else { break };
            if declarations(&after[..close]).iter().any(|(k, v)| k == "display" && v == "none") {
                out.extend(sel.split(',').filter_map(simple_selector));
            }
            rest = &after[close + 1..];
        }
    }
    out
}

/// `.name`, `#name` or `tag.name`, with nothing around it.
fn simple_selector(s: &str) -> Option<String> {
    let s = s.trim();
    let i = s.find(['.', '#'])?;
    let (tag, rest) = s.split_at(i);
    let name = &rest[1..];
    let plain = |t: &str| t.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_');
    (plain(tag) && !name.is_empty() && plain(name)).then(|| rest.to_string())
}

fn strip_comments(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(i) = rest.find("/*") {
        out.push_str(&rest[..i]);
        match rest[i + 2..].find("*/") {
            Some(j) => rest = &rest[i + 2 + j + 2..],
            None => return out,
        }
    }
    out.push_str(rest);
    out
}

// ── wrapping ─────────────────────────────────────────────────────────────

/// Break runs into lines no wider than `width`, at spaces where possible.
/// "\n" in the text is a hard break.
pub fn wrap(runs: &[Run], width: usize) -> Vec<Vec<Run>> {
    let width = width.max(1);
    let mut lines: Vec<Vec<Run>> = Vec::new();
    let mut line: Vec<Run> = Vec::new();
    let mut used = 0usize;
    // Words: (pieces, width); a word can span runs ("<b>bold</b>ness").
    let mut word: Vec<Run> = Vec::new();
    let mut word_w = 0usize;
    let mut pending_space: Option<Run> = None;

    fn add(line: &mut Vec<Run>, r: Run) {
        if let Some(last) = line.last_mut()
            && last.style == r.style
            && last.link == r.link
        {
            last.text.push_str(&r.text);
        } else if !r.text.is_empty() {
            line.push(r);
        }
    }

    let place = |word: &mut Vec<Run>,
                 word_w: &mut usize,
                 space: &mut Option<Run>,
                 line: &mut Vec<Run>,
                 used: &mut usize,
                 lines: &mut Vec<Vec<Run>>| {
        if word.is_empty() {
            return;
        }
        let sp = if *used > 0 && space.is_some() { 1 } else { 0 };
        if *used > 0 && *used + sp + *word_w > width {
            lines.push(std::mem::take(line));
            *used = 0;
        } else if sp == 1
            && let Some(s) = space.take()
        {
            add(line, Run { text: " ".into(), ..s });
            *used += 1;
        }
        *space = None;
        if *word_w > width {
            // Longer than a line: cut it.
            for piece in word.drain(..) {
                let mut buf = String::new();
                for ch in piece.text.chars() {
                    let cw = UnicodeWidthStr::width(ch.encode_utf8(&mut [0; 4]) as &str);
                    if *used + cw > width && *used > 0 {
                        if !buf.is_empty() {
                            add(line, Run { text: std::mem::take(&mut buf), ..piece.clone() });
                        }
                        lines.push(std::mem::take(line));
                        *used = 0;
                    }
                    buf.push(ch);
                    *used += cw;
                }
                if !buf.is_empty() {
                    add(line, Run { text: buf, ..piece });
                }
            }
        } else {
            for piece in word.drain(..) {
                add(line, piece);
            }
            *used += *word_w;
        }
        *word_w = 0;
    };

    for r in runs {
        let mut buf = String::new();
        for ch in r.text.chars() {
            match ch {
                '\n' => {
                    if !buf.is_empty() {
                        word_w += buf.width();
                        word.push(Run { text: std::mem::take(&mut buf), ..r.clone() });
                    }
                    place(&mut word, &mut word_w, &mut pending_space, &mut line, &mut used, &mut lines);
                    lines.push(std::mem::take(&mut line));
                    used = 0;
                    pending_space = None;
                }
                ' ' => {
                    if !buf.is_empty() {
                        word_w += buf.width();
                        word.push(Run { text: std::mem::take(&mut buf), ..r.clone() });
                    }
                    place(&mut word, &mut word_w, &mut pending_space, &mut line, &mut used, &mut lines);
                    if used > 0 {
                        pending_space = Some(Run { text: String::new(), ..r.clone() });
                    }
                }
                c => buf.push(c),
            }
        }
        if !buf.is_empty() {
            word_w += buf.width();
            word.push(Run { text: buf, ..r.clone() });
        }
    }
    place(&mut word, &mut word_w, &mut pending_space, &mut line, &mut used, &mut lines);
    if !line.is_empty() || lines.is_empty() {
        lines.push(line);
    }
    lines
}

#[cfg(test)]
mod tests {
    use super::*;

    fn texts(d: &Doc) -> Vec<String> {
        d.blocks.iter().map(|b| plain(&b.runs)).collect()
    }

    #[test]
    fn paragraphs_lists_and_quotes() {
        let d = parse(
            "<html><head><style>p{color:red}</style><title>x</title></head><body>\
             <h1>Spring  firing</h1><p>The kiln is <b>booked</b>\n for the 14th.</p>\
             <ul><li>bowls</li><li>platters<ul><li>big</li></ul></li></ul>\
             <ol start=3><li>three</li><li>four</li></ol>\
             <blockquote><p>Thursday works.</p></blockquote><script>alert(1)</script></body></html>",
        );
        let kinds: Vec<&Kind> = d.blocks.iter().map(|b| &b.kind).collect();
        assert_eq!(kinds[0], &Kind::Heading(1));
        assert_eq!(texts(&d)[1], "The kiln is booked for the 14th.");
        assert_eq!(d.blocks[1].runs[1], Run { text: "booked".into(), style: BOLD, link: None });
        assert_eq!(kinds[2], &Kind::Item(None));
        assert_eq!((d.blocks[4].indent, texts(&d)[4].as_str()), (2, "big"));
        assert_eq!(kinds[5], &Kind::Item(Some(3)));
        assert_eq!(kinds[6], &Kind::Item(Some(4)));
        assert_eq!((d.blocks[7].quote, texts(&d)[7].as_str()), (1, "Thursday works."));
        assert!(!texts(&d).iter().any(|t| t.contains("alert") || t.contains("color")));
        assert_eq!(to_text("<p>Hi</p><blockquote>Quoted<br>twice</blockquote>"), "Hi\n>\n> Quoted\n> twice");
    }

    #[test]
    fn hidden_things_stay_hidden() {
        let d = parse(
            "<style>.preheader { display: none !important; } @media (max-width:600px){ .wide{display:none} }</style>\
             <div class=\"preheader\">Preview text you shouldn't see</div>\
             <div style=\"display:none;max-height:0;overflow:hidden\">also hidden</div>\
             <span style=\"opacity:0\">ghost</span><p hidden>gone</p>\
             <div class=\"wide\">On wide screens</div>\
             <p>Real&nbsp;text&zwnj;&#8203; here</p><img src=\"https://t.example/p.gif\" width=1 height=1>",
        );
        assert_eq!(texts(&d), vec!["On wide screens", "Real text here"]);
    }

    #[test]
    fn links_and_pictures() {
        let d = parse(
            "<p>See <a href=\"https://kiln.example/plan\">the plan</a> or <a href=\"javascript:evil()\">this</a>.</p>\
             <p><a href=\"https://evil.example/login\">www.paypal.com</a></p>\
             <a href=\"https://shop.example/\"><img src=\"cid:hero%40x\" alt=\"Spring  sale\" width=600></a>\
             <img src=\"https://cdn.example/logo.png\"><img src=\"https://cdn.example/fb.png\" alt=\"Facebook\" width=24 height=24>",
        );
        let p = &d.blocks[0].runs;
        assert_eq!(p[1].link.as_deref(), Some("https://kiln.example/plan"));
        assert_eq!(p[2].text, " or this.");
        assert!(p[2].link.is_none() && p.len() == 3);
        let warn = &d.blocks[1].runs;
        assert!(warn[0].style & WARN != 0);
        assert_eq!(warn[1].text, " (goes to evil.example)");
        let pics: Vec<&Picture> = d.pictures().collect();
        assert_eq!(pics[0].src, Src::Cid("hero@x".into()));
        assert_eq!((pics[0].alt.as_str(), pics[0].link.as_deref()), ("Spring sale", Some("https://shop.example/")));
        assert_eq!(pics[1].src, Src::Web("https://cdn.example/logo.png".into()));
        assert_eq!(texts(&d).last().unwrap(), "Facebook");
    }

    #[test]
    fn tables_for_facts_and_for_layout() {
        let d = parse(
            "<table><tr><th>Item</th><th>Qty</th></tr><tr><td>Notebook</td><td>2</td></tr><tr><td>Pens</td><td>10</td></tr></table>\
             <table role=presentation><tr><td><p>A long column of newsletter text that goes on for a while.</p></td>\
             <td><p>Another column.</p></td></tr></table>\
             <table><tr><td><a href=\"https://a.example\">Shop</a></td><td><a href=\"https://b.example\">About</a></td></tr></table>",
        );
        let Kind::Table(t) = &d.blocks[0].kind else { panic!("{:?}", d.blocks[0]) };
        assert_eq!((t.rows.len(), t.head), (3, 1));
        assert_eq!(plain(&t.rows[1][0]), "Notebook");
        assert_eq!(
            texts(&d)[1..],
            ["A long column of newsletter text that goes on for a while.", "Another column.", "Shop  ·  About"]
        );
    }

    #[test]
    fn gmail_lines_and_blank_lines() {
        let d = parse("<div dir=ltr><div>Hi Sam,</div><div><br></div><div>See you Thursday.<br></div></div>");
        assert_eq!(texts(&d), vec!["Hi Sam,", "", "See you Thursday."]);
        assert!(d.blocks.iter().all(|b| !b.gap));
    }

    #[test]
    fn wrapping_keeps_styles_and_cuts_long_words() {
        let runs = vec![
            Run { text: "one ".into(), style: 0, link: None },
            Run { text: "two".into(), style: BOLD, link: None },
            Run { text: "s three\nfour abcdefghijkl".into(), style: 0, link: None },
        ];
        let lines: Vec<String> = wrap(&runs, 8).iter().map(|l| plain(l)).collect();
        assert_eq!(lines, vec!["one twos", "three", "four", "abcdefgh", "ijkl"]);
        assert_eq!(wrap(&runs, 8)[0][1], Run { text: "two".into(), style: BOLD, link: None });
    }

    #[test]
    fn deep_nesting_does_not_overflow() {
        let html = "<div>".repeat(5000) + "deep" + &"</div>".repeat(5000);
        assert_eq!(to_text(&html), "deep");
    }

    #[test]
    fn deep_html_keeps_its_words_and_loses_its_depth() {
        // Ordinary mail, however many tags: untouched.
        let news = "<table><tr><td><p>One<p>Two<li>x<li>y<br><img src=a></td></tr></table>".repeat(200);
        assert_eq!(flatten_deep(&news, 400), news);
        let scripted = format!("<div><script>{}</script></div>", "<div>".repeat(1000));
        assert_eq!(flatten_deep(&scripted, 400), scripted, "a script's text isn't tags");
        let commented = format!("<div><!-- {} --></div>", "<div>".repeat(1000));
        assert_eq!(flatten_deep(&commented, 400), commented);
        // Deep: the words stay, the tags past the limit go.
        let deep = format!("{}<b>words</b>{}", "<DIV class=x>".repeat(1000), "</div>".repeat(1000));
        let flat = flatten_deep(&deep, 400);
        assert_eq!(flat.matches("<DIV").count(), 400);
        assert_eq!(flat.matches("</div>").count(), 400);
        assert!(flat.contains("words"));
        assert!(to_text(&deep).contains("words"));
    }
}
