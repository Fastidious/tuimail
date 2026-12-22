//! The compose window: centred over the dimmed mail view, with the header
//! fields, attachment chips, the body (or its Markdown preview), and
//! address suggestions under the field being typed in.

use ratatui::{
    buffer::Buffer,
    layout::{Position, Rect},
    style::{Modifier, Style},
};
use unicode_width::UnicodeWidthChar;

use super::{account_color, bold, fg, fmt, frame, italic, paint, paint_sel, surface};
use crate::app::App;
use crate::compose::{Compose, Field, Fix, Remedy, Spot};
use crate::data::Addr;
use crate::editor::{LineInput, Select};
use crate::glyphs::Glyphs;
use crate::keys::Action;
use crate::markdown;
use crate::spell::{self, Spelling};
use crate::theme::Palette;

const LABEL_W: u16 = 9;

/// Where the window goes: centred, with room around it. Maximised, it
/// leaves only an edge of the mail view, thinner the smaller the terminal.
pub fn window(area: Rect, big: bool) -> Rect {
    let mut w = area.width.saturating_sub(6).min(100).max(area.width.min(40));
    let mut h = area.height.saturating_sub(2).min(40).max(area.height.min(12));
    if big {
        let (side, above) = ((area.width / 40).max(1), if area.height < 30 { 0 } else { area.height / 24 });
        w = w.max(area.width.saturating_sub(2 * side));
        h = h.max(area.height.saturating_sub(2 * above));
    }
    Rect::new(area.x + (area.width - w) / 2, area.y + (area.height - h) / 2, w, h)
}

