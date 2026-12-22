//! The compose window's state: fields, body, attachments, suggestions.

use std::collections::HashSet;
use std::time::Instant;

use chrono::Local;
use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

use crate::data::{Addr, Attachment, Contact, Message, Role, Store};
use crate::editor::{LineInput, Outcome, Place, Select, TextArea};
use crate::markdown;
use crate::spell::{self, Spelling};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Kind {
    New,
    Reply,
    ReplyAll,
    Forward,
    Draft,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Field {
    From,
    To,
    Cc,
    Bcc,
    Subject,
    Attachments,
    Body,
}

/// A misspelt word: in the subject (row 0) or a row of the body, its
/// characters `start..end`.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Spot {
    pub field: Field,
    pub row: usize,
    pub start: usize,
    pub end: usize,
}

/// What to do about a misspelt word.
#[derive(Clone, PartialEq, Eq, Debug)]
pub enum Remedy {
    Use(String),
    Add,
    Ignore,
}

/// The list open under a misspelt word.
#[derive(Clone, Debug)]
pub struct Fix {
    pub spot: Spot,
    pub word: String,
    pub remedies: Vec<Remedy>,
    pub sel: usize,
}

/// What was last cut or copied. It's there for the next message too.
#[derive(Default)]
pub struct Clip {
    text: String,
    /// The last key cut something: another cut right after it adds to that.
    growing: bool,
    /// What's being cut was selected, so it's for the system's clipboard
    /// too. Cutting to the end of a line is mostly editing, and leaves what
    /// you have there alone.
    meant: bool,
    /// There's something new in it that the system's clipboard is owed.
    owed: bool,
}

impl Clip {
    pub fn text(&self) -> &str {
        &self.text
    }

    pub fn copy(&mut self, text: String) {
        *self = Clip { text, ..Default::default() };
    }

    fn cut(&mut self, text: &str, selected: bool) {
        if !std::mem::replace(&mut self.growing, true) {
            self.text.clear();
            self.meant = false;
        }
        self.text.push_str(text);
        self.meant |= selected;
        self.owed = self.meant;
    }

    /// What was just cut, if the system's clipboard should have it.
    pub fn take_owed(&mut self) -> Option<String> {
        std::mem::take(&mut self.owed).then(|| self.text.clone())
    }

    /// Something else was done: the next cut starts anew.
    pub fn settle(&mut self) {
        self.growing = false;
    }
}

#[derive(Clone, Debug)]
pub struct Compose {
    pub kind: Kind,
    pub account: usize,
    /// The address of the account's to send from; "" is its own.
    pub from: String,
    pub to: LineInput,
    pub cc: LineInput,
    pub bcc: LineInput,
    pub subject: LineInput,
    pub body: TextArea,
    pub field: Field,
    pub attachments: Vec<Attachment>,
    pub attach_sel: usize,
    pub preview: bool,
    pub draft_id: Option<usize>,
    pub reply_to: Option<usize>,
    pub thread: Option<usize>,
    pub suggestions: Vec<Addr>,
    pub suggest_sel: usize,
    pub dirty: bool,
    pub saved_at: Option<Instant>,
    pub last_edit: Instant,
    /// A problem found when trying to send; sending again confirms.
    pub warning: Option<String>,
    pub confirm: bool,
    pub signature: String,
    /// Kept across saves so each draft replaces the last.
    pub message_id: String,
    /// PGP: encrypt (and sign) to everyone; or only sign.
    pub encrypt: bool,
    pub sign: bool,
    /// Send an HTML part made from the Markdown along with the text, or
    /// the text alone.
    pub html: bool,
    /// The last key changed the text: the word at the cursor may not be
    /// finished, so it isn't marked as misspelt yet.
    pub typing: bool,
    /// Words to leave unmarked in this message.
    pub ignored: HashSet<String>,
    pub fix: Option<Fix>,
    /// What was in it when it opened, if closing it like that should leave
    /// nothing behind. None for what has to be kept in any case: a draft,
    /// or a message taken back on its way out.
    start: Option<Content>,
}

/// What a message says and to whom, its signature aside: that comes and goes
/// with the address in From.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Content {
    people: [String; 3],
    subject: String,
    body: String,
    files: Vec<String>,
}

/// Whether a message came with HTML: a reply to plain text answers in
/// plain text.
pub fn has_html(m: &Message) -> bool {
    m.html || m.html_body.as_deref().is_some_and(|h| !h.trim().is_empty())
}

fn sig_block(sig: &str) -> String {
    if sig.trim().is_empty() { String::new() } else { format!("\n\n-- \n{sig}") }
}

fn quote(text: &str) -> String {
    text.lines().map(|l| crate::flowed::tidy_marks(&format!("> {l}"))).collect::<Vec<_>>().join("\n")
}

fn prefixed(prefix: &str, subject: &str) -> String {
    let lower = subject.to_lowercase();
    let p = prefix.to_lowercase();
    if lower.starts_with(&p) || (p == "fwd:" && lower.starts_with("fw:")) {
        subject.to_string()
    } else {
        format!("{prefix} {subject}")
    }
}

fn list(addrs: &[Addr]) -> String {
    let mut s = addrs.iter().map(Addr::full).collect::<Vec<_>>().join(", ");
    if !s.is_empty() {
        s.push_str(", ");
    }
    s
}

