//! The message view: a card header (initials pill, sender, the subject lit
//! in the accent), then the body with quotes, links and signatures given
//! their own quiet treatment. Links and attachments are clickable.

use ratatui::{
    buffer::Buffer,
    layout::{Position, Rect},
    style::{Modifier, Style},
    text::{Line, Span},
};

use std::collections::{HashMap, HashSet};

use ratatui::widgets::Widget;
use ratatui_image::sliced::{SignedPosition, SlicedImage};

use crate::html::Src;
use crate::pictures::View;

use super::rich::{self, Doc};
use super::{account_color, bold, fg, fmt, is_mono, italic, paint, pill_style};
use crate::app::{App, Target};
use crate::data::{Account, Addr, Message, Role, Store};
use crate::glyphs::Glyphs;
use crate::reading::Page;
use crate::theme::{Palette, Theme};

pub struct ReaderOut {
    pub max: u16,
    /// How far a page at a time goes.
    pub step: u16,
    pub hits: Vec<(Rect, Target)>,
    /// The rows, for selecting text in them.
    pub page: Page,
    /// The cursor in the text, if there is one and it's in sight.
    pub cursor: Option<Position>,
}

pub fn render(buf: &mut Buffer, area: Rect, app: &App, theme: &Theme, g: &Glyphs) -> ReaderOut {
    let p = &theme.p;
    paint::fill(buf, area, p.reader);
    let Some(id) = app.sel else {
        let msg = "No message selected";
        let x = area.x + area.width.saturating_sub(fmt::width(msg) as u16) / 2;
        paint::put(buf, area, x, area.y + area.height / 2, msg, italic(p.faint));
        return ReaderOut { max: 0, step: 1, hits: Vec::new(), page: Page::default(), cursor: None };
    };
    let st = &app.store;
    // Sealed mail reads as what was inside, once it's open.
    let opened = app.unsealed(id);
    let m = opened.as_ref().unwrap_or(&st.messages[id]);

    // Text fills the pane, less a margin on each side.
    let cw = area.width.saturating_sub(6);
    let cx = area.x + 3;

    let mut doc = Doc::default();
    let html = app.shows_html(m).then(|| app.html_doc(m)).flatten();
    // Parts the HTML shows in place aren't listed as attachments too.
    let inline: HashSet<String> = html
        .iter()
        .flat_map(|d| d.pictures())
        .filter_map(|p| match &p.src {
            Src::Cid(c) => Some(c.to_ascii_lowercase()),
            _ => None,
        })
        .collect();
    let tight = area.height < 14;
    if app.full_header {
        full_header(&mut doc, m, st, p, g, cw, app, &inline);
    } else {
        short_header(&mut doc, m, st, p, g, cw, app, &inline, tight);
    }
    let header = doc.lines.len();
    invite_card(&mut doc, app, m.id, p, g, cw);
    match &html {
        Some(d) => {
            let pic = |p: &crate::html::Picture, avail: usize| match app.picture_source(m, p) {
                Some(src) => shown(app.pictures.view(src, avail as u16)),
                None if matches!(p.src, Src::Web(_)) => rich::Shown::Withheld,
                None => rich::Shown::Broken,
            };
            rich::body(&mut doc, d, &rich::Ctx { theme, g, width: cw as usize, picture: &pic });
        }
        None => body(&mut doc, m, theme, g, cw as usize, !app.unfolded.contains(&m.id)),
    }
    attached_pictures(&mut doc, m, app, p, g, cw, &inline);

    let top = area.y + 1;
    let h = area.height.saturating_sub(2);
    let max = doc.lines.len().saturating_sub(h as usize) as u16;
    let top_row = app.read.kept_row(&doc.lines, &doc.copies, header);
    let scroll = top_row.map_or(app.reader_scroll, |r| r.min(u16::MAX as usize) as u16).min(max);
    let clip = Rect::new(cx, area.y, cw.min(area.right().saturating_sub(cx)), area.height);
    let mut hits = Vec::new();
    for (i, (line, targets)) in doc.lines.iter().zip(&doc.targets).skip(scroll as usize).take(h as usize).enumerate() {
        let y = top + i as u16;
        paint::put_line(buf, clip, cx, y, line);
        for (col, w, t) in targets {
            let r = Rect::new(cx + col, y, *w, 1).intersection(clip);
            if !r.is_empty() {
                hits.push((r, t.clone()));
            }
        }
    }
    // Pictures go over the rows kept for them. Real pixels wait while a
    // window is open on top (it would cut into them), or with fewer colours.
    let drawable = !app.pictures.graphics()
        || (app.compose.is_none() && app.overlay.is_none() && app.depth == crate::color::Depth::True);
    if drawable {
        for slot in &doc.pictures {
            let y = slot.line as i32 - scroll as i32;
            if y + slot.rows as i32 <= 0 || y >= h as i32 {
                continue;
            }
            let r = Rect::new(cx + slot.col, top, cw.saturating_sub(slot.col), h);
            app.pictures.with(&slot.key, |proto| {
                SlicedImage::new(proto, SignedPosition::from((0, y as i16))).render(r, buf);
            });
        }
    }
    let area_of_text = Rect::new(cx, top, clip.width, h).intersection(area);
    let page = Page { lines: doc.lines, copies: doc.copies, body: header, area: area_of_text, top: scroll as usize };
    let mut cursor = None;
    if let Some(sel) = app.read.on(id, &page) {
        // A column of the text, as one of the screen's.
        let x = |col: usize| cx.saturating_add(col.min(clip.width as usize) as u16);
        if let Some((from, to)) = sel.range() {
            for i in 0..h {
                if let Some((a, b)) = page.lit(scroll as usize + i as usize, from, to) {
                    let r = Rect::new(x(a), top + i, x(b) - x(a), 1).intersection(clip);
                    buf.set_style(r, fg(p.sel_fg).bg(p.sel_bg));
                }
            }
        }
        cursor = sel.cursor().filter(|(row, _)| (scroll as usize..scroll as usize + h as usize).contains(row)).map(
            |(row, col)| {
                Position::new(x(col).min(clip.right().saturating_sub(1)), top + (row - scroll as usize) as u16)
            },
        );
    }
    if scroll < max {
        paint::put_right(
            buf,
            area,
            area.right().saturating_sub(2),
            area.bottom().saturating_sub(1),
            g.more,
            fg(p.faint),
        );
    }
    ReaderOut { max, step: h.saturating_sub(2).max(1), hits, page, cursor }
}

