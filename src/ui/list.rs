//! The message list: a time column, a rail with one node per message, and
//! initials pills; flat or threaded.

use ratatui::{buffer::Buffer, layout::Rect};

use super::{account_color, bold, fg, fmt, italic, paint, paint_sel, pill_style};
use crate::app::{App, Focus, MsgRow, Row, View};
use crate::data::{Message, Role};
use crate::glyphs::Glyphs;
use crate::keys::Action;
use crate::theme::Palette;

pub struct ListOut {
    pub hits: Vec<(Rect, usize)>,
    pub offset: usize,
    pub page: usize,
}

struct Ctx<'a> {
    app: &'a App,
    p: &'a Palette,
    g: &'a Glyphs,
    area: Rect,
    right: u16,
    focused: bool,
    unified: bool,
    sent_view: bool,
}

pub fn render(buf: &mut Buffer, area: Rect, app: &App, p: &Palette, g: &Glyphs) -> ListOut {
    paint::fill(buf, area, p.list);
    let st = &app.store;
    let folder = &st.folders[app.folder];
    let ty = area.y + 1;
    let x0 = area.x + 2;
    let right = area.right().saturating_sub(2);
    let n_msgs = app.rows.iter().filter(|r| matches!(r, Row::Msg(_))).count();

    // ── title row ────────────────────────────────────────────────────────
    let mut x = x0;
    if let Some(q) = &app.search {
        x = paint::put(buf, area, x, ty, g.search, fg(p.accent));
        x = paint::put(buf, area, x + 1, ty, "Search", bold(p.accent));
        x = paint::put(buf, area, x + 1, ty, "·", fg(p.faint));
        let asking = if app.asking_server() { " · asking the server…" } else { "" };
        let found = match n_msgs {
            1 => format!("1 message{asking} · Esc back"),
            n => format!("{n} messages{asking} · Esc back"),
        };
        let fx = paint::put_right(buf, area, right, ty, &found, fg(p.faint));
        x = paint::put_fit(buf, area, x + 1, ty, q, fx.saturating_sub(x + 3), italic(p.strong));
    } else {
        x = paint::put(buf, area, x, ty, &folder.name, bold(p.accent));
        if let Some(a) = folder.account {
            x = paint::put(buf, area, x + 1, ty, "·", fg(p.faint));
            x = paint::put(buf, area, x + 1, ty, &st.accounts[a].name, italic(p.dim));
        }
    }
    if !app.filter.is_empty() {
        let found = format!("{n_msgs} found");
        let fx = if app.search.is_some() { right } else { paint::put_right(buf, area, right, ty, &found, fg(p.faint)) };
        let q = format!("{} {}", g.search, app.filter);
        let qw = fmt::width(&q) as u16 + 1;
        let qx = fx.saturating_sub(qw + 2).max(x + 2);
        let end = paint::put_fit(buf, area, qx, ty, &q, fx.saturating_sub(qx + 2), bold(p.accent));
        paint::put(buf, area, end, ty, g.cursor, fg(p.accent));
    } else if app.search.is_none() {
        let unread = st.unread_in(folder);
        let (s, style) =
            if unread > 0 { (format!("{unread} unread"), fg(p.dim)) } else { ("All read".into(), fg(p.faint)) };
        paint::put_right(buf, area, right, ty, &s, style);
    }

    // ── rows ─────────────────────────────────────────────────────────────
    let rows_top = ty + 2;
    let avail = area.bottom().saturating_sub(rows_top);
    let rows = &app.rows;
    let mut off = app.list_offset.min(rows.len().saturating_sub(1));
    if let Some(s) = app.sel.and_then(|id| app.row_of(id)) {
        // The first message under a header brings the header with it.
        off = off.min(match rows[..s] {
            [.., Row::Header(_), Row::Gap] => s - 2,
            _ => s,
        });
        while off < s && (s - off + 1) as u16 > avail {
            off += 1;
        }
    }

    let ctx = Ctx {
        app,
        p,
        g,
        area,
        right,
        focused: app.focus == Focus::List,
        unified: app.mixes_accounts(),
        sent_view: app.search.is_none() && matches!(folder.role, Role::Sent | Role::Drafts | Role::Waiting),
    };

    let mut hits = Vec::new();
    for (i, row) in rows.iter().enumerate().skip(off).take(avail as usize) {
        let y = rows_top + (i - off) as u16;
        match row {
            Row::Header(b) => {
                paint::put(buf, area, area.x + 8, y, g.vrule, fg(p.faint));
                let col = paint::lerp(p.accent, p.list, 0.3);
                paint::put(buf, area, area.x + 10, y, &b.label(&st.now), bold(col));
            }
            // The rail runs on through the space.
            Row::Gap => {
                paint::put(buf, area, area.x + 8, y, g.vrule, fg(p.faint));
            }
            Row::Msg(r) => {
                let rect = Rect::new(area.x, y, area.width, 1);
                timeline(buf, &ctx, rect, r);
                hits.push((rect, r.id));
            }
        }
    }

    if n_msgs == 0 {
        let msg = if !app.filter.is_empty() {
            format!("Nothing matches “{}”", app.filter)
        } else if let Some(q) = &app.search {
            format!("No mail matches “{q}”")
        } else if matches!(folder.role, Role::Inbox | Role::AllInboxes) {
            "Inbox zero. Enjoy it.".to_string()
        } else if folder.role == Role::Waiting {
            "Nobody owes you an answer.".to_string()
        } else {
            "Nothing here.".to_string()
        };
        let w = fmt::width(&msg) as u16;
        let cx = area.x + area.width.saturating_sub(w) / 2;
        paint::put(buf, area, cx, rows_top + avail / 3, &msg, italic(p.faint));
        if let Some(more) = search_hint(app, area.width as usize) {
            let cx = area.x + area.width.saturating_sub(fmt::width(&more) as u16) / 2;
            paint::put_fit(
                buf,
                area,
                cx,
                rows_top + avail / 3 + 1,
                &more,
                area.right().saturating_sub(cx),
                fg(p.faint),
            );
        }
    }

    ListOut { page: avail.max(1) as usize, hits, offset: off }
}

