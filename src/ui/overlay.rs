//! Windows over the main view: the command palette, the move and label
//! pickers, the file chooser and the keys overlay.

use ratatui::{
    buffer::Buffer,
    layout::{Position, Rect},
};

use super::{bold, chrome, fg, fmt, frame, headers, italic, paint, paint_sel, put_hits, sidebar, surface};
use crate::app::{App, Cmd, Files, Overlay, Palette as Commands, PickKind, Picker};
use crate::editor::LineInput;
use crate::glyphs::Glyphs;
use crate::theme::Palette;

pub fn render(buf: &mut Buffer, area: Rect, app: &mut App, p: &Palette, g: &Glyphs) -> Option<Position> {
    let mut hits = Vec::new();
    // This one draws its text box, which keeps its own size and scroll.
    if let Some(Overlay::AccountSettings(f)) = app.overlay.as_mut() {
        let address = app.store.accounts[f.account].address.clone();
        let (rect, cursor) = account_settings(buf, area, f, &address, p, g);
        app.hits.overlay = hits;
        app.hits.overlay_area = rect;
        return cursor;
    }
    // This one keeps its scroll in bounds, and asks the app what to say.
    if matches!(app.overlay, Some(Overlay::Headers(_)))
        && let Some(Overlay::Headers(mut h)) = app.overlay.take()
    {
        app.hits.overlay_area = headers::render(buf, area, &mut h, app, p, g);
        app.hits.overlay = hits;
        app.overlay = Some(Overlay::Headers(h));
        return None;
    }
    let (rect, cursor) = match app.overlay.as_ref()? {
        Overlay::Help(page) => {
            let (r, pages) = chrome::help(buf, area, &app.keymap, p, g, *page);
            app.help_pages = pages;
            (r, None)
        }
        Overlay::About => (about(buf, area, p, g), None),
        Overlay::Palette(c) => palette(buf, area, c, app, p, g, &mut hits),
        Overlay::Pick(k) => picker(buf, area, k, app, p, g, &mut hits),
        Overlay::Files(f) => files(buf, area, f, p, g, &mut hits),
        Overlay::Account(f) => account(buf, area, f, p, g),
        Overlay::Ask(a) => ask(buf, area, a, p, g),
        Overlay::Confirm(c) => confirm(buf, area, c, p, g),
        Overlay::FolderName(f) => folder_name(buf, area, f, p, g),
        Overlay::AccountSettings(_) | Overlay::Headers(_) => return None,
        Overlay::Keys(k) => key_list(buf, area, k, p, g, &mut hits),
    };
    app.hits.overlay = hits;
    app.hits.overlay_area = rect;
    cursor
}

/// A window near the top third of the screen, as tall as its content.
fn window(area: Rect, w: u16, rows: u16) -> Rect {
    let w = w.min(area.width.saturating_sub(4));
    let h = (rows + 4).min(area.height.saturating_sub(2));
    let y = area.y + (area.height / 6).min(area.height.saturating_sub(h) / 2);
    Rect::new(area.x + (area.width - w) / 2, y, w, h)
}

/// The text input at the top of a window; returns the cursor position.
fn input(buf: &mut Buffer, r: Rect, y: u16, inp: &LineInput, placeholder: &str, p: &Palette, g: &Glyphs) -> Position {
    let x = paint::put(buf, r, r.x + 2, y, g.search, fg(p.accent)) + 1;
    let w = r.right().saturating_sub(x + 2);
    if inp.is_empty() {
        paint::put_fit(buf, r, x, y, placeholder, w, italic(p.faint));
        return Position::new(x, y);
    }
    let text = inp.text();
    let cx = inp.cursor_x() as u16;
    let skip = cx.saturating_sub(w.saturating_sub(1));
    let shown = fmt::skip_cols(&text, skip as usize);
    paint::put_fit(buf, r, x, y, &shown, w, bold(p.strong));
    Position::new(x + cx - skip, y)
}