fn s(text: impl Into<String>, style: Style) -> Span<'static> {
    Span::styled(text.into(), style)
}

fn shown(v: View) -> rich::Shown {
    match v {
        View::Drawn { cols, rows, key } => rich::Shown::Drawn { rows, cols, key },
        View::Loading => rich::Shown::Loading,
        View::Broken => rich::Shown::Broken,
        View::Off => rich::Shown::Withheld,
    }
}

/// Picture attachments, shown below the text with their names.
fn attached_pictures(
    doc: &mut Doc,
    m: &Message,
    app: &App,
    p: &Palette,
    g: &Glyphs,
    cw: u16,
    inline: &HashSet<String>,
) {
    if !app.pictures.on() || m.body_state != crate::data::BodyState::Ready && m.body.is_empty() {
        return;
    }
    for (i, name, src) in app.picture_attachments(m, inline) {
        let view = app.pictures.view(src, cw);
        if matches!(view, View::Off) {
            continue;
        }
        if !doc.lines.last().is_none_or(|l| l.spans.iter().all(|s| s.content.trim().is_empty())) {
            doc.blank();
        }
        let caption = |doc: &mut Doc, text: String| {
            let w = fmt::width(&text) as u16;
            doc.push_with(Line::from(s(text, italic(p.faint))), vec![(0, w, Target::Attachment(i))]);
        };
        match view {
            View::Drawn { cols, rows, key } => {
                let first = doc.lines.len();
                for _ in 0..rows {
                    doc.push_with(Line::default(), vec![(0, cols, Target::Attachment(i))]);
                    doc.copied_as("");
                }
                doc.pictures.push(rich::Slot { line: first, col: 0, rows, key });
                caption(doc, name);
            }
            View::Loading => caption(doc, format!("{} {name} · loading", g.picture)),
            _ => caption(doc, format!("{} {name}", g.picture)),
        }
    }
}

/// The date for beside the sender, in `room` columns: in full if it fits,
/// shorter if that fits, or else in full on a line of its own (false).
fn header_date(d: &chrono::DateTime<chrono::Local>, room: usize) -> (String, bool) {
    let long = fmt::long_date(d);
    if fmt::width(&long) <= room {
        return (long, true);
    }
    let short = fmt::medium_date(d);
    if fmt::width(&short) <= room {
        return (short, true);
    }
    (long, false)
}

/// One thing the short header's last row says: a few spans, and where
/// in them a click does something.
struct Fact {
    spans: Vec<Span<'static>>,
    targets: Vec<(u16, u16, Target)>,
}

impl Fact {
    fn text(text: impl Into<String>, style: Style) -> Fact {
        Fact { spans: vec![s(text, style)], targets: Vec::new() }
    }
    fn width(&self) -> usize {
        self.spans.iter().map(|x| fmt::width(&x.content)).sum()
    }
}

/// The notes under a message's header: draft, text or HTML, pictures
/// from the web, mailing list.
struct Notes {
    draft: Option<Fact>,
    html: Option<Fact>,
    pictures: Option<Fact>,
    list: Option<Fact>,
}

fn notes(m: &Message, p: &Palette, app: &App) -> Notes {
    let draft = (m.folder == Role::Drafts && !m.deleted).then(|| Fact {
        spans: vec![s("Draft", bold(p.accent)), s(" · Enter to keep writing", fg(p.faint))],
        targets: Vec::new(),
    });
    let has_html = m.html_body.as_deref().is_some_and(|h| !h.trim().is_empty());
    let switch = app.keymap.hint(crate::keys::Action::ToggleHtml);
    let html = match (app.shows_html(m), m.html, has_html) {
        (true, false, _) => Some(format!("HTML · {switch} for TEXT")),
        (false, false, true) => Some(format!("TEXT · {switch} for HTML")),
        (false, true, false) => Some("text of an HTML message".to_string()),
        _ => None,
    }
    .map(|t| Fact::text(t, italic(p.faint)));
    let web = app.web_pictures(m);
    let pictures = (web > 0 && app.settings.remote_images).then(|| {
        let what = if web == 1 { "1 picture from the web".to_string() } else { format!("{web} pictures from the web") };
        let lead = format!("{what} not loaded · ");
        let at = fmt::width(&lead) as u16;
        Fact {
            spans: vec![s(lead, italic(p.faint)), s("load them", fg(p.link).add_modifier(Modifier::UNDERLINED))],
            targets: vec![(at, fmt::width("load them") as u16, Target::LoadPictures)],
        }
    });
    let list = m.unsubscribe().is_some().then(|| {
        let lead = "mailing list · ";
        Fact {
            spans: vec![s(lead, italic(p.faint)), s("unsubscribe", fg(p.link).add_modifier(Modifier::UNDERLINED))],
            targets: vec![(fmt::width(lead) as u16, fmt::width("unsubscribe") as u16, Target::Unsubscribe)],
        }
    });
    Notes { draft, html, pictures, list }
}

/// The message's own files, leaving out pictures the HTML shows in place
/// and the parts of sealed mail.
fn files_of<'a>(m: &'a Message, app: &App, inline: &HashSet<String>) -> Vec<(usize, &'a crate::data::Attachment)> {
    if crate::crypt::kind_of(m) == Some(crate::crypt::Kind::Mime) {
        return Vec::new();
    }
    let embedded = app.embedded_cids(m);
    m.attachments
        .iter()
        .enumerate()
        .filter(|(_, a)| a.cid.is_empty() || !embedded.contains(&a.cid.to_ascii_lowercase()))
        .filter(|(_, a)| a.cid.is_empty() || !inline.contains(&a.cid.to_ascii_lowercase()))
        .collect()
}