/// What to try when a search finds nothing.
fn search_hint(app: &App, width: usize) -> Option<String> {
    let q = app.search.as_ref().filter(|_| app.filter.is_empty())?;
    if crate::search::parse(q).odd_date() {
        return Some("Dates go like 2014, 2014-10 or 2014-10-05".into());
    }
    if !app.can_ask_server() {
        return None;
    }
    let (key, name) = (app.keymap.hint(Action::Palette), Action::SearchServer.label());
    let long = format!("Older mail may have it · {key} › “{name}”");
    Some(if fmt::width(&long) <= width { long } else { format!("{key} › {name}") })
}

fn party(c: &Ctx, m: &Message) -> String {
    let st = &c.app.store;
    if c.sent_view || (m.is_mine() && m.folder == Role::Drafts) {
        let to = st.people(m.account, &m.to);
        if to.is_empty() { "(no recipient)".into() } else { format!("to {to}") }
    } else if m.is_mine() {
        "You".into()
    } else {
        m.from.short().to_string()
    }
}

fn prefix(r: &MsgRow, g: &Glyphs) -> String {
    if r.depth == 0 {
        return String::new();
    }
    let mut s: String = r.guides.iter().take(5).map(|&on| if on { g.pipe } else { "  " }).collect();
    s.push_str(if r.last { g.last } else { g.branch });
    s.push(' ');
    s
}

/// Status glyphs drawn right-to-left, ending at `end`; returns the new end.
fn status_glyphs(buf: &mut Buffer, c: &Ctx, m: &Message, y: u16, mut end: u16) -> u16 {
    let (p, g) = (c.p, c.g);
    // Something wrong on the way out.
    if c.app.outbox_note(m.id).is_some_and(|(_, warn)| warn) {
        end = paint::put_right(buf, c.area, end, y, g.warn, fg(p.flag)).saturating_sub(1);
    }
    if m.flagged {
        end = paint::put_right(buf, c.area, end, y, g.flag, fg(p.flag)).saturating_sub(1);
    }
    let sealed = crate::crypt::kind_of(m);
    let encrypted = sealed.is_some()
        && (m.attachments.iter().any(|a| a.mime.eq_ignore_ascii_case("application/pgp-encrypted"))
            || m.body.contains("-----BEGIN PGP MESSAGE-----"));
    if encrypted {
        end = paint::put_right(buf, c.area, end, y, g.lock, fg(p.accent)).saturating_sub(1);
    }
    // A sealed message's own parts are no files of its.
    let files =
        if sealed == Some(crate::crypt::Kind::Mime) { c.app.unsealed_files(m.id) } else { !m.attachments.is_empty() };
    if files {
        end = paint::put_right(buf, c.area, end, y, g.attach, fg(p.dim)).saturating_sub(1);
    }
    if m.replied {
        end = paint::put_right(buf, c.area, end, y, g.replied, fg(p.faint)).saturating_sub(1);
    }
    end
}