/// One labelled line of a form; returns where the cursor goes.
#[allow(clippy::too_many_arguments)]
fn form_field(
    buf: &mut Buffer,
    r: Rect,
    y: u16,
    label: &str,
    inp: &LineInput,
    placeholder: &str,
    mask: Option<&str>,
    focused: bool,
    p: &Palette,
    g: &Glyphs,
) -> Position {
    let lx = r.x + 3;
    if focused {
        paint::put(buf, r, r.x + 1, y, g.bar, fg(p.accent));
    }
    paint::put(buf, r, lx, y, label, if focused { bold(p.accent) } else { fg(p.dim) });
    let x = lx + 15;
    let w = r.right().saturating_sub(x + 2);
    if inp.is_empty() {
        paint::put_fit(buf, r, x, y, placeholder, w, italic(p.faint));
        return Position::new(x, y);
    }
    let text = match mask {
        Some(m) => m.repeat(inp.text().chars().count()),
        None => inp.text(),
    };
    let cx = match mask {
        Some(_) => inp.text().chars().count().min(inp.cursor_x()) as u16,
        None => inp.cursor_x() as u16,
    };
    let skip = cx.saturating_sub(w.saturating_sub(1));
    let shown = fmt::skip_cols(&text, skip as usize);
    paint::put_fit(buf, r, x, y, &shown, w, if focused { bold(p.strong) } else { fg(p.fg) });
    Position::new(x + cx - skip, y)
}

/// Who hosts the mail: every choice in a row, or just the picked one where
/// they don't fit.
fn service_field(buf: &mut Buffer, r: Rect, y: u16, f: &crate::addaccount::AccountForm, p: &Palette, g: &Glyphs) {
    use crate::addaccount::{SERVICE, SERVICES};
    let focused = f.field == SERVICE;
    if focused {
        paint::put(buf, r, r.x + 1, y, g.bar, fg(p.accent));
    }
    paint::put(buf, r, r.x + 3, y, "Mail is with", if focused { bold(p.accent) } else { fg(p.dim) });
    let mut x = r.x + 18;
    let room = r.right().saturating_sub(x + 2) as usize;
    let all: usize = SERVICES.iter().map(|(_, name)| fmt::width(name) + 3).sum::<usize>() - 3;
    for (service, name) in SERVICES {
        let picked = service == f.service;
        if !picked && all > room {
            continue;
        }
        let style = if picked {
            bold(if focused { p.accent } else { p.strong }).add_modifier(ratatui::style::Modifier::UNDERLINED)
        } else {
            fg(p.faint)
        };
        x = paint::put(buf, r, x, y, name, style) + 3;
    }
}