/// Who a message went to: each one's name, and the address if it's one of
/// yours, as you may have several.
struct Went {
    name: String,
    addr: String,
}

impl Went {
    fn all<'a>(st: &Store, account: usize, list: impl Iterator<Item = &'a Addr>) -> Vec<Went> {
        list.map(|a| {
            let name = st.called(account, a);
            let mine = st.accounts[account].is_me(&a.addr) && name != a.addr;
            Went { name, addr: if mine { a.addr.clone() } else { String::new() } }
        })
        .collect()
    }

    fn text(&self) -> String {
        if self.addr.is_empty() { self.name.clone() } else { format!("{}  {}", self.name, self.addr) }
    }
}

/// "to Sam Rivera  sam@studio.example, Ada Lindqvist and 3 others", in
/// `room` columns. An address there's no room for is cut, then left out.
fn went_to(people: &[Went], room: usize, p: &Palette) -> Vec<Span<'static>> {
    let shown = few(&people.iter().map(Went::text).collect::<Vec<_>>(), room);
    let mut rest = shown.as_str();
    let mut spans = vec![s("to ", fg(p.dim))];
    for w in people.iter().filter(|w| !w.addr.is_empty()) {
        let Some(at) = rest.find(&format!("{}  ", w.name)).map(|i| i + w.name.len() + 2) else { continue };
        let end = rest[at..].find([',', ' ']).map_or(rest.len(), |i| at + i);
        let addr = &rest[at..end];
        if addr != w.addr && fmt::width(addr) < 8 {
            let names: Vec<String> = people.iter().map(|w| w.name.clone()).collect();
            return vec![s(format!("to {}", few(&names, room)), fg(p.dim))];
        }
        spans.push(s(rest[..at].to_string(), fg(p.dim)));
        spans.push(s(addr.to_string(), fg(p.faint)));
        rest = &rest[end..];
    }
    spans.push(s(rest.to_string(), fg(p.dim)));
    spans
}

/// Everyone a message went to, on as many rows as that takes, and `last`
/// after them. Nobody is split between two rows.
fn all_went_to(doc: &mut Doc, to: &[Went], cc: &[Went], last: Vec<Span<'static>>, cw: usize, p: &Palette) {
    let mut items: Vec<Vec<Span<'static>>> = Vec::new();
    for (lead, list) in [("to ", to), ("cc ", cc)] {
        for (i, w) in list.iter().enumerate() {
            let mut item = vec![s(if i == 0 { lead } else { "" }, fg(p.dim)), s(w.name.clone(), fg(p.dim))];
            if !w.addr.is_empty() {
                item.extend([s("  ", Style::new()), s(w.addr.clone(), fg(p.faint))]);
            }
            if i + 1 < list.len() {
                item.push(s(",", fg(p.dim)));
            }
            items.push(item);
        }
    }
    if to.is_empty() {
        items.insert(0, vec![s("to nobody yet", fg(p.dim))]);
    }
    if !last.is_empty() {
        items.push(last);
    }
    let (mut row, mut col, first) = (Vec::new(), 0, doc.lines.len());
    for item in items {
        let w: usize = item.iter().map(|x| fmt::width(&x.content)).sum();
        // Cc, and the account, stand a little apart.
        let gap = if item[0].content == "cc " { 2 } else { 1 };
        if col > 0 && col + gap + w > cw {
            doc.push(Line::from(std::mem::take(&mut row)));
            col = 0;
        }
        if col > 0 {
            row.push(s(" ".repeat(gap), Style::new()));
            col += gap;
        }
        if w > cw {
            let text: String = item.iter().map(|x| x.content.as_ref()).collect();
            row.push(s(fmt::fit(&text, cw), fg(p.dim)));
        } else {
            row.extend(item);
        }
        col += w.min(cw);
    }
    doc.push(Line::from(row));
    for c in &mut doc.copies[first + 1..] {
        c.join = crate::reading::Join::Space;
    }
}

/// "Sam Rivera, Ada Lindqvist and 3 others", in `room` columns.
fn few(names: &[String], room: usize) -> String {
    let others = |n: usize| match n {
        0 => String::new(),
        1 => " and 1 other".to_string(),
        n => format!(" and {n} others"),
    };
    if names.is_empty() {
        return fmt::fit("nobody yet", room);
    }
    let all = names.join(", ");
    if fmt::width(&all) <= room {
        return all;
    }
    for k in (1..names.len()).rev() {
        let (head, tail) = (names[..k].join(", "), others(names.len() - k));
        if fmt::width(&head) + fmt::width(&tail) <= room {
            return head + &tail;
        }
    }
    let tail = others(names.len() - 1);
    format!("{}{tail}", fmt::fit(&names[0], room.saturating_sub(fmt::width(&tail))))
}

/// " +3 more ", which opens the full header.
fn more_chip(n: usize, p: &Palette) -> Fact {
    let t = format!(" +{n} more ");
    let w = fmt::width(&t) as u16;
    Fact { spans: vec![s(t, fg(p.dim).bg(p.sel_idle))], targets: vec![(0, w, Target::FullHeader)] }
}

