//! Selecting text in the message being read, and copying it.
//!
//! The reader leaves its rows here after each frame, with how they're to be
//! copied: lines broken to fit the window are put back together, and quote
//! bars and rules aren't text. A selection is from one place in those rows
//! to another, so it ends when they come out differently.
//!
//! By mouse: drag, or click twice for a word and three times for a
//! paragraph. It's copied when the button comes up, as the terminal's own
//! copy key can't see what's selected here. By keys: `select_text` puts a
//! cursor in the text.

use std::time::{Duration, Instant};

use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::layout::{Position, Rect};
use ratatui::style::Style;
use ratatui::text::Line;

use crate::app::{App, DOUBLE_CLICK, Focus, Target};
use crate::clipboard::{self, Went};
use crate::editor::{word_left, word_right};
use crate::keys::Action;
use crate::ui::fmt;

/// A row of the message as laid out, and a column in it.
pub type Place = (usize, usize);

/// How a row follows from the one above.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Join {
    /// On a line of its own.
    #[default]
    Break,
    /// It was wrapped at a space.
    Space,
    /// It was cut inside a word, such as a long address.
    Word,
    /// It was cut anywhere, its spaces kept: code.
    Exact,
}

/// How a row is copied.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Copies {
    /// Columns at the start that aren't text: quote bars, an indent.
    pub decor: u16,
    pub join: Join,
    /// What's copied in its place; nothing, for a rule or a picture.
    pub instead: Option<&'static str>,
}

impl Copies {
    fn skipped(&self) -> bool {
        self.instead == Some("")
    }
}

/// The message as it was last laid out.
#[derive(Default)]
pub struct Page {
    pub lines: Vec<Line<'static>>,
    pub copies: Vec<Copies>,
    /// The first row after the header.
    pub body: usize,
    /// Where rows are drawn, and the one at the top there.
    pub area: Rect,
    pub top: usize,
}

impl Page {
    /// What's drawn in a row: each character (with what combines with it),
    /// the column it's in and how many it takes.
    fn glyphs(&self, row: usize) -> impl Iterator<Item = (usize, usize, &str)> {
        let mut col = 0;
        let all = self.lines.get(row).into_iter().flat_map(|l| l.styled_graphemes(Style::new()));
        all.map(|g| g.symbol).filter(|s| !s.contains(char::is_control)).filter_map(move |s| {
            let w = fmt::width(s);
            col += w;
            (w > 0).then_some((col - w, w, s))
        })
    }

    fn start(&self, row: usize) -> usize {
        self.copies.get(row).map_or(0, |c| c.decor as usize)
    }

    /// The column after a row's last character.
    fn end(&self, row: usize) -> usize {
        if self.copies.get(row).is_none_or(Copies::skipped) {
            return self.start(row);
        }
        let last = self.glyphs(row).filter(|(_, _, s)| !s.trim().is_empty()).last();
        last.map_or(0, |(col, w, _)| col + w).max(self.start(row))
    }

    /// The nearest place there's text at, before the character there.
    fn snap(&self, (row, col): Place) -> Place {
        let last = self.lines.len().saturating_sub(1);
        if row > last {
            return (last, self.end(last));
        }
        let col = col.min(self.end(row));
        let at = self.glyphs(row).find(|&(c, w, _)| col < c + w).map_or(col, |(c, _, _)| c);
        (row, at.max(self.start(row)))
    }

    /// The columns of a row that are between two places. A line break shows
    /// as one column.
    pub fn lit(&self, row: usize, from: Place, to: Place) -> Option<(usize, usize)> {
        if row < from.0 || row > to.0 || self.copies.get(row).is_none_or(Copies::skipped) {
            return None;
        }
        let a = if row == from.0 { from.1 } else { 0 }.max(self.start(row));
        let b = if row == to.0 { to.1 } else { self.end(row) };
        if b > a { Some((a, b)) } else { (row < to.0).then_some((a, a + 1)) }
    }

    /// The text between two places, as it was before it was laid out.
    pub fn text(&self, from: Place, to: Place) -> String {
        let mut out = String::new();
        for row in from.0..=to.0.min(self.lines.len().saturating_sub(1)) {
            let Some(c) = self.copies.get(row).filter(|c| !c.skipped()) else { continue };
            let a = if row == from.0 { from.1 } else { 0 }.max(self.start(row));
            let b = if row == to.0 { to.1 } else { usize::MAX };
            let mut piece = String::new();
            match c.instead {
                Some(t) if b > a => piece.push_str(t),
                Some(_) => {}
                None => {
                    for (_, _, s) in self.glyphs(row).filter(|(col, _, _)| (a..b).contains(col)) {
                        match crate::screen::visible(s) {
                            _ if s == "\u{a0}" => piece.push(' '),
                            Some(kept) => piece.push_str(&kept),
                            None => piece.push_str(s),
                        }
                    }
                }
            }
            if c.join != Join::Exact || row == from.0 {
                out.truncate(out.trim_end_matches(' ').len());
            }
            match c.join {
                _ if row == from.0 => out.push_str(&piece),
                Join::Break => {
                    out.push('\n');
                    out.push_str(&piece);
                }
                Join::Space => {
                    if !out.is_empty() {
                        out.push(' ');
                    }
                    out.push_str(piece.trim_start());
                }
                Join::Word => out.push_str(piece.trim_start()),
                Join::Exact => out.push_str(&piece),
            }
        }
        // No line break at the end: pasted in a shell, it would run.
        out.trim_end().trim_start_matches('\n').to_string()
    }