pub fn render(buf: &mut Buffer, area: Rect, app: &mut App, p: &Palette, g: &Glyphs) -> Option<Position> {
    let r = window(area, app.big_compose);
    let bg = surface(p);
    let size_key = app.keymap.hint(Action::Maximise);
    let resize = if app.big_compose { "restore" } else { "maximise" };
    let spelling_key = app.keymap.hint(Action::FixSpelling);
    let select_key = app.keymap.hint(Action::SelectText);
    let rewrap_key = app.keymap.hint(Action::Rewrap);
    let (title, hints, pgp, format, warning) = {
        let c = app.compose.as_deref()?;
        let km = &app.keymap;
        let hint = |a: Action, what: &str| {
            let k = km.hint(a);
            if k.is_empty() { String::new() } else { format!("{k} {what}") }
        };
        let keyed = app.crypt.secret_for(&c.address(&app.store)).is_some();
        let hints = if c.fix.is_some() {
            vec!["Enter choose".to_string(), hint(Action::FixSpelling, "next"), "Esc close".to_string()]
        } else if c.selecting() {
            vec![
                "Ctrl+K cut".to_string(),
                hint(Action::CopyText, "copy"),
                "Ctrl+U paste".to_string(),
                if c.field == Field::Body { hint(Action::Rewrap, "re-wrap") } else { String::new() },
                "Esc cancel".to_string(),
                if c.held() { "←→↑↓ extend".to_string() } else { String::new() },
            ]
        } else {
            vec![
                hint(Action::Send, "send"),
                if c.html { hint(Action::Preview, if c.preview { "edit" } else { "preview" }) } else { String::new() },
                hint(Action::Attach, "attach"),
                hint(Action::PlainText, if c.html { "plain" } else { "HTML" }),
                if keyed {
                    hint(Action::Encrypt, if c.encrypt { "don't encrypt" } else { "encrypt" })
                } else {
                    String::new()
                },
                // Encrypting signs as well.
                if keyed && !c.encrypt {
                    hint(Action::SignOnly, if c.sign { "unsign" } else { "sign" })
                } else {
                    String::new()
                },
                hint(Action::SaveDraft, "save"),
            ]
        };
        let format = if c.html { "text and HTML" } else { "plain text only" };
        let pgp = app.compose_pgp_note(c).map(|(note, warn)| (app.keyed(&note), warn));
        (c.title(), hints, pgp, format, c.warning.as_deref().map(|w| app.keyed(w)))
    };
    frame(buf, r, p, g, title, bg);
    let inner = Rect::new(r.x + 1, r.y + 1, r.width - 2, r.height - 2);
    let from = app.compose.as_deref().map(|c| {
        let a = &app.store.accounts[c.account];
        // An alias with a name of its own shows it.
        let from = a.from(&c.from);
        let shown = if from.name == a.from_name { from.addr } else { from.full() };
        (a.name.clone(), shown, a.hue)
    })?;
    let choice = app.store.accounts.len() > 1 || app.store.accounts.iter().any(|a| !a.aliases.is_empty());
    let spell = Some(&app.spell).filter(|s| app.settings.spelling && s.ready());
    let c = app.compose.as_deref_mut()?;
    let mut marks: Vec<(Rect, Spot)> = Vec::new();

    // Saved state, top right.
    let state = if c.preview {
        "Markdown preview".to_string()
    } else if c.dirty {
        "Editing".to_string()
    } else if c.saved_at.is_some() {
        "Draft saved".to_string()
    } else {
        String::new()
    };
    if !state.is_empty() {
        paint::put_right(buf, r, r.right().saturating_sub(3), r.y, &format!(" {state} "), italic(p.faint));
    }
    // What it goes as, on the bottom edge.
    paint::put_right(buf, r, r.right().saturating_sub(3), r.bottom() - 1, &format!(" {format} "), italic(p.faint));

    let mut fields = Vec::new();
    let mut texts = Vec::new();
    let mut cursor = None;
    let mut y = inner.y + 1;
    let x_label = inner.x + 2;
    let x_val = x_label + LABEL_W;
    let val_w = inner.right().saturating_sub(x_val + 2);
    let row = |y: u16| Rect::new(inner.x, y, inner.width, 1);
    let mut suggest_anchor = None;

    for f in [Field::From, Field::To, Field::Cc, Field::Bcc, Field::Subject] {
        if y >= inner.bottom() {
            break;
        }
        let focused = c.field == f;
        if focused {
            paint::put(buf, inner, inner.x, y, g.bar, fg(p.accent));
        }
        let label = match f {
            Field::From => "From",
            Field::To => "To",
            Field::Cc => "Cc",
            Field::Bcc => "Bcc",
            _ => "Subject",
        };
        let empty = match f {
            Field::Cc => c.cc.is_empty(),
            Field::Bcc => c.bcc.is_empty(),
            _ => false,
        };
        let lstyle = if focused {
            bold(p.accent)
        } else if empty {
            fg(p.faint)
        } else {
            fg(p.dim)
        };
        paint::put(buf, inner, x_label, y, label, lstyle);
        match f {
            Field::From => {
                let (name, addr, hue) = &from;
                let mut x = paint::put(buf, inner, x_val, y, g.dot, fg(account_color(p, *hue)));
                x = paint::put(buf, inner, x + 1, y, name, bold(p.strong));
                paint::put_fit(buf, inner, x + 2, y, addr, inner.right().saturating_sub(x + 4), fg(p.dim));
                if focused && choice {
                    paint::put_right(buf, inner, inner.right() - 2, y, "← → change", italic(p.faint));
                }
            }
            Field::Subject => {
                let (pos, skip) =
                    line(buf, inner, x_val, y, val_w, &mut c.subject, focused, "No subject", bold(p.strong), p);
                texts.push((Rect::new(x_val, y, val_w, 1), f, skip));
                if let Some(sp) = spell {
                    let clip = Rect::new(x_val, y, val_w, 1).intersection(inner);
                    for s in c.misspelt_in(sp, Field::Subject, 0) {
                        mark(buf, clip, y, c.subject.chars(), 0, skip as i32, s, &c.fix, p, &mut marks);
                    }
                }
                if focused {
                    cursor = Some(pos);
                }
            }
            _ => {
                let input = match f {
                    Field::To => &mut c.to,
                    Field::Cc => &mut c.cc,
                    _ => &mut c.bcc,
                };
                if focused {
                    let ph = if f == Field::To { "Name or address" } else { "" };
                    let (pos, skip) = line(buf, inner, x_val, y, val_w, input, true, ph, fg(p.strong), p);
                    texts.push((Rect::new(x_val, y, val_w, 1), f, skip));
                    cursor = Some(pos);
                    suggest_anchor = Some((x_val, y + 1));
                } else {
                    people(buf, inner, x_val, y, val_w, &input.text(), p);
                }
            }
        }
        fields.push((row(y), f));
        y += 1;
    }

    if !c.attachments.is_empty() && y < inner.bottom() {
        let focused = c.field == Field::Attachments;
        if focused {
            paint::put(buf, inner, inner.x, y, g.bar, fg(p.accent));
        }
        paint::put(buf, inner, x_label, y, "Files", if focused { bold(p.accent) } else { fg(p.dim) });
        let mut x = x_val;
        for (i, a) in c.attachments.iter().enumerate() {
            let chip = format!(" {} {} ", g.attach, a.name);
            let style =
                if focused && i == c.attach_sel { bold(p.sel_fg).bg(p.sel_bg) } else { fg(p.link).bg(p.sel_idle) };
            let cw = fmt::width(&chip) as u16;
            if x + cw > inner.right().saturating_sub(2) {
                paint::put(buf, inner, x, y, g.more.split(' ').next().unwrap_or("…"), fg(p.faint));
                break;
            }
            x = paint::put(buf, inner, x, y, &chip, style);
            x = paint::put(buf, inner, x, y, &format!(" {}", a.size), fg(p.faint)) + 2;
        }
        if focused {
            paint::put_right(buf, inner, inner.right() - 2, y, "⌫ remove", italic(p.faint));
        }
        fields.push((row(y), Field::Attachments));
        y += 1;
    }

    // What PGP will do with it.
    if let Some((note, warn)) = &pgp
        && y < inner.bottom()
    {
        paint::put(buf, inner, x_label, y, "PGP", fg(p.dim));
        let mark = if c.encrypt { g.lock } else { g.seal };
        let x = paint::put(buf, inner, x_val, y, mark, fg(if *warn { p.flag } else { p.accent }));
        paint::put_fit(buf, inner, x + 1, y, note, val_w.saturating_sub(2), fg(if *warn { p.flag } else { p.fg }));
        y += 1;
    }

    // Rule between the header and the body.
    paint::hline(buf, inner, inner.x + 1, y, inner.width.saturating_sub(2), g.rule, fg(p.rule));
    y += 1;

    // Footer: a warning, or the keys that matter here.
    let foot_y = inner.bottom().saturating_sub(1);
    let body_rect = Rect::new(x_label, y + 1, inner.right().saturating_sub(x_label + 2), foot_y.saturating_sub(y + 2));
    let mut x = x_label;
    // Keys there's no room for go on the bottom edge.
    let mut left_over: &[String] = &[];
    if let Some(fix) = &c.fix {
        let room = inner.right().saturating_sub(x_label + 2) / 2;
        x = paint::put_fit(buf, inner, x, foot_y, &format!("“{}”", fix.word), room, bold(p.flag)) + 3;
    }
    if let Some(wmsg) = warning.as_ref().filter(|_| c.fix.is_none()) {
        let x = paint::put(buf, inner, x_label, foot_y, g.flag, fg(p.flag));
        paint::put_fit(buf, inner, x + 1, foot_y, wmsg, inner.right().saturating_sub(x + 3), bold(p.flag));
    } else {
        let end = inner.right();
        for (i, h) in hints.iter().enumerate().filter(|(_, h)| !h.is_empty()) {
            let w = fmt::width(h) as u16;
            if x + w + 2 > end {
                left_over = &hints[i..];
                break;
            }
            let (k, rest) = h.split_once(' ').unwrap_or((h, ""));
            x = paint::put(buf, inner, x, foot_y, k, fg(p.accent));
            x = paint::put(buf, inner, x + 1, foot_y, rest, fg(p.dim)) + 3;
        }
    }

    // Body.
    if body_rect.height > 0 && body_rect.width > 4 {
        let focused = c.field == Field::Body;
        if focused {
            paint::vline(buf, inner, inner.x, body_rect.y, body_rect.height, g.bar, fg(paint::lerp(p.accent, bg, 0.5)));
        }
        if c.preview {
            let lines = markdown::preview(&c.body.text(), p, body_rect.width as usize);
            let max = lines.len().saturating_sub(body_rect.height as usize);
            c.body.scroll = c.body.scroll.min(max);
            for (i, l) in lines.iter().skip(c.body.scroll).take(body_rect.height as usize).enumerate() {
                paint::put_line(buf, body_rect, body_rect.x, body_rect.y + i as u16, l);
            }
        } else {
            let pos = body(buf, body_rect, c, focused, spell, &mut marks, p);
            texts.push((body_rect, Field::Body, c.body.scroll));
            if focused {
                cursor = Some(pos);
            }
        }
        fields.push((body_rect, Field::Body));
    }

    // Suggestions drop down over everything else.
    let mut sugg_hits = Vec::new();
    if let Some((sx, sy)) = suggest_anchor.filter(|_| !c.suggestions.is_empty()) {
        let sw = 60.min(inner.right().saturating_sub(sx + 1));
        let n = c.suggestions.len() as u16;
        let box_r = Rect::new(sx.saturating_sub(1), sy, sw + 1, n.min(inner.bottom().saturating_sub(sy)));
        let sbg = paint::lerp(bg, p.strong, 0.06);
        paint::fill(buf, box_r, sbg);
        for (i, a) in c.suggestions.iter().enumerate().take(box_r.height as usize) {
            let yy = sy + i as u16;
            let rr = Rect::new(box_r.x, yy, box_r.width, 1);
            let selected = i == c.suggest_sel;
            if selected {
                paint_sel(buf, rr, p, g, true, sbg);
            }
            let mut x =
                paint::put_fit(buf, rr, sx + 1, yy, a.short(), 24, if selected { bold(p.strong) } else { fg(p.fg) });
            if !a.name.is_empty() {
                x = paint::put_fit(buf, rr, x + 2, yy, &a.addr, rr.right().saturating_sub(x + 3), fg(p.dim));
            }
            let _ = x;
            sugg_hits.push((rr, i));
        }
    }

    // What to do about a misspelt word, under it or over it.
    let mut remedy_hits = Vec::new();
    if let Some(fix) = &c.fix {
        let at = marks.iter().find(|(_, s)| *s == fix.spot).map(|(r, _)| *r);
        remedy_hits = remedies(buf, inner, fix, at, p, g);
    } else {
        // More keys on the bottom edge, as far as there's room.
        let mut x = r.x + 3;
        let end = r.right().saturating_sub(fmt::width(format) as u16 + 6);
        let spelling = if marks.is_empty() { "" } else { &spelling_key };
        let select = if c.in_text() && !c.selecting() { &select_key } else { "" };
        // While selecting, Esc only ends that.
        let esc = if c.selecting() { "" } else { "Esc" };
        let more = [(spelling, "spelling"), (select, "select"), (&size_key, resize), (esc, "close")]
            .into_iter()
            .filter(|(k, _)| !k.is_empty())
            .map(|(k, what)| format!("{k} {what}"));
        // While selecting, it's among the keys above.
        let rewrap =
            (c.in_quote() && !c.selecting() && !rewrap_key.is_empty()).then(|| format!("{rewrap_key} re-wrap"));
        for hint in more.chain(left_over.iter().filter(|h| !h.is_empty()).cloned()).chain(rewrap) {
            let hint = format!(" {hint} ");
            if x + fmt::width(&hint) as u16 <= end {
                x = paint::put(buf, r, x, r.bottom() - 1, &hint, italic(p.faint)) + 1;
            }
        }
    }

    app.hits.misspelt = marks;
    app.hits.remedies = remedy_hits;
    app.hits.compose_area = r;
    app.hits.compose_fields = fields;
    app.hits.compose_text = texts;
    app.hits.suggestions = sugg_hits;
    cursor
}