/// As many facts as fit in `cw` columns, in order; the rest are counted
/// in a "+N more" at the end.
fn lay_out(facts: Vec<Fact>, gap: usize, cw: usize, p: &Palette) -> (Line<'static>, Vec<(u16, u16, Target)>) {
    let total: usize = facts.iter().map(Fact::width).sum::<usize>() + gap * facts.len().saturating_sub(1);
    let n = facts.len();
    let room = if total <= cw { cw } else { cw.saturating_sub(gap + fmt::width(&format!(" +{n} more "))) };
    let (mut spans, mut targets, mut col, mut shown) = (Vec::new(), Vec::new(), 0usize, 0usize);
    let mut place = |f: Fact, spans: &mut Vec<Span<'static>>, col: &mut usize| {
        if *col > 0 {
            spans.push(s(" ".repeat(gap), Style::new()));
            *col += gap;
        }
        let w = f.width();
        targets.extend(f.targets.into_iter().map(|(x, tw, t)| (x + *col as u16, tw, t)));
        spans.extend(f.spans);
        *col += w;
    };
    let mut rest = facts.into_iter();
    for f in rest.by_ref() {
        let need = f.width() + if col > 0 { gap } else { 0 };
        if col + need > room {
            let hidden = n - shown;
            place(more_chip(hidden, p), &mut spans, &mut col);
            break;
        }
        place(f, &mut spans, &mut col);
        shown += 1;
    }
    (Line::from(spans), targets)
}

/// The sender on one line, whatever the width, with the date always in
/// its short form so it reads the same from message to message; the
/// address gives way first, then the name.
fn sender_line(
    pill: Span<'static>,
    name: &str,
    addr: &str,
    date: &chrono::DateTime<chrono::Local>,
    cw: usize,
    p: &Palette,
) -> Line<'static> {
    let pill_w = fmt::width(&pill.content);
    let fixed = pill_w + 1 + fmt::width(name);
    let medium = fmt::medium_date(date);
    let gap = if addr.is_empty() { 0 } else { 2 };
    let mut addr = addr.to_string();
    let mut name = name.to_string();
    let room = cw.saturating_sub(fixed + gap + 2 + fmt::width(&medium));
    if fmt::width(&addr) > room {
        addr = if room >= 8 { fmt::fit(&addr, room) } else { String::new() };
    }
    if fixed + 2 + fmt::width(&medium) > cw {
        name = fmt::fit(&name, cw.saturating_sub(pill_w + 1 + 2 + fmt::width(&medium)));
    }
    let date = if pill_w + 1 + fmt::width(&name) + 2 + fmt::width(&medium) > cw { String::new() } else { medium };
    let mut used = pill_w + 1 + fmt::width(&name);
    let mut spans = vec![pill, s(" ", Style::new()), s(name, bold(p.strong))];
    if !addr.is_empty() {
        spans.push(s("  ", Style::new()));
        used += 2 + fmt::width(&addr);
        spans.push(s(addr, fg(p.faint)));
    }
    if !date.is_empty() {
        spans.push(s(" ".repeat(cw.saturating_sub(used + fmt::width(&date))), Style::new()));
        spans.push(s(date, fg(p.dim)));
    }
    Line::from(spans)
}

/// Which account a message is in, after who it went to.
fn account_mark(acct: &Account, p: &Palette, g: &Glyphs) -> Vec<Span<'static>> {
    vec![s("   ", Style::new()), s(g.dot, fg(account_color(p, acct.hue))), s(format!(" {}", acct.name), fg(p.dim))]
}

/// The header that stays the same height from message to message: who
/// and when, the subject, who it went to with its labels, and one row of
/// what else there is to know. What doesn't fit is a "+N more" away.
#[allow(clippy::too_many_arguments)]
fn short_header(
    doc: &mut Doc,
    m: &Message,
    st: &Store,
    p: &Palette,
    g: &Glyphs,
    cw: u16,
    app: &App,
    inline: &HashSet<String>,
    tight: bool,
) {
    let cw_u = cw as usize;
    let gap = |doc: &mut Doc| {
        if !tight {
            doc.blank();
        }
    };
    let acct = &st.accounts[m.account];
    let mine = m.is_mine();
    let name = st.sender(m);
    let key = if mine { acct.address.to_string() } else { m.from.addr.clone() };
    let pill = s(format!(" {} ", fmt::initials(&name)), pill_style(p, mine, &key));
    let addr = if name == m.from.addr { String::new() } else { m.from.addr.clone() };
    let pill_w = fmt::width(&pill.content) + 1;
    doc.push(sender_line(pill, &name, &addr, &m.date, cw_u, p));
    doc.wrapped(doc.lines.len() - 1, pill_w, pill_w, "");
    gap(doc);

    let subject = if m.subject.trim().is_empty() { "(no subject)" } else { &m.subject };
    doc.push(Line::from(s(fmt::fit(subject.trim(), cw_u), bold(p.accent))));

    // Who it went to, the account if the view mixes them, and its labels
    // on the right.
    let mut people = Went::all(st, m.account, m.to.iter().chain(&m.cc));
    if !mine {
        // You first, so that which address of yours it came to is never one
        // of the "others". The full header has them in their order.
        people.sort_by_key(|w| w.addr.is_empty());
    }
    let account = if app.mixes_accounts() { account_mark(acct, p, g) } else { Vec::new() };
    let acct_w: usize = account.iter().map(|x| fmt::width(&x.content)).sum();
    // Labels leave room for which address of yours it came to.
    let least = match people.first() {
        Some(w) if !w.addr.is_empty() => {
            let others = if people.len() > 1 { fmt::width(" and 99 others") } else { 0 };
            (fmt::width(&w.text()) + others).min(cw_u / 2).max(18)
        }
        _ => 18,
    };
    let shortest = few(&people.iter().map(Went::text).collect::<Vec<_>>(), least);
    let label_room = cw_u.saturating_sub(3 + fmt::width(&shortest) + acct_w + 3);
    let mut chips: Vec<Fact> =
        m.labels.iter().map(|l| Fact::text(format!(" {l} "), fg(p.dim).bg(p.sel_idle))).collect();
    // A label too long for the row is cut rather than lost.
    for c in &mut chips {
        if c.width() > label_room.saturating_sub(9) && label_room > 12 {
            let t = c.spans[0].content.trim().to_string();
            c.spans[0] = s(format!(" {} ", fmt::fit(&t, label_room - 11)), fg(p.dim).bg(p.sel_idle));
        }
    }
    let (labels, label_targets) =
        if chips.is_empty() { (Line::default(), Vec::new()) } else { lay_out(chips, 1, label_room, p) };
    let labels_w: usize = labels.spans.iter().map(|x| fmt::width(&x.content)).sum();
    let recip_room = cw_u.saturating_sub(3 + acct_w + if labels_w > 0 { labels_w + 3 } else { 0 });
    let mut row = went_to(&people, recip_room, p);
    let left_w = row.iter().map(|x| fmt::width(&x.content)).sum::<usize>() + acct_w;
    row.extend(account);
    let mut targets = Vec::new();
    if labels_w > 0 {
        let pad = cw_u.saturating_sub(left_w + labels_w).max(3);
        row.push(s(" ".repeat(pad), Style::new()));
        let at = (left_w + pad) as u16;
        targets.extend(label_targets.into_iter().map(|(x, w, t)| (x + at, w, t)));
        row.extend(labels.spans);
    }
    doc.push_with(Line::from(row), targets);

    // One row for everything else, most important first.
    let mut facts = Vec::new();
    let room = cw_u.saturating_sub(12).max(8);
    if let Some((note, warn)) = app.outbox_note(m.id) {
        let (mark, colour) = if warn { (g.warn, p.flag) } else { (g.dot, p.accent) };
        let text = fmt::fit(&note, room.saturating_sub(2));
        facts.push(Fact {
            spans: vec![s(format!("{mark} "), fg(colour)), s(text, fg(if warn { p.flag } else { p.fg }))],
            targets: Vec::new(),
        });
    }
    if let Some((note, warn)) = app.pgp_note(m.id) {
        let mark = if note.starts_with("Encrypted") { g.lock } else { g.seal };
        let mut text = note;
        if let Some(c) = text.get(..1) {
            text = c.to_uppercase() + &text[1..];
        }
        let colour = if warn { p.flag } else { p.accent };
        facts.push(Fact {
            spans: vec![
                s(format!("{mark} "), fg(colour)),
                s(fmt::fit(&text, room.saturating_sub(2)), fg(if warn { p.flag } else { p.dim })),
            ],
            targets: Vec::new(),
        });
    }
    let Notes { draft, html, pictures, list } = notes(m, p, app);
    facts.extend(draft);
    for (i, a) in files_of(m, app, inline) {
        let label = fmt::fit(&app.file_label(m, a), (cw_u / 2).max(12));
        let chip = format!(" {} {label} ", g.attach);
        let w = fmt::width(&chip) as u16;
        facts.push(Fact {
            spans: vec![s(chip, fg(p.link).bg(p.sel_idle)), s(format!(" {}", a.size), fg(p.faint))],
            targets: vec![(0, w, Target::Attachment(i))],
        });
    }
    facts.extend(pictures);
    facts.extend(list);
    facts.extend(html);
    let (line, targets) = lay_out(facts, 3, cw_u, p);
    doc.push_with(line, targets);
    gap(doc);
    doc.push_decor(Line::from(s(g.rule.repeat(cw_u / fmt::width(g.rule).max(1)), fg(p.rule))));
    doc.blank();
}

