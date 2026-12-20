//! Folders and labels, grouped by account, with unified views on top; or,
//! on narrow terminals, a rail of icons and account dots.

use ratatui::{buffer::Buffer, layout::Rect, style::Color};

use super::{account_color, bold, fg, is_mono, italic, paint, paint_sel};
use crate::app::{App, Focus};
use crate::data::Role;
use crate::glyphs::{Glyphs, IconSet};
use crate::theme::Palette;

enum Entry {
    Brand,
    Gap,
    Section(Option<usize>),
    Folder(usize),
}

/// Paint the sidebar background; returns the colour at a given row.
fn background(buf: &mut Buffer, area: Rect, p: &Palette) -> impl Fn(u16) -> Color + use<> {
    let gradient = p.sidebar != p.sidebar_end;
    if gradient {
        paint::fill_v(buf, area, p.sidebar, p.sidebar_end);
    } else {
        paint::fill(buf, area, p.sidebar);
    }
    let (top, bottom, y0, h) = (p.sidebar, p.sidebar_end, area.y, area.height.max(2) - 1);
    move |y: u16| if gradient { paint::lerp(top, bottom, (y - y0) as f32 / h as f32) } else { top }
}

pub fn render(buf: &mut Buffer, area: Rect, app: &App, p: &Palette, g: &Glyphs) -> (Vec<(Rect, usize)>, usize) {
    let row_bg = background(buf, area, p);
    let st = &app.store;
    let mut entries = vec![Entry::Brand, Entry::Gap];
    let mut cur: Option<Option<usize>> = None;
    for (i, f) in st.folders.iter().enumerate() {
        if cur != Some(f.account) {
            if cur.is_some() {
                entries.push(Entry::Gap);
            }
            entries.push(Entry::Section(f.account));
            cur = Some(f.account);
        }
        entries.push(Entry::Folder(i));
    }

    let top = area.y + 1;
    let visible = area.height.saturating_sub(2) as usize;
    let sel_idx = entries.iter().position(|e| matches!(e, Entry::Folder(i) if *i == app.folder)).unwrap_or(0);
    let mut off = app.sidebar_offset.min(entries.len().saturating_sub(1));
    if sel_idx < off {
        off = sel_idx.saturating_sub(1);
    }
    if visible > 0 && sel_idx >= off + visible {
        off = sel_idx + 1 - visible;
    }

    let focused = app.focus == Focus::Sidebar;
    let searching = app.search.is_some();
    let mono = is_mono(p);
    let x0 = area.x + 2;
    let right = area.right().saturating_sub(2);
    let mut hits = Vec::new();

    for (row, e) in entries.iter().enumerate().skip(off).take(visible) {
        let y = top + (row - off) as u16;
        match e {
            Entry::Gap => {}
            Entry::Brand => brand(buf, area, x0, y, p, g),
            Entry::Section(acc) => {
                let label = match acc {
                    None => "Unified",
                    Some(a) => st.accounts[*a].name.as_str(),
                };
                let mut x = x0;
                if let (Some(a), false) = (acc, mono) {
                    x = paint::put(buf, area, x, y, g.dot, fg(account_color(p, st.accounts[*a].hue))) + 1;
                }
                let (text, style) =
                    if mono { (label.to_uppercase(), fg(p.faint)) } else { (label.to_string(), bold(p.dim)) };
                // An account that can't reach its server says so here too.
                let trouble = acc.and_then(|a| app.live.as_ref()?.states.get(a)).and_then(|s| match s {
                    crate::sync::State::Offline(_) => Some("offline"),
                    crate::sync::State::Refused(_) => Some("signed out"),
                    _ => None,
                });
                let mut end = right;
                if let Some(t) = trouble {
                    end = paint::put_right(buf, area, right, y, t, italic(p.flag)).saturating_sub(1);
                }
                paint::put_fit(buf, area, x, y, &text, end.saturating_sub(x), style);
            }
            Entry::Folder(fi) => {
                let f = &st.folders[*fi];
                let r = Rect::new(area.x, y, area.width, 1);
                let selected = *fi == app.folder && !searching;
                if selected {
                    paint_sel(buf, r, p, g, focused, row_bg(y));
                }
                let (muted, unread) = (st.is_muted(f), st.unread_told(f));
                let mut x = x0;
                let icon = g.folder(f.role);
                if !icon.is_empty() {
                    paint::put(buf, area, x, y, icon, fg(if selected { p.accent } else { p.dim }));
                    x += 2;
                }
                let count = match f.role {
                    Role::Drafts | Role::Outbox | Role::Waiting => Some(st.total_in(f)).filter(|n| *n > 0),
                    _ => Some(unread).filter(|n| *n > 0),
                };
                let mut end = right;
                if muted {
                    end = paint::put_right(buf, area, right, y, g.mute, fg(p.faint)).saturating_sub(1);
                } else if let Some(n) = count {
                    let style = if matches!(f.role, Role::Drafts | Role::Waiting) {
                        italic(p.faint)
                    } else if mono {
                        fg(p.fg)
                    } else {
                        bold(p.accent)
                    };
                    end = paint::put_right(buf, area, right, y, &n.to_string(), style).saturating_sub(1);
                }
                let style = if selected {
                    bold(p.strong)
                } else if unread > 0 {
                    fg(p.strong)
                } else {
                    fg(p.fg)
                };
                paint::put_fit(buf, area, x, y, &f.name, end.saturating_sub(x), style);
                hits.push((r, *fi));
            }
        }
    }
    (hits, off)
}