/// A one-line input with horizontal scrolling; returns the cursor position
/// and the columns scrolled out of sight.
#[allow(clippy::too_many_arguments)]
fn line(
    buf: &mut Buffer,
    clip: Rect,
    x: u16,
    y: u16,
    w: u16,
    input: &mut LineInput,
    focused: bool,
    placeholder: &str,
    style: Style,
    p: &Palette,
) -> (Position, usize) {
    if input.is_empty() {
        if !placeholder.is_empty() {
            paint::put_fit(buf, clip, x, y, placeholder, w, italic(p.faint));
        }
        return (Position::new(x, y), 0);
    }
    let text = input.text();
    let skip = if focused { input.scroll_into(w as usize) } else { 0 };
    let shown = fmt::skip_cols(&text, skip);
    if focused {
        let clip = Rect::new(x, y, w, 1).intersection(clip);
        paint::put(buf, clip, x, y, &shown, style);
        if let Some(s) = input.selection()
            && let Some(r) = span(clip, y, input.chars(), 0, skip as i32, s.start.1, s.end.1)
        {
            buf.set_style(r, fg(p.sel_fg).bg(p.sel_bg));
        }
    } else {
        paint::put_fit(buf, clip, x, y, &shown, w, style);
    }
    (Position::new(x + (input.cursor_x().saturating_sub(skip)) as u16, y), skip)
}

