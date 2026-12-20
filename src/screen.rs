//! Getting each cell to the terminal in the column it belongs in.
//!
//! Terminals don't agree on how wide some characters are. Apple's Terminal
//! gives a zero-width joiner a column, an emoji with a skin tone four, and a
//! family of four eleven. Cells that follow each other are sent as one run
//! of text, so a character drawn wider than expected pushes the rest of its
//! row along, and the end of it onto the row below. Here the cursor is put
//! back in its place after any character that could be, what it may have
//! covered is sent again, and what's invisible isn't sent at all.

use std::io::{self, Write};

use ratatui::backend::{Backend, ClearType, CrosstermBackend, WindowSize};
use ratatui::buffer::{Buffer, Cell};
use ratatui::layout::{Position, Size};
use unicode_width::UnicodeWidthChar;

use crate::ui::fmt;

pub struct Screen<W: Write> {
    out: CrosstermBackend<W>,
    /// What each row shows, to send again what a wide character covers.
    shown: Vec<Vec<Cell>>,
    /// Which of those are still to be sent.
    due: Vec<Vec<bool>>,
    /// How wide a row is, as of the last time the size was asked for: before
    /// every frame.
    width: std::cell::Cell<u16>,
}

impl<W: Write> Screen<W> {
    pub fn new(out: W) -> Self {
        Screen { out: CrosstermBackend::new(out), shown: Vec::new(), due: Vec::new(), width: Default::default() }
    }

    fn forget(&mut self) {
        self.shown.clear();
        self.due.clear();
    }

    fn keep(&mut self, x: usize, y: usize, cell: &Cell) {
        if self.shown.len() <= y {
            self.shown.resize(y + 1, Vec::new());
            self.due.resize(y + 1, Vec::new());
        }
        if self.shown[y].len() <= x {
            self.shown[y].resize(x + 1, Cell::EMPTY);
            self.due[y].resize(x + 1, false);
        }
        self.shown[y][x] = cell.clone();
        self.due[y][x] = true;
    }
}

impl<W: Write> Backend for Screen<W> {
    type Error = io::Error;

