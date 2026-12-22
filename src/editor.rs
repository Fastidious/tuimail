//! Modeless text editing: a one-line input and a soft-wrapping text area.
//! Keys follow macOS and readline habits (Ctrl+A/E, Ctrl+K, Alt+←/→).

use std::ops::Range;
use std::time::{Duration, Instant};

use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use unicode_width::UnicodeWidthChar;

use crate::flowed;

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

pub(crate) fn word_left(chars: &[char], mut i: usize) -> usize {
    while i > 0 && !is_word(chars[i - 1]) {
        i -= 1;
    }
    while i > 0 && is_word(chars[i - 1]) {
        i -= 1;
    }
    i
}

pub(crate) fn word_right(chars: &[char], mut i: usize) -> usize {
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

/// The character of `line`, from `start` on, at a display column; past the
/// end, the end.
fn char_at(line: &[char], start: usize, x: usize) -> usize {
    let mut w = 0;
    let before = |c: &&char| {
        w += cw(**c);
        w <= x
    };
    start + line[start..].iter().take_while(before).count()
}

// ── selecting ────────────────────────────────────────────────────────────

/// A row, and a character in it. A one-line input has only row 0.
pub type Place = (usize, usize);

/// Where a selection starts. It goes from there to the cursor, and any
/// change to the text ends it.
#[derive(Clone, Copy, Debug)]
pub struct Mark {
    at: Place,
    /// Every key that moves extends it, not only the ones with Shift.
    held: bool,
}

/// Selecting, cutting and pasting, the same in one line and in many. Keys
/// come in by `key`; `handle` alone knows nothing of selections, for the
/// forms that don't show them.
pub trait Select {
    fn place(&self) -> Place;
    /// Move the cursor and leave the mark where it is.
    fn move_to(&mut self, to: Place);
    fn mark(&self) -> Option<Mark>;
    fn set_mark(&mut self, mark: Option<Mark>);
    fn between(&self, r: Range<Place>) -> String;
    /// Take text out, as an undo step of its own where there is undo.
    fn remove(&mut self, r: Range<Place>);
    /// From the cursor to the end of its line, or the line break if it's
    /// there already.
    fn rest_of_line(&self) -> Option<Range<Place>>;
    fn insert(&mut self, s: &str);
    fn edit(&mut self, k: &KeyEvent) -> Outcome;
    /// How many steps can be undone, and going back to that many: what came
    /// after belongs to the last of them.
    fn steps(&self) -> usize {
        0
    }
    fn join_steps(&mut self, _to: usize) {}

    /// What's selected, first place first.
    fn selection(&self) -> Option<Range<Place>> {
        let (a, b) = (self.mark()?.at, self.place());
        (a != b).then(|| a.min(b)..a.max(b))
    }

    /// Whether a selection was started that plain movement extends.
    fn held(&self) -> bool {
        self.mark().is_some_and(|m| m.held)
    }

    /// Start selecting at the cursor, or drop what's selected.
    fn toggle_mark(&mut self) {
        let on = self.held() || self.selection().is_some();
        self.set_mark((!on).then(|| Mark { at: self.place(), held: true }));
    }

    /// Select from one place to another, where the cursor goes.
    fn select(&mut self, from: Place, to: Place) {
        self.move_to(from);
        self.set_mark(Some(Mark { at: self.place(), held: false }));
        self.move_to(to);
    }

    /// Take out what's selected, or the rest of the line.
    fn cut(&mut self) -> Option<String> {
        let r = self.selection().or_else(|| self.rest_of_line())?;
        let text = self.between(r.clone());
        self.remove(r);
        Some(text)
    }

    /// Put text in, in place of what's selected.
    fn paste(&mut self, text: &str) {
        match self.selection() {
            Some(r) => {
                self.remove(r);
                let n = self.steps();
                self.insert(text);
                self.join_steps(n);
            }
            None => self.insert(text),
        }
    }

    fn key(&mut self, k: &KeyEvent) -> Outcome {
        let (ctrl, alt) = mods(k);
        let moves = match k.code {
            KeyCode::Left | KeyCode::Right | KeyCode::Up | KeyCode::Down => true,
            KeyCode::Home | KeyCode::End | KeyCode::PageUp | KeyCode::PageDown => true,
            KeyCode::Char('a' | 'e') => ctrl,
            KeyCode::Char('b' | 'f') => alt,
            _ => false,
        };
        if moves {
            if k.modifiers.contains(KeyModifiers::SHIFT) || self.held() {
                if self.mark().is_none() {
                    self.set_mark(Some(Mark { at: self.place(), held: false }));
                }
                return self.edit(k);
            }
            let selected = self.selection();
            self.set_mark(None);
            // ← and → go to the ends of what was selected.
            let end = match (k.code, selected) {
                (KeyCode::Left, Some(r)) if !ctrl && !alt => r.start,
                (KeyCode::Right, Some(r)) if !ctrl && !alt => r.end,
                _ => return self.edit(k),
            };
            self.move_to(end);
            return Outcome::Moved;
        }
        let erases = match k.code {
            KeyCode::Backspace | KeyCode::Delete => true,
            KeyCode::Char('h' | 'd' | 'w') => ctrl,
            _ => false,
        };
        let types = match k.code {
            KeyCode::Char(_) => !ctrl && !alt,
            KeyCode::Enter => !ctrl,
            _ => false,
        };
        let Some(r) = self.selection().filter(|_| erases || types) else { return self.edit(k) };
        self.remove(r);
        if types {
            let n = self.steps();
            self.edit(k);
            self.join_steps(n);
        }
        Outcome::Edited
    }
}

// ── one line ─────────────────────────────────────────────────────────────

#[derive(Clone, Debug, Default)]
pub struct LineInput {
    chars: Vec<char>,
    cursor: usize,
    mark: Option<Mark>,
    /// Columns out of sight on the left.
    scroll: usize,
}

impl LineInput {
    pub fn new(s: &str) -> Self {
        let chars: Vec<char> = s.chars().collect();
        LineInput { cursor: chars.len(), chars, ..Default::default() }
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
            self.erase(at.start, at.end);
            self.cursor = at.start;
            self.insert_str(with);
        }
    }

    /// Display width of the text before the cursor.
    pub fn cursor_x(&self) -> usize {
        self.chars[..self.cursor].iter().map(|c| cw(*c)).sum()
    }

    /// Scroll sideways only as far as it takes to have the cursor within
    /// `w` columns. Returns the columns out of sight on the left.
    pub fn scroll_into(&mut self, w: usize) -> usize {
        let room = w.saturating_sub(1);
        let (x, all) = (self.cursor_x(), self.chars.iter().map(|c| cw(*c)).sum::<usize>());
        self.scroll = self.scroll.min(all.saturating_sub(room)).clamp(x.saturating_sub(room), x);
        self.scroll
    }

    /// The character at a display column.
    pub fn char_at(&self, x: usize) -> usize {
        char_at(&self.chars, 0, x)
    }

    pub fn insert_str(&mut self, s: &str) {
        self.mark = None;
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
                self.mark = None;
                self.chars.insert(self.cursor, c);
                self.cursor += 1;
                Outcome::Edited
            }
            KeyCode::Char('a') if ctrl => self.go(0),
            KeyCode::Char('e') if ctrl => self.go(len),
            KeyCode::Char('u') if ctrl => self.erase(0, self.cursor),
            KeyCode::Char('k') if ctrl => self.erase(self.cursor, len),
            KeyCode::Char('w') if ctrl => self.erase(word_left(&self.chars, self.cursor), self.cursor),
            KeyCode::Char('h') if ctrl => self.erase(self.cursor.saturating_sub(1), self.cursor),
            KeyCode::Char('b') if alt => self.go(word_left(&self.chars, self.cursor)),
            KeyCode::Char('f') if alt => self.go(word_right(&self.chars, self.cursor)),
            KeyCode::Backspace if alt || ctrl => self.erase(word_left(&self.chars, self.cursor), self.cursor),
            KeyCode::Backspace => self.erase(self.cursor.saturating_sub(1), self.cursor),
            KeyCode::Delete => self.erase(self.cursor, (self.cursor + 1).min(len)),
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

    fn erase(&mut self, from: usize, to: usize) -> Outcome {
        if from >= to {
            return Outcome::Moved;
        }
        self.mark = None;
        self.chars.drain(from..to);
        self.cursor = from;
        Outcome::Edited
    }
}