    /// The rows that were one line before they were wrapped.
    fn paragraph_rows(&self, row: usize) -> std::ops::RangeInclusive<usize> {
        let joined = |r: usize| self.copies.get(r).is_some_and(|c| c.join != Join::Break);
        let (mut a, mut b) = (row, row);
        while a > 0 && joined(a) {
            a -= 1;
        }
        while joined(b + 1) {
            b += 1;
        }
        a..=b
    }

    fn paragraph_at(&self, (row, _): Place) -> (Place, Place) {
        let rows = self.paragraph_rows(row);
        let (a, b) = (*rows.start(), *rows.end());
        ((a, self.start(a)), (b, self.end(b)))
    }

    /// The word at a place, without the brackets, quotes and stops around
    /// it: a code or an address comes out whole, also when it was cut to
    /// fit. None between words.
    fn word_at(&self, at: Place) -> Option<(Place, Place)> {
        // Every character of the paragraph and where it ends; None where
        // it was wrapped at a space.
        let mut all: Vec<Option<(Place, usize, &str)>> = Vec::new();
        for row in self.paragraph_rows(at.0) {
            let join = self.copies.get(row)?.join;
            if join == Join::Space {
                all.push(None);
            }
            let hang = |s: &str| join != Join::Break && join != Join::Exact && s.trim().is_empty();
            let text = self.glyphs(row).filter(|(col, _, _)| *col >= self.start(row));
            all.extend(text.skip_while(|(_, _, s)| hang(s)).map(|(col, w, s)| Some(((row, col), col + w, s))));
        }
        let i = all.iter().position(|g| g.is_some_and(|((r, c), end, _)| r == at.0 && (c..end).contains(&at.1)))?;
        let solid = |g: &Option<(Place, usize, &str)>| g.is_some_and(|(_, _, s)| !s.trim().is_empty());
        if !solid(&all[i]) {
            return None;
        }
        let mut a = i - all[..i].iter().rev().take_while(|g| solid(g)).count();
        let mut b = i + all[i..].iter().take_while(|g| solid(g)).count();
        let is = |j: usize, set: &str| all[j].is_some_and(|(_, _, s)| set.contains(s));
        while a < i && is(a, "<([{\"'“”‘’„«‹*`") {
            a += 1;
        }
        while b > i + 1 && is(b - 1, ">)]}\"'“”‘’»›,.;:!?…*`") {
            b -= 1;
        }
        let (from, (last, end)) = (all[a]?.0, all[b - 1].map(|(p, end, _)| (p.0, end))?);
        Some((from, (last, end)))
    }

    fn says_the_same(&self, other: &Page) -> bool {
        let text = |l: &Line<'static>| l.spans.iter().map(|s| s.content.clone()).collect::<String>();
        self.lines.len() == other.lines.len()
            && self.lines.iter().zip(&other.lines).all(|(a, b)| a == b || text(a) == text(b))
    }
}

/// What's selected in the message, or about to be.
#[derive(Clone, Copy, Debug)]
pub struct Selection {
    /// Which message.
    id: usize,
    /// Where it starts. None while the cursor is still going there.
    mark: Option<Place>,
    /// The cursor, where it ends.
    at: Place,
    /// The column ↑ and ↓ keep to.
    goal: Option<usize>,
    /// Made by mouse: there's no cursor, and keys do what they always do.
    pub by_mouse: bool,
}

impl Selection {
    pub fn range(&self) -> Option<(Place, Place)> {
        let mark = self.mark?;
        (mark != self.at).then(|| (mark.min(self.at), mark.max(self.at)))
    }

    /// Where the cursor is, if it has one.
    pub fn cursor(&self) -> Option<Place> {
        (!self.by_mouse).then_some(self.at)
    }

    /// Whether moving the cursor selects.
    pub fn started(&self) -> bool {
        self.mark.is_some()
    }
}

/// The mouse button, held down over the message.
struct Press {
    from: Place,
    /// What a plain click here does.
    target: Option<Target>,
    /// It's a selection: the pointer has moved, or it was clicked before.
    selects: bool,
    pointer: Position,
    last: Instant,
}

/// The message view's text: what's there, and what's selected.
#[derive(Default)]
pub struct Reader {
    pub page: Page,
    pub sel: Option<Selection>,
    press: Option<Press>,
    /// The last click: when, where, and how many it made in a row.
    taps: Option<(Instant, Position, u8)>,
    /// The text to have at the top of the next frame, however it's wrapped.
    keep: Option<Kept>,
}

/// A place in the text that doesn't depend on how wide it's laid out.
#[derive(Clone, Copy)]
struct Kept {
    /// How many lines of the message (before wrapping) start by there.
    line: usize,
    /// How many characters of that line come before it, spaces aside.
    chars: usize,
}

