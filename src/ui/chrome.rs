//! The status line and the keys overlay, which is written from the keymap
//! so it always tells the truth about your bindings.

use ratatui::{buffer::Buffer, layout::Rect};

use super::{bold, fg, fmt, frame, is_mono, italic, paint, surface};
use crate::app::{App, View};
use crate::glyphs::Glyphs;
use crate::keys::{Action, Keymap, Scope};
use crate::theme::{Palette, Theme};

pub fn status(buf: &mut Buffer, r: Rect, app: &App, theme: &Theme, g: &Glyphs) {
    let p = &theme.p;
    paint::fill(buf, r, p.status);
    let mono = is_mono(p);
    let mut x = r.x + 2;
    let (summary, warn, busy) = app.sync_summary(r.width >= 90);
    let (mark, colour) = if warn {
        (g.warn, p.flag)
    } else if busy {
        const SPIN: [&str; 4] = ["◐", "◓", "◑", "◒"];
        let t = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_millis()).unwrap_or(0);
        (if g.set == crate::glyphs::IconSet::Ascii { "*" } else { SPIN[(t / 200) as usize % 4] }, p.accent)
    } else {
        (g.dot, if mono { p.fg } else { p.link })
    };
    x = paint::put(buf, r, x, r.y, mark, fg(colour));
    let room = (r.width / 3).max(12);
    let shown = fmt::fit(&summary, room as usize);
    x = paint::put(buf, r, x + 1, r.y, &shown, fg(if warn { p.flag } else { p.dim }));
    let view = match app.view {
        View::Flat => "Flat view",
        View::Threaded => "Threaded view",
    };
    // A cursor in the message has things to say, and takes the room.
    let cursor = app.read.sel.filter(|s| !s.by_mouse);
    if cursor.is_none() {
        x = paint::put(buf, r, x + 3, r.y, view, fg(p.faint));
    }
    // A selection of several, while there is one.
    if !app.marked.is_empty() {
        let n = app.marked.len();
        x = paint::put(buf, r, x + 3, r.y, &format!("{} {n} selected", g.marked), bold(p.accent));
        x = paint::put(buf, r, x, r.y, " · Esc clears", fg(p.faint));
    }
    let help = app.keymap.hint(Action::Help);
    let palette = app.palette_key();
    let hint = if r.width < 90 || palette.is_empty() {
        format!("{help} keys")
    } else {
        format!("{palette} commands · {help} keys")
    };
    let hint_x = paint::put_right(buf, r, r.right().saturating_sub(2), r.y, &hint, fg(p.dim));
    if let Some(s) = cursor {
        let (what, then) = match (s.range().is_some(), s.started()) {
            (true, _) => ("Selecting", " · Enter copies · Esc stops"),
            (_, true) => ("Selecting", " · move to the end of it"),
            _ => ("Cursor", " · Enter to select · Esc stops"),
        };
        x = paint::put(buf, r, x + 3, r.y, what, bold(p.accent));
        x = paint::put_fit(buf, r, x, r.y, then, hint_x.saturating_sub(x + 2), fg(p.faint));
    }

    let info = theme.name.to_string();
    let info_x = if hint_x > x + fmt::width(&info) as u16 + 4 {
        paint::put_right(buf, r, hint_x.saturating_sub(3), r.y, &info, fg(p.faint))
    } else {
        hint_x
    };

    if let Some((msg, _, warn)) = &app.toast {
        let msg = &app.keyed(msg);
        let w = fmt::width(msg) as u16;
        let mid = r.x + r.width.saturating_sub(w) / 2;
        let start = mid.max(x + 3);
        let end = info_x.saturating_sub(2);
        // A long message may cover the hints rather than be cut short.
        let (start, end) = if start + w > end { (x + 3, r.right().saturating_sub(2)) } else { (start, end) };
        if start + 2 < end {
            if start + w > info_x {
                paint::fill(buf, Rect::new(start, r.y, end - start, 1), p.status);
            }
            let style = if *warn { bold(p.flag) } else { bold(p.accent) };
            paint::put_fit(buf, r, start, r.y, msg, end - start, style);
        }
    }
}

#[derive(Clone)]
enum HelpRow {
    Head(String),
    Key(Vec<String>, String),
    /// An action with no key: reached through the palette.
    Name(String),
    Gap,
}

fn keys_of(km: &Keymap, a: Action) -> Vec<String> {
    let keys: Vec<String> = km.keys_for(a).iter().map(|k| k.display()).collect();
    if keys.is_empty() { vec!["unbound".into()] } else { keys }
}

/// As many of the keys as fit in `w` columns.
fn fit_keys(keys: &[String], w: usize) -> String {
    let mut out = String::new();
    for k in keys {
        let next = if out.is_empty() { k.clone() } else { format!("{out} {k}") };
        if fmt::width(&next) > w {
            break;
        }
        out = next;
    }
    if out.is_empty() { fmt::fit(&keys[0], w) } else { out }
}