/// An unfocused recipient field: names, or addresses, kept short; anything
/// that isn't an address is flagged.
fn people(buf: &mut Buffer, clip: Rect, x: u16, y: u16, w: u16, text: &str, p: &Palette) {
    let addrs: Vec<Addr> = text.split(',').filter_map(Addr::parse).collect();
    let mut cx = x;
    let end = x + w;
    for (i, a) in addrs.iter().enumerate() {
        let piece = if i + 1 < addrs.len() { format!("{}, ", a.short()) } else { a.short().to_string() };
        let style = if a.looks_valid() { fg(p.strong) } else { fg(p.flag) };
        let pw = fmt::width(&piece) as u16;
        if cx + pw > end {
            let rest = format!("+{}", addrs.len() - i);
            paint::put(buf, clip, cx.min(end.saturating_sub(rest.len() as u16)), y, &rest, fg(p.dim));
            return;
        }
        cx = paint::put(buf, clip, cx, y, &piece, style);
    }
}

/// Where characters `start..end` are in a line whose characters from `from`
/// on are drawn at `clip`, scrolled sideways by `off` columns. None if
/// they're out of sight.
fn span(clip: Rect, y: u16, line: &[char], from: usize, off: i32, start: usize, end: usize) -> Option<Rect> {
    let cols = |a: usize, b: usize| line[a..b].iter().map(|c| c.width().unwrap_or(0)).sum::<usize>() as i32;
    let (start, end) = (start.max(from), end.min(line.len()));
    let left = cols(from, start) - off;
    let right = (left + cols(start, end.max(start))).min(clip.width as i32);
    let left = left.max(0);
    (right > left).then(|| Rect::new(clip.x + left as u16, y, (right - left) as u16, 1).intersection(clip))
}

