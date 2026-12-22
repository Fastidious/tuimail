//! Drawing. One layout (Lantern's): folders, the timeline list, the reader
//! and a status line, with windows (compose, palette, pickers) over them.

mod chrome;
mod compose;
pub mod fmt;
mod headers;
mod list;
mod overlay;
mod paint;
pub(crate) mod reader;
mod rich;
mod sidebar;

use ratatui::{
    Frame,
    buffer::Buffer,
    layout::{Position, Rect},
    style::{Color, Modifier, Style},
};

use crate::app::{App, Divider, Focus, Hits};
use crate::color;
use crate::glyphs::{Glyphs, glyphs};
use crate::theme::Palette;

/// Width of the folders rail on narrow terminals.
pub const RAIL_W: u16 = 5;

pub fn draw(f: &mut Frame, app: &mut App) {
    let area = f.area();
    if let Some(pos) = render(f.buffer_mut(), area, app) {
        f.set_cursor_position(pos);
    }
    crate::screen::tidy(f.buffer_mut());
}

/// Paint one frame; returns where the text cursor should be, if anywhere.
pub fn render(buf: &mut Buffer, area: Rect, app: &mut App) -> Option<Position> {
    let theme = app.theme();
    let p = &theme.p;
    let g = glyphs(app.icons, true);
    paint::fill(buf, area, p.bg);
    app.hits = Hits::default();

    if area.width < 40 || area.height < 10 {
        paint::put(buf, area, area.x + 1, area.y, "tuimail needs a larger window", fg(p.dim));
        color::adapt(buf, app.depth);
        return None;
    }

    let body = Rect::new(area.x, area.y, area.width, area.height - 1);
    let status = Rect::new(area.x, area.bottom() - 1, area.width, 1);
    let side_w = if !app.sidebar_visible || area.width < 64 {
        0
    } else if area.width < 100 || app.big_reader {
        RAIL_W
    } else {
        app.sidebar_w.clamp(18, 44).min(area.width / 3)
    };
    app.rail = side_w == RAIL_W;
    let side = Rect::new(body.x, body.y, side_w, body.height);
    let rx = body.x + side_w;
    let rw = body.width - side_w;
    let (min_l, max_l) = (5u16, body.height.saturating_sub(6));
    let list_h = if max_l <= min_l {
        body.height / 2
    } else {
        ((body.height as u32 * app.list_pct as u32 / 100) as u16).clamp(min_l, max_l)
    };
    // Maximised, the message leaves the list its title and a few rows, to
    // see where you are and go on to the next one.
    let list_h = if app.big_reader {
        let least = if body.height < 16 { 4 } else { 5 };
        (body.height / 5).clamp(least, 9).min(list_h)
    } else {
        list_h
    };
    let list = Rect::new(rx, body.y, rw, list_h);
    let reader = Rect::new(rx, body.y + list_h, rw, body.height - list_h);
    app.hits.sidebar_area = side;
    app.hits.list_area = list;
    app.hits.reader_area = reader;
    app.hits.body_top = body.y;
    app.hits.side_handle = (side_w > RAIL_W).then(|| side.right() - 1);
    app.hits.list_handle = Some(reader.y);

    if side_w > 0 {
        let (hits, off) =
            if app.rail { (sidebar::rail(buf, side, app, p, &g), 0) } else { sidebar::render(buf, side, app, p, &g) };
        app.hits.sidebar = hits;
        app.sidebar_offset = off;
    }
    let out = list::render(buf, list, app, p, &g);
    app.hits.list = out.hits;
    app.list_offset = out.offset;
    app.list_page = out.page;

    // What's selected in the message goes when you leave it.
    if app.focus != Focus::Reader {
        app.read.sel = None;
    }
    let out = reader::render(buf, reader, app, theme, &g);
    app.hits.reader = out.hits;
    app.reader_max = out.max;
    app.reader_page = out.step;
    app.reader_scroll = (out.page.top as u16).min(out.max);
    app.read.lay(app.sel, out.page);

    match app.drag {
        Some(Divider::Sidebar) => paint::vline(buf, side, side.right() - 1, side.y, side.height, g.vrule, fg(p.accent)),
        Some(Divider::List) => paint::hline(buf, reader, reader.x, reader.y, reader.width, g.rule, fg(p.accent)),
        None => {}
    }

    chrome::status(buf, status, app, theme, &g);

    let mut cursor = out.cursor;
    if app.compose.is_some() {
        scrim(buf, body, p);
        cursor = compose::render(buf, body, app, p, &g);
    }
    if app.overlay.is_some() {
        if app.compose.is_none() {
            scrim(buf, body, p);
        }
        cursor = overlay::render(buf, body, app, p, &g);
    }
    color::adapt(buf, app.depth);
    cursor
}

/// Push everything already drawn into the background behind a window.
fn scrim(buf: &mut Buffer, r: Rect, p: &Palette) {
    let r = r.intersection(buf.area);
    let shade = paint::lerp(p.bg, Color::Rgb(0, 0, 0), if is_light(p) { 0.06 } else { 0.35 });
    for y in r.top()..r.bottom() {
        for x in r.left()..r.right() {
            if let Some(c) = buf.cell_mut((x, y)) {
                c.fg = paint::lerp(c.fg, shade, 0.62);
                c.bg = paint::lerp(c.bg, shade, 0.55);
                c.modifier.remove(Modifier::BOLD);
            }
        }
    }
}

// ── shared style helpers ─────────────────────────────────────────────────

pub(crate) fn fg(c: Color) -> Style {
    Style::new().fg(c)
}

pub(crate) fn bold(c: Color) -> Style {
    fg(c).add_modifier(Modifier::BOLD)
}

pub(crate) fn italic(c: Color) -> Style {
    fg(c).add_modifier(Modifier::ITALIC)
}

/// A palette with no hue at all.
pub(crate) fn is_mono(p: &Palette) -> bool {
    matches!(p.accent, Color::Rgb(r, g, b) if r == g && g == b)
}

pub(crate) fn is_light(p: &Palette) -> bool {
    matches!(p.bg, Color::Rgb(r, g, b) if (r as u32 * 3 + g as u32 * 6 + b as u32) / 10 > 128)
}

/// A hue at a saturation, from a lightness, stepped darker or lighter until
/// it stands `min` apart from `against`: yellows are brighter than blues at
/// the same lightness, and both must read.
fn readable(hue: f32, sat: f32, mut light: f32, step: f32, against: Color, min: f64) -> Color {
    for _ in 0..80 {
        let c = paint::hsl(hue, sat, light);
        if crate::color::contrast(c, against).is_none_or(|r| r >= min) {
            return c;
        }
        light = (light + step).clamp(0.0, 1.0);
    }
    paint::hsl(hue, sat, light)
}

/// The colour that identifies an account (dots, small labels).
pub(crate) fn account_color(p: &Palette, hue: f32) -> Color {
    if is_mono(p) {
        p.dim
    } else if is_light(p) {
        readable(hue, 0.28, 0.48, -0.01, p.sidebar, 3.0)
    } else {
        readable(hue, 0.55, 0.66, 0.01, p.sidebar, 3.0)
    }
}

/// Background of a sender's initials pill, its initials readable on it.
pub(crate) fn avatar_color(p: &Palette, hue: f32) -> Color {
    if is_mono(p) {
        p.dim
    } else if is_light(p) {
        readable(hue, 0.30, 0.55, -0.01, p.on_avatar, 4.5)
    } else {
        readable(hue, 0.32, 0.64, 0.01, p.on_avatar, 4.5)
    }
}

/// A sender's initials pill; your own messages get a quiet one.
pub(crate) fn pill_style(p: &Palette, mine: bool, key: &str) -> Style {
    if mine { Style::new().bg(p.sel_idle).fg(p.dim) } else { bold(p.on_avatar).bg(avatar_color(p, fmt::hue_of(key))) }
}