/// The characters in a row, without its quote bars, and spaces aside:
/// wrapping takes those out.
fn solid(l: &Line<'static>, c: &Copies) -> usize {
    let text = l.spans.iter().flat_map(|s| s.content.chars()).skip(c.decor as usize);
    text.filter(|c| !c.is_whitespace()).count()
}

impl Reader {
    /// The selection, if it's still of what's on this page.
    pub fn on(&self, id: usize, page: &Page) -> Option<Selection> {
        self.sel.filter(|s| s.id == id && self.page.says_the_same(page))
    }

    /// A new frame's rows, and the message they're of.
    pub fn lay(&mut self, id: Option<usize>, page: Page) {
        if self.sel.is_some() || self.press.is_some() {
            let same = self.page.says_the_same(&page);
            if !same {
                self.press = None;
            }
            if !same || self.sel.is_some_and(|s| Some(s.id) != id) {
                self.sel = None;
            }
        }
        self.page = page;
        self.keep = None;
    }

    pub fn let_go(&mut self) {
        self.press = None;
    }

    /// The pane is about to change size: keep what's at its top there.
    pub fn keep_place(&mut self) {
        let Page { lines, copies, body, top, .. } = &self.page;
        // In the header there's nothing to lose.
        self.keep = (*top > *body && *top < lines.len().min(copies.len())).then(|| {
            let text = |r: &usize| !copies[*r].skipped();
            let starts = |r: &usize| copies[*r].join == Join::Break;
            let first = (*body..=*top).rev().find(|r| starts(r)).unwrap_or(*body);
            Kept {
                line: (*body..=*top).filter(|r| text(r) && starts(r)).count(),
                chars: (first..*top).filter(text).map(|r| solid(&lines[r], &copies[r])).sum(),
            }
        });
    }

    /// The row in a new layout with the text that was to be kept at the top.
    pub fn kept_row(&self, lines: &[Line<'static>], copies: &[Copies], body: usize) -> Option<usize> {
        let keep = self.keep?;
        let rows = || (body..lines.len().min(copies.len())).filter(|&r| !copies[r].skipped());
        let starts = |r: &usize| copies[*r].join == Join::Break;
        let first = rows().filter(starts).nth(keep.line.checked_sub(1)?)?;
        let (mut at, mut before) = (first, 0);
        for r in rows().skip_while(|r| *r < first).take_while(|r| *r == first || !starts(r)) {
            if before > keep.chars {
                break;
            }
            at = r;
            before += solid(&lines[r], &copies[r]);
        }
        Some(at)
    }
}

/// While the button is held past the edge, how often that scrolls.
const SCROLL_EVERY: Duration = Duration::from_millis(100);

impl App {
    /// Copied text goes to the system, and to what Ctrl+U pastes here.
    pub(crate) fn copy_out(&mut self, text: String, said: String) {
        let went = clipboard::put(&text, &mut self.notices);
        self.clip.copy(text);
        match went {
            Went::There => self.toast(said),
            Went::Asked => self.toast(format!("{said} · through the terminal, if it allows that")),
            Went::Nowhere if cfg!(target_os = "linux") => {
                self.warn("No clipboard found (wl-copy, xclip or xsel) · Ctrl+U pastes it in a message you write")
            }
            Went::Nowhere => self.warn("Couldn't reach the clipboard · Ctrl+U pastes it in a message you write"),
        }
    }

    /// Put a cursor in the message, then start selecting there, then stop.
    pub(crate) fn select_in_message(&mut self) {
        let Some(id) = self.sel else { return self.warn("Select a message first") };
        if self.read.page.lines.is_empty() {
            return;
        }
        if let Some(s) = self.read.sel.as_mut().filter(|_| self.focus == Focus::Reader) {
            if std::mem::take(&mut s.by_mouse) {
                return; // it goes on from there, by keys
            }
            s.mark = if s.mark.is_none() { Some(s.at) } else { None };
            return;
        }
        self.focus = Focus::Reader;
        let page = &self.read.page;
        // At the text, or at the first row in sight further down.
        let at = page.snap((page.body.max(page.top), 0));
        self.read.sel = Some(Selection { id, mark: None, at, goal: None, by_mouse: false });
        self.show_row(at.0);
    }

    /// Everything the message says, without its header. Only while there's
    /// a cursor in it: otherwise this is about the list.
    pub(crate) fn select_whole_message(&mut self) -> bool {
        let page = &self.read.page;
        let last = page.lines.len().saturating_sub(1);
        let (from, to) = (page.snap((page.body, 0)), (last, page.end(last)));
        let Some(s) = self.read.sel.as_mut().filter(|s| !s.by_mouse && self.focus == Focus::Reader) else {
            return false;
        };
        (s.mark, s.at, s.goal) = (Some(from), to, None);
        self.show_row(to.0);
        true
    }

    pub(crate) fn copy_from_message(&mut self) {
        let Some(s) = self.read.sel else { return self.nothing_selected() };
        let text = s.range().map(|(a, b)| self.read.page.text(a, b)).unwrap_or_default();
        if text.trim().is_empty() {
            return self.nothing_selected();
        }
        let said = match text.lines().count() {
            1 => format!("Copied “{}”", fmt::fit(text.trim(), 40)),
            n => format!("Copied {n} lines"),
        };
        // By mouse it stays to be seen: that's what was copied.
        if !s.by_mouse {
            self.read.sel = None;
        }
        self.copy_out(text, said);
    }