/// Underline a misspelt word, or what there is of it here: see `span`.
#[allow(clippy::too_many_arguments)]
fn mark(
    buf: &mut Buffer,
    clip: Rect,
    y: u16,
    line: &[char],
    from: usize,
    off: i32,
    s: Spot,
    fix: &Option<Fix>,
    p: &Palette,
    marks: &mut Vec<(Rect, Spot)>,
) {
    let Some(r) = span(clip, y, line, from, off, s.start, s.end) else { return };
    let open = fix.as_ref().is_some_and(|f| f.spot == s);
    let style = if open { bold(p.sel_fg).bg(p.sel_bg) } else { fg(p.flag) };
    buf.set_style(r, style.add_modifier(Modifier::UNDERLINED));
    marks.push((r, s));
}

/// The list under a misspelt word: what may have been meant, then adding it
/// to your dictionary or ignoring it. Returns where each row is.
fn remedies(buf: &mut Buffer, inner: Rect, fix: &Fix, at: Option<Rect>, p: &Palette, g: &Glyphs) -> Vec<(Rect, usize)> {
    let label = |r: &Remedy| match r {
        Remedy::Use(w) => w.clone(),
        Remedy::Add => "Add to dictionary".to_string(),
        Remedy::Ignore => "Ignore in this message".to_string(),
    };
    let widest = fix.remedies.iter().map(|r| fmt::width(&label(r))).max().unwrap_or(0) as u16;
    let w = (widest + 4).min(inner.width);
    let n = fix.remedies.len() as u16;
    // The footer says what the keys do, so it stays in view. Where the word
    // itself has no room on the screen, the list goes above the footer.
    let floor = inner.bottom().saturating_sub(1);
    let at = at.unwrap_or(Rect::new(inner.x + 2, floor, 1, 1));
    let below = floor.saturating_sub(at.y + 1);
    let above = at.y.saturating_sub(inner.y);
    let (y, h) =
        if below >= n || below >= above { (at.y + 1, n.min(below)) } else { (at.y - n.min(above), n.min(above)) };
    let x = at.x.saturating_sub(2).min(inner.right().saturating_sub(w)).max(inner.x);
    let r = Rect::new(x, y, w, h);
    let bg = paint::lerp(surface(p), p.strong, 0.06);
    paint::fill(buf, r, bg);
    let skip = (fix.sel + 1).saturating_sub(h as usize);
    let mut hits = Vec::new();
    for (i, remedy) in fix.remedies.iter().enumerate().skip(skip).take(h as usize) {
        let row = Rect::new(r.x, r.y + (i - skip) as u16, r.width, 1);
        let picked = i == fix.sel;
        if picked {
            paint_sel(buf, row, p, g, true, bg);
        }
        let style = match remedy {
            _ if picked => bold(p.strong),
            Remedy::Use(_) => fg(p.fg),
            _ => fg(p.dim),
        };
        paint::put_fit(buf, row, row.x + 2, row.y, &label(remedy), row.width.saturating_sub(3), style);
        hits.push((row, i));
    }
    hits
}

