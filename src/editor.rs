//! Modeless text editing: a one-line input and a soft-wrapping text area.
//! Keys follow macOS and readline habits (Ctrl+A/E, Ctrl+K, Alt+←/→).

use std::ops::Range;
use std::time::{Duration, Instant};

use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use unicode_width::UnicodeWidthChar;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Outcome {
    Edited,
    Moved,
    Ignored,
}

fn cw(c: char) -> usize {
    c.width().unwrap_or(0)
}

fn is_word(c: char) -> bool {
    c.is_alphanumeric() || c == '_'
}

fn word_left(chars: &[char], mut i: usize) -> usize {
    while i > 0 && !is_word(chars[i - 1]) {
        i -= 1;
    }
    while i > 0 && is_word(chars[i - 1]) {
        i -= 1;
    }
    i
}

fn word_right(chars: &[char], mut i: usize) -> usize {
    while i < chars.len() && !is_word(chars[i]) {
        i += 1;
    }
    while i < chars.len() && is_word(chars[i]) {
        i += 1;
    }
    i
}

fn mods(k: &KeyEvent) -> (bool, bool) {
    (k.modifiers.contains(KeyModifiers::CONTROL), k.modifiers.contains(KeyModifiers::ALT))
}

// ── one line ─────────────────────────────────────────────────────────────

#[derive(Clone, Debug, Default)]
pub struct LineInput {
    chars: Vec<char>,
    cursor: usize,
}

impl LineInput {
    pub fn new(s: &str) -> Self {
        let chars: Vec<char> = s.chars().collect();
        LineInput { cursor: chars.len(), chars }
    }

    pub fn text(&self) -> String {
        self.chars.iter().collect()
    }

    pub fn is_empty(&self) -> bool {
        self.chars.is_empty()
    }

    pub fn set(&mut self, s: &str) {
        *self = LineInput::new(s);
    }

    pub fn chars(&self) -> &[char] {
        &self.chars
    }

    pub fn cursor(&self) -> usize {
        self.cursor
    }

    pub fn set_cursor(&mut self, to: usize) {
        self.go(to);
    }

    /// Put other text in place of some, and the cursor after it.
    pub fn replace(&mut self, at: Range<usize>, with: &str) {
        if at.start <= at.end && at.end <= self.chars.len() {
            self.cut(at.start, at.end);
            self.cursor = at.start;
            self.insert_str(with);
        }
    }

    /// Display width of the text before the cursor.
    pub fn cursor_x(&self) -> usize {
        self.chars[..self.cursor].iter().map(|c| cw(*c)).sum()
    }

    pub fn insert_str(&mut self, s: &str) {
        for c in s.chars().filter(|c| !c.is_control()) {
            self.chars.insert(self.cursor, c);
            self.cursor += 1;
        }
    }

    pub fn handle(&mut self, k: &KeyEvent) -> Outcome {
        let (ctrl, alt) = mods(k);
        let len = self.chars.len();
        match k.code {
            KeyCode::Char(c) if !ctrl && !alt => {
                self.chars.insert(self.cursor, c);
                self.cursor += 1;
                Outcome::Edited
            }
            KeyCode::Char('a') if ctrl => self.go(0),
            KeyCode::Char('e') if ctrl => self.go(len),
            KeyCode::Char('u') if ctrl => self.cut(0, self.cursor),
            KeyCode::Char('k') if ctrl => self.cut(self.cursor, len),
            KeyCode::Char('w') if ctrl => self.cut(word_left(&self.chars, self.cursor), self.cursor),
            KeyCode::Char('h') if ctrl => self.cut(self.cursor.saturating_sub(1), self.cursor),
            KeyCode::Char('b') if alt => self.go(word_left(&self.chars, self.cursor)),
            KeyCode::Char('f') if alt => self.go(word_right(&self.chars, self.cursor)),
            KeyCode::Backspace if alt || ctrl => self.cut(word_left(&self.chars, self.cursor), self.cursor),
            KeyCode::Backspace => self.cut(self.cursor.saturating_sub(1), self.cursor),
            KeyCode::Delete => self.cut(self.cursor, (self.cursor + 1).min(len)),
            KeyCode::Left if alt || ctrl => self.go(word_left(&self.chars, self.cursor)),
            KeyCode::Right if alt || ctrl => self.go(word_right(&self.chars, self.cursor)),
            KeyCode::Left => self.go(self.cursor.saturating_sub(1)),
            KeyCode::Right => self.go((self.cursor + 1).min(len)),
            KeyCode::Home => self.go(0),
            KeyCode::End => self.go(len),
            _ => Outcome::Ignored,
        }
    }