/// Everything about the message, wrapped: every recipient, label and
/// attachment, at the cost of a height that changes.
#[allow(clippy::too_many_arguments)]
fn full_header(
    doc: &mut Doc,
    m: &Message,
    st: &Store,
    p: &Palette,
    g: &Glyphs,
    cw: u16,
    app: &App,
    inline: &HashSet<String>,
) {
    let acct = &st.accounts[m.account];
    let mine = m.is_mine();
    let name = st.sender(m);
    let key = if mine { acct.address.to_string() } else { m.from.addr.clone() };
    let pill = format!(" {} ", fmt::initials(&name));
    let addr = if name == m.from.addr { String::new() } else { m.from.addr.clone() };
    let pill_w = fmt::width(&pill) + 1;
    let left_w = pill_w + fmt::width(&name) + 2 + fmt::width(&addr);
    let (date, fits) = header_date(&m.date, (cw as usize).saturating_sub(left_w + 2));
    let mut first = vec![
        s(pill, pill_style(p, mine, &key)),
        s(" ", Style::new()),
        s(name, bold(p.strong)),
        s("  ", Style::new()),
        s(addr, fg(p.faint)),
    ];
    if fits {
        first.push(s(" ".repeat(cw as usize - left_w - fmt::width(&date)), Style::new()));
        first.push(s(date.clone(), fg(p.dim)));
    }
    doc.push(Line::from(first));
    doc.wrapped(doc.lines.len() - 1, pill_w, pill_w, "");
    if !fits {
        doc.push(Line::from(vec![s("     ", Style::new()), s(date, fg(p.dim))]));
    }
    doc.blank();
    let subject = if m.subject.trim().is_empty() { "(no subject)" } else { &m.subject };
    let from = doc.lines.len();
    for l in fmt::wrap(subject, cw as usize) {
        doc.push(Line::from(s(l, bold(p.accent))));
    }
    doc.wrapped(from, 0, 0, subject);
    let (to, cc) = (Went::all(st, m.account, m.to.iter()), Went::all(st, m.account, m.cc.iter()));
    let account = if app.mixes_accounts() { account_mark(acct, p, g) } else { Vec::new() };
    all_went_to(doc, &to, &cc, account, cw as usize, p);

    if let Some((note, warn)) = app.outbox_note(m.id) {
        doc.blank();
        let (mark, colour) = if warn { (g.warn, p.flag) } else { (g.dot, p.accent) };
        for (i, l) in fmt::wrap(&note, (cw as usize).saturating_sub(2)).into_iter().enumerate() {
            let lead = if i == 0 { format!("{mark} ") } else { "  ".into() };
            doc.push(Line::from(vec![s(lead, fg(colour)), s(l, fg(if warn { p.flag } else { p.fg }))]));
        }
    }

    if let Some((note, warn)) = app.pgp_note(m.id) {
        doc.blank();
        let encrypted = note.starts_with("Encrypted");
        let mark = if encrypted { g.lock } else { g.seal };
        let mut text = note;
        if let Some(c) = text.get(..1) {
            text = c.to_uppercase() + &text[1..];
        }
        let colour = if warn { p.flag } else { p.accent };
        for (i, l) in fmt::wrap(&text, (cw as usize).saturating_sub(2)).into_iter().enumerate() {
            let lead = if i == 0 { format!("{mark} ") } else { "  ".into() };
            doc.push(Line::from(vec![s(lead, fg(colour)), s(l, fg(if warn { p.flag } else { p.dim }))]));
        }
    }

    if !m.labels.is_empty() {
        let mut spans = Vec::new();
        for l in &m.labels {
            spans.push(s(format!(" {l} "), fg(p.dim).bg(p.sel_idle)));
            spans.push(s(" ", Style::new()));
        }
        doc.push(Line::from(spans));
    }

    let files = files_of(m, app, inline);
    if !files.is_empty() {
        doc.blank();
        let mut spans = Vec::new();
        let mut targets = Vec::new();
        let mut col = 0u16;
        for (i, a) in files {
            let chip = format!(" {} {} ", g.attach, app.file_label(m, a));
            let size = format!(" {}", a.size);
            let w = (fmt::width(&chip) + fmt::width(&size) + 3) as u16;
            if col > 0 && col + w > cw {
                doc.push_with(Line::from(std::mem::take(&mut spans)), std::mem::take(&mut targets));
                col = 0;
            }
            let cwid = fmt::width(&chip) as u16;
            targets.push((col, cwid, Target::Attachment(i)));
            spans.push(s(chip, fg(p.link).bg(p.sel_idle)));
            spans.push(s(size, fg(p.faint)));
            spans.push(s("   ", Style::new()));
            col += w;
        }
        doc.push_with(Line::from(spans), targets);
    }

    let Notes { draft, html, pictures, list } = notes(m, p, app);
    let back = app.keymap.hint(crate::keys::Action::FullHeader);
    let back = Fact::text(
        if back.is_empty() { "full header".to_string() } else { format!("{back} for the short header") },
        italic(p.faint),
    );
    let all = app.keymap.hint(crate::keys::Action::AllHeaders);
    let all = (!all.is_empty()).then(|| Fact::text(format!("{all} for all headers"), italic(p.faint)));
    // As many to a line as fit, the rest on the next.
    let (mut line, mut targets, mut col) = (Vec::new(), Vec::new(), 0usize);
    let mut first = true;
    for f in [draft, html, pictures, list, Some(back), all].into_iter().flatten() {
        let w = f.width();
        if col > 0 && col + 5 + w > cw as usize {
            if first {
                doc.blank();
                first = false;
            }
            doc.push_with(Line::from(std::mem::take(&mut line)), std::mem::take(&mut targets));
            col = 0;
        }
        if col > 0 {
            line.push(s("  ·  ", fg(p.faint)));
            col += 5;
        }
        targets.extend(f.targets.into_iter().map(|(x, tw, t)| (x + col as u16, tw, t)));
        line.extend(f.spans);
        col += w;
    }
    if !line.is_empty() {
        if first {
            doc.blank();
        }
        doc.push_with(Line::from(line), targets);
    }
    doc.blank();
    doc.push_decor(Line::from(s(g.rule.repeat(cw as usize / fmt::width(g.rule).max(1)), fg(p.rule))));
    doc.blank();
}