/// The body editor, soft-wrapped; returns the cursor position.
fn body(
    buf: &mut Buffer,
    r: Rect,
    c: &mut Compose,
    focused: bool,
    spell: Option<&Spelling>,
    marks: &mut Vec<(Rect, Spot)>,
    p: &Palette,
) -> Position {
    c.body.width = r.width as usize;
    c.body.height = r.height as usize;
    if focused {
        c.body.ensure_visible();
    }
    let segs = c.body.segs();
    c.body.scroll = c.body.scroll.min(segs.len().saturating_sub(1));
    let text = c.body.text();
    let sig_row = text.lines().position(|l| l == "-- ");
    let mut quote_after_sig = None;
    if let Some(sr) = sig_row {
        quote_after_sig = text
            .lines()
            .enumerate()
            .skip(sr)
            .find(|(_, l)| l.starts_with('>') || (l.starts_with("On ") && l.ends_with("wrote:")))
            .map(|(i, _)| i);
    }
    let own = spell.map(|_| spell::own_lines(c.body.lines())).unwrap_or_default();
    let mut wrong: (usize, Vec<Spot>) = (usize::MAX, Vec::new());
    for (i, s) in segs.iter().skip(c.body.scroll).take(r.height as usize).enumerate() {
        let full = c.body.line(s.row);
        let in_sig = sig_row.is_some_and(|sr| s.row >= sr) && quote_after_sig.is_none_or(|q| s.row < q);
        let style = if in_sig {
            fg(p.faint)
        } else if full.starts_with('>') || (full.starts_with("On ") && full.ends_with("wrote:")) {
            fg(p.quote)
        } else if full.starts_with('#') {
            bold(p.accent)
        } else {
            fg(p.fg)
        };
        paint::put(buf, r, r.x, r.y + i as u16, &c.body.seg_text(*s), style);
        let Some(sp) = spell.filter(|_| own[s.row]) else { continue };
        if wrong.0 != s.row {
            wrong = (s.row, c.misspelt_in(sp, Field::Body, s.row));
        }
        let line = &c.body.lines()[s.row][..s.end];
        for w in wrong.1.iter().filter(|w| w.start < s.end && w.end > s.start) {
            mark(buf, r, r.y + i as u16, line, s.start, 0, *w, &c.fix, p, marks);
        }
    }
    if let Some(sel) = c.body.selection().filter(|_| focused) {
        let style = fg(p.sel_fg).bg(p.sel_bg);
        for (i, s) in segs.iter().skip(c.body.scroll).take(r.height as usize).enumerate() {
            if !(sel.start.0..=sel.end.0).contains(&s.row) {
                continue;
            }
            let (line, y) = (&c.body.lines()[s.row], r.y + i as u16);
            let start = if s.row == sel.start.0 { sel.start.1 } else { 0 };
            let end = if s.row == sel.end.0 { sel.end.1 } else { line.len() };
            if start <= s.end
                && let Some(at) = span(r, y, &line[..s.end], s.start, 0, start, end)
            {
                buf.set_style(at, style);
            }
            // A line break shows as one more column, or an empty line in
            // the middle would look left out.
            if s.row < sel.end.0 && s.end == line.len() {
                let x = r.x + fmt::width(&c.body.seg_text(*s)) as u16;
                buf.set_style(Rect::new(x, y, 1, 1).intersection(r), style);
            }
        }
    }
    let (v, x) = c.body.cursor_visual();
    let vy = v.saturating_sub(c.body.scroll) as u16;
    Position::new(r.x + (x as u16).min(r.width.saturating_sub(1)), r.y + vy.min(r.height.saturating_sub(1)))
}