    fn go(&mut self, to: usize) -> Outcome {
        self.cursor = to.min(self.chars.len());
        Outcome::Moved
    }

    fn cut(&mut self, from: usize, to: usize) -> Outcome {
        if from >= to {
            return Outcome::Moved;
        }
        self.chars.drain(from..to);
        self.cursor = from;
        Outcome::Edited
    }
}

// ── many lines ───────────────────────────────────────────────────────────

/// A soft-wrapped piece of one logical line: chars `start..end` of `row`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Seg {
    pub row: usize,
    pub start: usize,
    pub end: usize,
}

#[derive(Clone, Debug)]
struct Snap {
    lines: Vec<Vec<char>>,
    row: usize,
    col: usize,
}

#[derive(Clone, Debug)]
pub struct TextArea {
    lines: Vec<Vec<char>>,
    row: usize,
    col: usize,
    goal: Option<usize>,
    pub scroll: usize,
    /// Set by the renderer each frame.
    pub width: usize,
    pub height: usize,
    undo: Vec<Snap>,
    last_edit: Option<(Instant, bool)>,
}

impl TextArea {
    pub fn new(text: &str) -> Self {
        let lines: Vec<Vec<char>> = text.split('\n').map(|l| l.chars().collect()).collect();
        TextArea {
            lines,
            row: 0,
            col: 0,
            goal: None,
            scroll: 0,
            width: 72,
            height: 10,
            undo: Vec::new(),
            last_edit: None,
        }
    }

    pub fn text(&self) -> String {
        self.lines.iter().map(|l| l.iter().collect::<String>()).collect::<Vec<_>>().join("\n")
    }

    pub fn set_cursor(&mut self, row: usize, col: usize) {
        self.row = row.min(self.lines.len() - 1);
        self.col = col.min(self.lines[self.row].len());
        self.goal = None;
    }

    pub fn lines(&self) -> &[Vec<char>] {
        &self.lines
    }

    pub fn cursor(&self) -> (usize, usize) {
        (self.row, self.col)
    }

    /// Put other text in place of some of a line, as one undo step, and the
    /// cursor after it.
    pub fn replace(&mut self, row: usize, at: Range<usize>, with: &str) {
        if at.start > at.end || self.lines.get(row).is_none_or(|l| at.end > l.len()) {
            return;
        }
        self.last_edit = None;
        self.snapshot(false);
        self.last_edit = None;
        let new: Vec<char> = with.chars().filter(|c| !c.is_control()).collect();
        self.set_cursor(row, 0);
        self.col = at.start + new.len();
        self.lines[row].splice(at, new);
    }

    pub fn line(&self, row: usize) -> String {
        self.lines.get(row).map(|l| l.iter().collect()).unwrap_or_default()
    }

    fn snapshot(&mut self, deleting: bool) {
        let now = Instant::now();
        let fresh = match self.last_edit {
            Some((t, kind)) => kind != deleting || now.duration_since(t) > Duration::from_millis(900),
            None => true,
        };
        if fresh {
            self.undo.push(Snap { lines: self.lines.clone(), row: self.row, col: self.col });
            if self.undo.len() > 300 {
                self.undo.remove(0);
            }
        }
        self.last_edit = Some((now, deleting));
    }

    pub fn undo(&mut self) -> bool {
        match self.undo.pop() {
            Some(s) => {
                self.lines = s.lines;
                self.row = s.row;
                self.col = s.col;
                self.last_edit = None;
                true
            }
            None => false,
        }
    }