fn help_rows(km: &Keymap) -> Vec<HelpRow> {
    let mut rows = Vec::new();
    let section = |rows: &mut Vec<HelpRow>, title: &str, items: Vec<(Vec<String>, String)>| {
        if !rows.is_empty() {
            rows.push(HelpRow::Gap);
        }
        rows.push(HelpRow::Head(title.to_uppercase()));
        rows.extend(items.into_iter().map(|(k, d)| HelpRow::Key(k, d)));
    };
    let fixed =
        |list: &[(&str, &str)]| list.iter().map(|(k, d)| (vec![k.to_string()], d.to_string())).collect::<Vec<_>>();
    // Only what has a key; the rest are listed at the end, by name.
    let actions = |scope: Scope| {
        Action::ALL
            .into_iter()
            .filter(|a| a.scope() == scope && !km.keys_for(*a).is_empty())
            .map(|a| (keys_of(km, a), a.label().to_string()))
            .collect::<Vec<_>>()
    };
    section(
        &mut rows,
        "Move",
        fixed(&[
            ("↑ ↓", "previous / next"),
            ("PgUp PgDn", "a page at a time"),
            ("Tab", "next pane"),
            ("Enter", "open · edit a draft"),
            ("Space", "scroll the message"),
            ("Shift+↑↓", "pick several"),
            ("type", "filter the list"),
            ("Esc", "clear filter · back"),
        ]),
    );
    section(&mut rows, "Mail", actions(Scope::Main));
    let mut writing = actions(Scope::Compose);
    writing.extend(fixed(&[
        ("Tab", "next field"),
        ("← →", "From: switch account"),
        ("Ctrl+K", "cut · or to line end"),
        ("Ctrl+U", "paste what was cut"),
        ("Ctrl+Z", "undo typing"),
        ("Esc", "close, keep draft"),
    ]));
    section(&mut rows, "Writing", writing);
    let mut text = actions(Scope::Text);
    text.extend(fixed(&[("Shift+← →", "select too"), ("Enter", "copy · while reading")]));
    section(&mut rows, "Text", text);
    section(&mut rows, "App", actions(Scope::Global));
    section(
        &mut rows,
        "Mouse",
        fixed(&[
            ("click", "select · twice opens"),
            ("Ctrl+click", "pick several"),
            ("wheel", "scroll under pointer"),
            ("drag", "resize · select text"),
            ("2, 3 clicks", "a word, a paragraph"),
        ]),
    );
    let rest: Vec<HelpRow> = Action::ALL
        .into_iter()
        .filter(|a| km.keys_for(*a).is_empty())
        .map(|a| HelpRow::Name(a.label().to_string()))
        .collect();
    if !rest.is_empty() {
        rows.push(HelpRow::Gap);
        rows.push(HelpRow::Head("ALSO IN THE PALETTE".into()));
        rows.extend(rest);
    }
    rows
}

/// The keys overlay, in as many columns as fit, and pages if it still
/// doesn't. Returns its rectangle and the number of pages.
pub fn help(buf: &mut Buffer, area: Rect, km: &Keymap, p: &Palette, g: &Glyphs, page: usize) -> (Rect, usize) {
    let mut rows = help_rows(km);
    let usable_h = area.height.saturating_sub(6).max(4) as usize;
    let max_cols = (area.width.saturating_sub(4) / 36).clamp(1, 3) as usize;
    if rows.len().div_ceil(max_cols) > usable_h {
        rows.retain(|r| !matches!(r, HelpRow::Gap));
    }
    let n = rows.len();
    let cols = n.div_ceil(usable_h).clamp(1, max_cols);
    let height = if n <= cols * usable_h { (n.div_ceil(cols) + 1).min(usable_h) } else { usable_h };

    // Flow the rows down the columns; a column that starts mid-section
    // repeats its heading.
    let mut columns: Vec<Vec<HelpRow>> = vec![Vec::new()];
    let mut head = String::new();
    for row in rows {
        if columns.last().is_some_and(|c| c.len() >= height) {
            match &row {
                HelpRow::Gap => continue,
                HelpRow::Key(..) | HelpRow::Name(_) => columns.push(vec![HelpRow::Head(format!("{head} (CONT.)"))]),
                HelpRow::Head(_) => columns.push(Vec::new()),
            }
        }
        if let HelpRow::Head(t) = &row {
            head = t.clone();
        }
        if let Some(c) = columns.last_mut() {
            c.push(row);
        }
    }
    let pages = columns.len().div_ceil(cols).max(1);
    let page = page.min(pages - 1);
    let shown = &columns[page * cols..((page + 1) * cols).min(columns.len())];

    let col_w = (area.width.saturating_sub(4) / cols as u16).min(46);
    let key_w: u16 = if col_w >= 44 { 20 } else { 14 };
    let w = (cols as u16 * col_w + 2).min(area.width.saturating_sub(2));
    let h = (height as u16 + 4).min(area.height.saturating_sub(1));
    let r = Rect::new(area.x + (area.width - w) / 2, area.y + (area.height - h) / 2, w, h);
    frame(buf, r, p, g, "Keys", surface(p));
    let inner = Rect::new(r.x + 1, r.y + 2, w - 2, h - 3);
    for (ci, column) in shown.iter().enumerate() {
        let x = inner.x + ci as u16 * col_w;
        for (i, row) in column.iter().enumerate() {
            let y = inner.y + i as u16;
            match row {
                HelpRow::Head(t) => {
                    paint::put(buf, inner, x + 2, y, t, fg(p.faint));
                }
                HelpRow::Key(k, d) => {
                    paint::put(buf, inner, x + 3, y, &fit_keys(k, key_w as usize - 2), bold(p.accent));
                    paint::put_fit(buf, inner, x + 3 + key_w, y, d, col_w.saturating_sub(key_w + 4), fg(p.fg));
                }
                HelpRow::Name(d) => {
                    paint::put_fit(buf, inner, x + 3, y, d, col_w.saturating_sub(5), fg(p.dim));
                }
                HelpRow::Gap => {}
            }
        }
    }
    let foot = if pages > 1 {
        let nav = if page + 1 < pages { "→ more" } else { "← back" };
        format!(" {}/{pages} · {nav} · other keys close ", page + 1)
    } else {
        " any key closes ".to_string()
    };
    paint::put_right(buf, r, r.right().saturating_sub(3), r.bottom() - 1, &foot, italic(p.faint));
    (r, pages)
}