/// A slightly lifted surface for windows.
pub(crate) fn surface(p: &Palette) -> Color {
    paint::lerp(p.reader, p.strong, if is_light(p) { 0.0 } else { 0.025 })
}

/// Paint a selected row: a glow from the left edge when focused, a quiet
/// band when not.
pub(crate) fn paint_sel(buf: &mut Buffer, r: Rect, p: &Palette, g: &Glyphs, focused: bool, base: Color) {
    if focused {
        paint::fill(buf, r, base);
        paint::glow(buf, r, p.sel_bg, base);
        paint::vline(buf, r, r.x, r.y, r.height, g.bar, fg(p.accent));
    } else {
        paint::fill(buf, r, p.sel_idle);
    }
}

/// A rounded frame with a title set into the top edge, and a soft shadow.
pub(crate) fn frame(buf: &mut Buffer, r: Rect, p: &Palette, g: &Glyphs, title: &str, bg: Color) {
    paint::fill(buf, r, bg);
    let shadow = paint::lerp(p.bg, Color::Rgb(0, 0, 0), if is_light(p) { 0.18 } else { 0.5 });
    let below = Rect::new(r.x, r.bottom(), r.width + 1, 1);
    let right = Rect::new(r.right(), r.y + 1, 1, r.height);
    for s in [below, right] {
        let s = s.intersection(buf.area);
        for y in s.top()..s.bottom() {
            for x in s.left()..s.right() {
                if let Some(c) = buf.cell_mut((x, y)) {
                    c.bg = shadow;
                    c.fg = paint::lerp(c.fg, shadow, 0.6);
                }
            }
        }
    }
    let border = fg(if is_mono(p) { p.dim } else { paint::lerp(p.rule, p.dim, 0.35) });
    let [tl, tr, bl, br] = g.corners;
    paint::put(buf, r, r.x, r.y, tl, border);
    paint::put(buf, r, r.right() - 1, r.y, tr, border);
    paint::put(buf, r, r.x, r.bottom() - 1, bl, border);
    paint::put(buf, r, r.right() - 1, r.bottom() - 1, br, border);
    paint::hline(buf, r, r.x + 1, r.y, r.width.saturating_sub(2), g.rule, border);
    paint::hline(buf, r, r.x + 1, r.bottom() - 1, r.width.saturating_sub(2), g.rule, border);
    paint::vline(buf, r, r.x, r.y + 1, r.height.saturating_sub(2), g.vrule, border);
    paint::vline(buf, r, r.right() - 1, r.y + 1, r.height.saturating_sub(2), g.vrule, border);
    if !title.is_empty() {
        paint::put(buf, r, r.x + 2, r.y, &format!(" {title} "), bold(p.strong));
    }
}

