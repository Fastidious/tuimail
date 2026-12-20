//! The window with every header of a message: as big as compose's, over the
//! same dimmed mail view, and maximised when the message is.

use ratatui::{buffer::Buffer, layout::Rect};

use super::{bold, compose, fg, fmt, frame, italic, paint, surface};
use crate::app::App;
use crate::glyphs::Glyphs;
use crate::headers::Headers;
use crate::theme::Palette;

pub fn render(buf: &mut Buffer, area: Rect, h: &mut Headers, app: &App, p: &Palette, g: &Glyphs) -> Rect {
    let r = compose::window(area, app.big_reader);
    let subject = if h.subject.trim().is_empty() { "(no subject)" } else { h.subject.trim() };
    let title = fmt::fit(&format!("Headers · {subject}"), r.width.saturating_sub(6) as usize);
    frame(buf, r, p, g, &title, surface(p));
    let foot = r.bottom().saturating_sub(2);
    paint::hline(buf, r, r.x + 2, foot - 1, r.width.saturating_sub(4), g.rule, fg(p.rule));
    let text = Rect::new(r.x + 3, r.y + 2, r.width.saturating_sub(6), (foot - 1).saturating_sub(r.y + 2));

    let page = text.height as usize;
    let total = h.lines(text.width as usize).len();
    h.page = page;
    h.max = total.saturating_sub(page);
    h.scroll = h.scroll.min(h.max);

    // The keys that do something here.
    let mut x = text.x;
    let scrolls = [("↑ ↓", "scroll"), ("Space", "a page")].into_iter().filter(|_| h.max > 0);
    for (key, what) in scrolls.chain([("Esc", "close")]) {
        x = paint::put(buf, r, x, foot, key, fg(p.accent));
        x = paint::put(buf, r, x + 1, foot, what, fg(p.dim)) + 3;
    }

    if let Some((note, wrong)) = app.headers_note(h) {
        let style = if wrong { bold(p.flag) } else { italic(p.dim) };
        for (i, l) in fmt::wrap(&note, text.width as usize).iter().enumerate() {
            paint::put(buf, text, text.x, text.y + i as u16, l, style);
        }
        return r;
    }

    let scroll = h.scroll;
    for (i, l) in h.lines(text.width as usize).iter().skip(scroll).take(page).enumerate() {
        let y = text.y + i as u16;
        let (name, value) = l.text.split_at(l.name);
        let x = paint::put(buf, text, text.x, y, name, fg(p.accent));
        paint::put(buf, text, x, y, value, fg(p.fg));
    }
    // Where in them this is, on the bottom edge.
    if h.max > 0 {
        let at = format!(" {}–{} of {total} lines ", scroll + 1, (scroll + page).min(total));
        paint::put_right(buf, r, r.right().saturating_sub(3), r.bottom() - 1, &at, italic(p.faint));
    }
    r
}