    pub(crate) fn nothing_selected(&mut self) {
        match self.keymap.hint(Action::SelectText) {
            k if k.is_empty() => self.toast("Nothing is selected"),
            k => self.toast(format!("Nothing is selected · {k} starts")),
        }
    }

    fn show_row(&mut self, row: usize) {
        let h = (self.read.page.area.height as usize).max(1);
        let top = self.reader_scroll as usize;
        let to = if row < top { row } else { top.max((row + 1).saturating_sub(h)) };
        self.reader_scroll = to.min(self.reader_max as usize) as u16;
    }

    /// A key, while something is selected or there's a cursor in the text.
    /// Returns whether that's all it was for.
    pub(crate) fn key_reading(&mut self, ev: &KeyEvent) -> bool {
        let Some(mut s) = self.read.sel else { return false };
        let has = |m| ev.modifiers.contains(m);
        let (shift, ctrl, alt) = (has(KeyModifiers::SHIFT), has(KeyModifiers::CONTROL), has(KeyModifiers::ALT));
        let word = ctrl || alt;
        if ev.code == KeyCode::Esc {
            self.read.sel = None;
            return true;
        }
        let code = match ev.code {
            KeyCode::Char('b') if alt => KeyCode::Left,
            KeyCode::Char('f') if alt => KeyCode::Right,
            KeyCode::Char(' ') if !word && !s.by_mouse => KeyCode::PageDown,
            c => c,
        };
        use KeyCode::{Down, End, Home, Left, PageDown, PageUp, Right, Up};
        let moves = matches!(code, Left | Right | Up | Down | Home | End | PageUp | PageDown);
        if s.by_mouse && !(moves && shift) {
            return false;
        }
        if code == KeyCode::Enter {
            if s.range().is_some() {
                self.copy_from_message();
            } else {
                s.mark = Some(s.at);
                self.read.sel = Some(s);
            }
            return true;
        }
        if !moves {
            // Typing filters the list, as it does without a cursor here.
            if matches!(code, KeyCode::Char(_)) && !word {
                self.read.sel = None;
            }
            return false;
        }
        s.by_mouse = false;
        if shift && s.mark.is_none() {
            s.mark = Some(s.at);
        }
        let page = &self.read.page;
        let last = page.lines.len().saturating_sub(1);
        let (row, col) = s.at;
        let far = (page.area.height as usize).saturating_sub(1).max(1);
        let goal = s.goal.unwrap_or(col);
        s.goal = matches!(code, Up | Down | PageUp | PageDown).then_some(goal);
        // Words are found as they are while writing.
        let firsts = || -> Vec<(usize, char)> {
            let text = page.glyphs(row).filter(|(c, _, _)| (page.start(row)..page.end(row)).contains(c));
            text.map(|(c, _, s)| (c, s.chars().next().unwrap_or(' '))).collect()
        };
        s.at = match code {
            Left if col <= page.start(row) => {
                if row > 0 {
                    (row - 1, page.end(row - 1))
                } else {
                    s.at
                }
            }
            Right if col >= page.end(row) => {
                if row < last {
                    (row + 1, page.start(row + 1))
                } else {
                    s.at
                }
            }
            Left | Right => {
                let all = firsts();
                let chars: Vec<char> = all.iter().map(|(_, c)| *c).collect();
                let i = all.iter().position(|(c, _)| *c >= col).unwrap_or(all.len());
                let to = match (code, word) {
                    (Left, false) => i.saturating_sub(1),
                    (Left, true) => word_left(&chars, i),
                    (_, false) => i + 1,
                    (_, true) => word_right(&chars, i),
                };
                (row, all.get(to).map_or(page.end(row), |(c, _)| *c))
            }
            Up => page.snap((row.saturating_sub(1), goal)),
            Down => page.snap(((row + 1).min(last), goal)),
            PageUp => page.snap((row.saturating_sub(far), goal)),
            PageDown => page.snap(((row + far).min(last), goal)),
            Home if ctrl => (0, page.start(0)),
            End if ctrl => (last, page.end(last)),
            Home => (row, page.start(row)),
            _ => (row, page.end(row)),
        };
        self.read.sel = Some(s);
        self.show_row(s.at.0);
        true
    }

    /// The place under the pointer. Past the top or bottom edge, it's the
    /// row just out of sight, so dragging there scrolls.
    fn place_under(&self, pos: Position) -> Place {
        let (page, a) = (&self.read.page, self.read.page.area);
        let row = match pos.y.checked_sub(a.y) {
            None => page.top.saturating_sub(1),
            Some(d) => page.top + d.min(a.height) as usize,
        };
        page.snap((row, pos.x.saturating_sub(a.x) as usize))
    }