    pub fn insert_str(&mut self, s: &str) {
        self.snapshot(false);
        self.last_edit = None; // a paste is its own undo step
        for c in s.chars() {
            match c {
                '\n' => self.split_line(),
                '\r' => {}
                '\t' => {
                    for _ in 0..4 {
                        self.put(' ');
                    }
                }
                c if !c.is_control() => self.put(c),
                _ => {}
            }
        }
    }

    fn put(&mut self, c: char) {
        self.lines[self.row].insert(self.col, c);
        self.col += 1;
    }

    fn split_line(&mut self) {
        let rest = self.lines[self.row].split_off(self.col);
        self.lines.insert(self.row + 1, rest);
        self.row += 1;
        self.col = 0;
    }

    pub fn handle(&mut self, k: &KeyEvent) -> Outcome {
        let (ctrl, alt) = mods(k);
        let out = match k.code {
            KeyCode::Char(c) if !ctrl && !alt => {
                self.snapshot(false);
                self.put(c);
                Outcome::Edited
            }
            KeyCode::Enter if !ctrl => {
                // A new line is its own undo step, and so is what follows it.
                self.last_edit = None;
                self.snapshot(false);
                self.last_edit = None;
                self.split_line();
                Outcome::Edited
            }
            KeyCode::Char('z') if ctrl => {
                if self.undo() {
                    Outcome::Edited
                } else {
                    Outcome::Moved
                }
            }
            KeyCode::Char('a') if ctrl => self.go(self.row, 0),
            KeyCode::Char('e') if ctrl => self.go(self.row, self.lines[self.row].len()),
            KeyCode::Char('k') if ctrl => self.kill_right(),
            KeyCode::Char('u') if ctrl => self.cut_in_line(0, self.col),
            KeyCode::Char('d') if ctrl => self.delete_forward(),
            KeyCode::Char('h') if ctrl => self.backspace(),
            KeyCode::Char('w') if ctrl => self.cut_in_line(word_left(&self.lines[self.row], self.col), self.col),
            KeyCode::Char('b') if alt => self.go(self.row, word_left(&self.lines[self.row], self.col)),
            KeyCode::Char('f') if alt => self.go(self.row, word_right(&self.lines[self.row], self.col)),
            KeyCode::Backspace if alt || ctrl => {
                if self.col == 0 {
                    self.backspace()
                } else {
                    self.cut_in_line(word_left(&self.lines[self.row], self.col), self.col)
                }
            }
            KeyCode::Backspace => self.backspace(),
            KeyCode::Delete => self.delete_forward(),
            KeyCode::Left if alt || ctrl => {
                if self.col == 0 && self.row > 0 {
                    self.go(self.row - 1, self.lines[self.row - 1].len())
                } else {
                    self.go(self.row, word_left(&self.lines[self.row], self.col))
                }
            }
            KeyCode::Right if alt || ctrl => {
                if self.col == self.lines[self.row].len() && self.row + 1 < self.lines.len() {
                    self.go(self.row + 1, 0)
                } else {
                    self.go(self.row, word_right(&self.lines[self.row], self.col))
                }
            }
            KeyCode::Left => {
                if self.col > 0 {
                    self.go(self.row, self.col - 1)
                } else if self.row > 0 {
                    self.go(self.row - 1, self.lines[self.row - 1].len())
                } else {
                    Outcome::Moved
                }
            }
            KeyCode::Right => {
                if self.col < self.lines[self.row].len() {
                    self.go(self.row, self.col + 1)
                } else if self.row + 1 < self.lines.len() {
                    self.go(self.row + 1, 0)
                } else {
                    Outcome::Moved
                }
            }
            KeyCode::Up => self.vertical(-1),
            KeyCode::Down => self.vertical(1),
            KeyCode::PageUp => self.vertical(-(self.height.max(2) as isize - 1)),
            KeyCode::PageDown => self.vertical(self.height.max(2) as isize - 1),
            KeyCode::Home if ctrl => self.go(0, 0),
            KeyCode::End if ctrl => {
                let last = self.lines.len() - 1;
                self.go(last, self.lines[last].len())
            }
            KeyCode::Home => {
                let seg = self.segs()[self.cursor_vrow()];
                self.go(seg.row, seg.start)
            }
            KeyCode::End => {
                let segs = self.segs();
                let v = self.cursor_vrow();
                let seg = segs[v];
                let last_of_row = segs.get(v + 1).is_none_or(|n| n.row != seg.row);
                let end = if last_of_row { seg.end } else { seg.end.saturating_sub(1) };
                self.go(seg.row, end)
            }
            _ => Outcome::Ignored,
        };
        if !matches!(k.code, KeyCode::Up | KeyCode::Down | KeyCode::PageUp | KeyCode::PageDown) {
            self.goal = None;
        }
        out
    }