fn account(
    buf: &mut Buffer,
    area: Rect,
    f: &crate::addaccount::AccountForm,
    p: &Palette,
    g: &Glyphs,
) -> (Rect, Option<Position>) {
    use crate::addaccount::{ADDRESS, CODE, NAME, PASSWORD, SERVER, SERVICE, SMTP, USERNAME};
    let fields = f.shown();
    let microsoft = f.provider() == crate::account::Provider::Outlook;
    let width = 74u16.min(area.width.saturating_sub(4));
    let inner = width.saturating_sub(6);
    // What to do next, under the fields.
    let mut help: Vec<(String, ratatui::style::Style)> = Vec::new();
    let quiet = italic(p.faint);
    if microsoft {
        let say = match &f.signin {
            None => "Enter opens Microsoft's sign-in page in your browser. There's no password to type here.",
            Some((s, _)) if s.pastes() => {
                "In the browser, pick your account and allow access. It then ends on a page that \
                 can't be reached; that's expected. Copy that page's whole address and paste it above."
            }
            Some(_) => "In the browser, pick your account and allow access; tuimail sees the answer by itself.",
        };
        help.extend(fmt::wrap(say, inner as usize).into_iter().map(|l| (l, fg(p.dim))));
        if let (true, Some((s, _))) = (f.no_browser, &f.signin) {
            help.push(("Couldn't open a browser. Open this address yourself:".into(), bold(p.flag)));
            let chars: Vec<char> = s.url.chars().collect();
            help.extend(chars.chunks(inner.max(8) as usize).map(|c| (c.iter().collect(), fg(p.link))));
        }
    } else if !f.describe().is_empty() {
        if f.icloud_domain() {
            let say = "Apple signs you in with your @icloud.com address, not this one.";
            help.extend(fmt::wrap(say, inner as usize).into_iter().map(|l| (l, fg(p.dim))));
        }
        help.extend(fmt::wrap(f.provider().password_help(), inner as usize).into_iter().take(2).map(|l| (l, quiet)));
    }
    if f.signin.is_none() && !f.lookup.note.is_empty() {
        let note = fmt::wrap(&f.lookup.note, inner as usize).into_iter().map(|l| (l, fg(p.fg)));
        help.splice(0..0, note);
    }
    let about = f.describe();
    let about_rows = if about.is_empty() { 0 } else { fmt::wrap(&about, inner as usize).len().min(2) as u16 };
    // Inside the border: the intro and a gap, the fields and a gap, the
    // server line, a gap, what to do, a gap, a rule and the footer.
    let gap = u16::from(about_rows > 0 && !help.is_empty());
    let inside = 2 + fields.len() as u16 + 1 + about_rows + gap + help.len() as u16 + 3;
    let r = window(area, width, inside.saturating_sub(2));
    let bg = surface(p);
    frame(buf, r, p, g, if f.signin.is_some() { "Sign in with Microsoft" } else { "Add account" }, bg);
    let intro = if microsoft {
        "Outlook.com: you sign in with your Microsoft account."
    } else {
        "Gmail, iCloud, Outlook.com or any IMAP server."
    };
    paint::put_fit(buf, r, r.x + 3, r.y + 1, intro, inner, fg(p.dim));
    let mut y = r.y + 3;
    let mut cursor = None;
    let mask = if g.set == crate::glyphs::IconSet::Ascii { "*" } else { "•" };
    let smtp_hint = format!("{}  (host:587 for STARTTLS)", f.smtp_guess());
    for &i in &fields {
        if i == SERVICE {
            service_field(buf, r, y, f, p, g);
            y += 1;
            continue;
        }
        let (label, placeholder, m) = match i {
            NAME => ("Your name", "as people see it when you write", None),
            ADDRESS => ("Email address", "you@example.com", None),
            SERVER => ("IMAP server", "imap.example.com  (host:143 for STARTTLS)", None),
            SMTP => ("SMTP server", smtp_hint.as_str(), None),
            USERNAME if f.icloud_domain() => ("Username", "your @icloud.com address", None),
            USERNAME => ("Username", "the same as the address", None),
            PASSWORD => ("App password", "kept in the system keychain", Some(mask)),
            CODE => ("Page address", "https://localhost/?code=…", None),
            _ => continue,
        };
        let pos = form_field(buf, r, y, label, &f.inputs[i], placeholder, m, f.field == i, p, g);
        if f.field == i {
            cursor = Some(pos);
        }
        y += 1;
    }
    y += 1;
    if !about.is_empty() {
        let lines = fmt::wrap(&about, inner as usize);
        for line in lines.iter().take(2) {
            paint::put_fit(buf, r, r.x + 3, y, line, inner, fg(p.link));
            y += 1;
        }
        y += gap;
    }
    let foot = r.bottom().saturating_sub(2);
    for (line, style) in &help {
        if y + 1 >= foot {
            break;
        }
        paint::put_fit(buf, r, r.x + 3, y, line, inner, *style);
        y += 1;
    }
    paint::hline(buf, r, r.x + 1, foot - 1, r.width - 2, g.rule, fg(p.rule));
    let spinner = |buf: &mut Buffer, since: &std::time::Instant, text: &str| {
        const SPIN: [&str; 4] = ["◐", "◓", "◑", "◒"];
        let frame = (since.elapsed().as_millis() / 150) as usize % 4;
        let spin = if g.set == crate::glyphs::IconSet::Ascii { "*" } else { SPIN[frame] };
        let x = paint::put(buf, r, r.x + 3, foot, spin, fg(p.accent));
        paint::put_fit(buf, r, x + 1, foot, text, inner, fg(p.dim));
    };
    match (&f.checking, &f.error, &f.signin) {
        (Some((_, since)), _, _) => {
            let what = if microsoft {
                "Signing in with Microsoft… · Esc stops"
            } else {
                "Checking with the server… · Esc stops"
            };
            spinner(buf, since, what);
            cursor = None;
        }
        (None, Some(e), _) => {
            paint::put_fit(buf, r, r.x + 3, foot, e, inner, bold(p.flag));
        }
        (None, None, Some((s, since))) if !s.pastes() => {
            spinner(buf, since, "Waiting for the browser… · Ctrl+O opens the page again · Esc cancel");
            cursor = None;
        }
        (None, None, Some(_)) => {
            let hint = "Enter sign in · Ctrl+O opens the page again · Esc cancel";
            paint::put_fit(buf, r, r.x + 3, foot, hint, inner, fg(p.faint));
        }
        (None, None, None) if f.field == SERVICE => {
            paint::put_fit(buf, r, r.x + 3, foot, "← → choose · Enter next · Esc cancel", inner, fg(p.faint));
        }
        (None, None, None) if microsoft => {
            paint::put_fit(buf, r, r.x + 3, foot, "Enter sign in with Microsoft · Esc cancel", inner, fg(p.faint));
        }
        (None, None, None) => {
            paint::put_fit(buf, r, r.x + 3, foot, "Enter next · Ctrl+J add · Esc cancel", inner, fg(p.faint));
        }
    }
    (r, cursor)
}