/// Draw text cut to `max` columns, lighting up the characters at `hits`
/// (fuzzy matches).
#[allow(clippy::too_many_arguments)]
pub(crate) fn put_hits(
    buf: &mut Buffer,
    clip: Rect,
    x: u16,
    y: u16,
    text: &str,
    max: u16,
    hits: &[usize],
    base: Style,
    hit: Style,
) -> u16 {
    let fitted = fmt::fit(text, max as usize);
    let mut cx = x;
    let mut tmp = [0u8; 4];
    for (i, ch) in fitted.chars().enumerate() {
        let style = if hits.contains(&i) { hit } else { base };
        cx = paint::put(buf, clip, cx, y, ch.encode_utf8(&mut tmp), style);
    }
    cx
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::app::{Options, Settings};
    use crate::color::Depth;
    use crate::glyphs::IconSet;
    use crate::keys::{Action, Keymap};
    use crate::theme::THEMES;
    use ratatui::{Terminal, backend::TestBackend};

    fn app(theme: usize, icons: IconSet, depth: Depth, threaded: bool) -> App {
        let settings = Settings::default();
        App::new(Options { theme, icons, depth: Some(depth), threaded }, Keymap::defaults(), settings)
    }

    pub(crate) fn render_text(app: &mut App, w: u16, h: u16) -> String {
        let mut t = Terminal::new(TestBackend::new(w, h)).expect("in-memory terminal");
        t.draw(|f| draw(f, app)).expect("in-memory draw");
        let buf = t.backend().buffer().clone();
        (0..h)
            .map(|y| (0..w).map(|x| buf[(x, y)].symbol().to_string()).collect::<String>())
            .collect::<Vec<_>>()
            .join("\n")
    }

    #[test]
    fn long_quotes_fold_until_asked() {
        let mut a = app(0, IconSet::Unicode, Depth::True, false);
        let id = a.sel.unwrap();
        let quoted: Vec<String> = (1..=12).map(|i| format!("> quoted line {i}")).collect();
        a.store.messages[id].body =
            format!("Yes, Thursday.\n\nOn Wed, Ada wrote:\n{}\n>\n> last of it\n\nSee you", quoted.join("\n"));
        a.store.messages[id].html = false;
        a.store.messages[id].html_body = None;
        let text = render_text(&mut a, 130, 50);
        assert!(text.contains("quoted line 1") && text.contains("quoted line 2"));
        assert!(!text.contains("quoted line 3"), "folded");
        assert!(text.contains("▸ 12 more quoted lines · Enter shows them"), "{text}");
        assert!(text.contains("See you"), "what follows the quote stays");
        // Enter in the message shows them.
        a.focus = Focus::Reader;
        a.on_key(ratatui::crossterm::event::KeyEvent::new(
            ratatui::crossterm::event::KeyCode::Enter,
            ratatui::crossterm::event::KeyModifiers::empty(),
        ));
        let text = render_text(&mut a, 130, 50);
        assert!(text.contains("quoted line 12") && text.contains("last of it"));
        assert!(!text.contains("more quoted lines"));
        // Short quotes never fold.
        let mut a = app(0, IconSet::Unicode, Depth::True, false);
        let id = a.sel.unwrap();
        a.store.messages[id].body = "> one\n> two\n> three\n\nfine".into();
        a.store.messages[id].html_body = None;
        let text = render_text(&mut a, 130, 50);
        assert!(text.contains("three") && !text.contains("more quoted"));
    }

    #[test]
    fn mail_goes_as_plain_text_or_with_html_as_chosen() {
        use crate::app::Cmd;
        use crate::compose::has_html;
        use crate::data::Role;
        use crate::keys::Action;
        let mut a = app(0, IconSet::Unicode, Depth::True, false);
        let find = |a: &App, subject: &str| a.store.messages.iter().position(|m| m.subject == subject).unwrap();
        let plain = find(&a, "Saturday at the allotment?");
        let rich = find(&a, "No. 48 — On keeping a commonplace book");
        assert!(!has_html(&a.store.messages[plain]) && has_html(&a.store.messages[rich]));
        let html_of = |a: &App, folder: Role| {
            let c = a.compose.as_deref().unwrap();
            c.to_message(&a.store, a.store.messages.len(), folder).html_body.is_some()
        };

        // New mail: with HTML, until Ctrl+T says plain text only.
        a.execute(Cmd::Run(Action::New));
        assert!(a.compose.as_ref().unwrap().html && html_of(&a, Role::Sent));
        a.execute(Cmd::Run(Action::PlainText));
        assert!(!a.compose.as_ref().unwrap().html);
        assert!(!html_of(&a, Role::Sent) && !html_of(&a, Role::Drafts) && !html_of(&a, Role::Outbox));
        // Nothing to preview when it goes as it is.
        a.execute(Cmd::Run(Action::Preview));
        assert!(!a.compose.as_ref().unwrap().preview);
        a.compose = None;

        // Replies answer in kind.
        a.sel = Some(plain);
        a.execute(Cmd::Run(Action::Reply));
        assert!(!a.compose.as_ref().unwrap().html, "plain text to plain text");
        a.compose = None;
        a.sel = Some(rich);
        a.execute(Cmd::Run(Action::Reply));
        assert!(a.compose.as_ref().unwrap().html, "HTML mail gets both");
        a.compose = None;

        // A draft reopens as it was saved.
        let mut c = crate::compose::Compose::new(0, "");
        c.to.set("ada@lindqvist.example");
        c.html = false;
        let id = a.store.messages.len();
        let draft = c.to_message(&a.store, id, Role::Drafts);
        a.store.messages.push(draft);
        assert!(!crate::compose::Compose::from_draft(&a.store, id).html);
        c.html = true;
        a.store.messages[id] = c.to_message(&a.store, id, Role::Drafts);
        assert!(crate::compose::Compose::from_draft(&a.store, id).html);

        // Plain text only by default: then even HTML mail is answered in plain text.
        a.execute(Cmd::Run(Action::HtmlDefault));
        assert!(!a.settings.send_html && a.unsaved.contains("send_html"));
        a.execute(Cmd::Run(Action::New));
        assert!(!a.compose.as_ref().unwrap().html);
        a.compose = None;
        a.sel = Some(rich);
        a.execute(Cmd::Run(Action::Reply));
        assert!(!a.compose.as_ref().unwrap().html);

        // What goes out: one text part, or text and HTML side by side.
        let (from, to) =
            (crate::data::Addr::new("Me", "me@example.org"), [crate::data::Addr::new("Bo", "bo@example.net")]);
        let raw = |html: Option<&str>| {
            String::from_utf8(crate::mime::build(&crate::mime::Outgoing {
                from: &from,
                to: &to,
                cc: &[],
                bcc: &[],
                subject: "Plans",
                body: "**Thursday**",
                html,
                message_id: "<p@example.org>",
                in_reply_to: "",
                references: &[],
                date: chrono::Local::now(),
                attachments: Vec::new(),
            }))
            .unwrap()
        };
        let only = raw(None);
        assert!(only.contains("text/plain") && !only.contains("text/html") && !only.contains("multipart"));
        let both = raw(Some("<p><strong>Thursday</strong></p>"));
        assert!(both.contains("multipart/alternative") && both.contains("text/html"));
    }

    #[test]
    fn the_palette_says_whats_in_effect() {
        use crate::app::{Cmd, View};
        use crate::keys::Action;
        let mut a = app(0, IconSet::Unicode, Depth::True, false);
        // The palette's row for an action, as drawn at a width.
        let row = |a: &mut App, w: u16, act: Action| {
            a.execute(Cmd::Run(Action::Palette));
            for c in act.label().chars().filter(|c| c.is_alphabetic() || *c == ' ') {
                a.on_key(ratatui::crossterm::event::KeyEvent::from(ratatui::crossterm::event::KeyCode::Char(c)));
            }
            let screen = render_text(a, w, 40);
            a.overlay = None;
            let start: String = act.label().chars().take(8).collect();
            // Not the status line, nor the offer to search mail for it.
            let of_palette = |l: &&str| l.contains(['│', '|']) && l.contains(&start) && !l.contains("Search all");
            screen.lines().rfind(of_palette).unwrap_or_default().to_string()
        };
        // Each switch says one thing, then the other once it's run.
        for (act, before, after) in [
            (Action::HtmlDefault, "with HTML", "text only"),
            (Action::CheckSpelling, "on", "off"),
            (Action::ToggleHtml, "text", "HTML"),
            (Action::FullHeader, "short", "full"),
            (Action::Maximise, "usual size", "maximised"),
            (Action::ToggleThreads, "flat", "threaded"),
            (Action::ToggleSidebar, "shown", "hidden"),
            (Action::NextTheme, "Lantern", "Paper"),
            (Action::NextIcons, "unicode", "ascii"),
            (Action::NextDepth, "truecolor", "256 colours"),
        ] {
            assert_eq!(a.in_effect(act), Some(before), "{act:?}");
            a.execute(Cmd::Run(act));
            assert_eq!(a.in_effect(act), Some(after), "{act:?}");
            for w in [64, 80, 140] {
                let line = row(&mut a, w, act);
                // Past the label, which may name both.
                let rest = line.split_once(act.label()).map_or(line.as_str(), |(_, rest)| rest);
                let said = rest.find(after).unwrap_or_else(|| panic!("{act:?} at {w}: {line}"));
                let key = a.keymap.hint(act);
                assert!(key.is_empty() || rest.rfind(&key).is_some_and(|k| k > said), "{act:?} at {w}: {line}");
            }
        }
        // The message at hand, and the ones picked.
        a.view = View::Flat;
        let ids = a.msg_ids();
        let (one, two) = (ids[0], ids[1]);
        a.sel = Some(one);
        for (id, on) in [(one, true), (two, false)] {
            a.store.messages[id].flagged = on;
            a.store.messages[id].unread = on;
        }
        assert_eq!((a.in_effect(Action::Star), a.in_effect(Action::ToggleRead)), (Some("starred"), Some("unread")));
        a.marked.extend([one, two]);
        let some = (Some("some starred"), Some("some unread"));
        assert_eq!((a.in_effect(Action::Star), a.in_effect(Action::ToggleRead)), some);
        a.marked.clear();
        a.sel = Some(two);
        assert_eq!((a.in_effect(Action::Star), a.in_effect(Action::ToggleRead)), (Some("not starred"), Some("read")));
        // The draft's own switches are there only while writing.
        assert_eq!(a.in_effect(Action::PlainText), None);
        a.execute(Cmd::Run(Action::New));
        assert_eq!(a.in_effect(Action::PlainText), Some("text only"));
        a.execute(Cmd::Run(Action::PlainText));
        assert_eq!(a.in_effect(Action::PlainText), Some("with HTML"));
        assert_eq!((a.in_effect(Action::Encrypt), a.in_effect(Action::SignOnly)), (Some("off"), Some("off")));
        a.compose.as_mut().unwrap().encrypt = true;
        assert_eq!((a.in_effect(Action::Encrypt), a.in_effect(Action::SignOnly)), (Some("on"), Some("on")));
        // What only does something has nothing to say.
        assert_eq!((a.in_effect(Action::Archive), a.in_effect(Action::New)), (None, None));
    }

    #[test]
    fn text_or_html_is_one_choice_for_all_mail() {
        use crate::app::Cmd;
        use crate::config::Setting;
        use crate::keys::Action;
        let mut a = app(0, IconSet::Unicode, Depth::True, false);
        let ids = a.msg_ids();
        let (one, two, only_html, only_text) = (ids[0], ids[1], ids[2], ids[3]);
        for (id, html, body) in
            [(one, false, true), (two, false, true), (only_html, true, true), (only_text, false, false)]
        {
            let m = &mut a.store.messages[id];
            (m.html, m.html_body) = (html, body.then(|| "<p>Hello</p>".into()));
        }
        let shows = |a: &App| [one, two, only_html, only_text].map(|id| a.shows_html(&a.store.messages[id]));
        let said = |a: &App| a.toast.as_ref().unwrap().0.clone();
        assert_eq!(shows(&a), [false, false, true, false]);
        // Switched on one message, every other that has both goes with it.
        // Under the header: which one this is, and how to get the other.
        a.sel = Some(one);
        assert!(render_text(&mut a, 120, 40).contains("TEXT · Ctrl+V for HTML"));
        a.execute(Cmd::Run(Action::ToggleHtml));
        assert_eq!(shows(&a), [true, true, true, false]);
        assert!(render_text(&mut a, 120, 40).contains("HTML · Ctrl+V for TEXT"));
        assert_eq!(said(&a), "Showing HTML, in all mail that has it");
        assert!(matches!(a.choices(&a.unsaved)[..], [("prefer_html", Setting::Flag(true))]));
        // It's written by the very next tick, not some time later.
        a.tick();
        assert!(a.unsaved.is_empty() && !a.save_due);
        // Mail with only one of them shows that, and says why nothing moved.
        a.sel = Some(only_html);
        a.execute(Cmd::Run(Action::ToggleHtml));
        assert_eq!(shows(&a), [false, false, true, false]);
        assert!(said(&a).ends_with("this message is only HTML"));
        a.sel = Some(only_text);
        a.execute(Cmd::Run(Action::ToggleHtml));
        assert_eq!(shows(&a), [true, true, true, false]);
        assert!(said(&a).ends_with("this message is only text"));
    }

    #[test]
    fn what_you_pick_is_kept_for_next_time() {
        use crate::app::{Cmd, Divider};
        use crate::config::Setting;
        use crate::keys::Action;
        let mut a = app(0, IconSet::Unicode, Depth::True, false);
        assert!(a.unsaved.is_empty(), "nothing chosen yet, nothing to write");
        for act in
            [Action::NextTheme, Action::NextIcons, Action::ToggleThreads, Action::FullHeader, Action::ToggleSidebar]
        {
            a.execute(Cmd::Run(act));
        }
        a.drag = Some(Divider::List);
        a.list_pct = 60;
        a.on_mouse(ratatui::crossterm::event::MouseEvent {
            kind: ratatui::crossterm::event::MouseEventKind::Up(ratatui::crossterm::event::MouseButton::Left),
            column: 50,
            row: 10,
            modifiers: ratatui::crossterm::event::KeyModifiers::empty(),
        });
        let keys: Vec<&str> = a.unsaved.iter().copied().collect();
        assert_eq!(keys, ["folders", "full_header", "icons", "list_height", "theme", "threaded"]);
        let text = |v: &Setting| match v {
            Setting::Text(t) => t.clone(),
            Setting::Flag(b) => b.to_string(),
            Setting::Number(n) => n.to_string(),
        };
        let got: Vec<(String, String)> = a.choices(&a.unsaved).iter().map(|(k, v)| (k.to_string(), text(v))).collect();
        let want = [
            ("folders", "false"),
            ("full_header", "true"),
            ("icons", "ascii"),
            ("list_height", "60"),
            ("theme", "paper"),
            ("threaded", "true"),
        ];
        assert_eq!(got, want.map(|(k, v)| (k.to_string(), v.to_string())));
        // Each name reads back as the same choice.
        assert_eq!(crate::theme::index_of(&crate::theme::THEMES[5].config_name()), Some(5));
        // Tests never write the real file; the list is spent all the same.
        assert_eq!(a.save_choices(), Ok(()));
        assert!(a.unsaved.is_empty() && !a.save_due);
    }

    #[test]
    fn the_header_keeps_its_height_from_message_to_message() {
        let mut a = app(0, IconSet::Unicode, Depth::True, false);
        // Where the line under the header is, for each message.
        let rule_row =
            |a: &mut App, w: u16, h: u16| render_text(a, w, h).lines().position(|l| l.contains(&"─".repeat(30)));
        for (w, h) in [(120, 40), (80, 24), (200, 60)] {
            let mut rows = std::collections::BTreeMap::new();
            for id in 0..a.store.messages.len() {
                if a.store.messages[id].deleted {
                    continue;
                }
                a.sel = Some(id);
                a.reader_scroll = 0;
                rows.entry(rule_row(&mut a, w, h)).or_insert_with(Vec::new).push(id);
            }
            assert_eq!(rows.len(), 1, "at {w}×{h} the header moves: {rows:?}");
        }
        // The full header is there when asked for, and says how to go back.
        let id = a.store.messages.iter().position(|m| m.subject.starts_with("Your booking")).unwrap();
        a.sel = Some(id);
        let short = render_text(&mut a, 120, 40);
        assert!(short.contains("+1 more") || short.contains("load them"), "{short}");
        a.execute(crate::app::Cmd::Run(crate::keys::Action::FullHeader));
        let full = render_text(&mut a, 120, 40);
        assert!(full.contains("for the short header") && full.contains("load them"), "{full}");
    }

    #[test]
    fn a_message_wraps_to_the_pane() {
        let mut a = app(0, IconSet::Unicode, Depth::True, false);
        let id = a.msg_ids()[0];
        let para = "flowing ".repeat(60);
        let m = &mut a.store.messages[id];
        m.body = para.trim_end().to_string();
        m.html_body = Some(format!("<p>{para}</p>"));
        a.sel = Some(id);
        for html in [false, true] {
            a.settings.prefer_html = html;
            let shown = a.shows_html(&a.store.messages[id]);
            assert_eq!(shown, html);
            for w in [80u16, 120, 220] {
                let screen = render_text(&mut a, w, 60);
                let room = a.hits.reader_area.width as usize - 6;
                let full = screen.lines().map(|l| l.matches("flowing").count()).max().unwrap_or(0);
                // As many words as fit, the last without its space.
                assert_eq!(full, (room + 1) / 8, "html {html}, {w} wide, room {room}:\n{screen}");
            }
        }
    }

    #[test]
    fn the_message_and_the_compose_window_maximise() {
        use crate::config::Setting;
        let key = |a: &mut App, code| a.on_key(ratatui::crossterm::event::KeyEvent::from(code));
        let f6 = ratatui::crossterm::event::KeyCode::F(6);
        let sizes = [(40, 10), (63, 20), (80, 24), (99, 30), (120, 40), (132, 43), (220, 70)];
        for (w, h) in sizes {
            let mut a = app(0, IconSet::Unicode, Depth::True, false);
            a.sel = a.msg_ids().last().copied();
            render_text(&mut a, w, h);
            let (list, reader) = (a.hits.list_area, a.hits.reader_area);
            key(&mut a, f6);
            let screen = render_text(&mut a, w, h);
            let (big_list, big) = (a.hits.list_area, a.hits.reader_area);
            // Never smaller, bigger wherever there's room, never everything.
            assert!(big.width >= reader.width && big.height >= reader.height, "{w}×{h}");
            assert!(h < 20 || big.height > reader.height, "{w}×{h}: {reader} to {big}");
            assert!(w < 100 || big.width > reader.width, "{w}×{h}: {reader} to {big}");
            assert!(big_list.height >= 4 && big_list.height <= list.height, "{w}×{h}");
            assert!(a.hits.list.iter().any(|&(_, id)| Some(id) == a.sel), "{w}×{h}: the list shows where you are");
            assert!(screen.contains("All Inboxes"), "{screen}");
            assert!(matches!(a.choices(&a.unsaved)[..], [("maximise_reading", Setting::Flag(true))]));
            key(&mut a, f6);
            render_text(&mut a, w, h);
            assert_eq!((a.hits.list_area, a.hits.reader_area), (list, reader));

            // The compose window has its own size.
            a.unsaved.clear();
            a.run(Action::New);
            render_text(&mut a, w, h);
            let usual = a.hits.compose_area;
            key(&mut a, f6);
            let screen = render_text(&mut a, w, h);
            let big = a.hits.compose_area;
            assert!(!a.big_reader && a.big_compose);
            assert_eq!(big.intersection(Rect::new(0, 0, w, h - 1)), big, "{w}×{h}: the status line stays");
            assert_eq!(big.union(usual), big, "{w}×{h}");
            assert!(w < 63 || big.width > usual.width && big.width < w, "{w}×{h}: {usual} to {big}");
            assert!(w < 63 || screen.contains("F6 restore"), "{w}×{h}:\n{screen}");
            assert!(matches!(a.choices(&a.unsaved)[..], [("maximise_writing", Setting::Flag(true))]));
            // The next one opens as this one was left.
            a.compose = None;
            a.run(Action::New);
            render_text(&mut a, w, h);
            assert_eq!(a.hits.compose_area, big);
            key(&mut a, f6);
            render_text(&mut a, w, h);
            assert_eq!(a.hits.compose_area, usual);
        }
    }

    #[test]
    fn dragging_the_list_sets_a_size_again() {
        use ratatui::crossterm::event::{KeyModifiers, MouseButton::Left, MouseEvent, MouseEventKind as Kind};
        let mut a = app(0, IconSet::Unicode, Depth::True, false);
        a.run(Action::Maximise);
        render_text(&mut a, 120, 40);
        a.unsaved.clear();
        let mouse = |a: &mut App, kind, row| {
            a.on_mouse(MouseEvent { kind, column: 60, row, modifiers: KeyModifiers::empty() });
            render_text(a, 120, 40);
        };
        // A click on the edge moves nothing.
        let edge = a.hits.list_handle.unwrap();
        mouse(&mut a, Kind::Down(Left), edge);
        mouse(&mut a, Kind::Up(Left), edge);
        assert!(a.big_reader && a.unsaved.is_empty() && a.list_pct == 45);
        mouse(&mut a, Kind::Down(Left), edge);
        mouse(&mut a, Kind::Drag(Left), 20);
        mouse(&mut a, Kind::Up(Left), 20);
        assert!(!a.big_reader);
        assert!(a.hits.reader_area.y.abs_diff(20) <= 1, "{}", a.hits.reader_area);
        assert_eq!(a.unsaved.iter().copied().collect::<Vec<_>>(), ["list_height", "maximise_reading"]);
    }

    #[test]
    fn every_theme_renders_at_every_size() {
        let sizes = [(40, 10), (63, 20), (80, 24), (99, 30), (132, 43), (220, 70)];
        for theme in 0..THEMES.len() {
            let i = theme % 3;
            let icons = [IconSet::Nerd, IconSet::Unicode, IconSet::Ascii][i];
            let depth = [Depth::True, Depth::Ansi256, Depth::Ansi16][i];
            let mut a = app(theme, icons, depth, theme % 2 == 1);
            (a.big_reader, a.big_compose) = (theme >= 3, theme >= 3);
            let focuses = [Focus::Sidebar, Focus::List, Focus::Reader];
            for &(w, h) in &sizes {
                for folder in (0..a.store.folders.len()).step_by(3) {
                    a.select_folder(folder);
                    a.focus = focuses[folder % 3];
                    render_text(&mut a, w, h);
                }
            }
            for action in
                [Action::Help, Action::Palette, Action::New, Action::Reply, Action::Labels, Action::AllHeaders]
            {
                for &(w, h) in &sizes {
                    a.overlay = None;
                    a.compose = None;
                    a.select_folder(0);
                    a.run(action);
                    render_text(&mut a, w, h);
                }
            }
        }
    }

    #[test]
    fn inbox_shows_messages() {
        let mut a = app(0, IconSet::Unicode, Depth::True, false);
        let screen = render_text(&mut a, 120, 40);
        assert!(screen.contains("All Inboxes"));
        assert!(screen.contains("Ada Lindqvist"));
    }

    #[test]
    fn the_account_is_named_only_where_accounts_mix() {
        use crate::data::Role;
        let mut a = app(0, IconSet::Unicode, Depth::True, false);
        let inbox = a.store.folders.iter().position(|f| f.role == Role::Inbox).unwrap();
        let unified = a.store.folders.iter().position(|f| f.role == Role::AllInboxes).unwrap();
        // The reader's "to" line, in either header.
        let named = |a: &mut App| {
            let id = a.sel.expect("a message is open");
            let name = a.store.accounts[a.store.messages[id].account].name.clone();
            let mark = format!("   ● {name}");
            [false, true].map(|full| {
                a.full_header = full;
                let screen = render_text(a, 140, 40);
                let to = "to Sam Rivera";
                assert!(screen.contains(to), "{screen}");
                screen.lines().any(|l| l.contains(to) && l.contains(&mark))
            })
        };
        a.select_folder(unified);
        let id =
            a.msg_ids().into_iter().find(|&id| a.store.messages[id].account == a.store.folders[inbox].account.unwrap());
        a.sel = id;
        assert_eq!(named(&mut a), [true, true]);
        a.select_folder(inbox);
        a.sel = id;
        assert_eq!(named(&mut a), [false, false]);
        // A search looks in every account, wherever it started.
        a.search = Some("anything".into());
        assert_eq!(named(&mut a), [true, true]);
    }

    #[test]
    fn a_muted_folder_has_a_sign_for_its_count() {
        use crate::app::Cmd;
        use crate::data::Role;
        for icons in [IconSet::Nerd, IconSet::Unicode, IconSet::Ascii] {
            let mut a = app(0, icons, Depth::True, false);
            let sign = glyphs(icons, true).mute;
            assert_eq!(fmt::width(sign), 1, "{icons:?}");
            let inbox = a.store.folder_of(0, Role::Inbox).unwrap();
            let sent = a.store.folder_of(0, Role::Sent).unwrap();
            // A folder's row and the style of its name, seen from another.
            let row = |a: &mut App, w: u16, folder: usize| {
                a.select_folder(0);
                let mut t = Terminal::new(TestBackend::new(w, 45)).expect("in-memory terminal");
                t.draw(|f| draw(f, a)).expect("in-memory draw");
                let buf = t.backend().buffer();
                let r = a.hits.sidebar.iter().find(|(_, i)| *i == folder).expect("it's in the folders").0;
                let text: String = (r.x..r.right()).map(|x| buf[(x, r.y)].symbol()).collect();
                let name = (r.x..r.right()).find(|&x| buf[(x, r.y)].symbol().starts_with(['I', 'S']));
                (text, name.map(|x| (buf[(x, r.y)].fg, buf[(x, r.y)].modifier)))
            };
            let told = |a: &App, i: usize| a.store.unread_told(&a.store.folders[i]);
            let counts = |s: &str| s.contains(|c: char| c.is_ascii_digit() || c == '+');
            let (n, all) = (told(&a, inbox), told(&a, 0));
            assert!(n > 0 && all > n);
            let before = [row(&mut a, 120, inbox), row(&mut a, 90, inbox)];
            assert!(before.iter().all(|(s, _)| counts(s) && !s.contains(sign)), "{before:?}");
            let plain = row(&mut a, 120, sent).1;
            assert_ne!(before[0].1, plain, "unread mail stands out");

            a.select_folder(inbox);
            assert_eq!(a.in_effect(Action::ToggleMute), Some("not muted"));
            a.execute(Cmd::Run(Action::ToggleMute));
            assert_eq!(a.in_effect(Action::ToggleMute), Some("muted"));
            assert!(a.unsaved.contains("muted"));
            let muted = [row(&mut a, 120, inbox), row(&mut a, 90, inbox)];
            assert!(a.rail && muted.iter().all(|(s, _)| !counts(s) && s.contains(sign)), "{muted:?}");
            assert_eq!(muted[0].1, plain);
            assert_eq!((told(&a, inbox), told(&a, 0)), (0, all - n), "nor in All Inboxes");
            assert_eq!(a.store.unread_in(&a.store.folders[inbox]), n, "it's still unread");

            a.select_folder(inbox);
            a.execute(Cmd::Run(Action::ToggleMute));
            assert_eq!([row(&mut a, 120, inbox), row(&mut a, 90, inbox)], before);
            // The unified views aren't anybody's folder.
            a.select_folder(0);
            assert!(!a.offered(Action::ToggleMute) && a.in_effect(Action::ToggleMute).is_none());
        }
    }

    #[test]
    fn a_muted_label_quiets_what_skips_the_inbox() {
        use crate::data::Role;
        let mut a = app(0, IconSet::Unicode, Depth::True, false);
        let find = |a: &App, role: Role| a.store.folders.iter().position(|f| f.role == role).unwrap();
        let (label, unread) = (find(&a, Role::Label), find(&a, Role::Unread));
        let f = a.store.folders[label].clone();
        a.store.messages.iter_mut().for_each(|m| m.unread = false);
        let m = a.store.messages.iter_mut().find(|m| Some(m.account) == f.account).unwrap();
        (m.unread, m.deleted, m.labels) = (true, false, vec![f.path.clone()]);
        let id = m.id;
        a.select_folder(label);
        a.run(Action::ToggleMute);
        for (folder, told) in [(Role::Inbox, 1), (Role::Archive, 0)] {
            a.store.messages[id].folder = folder;
            assert_eq!(a.store.unread_in(&a.store.folders[unread]), 1);
            assert_eq!(a.store.unread_told(&a.store.folders[unread]), told, "{folder:?}");
            assert_eq!(a.store.unread_told(&f), 0);
        }
    }

    #[test]
    fn narrow_terminals_get_a_rail() {
        let mut a = app(0, IconSet::Unicode, Depth::True, false);
        let screen = render_text(&mut a, 90, 30);
        assert!(a.rail);
        assert!(!screen.contains("Unified"));
        render_text(&mut a, 60, 30);
        assert!(a.hits.sidebar.is_empty());
    }

    #[test]
    fn compose_window_shows_fields() {
        let mut a = app(0, IconSet::Unicode, Depth::True, false);
        a.run(Action::New);
        let screen = render_text(&mut a, 120, 40);
        assert!(screen.contains("New message"));
        assert!(screen.contains("Subject"));
        assert!(!a.hits.compose_fields.is_empty());
    }

    #[test]
    fn headers_in_the_list_have_space_above_them() {
        use crate::app::Row;
        use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
        for (threaded, h) in [14, 24, 44].into_iter().flat_map(|h| [(false, h), (true, h)]) {
            let mut a = app(0, IconSet::Unicode, Depth::True, threaded);
            // Above all but the first, and nowhere else.
            let heads: Vec<usize> = (0..a.rows.len()).filter(|&i| matches!(a.rows[i], Row::Header(_))).collect();
            assert!(heads.len() > 2 && heads[0] == 0);
            let want: Vec<usize> = heads.iter().skip(1).map(|&h| h - 1).collect();
            let gaps: Vec<usize> = (0..a.rows.len()).filter(|&i| matches!(a.rows[i], Row::Gap)).collect();
            assert_eq!(gaps, want);

            // A page at a time, down and up, no message is passed over
            // unseen; and a line at a time, a header comes into view with
            // its first message.
            a.focus = Focus::List;
            let ids = a.msg_ids();
            let key = |a: &mut App, code| a.on_key(KeyEvent::new(code, KeyModifiers::empty()));
            let seen = |a: &App| a.hits.list.iter().map(|h| h.1).collect::<Vec<_>>();
            for (from, page, to) in
                [(KeyCode::Home, KeyCode::PageDown, ids.last()), (KeyCode::End, KeyCode::PageUp, ids.first())]
            {
                key(&mut a, from);
                render_text(&mut a, 120, h);
                let (mut all, mut pages) = (seen(&a), 0);
                while a.sel != to.copied() {
                    key(&mut a, page);
                    render_text(&mut a, 120, h);
                    assert!(seen(&a).contains(&a.sel.unwrap()));
                    all.extend(seen(&a));
                    pages += 1;
                }
                assert!(ids.iter().all(|id| all.contains(id)), "{page:?}");
                assert!(h < 44 || pages <= ids.len() / 4, "{pages} pages of {}", ids.len());
            }
            key(&mut a, KeyCode::End);
            render_text(&mut a, 120, h);
            let under = |a: &App, i: usize| matches!(&a.rows[i + 1], Row::Msg(m) if Some(m.id) == a.sel);
            for _ in 0..ids.len() {
                key(&mut a, KeyCode::Up);
                render_text(&mut a, 120, h);
                if let Some(&i) = heads.iter().find(|&&i| under(&a, i)) {
                    // The smallest windows have no room for both rows.
                    assert!(a.list_offset <= i || a.list_page < 2, "its header is in view");
                }
            }
            assert!(a.list_offset == 0 || a.list_page < 2);
        }
    }

    #[test]
    fn rewrapping_is_offered_in_a_quote_and_marks_every_row() {
        for w in [80, 120] {
            let mut a = app(0, IconSet::Unicode, Depth::True, false);
            a.run(Action::New);
            let c = a.compose.as_deref_mut().unwrap();
            c.field = crate::compose::Field::Body;
            c.body = crate::editor::TextArea::new(&format!("> {}\n\nmine", "word ".repeat(60).trim_end()));
            assert_eq!(render_text(&mut a, w, 40).contains("Ctrl+J re-wrap"), w == 120, "where there is room: {w}");
            let key = ratatui::crossterm::event::KeyEvent::new(
                ratatui::crossterm::event::KeyCode::Char('j'),
                ratatui::crossterm::event::KeyModifiers::CONTROL,
            );
            a.on_key(key);
            let screen = render_text(&mut a, w, 40);
            assert!(!screen.contains("Ctrl+J re-wrap"), "past the quote: {screen}");
            let rows: Vec<&str> = screen.lines().filter(|l| l.contains("word word")).collect();
            assert!(rows.len() > 3 && rows.iter().all(|l| l.contains("> word")), "{w}: {screen}");
        }
    }

    #[test]
    fn the_header_names_you_without_your_address() {
        use crate::data::{Addr, Alias, Role};
        let mut a = app(0, IconSet::Unicode, Depth::True, false);
        let id = a.msg_ids().into_iter().find(|&i| !a.store.messages[i].is_mine()).unwrap();
        a.sel = Some(id);
        let account = a.store.messages[id].account;
        let alias = |name: &str, addr: &str| Alias { addr: Addr::new(name, addr), signature: None };
        a.store.accounts[account].aliases = vec![alias("", "shop@alias.example"), alias("Sammy", "sam@alias.example")];
        let to = |a: &mut App, to: &[(&str, &str)]| {
            a.store.messages[id].to = to.iter().map(|(n, x)| Addr::new(n, x)).collect();
            [false, true].map(|full| {
                a.full_header = full;
                render_text(a, 140, 40)
            })
        };
        // An alias goes by its own name, or else by the account's, and not
        // by what the sender calls you.
        for (sent, want) in
            [(("SAM R", "Shop@alias.example"), "to Sam Rivera"), (("", "sam@alias.example"), "to Sammy")]
        {
            for text in to(&mut a, &[sent]) {
                assert!(text.contains(want) && !text.contains(sent.1), "{want}: {text}");
            }
        }
        // Among many, the short header counts the rest, and the full one has
        // everybody.
        let many: Vec<(String, String)> =
            (0..9).map(|i| (format!("Somebody Number{i}"), format!("s{i}@x.example"))).collect();
        let mut list: Vec<(&str, &str)> = many.iter().map(|(n, x)| (n.as_str(), x.as_str())).collect();
        list.push(("", "shop@alias.example"));
        let [short, full] = to(&mut a, &list);
        assert!(short.contains("to Somebody Number0, Somebody Number1"), "{short}");
        assert!(short.contains(" others"), "{short}");
        assert!(full.contains("to Somebody Number0, Somebody Number1,"), "{full}");
        assert!(full.contains("Somebody Number8, Sam Rivera"), "{full}");
        // With no name anywhere, the address is enough, once.
        a.store.accounts[account].from_name.clear();
        for text in to(&mut a, &[("", "shop@alias.example")]) {
            assert!(text.contains("to shop@alias.example") && text.matches("shop@alias").count() == 1, "{text}");
        }
        // In the list, sent mail names you as well.
        a.store.accounts[account].from_name = "Sam Rivera".into();
        let sent = a.store.folders.iter().position(|f| f.role == Role::Sent && f.account == Some(account)).unwrap();
        let mine = a.store.messages.iter().position(|m| m.folder == Role::Sent && m.account == account).unwrap();
        let address = a.store.accounts[account].address.clone();
        a.store.messages[mine].to = vec![Addr::new("", &address)];
        a.select_folder(sent);
        assert!(render_text(&mut a, 140, 40).contains("to Sam Rivera"));
    }

    #[test]
    fn your_own_mail_has_your_name_and_the_address_it_went_from() {
        for full in [false, true] {
            let mut a = app(0, IconSet::Unicode, Depth::True, false);
            a.full_header = full;
            let id = a.sel.unwrap();
            let account = a.store.messages[id].account;
            let address = a.store.accounts[account].address.clone();
            a.store.messages[id].mine = true;
            a.store.messages[id].from = crate::data::Addr::new("Sam Rivera", &address);
            // The list and the header both go by the account's name, or the
            // one it was sent with if that has none.
            let both = |a: &mut App, who: &str, addr: &str| {
                let text = render_text(a, 140, 40);
                assert_eq!(text.matches(who).count(), 2, "{who}: {text}");
                assert!(text.contains(&format!("{who}  {addr}")), "{who} {addr}: {text}");
                assert!(!text.contains(" You "), "{text}");
            };
            a.store.accounts[account].from_name = "Quentin Zed".into();
            both(&mut a, " QZ  Quentin Zed", &address);
            a.store.accounts[account].from_name.clear();
            both(&mut a, " SR  Sam Rivera", &address);
            // From an alias, by its own name.
            let alias = crate::data::Addr::new("Zed Sales", "sales@alias.example");
            a.store.accounts[account].aliases = vec![crate::data::Alias { addr: alias, signature: None }];
            a.store.messages[id].from = crate::data::Addr::new("", "sales@alias.example");
            both(&mut a, " ZS  Zed Sales", "sales@alias.example");
            // With no name anywhere, the address, once.
            a.store.accounts[account].aliases.clear();
            a.store.messages[id].from = crate::data::Addr::new("", &address);
            let text = render_text(&mut a, 140, 40);
            assert!(
                text.contains(&format!("  {address}   ")) && !text.contains(&format!("{address}  {address}")),
                "{text}"
            );
        }
    }

    #[test]
    fn wide_and_right_to_left_text_keeps_the_columns() {
        let mut a = app(0, IconSet::Unicode, Depth::True, false);
        let odd = [
            ("李小龍", "日本語の件名と全角文字のテスト"),
            ("שלום עולם", "‏תודה רבה על המכתב"),
            ("Zoë e\u{301}\u{301}", "combining e\u{301} and ZWJ 👩‍👩‍👧‍👦 family"),
            ("مرحبا", "مرحبا بالعالم and some English"),
            ("\u{200b}\u{feff}", "\u{202e}reversed\u{202c} text"),
        ];
        let inbox: Vec<usize> = a.msg_ids().into_iter().take(odd.len()).collect();
        for (&id, (who, what)) in inbox.iter().zip(odd) {
            let m = &mut a.store.messages[id];
            m.from.name = who.to_string();
            m.subject = what.to_string();
        }
        a.rebuild();
        for w in [100u16, 72, 140] {
            let mut t = Terminal::new(TestBackend::new(w, 30)).unwrap();
            t.draw(|f| draw(f, &mut a)).unwrap();
            let buf = t.backend().buffer();
            let rows: Vec<String> = (0..30u16)
                .map(|y| (0..w).map(|x| buf[(x, y)].symbol().to_string()).collect::<Vec<_>>().join("\u{1}"))
                .collect();
            // Message rows: a time like 07:42 in the list's first column.
            let mut time_cols = Vec::new();
            let mut ends = Vec::new();
            for y in 0..30u16 {
                let cells: Vec<&str> = (0..w).map(|x| buf[(x, y)].symbol()).collect();
                let joined: String = cells.concat();
                let Some(time_at) = (0..w as usize).find(|&x| {
                    x + 5 <= cells.len()
                        && cells[x..x + 5].iter().enumerate().all(|(k, c)| {
                            let ch = c.chars().next().unwrap_or(' ');
                            if k == 2 { ch == ':' } else { ch.is_ascii_digit() }
                        })
                }) else {
                    continue;
                };
                if joined.contains('│') || time_at > (w as usize) / 2 {
                    continue;
                }
                time_cols.push(time_at);
                // The read dot at the end of the row.
                let end = (0..w as usize).rev().find(|&x| cells[x] == "●" || cells[x] == "○").unwrap_or(0);
                ends.push((y, end));
            }
            if std::env::var_os("TUIMAIL_SHOW").is_some() && w == 100 {
                for y in 0..12u16 {
                    eprintln!("{}", (0..w).map(|x| buf[(x, y)].symbol()).collect::<String>());
                }
            }
            for cell in buf.content.iter() {
                assert!(
                    !cell.symbol().contains(['\u{202e}', '\u{200f}', '\u{feff}', '\u{200b}']),
                    "a bidi control on screen"
                );
                // A cell never holds more than it's wide for.
                assert!(fmt::width(cell.symbol()) <= 2, "{:?}", cell.symbol());
            }
            assert!(time_cols.len() >= 5, "{w}: rows found {}\n{}", time_cols.len(), rows.join("\n"));
            assert!(time_cols.windows(2).all(|p| p[0] == p[1]), "{w}: times line up: {time_cols:?}");
            let first = ends[0].1;
            assert!(ends.iter().all(|(_, e)| *e == first), "{w}: row ends line up: {ends:?}");
        }
    }

    /// The underlined words of the compose window, as drawn.
    fn marked(a: &mut App, w: u16, h: u16) -> Vec<String> {
        let mut t = Terminal::new(TestBackend::new(w, h)).unwrap();
        t.draw(|f| draw(f, a)).unwrap();
        let buf = t.backend().buffer();
        let r = a.hits.compose_area;
        let mut out = Vec::new();
        for y in r.top()..r.bottom() {
            let mut word = String::new();
            for x in r.left()..r.right() {
                let cell = &buf[(x, y)];
                if cell.modifier.contains(Modifier::UNDERLINED) {
                    word.push_str(cell.symbol());
                } else if !word.is_empty() {
                    out.push(std::mem::take(&mut word));
                }
            }
        }
        out
    }

    fn spelling(theme: usize, icons: IconSet, depth: Depth, body: &str) -> App {
        use crate::compose::Field;
        let mut a = app(theme, icons, depth, false);
        a.spell = crate::spell::Spelling::for_locale("en_GB", &Default::default());
        a.run(Action::New);
        let c = a.compose.as_mut().unwrap();
        c.field = Field::Body;
        c.body = crate::editor::TextArea::new(body);
        a
    }

    #[test]
    fn misspelt_words_are_underlined() {
        use ratatui::crossterm::event::{KeyCode, KeyEvent, MouseButton, MouseEvent, MouseEventKind};
        let mut a = spelling(0, IconSet::Unicode, Depth::True, "");
        let typed = |a: &mut App, s: &str| s.chars().for_each(|c| a.on_key(KeyEvent::from(KeyCode::Char(c))));
        typed(&mut a, "漢字 teh");
        assert!(marked(&mut a, 120, 40).is_empty(), "still being typed");
        typed(&mut a, " plan");
        assert_eq!(marked(&mut a, 120, 40), ["teh"], "past wide characters");
        // Going back to it isn't typing it.
        for _ in 0..5 {
            a.on_key(KeyEvent::from(KeyCode::Left));
        }
        assert_eq!(marked(&mut a, 120, 40), ["teh"]);

        // Quotes and signatures aren't yours to correct; the subject is.
        let body = "I recieve `teh` http://teh.example\n\n-- \nSam Qwzx\n\nOn Thu, Ada wrote:\n> teh eror";
        let mut a = spelling(0, IconSet::Unicode, Depth::True, body);
        a.compose.as_mut().unwrap().subject.set("Abuot it");
        assert_eq!(marked(&mut a, 120, 40), ["Abuot", "recieve"]);
        assert!(render_text(&mut a, 120, 40).contains("F7 spelling"));
        // The window still knows where each is.
        let at = a.hits.misspelt[1].0;
        let click = |a: &mut App, column, row| {
            let kind = MouseEventKind::Down(MouseButton::Left);
            a.on_mouse(MouseEvent { kind, column, row, modifiers: ratatui::crossterm::event::KeyModifiers::empty() });
        };
        click(&mut a, at.x + 2, at.y);
        let text = render_text(&mut a, 120, 40);
        for want in ["receive", "Add to dictionary", "Ignore in this message", "“recieve”", "Enter choose", "F7 next"]
        {
            assert!(text.contains(want), "{want}: {text}");
        }
        let first = a.hits.remedies[0].0;
        assert_eq!(first.y, at.y + 1, "right under the word");
        click(&mut a, first.x + 3, first.y);
        assert_eq!(a.compose.as_ref().unwrap().body.line(0), "I receive `teh` http://teh.example");
        assert_eq!(marked(&mut a, 120, 40), ["Abuot"]);
        a.settings.spelling = false;
        assert!(marked(&mut a, 120, 40).is_empty());

        // A long subject scrolls sideways with the cursor, and its marks too.
        let mut a = spelling(0, IconSet::Unicode, Depth::True, "");
        let c = a.compose.as_mut().unwrap();
        c.field = crate::compose::Field::Subject;
        c.subject.set(&format!("Abuot {} teh end", "word ".repeat(30)));
        assert_eq!(marked(&mut a, 120, 40), ["teh"]);
        a.compose.as_mut().unwrap().subject.set_cursor(0);
        assert_eq!(marked(&mut a, 120, 40), ["Abuot"]);

        // A word at a wrapped line's start, and one longer than a line.
        let long = "q".repeat(60);
        let mut a = spelling(0, IconSet::Unicode, Depth::True, &format!("{} teh {long}", "word ".repeat(17)));
        let marks = marked(&mut a, 60, 40);
        assert!(marks.contains(&"teh".to_string()), "{marks:?}");
        assert_eq!(marks.concat().matches('q').count(), 60, "{marks:?}");
    }

    #[test]
    fn dragging_selects_text_and_it_shows() {
        use crate::compose::Field;
        use crate::editor::Select;
        use ratatui::crossterm::event::{KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
        let left = MouseButton::Left;
        let mouse = |a: &mut App, kind, column, row| {
            a.on_mouse(MouseEvent { kind, column, row, modifiers: KeyModifiers::empty() });
        };
        // The cells on the selection's background, row by row.
        let lit = |a: &mut App| {
            let mut t = Terminal::new(TestBackend::new(120, 40)).unwrap();
            t.draw(|f| draw(f, a)).unwrap();
            let (buf, r, bg) = (t.backend().buffer().clone(), a.hits.compose_area, a.theme().p.sel_bg);
            let row =
                |y| (r.left()..r.right()).map(|x| &buf[(x, y)]).filter(|c| c.bg == bg).map(|c| c.symbol()).collect();
            (r.top()..r.bottom()).map(|y| -> String { row(y) }).filter(|s| !s.is_empty()).collect::<Vec<_>>()
        };
        let long = format!("漢字 one\n\ntwo teh\n{}", "line\n".repeat(60));
        let mut a = spelling(0, IconSet::Unicode, Depth::True, &long);
        assert!(lit(&mut a).is_empty());
        let body = a.hits.compose_text.iter().find(|h| h.1 == Field::Body).unwrap().0;

        // From after the second wide character to the third line, over a
        // misspelt word; the line breaks in it show.
        mouse(&mut a, MouseEventKind::Down(left), body.x + 4, body.y);
        assert!(lit(&mut a).is_empty(), "a click selects nothing");
        mouse(&mut a, MouseEventKind::Drag(left), body.x + 5, body.y + 2);
        mouse(&mut a, MouseEventKind::Up(left), body.x + 5, body.y + 2);
        assert_eq!(lit(&mut a), [" one ", " ", "two t"]);
        // With the button up, moving about changes nothing.
        mouse(&mut a, MouseEventKind::Drag(left), body.x, body.y + 5);
        assert_eq!(lit(&mut a).len(), 3);
        // A click on the misspelt word opens its list; dragging from there
        // selects from where it went down.
        let at = a.hits.misspelt[0].0;
        mouse(&mut a, MouseEventKind::Down(left), at.x + 1, at.y);
        mouse(&mut a, MouseEventKind::Drag(left), at.x + 1, at.y);
        assert!(a.compose.as_ref().unwrap().fix.is_some());
        mouse(&mut a, MouseEventKind::Drag(left), at.x + 3, at.y);
        assert!(a.compose.as_ref().unwrap().fix.is_none());
        assert_eq!(lit(&mut a), ["eh"]);

        // Past the bottom edge it scrolls on, a line at a time.
        for _ in 0..5 {
            mouse(&mut a, MouseEventKind::Drag(left), body.x, body.bottom() + 1);
            lit(&mut a);
        }
        assert_eq!(a.compose.as_ref().unwrap().body.scroll, 5);
        // After Alt+A, a click is the other end.
        mouse(&mut a, MouseEventKind::Down(left), body.x, body.y);
        a.run(Action::SelectText);
        lit(&mut a);
        mouse(&mut a, MouseEventKind::Down(left), body.x + 2, body.y + 1);
        assert_eq!(lit(&mut a), ["line ", "li"]);

        // In a subject longer than its field, too: the text stays put under
        // the pointer.
        let c = a.compose.as_mut().unwrap();
        c.deselect();
        c.field = Field::Subject;
        c.subject.set(&format!("{}end", "0123456789".repeat(20)));
        lit(&mut a);
        let (r, _, skip) = *a.hits.compose_text.iter().find(|h| h.1 == Field::Subject).unwrap();
        assert!(skip > 100);
        mouse(&mut a, MouseEventKind::Down(left), r.x + 30, r.y);
        for x in [25, 20] {
            mouse(&mut a, MouseEventKind::Drag(left), r.x + x, r.y);
            assert_eq!(lit(&mut a)[0].len(), 30 - x as usize);
        }
        let s = a.compose.as_ref().unwrap().subject.selection().unwrap();
        assert_eq!((s.start.1, s.end.1), (skip + 20, skip + 30));
    }

    #[test]
    fn the_spelling_list_fits_everywhere() {
        use crate::keys::Action::FixSpelling;
        let body = format!("teh start\n{}and the eror", "a line\n".repeat(60));
        for theme in 0..THEMES.len() {
            let icons = [IconSet::Nerd, IconSet::Unicode, IconSet::Ascii][theme % 3];
            let depth = [Depth::True, Depth::Ansi256, Depth::Ansi16][theme % 3];
            for (w, h) in [(40, 10), (40, 12), (63, 20), (80, 24), (132, 43), (220, 70)] {
                let mut a = spelling(theme, icons, depth, &body);
                a.compose.as_mut().unwrap().subject.set("Abuot");
                for word in ["teh", "eror", "Abuot"] {
                    a.run(FixSpelling);
                    render_text(&mut a, w, h);
                    let n = a.compose.as_ref().unwrap().fix.as_ref().unwrap().remedies.len();
                    // The one picked can be seen, whichever it is.
                    for i in 0..n {
                        assert_eq!(a.compose.as_ref().unwrap().fix.as_ref().unwrap().sel, i);
                        let text = render_text(&mut a, w, h);
                        assert!(a.hits.remedies.iter().any(|r| r.1 == i), "{word} {i} at {w}×{h}:\n{text}");
                        assert!(text.contains(word), "{word} at {w}×{h}:\n{text}");
                        for (r, _) in &a.hits.remedies {
                            assert_eq!(r.intersection(a.hits.compose_area), *r, "inside the window");
                        }
                        a.on_key(ratatui::crossterm::event::KeyEvent::from(ratatui::crossterm::event::KeyCode::Down));
                    }
                }
            }
        }
    }
}