    fn go(&mut self, row: usize, col: usize) -> Outcome {
        self.row = row;
        self.col = col.min(self.lines[row].len());
        Outcome::Moved
    }

    fn backspace(&mut self) -> Outcome {
        if self.col > 0 {
            self.snapshot(true);
            self.col -= 1;
            self.lines[self.row].remove(self.col);
            Outcome::Edited
        } else if self.row > 0 {
            self.snapshot(true);
            let line = self.lines.remove(self.row);
            self.row -= 1;
            self.col = self.lines[self.row].len();
            self.lines[self.row].extend(line);
            Outcome::Edited
        } else {
            Outcome::Moved
        }
    }

    fn delete_forward(&mut self) -> Outcome {
        if self.col < self.lines[self.row].len() {
            self.snapshot(true);
            self.lines[self.row].remove(self.col);
            Outcome::Edited
        } else if self.row + 1 < self.lines.len() {
            self.snapshot(true);
            let next = self.lines.remove(self.row + 1);
            self.lines[self.row].extend(next);
            Outcome::Edited
        } else {
            Outcome::Moved
        }
    }

    fn kill_right(&mut self) -> Outcome {
        if self.col == self.lines[self.row].len() {
            return self.delete_forward();
        }
        let len = self.lines[self.row].len();
        self.cut_in_line(self.col, len)
    }

    fn cut_in_line(&mut self, from: usize, to: usize) -> Outcome {
        if from >= to {
            return Outcome::Moved;
        }
        self.snapshot(true);
        self.last_edit = None;
        self.lines[self.row].drain(from..to);
        self.col = from;
        Outcome::Edited
    }

    // ── soft wrap ───────────────────────────────────────────────────────

    pub fn segs(&self) -> Vec<Seg> {
        let width = self.width.max(4);
        let mut out = Vec::new();
        for (row, line) in self.lines.iter().enumerate() {
            if line.is_empty() {
                out.push(Seg { row, start: 0, end: 0 });
                continue;
            }
            let mut start = 0;
            while start < line.len() {
                let mut w = 0;
                let mut end = start;
                while end < line.len() && w + cw(line[end]) <= width {
                    w += cw(line[end]);
                    end += 1;
                }
                if end < line.len() {
                    // Break after the last space, if there is one.
                    if let Some(sp) = (start..end).rev().find(|&i| line[i] == ' ')
                        && sp + 1 > start
                    {
                        end = sp + 1;
                    }
                    if end == start {
                        end = start + 1;
                    }
                }
                out.push(Seg { row, start, end });
                start = end;
            }
        }
        out
    }

    fn vrow_of(&self, segs: &[Seg], row: usize, col: usize) -> usize {
        let mut found = 0;
        for (i, s) in segs.iter().enumerate() {
            if s.row != row {
                continue;
            }
            found = i;
            let last = segs.get(i + 1).is_none_or(|n| n.row != row);
            if col < s.end || (last && col <= s.end) {
                return i;
            }
        }
        found
    }

    pub fn cursor_vrow(&self) -> usize {
        self.vrow_of(&self.segs(), self.row, self.col)
    }

    /// Cursor position as (visual row, display column).
    pub fn cursor_visual(&self) -> (usize, usize) {
        let segs = self.segs();
        let v = self.vrow_of(&segs, self.row, self.col);
        let s = segs[v];
        let x = self.lines[s.row][s.start..self.col.max(s.start)].iter().map(|c| cw(*c)).sum();
        (v, x)
    }