fn timeline(buf: &mut Buffer, c: &Ctx, rect: Rect, r: &MsgRow) {
    let st = &c.app.store;
    let (p, g) = (c.p, c.g);
    let m = &st.messages[r.id];
    let selected = c.app.sel == Some(r.id);
    let marked = c.app.marked.contains(&r.id);
    let (area, y) = (c.area, rect.y);
    if selected {
        paint_sel(buf, rect, p, g, c.focused, p.list);
    } else if marked {
        paint::fill(buf, rect, paint::lerp(p.list, p.accent, 0.13));
    }
    let now = &st.now;
    let t = if c.app.view == View::Threaded || c.app.search.is_some() {
        fmt::compact_date(&m.date, now)
    } else {
        fmt::grouped_time(&m.date, now)
    };
    let tstyle = if selected && c.focused {
        fg(p.accent)
    } else if m.unread {
        fg(p.fg)
    } else {
        fg(p.faint)
    };
    paint::put_right(buf, area, area.x + 7, y, &t, tstyle);

    let (node, ncol) = if marked {
        (g.marked, p.accent)
    } else if selected && c.focused {
        (g.node_sel, p.accent)
    } else if m.flagged {
        (g.node_flag, p.flag)
    } else if m.unread {
        (g.node_unread, p.accent)
    } else {
        (g.node, p.faint)
    };
    paint::put(buf, area, area.x + 8, y, node, fg(ncol));

    let mut end = c.right;
    if c.unified {
        let col = account_color(p, st.accounts[m.account].hue);
        end = paint::put_right(buf, area, end, y, g.dot, fg(col)).saturating_sub(1);
    }
    end = status_glyphs(buf, c, m, y, end);

    let mut x = paint::put(buf, area, area.x + 10, y, &prefix(r, g), fg(p.faint));
    let mine = m.is_mine();
    let key = if mine { &st.accounts[m.account].address } else { &m.from.addr };
    let pill = format!(" {} ", fmt::initials(if mine { st.my_name(m) } else { m.from.short() }));
    x = paint::put(buf, area, x, y, &pill, pill_style(p, mine, key)) + 1;
    let style = if m.unread { bold(p.strong) } else { fg(p.fg) };
    let sender_max = 20.min(end.saturating_sub(x + 2));
    x = paint::put_fit(buf, area, x, y, &party(c, m), sender_max, style);
    if m.folder == Role::Drafts && !c.sent_view {
        x = paint::put(buf, area, x + 1, y, "draft", italic(p.flag));
    }
    if r.count > 1 && x + 4 < end {
        x = paint::put(buf, area, x + 1, y, &r.count.to_string(), fg(p.faint));
    }

    let sealed = c.app.sealed_line(m.id);
    let locked = sealed.as_ref().is_some_and(|(_, snip)| snip.is_empty());
    let (subject, snip) = sealed.unwrap_or_else(|| (m.subject.clone(), m.snippet()));
    // A reply in a thread shows its text; one still sealed says so.
    let snip = if r.depth > 0 && locked { "encrypted".to_string() } else { snip };
    let (main, snippet) = if r.depth > 0 { (snip, String::new()) } else { (subject, snip) };
    let main = if main.trim().is_empty() && r.depth == 0 { "(no subject)".to_string() } else { main };
    let mx = x + 2;
    if mx + 4 < end {
        let mstyle = if r.depth > 0 {
            fg(p.dim)
        } else if m.unread {
            fg(p.strong)
        } else {
            fg(p.fg)
        };
        let xs = paint::put_fit(buf, area, mx, y, &main, end.saturating_sub(mx + 1), mstyle);
        if !snippet.is_empty() && xs + 6 < end {
            paint::put_fit(buf, area, xs + 2, y, &snippet, end - xs - 3, fg(p.faint));
        }
    }
}