/// An account's name and aliases, then the name and signature of the address
/// picked: its own, or an alias.
fn account_settings(
    buf: &mut Buffer,
    area: Rect,
    f: &mut crate::accounts::Settings,
    address: &str,
    p: &Palette,
    g: &Glyphs,
) -> (Rect, Option<Position>) {
    use crate::accounts::{ADDRESS, ALIASES, FROM_NAME, NAME, SIGNATURE};
    let r = window(area, 72, 17);
    let bg = surface(p);
    frame(buf, r, p, g, &format!("Account settings · {address}"), bg);
    let mut cursor = None;
    let foot = r.bottom().saturating_sub(2);
    // A blank row between, where there's room for it.
    let gap = if r.height < 19 { 1 } else { 2 };
    let y = |field: usize| r.y + 2 + field as u16 * gap;
    let (account_name, unsigned) = (f.senders[0].from_name.text(), f.senders[0].signature.text().is_empty());
    let (at, count) = (f.at, f.senders.len());
    let who = &mut f.senders[at];
    let alias = at > 0;
    let as_account = format!("{account_name}, like the account");
    let from_hint =
        if alias && !account_name.trim().is_empty() { as_account.as_str() } else { "how people see you in From" };
    for (field, label, input, hint) in [
        (NAME, "Name", &f.name, "shown in the folders, e.g. Work"),
        (ALIASES, "Aliases", &f.aliases, "your other addresses here, commas between"),
        (FROM_NAME, "Your name", &who.from_name, from_hint),
    ] {
        let pos = form_field(buf, r, y(field), label, input, hint, None, f.field == field, p, g);
        if f.field == field {
            cursor = Some(pos);
        }
    }
    // Whose name and signature these are.
    let picking = f.field == ADDRESS;
    if picking {
        paint::put(buf, r, r.x + 1, y(ADDRESS), g.bar, fg(p.accent));
    }
    paint::put(buf, r, r.x + 3, y(ADDRESS), "Address", if picking { bold(p.accent) } else { fg(p.dim) });
    let which = if count > 1 { format!("← → {} of {count}", at + 1) } else { String::new() };
    let room = r.width.saturating_sub(22 + fmt::width(&which) as u16);
    let style = if picking { bold(p.strong) } else { fg(p.fg) };
    paint::put_fit(buf, r, r.x + 18, y(ADDRESS), &who.address, room, style);
    paint::put_right(buf, r, r.right().saturating_sub(3), y(ADDRESS), &which, italic(p.faint));
    // The signature: a few lines of Markdown, as compose writes it.
    let sy = y(SIGNATURE);
    let focused = f.field == SIGNATURE;
    if focused {
        paint::put(buf, r, r.x + 1, sy, g.bar, fg(p.accent));
    }
    paint::put(buf, r, r.x + 3, sy, "Signature", if focused { bold(p.accent) } else { fg(p.dim) });
    let rows = foot.saturating_sub(sy + 1).clamp(1, 5);
    let box_r = Rect::new(r.x + 16, sy, r.width.saturating_sub(20), rows);
    paint::fill(buf, box_r, paint::lerp(bg, p.strong, 0.04));
    who.signature.width = box_r.width as usize;
    who.signature.height = box_r.height as usize;
    if focused {
        who.signature.ensure_visible();
    }
    let segs = who.signature.segs();
    if who.signature.text().is_empty() && !focused {
        let none = if alias && !who.unsigned && !unsigned { "the account's" } else { "none" };
        paint::put(buf, r, box_r.x, box_r.y, none, italic(p.faint));
    }
    for (i, s) in segs.iter().skip(who.signature.scroll).take(box_r.height as usize).enumerate() {
        paint::put(buf, box_r, box_r.x, box_r.y + i as u16, &who.signature.seg_text(*s), fg(p.fg));
    }
    if focused {
        let (v, x) = who.signature.cursor_visual();
        let vy = v.saturating_sub(who.signature.scroll) as u16;
        cursor = Some(Position::new(box_r.x + x as u16, box_r.y + vy.min(box_r.height - 1)));
    }
    paint::hline(buf, r, r.x + 1, foot - 1, r.width - 2, g.rule, fg(p.rule));
    match &f.error {
        Some(e) => {
            paint::put_fit(buf, r, r.x + 3, foot, e, r.width - 6, bold(p.flag));
        }
        None => {
            let mut x = r.x + 3;
            for (k, what) in [("Ctrl+S", "save"), ("Tab", "next"), ("Esc", "cancel")] {
                x = paint::put(buf, r, x, foot, k, fg(p.accent));
                x = paint::put(buf, r, x + 1, foot, what, fg(p.dim)) + 3;
            }
        }
    }
    (r, cursor)
}