/// An invitation's what, when, where and who, above the text.
fn invite_card(doc: &mut Doc, app: &App, id: usize, p: &Palette, g: &Glyphs, cw: u16) {
    use crate::invite::{Kind, State};
    let Some(state) = app.invites.get(&id) else { return };
    let (inv, i) = match state {
        State::Ready(inv, i) => (inv, *i),
        State::Fetching => {
            doc.push(Line::from(vec![
                s(format!("{} ", g.bar), fg(p.accent)),
                s("Reading the invitation…", italic(p.faint)),
            ]));
            doc.blank();
            return;
        }
        State::Failed => return,
    };
    let colour = if inv.kind == Kind::Cancelled { p.flag } else { p.accent };
    let bar = || s(format!("{} ", g.bar), fg(colour));
    let room = (cw as usize).saturating_sub(3);
    let line = |doc: &mut Doc, text: &str, style: Style| {
        let from = doc.lines.len();
        for piece in fmt::wrap(text, room) {
            doc.push(Line::from(vec![bar(), s(piece, style)]));
        }
        doc.wrapped(from, fmt::width(g.bar) + 1, fmt::width(g.bar) + 1, text);
    };
    line(doc, &inv.heading(), bold(colour));
    let title = if inv.summary.is_empty() { "(no title)" } else { inv.summary.as_str() };
    let title_style =
        if inv.kind == Kind::Cancelled { bold(p.dim).add_modifier(Modifier::CROSSED_OUT) } else { bold(p.strong) };
    line(doc, title, title_style);
    line(doc, &inv.when_text(), fg(p.fg));
    if !inv.location.is_empty() {
        line(doc, &inv.location, fg(p.dim));
    }
    let mut who = Vec::new();
    if let Some(o) = &inv.organizer {
        who.push(format!("from {}", if o.name.is_empty() { &o.addr } else { &o.name }));
    }
    if inv.attendees > 0 {
        who.push(format!("{} invited", inv.attendees));
    }
    if let Some(r) = &inv.repeats {
        who.push(r.clone());
    }
    if !who.is_empty() {
        line(doc, &who.join(" · "), fg(p.faint));
    }
    if inv.kind != Kind::Cancelled {
        let add = "add to calendar";
        let col = fmt::width(g.bar) as u16 + 1;
        doc.push_with(
            Line::from(vec![bar(), s(add, fg(p.link).add_modifier(Modifier::UNDERLINED))]),
            vec![(col, fmt::width(add) as u16, Target::Attachment(i))],
        );
    }
    doc.blank();
}

fn quote_level(line: &str) -> (usize, &str) {
    let mut level = 0;
    let mut rest = line;
    while let Some(r) = rest.trim_start().strip_prefix('>') {
        level += 1;
        rest = r;
    }
    if level == 0 { (0, line) } else { (level, rest.strip_prefix(' ').unwrap_or(rest)) }
}