impl Select for LineInput {
    fn place(&self) -> Place {
        (0, self.cursor)
    }

    fn move_to(&mut self, to: Place) {
        self.go(to.1);
    }

    fn mark(&self) -> Option<Mark> {
        self.mark
    }

    fn set_mark(&mut self, mark: Option<Mark>) {
        self.mark = mark;
    }

    fn between(&self, r: Range<Place>) -> String {
        self.chars[r.start.1..r.end.1].iter().collect()
    }

    fn remove(&mut self, r: Range<Place>) {
        self.erase(r.start.1, r.end.1);
    }

    fn rest_of_line(&self) -> Option<Range<Place>> {
        (self.cursor < self.chars.len()).then_some((0, self.cursor)..(0, self.chars.len()))
    }

    fn insert(&mut self, s: &str) {
        self.insert_str(&s.replace('\n', " "));
    }

    fn edit(&mut self, k: &KeyEvent) -> Outcome {
        self.handle(k)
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
    mark: Option<Mark>,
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
            mark: None,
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

    /// Put a paragraph's lines together again, or every paragraph's in what's
    /// selected, as one undo step: see `flowed::rewrap`. The cursor goes on
    /// to what follows. From an empty line it's the next paragraph. Lines
    /// gone over that aren't in one only have their quote marks put together.
    /// None if there's nothing to do here, or else whether anything changed.
    pub fn rewrap(&mut self) -> Option<bool> {
        let text: Vec<String> = (0..self.lines.len()).map(|r| self.line(r)).collect();
        let paras = flowed::paragraphs(&text);
        let rows = match self.selection() {
            Some(s) => s.start.0..s.end.0 + usize::from(s.end.1 > 0),
            None => {
                let empty = |l: &String| l.trim_matches(['>', ' ']).is_empty();
                let at = (self.row..text.len()).find(|&r| !empty(&text[r]))?;
                self.row..at + 1
            }
        };
        let mut ids: Vec<usize> = paras[rows.clone()].iter().flatten().copied().collect();
        ids.dedup();
        let width = self.width.min(flowed::WIDTH);
        let mut lines = self.lines.clone();
        for r in rows.clone().filter(|&r| paras[r].is_none()) {
            lines[r] = flowed::tidy_marks(&text[r]).chars().collect();
        }
        if ids.is_empty() && lines == self.lines {
            return None;
        }
        let mut after = None;
        // From the end back, so the rows before stay where they are.
        for id in ids.iter().rev() {
            let start = paras.iter().position(|p| *p == Some(*id))?;
            let end = start + paras[start..].iter().take_while(|p| **p == Some(*id)).count();
            let new = flowed::rewrap(&text[start..end], width);
            // Where the last one ends, moved by what the others gain or lose.
            let grew = new.len() as isize - (end - start) as isize;
            after = Some(after.unwrap_or(end as isize) + grew);
            lines.splice(start..end, new.iter().map(|l| l.chars().collect()));
        }
        let after = after.map_or(rows.end, |a| a as usize);
        let changed = lines != self.lines;
        if changed {
            self.last_edit = None;
            self.snapshot(false);
            self.last_edit = None;
            self.lines = lines;
        }
        self.mark = None;
        if after < self.lines.len() {
            self.set_cursor(after, 0);
        } else {
            self.set_cursor(after - 1, usize::MAX);
        }
        Some(changed)
    }

    pub fn line(&self, row: usize) -> String {
        self.lines.get(row).map(|l| l.iter().collect()).unwrap_or_default()
    }

    /// Called before every change to the text.
    fn snapshot(&mut self, deleting: bool) {
        self.mark = None;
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
        self.mark = None;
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
        // A paste is its own undo step.
        self.last_edit = None;
        self.snapshot(false);
        self.last_edit = None;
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

    /// The place at a visual row and a display column; past the end of
    /// either, the last there is.
    pub fn place_at(&self, vrow: usize, x: usize) -> Place {
        let segs = self.segs();
        let s = segs[vrow.min(segs.len() - 1)];
        (s.row, char_at(&self.lines[s.row][..s.end], s.start, x))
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

impl Select for TextArea {
    fn place(&self) -> Place {
        self.cursor()
    }

    fn move_to(&mut self, to: Place) {
        self.set_cursor(to.0, to.1);
    }

    fn mark(&self) -> Option<Mark> {
        self.mark
    }

    fn set_mark(&mut self, mark: Option<Mark>) {
        self.mark = mark;
    }

    fn between(&self, r: Range<Place>) -> String {
        let part = |row: usize| {
            let line = &self.lines[row];
            let from = if row == r.start.0 { r.start.1 } else { 0 };
            let to = if row == r.end.0 { r.end.1 } else { line.len() };
            line[from..to].iter().collect::<String>()
        };
        (r.start.0..=r.end.0).map(part).collect::<Vec<_>>().join("\n")
    }

    fn remove(&mut self, r: Range<Place>) {
        self.last_edit = None;
        self.snapshot(true);
        self.last_edit = None;
        let tail = self.lines[r.end.0].split_off(r.end.1);
        self.lines[r.start.0].truncate(r.start.1);
        self.lines[r.start.0].extend(tail);
        self.lines.drain(r.start.0 + 1..r.end.0 + 1);
        self.set_cursor(r.start.0, r.start.1);
    }

    fn rest_of_line(&self) -> Option<Range<Place>> {
        let (here, len) = ((self.row, self.col), self.lines[self.row].len());
        if self.col < len {
            Some(here..(self.row, len))
        } else {
            (self.row + 1 < self.lines.len()).then_some(here..(self.row + 1, 0))
        }
    }

    fn insert(&mut self, s: &str) {
        self.insert_str(s);
    }

    fn edit(&mut self, k: &KeyEvent) -> Outcome {
        self.handle(k)
    }

    fn steps(&self) -> usize {
        self.undo.len()
    }

    fn join_steps(&mut self, to: usize) {
        self.undo.truncate(to);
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
    fn selecting_cutting_and_pasting() {
        let with = |code, m| KeyEvent::new(code, m);
        let (shift, ctrl) = (KeyModifiers::SHIFT, KeyModifiers::CONTROL);
        let mut t = TextArea::new("one two\nthree\n\nfour");
        // Shift and an arrow, across lines; nothing is cut by selecting.
        t.set_cursor(0, 4);
        t.key(&with(KeyCode::Down, shift));
        t.key(&with(KeyCode::Right, shift));
        assert_eq!(t.selection(), Some((0, 4)..(1, 5)));
        assert_eq!(t.cut().as_deref(), Some("two\nthree"));
        assert_eq!((t.text().as_str(), t.cursor(), t.selection()), ("one \n\nfour", (0, 4), None));
        t.undo();
        assert_eq!(t.text(), "one two\nthree\n\nfour");

        // A mark that plain keys extend, backwards too, to the line's ends
        // and by words.
        t.set_cursor(1, 2);
        t.toggle_mark();
        assert!(t.held() && t.selection().is_none());
        t.key(&with(KeyCode::Char('e'), ctrl));
        assert_eq!(t.selection(), Some((1, 2)..(1, 5)));
        t.key(&with(KeyCode::Up, KeyModifiers::empty()));
        t.key(&with(KeyCode::Left, KeyModifiers::ALT));
        assert_eq!(t.selection(), Some((0, 4)..(1, 2)));
        t.toggle_mark();
        assert!(!t.held() && t.selection().is_none());

        // Typing takes the place of what's selected, and is undone with it.
        for (code, want) in [(KeyCode::Char('X'), "one X\n\nfour"), (KeyCode::Enter, "one \n\n\nfour")] {
            t.select((0, 4), (1, 5));
            assert_eq!(t.key(&key(code)), Outcome::Edited);
            assert_eq!(t.text(), want);
            t.undo();
            assert_eq!(t.text(), "one two\nthree\n\nfour");
        }
        t.select((1, 5), (0, 4));
        t.paste("2\n3");
        assert_eq!((t.text().as_str(), t.cursor()), ("one 2\n3\n\nfour", (1, 1)));
        t.undo();
        assert_eq!(t.text(), "one two\nthree\n\nfour");
        // Erasing takes all of it and no more.
        for k in [key(KeyCode::Backspace), key(KeyCode::Delete), with(KeyCode::Char('w'), ctrl)] {
            t.select((0, 3), (2, 0));
            t.key(&k);
            assert_eq!(t.text(), "one\nfour");
            t.undo();
        }

        // An arrow goes to that end of it; other keys from the cursor.
        t.select((0, 1), (0, 5));
        t.key(&key(KeyCode::Left));
        assert_eq!((t.cursor(), t.selection()), ((0, 1), None));
        t.select((0, 5), (0, 1));
        t.key(&key(KeyCode::Right));
        assert_eq!(t.cursor(), (0, 5));
        // With nothing selected: the rest of the line, then its break, and
        // nothing at the very end.
        assert_eq!(t.cut().as_deref(), Some("wo"));
        assert_eq!(t.cut().as_deref(), Some("\n"));
        assert_eq!(t.line(0), "one tthree");
        t.set_cursor(9, 9);
        assert_eq!(t.cut(), None);

        let mut l = LineInput::new("Ada Lindqvist, Jo");
        l.key(&with(KeyCode::Home, shift));
        l.key(&with(KeyCode::Right, shift));
        assert_eq!(l.cut().as_deref(), Some("da Lindqvist, Jo"));
        l.select((0, 0), (0, 9));
        l.paste("a\nb");
        assert_eq!((l.text().as_str(), l.cursor()), ("a b", 3));
        l.select((0, 1), (0, 3));
        l.key(&key(KeyCode::Char('c')));
        assert_eq!(l.text(), "ac");
    }

    #[test]
    fn places_under_the_pointer() {
        let mut t = TextArea::new("漢字 one two\n\nend");
        t.width = 9;
        // Wide characters take two columns, and half of one is the start.
        for (at, want) in [((0, 0), (0, 0)), ((0, 1), (0, 0)), ((0, 2), (0, 1)), ((0, 5), (0, 3)), ((1, 1), (0, 8))] {
            assert_eq!(t.place_at(at.0, at.1), want, "{at:?}");
        }
        assert_eq!((t.place_at(2, 7), t.place_at(9, 1), t.place_at(9, 99)), ((1, 0), (2, 1), (2, 3)));
        // A line scrolls no more than it must to show the cursor.
        let mut l = LineInput::new(&"x".repeat(30));
        assert_eq!(l.scroll_into(11), 20);
        l.set_cursor(25);
        assert_eq!(l.scroll_into(11), 20, "still in view");
        l.set_cursor(12);
        assert_eq!(l.scroll_into(11), 12);
        l.set("short");
        assert_eq!((l.scroll_into(11), l.char_at(3), l.char_at(40)), (0, 3, 5));
    }

    #[test]
    fn line_input_words() {
        let mut l = LineInput::new("Ada Lindqvist, Jo");
        l.handle(&KeyEvent::new(KeyCode::Char('w'), KeyModifiers::CONTROL));
        assert_eq!(l.text(), "Ada Lindqvist, ");
    }
}