    fn draw<'a, I>(&mut self, content: I) -> io::Result<()>
    where
        I: Iterator<Item = (u16, u16, &'a Cell)>,
    {
        let (mut top, mut bottom) = (usize::MAX, 0);
        for (x, y, cell) in content {
            self.keep(x as usize, y as usize, cell);
            (top, bottom) = (top.min(y as usize), bottom.max(y as usize + 1));
        }
        // Blanks on a fresh screen are never sent, but they can be covered.
        let width = self.width.get() as usize;
        for y in top..bottom {
            if self.shown[y].len() < width {
                self.shown[y].resize(width, Cell::EMPTY);
                self.due[y].resize(width, false);
            }
        }
        // Each call to the backend's own draw begins by placing the cursor.
        let mut run: Vec<(u16, u16, &Cell)> = Vec::new();
        for y in top..bottom {
            let (row, due) = (&self.shown[y], &mut self.due[y]);
            let mut x = 0;
            while x < row.len() {
                if !std::mem::take(&mut due[x]) {
                    x += 1;
                    continue;
                }
                let cell = &row[x];
                let at = (x as u16, y as u16, cell);
                // A picture is one cell with the whole of it, as escape codes.
                if cell.symbol().contains('\x1b') {
                    run.push(at);
                    self.out.draw(run.drain(..))?;
                    x += 1;
                    continue;
                }
                let next = x + fmt::width(cell.symbol()).max(1);
                due[x..next.min(row.len())].fill(false);
                if sure(cell.symbol()) {
                    run.push(at);
                } else {
                    self.out.draw(run.drain(..))?;
                    if next > x + 1 {
                        // Drawn narrower, it would leave what was beside it.
                        let mut blank = Cell::new(" ");
                        blank.set_style(cell.style());
                        self.out.draw((x..next).map(|x| (x as u16, y as u16, &blank)))?;
                    }
                    let mut covered = (x + reach(cell.symbol())).min(row.len());
                    if covered == next + 1 && row[next].symbol() == " " {
                        // Over a blank there's room for it, if it's wider. One
                        // sent after it would take half of it away.
                        self.out.draw(std::iter::once((next as u16, y as u16, &row[next])))?;
                        due[next] = false;
                        covered = next;
                    }
                    self.out.draw(std::iter::once(at))?;
                    if next < covered {
                        due[next..covered].fill(true);
                    }
                }
                x = next;
            }
        }
        self.out.draw(run.into_iter())
    }

    fn hide_cursor(&mut self) -> io::Result<()> {
        self.out.hide_cursor()
    }

    fn show_cursor(&mut self) -> io::Result<()> {
        self.out.show_cursor()
    }

    fn get_cursor_position(&mut self) -> io::Result<Position> {
        self.out.get_cursor_position()
    }

    fn set_cursor_position<P: Into<Position>>(&mut self, position: P) -> io::Result<()> {
        self.out.set_cursor_position(position)
    }

    fn clear(&mut self) -> io::Result<()> {
        self.forget();
        self.out.clear()
    }

    fn clear_region(&mut self, clear_type: ClearType) -> io::Result<()> {
        self.forget();
        self.out.clear_region(clear_type)
    }

    fn size(&self) -> io::Result<Size> {
        let size = self.out.size()?;
        self.width.set(size.width);
        Ok(size)
    }

    fn window_size(&mut self) -> io::Result<WindowSize> {
        self.out.window_size()
    }

    fn flush(&mut self) -> io::Result<()> {
        Backend::flush(&mut self.out)
    }
}

/// Every terminal gives this the same width: one character of the usual
/// alphabets, punctuation and line drawing.
fn sure(symbol: &str) -> bool {
    let mut chars = symbol.chars();
    let (Some(c), None) = (chars.next(), chars.next()) else { return false };
    matches!(c,
        ' '..='~'
        | '\u{a0}'..='\u{ac}'
        | '\u{ae}'..='\u{2ff}'
        | '\u{370}'..='\u{482}'
        | '\u{48a}'..='\u{52f}'
        | '\u{2010}'..='\u{2027}'
        | '\u{2500}'..='\u{259f}'
        | '\u{3041}'..='\u{3096}'
        | '\u{30a1}'..='\u{30fa}'
        | '\u{4e00}'..='\u{9fff}'
        | '\u{ac00}'..='\u{d7a3}')
}

/// The most columns a terminal could give this: one that knows nothing of
/// characters joining draws each of them, the invisible ones too.
fn reach(symbol: &str) -> usize {
    symbol.chars().map(|c| c.width().unwrap_or(1).max(1)).sum::<usize>().max(2)
}

/// Take out what can't be seen: characters a sender could use to make text
/// read other than it is (a right-to-left override turns "fdp.exe" around),
/// and the ones newsletters pad their previews with, which some terminals
/// give a column each.
pub fn tidy(buf: &mut Buffer) {
    for cell in buf.content.iter_mut() {
        let symbol = cell.symbol();
        if symbol.len() > 1
            && !symbol.contains('\x1b')
            && let Some(kept) = visible(symbol)
        {
            cell.set_symbol(if kept.is_empty() { " " } else { &kept });
        }
    }
}

/// A cell's text without what can't be seen, if there's any of that in it.
pub fn visible(symbol: &str) -> Option<String> {
    let first = symbol.chars().next()?;
    // The flags of Scotland and others are spelt out in invisible letters.
    let flag = first == '\u{1f3f4}';
    let emoji = fmt::width(symbol) == 2;
    let hidden = |c: char| match c {
        '\u{ad}'
        | '\u{34f}'
        | '\u{61c}'
        | '\u{180b}'..='\u{180f}'
        | '\u{200b}'
        | '\u{200e}'
        | '\u{200f}'
        | '\u{202a}'..='\u{202e}'
        | '\u{2060}'..='\u{206f}'
        | '\u{feff}' => true,
        // Asks for the emoji of a character that has none.
        '\u{fe0f}' => !emoji,
        '\u{e0000}'..='\u{e0fff}' => !flag,
        _ => false,
    };
    let mut kept: String = symbol.chars().filter(|&c| !hidden(c)).collect();
    // Joiners inside an emoji (👩‍👩‍👧) hold it together, and after a letter of
    // Persian or Hindi they shape it. At the end of anything else they do
    // nothing.
    if !(first >= '\u{590}' && first.is_alphabetic()) {
        kept.truncate(kept.trim_end_matches(['\u{200c}', '\u{200d}']).len());
    }
    (kept != symbol).then_some(kept)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::{App, Focus};
    use ratatui::layout::Rect;
    use ratatui::{Terminal, TerminalOptions, Viewport};
    use std::{cell::RefCell, rc::Rc};

    const W: usize = 130;
    const H: usize = 40;

    #[derive(Clone, Default)]
    struct Wire(Rc<RefCell<Vec<u8>>>);

    impl Write for Wire {
        fn write(&mut self, b: &[u8]) -> io::Result<usize> {
            self.0.borrow_mut().write(b)
        }
        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    /// A terminal that measures as Apple's does (Terminal 488): character by
    /// character, with a column for most of the invisible ones. And as tmux
    /// does, it gives ✌ two.
    struct Glass {
        cells: Vec<Vec<String>>,
        x: usize,
        y: usize,
        wraps: bool,
    }

    impl Glass {
        fn new(wraps: bool) -> Glass {
            Glass { cells: vec![vec![" ".into(); W]; H], x: 0, y: 0, wraps }
        }

        fn wide(c: char) -> usize {
            match c {
                '\u{300}'..='\u{36f}' | '\u{fe00}'..='\u{fe0f}' => 0,
                '✌' => 2,
                c => c.width().unwrap_or(0).max(1),
            }
        }

        fn put(&mut self, x: usize, s: &str) {
            let row = &mut self.cells[self.y];
            // Half of a wide character can't stay.
            if row[x].is_empty() && x > 0 {
                row[x - 1] = " ".into();
            }
            if x + 1 < W && row[x + 1].is_empty() {
                row[x + 1] = " ".into();
            }
            row[x] = s.into();
        }

        fn take(&mut self, text: &str) {
            let mut chars = text.chars();
            while let Some(c) = chars.next() {
                if c == '\x1b' {
                    let code: String = chars.by_ref().skip(1).take_while_inclusive();
                    if let Some(at) = code.strip_suffix('H') {
                        let mut n = at.split(';').map(|n| n.parse::<usize>().unwrap() - 1);
                        (self.y, self.x) = (n.next().unwrap(), n.next().unwrap());
                    }
                    continue;
                }
                let w = Glass::wide(c);
                if w == 0 {
                    continue;
                }
                if self.x + w > W {
                    if self.wraps {
                        (self.x, self.y) = (0, (self.y + 1).min(H - 1));
                    } else {
                        self.x = W - w;
                    }
                }
                self.put(self.x, &c.to_string());
                if w == 2 {
                    self.put(self.x + 1, " ");
                    self.cells[self.y][self.x] = c.to_string();
                    self.cells[self.y][self.x + 1] = String::new();
                }
                self.x += w;
            }
        }
    }

    trait UpToFinal {
        fn take_while_inclusive(self) -> String;
    }

    impl<I: Iterator<Item = char>> UpToFinal for I {
        fn take_while_inclusive(self) -> String {
            let mut out = String::new();
            for c in self {
                out.push(c);
                if c.is_ascii_alphabetic() {
                    break;
                }
            }
            out
        }
    }

    /// The demo, with mail whose subjects and previews are hard to measure.
    fn odd_mail() -> App {
        let mut app = crate::app::tests::app();
        let padding = " \u{34f} \u{200c}\u{200d}\u{202f}\u{200e}\u{ad}\u{feff}".repeat(30);
        let odd = [
            ("Your order has shipped".to_string(), padding.clone()),
            ("👍🏽👍🏽👍🏽 Well done ✌️".into(), "The 👨‍👩‍👧‍👦 family, the 👩🏽‍💻 coder and the ❤️ heart".into()),
            (
                format!("Sale{padding}"),
                "می\u{200c}خواهم 🏴\u{e0067}\u{e0062}\u{e0073}\u{e0063}\u{e0074}\u{e007f} 1️⃣ 🇫🇷".into(),
            ),
            ("日本語の件名と全角文字のテスト".into(), "Plain words, for something ordinary between them".into()),
            ("An ordinary subject".into(), "👨‍👩‍👧‍👦".repeat(30)),
        ];
        for (i, m) in app.store.messages.iter_mut().enumerate() {
            // So that folders don't all show the same in a row.
            let (subject, body) = &odd[(i * 7 + i / 3) % odd.len()];
            m.subject = subject.clone();
            m.body = body.clone();
        }
        app.rebuild();
        app
    }

    /// Walk the folders down and up again, and count the cells that aren't
    /// what was drawn, leaving out the characters that are hard to measure.
    fn astray<B: Backend>(backend: B, wire: Wire, mut glass: Glass) -> (usize, String) {
        let area = Rect::new(0, 0, W as u16, H as u16);
        let mut t = Terminal::with_options(backend, TerminalOptions { viewport: Viewport::Fixed(area) }).ok().unwrap();
        let mut app = odd_mail();
        app.focus = Focus::Sidebar;
        let (mut wrong, mut first) = (0, String::new());
        for key in std::iter::repeat_n("down", 30).chain(std::iter::repeat_n("up", 30)) {
            let k = crate::keys::Key::parse(key).unwrap();
            app.on_key(ratatui::crossterm::event::KeyEvent::new(k.code, k.mods));
            let want = t.draw(|f| crate::ui::draw(f, &mut app)).ok().unwrap().buffer.clone();
            let sent = std::mem::take(&mut *wire.0.borrow_mut());
            glass.take(std::str::from_utf8(&sent).unwrap());
            for y in 0..H {
                let mut x = 0;
                while x < W {
                    let symbol = want[(x as u16, y as u16)].symbol();
                    let there = glass.cells[y][x].as_str();
                    // A wide character may lie over a blank.
                    if sure(symbol) && there != symbol && !(there.is_empty() && symbol == " ") {
                        wrong += 1;
                        if first.is_empty() {
                            first = format!(
                                "{key}: row {y} column {x} is {:?}, not {symbol:?}\n{}",
                                glass.cells[y][x],
                                glass.cells[y].concat()
                            );
                        }
                    }
                    x += fmt::width(symbol).max(1);
                }
            }
        }
        (wrong, first)
    }

    #[test]
    fn rows_stay_in_their_columns_whatever_the_terminal_measures() {
        // ratatui's own way, on a terminal like this: rows run into others.
        let wire = Wire::default();
        assert!(astray(CrosstermBackend::new(wire.clone()), wire, Glass::new(true)).0 > 100);
        let wire = Wire::default();
        let (wrong, first) = astray(Screen::new(wire.clone()), wire, Glass::new(false));
        assert_eq!(wrong, 0, "{first}");
    }

    #[test]
    fn a_character_wider_than_expected_keeps_its_place() {
        let wire = Wire::default();
        let mut glass = Glass::new(false);
        let options = TerminalOptions { viewport: Viewport::Fixed(Rect::new(0, 0, 20, 1)) };
        let screen = Screen::new(wire.clone());
        screen.width.set(20);
        let mut t = Terminal::with_options(screen, options).unwrap();
        for (line, seen) in [
            ("✌ peace ✌", "✌peace ✌"),
            ("✌ PEACE ✌", "✌PEACE ✌"),
            // With no room for the rest of it, the words win.
            ("a✌b 👨‍👩‍👧‍👦 c", "a b 👨 c"),
            ("plain", "plain"),
        ] {
            t.draw(|f| {
                f.buffer_mut().set_string(0, 0, line, ratatui::style::Style::new());
            })
            .unwrap();
            let sent = std::mem::take(&mut *wire.0.borrow_mut());
            glass.take(std::str::from_utf8(&sent).unwrap());
            assert_eq!(glass.cells[0].concat().trim_end(), seen);
        }
    }

    #[test]
    fn only_what_shows_is_sent() {
        let kept = |s: &str| visible(s).unwrap_or_else(|| s.to_string());
        for padding in [" \u{200c}\u{200d}", "a\u{34f}", "\u{202f}\u{200c}\u{feff}", "x\u{fe0f}", "e\u{301}\u{200d}"] {
            let out = kept(padding);
            assert!(!out.contains(['\u{200c}', '\u{200d}', '\u{34f}', '\u{feff}', '\u{fe0f}']), "{padding:?}: {out:?}");
            assert!(padding.starts_with(&out) && !out.is_empty());
        }
        assert_eq!(kept("\u{202e}"), "");
        for whole in ["👨‍👩‍👧‍👦", "👩🏽‍💻", "❤️", "1️⃣", "🏴\u{e0067}\u{e0062}\u{e007f}", "ی\u{200c}", "é", "e\u{301}", "李"]
        {
            assert_eq!(visible(whole), None, "{whole}");
        }
    }
}