impl Compose {
    fn blank(account: usize, kind: Kind, signature: &str) -> Self {
        Compose {
            kind,
            account,
            from: String::new(),
            to: LineInput::default(),
            cc: LineInput::default(),
            bcc: LineInput::default(),
            subject: LineInput::default(),
            body: TextArea::new(&sig_block(signature)),
            field: Field::To,
            attachments: Vec::new(),
            attach_sel: 0,
            preview: false,
            draft_id: None,
            reply_to: None,
            thread: None,
            suggestions: Vec::new(),
            suggest_sel: 0,
            dirty: false,
            saved_at: None,
            last_edit: Instant::now(),
            warning: None,
            confirm: false,
            signature: signature.to_string(),
            message_id: String::new(),
            encrypt: false,
            sign: false,
            html: true,
            typing: false,
            ignored: HashSet::new(),
            fix: None,
            start: None,
        }
    }

    pub fn new(account: usize, signature: &str) -> Self {
        Compose::blank(account, Kind::New, signature)
    }

    pub fn reply(st: &Store, id: usize, all: bool, signature: &str, top: bool) -> Self {
        let m = &st.messages[id];
        let mut c = Compose::blank(m.account, if all { Kind::ReplyAll } else { Kind::Reply }, signature);
        c.from = st.answers_as(id);
        let mine = st.accounts[m.account].is_me(&m.from.addr);
        let to_me = || m.to.iter().chain(&m.cc).any(|a| st.is_me(&a.addr));
        // Where it asks to be answered. Your own mail goes to the people it
        // went to, unless it came to you as well: a form on your site sends
        // as you, and says in Reply-To who filled it in.
        let mut to = if !m.reply_to.is_empty() && (!mine || to_me()) {
            m.reply_to.clone()
        } else if mine {
            m.to.clone()
        } else {
            vec![m.from.clone()]
        };
        let mut cc = Vec::new();
        if all {
            let others = |l: &[Addr]| l.iter().filter(|a| !st.is_me(&a.addr)).cloned().collect::<Vec<_>>();
            to.extend(others(&m.to));
            cc = others(&m.cc);
        }
        // Each person once.
        let mut seen = HashSet::new();
        to.retain(|a| seen.insert(a.addr.to_lowercase()));
        cc.retain(|a| seen.insert(a.addr.to_lowercase()));
        c.to.set(&list(&to));
        c.cc.set(&list(&cc));
        c.subject.set(&prefixed("Re:", &m.subject));
        let attribution = format!("On {}, {} wrote:", m.date.format("%a %-d %b %Y at %H:%M"), st.sender(m));
        let quoted = format!("{attribution}\n{}", quote(markdown::split_signature(&m.body).0.trim_end()));
        let sig = sig_block(signature);
        if top {
            c.body = TextArea::new(&format!("{sig}\n\n{quoted}"));
        } else {
            let text = format!("{quoted}\n\n{sig}");
            let row = quoted.lines().count() + 1;
            c.body = TextArea::new(&text);
            c.body.set_cursor(row, 0);
        }
        c.field = Field::Body;
        c.reply_to = Some(id);
        c.thread = Some(m.thread);
        c
    }

    pub fn forward(st: &Store, id: usize, signature: &str) -> Self {
        let m = &st.messages[id];
        let mut c = Compose::blank(m.account, Kind::Forward, signature);
        c.from = st.answers_as(id);
        c.subject.set(&prefixed("Fwd:", &m.subject));
        let header = format!(
            "---------- Forwarded message ----------\nFrom: {}\nDate: {}\nSubject: {}\nTo: {}\n\n{}",
            m.from.full(),
            m.date.format("%a %-d %b %Y at %H:%M"),
            m.subject,
            m.to.iter().map(Addr::full).collect::<Vec<_>>().join(", "),
            m.body
        );
        c.body = TextArea::new(&format!("{}\n\n{header}", sig_block(signature)));
        c.attachments = m.attachments.clone();
        c.field = Field::To;
        c
    }

    pub fn from_draft(st: &Store, id: usize) -> Self {
        let m = &st.messages[id];
        let mut c = Compose::blank(m.account, Kind::Draft, "");
        c.from = m.from.addr.clone();
        c.to.set(&list(&m.to));
        c.cc.set(&list(&m.cc));
        c.bcc.set(&list(&m.bcc));
        c.subject.set(&m.subject);
        c.body = TextArea::new(&m.body);
        c.attachments = m.attachments.clone();
        c.draft_id = Some(id);
        c.message_id = m.message_id.clone();
        c.thread = Some(m.thread);
        c.reply_to = m.parent;
        c.signature = markdown::split_signature(&m.body).1.unwrap_or_default().trim_end().to_string();
        c.field = if m.to.is_empty() { Field::To } else { Field::Body };
        c.saved_at = Some(Instant::now());
        // As it was saved: with an HTML part, or without.
        c.html = has_html(m);
        c
    }