/// A quote longer than this folds, keeping its first lines in sight.
const FOLD_OVER: usize = 6;
const FOLD_KEEP: usize = 2;

/// The quoted blocks of a text, as ranges of its lines: a run of quoted
/// lines, with blank lines between them.
fn quote_blocks(lines: &[&str]) -> Vec<std::ops::Range<usize>> {
    let mut out = Vec::new();
    let mut i = 0;
    while i < lines.len() {
        if quote_level(lines[i]).0 == 0 {
            i += 1;
            continue;
        }
        let start = i;
        let mut end = i + 1;
        let mut j = i + 1;
        while j < lines.len() {
            if quote_level(lines[j]).0 > 0 {
                end = j + 1;
            } else if !lines[j].trim().is_empty() {
                break;
            }
            j += 1;
        }
        out.push(start..end);
        i = end;
    }
    out
}

/// Whether a message's text has quotes long enough to fold.
pub fn has_folds(m: &Message) -> bool {
    let lines: Vec<&str> = m.body.lines().collect();
    quote_blocks(&lines).iter().any(|r| r.len() > FOLD_OVER)
}

/// The most of a plain-text body the reader draws.
const MAX_TEXT: usize = 512 * 1024;

fn body(doc: &mut Doc, m: &Message, theme: &Theme, g: &Glyphs, cw: usize, fold: bool) {
    let p = &theme.p;
    let bar = if is_mono(p) { fg(p.faint) } else { fg(paint::lerp(p.accent, p.reader, 0.55)) };
    let quote = if theme.italic_quotes { italic(p.quote) } else { fg(p.quote) };
    if m.body.is_empty() && m.body_state != crate::data::BodyState::Ready {
        // The preview kept with the headers, while the rest comes in.
        for piece in fmt::wrap(&m.preview, cw) {
            doc.push(Line::from(s(piece, fg(p.dim))));
        }
        if !m.preview.is_empty() {
            doc.blank();
        }
        doc.push(Line::from(s("Fetching the message…", italic(p.faint))));
        return;
    }
    let notes = m.footnotes();
    let mut in_sig = false;
    // A huge text (a log, a digest) is shown in part, so drawing stays quick.
    let (text, left) = if m.body.len() > MAX_TEXT {
        let cut = m.body[..MAX_TEXT]
            .rfind('\n')
            .unwrap_or_else(|| (0..=MAX_TEXT).rev().find(|i| m.body.is_char_boundary(*i)).unwrap_or(0));
        (&m.body[..cut], m.body.len() - cut)
    } else {
        (m.body.as_str(), 0)
    };
    let lines: Vec<&str> = text.lines().collect();
    // Lines folded away: from where the fold starts, how many.
    let folds: HashMap<usize, usize> = if fold {
        quote_blocks(&lines)
            .into_iter()
            .filter(|r| r.len() > FOLD_OVER)
            .map(|r| (r.start + FOLD_KEEP, r.len() - FOLD_KEEP))
            .collect()
    } else {
        HashMap::new()
    };
    let mut skip = 0;
    for (n, raw) in lines.iter().copied().enumerate() {
        if skip > 0 {
            skip -= 1;
            continue;
        }
        if let Some(&hidden) = folds.get(&n) {
            let level = quote_level(raw).0.max(1);
            let mut spans: Vec<Span<'static>> = (0..level).map(|_| s(format!("{} ", g.quote), bar)).collect();
            let col = (level * (fmt::width(g.quote) + 1)) as u16;
            let more = format!("▸ {hidden} more quoted line{}", if hidden == 1 { "" } else { "s" });
            let w = fmt::width(&more) as u16;
            spans.push(s(more, fg(p.link)));
            spans.push(s(" · Enter shows them", fg(p.faint)));
            doc.push_with(Line::from(spans), vec![(col, w, Target::Unfold)]);
            doc.copied_as("[…]");
            skip = hidden - 1;
            continue;
        }
        if raw == "-- " || raw == "--" {
            in_sig = true;
            doc.push(Line::from(s("--", fg(p.faint))));
            continue;
        }
        let (level, text) = quote_level(raw);
        if level > 0 || raw.starts_with("On ") && raw.ends_with("wrote:") {
            in_sig = false;
        }
        let avail = cw.saturating_sub(level * 2);
        let pieces = if text.trim().is_empty() { vec![String::new()] } else { fmt::wrap(text, avail) };
        let base = if in_sig {
            fg(p.faint)
        } else if level > 0 {
            quote
        } else {
            fg(p.fg)
        };
        let from = doc.lines.len();
        let bars = level * (fmt::width(g.quote) + 1);
        for piece in pieces {
            let mut spans: Vec<Span<'static>> = (0..level).map(|_| s(format!("{} ", g.quote), bar)).collect();
            let (more, targets) = words(&piece, bars as u16, base, p, &notes);
            spans.extend(more);
            doc.push_with(Line::from(spans), targets);
        }
        doc.wrapped(from, bars, bars, text);
    }
    if left > 0 {
        doc.blank();
        let kb = left.div_ceil(1024);
        let what = format!("… and {kb} KB more, not shown here · Ctrl+K › Open the text in another app");
        for piece in fmt::wrap(&what, cw) {
            doc.push(Line::from(s(piece, italic(p.faint))));
        }
    }
}