    /// The button went down over the message, maybe on something to open.
    pub(crate) fn press_message(&mut self, pos: Position, target: Option<Target>) {
        let a = self.read.page.area;
        let Some(id) = self.sel.filter(|_| a.height > 0 && !self.read.page.lines.is_empty()) else {
            self.focus = Focus::Reader;
            return;
        };
        let inside = Position::new(pos.x, pos.y.clamp(a.y, a.bottom() - 1));
        let at = self.place_under(inside);
        // With a cursor in the text, a click puts it there.
        if let Some(s) = self.read.sel.as_mut().filter(|s| !s.by_mouse) {
            (s.at, s.goal) = (at, None);
            self.focus = Focus::Reader;
            return;
        }
        let n = match self.read.taps {
            Some((t, p, n)) if t.elapsed() < DOUBLE_CLICK && p.y == pos.y && p.x.abs_diff(pos.x) <= 1 => n % 3 + 1,
            _ => 1,
        };
        self.read.taps = Some((Instant::now(), pos, n));
        let picked = match n {
            2 => self.read.page.word_at(at),
            3 => Some(self.read.page.paragraph_at(at)),
            _ => None,
        };
        self.read.sel = picked.map(|(from, to)| Selection { id, mark: Some(from), at: to, goal: None, by_mouse: true });
        if target.is_none() || picked.is_some() {
            self.focus = Focus::Reader;
        }
        self.read.press = Some(Press {
            from: picked.map_or(at, |p| p.0),
            target,
            selects: picked.is_some(),
            pointer: pos,
            last: Instant::now(),
        });
    }

    pub(crate) fn drag_message(&mut self, pos: Position) {
        let Some(id) = self.sel else { return };
        let to = self.place_under(pos);
        let Some(press) = self.read.press.as_mut() else { return };
        // A click that trembles isn't a selection, least of all on a link.
        let slack = if press.target.is_some() { 1 } else { 0 };
        let still = pos.y == press.pointer.y && pos.x.abs_diff(press.pointer.x) <= slack;
        if !press.selects && (to == press.from || still) {
            return;
        }
        (press.selects, press.pointer, press.last) = (true, pos, Instant::now());
        self.read.taps = None;
        self.read.sel = Some(Selection { id, mark: Some(press.from), at: to, goal: None, by_mouse: true });
        self.focus = Focus::Reader;
        self.show_row(to.0);
    }

    /// The button came up: open what was clicked, or copy what was selected.
    pub(crate) fn release_message(&mut self) {
        let Some(press) = self.read.press.take() else { return };
        if press.selects {
            let some = self.read.sel.and_then(|s| s.range()).map(|(a, b)| self.read.page.text(a, b));
            if some.is_some_and(|t| !t.trim().is_empty()) {
                self.copy_from_message();
            }
        } else if let Some(t) = press.target {
            // What it opens may move what's under the pointer, so the next
            // click starts anew.
            self.read.taps = None;
            self.open_target(t);
        }
    }