    fn vertical(&mut self, delta: isize) -> Outcome {
        let segs = self.segs();
        let (v, x) = {
            let v = self.vrow_of(&segs, self.row, self.col);
            let s = segs[v];
            (v, self.lines[s.row][s.start..self.col.max(s.start)].iter().map(|c| cw(*c)).sum::<usize>())
        };
        let goal = *self.goal.get_or_insert(x);
        let target = (v as isize + delta).clamp(0, segs.len() as isize - 1) as usize;
        if target == v {
            if delta < 0 {
                self.col = 0;
            } else {
                self.col = self.lines[self.row].len();
            }
            return Outcome::Moved;
        }
        let s = segs[target];
        let last_of_row = segs.get(target + 1).is_none_or(|n| n.row != s.row);
        let max = if last_of_row { s.end } else { s.end.saturating_sub(1).max(s.start) };
        let mut col = s.start;
        let mut w = 0;
        while col < max && w + cw(self.lines[s.row][col]) <= goal {
            w += cw(self.lines[s.row][col]);
            col += 1;
        }
        self.row = s.row;
        self.col = col;
        Outcome::Moved
    }

    /// Text of a visual segment.
    pub fn seg_text(&self, s: Seg) -> String {
        self.lines[s.row][s.start..s.end].iter().collect()
    }

    pub fn ensure_visible(&mut self) {
        let (v, _) = self.cursor_visual();
        let h = self.height.max(1);
        if v < self.scroll {
            self.scroll = v;
        } else if v >= self.scroll + h {
            self.scroll = v + 1 - h;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key(code: KeyCode) -> KeyEvent {
        KeyEvent::new(code, KeyModifiers::empty())
    }

    #[test]
    fn typing_and_undo() {
        let mut t = TextArea::new("");
        for c in "hello world".chars() {
            t.handle(&key(KeyCode::Char(c)));
        }
        t.handle(&key(KeyCode::Enter));
        t.handle(&key(KeyCode::Char('x')));
        assert_eq!(t.text(), "hello world\nx");
        t.undo();
        t.undo();
        assert_eq!(t.text(), "hello world");
    }

    #[test]
    fn wraps_at_spaces_and_moves_visually() {
        let mut t = TextArea::new("the quick brown fox jumps over the lazy dog");
        t.width = 16;
        let segs = t.segs();
        assert!(segs.len() >= 3);
        assert!(segs.iter().all(|s| t.seg_text(*s).chars().count() <= 16));
        t.set_cursor(0, 2);
        t.handle(&key(KeyCode::Down));
        let (v, x) = t.cursor_visual();
        assert_eq!((v, x), (1, 2));
    }

    #[test]
    fn replacing_a_word_is_one_undo_step() {
        let mut t = TextArea::new("one\nI recieve it");
        t.set_cursor(1, 12);
        t.handle(&key(KeyCode::Char('!')));
        t.replace(1, 2..9, "receive");
        assert_eq!((t.line(1).as_str(), t.cursor()), ("I receive it!", (1, 9)));
        t.handle(&key(KeyCode::Char('d')));
        t.undo();
        assert_eq!(t.line(1), "I receive it!", "what's typed next is another step");
        t.undo();
        assert_eq!((t.line(1).as_str(), t.cursor()), ("I recieve it!", (1, 13)));
        // Places that aren't there change nothing.
        t.replace(1, 5..99, "x");
        t.replace(9, 0..1, "x");
        assert_eq!(t.text(), "one\nI recieve it!");
        let mut l = LineInput::new("Teh plan");
        l.replace(0..3, "The");
        assert_eq!((l.text().as_str(), l.cursor()), ("The plan", 3));
    }

    #[test]
    fn line_input_words() {
        let mut l = LineInput::new("Ada Lindqvist, Jo");
        l.handle(&KeyEvent::new(KeyCode::Char('w'), KeyModifiers::CONTROL));
        assert_eq!(l.text(), "Ada Lindqvist, ");
    }
}