/// Style URLs and [n] footnote references inside a line of text, noting
/// where they are so they can be clicked.
fn words(
    text: &str,
    start: u16,
    base: Style,
    p: &Palette,
    notes: &HashMap<String, String>,
) -> (Vec<Span<'static>>, Vec<(u16, u16, Target)>) {
    let link = fg(p.link).add_modifier(Modifier::UNDERLINED);
    let mut out = Vec::new();
    let mut targets = Vec::new();
    let mut plain = String::new();
    let mut col = start;
    for tok in text.split_inclusive(' ') {
        let word = tok.trim_end();
        let bare = word.trim_end_matches(['.', ',', ')', ';']);
        let is_url = bare.starts_with("https://") || bare.starts_with("http://");
        let note = bare
            .strip_prefix('[')
            .and_then(|r| r.strip_suffix(']'))
            .filter(|n| !n.is_empty() && n.chars().all(|c| c.is_ascii_digit()));
        if is_url || note.is_some() {
            if !plain.is_empty() {
                out.push(s(std::mem::take(&mut plain), base));
            }
            let w = fmt::width(bare) as u16;
            let target = if is_url { Some(bare.to_string()) } else { note.and_then(|n| notes.get(n).cloned()) };
            if let Some(url) = target {
                targets.push((col, w, Target::Link(url)));
            }
            out.push(s(bare.to_string(), if is_url { link } else { fg(p.link) }));
            plain.push_str(&tok[bare.len()..]);
        } else {
            plain.push_str(tok);
        }
        col += fmt::width(tok) as u16;
    }
    if !plain.is_empty() {
        out.push(s(plain, base));
    }
    (out, targets)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::theme::THEMES;

    #[test]
    fn a_long_weekday_keeps_the_date_beside_the_sender() {
        use chrono::{Local, TimeZone};
        let wed = Local.with_ymd_and_hms(2026, 12, 16, 9, 2, 0).unwrap();
        let tue = Local.with_ymd_and_hms(2026, 12, 15, 10, 15, 0).unwrap();
        // Room for exactly "Tuesday 15 December 2026, 10:15".
        assert_eq!(header_date(&tue, 31), ("Tuesday 15 December 2026, 10:15".into(), true));
        assert_eq!(header_date(&wed, 31), ("Wed 16 Dec 2026, 09:02".into(), true));
        assert_eq!(header_date(&wed, 40), ("Wednesday 16 December 2026, 09:02".into(), true));
        // No room even for the short one: the full date goes underneath.
        assert_eq!(header_date(&wed, 10), ("Wednesday 16 December 2026, 09:02".into(), false));
    }

    #[test]
    fn long_lists_of_people_shorten() {
        let names: Vec<String> = ["Sam", "Ada Lindqvist", "Jonas Weber", "Mei Chen"].map(String::from).to_vec();
        assert_eq!(few(&names, 80), "Sam, Ada Lindqvist, Jonas Weber, Mei Chen");
        assert_eq!(few(&names, 36), "Sam, Ada Lindqvist and 2 others");
        assert_eq!(few(&names, 16), "Sam and 3 others");
        assert_eq!(few(&[], 20), "nobody yet");
        assert!(fmt::width(&few(&["Someone With A Very Long Name".into(), "B".into()], 16)) <= 16);
    }

    #[test]
    fn your_address_gives_way_before_your_name() {
        let p = &THEMES[0].p;
        let went = |name: &str, addr: &str| Went { name: name.into(), addr: addr.into() };
        let text =
            |people: &[Went], room| went_to(people, room, p).iter().map(|x| x.content.to_string()).collect::<String>();
        let me = [went("Sam Rivera", "sam@studio.example")];
        assert_eq!(text(&me, 40), "to Sam Rivera  sam@studio.example");
        assert_eq!(text(&me, 22), "to Sam Rivera  sam@studi…");
        assert_eq!(text(&me, 18), "to Sam Rivera");
        let many = [went("Ada", ""), went("Sam Rivera", "sam@studio.example"), went("Mei Chen", "")];
        assert_eq!(text(&many, 60), "to Ada, Sam Rivera  sam@studio.example, Mei Chen");
        assert_eq!(text(&many, 44), "to Ada and 2 others");
        assert_eq!(text(&[], 20), "to nobody yet");
        // The address is the quiet part.
        let spans = went_to(&many, 60, p);
        let faint: Vec<&str> =
            spans.iter().filter(|x| x.style.fg == Some(p.faint)).map(|x| x.content.as_ref()).collect();
        assert_eq!(faint, ["sam@studio.example"]);
        // In the full header everyone's there, whole, at any width.
        for cw in [30, 44, 80] {
            let mut doc = Doc::default();
            all_went_to(&mut doc, &many, &me, vec![s("   ● Studio", Style::new())], cw, p);
            let rows: Vec<String> =
                doc.lines.iter().map(|l| l.spans.iter().map(|x| x.content.as_ref()).collect()).collect();
            assert!(rows.iter().all(|r| fmt::width(r) <= cw), "{rows:?}");
            for want in ["to Ada,", "Mei Chen", "cc Sam Rivera  sam@", "● Studio"] {
                assert!(rows.iter().any(|r| r.contains(want)), "{want} at {cw}: {rows:?}");
            }
        }
    }

    #[test]
    fn what_does_not_fit_is_counted() {
        let p = &THEMES[0].p;
        let facts = || (0..4).map(|i| Fact::text(format!("fact number {i}"), Style::new())).collect::<Vec<_>>();
        let text = |l: &Line| l.spans.iter().map(|x| x.content.to_string()).collect::<String>();
        let (all, _) = lay_out(facts(), 3, 80, p);
        assert!(text(&all).contains("fact number 3") && !text(&all).contains("more"));
        let (some, targets) = lay_out(facts(), 3, 45, p);
        assert!(text(&some).contains("fact number 1") && text(&some).ends_with(" +2 more "), "{}", text(&some));
        assert!(fmt::width(&text(&some)) <= 45);
        assert!(matches!(targets.last(), Some((_, _, Target::FullHeader))));
    }

    #[test]
    fn links_are_targets() {
        let notes = HashMap::from([("1".to_string(), "https://a.example/x".to_string())]);
        let (_, t) = words("see https://b.example/y, and [1].", 2, Style::new(), &THEMES[0].p, &notes);
        assert_eq!(t[0], (6, 19, Target::Link("https://b.example/y".into())));
        assert_eq!(t[1].2, Target::Link("https://a.example/x".into()));
    }
}