    pub fn title(&self) -> &'static str {
        match self.kind {
            Kind::New => "New message",
            Kind::Reply => "Reply",
            Kind::ReplyAll => "Reply all",
            Kind::Forward => "Forward",
            Kind::Draft => "Draft",
        }
    }

    pub fn fields(&self) -> Vec<Field> {
        let mut f = vec![Field::From, Field::To, Field::Cc, Field::Bcc, Field::Subject];
        if !self.attachments.is_empty() {
            f.push(Field::Attachments);
        }
        f.push(Field::Body);
        f
    }

    pub fn move_field(&mut self, dir: isize) {
        let f = self.fields();
        let i = f.iter().position(|x| *x == self.field).unwrap_or(0) as isize;
        self.field = f[(i + dir).clamp(0, f.len() as isize - 1) as usize];
        self.suggestions.clear();
        self.deselect();
    }

    /// Tab: like an arrow, but empty Cc and Bcc are skipped (↓ or a click
    /// still reaches them).
    pub fn tab(&mut self, dir: isize) {
        let f = self.fields();
        let mut i = f.iter().position(|x| *x == self.field).unwrap_or(0) as isize;
        loop {
            let next = i + dir;
            if next < 0 || next >= f.len() as isize {
                break;
            }
            i = next;
            let skip = match f[i as usize] {
                Field::Cc => self.cc.is_empty(),
                Field::Bcc => self.bcc.is_empty(),
                _ => false,
            };
            if !skip {
                break;
            }
        }
        self.field = f[i as usize];
        self.suggestions.clear();
        self.deselect();
    }

    pub fn input(&mut self) -> Option<&mut LineInput> {
        match self.field {
            Field::To => Some(&mut self.to),
            Field::Cc => Some(&mut self.cc),
            Field::Bcc => Some(&mut self.bcc),
            Field::Subject => Some(&mut self.subject),
            _ => None,
        }
    }

    // ── selecting ────────────────────────────────────────────────────────

    /// The text that has the keys, unless it's only being previewed.
    fn editor(&mut self) -> Option<&mut dyn Select> {
        match self.field {
            Field::Body if self.preview => None,
            Field::Body => Some(&mut self.body),
            _ => self.input().map(|i| i as &mut dyn Select),
        }
    }

    fn text_here(&self) -> Option<&dyn Select> {
        match self.field {
            Field::To => Some(&self.to),
            Field::Cc => Some(&self.cc),
            Field::Bcc => Some(&self.bcc),
            Field::Subject => Some(&self.subject),
            Field::Body if !self.preview => Some(&self.body),
            _ => None,
        }
    }

    /// Whether the keys go to text.
    pub fn in_text(&self) -> bool {
        self.text_here().is_some()
    }

    /// Whether plain movement extends a selection.
    pub fn held(&self) -> bool {
        self.text_here().is_some_and(|t| t.held())
    }

    /// Whether something is selected, or about to be.
    pub fn selecting(&self) -> bool {
        self.text_here().is_some_and(|t| t.held() || t.selection().is_some())
    }

    /// Start selecting at the cursor, or stop. Where there's no text to
    /// select, that's in the body.
    pub fn toggle_select(&mut self) {
        if !self.in_text() {
            self.field = Field::Body;
            self.preview = false;
        }
        self.suggestions.clear();
        if let Some(t) = self.editor() {
            t.toggle_mark();
        }
    }

    pub fn deselect(&mut self) {
        for input in [&mut self.to, &mut self.cc, &mut self.bcc, &mut self.subject] {
            input.set_mark(None);
        }
        self.body.set_mark(None);
    }

    /// What's selected, which then no longer is.
    pub fn copy(&mut self) -> Option<String> {
        let t = self.text_here()?;
        let text = t.between(t.selection()?);
        self.deselect();
        Some(text)
    }

    /// Re-wrap the paragraph the cursor is in, or what's selected. False if
    /// there's none.
    pub fn rewrap(&mut self) -> bool {
        if self.field != Field::Body || self.preview {
            return false;
        }
        match self.body.rewrap() {
            Some(true) => self.touched(),
            Some(false) => {}
            None => return false,
        }
        true
    }

    /// Whether the cursor is in quoted text.
    pub fn in_quote(&self) -> bool {
        self.field == Field::Body && !self.preview && self.body.lines()[self.body.cursor().0].starts_with(&['>'])
    }

    /// The place in the text with the keys at a visual row and column.
    pub fn place_at(&self, row: usize, x: usize) -> Place {
        match self.field {
            Field::To => (0, self.to.char_at(x)),
            Field::Cc => (0, self.cc.char_at(x)),
            Field::Bcc => (0, self.bcc.char_at(x)),
            Field::Subject => (0, self.subject.char_at(x)),
            _ => self.body.place_at(row, x),
        }
    }

    /// The pointer went to a place, dragged from another or not. With a
    /// selection under way, that's where it goes to now.
    pub fn point(&mut self, from: Option<Place>, to: Place) {
        let held = self.held();
        let Some(t) = self.editor() else { return };
        match from {
            Some(from) if !held => t.select(from, to),
            _ => t.move_to(to),
        }
    }

    fn is_recipient_field(&self) -> bool {
        matches!(self.field, Field::To | Field::Cc | Field::Bcc)
    }

    fn touched(&mut self) {
        self.dirty = true;
        self.last_edit = Instant::now();
        self.warning = None;
        self.confirm = false;
        self.fix = None;
        self.typing = false;
    }

    // ── spelling ─────────────────────────────────────────────────────────

    /// The misspelt words in a line of the subject or the body, but for the
    /// one being typed.
    pub fn misspelt_in(&self, sp: &Spelling, field: Field, row: usize) -> Vec<Spot> {
        let (line, cursor) = match field {
            Field::Subject => (self.subject.chars(), (0, self.subject.cursor())),
            Field::Body => match self.body.lines().get(row) {
                Some(l) => (l.as_slice(), self.body.cursor()),
                None => return Vec::new(),
            },
            _ => return Vec::new(),
        };
        sp.misspelt(line, &self.ignored)
            .into_iter()
            .filter(|r| {
                let here = self.field == field && cursor.0 == row && r.start < cursor.1 && cursor.1 <= r.end;
                !(self.typing && here)
            })
            .map(|r| Spot { field, row, start: r.start, end: r.end })
            .collect()
    }

    /// The next misspelt word: from the open list on, or from the cursor,
    /// and round to the start again.
    pub fn next_misspelt(&self, sp: &Spelling) -> Option<Spot> {
        let own = spell::own_lines(self.body.lines());
        let mut all = self.misspelt_in(sp, Field::Subject, 0);
        all.extend((0..own.len()).filter(|&r| own[r]).flat_map(|r| self.misspelt_in(sp, Field::Body, r)));
        let place = |s: &Spot| (s.field == Field::Body, s.row, s.end);
        let next = match &self.fix {
            Some(f) => all.iter().find(|s| place(s) > place(&f.spot)),
            None => {
                let from = match self.field {
                    Field::Body => (true, self.body.cursor().0, self.body.cursor().1),
                    Field::Attachments => (true, 0, 0),
                    Field::Subject => (false, 0, self.subject.cursor()),
                    _ => (false, 0, 0),
                };
                all.iter().find(|s| place(s) >= from)
            }
        };
        next.or(all.first()).copied()
    }

    /// Go to a misspelt word and open the list of what to do about it.
    pub fn open_fix(&mut self, sp: &Spelling, spot: Spot) {
        let line = match spot.field {
            Field::Subject => self.subject.chars(),
            _ => self.body.lines().get(spot.row).map(Vec::as_slice).unwrap_or_default(),
        };
        let Some(word) = line.get(spot.start..spot.end).map(|w| w.iter().collect::<String>()) else { return };
        match spot.field {
            Field::Subject => self.subject.set_cursor(spot.end),
            _ => self.body.set_cursor(spot.row, spot.end),
        }
        self.deselect();
        self.field = spot.field;
        self.preview = false;
        self.typing = false;
        self.suggestions.clear();
        let mut remedies: Vec<Remedy> = sp.suggest(&word).into_iter().map(Remedy::Use).collect();
        remedies.extend([Remedy::Add, Remedy::Ignore]);
        self.fix = Some(Fix { spot, word, remedies, sel: 0 });
    }

    /// Put the right word in place of the misspelt one.
    pub fn correct(&mut self, spot: Spot, with: &str) {
        match spot.field {
            Field::Subject => self.subject.replace(spot.start..spot.end, with),
            _ => self.body.replace(spot.row, spot.start..spot.end, with),
        }
        self.touched();
    }

    /// Parse a recipient field into addresses, collecting entries that
    /// don't look like addresses.
    fn parse_field(text: &str, bad: &mut Vec<String>) -> Vec<Addr> {
        text.split(',')
            .filter_map(Addr::parse)
            .inspect(|a| {
                if !a.looks_valid() {
                    bad.push(a.full());
                }
            })
            .collect()
    }

    pub fn recipients(&self) -> (Vec<Addr>, Vec<Addr>, Vec<Addr>, Vec<String>) {
        let mut bad = Vec::new();
        let to = Compose::parse_field(&self.to.text(), &mut bad);
        let cc = Compose::parse_field(&self.cc.text(), &mut bad);
        let bcc = Compose::parse_field(&self.bcc.text(), &mut bad);
        (to, cc, bcc, bad)
    }

    fn content(&self) -> Content {
        let (body, sig) = (self.body.text(), sig_block(&self.signature));
        let body = if sig.is_empty() { body } else { body.replacen(&sig, "", 1) };
        Content {
            people: [&self.to, &self.cc, &self.bcc].map(|f| f.text().trim().to_string()),
            subject: self.subject.text().trim().to_string(),
            body: body.trim().to_string(),
            files: self.attachments.iter().map(|a| a.name.clone()).collect(),
        }
    }

    /// It's as it should be for you to start writing: what's in it now isn't
    /// worth a draft.
    pub fn begin(mut self) -> Self {
        self.start = Some(self.content());
        self
    }

    /// Keep it from now on, whether or not you write anything.
    pub fn keep(&mut self) {
        self.start = None;
    }

    /// Whether you've written nothing since it opened, or took it all back.
    pub fn untouched(&self) -> bool {
        self.start.as_ref().is_some_and(|s| *s == self.content())
    }

    /// Nothing typed that would be worth keeping as a draft.
    pub fn is_blank(&self) -> bool {
        let body = self.body.text();
        let main = markdown::split_signature(&body).0;
        self.to.is_empty()
            && self.cc.is_empty()
            && self.bcc.is_empty()
            && self.subject.is_empty()
            && main.trim().is_empty()
            && self.attachments.is_empty()
    }

    pub fn to_message(&self, st: &Store, id: usize, folder: Role) -> Message {
        let (to, cc, bcc, _) = self.recipients();
        let body = self.body.text();
        let acct = &st.accounts[self.account];
        let mut m = Message::blank(id, self.account, folder, Local::now());
        m.thread = self.thread.unwrap_or_else(|| st.next_thread());
        m.parent = self.reply_to;
        m.from = acct.from(&self.from);
        m.mine = true;
        m.to = to;
        m.cc = cc;
        m.bcc = bcc;
        m.subject = self.subject.text();
        m.message_id = self.message_id.clone();
        m.html_body =
            (self.html && matches!(folder, Role::Sent | Role::Outbox | Role::Drafts)).then(|| markdown::to_html(&body));
        if let Some(parent) = self.reply_to.and_then(|p| st.messages.get(p)) {
            m.in_reply_to = parent.message_id.clone();
            m.references = parent.references.clone();
            if !parent.message_id.is_empty() {
                m.references.push(parent.message_id.clone());
            }
        }
        m.body = body;
        m.attachments = self.attachments.clone();
        m
    }

    /// The address it's sent from.
    pub fn address(&self, st: &Store) -> String {
        st.accounts[self.account].from(&self.from).addr
    }

    /// Switch the account and the address of its to send from, swapping the
    /// signature in.
    pub fn set_from(&mut self, account: usize, from: &str, signature: &str) {
        if account == self.account && from == self.from {
            return;
        }
        let text = self.body.text();
        let old = sig_block(&self.signature);
        let new = sig_block(signature);
        if !old.is_empty() && text.contains(&old) {
            self.body = TextArea::new(&text.replacen(&old, &new, 1));
        } else if old.is_empty() && !new.is_empty() && !text.contains("\n-- \n") {
            self.body = TextArea::new(&format!("{text}{new}"));
        }
        self.account = account;
        self.from = from.to_string();
        self.signature = signature.to_string();
        self.touched();
    }

    /// Refresh address suggestions for the token being typed.
    pub fn suggest(&mut self, contacts: &[Contact]) {
        self.suggestions.clear();
        self.suggest_sel = 0;
        if !self.is_recipient_field() {
            return;
        }
        let Some(input) = self.input() else { return };
        let text = input.text();
        let token = text.rsplit(',').next().unwrap_or("").trim().to_lowercase();
        if token.is_empty() {
            return;
        }
        let already: Vec<String> = text.split(',').filter_map(Addr::parse).map(|a| a.addr.to_lowercase()).collect();
        let mut hits: Vec<(i64, &Contact)> = contacts
            .iter()
            .filter(|c| !already.contains(&c.addr.addr.to_lowercase()) || c.addr.addr.to_lowercase() == token)
            .filter_map(|c| {
                let name = c.addr.name.to_lowercase();
                let addr = c.addr.addr.to_lowercase();
                let rank = if name.starts_with(&token) || addr.starts_with(&token) {
                    3
                } else if name.split_whitespace().any(|w| w.starts_with(&token)) {
                    2
                } else if name.contains(&token) || addr.contains(&token) {
                    1
                } else {
                    return None;
                };
                // Yours come after everybody else's.
                let rank = if c.mine { rank - 10 } else { rank };
                Some((rank * 1_000_000 + c.count as i64 * 1000 + c.last.timestamp() / 100_000, c))
            })
            .collect();
        hits.sort_by_key(|h| std::cmp::Reverse(h.0));
        self.suggestions = hits.into_iter().take(5).map(|(_, c)| c.addr.clone()).collect();
    }

    pub fn accept_suggestion(&mut self) -> bool {
        let Some(choice) = self.suggestions.get(self.suggest_sel).cloned() else {
            return false;
        };
        let Some(input) = self.input() else { return false };
        let text = input.text();
        let head = match text.rfind(',') {
            Some(i) => format!("{}, ", text[..i].trim_end()),
            None => String::new(),
        };
        input.set(&format!("{head}{}, ", choice.full()));
        self.suggestions.clear();
        self.touched();
        true
    }

    /// Keys that edit the compose window. Returns true when handled.
    pub fn handle(&mut self, k: &KeyEvent, contacts: &[Contact], clip: &mut Clip) -> bool {
        let shift = k.modifiers.contains(KeyModifiers::SHIFT);
        let ctrl = k.modifiers.contains(KeyModifiers::CONTROL);
        // Suggestions take the arrows and Enter while they're showing.
        if !self.suggestions.is_empty() {
            match k.code {
                KeyCode::Down => {
                    self.suggest_sel = (self.suggest_sel + 1) % self.suggestions.len();
                    return true;
                }
                KeyCode::Up => {
                    self.suggest_sel = (self.suggest_sel + self.suggestions.len() - 1) % self.suggestions.len();
                    return true;
                }
                KeyCode::Enter | KeyCode::Tab if !shift => return self.accept_suggestion(),
                _ => {}
            }
        }
        match k.code {
            KeyCode::Tab | KeyCode::BackTab => {
                self.tab(if shift || k.code == KeyCode::BackTab { -1 } else { 1 });
                return true;
            }
            _ => {}
        }
        if self.preview && !matches!(k.code, KeyCode::Up | KeyCode::Down | KeyCode::PageUp | KeyCode::PageDown) {
            if self.field == Field::Body && !ctrl {
                self.preview = false; // typing goes back to editing
            } else if self.field == Field::Body {
                return true;
            }
        }
        if ctrl && let Some(text) = self.editor() {
            match k.code {
                KeyCode::Char('k') => {
                    let selected = text.selection().is_some();
                    if let Some(cut) = text.cut() {
                        clip.cut(&cut, selected);
                        self.touched();
                        self.typing = true;
                        self.suggest(contacts);
                    }
                    return true;
                }
                KeyCode::Char('u') => {
                    if !clip.text().is_empty() {
                        self.paste(clip.text(), contacts);
                    }
                    return true;
                }
                _ => {}
            }
        }
        match self.field {
            Field::From => match k.code {
                KeyCode::Up => {
                    self.move_field(-1);
                    true
                }
                KeyCode::Down | KeyCode::Enter => {
                    self.move_field(1);
                    true
                }
                _ => false, // Left/Right change the account (handled by the app)
            },
            Field::Attachments => match k.code {
                KeyCode::Left => {
                    self.attach_sel = self.attach_sel.saturating_sub(1);
                    true
                }
                KeyCode::Right => {
                    self.attach_sel = (self.attach_sel + 1).min(self.attachments.len().saturating_sub(1));
                    true
                }
                KeyCode::Backspace | KeyCode::Delete => {
                    if self.attach_sel < self.attachments.len() {
                        self.attachments.remove(self.attach_sel);
                        self.attach_sel = self.attach_sel.min(self.attachments.len().saturating_sub(1));
                        self.touched();
                        if self.attachments.is_empty() {
                            self.field = Field::Body;
                        }
                    }
                    true
                }
                KeyCode::Up => {
                    self.move_field(-1);
                    true
                }
                KeyCode::Down | KeyCode::Enter => {
                    self.move_field(1);
                    true
                }
                _ => false,
            },
            Field::Body => {
                if self.preview {
                    let d = match k.code {
                        KeyCode::Up => -1,
                        KeyCode::Down => 1,
                        KeyCode::PageUp => -(self.body.height as isize),
                        _ => self.body.height as isize,
                    };
                    self.body.scroll = (self.body.scroll as isize + d).max(0) as usize;
                    return true;
                }
                if k.code == KeyCode::Up && !shift && !self.body.held() && self.body.cursor_vrow() == 0 {
                    self.move_field(-1);
                    return true;
                }
                match self.body.key(k) {
                    Outcome::Edited => {
                        self.touched();
                        self.typing = true;
                        true
                    }
                    Outcome::Moved => {
                        self.typing = false;
                        true
                    }
                    Outcome::Ignored => false,
                }
            }
            _ => {
                // In one line, selecting up is to its start and down to its end.
                let mut k = *k;
                if shift || self.held() {
                    match k.code {
                        KeyCode::Up => k.code = KeyCode::Home,
                        KeyCode::Down => k.code = KeyCode::End,
                        _ => {}
                    }
                }
                match k.code {
                    KeyCode::Up => {
                        self.move_field(-1);
                        return true;
                    }
                    KeyCode::Down | KeyCode::Enter => {
                        self.move_field(1);
                        return true;
                    }
                    _ => {}
                }
                let Some(input) = self.input() else { return false };
                match input.key(&k) {
                    Outcome::Edited => {
                        self.touched();
                        self.typing = true;
                        self.suggest(contacts);
                        true
                    }
                    Outcome::Moved => {
                        self.typing = false;
                        true
                    }
                    Outcome::Ignored => false,
                }
            }
        }
    }

    pub fn paste(&mut self, text: &str, contacts: &[Contact]) {
        match self.field {
            Field::Body => {
                self.preview = false;
                self.body.paste(text);
            }
            _ => {
                if let Some(i) = self.input() {
                    i.paste(text);
                }
                self.suggest(contacts);
            }
        }
        self.touched();
    }

    /// Problems that should stop or question a send. `Err` blocks it,
    /// `Ok(Some)` asks to confirm.
    pub fn check(&self) -> Result<Option<String>, String> {
        let (to, cc, bcc, bad) = self.recipients();
        if let Some(b) = bad.first() {
            return Err(format!("“{b}” doesn't look like an email address"));
        }
        if to.is_empty() && cc.is_empty() && bcc.is_empty() {
            return Err("Add at least one recipient".into());
        }
        if self.subject.text().trim().is_empty() {
            return Ok(Some("No subject. Send again to send it anyway.".into()));
        }
        let body = self.body.text();
        let own = markdown::split_signature(&body).0.lines().filter(|l| !l.starts_with('>')).collect::<String>();
        let mentions = ["attach", "enclosed"].iter().any(|w| own.to_lowercase().contains(w));
        if mentions && self.attachments.is_empty() {
            return Ok(Some("You mention an attachment but nothing is attached. Send again to send anyway.".into()));
        }
        Ok(None)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_quote_of_your_own_names_you() {
        // It's read by somebody else: "you wrote" would mean them.
        let mut st = Store::demo();
        let id = st.messages.iter().position(|m| m.is_mine() && m.folder == crate::data::Role::Sent).unwrap();
        let account = st.messages[id].account;
        st.accounts[account].from_name = "Quentin Zed".into();
        for (all, top) in [(false, false), (true, true)] {
            let text = Compose::reply(&st, id, all, "", top).body.text();
            assert!(text.contains(", Quentin Zed wrote:") && !text.contains("you wrote"), "{text}");
        }
    }

    #[test]
    fn reply_all_leaves_you_out() {
        let st = Store::demo();
        let id = st.messages.iter().position(|m| m.subject == "Q1 plan — draft v3").unwrap();
        let c = Compose::reply(&st, id, true, "", true);
        let to = c.to.text();
        assert!(to.contains("priya@harbourworks.example"));
        assert!(to.contains("jonas@harbourworks.example"));
        assert!(!to.contains("you@"));
        assert_eq!(c.subject.text(), "Re: Q1 plan — draft v3");
        assert!(c.body.text().contains("> Attached is v3"));
    }

    #[test]
    fn replies_go_where_they_are_asked_for() {
        let mut st = Store::demo();
        let id = st.messages.iter().position(|m| m.subject == "Q1 plan — draft v3").unwrap();
        let from = st.messages[id].from.clone();
        let me = st.accounts[st.messages[id].account].address.clone();
        let to = |st: &Store, all| Compose::reply(st, id, all, "", true).recipients();
        assert_eq!(to(&st, false).0, vec![from.clone()]);
        // Asked for elsewhere: there, and not to the sender as well.
        st.messages[id].reply_to = vec![Addr::new("Planning", "plan@harbourworks.example")];
        assert_eq!(to(&st, false).0, st.messages[id].reply_to);
        let all = to(&st, true);
        assert!(all.0[0].addr == "plan@harbourworks.example" && all.0.len() > 1, "{all:?}");
        assert!(all.0.iter().chain(&all.1).all(|a| a.addr != from.addr && a.addr != me), "{all:?}");
        // A list that asks for replies to itself gets one copy.
        st.messages[id].to.push(Addr::new("", "Plan@harbourworks.example"));
        let all = to(&st, true);
        let copies = all.0.iter().chain(&all.1).filter(|a| a.addr.eq_ignore_ascii_case("plan@harbourworks.example"));
        assert_eq!(copies.count(), 1);
        // A form on your own site: from you, to you, for whoever filled it in.
        st.messages[id].from = Addr::new("", &me);
        st.messages[id].to = vec![Addr::new("", &me)];
        assert_eq!(to(&st, false).0[0].addr, "plan@harbourworks.example");
        // What you sent others goes to them again, whatever it asked for.
        st.messages[id].to = vec![from.clone()];
        st.messages[id].cc.clear();
        assert_eq!(to(&st, false).0, vec![from.clone()]);
        assert_eq!(to(&st, true).0, vec![from], "once each");
    }

    #[test]
    fn an_alias_answers_for_itself() {
        let mut st = Store::demo();
        let id = st.messages.iter().position(|m| m.subject == "Q1 plan — draft v3").unwrap();
        let acct = st.messages[id].account;
        let me = st.accounts[acct].address.clone();
        let sigs =
            std::collections::HashMap::from([("Ops@harbourworks.example".to_string(), "The ops desk".to_string())]);
        st.accounts[acct].from_name = "Sam".into();
        st.accounts[acct].aliases = crate::data::aliases(
            &[Addr::new("", "ops@harbourworks.example"), Addr::new("Samuel", "sam@harbourworks.example")],
            &sigs,
        );
        assert_eq!(st.answers_as(id), me, "it came to the account's own");
        for a in st.messages[id].to.iter_mut().filter(|a| a.addr == me) {
            a.addr = "OPS@harbourworks.example".into();
        }
        st.messages[id].cc.push(Addr::new("", "sam@harbourworks.example"));
        let c = Compose::reply(&st, id, true, "", true);
        let (to, cc, ..) = c.recipients();
        assert!(to.iter().chain(&cc).all(|a| !st.is_me(&a.addr)), "none of yours: {to:?} {cc:?}");
        let sent = c.to_message(&st, 999, Role::Drafts);
        assert_eq!(sent.from.full(), "Sam <ops@harbourworks.example>");
        assert_eq!(st.accounts[acct].signature_of(&c.from), "The ops desk");
        assert_eq!(st.accounts[acct].from("sam@harbourworks.example").name, "Samuel");
        assert_eq!(st.accounts[acct].signature_of("sam@harbourworks.example"), st.accounts[acct].signature);
        // A draft opens as it was left; once the alias is gone, as the account.
        st.messages.push(sent);
        let draft = st.messages.len() - 1;
        assert_eq!(Compose::from_draft(&st, draft).address(&st), "ops@harbourworks.example");
        st.accounts[acct].aliases.clear();
        assert_eq!(Compose::from_draft(&st, draft).address(&st), me);
    }

    #[test]
    fn suggestions_and_accept() {
        let st = Store::demo();
        let contacts = st.contacts();
        let mut c = Compose::new(0, "");
        c.field = Field::To;
        for ch in "pri".chars() {
            c.handle(&KeyEvent::new(KeyCode::Char(ch), KeyModifiers::empty()), &contacts, &mut Clip::default());
        }
        assert_eq!(c.suggestions.first().map(|a| a.addr.as_str()), Some("priya@harbourworks.example"));
        c.handle(&KeyEvent::new(KeyCode::Enter, KeyModifiers::empty()), &contacts, &mut Clip::default());
        assert_eq!(c.to.text(), "Priya Raman <priya@harbourworks.example>, ");
    }

    #[test]
    fn your_own_addresses_come_last() {
        let mut st = Store::demo();
        let me = st.accounts[0].address.clone();
        let (user, domain) = me.split_once('@').unwrap();
        // Somebody at your provider whose address starts as yours does, and
        // old mail that had yours in quotes.
        let other = format!("{user}ng@{domain}");
        st.messages[0].to = vec![Addr::new("", &other), Addr::written(&format!("'{me}'"), &format!("'{me}'"))];
        st.messages[0].deleted = false;
        let contacts = st.contacts();
        let is_mine = |c: &&Contact| st.is_me(&c.addr.addr);
        assert!(contacts.iter().all(|c| c.mine == st.is_me(&c.addr.addr)));
        assert_eq!(contacts.iter().filter(is_mine).count(), st.identities().len(), "each once");
        let mut c = Compose::new(0, "");
        c.field = Field::To;
        let mut offered = |typed: &str| {
            c.to.set(typed);
            c.suggest(&contacts);
            c.suggestions.iter().map(|a| a.addr.clone()).collect::<Vec<_>>()
        };
        let all = offered(user);
        let at = |a: &str| all.iter().position(|x| x == a);
        assert!(at(&other).is_some() && at(&me).is_none_or(|i| at(&other) < Some(i)), "{all:?}");
        assert_eq!(offered(&me), std::slice::from_ref(&me), "the one address, without quotes");
        assert!(offered(&format!("{me}, {me}x")).is_empty());
    }

    #[test]
    fn tab_skips_empty_copies() {
        let mut c = Compose::new(0, "");
        c.field = Field::To;
        c.tab(1);
        assert_eq!(c.field, Field::Subject);
        c.move_field(-1);
        assert_eq!(c.field, Field::Bcc, "arrows still reach Bcc");
        c.cc.set("a@b.example");
        c.field = Field::To;
        c.tab(1);
        assert_eq!(c.field, Field::Cc);
    }

    #[test]
    fn checks_before_sending() {
        let mut c = Compose::new(0, "");
        assert!(c.check().is_err());
        c.to.set("ada@lindqvist.example");
        assert!(matches!(c.check(), Ok(Some(_))), "empty subject asks first");
        c.subject.set("Hi");
        c.body = TextArea::new("I've attached the photos");
        assert!(matches!(c.check(), Ok(Some(_))), "forgotten attachment");
        c.body = TextArea::new("See you Saturday");
        assert_eq!(c.check(), Ok(None));
    }

    #[test]
    fn marks_on_marks_have_no_space_between() {
        assert_eq!(quote("a\n\n> b\n>\n> > c\n>> d"), "> a\n>\n>> b\n>>\n>>> c\n>>> d");
        // A draft from before: the lines that aren't re-wrapped as well.
        let old = "> > one\n> > two\n> >\n> > - item\n> >\n> > three\n> > four";
        let new = ">> one two\n>>\n>> - item\n>>\n>> three four";
        let mut c = Compose::new(0, "");
        c.field = Field::Body;
        c.body = TextArea::new(old);
        c.body.select((0, 0), (6, 8));
        assert!(c.rewrap());
        assert_eq!(c.body.text(), new);
        assert!(c.body.undo() && c.body.text() == old);
        // A paragraph at a time, the empty lines on the way.
        c.body = TextArea::new("> > one\n> > two\n> >\n> > three\n> > four");
        c.body.set_cursor(0, 0);
        assert!(c.rewrap() && c.rewrap());
        assert_eq!(c.body.text(), ">> one two\n>>\n>> three four");
        // Only marks to tidy is still something done.
        c.body = TextArea::new("> > - item\n> >");
        c.body.select((0, 0), (1, 3));
        assert!(c.rewrap());
        assert_eq!(c.body.text(), ">> - item\n>>");
    }

    #[test]
    fn rewrapping_walks_down_a_quote() {
        let quote = "> one two\n> three\n>\n> - a list\n> stays\n>\n> four\n> five\n\nmine";
        let mut c = Compose::new(0, "");
        c.body = TextArea::new(quote);
        assert!(!c.rewrap(), "the cursor isn't in the text");
        c.field = Field::Body;
        assert!(c.in_quote() && c.rewrap() && c.dirty);
        assert!(c.body.text().starts_with("> one two three\n>\n> - a list\n> stays\n"));
        assert_eq!(c.body.cursor(), (1, 0));
        assert!(!c.rewrap(), "next is a list");
        // From an empty line, the next paragraph; then on to the last.
        c.body.set_cursor(4, 0);
        assert!(c.rewrap() && c.body.text().ends_with("\n> four five\n\nmine"));
        assert!(c.rewrap() && !c.in_quote());
        assert_eq!(c.body.cursor(), (7, 4));
        // Each was a step to undo, and going over tidy text isn't one.
        assert!(c.body.undo() && c.body.undo() && !c.body.undo());
        assert_eq!(c.body.text(), quote);
        // Everything selected, at once.
        c.body.select((0, 3), (7, 2));
        assert!(c.rewrap());
        assert_eq!(c.body.text(), "> one two three\n>\n> - a list\n> stays\n>\n> four five\n\nmine");
        assert_eq!(c.body.cursor(), (6, 0));
        assert!(!c.selecting() && c.body.undo());
        assert_eq!(c.body.text(), quote);
    }

    #[test]
    fn signature_follows_account() {
        let mut c = Compose::new(2, "Harbourworks · Operations");
        c.set_from(3, "", "Studio — type & identity");
        assert!(c.body.text().contains("Studio — type & identity"));
        assert!(!c.body.text().contains("Harbourworks"));
    }
}