/// The name, what it is and the version.
fn about(buf: &mut Buffer, area: Rect, p: &Palette, g: &Glyphs) -> Rect {
    let what = concat!(env!("CARGO_PKG_DESCRIPTION"), ".");
    let version = format!("Version {}", crate::version());
    let w = fmt::width(what).max(fmt::width(&version)) as u16 + 6;
    let r = window(area, w, 3);
    frame(buf, r, p, g, "About", surface(p));
    let inner = r.width.saturating_sub(6);
    sidebar::brand(buf, r, r.x + 3, r.y + 2, p, g);
    paint::put_fit(buf, r, r.x + 3, r.y + 3, what, inner, fg(p.fg));
    paint::put_fit(buf, r, r.x + 3, r.y + 4, &version, inner, fg(p.dim));
    paint::put_right(buf, r, r.right().saturating_sub(3), r.bottom() - 1, " any key closes ", italic(p.faint));
    r
}

/// Your PGP keys and everyone else's.
fn key_list(
    buf: &mut Buffer,
    area: Rect,
    k: &crate::crypt::KeyList,
    p: &Palette,
    g: &Glyphs,
    hits: &mut Vec<(Rect, usize)>,
) -> (Rect, Option<Position>) {
    let shown = (area.height.saturating_sub(10) / 2).clamp(2, 12) as usize;
    let rows = k.rows.len().min(shown);
    let r = window(area, 76, rows as u16 * 2 + 1);
    let bg = surface(p);
    frame(buf, r, p, g, &format!("PGP keys · {}", k.rows.len()), bg);
    let first = scroll_to(k.sel, rows);
    let inner = r.width.saturating_sub(6);
    for (n, (i, row)) in k.rows.iter().enumerate().skip(first).take(rows).enumerate() {
        let y = r.y + 1 + n as u16 * 2;
        let line = Rect::new(r.x + 1, y, r.width - 2, 2);
        if i == k.sel {
            paint_sel(buf, line, p, g, true, bg);
        }
        let mark = if row.mine.is_some() { g.lock } else { g.seal };
        let x = paint::put(buf, r, r.x + 3, y, mark, fg(if row.mine.is_some() { p.accent } else { p.dim }));
        paint::put_fit(buf, r, x + 1, y, &row.who, inner.saturating_sub(24), bold(p.strong));
        let short = crate::openpgp::spaced(&row.fpr[row.fpr.len().saturating_sub(16)..]);
        paint::put_right(buf, r, r.right().saturating_sub(3), y, &short, fg(p.faint));
        paint::put_fit(buf, r, x + 1, y + 1, &row.detail, inner.saturating_sub(2), fg(p.dim));
        hits.push((line, i));
    }
    let foot = r.bottom().saturating_sub(2);
    paint::hline(buf, r, r.x + 1, foot - 1, r.width - 2, g.rule, fg(p.rule));
    let mut x = r.x + 3;
    let at = k.rows.get(k.sel);
    let keys = [
        ("Enter", "use this one", at.is_some_and(|r| r.spare)),
        ("Ctrl+S", "back up", at.is_some_and(|r| r.mine.is_some())),
        ("⌫", "remove", true),
        ("Esc", "close", true),
    ];
    for (key, what, _) in keys.into_iter().filter(|k| k.2) {
        x = paint::put(buf, r, x, foot, key, fg(p.accent));
        x = paint::put(buf, r, x + 1, foot, what, fg(p.dim)) + 3;
    }
    (r, None)
}