    /// Scroll on while the button is held past the edge of the message.
    pub(crate) fn drag_on(&mut self) {
        let a = self.read.page.area;
        let Some(press) = &self.read.press else { return };
        let outside = press.pointer.y < a.y || press.pointer.y >= a.bottom();
        if press.selects && outside && press.last.elapsed() >= SCROLL_EVERY {
            self.drag_message(press.pointer);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::keys::Key;
    use crate::ui::tests::render_text;
    use ratatui::crossterm::event::{MouseButton, MouseEvent, MouseEventKind};

    const LEFT: MouseButton = MouseButton::Left;

    /// The reader on a message with this text, or this HTML.
    fn reading(text: &str, html: Option<&str>) -> App {
        let mut a = crate::app::tests::app();
        let id = a.msg_ids().into_iter().find(|&i| !a.store.messages[i].is_mine()).unwrap();
        a.sel = Some(id);
        a.settings.prefer_html = html.is_some();
        let m = &mut a.store.messages[id];
        (m.body, m.html, m.html_body) = (text.into(), false, html.map(String::from));
        m.attachments.clear();
        a
    }

    fn press(a: &mut App, spec: &str) {
        let k = Key::parse(spec).unwrap();
        a.on_key(KeyEvent::new(k.code, k.mods));
        render_text(a, 100, 40);
    }

    fn mouse(a: &mut App, kind: MouseEventKind, (column, row): (u16, u16)) {
        a.on_mouse(MouseEvent { kind, column, row, modifiers: KeyModifiers::empty() });
        render_text(a, 100, 40);
    }

    fn click(a: &mut App, at: (u16, u16)) {
        mouse(a, MouseEventKind::Down(LEFT), at);
        mouse(a, MouseEventKind::Up(LEFT), at);
    }

    /// Where some text is on the screen.
    fn find(a: &mut App, what: &str) -> (u16, u16) {
        let top = a.read.page.area.y as usize;
        let text = render_text(a, 100, 40);
        let found = text.lines().enumerate().skip(top).find_map(|(y, l)| {
            let at = l.find(what)?;
            Some((l[..at].chars().count() as u16, y as u16))
        });
        found.unwrap_or_else(|| panic!("{what} isn't there:\n{text}"))
    }

    /// The whole text, as it's copied at a width.
    fn all(a: &mut App, w: u16) -> String {
        render_text(a, w, 40);
        a.run(Action::SelectText);
        a.run(Action::SelectAll);
        a.run(Action::CopyText);
        assert!(a.read.sel.is_none(), "copied, and done");
        a.focus = Focus::List;
        a.clip.text().to_string()
    }

    fn toast(a: &App) -> String {
        a.toast.as_ref().map(|t| t.0.clone()).unwrap_or_default()
    }

    #[test]
    fn maximising_stays_at_the_same_text() {
        // Every word its own, so a row says where it is.
        let para = |p: usize| (0..120).map(|w| format!("w{p}x{w}")).collect::<Vec<_>>().join(" ");
        let body = (0..12).map(para).collect::<Vec<_>>().join("\n\n> quoted\n\n");
        let mut a = reading(&body, None);
        let top = |a: &App| {
            let l = &a.read.page.lines[a.read.page.top];
            l.spans.iter().map(|s| s.content.as_ref()).collect::<String>()
        };
        render_text(&mut a, 140, 40);
        for at in [0, 25, 40, 61] {
            a.reader_scroll = at;
            render_text(&mut a, 140, 40);
            let was = top(&a);
            let word = was.split_whitespace().next().unwrap_or_default().to_string();
            let width = a.read.page.area.width;
            a.run(Action::Maximise);
            render_text(&mut a, 140, 40);
            assert!(a.read.page.area.width > width);
            assert!(top(&a).contains(&word), "at {at}: {was:?} became {:?}", top(&a));
            // It moves from there as usual, and goes back to near where it was.
            a.run(Action::Maximise);
            render_text(&mut a, 140, 40);
            assert!(a.reader_scroll.abs_diff(at) <= 1, "{at} became {}", a.reader_scroll);
        }
    }

    #[test]
    fn the_text_is_copied_as_it_was_sent_at_any_width() {
        let long = "A paragraph that is long enough to be wrapped more than once in any window narrower than this one.";
        let url = format!("https://kiln.example/{}", "abcdefghij/".repeat(16));
        let body = format!(
            "Hi 漢字 👩‍👩‍👧,\n\n{long}\n\n- {long}\n  second line of it\n\n{url} and more\n\nOn Wed, Ada wrote:\n> {long}\n>> {long}\n\n-- \nSam"
        );
        let want = body.replace(">> ", "").replace("> ", "").replace("-- \n", "--\n");
        let mut a = reading(&body, None);
        for w in [40, 47, 64, 80, 100, 133, 220] {
            assert_eq!(all(&mut a, w), want, "at {w}");
        }

        let html = format!(
            "<h1>{long}</h1><p>Hello&nbsp;there, <b>{long}</b><br>and a <a href='{url}'>{url}</a></p><hr>\
             <ul><li>{long}</li><li>two</li></ul><blockquote>{long}</blockquote>\
             <pre>fn main() {{\n    let  x = \"{}\";\n}}</pre>",
            "a  b ".repeat(40)
        );
        let want = format!(
            "{long}\n\nHello there, {long}\nand a {url}\n\n\n• {long}\n• two\n\n{long}\n\nfn main() {{\n    let  x = \"{}\";\n}}",
            "a  b ".repeat(40)
        );
        let mut a = reading("", Some(&html));
        for w in [40, 64, 100, 220] {
            assert_eq!(all(&mut a, w), want, "at {w}");
        }
    }

    #[test]
    fn tables_and_folded_quotes_are_copied_as_seen() {
        let t = "<table><tr><th>Item</th><th>Price</th></tr><tr><td>Pens</td><td>€4.50</td></tr></table>";
        assert_eq!(all(&mut reading("", Some(t)), 100), "Item   Price\nPens   €4.50");
        let quoted = "> line\n".repeat(12);
        let mut a = reading(&format!("Yes.\n\n{quoted}\nBye"), None);
        assert_eq!(all(&mut a, 100), "Yes.\n\nline\nline\n[…]\n\nBye", "what's folded away is marked");
    }

    #[test]
    fn dragging_selects_and_copies() {
        let mut a = reading("First line here\nSecond line here\n\nSee https://kiln.example/a now", None);
        render_text(&mut a, 100, 40);
        let (from, to) = (find(&mut a, "line here"), find(&mut a, "Second"));
        mouse(&mut a, MouseEventKind::Down(LEFT), from);
        assert!(a.read.sel.is_none());
        mouse(&mut a, MouseEventKind::Drag(LEFT), (to.0 + 6, to.1));
        assert_eq!(a.clip.text(), "", "not while it's being dragged");
        mouse(&mut a, MouseEventKind::Up(LEFT), (to.0 + 6, to.1));
        assert_eq!((a.clip.text(), toast(&a).as_str()), ("line here\nSecond", "Copied 2 lines"));
        // It stays to be seen, the keys scroll as ever, and Esc drops it
        // without leaving the message.
        assert!(a.read.sel.is_some() && a.focus == Focus::Reader);
        press(&mut a, "down");
        assert!(a.read.sel.unwrap().by_mouse);
        press(&mut a, "esc");
        assert!(a.read.sel.is_none() && a.focus == Focus::Reader);

        // Backwards, and one with nothing in it.
        mouse(&mut a, MouseEventKind::Down(LEFT), (to.0 + 6, to.1));
        mouse(&mut a, MouseEventKind::Drag(LEFT), to);
        mouse(&mut a, MouseEventKind::Up(LEFT), to);
        assert_eq!((a.clip.text(), toast(&a).as_str()), ("Second", "Copied “Second”"));
        mouse(&mut a, MouseEventKind::Down(LEFT), from);
        mouse(&mut a, MouseEventKind::Drag(LEFT), (from.0 + 1, from.1));
        mouse(&mut a, MouseEventKind::Drag(LEFT), from);
        mouse(&mut a, MouseEventKind::Up(LEFT), from);
        assert_eq!(a.clip.text(), "Second");

        // A link opens as the button comes up, unless text was selected
        // from there; a pointer that trembles still opens it.
        a.toast = None;
        let link = find(&mut a, "https");
        mouse(&mut a, MouseEventKind::Down(LEFT), link);
        assert_eq!(toast(&a), "");
        mouse(&mut a, MouseEventKind::Drag(LEFT), (link.0 + 5, link.1));
        mouse(&mut a, MouseEventKind::Up(LEFT), (link.0 + 5, link.1));
        assert_eq!((a.clip.text(), toast(&a).as_str()), ("https", "Copied “https”"));
        mouse(&mut a, MouseEventKind::Down(LEFT), link);
        mouse(&mut a, MouseEventKind::Drag(LEFT), (link.0 + 1, link.1));
        mouse(&mut a, MouseEventKind::Up(LEFT), (link.0 + 1, link.1));
        assert!(toast(&a).contains("not opened: https://kiln.example/a"), "{}", toast(&a));

        // Another message, or another pane, and it's gone.
        mouse(&mut a, MouseEventKind::Down(LEFT), from);
        mouse(&mut a, MouseEventKind::Drag(LEFT), (from.0 + 4, from.1));
        mouse(&mut a, MouseEventKind::Up(LEFT), (from.0 + 4, from.1));
        assert!(a.read.sel.is_some());
        press(&mut a, "tab");
        assert!(a.read.sel.is_none());
    }

    #[test]
    fn dragging_past_the_edge_scrolls() {
        let body: String = (1..=90).map(|i| format!("line {i}\n")).collect();
        let mut a = reading(&body, None);
        render_text(&mut a, 100, 40);
        let r = a.read.page.area;
        let from = find(&mut a, "line 1");
        mouse(&mut a, MouseEventKind::Down(LEFT), from);
        for _ in 0..5 {
            mouse(&mut a, MouseEventKind::Drag(LEFT), (r.x + 2, r.bottom()));
        }
        assert_eq!(a.reader_scroll, 5);
        // Held there, it goes on by itself, until the button comes up.
        std::thread::sleep(SCROLL_EVERY);
        a.tick();
        assert_eq!(a.reader_scroll, 6);
        a.tick();
        assert_eq!(a.reader_scroll, 6, "in its own time");
        render_text(&mut a, 100, 40);
        mouse(&mut a, MouseEventKind::Up(LEFT), (r.x + 2, r.bottom()));
        std::thread::sleep(SCROLL_EVERY);
        a.tick();
        assert_eq!(a.reader_scroll, 6);
        let copied = a.clip.text();
        assert!(copied.starts_with("line 1\nline 2\n") && copied.lines().count() > 10, "{copied}");
    }

    #[test]
    fn two_clicks_take_a_word_and_three_a_paragraph() {
        let url = format!("https://kiln.example/{}", "abcdefghij/".repeat(14));
        let body = format!("Your code is “482-913”.\nWrite to (ann@studio.example), or\n{url}.\nBye");
        let mut a = reading(&body, None);
        render_text(&mut a, 100, 40);
        for (at, want) in [("82-9", "482-913"), ("studio", "ann@studio.example"), ("code", "code")] {
            let at = find(&mut a, at);
            click(&mut a, at);
            assert_ne!(a.clip.text(), want);
            click(&mut a, at);
            assert_eq!(a.clip.text(), want);
            a.read.taps = None;
        }
        let at = find(&mut a, "code");
        for _ in 0..3 {
            click(&mut a, at);
        }
        assert_eq!(a.clip.text(), "Your code is “482-913”.");
        // An address cut to fit is still one word, from any of its rows.
        let page = &a.read.page;
        let row = (page.body..page.lines.len()).find(|&r| page.copies[r].join == Join::Word).unwrap();
        for at in [(row, 3), (row - 1, 30)] {
            let (from, to) = page.word_at(at).unwrap();
            assert_eq!(page.text(from, to), url);
        }
        assert_eq!(page.word_at((page.body, 4)), None, "between words");
        // The sender's address, in the header.
        let addr = a.store.messages[a.sel.unwrap()].from.addr.clone();
        let at = find(&mut a, &addr);
        a.read.taps = None;
        click(&mut a, at);
        click(&mut a, at);
        assert_eq!(a.clip.text(), addr);
    }

    #[test]
    fn by_keys_alone() {
        let mut a = reading("First line here\nSecond 漢字 here\nThird", None);
        render_text(&mut a, 100, 40);
        press(&mut a, "alt+6");
        assert!(toast(&a).contains("Alt+A starts"), "{}", toast(&a));
        // A cursor at the text; moving it selects nothing yet.
        press(&mut a, "alt+a");
        assert_eq!((a.focus, a.read.sel.unwrap().at.0), (Focus::Reader, a.read.page.body));
        assert!(render_text(&mut a, 100, 40).contains("Enter to select · Esc stops"));
        press(&mut a, "ctrl+right");
        press(&mut a, "right");
        assert!(a.read.sel.unwrap().range().is_none());
        // Enter starts and Enter copies, where Alt types letters.
        press(&mut a, "enter");
        press(&mut a, "down");
        press(&mut a, "left");
        press(&mut a, "right");
        assert!(render_text(&mut a, 100, 40).contains("Enter copies"));
        press(&mut a, "end");
        press(&mut a, "ctrl+left");
        press(&mut a, "left");
        press(&mut a, "left");
        press(&mut a, "enter");
        assert_eq!(a.clip.text(), "line here\nSecond 漢");
        assert!(a.read.sel.is_none() && a.focus == Focus::Reader);

        // Alt+A twice and Alt+6 do as well, and so does Shift alone.
        press(&mut a, "alt+a");
        press(&mut a, "alt+a");
        press(&mut a, "end");
        press(&mut a, "alt+6");
        assert_eq!(a.clip.text(), "First line here");
        press(&mut a, "alt+a");
        press(&mut a, "shift+right");
        press(&mut a, "shift+right");
        press(&mut a, "alt+6");
        assert_eq!(a.clip.text(), "Fi");
        // Ctrl+A is all of the text, not of the list.
        press(&mut a, "alt+a");
        press(&mut a, "ctrl+a");
        press(&mut a, "alt+6");
        assert_eq!(a.clip.text(), "First line here\nSecond 漢字 here\nThird");
        assert!(a.marked.is_empty());
        // Up from the text is the header; typing goes to the filter.
        press(&mut a, "alt+a");
        press(&mut a, "ctrl+home");
        press(&mut a, "shift+end");
        let sender = a.store.messages[a.sel.unwrap()].from.short().to_string();
        press(&mut a, "alt+6");
        assert!(a.clip.text().starts_with(&sender), "without the initials: {}", a.clip.text());
        press(&mut a, "alt+a");
        press(&mut a, "x");
        assert!(a.read.sel.is_none() && a.filter == "x");
        // What was copied here is pasted while writing.
        press(&mut a, "ctrl+n");
        a.compose.as_mut().unwrap().field = crate::compose::Field::Subject;
        a.clip.copy("from the message".into());
        press(&mut a, "ctrl+u");
        assert_eq!(a.compose.as_ref().unwrap().subject.text(), "from the message");
    }

    #[test]
    fn a_layout_that_changes_ends_it() {
        let mut a = reading(&"word ".repeat(80), None);
        render_text(&mut a, 100, 40);
        a.run(Action::SelectText);
        a.run(Action::SelectText);
        press(&mut a, "down");
        render_text(&mut a, 100, 40);
        assert!(a.read.sel.is_some(), "the same again");
        a.theme += 1;
        render_text(&mut a, 100, 40);
        assert!(a.read.sel.is_some(), "other colours, the same rows");
        render_text(&mut a, 70, 40);
        assert!(a.read.sel.is_none());
    }

    /// Anything, anywhere, in all the demo's mail.
    #[test]
    fn no_key_or_click_breaks_it() {
        use rand::{Rng, SeedableRng};
        let mut rng = rand::rngs::StdRng::seed_from_u64(5);
        let keys = [
            "left",
            "right",
            "up",
            "down",
            "home",
            "end",
            "pageup",
            "pagedown",
            "space",
            "enter",
            "alt+a",
            "alt+6",
            "ctrl+a",
            "ctrl+home",
            "ctrl+end",
            "ctrl+left",
            "ctrl+right",
            "shift+up",
            "shift+right",
            "ctrl+b",
            "ctrl+v",
            "esc",
        ];
        let mut a = crate::app::tests::app();
        let ids = a.msg_ids();
        for round in 0..4000 {
            let (w, h) = [(40, 10), (63, 20), (100, 40), (180, 50)][round / 40 % 4];
            if round % 40 == 0 {
                (a.overlay, a.compose) = (None, None);
                a.select_id(ids[rng.gen_range(0..ids.len())]);
                a.focus = Focus::Reader;
                render_text(&mut a, w, h);
            }
            if rng.gen_bool(0.6) {
                let k = Key::parse(keys[rng.gen_range(0..keys.len())]).unwrap();
                a.on_key(KeyEvent::new(k.code, k.mods));
            } else {
                let kind = [MouseEventKind::Down(LEFT), MouseEventKind::Drag(LEFT), MouseEventKind::Up(LEFT)];
                let r = a.hits.reader_area;
                let (column, row) = (rng.gen_range(0..w), rng.gen_range(r.y + 1..h));
                let kind = kind[rng.gen_range(0..3)];
                a.on_mouse(MouseEvent { kind, column, row, modifiers: KeyModifiers::empty() });
            }
            if rng.gen_bool(0.7) {
                render_text(&mut a, w, h);
            }
        }
    }
}