pub(super) fn brand(buf: &mut Buffer, area: Rect, x: u16, y: u16, p: &Palette, g: &Glyphs) {
    if is_mono(p) {
        let x = paint::put(buf, area, x, y, "TUIMAIL", bold(p.strong));
        paint::put(buf, area, x + 1, y, g.cursor, fg(p.faint));
    } else {
        let x = paint::put(buf, area, x, y, g.node_flag, fg(p.accent));
        paint::put(buf, area, x + 1, y, "tuimail", bold(p.strong));
    }
}

fn rail_icon(g: &Glyphs, role: Role) -> &'static str {
    match g.set {
        IconSet::Nerd => g.folder(role),
        IconSet::Unicode => match role {
            Role::Unread => "●",
            Role::Flagged => "★",
            Role::Waiting => "◔",
            _ => "◎",
        },
        IconSet::Ascii => match role {
            Role::Unread => "U",
            Role::Flagged => "!",
            Role::Waiting => "W",
            _ => "A",
        },
    }
}

/// The narrow version: unified views as icons, then one dot per account
/// standing for its inbox.
pub fn rail(buf: &mut Buffer, area: Rect, app: &App, p: &Palette, g: &Glyphs) -> Vec<(Rect, usize)> {
    let row_bg = background(buf, area, p);
    let st = &app.store;
    let focused = app.focus == Focus::Sidebar;
    let x = area.x + 1;
    paint::put(buf, area, x + 1, area.y + 1, if is_mono(p) { "T" } else { g.node_flag }, bold(p.accent));
    let mut y = area.y + 3;
    let mut hits = Vec::new();
    let mut was_unified = true;
    for fi in app.sidebar_folders() {
        let f = &st.folders[fi];
        if was_unified && !f.role.is_unified() {
            y += 1;
            was_unified = false;
        }
        if y >= area.bottom() {
            break;
        }
        let r = Rect::new(area.x, y, area.width, 1);
        let selected = fi == app.folder && app.search.is_none();
        if selected {
            paint_sel(buf, r, p, g, focused, row_bg(y));
        }
        let (icon, colour) = match f.account {
            None => (rail_icon(g, f.role), if selected { p.accent } else { p.dim }),
            Some(a) => (g.dot, account_color(p, st.accounts[a].hue)),
        };
        paint::put(buf, area, x + 1, y, icon, fg(colour));
        let unread = st.unread_told(f);
        if st.is_muted(f) {
            paint::put(buf, area, x + 3, y, g.mute, fg(p.faint));
        } else if unread > 0 && f.role != Role::Flagged {
            let n = if unread > 9 { "+".to_string() } else { unread.to_string() };
            paint::put(buf, area, x + 3, y, &n, bold(if is_mono(p) { p.fg } else { p.accent }));
        }
        hits.push((r, fi));
        y += 1;
    }
    hits
}