/// "Are you sure?": what will happen, then Enter or Esc.
fn confirm(
    buf: &mut Buffer,
    area: Rect,
    c: &crate::lists::Confirm,
    p: &Palette,
    g: &Glyphs,
) -> (Rect, Option<Position>) {
    let width = 64u16.min(area.width.saturating_sub(4));
    let inner = width.saturating_sub(6) as usize;
    let lines: Vec<(String, bool)> = c
        .lines
        .iter()
        .enumerate()
        .flat_map(|(i, l)| {
            let mut v: Vec<(String, bool)> = fmt::wrap(l, inner).into_iter().map(|w| (w, i == 0)).collect();
            if i + 1 < c.lines.len() {
                v.push((String::new(), false));
            }
            v
        })
        .collect();
    let r = window(area, width, lines.len() as u16 + 4);
    let bg = surface(p);
    frame(buf, r, p, g, &c.title, bg);
    for (i, (l, first)) in lines.iter().enumerate() {
        let style = if *first { bold(p.strong) } else { fg(p.dim) };
        paint::put_fit(buf, r, r.x + 3, r.y + 1 + i as u16, l, inner as u16, style);
    }
    let foot = r.bottom().saturating_sub(2);
    paint::hline(buf, r, r.x + 1, foot - 1, r.width - 2, g.rule, fg(p.rule));
    let (k, rest) = c.yes.split_once(' ').unwrap_or((&c.yes, ""));
    let mut x = r.x + 3;
    // Nothing to say yes to yet, when the server is still being asked.
    if !c.yes.is_empty() {
        x = paint::put(buf, r, x, foot, k, fg(p.accent));
        x = paint::put(buf, r, x + 1, foot, rest, fg(p.fg)) + 3;
    }
    let x = paint::put(buf, r, x, foot, "Esc", fg(p.accent));
    paint::put(buf, r, x + 1, foot, "cancel", fg(p.dim));
    (r, None)
}

/// A name for a new folder, or another for this one.
fn folder_name(
    buf: &mut Buffer,
    area: Rect,
    f: &crate::folders::NameForm,
    p: &Palette,
    g: &Glyphs,
) -> (Rect, Option<Position>) {
    let r = window(area, 64, 5);
    frame(buf, r, p, g, &f.title, surface(p));
    let inner = r.width.saturating_sub(6);
    paint::put_fit(buf, r, r.x + 3, r.y + 1, &f.hint, inner, fg(p.dim));
    let pos = form_field(buf, r, r.y + 3, "Name", &f.input, "e.g. Receipts", None, true, p, g);
    let foot = r.bottom().saturating_sub(2);
    paint::hline(buf, r, r.x + 1, foot - 1, r.width - 2, g.rule, fg(p.rule));
    match &f.error {
        Some(e) => paint::put_fit(buf, r, r.x + 3, foot, e, inner, bold(p.flag)),
        None => paint::put_fit(buf, r, r.x + 3, foot, "Enter save · Esc cancel", inner, fg(p.faint)),
    };
    (r, Some(pos))
}

/// A small window asking for one thing, kept out of sight as it's typed.
fn ask(buf: &mut Buffer, area: Rect, a: &crate::crypt::Ask, p: &Palette, g: &Glyphs) -> (Rect, Option<Position>) {
    let r = window(area, 60, 5);
    let bg = surface(p);
    frame(buf, r, p, g, &a.title, bg);
    let inner = r.width.saturating_sub(6);
    paint::put_fit(buf, r, r.x + 3, r.y + 1, &a.prompt, inner, fg(p.dim));
    let mask = if g.set == crate::glyphs::IconSet::Ascii { "*" } else { "•" };
    let pos = form_field(buf, r, r.y + 3, "Passphrase", &a.input, "never stored", Some(mask), true, p, g);
    let foot = r.bottom().saturating_sub(2);
    paint::hline(buf, r, r.x + 1, foot - 1, r.width - 2, g.rule, fg(p.rule));
    match &a.error {
        Some(e) => paint::put_fit(buf, r, r.x + 3, foot, e, inner, bold(p.flag)),
        None => paint::put_fit(buf, r, r.x + 3, foot, "Enter continue · Esc cancel", inner, fg(p.faint)),
    };
    (r, Some(pos))
}

fn scroll_to(sel: usize, visible: usize) -> usize {
    if visible == 0 { 0 } else { sel.saturating_sub(visible - 1) }
}

fn palette(
    buf: &mut Buffer,
    area: Rect,
    c: &Commands,
    app: &App,
    p: &Palette,
    g: &Glyphs,
    hits: &mut Vec<(Rect, usize)>,
) -> (Rect, Option<Position>) {
    // Rows: items plus one heading per group change, and while browsing a
    // blank line to set each group apart. Results stay close together.
    let browsing = c.input.is_empty();
    let mut lines: Vec<(Option<&str>, Option<usize>)> = Vec::new();
    let mut last = "";
    for (i, it) in c.items.iter().enumerate() {
        if it.group != last {
            if browsing && !lines.is_empty() {
                lines.push((None, None));
            }
            lines.push((Some(it.group), None));
            last = it.group;
        }
        lines.push((None, Some(i)));
    }
    let r = window(area, 76, (lines.len() as u16).clamp(6, 18) + 1);
    let bg = surface(p);
    frame(buf, r, p, g, "", bg);
    let ask =
        if app.compose.is_some() { "Type a command…" } else { "Type a command, a folder, or search all mail…" };
    let cursor = input(buf, r, r.y + 1, &c.input, ask, p, g);
    paint::hline(buf, r, r.x + 1, r.y + 2, r.width - 2, g.rule, fg(p.rule));

    let list = Rect::new(r.x + 1, r.y + 3, r.width - 2, r.height.saturating_sub(4));
    let sel_line = lines.iter().position(|l| l.1 == Some(c.sel)).unwrap_or(0);
    let mut off = scroll_to(sel_line, list.height as usize);
    if off > 0
        && lines.get(off.saturating_sub(1)).is_some_and(|l| l.0.is_some())
        && sel_line - off + 1 < list.height as usize
    {
        off -= 1;
    }
    if lines.is_empty() {
        paint::put(buf, list, list.x + 3, list.y, "Nothing matches.", italic(p.faint));
    }
    // What's in effect lines up in a column of its own, left of the keys.
    let keys_w = c.items.iter().filter(|i| matches!(i.cmd, Cmd::Run(_))).map(|i| fmt::width(&i.detail)).max();
    let state_right = list.right().saturating_sub(2 + keys_w.map_or(0, |w| w.min(24) as u16 + 3));
    for (row, (head, item)) in lines.iter().enumerate().skip(off).take(list.height as usize) {
        let y = list.y + (row - off) as u16;
        if let Some(h) = head {
            paint::put(buf, list, list.x + 2, y, &h.to_uppercase(), fg(p.faint));
            continue;
        }
        let Some(i) = *item else { continue };
        let it = &c.items[i];
        let rr = Rect::new(list.x, y, list.width, 1);
        let selected = i == c.sel;
        if selected {
            paint_sel(buf, rr, p, g, true, bg);
        }
        let dx = if it.detail.is_empty() {
            list.right().saturating_sub(2)
        } else {
            let style = if selected { fg(p.dim) } else { fg(p.faint) };
            paint::put_right(buf, list, list.right().saturating_sub(2), y, &fmt::fit(&it.detail, 24), style)
        };
        let state = match it.cmd {
            Cmd::Run(a) => app.in_effect(a),
            _ => None,
        };
        let dx = match state {
            Some(now) => {
                // Out of the column, up against the key, if the label needs it.
                let need = list.x + 5 + (fmt::width(&it.label) + fmt::width(now)) as u16;
                let close = if it.detail.is_empty() { dx } else { dx.saturating_sub(2) };
                let right = if need <= state_right { state_right } else { close };
                paint::put_right(buf, list, right, y, now, fg(p.accent))
            }
            None => dx,
        };
        let base = if selected { bold(p.strong) } else { fg(p.fg) };
        put_hits(buf, list, list.x + 3, y, &it.label, dx.saturating_sub(list.x + 5), &it.hits, base, bold(p.accent));
        hits.push((rr, i));
    }
    (r, Some(cursor))
}

fn picker(
    buf: &mut Buffer,
    area: Rect,
    k: &Picker,
    app: &App,
    p: &Palette,
    g: &Glyphs,
    hits: &mut Vec<(Rect, usize)>,
) -> (Rect, Option<Position>) {
    let st = &app.store;
    let n = k.targets.len();
    let what = if n == 1 { "message".to_string() } else { format!("{n} messages") };
    let title = match k.kind {
        PickKind::Move => format!("Move {what} to…"),
        PickKind::Labels => format!("Label {what}"),
    };
    let r = window(area, 48, (k.shown.len() as u16).clamp(3, 12));
    let bg = surface(p);
    frame(buf, r, p, g, &title, bg);
    let cursor = input(buf, r, r.y + 1, &k.input, "Filter…", p, g);
    paint::hline(buf, r, r.x + 1, r.y + 2, r.width - 2, g.rule, fg(p.rule));
    let list = Rect::new(r.x + 1, r.y + 3, r.width - 2, r.height.saturating_sub(4));
    let off = scroll_to(k.sel, list.height as usize);
    if k.shown.is_empty() {
        paint::put(buf, list, list.x + 3, list.y, "Nothing matches.", italic(p.faint));
    }
    for (row, (i, h)) in k.shown.iter().enumerate().skip(off).take(list.height as usize) {
        let y = list.y + (row - off) as u16;
        let (label, fi) = &k.all[*i];
        let rr = Rect::new(list.x, y, list.width, 1);
        let selected = row == k.sel;
        if selected {
            paint_sel(buf, rr, p, g, true, bg);
        }
        let mut x = list.x + 3;
        let icon = g.folder(st.folders[*fi].role);
        if !icon.is_empty() {
            paint::put(buf, list, x, y, icon, fg(if selected { p.accent } else { p.dim }));
            x += 2;
        }
        if k.kind == PickKind::Labels {
            let on = k.targets.iter().all(|&t| st.messages[t].labels.iter().any(|l| l == label));
            let mark = if on { "✓" } else { " " };
            paint::put_right(buf, list, list.right().saturating_sub(2), y, mark, bold(p.accent));
        }
        let base = if selected { bold(p.strong) } else { fg(p.fg) };
        put_hits(buf, list, x, y, label, list.right().saturating_sub(x + 4), h, base, bold(p.accent));
        hits.push((rr, row));
    }
    (r, Some(cursor))
}

fn files(
    buf: &mut Buffer,
    area: Rect,
    f: &Files,
    p: &Palette,
    g: &Glyphs,
    hits: &mut Vec<(Rect, usize)>,
) -> (Rect, Option<Position>) {
    let r = window(area, 72, 16);
    let bg = surface(p);
    frame(buf, r, p, g, "Attach a file", bg);
    let home = std::env::var("HOME").unwrap_or_default();
    let mut dir = f.dir.to_string_lossy().into_owned();
    if !home.is_empty() && dir.starts_with(&home) {
        dir = format!("~{}", &dir[home.len()..]);
    }
    let cursor = input(buf, r, r.y + 1, &f.input, "Filter this folder…", p, g);
    let path_w = r.width.saturating_sub(6) / 2;
    let shown_dir = fmt::fit_left(&dir, path_w as usize);
    paint::put_right(buf, r, r.right().saturating_sub(3), r.y + 1, &shown_dir, fg(p.dim));
    paint::hline(buf, r, r.x + 1, r.y + 2, r.width - 2, g.rule, fg(p.rule));
    let list = Rect::new(r.x + 1, r.y + 3, r.width - 2, r.height.saturating_sub(5));
    if let Some(e) = &f.error {
        paint::put_fit(buf, list, list.x + 3, list.y, e, list.width.saturating_sub(4), fg(p.flag));
    } else if f.shown.is_empty() {
        paint::put(buf, list, list.x + 3, list.y, "Nothing here.", italic(p.faint));
    }
    let off = scroll_to(f.sel, list.height as usize);
    for (row, (i, h)) in f.shown.iter().enumerate().skip(off).take(list.height as usize) {
        let y = list.y + (row - off) as u16;
        let e = &f.entries[*i];
        let rr = Rect::new(list.x, y, list.width, 1);
        let selected = row == f.sel;
        if selected {
            paint_sel(buf, rr, p, g, true, bg);
        }
        let icon = match (g.set, e.dir) {
            (crate::glyphs::IconSet::Nerd, true) => "\u{f07b}",
            (crate::glyphs::IconSet::Nerd, false) => "\u{f15b}",
            (_, true) => "▸",
            (_, false) => " ",
        };
        let ascii_dir = g.set == crate::glyphs::IconSet::Ascii && e.dir;
        paint::put(
            buf,
            list,
            list.x + 3,
            y,
            if ascii_dir { ">" } else { icon },
            fg(if e.dir { p.accent } else { p.faint }),
        );
        let right = if e.dir {
            list.right().saturating_sub(2)
        } else {
            let size = crate::app::human_size(e.size);
            paint::put_right(buf, list, list.right().saturating_sub(2), y, &size, fg(p.faint))
        };
        let base = if selected {
            bold(p.strong)
        } else if e.dir {
            fg(p.strong)
        } else {
            fg(p.fg)
        };
        let name = if e.dir { format!("{}/", e.name) } else { e.name.clone() };
        put_hits(buf, list, list.x + 5, y, &name, right.saturating_sub(list.x + 7), h, base, bold(p.accent));
        hits.push((rr, row));
    }
    let foot = "Enter attach · → open folder · ← up · Esc cancel";
    paint::put_fit(buf, r, r.x + 3, r.bottom() - 2, foot, r.width.saturating_sub(6), italic(p.faint));
    (r, Some(cursor))
}
