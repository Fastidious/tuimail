//! Application state, actions and input handling.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::PathBuf;
use std::time::{Duration, Instant};

use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
use ratatui::layout::{Position, Rect};

use crate::color::Depth;
use crate::compose::{Clip, Compose, Field, Remedy, Spot};
use crate::data::{Attachment, Contact, Message, Role, Store};
use crate::editor::{LineInput, Outcome, Place};
use crate::fuzzy;
use crate::glyphs::IconSet;
use crate::keys::{Action, Key, Keymap, Scope};
use crate::search;
use crate::theme::{THEMES, Theme};
use crate::ui::fmt::{self, Bucket, bucket};

/// How long a message must stay on screen before it counts as read.
/// How far the wall clock may run ahead of the monotonic one before it
/// counts as a sleep.
const SLEPT: Duration = Duration::from_secs(20);
const READ_DWELL: Duration = Duration::from_millis(1200);
const TOAST_FOR: Duration = Duration::from_millis(2600);
pub(crate) const DOUBLE_CLICK: Duration = Duration::from_millis(400);
const AUTOSAVE_AFTER: Duration = Duration::from_secs(2);

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Focus {
    Sidebar,
    List,
    Reader,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum View {
    Flat,
    Threaded,
}

#[derive(Clone, Debug)]
pub struct MsgRow {
    pub id: usize,
    pub depth: u8,
    /// One entry per ancestor level below the root: draw a guide line there?
    pub guides: Vec<bool>,
    pub last: bool,
    /// Thread size, set on the first row of a thread in threaded view.
    pub count: usize,
}

#[derive(Clone, Debug)]
pub enum Row {
    Header(Bucket),
    /// The space above a header.
    Gap,
    Msg(MsgRow),
}

/// A header right above its messages, with space over it unless it's the first.
fn push_header(rows: &mut Vec<Row>, b: Bucket) {
    if !rows.is_empty() {
        rows.push(Row::Gap);
    }
    rows.push(Row::Header(b));
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Target {
    Link(String),
    Attachment(usize),
    Save(usize),
    /// "Load pictures from the web" for the message being read.
    LoadPictures,
    /// "▸ 38 more quoted lines": show them.
    Unfold,
    /// "unsubscribe" on mail from a list.
    Unsubscribe,
    /// "+2 more" in the short header: show the full one.
    FullHeader,
}

#[derive(Default)]
pub struct Hits {
    pub sidebar: Vec<(Rect, usize)>,
    pub list: Vec<(Rect, usize)>,
    pub reader: Vec<(Rect, Target)>,
    pub overlay: Vec<(Rect, usize)>,
    pub overlay_area: Rect,
    pub compose_area: Rect,
    pub compose_fields: Vec<(Rect, Field)>,
    /// Text a click can go into, and how far down or sideways it's scrolled.
    pub compose_text: Vec<(Rect, Field, usize)>,
    pub suggestions: Vec<(Rect, usize)>,
    /// Words marked as misspelt, and the list open under one.
    pub misspelt: Vec<(Rect, Spot)>,
    pub remedies: Vec<(Rect, usize)>,
    pub sidebar_area: Rect,
    pub list_area: Rect,
    pub reader_area: Rect,
    pub side_handle: Option<u16>,
    pub list_handle: Option<u16>,
    pub body_top: u16,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Divider {
    Sidebar,
    List,
}

#[derive(Clone, Debug)]
pub enum Cmd {
    Run(Action),
    Folder(usize),
    Theme(usize),
    Search(String),
    Message(usize, String),
    Open(Target),
}

pub struct Item {
    pub cmd: Cmd,
    pub group: &'static str,
    pub label: String,
    pub detail: String,
    pub hits: Vec<usize>,
}

/// The palette's actions by what they're for, everyday ones first. The first
/// section is only there while writing.
const SECTIONS: &[(&str, &[Action])] = &[
    (
        "This draft",
        &[
            Action::Send,
            Action::SaveDraft,
            Action::Attach,
            Action::Preview,
            Action::PlainText,
            Action::Encrypt,
            Action::SignOnly,
            Action::LookupKeys,
            Action::FixSpelling,
            Action::SelectText,
            Action::CopyText,
            Action::Rewrap,
            Action::Maximise,
        ],
    ),
    (
        "Write",
        &[Action::New, Action::Reply, Action::ReplyAll, Action::Forward, Action::HtmlDefault, Action::CheckSpelling],
    ),
    (
        "Organise",
        &[
            Action::Archive,
            Action::Delete,
            Action::Move,
            Action::Labels,
            Action::Star,
            Action::ToggleRead,
            Action::Spam,
            Action::NotSpam,
            Action::StopWaiting,
            Action::Unsubscribe,
            Action::SelectAll,
            Action::MarkAllRead,
            Action::Undo,
        ],
    ),
    (
        "Read",
        &[
            Action::ToggleHtml,
            Action::OpenHtml,
            Action::OpenText,
            Action::LoadPictures,
            Action::FullHeader,
            Action::AllHeaders,
            Action::Maximise,
            Action::SelectText,
            Action::CopyText,
            Action::SearchServer,
        ],
    ),
    ("View", &[Action::ToggleThreads, Action::ToggleSidebar, Action::NextTheme, Action::NextIcons, Action::NextDepth]),
    (
        "Manage folders",
        &[
            Action::NewFolder,
            Action::RenameFolder,
            Action::DeleteFolder,
            Action::ToggleMute,
            Action::EmptyTrash,
            Action::EmptySpam,
        ],
    ),
    ("Accounts", &[Action::Sync, Action::AddAccount, Action::AccountSettings, Action::SignIn, Action::RemoveAccount]),
    ("PGP", &[Action::PgpKeys, Action::MakeKey, Action::ImportKey, Action::ExportKey, Action::BackupKey]),
    ("tuimail", &[Action::Help, Action::About, Action::Quit]),
];

pub struct Palette {
    pub input: LineInput,
    pub items: Vec<Item>,
    pub sel: usize,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum PickKind {
    Move,
    Labels,
}

pub struct Picker {
    pub kind: PickKind,
    pub input: LineInput,
    /// (label, folder index)
    pub all: Vec<(String, usize)>,
    /// (index into `all`, matched positions)
    pub shown: Vec<(usize, Vec<usize>)>,
    pub sel: usize,
    pub targets: Vec<usize>,
}

pub struct FileEntry {
    pub name: String,
    pub dir: bool,
    pub size: u64,
}

/// What a picked file is for.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum FilePurpose {
    Attach,
    ImportKey,
}

pub struct Files {
    pub purpose: FilePurpose,
    pub dir: PathBuf,
    pub entries: Vec<FileEntry>,
    pub shown: Vec<(usize, Vec<usize>)>,
    pub input: LineInput,
    pub sel: usize,
    pub error: Option<String>,
}

pub enum Overlay {
    /// The keys reference, at a page.
    Help(usize),
    /// What tuimail is, and which version.
    About,
    Palette(Palette),
    Pick(Picker),
    Files(Files),
    Account(Box<crate::addaccount::AccountForm>),
    Ask(Box<crate::crypt::Ask>),
    Confirm(Box<crate::lists::Confirm>),
    /// A name for a folder.
    FolderName(Box<crate::folders::NameForm>),
    AccountSettings(Box<crate::accounts::Settings>),
    Keys(crate::crypt::KeyList),
    /// Every header of a message.
    Headers(Box<crate::headers::Headers>),
}

#[derive(Clone)]
pub struct Snapshot {
    pub folder: Role,
    pub mailbox: String,
    pub labels: Vec<String>,
    pub unread: bool,
    pub flagged: bool,
    pub deleted: bool,
}

impl Snapshot {
    pub fn of(m: &Message) -> Snapshot {
        Snapshot {
            folder: m.folder,
            mailbox: m.mailbox.clone(),
            labels: m.labels.clone(),
            unread: m.unread,
            flagged: m.flagged,
            deleted: m.deleted,
        }
    }

    fn restore(self, m: &mut Message) {
        m.folder = self.folder;
        m.mailbox = self.mailbox;
        m.labels = self.labels;
        m.unread = self.unread;
        m.flagged = self.flagged;
        m.deleted = self.deleted;
    }
}

pub(crate) enum Undo {
    State {
        label: String,
        before: Vec<(usize, Snapshot)>,
    },
    Sent {
        id: usize,
        original: Option<(usize, bool)>,
        compose: Box<Compose>,
    },
    /// Waits stopped, as `waiting::Stopped` knows them.
    Waiting {
        label: String,
        keys: Vec<String>,
    },
    /// A message in the outbox, by its outbox id.
    Queued {
        id: String,
        compose: Box<Compose>,
    },
}

pub struct Settings {
    pub reply_top: bool,
    pub signatures: HashMap<String, String>,
    /// How long a sent message waits, so undo can take it back.
    pub send_delay: Duration,
    /// Show the HTML of messages that also have plain text.
    pub prefer_html: bool,
    /// New mail goes with an HTML part made from its Markdown.
    pub send_html: bool,
    /// Offer to load pictures from the web (never automatic).
    pub remote_images: bool,
    /// Send your public key in an Autocrypt header.
    pub autocrypt: bool,
    pub notifications: crate::notify::Mode,
    /// Mark misspelt words as you write.
    pub spelling: bool,
}

impl Default for Settings {
    fn default() -> Self {
        Settings {
            reply_top: true,
            signatures: HashMap::new(),
            send_delay: Duration::from_secs(10),
            prefer_html: false,
            send_html: true,
            remote_images: true,
            autocrypt: true,
            notifications: crate::notify::Mode::On,
            spelling: true,
        }
    }
}

pub struct Options {
    pub theme: usize,
    pub icons: IconSet,
    pub depth: Option<Depth>,
    pub threaded: bool,
}

pub struct App {
    pub store: Store,
    pub keymap: Keymap,
    pub settings: Settings,
    pub theme: usize,
    pub icons: IconSet,
    pub depth: Depth,
    pub focus: Focus,
    pub view: View,
    pub folder: usize,
    pub search: Option<String>,
    pub rows: Vec<Row>,
    pub sel: Option<usize>,
    /// How to tell the terminal about new mail, if it can be told.
    pub osc: Option<crate::notify::Osc>,
    pub in_tmux: bool,
    /// Whether the terminal has focus, once it has said; when you last
    /// pressed or clicked something.
    pub focused: Option<bool>,
    pub last_input: Option<Instant>,
    /// Notifications waiting to be written between frames.
    pub notices: Vec<String>,
    /// The clocks at the last tick, to notice a sleep.
    pub(crate) clocks: Option<(std::time::SystemTime, Instant)>,
    /// Invitations in messages, as they're read.
    pub invites: HashMap<usize, crate::invite::State>,
    /// One-click unsubscribes on their way.
    pub unsubscribing: Vec<crate::lists::Pending>,
    /// What you've stopped waiting for an answer to.
    pub stopped: crate::waiting::Stopped,
    /// Messages whose long quotes you've unfolded.
    pub unfolded: HashSet<usize>,
    /// Messages marked to act on together (Shift+↑↓, Ctrl+A, Ctrl+click).
    pub marked: std::collections::BTreeSet<usize>,
    /// Where a Shift run of marks began.
    mark_anchor: Option<usize>,
    pub list_offset: usize,
    pub list_page: usize,
    pub sidebar_offset: usize,
    pub reader_scroll: u16,
    pub reader_max: u16,
    pub reader_page: u16,
    pub filter: String,
    pub overlay: Option<Overlay>,
    pub compose: Option<Box<Compose>>,
    pub contacts: Vec<Contact>,
    pub sidebar_visible: bool,
    /// The reader shows every recipient, label and attachment, at the
    /// cost of a header that changes height from message to message.
    pub full_header: bool,
    /// The message takes most of the room: the folders shrink to the rail
    /// and the list to a few rows.
    pub big_reader: bool,
    /// The compose window takes most of the room.
    pub big_compose: bool,
    /// Whether choices made here (theme, icons, threads, panes) go back
    /// into the config file: not with --no-config, in a test, or in a
    /// picture of one frame.
    pub remember: bool,
    /// Choices not yet written back, and when to write them: a moment
    /// after the last, so a run of F2 presses is one write.
    pub(crate) unsaved: std::collections::BTreeSet<&'static str>,
    pub(crate) save_due: bool,
    /// Set each frame: the folders panel is the narrow rail of dots.
    pub rail: bool,
    pub sidebar_w: u16,
    pub list_pct: u16,
    pub drag: Option<Divider>,
    /// Where in which field's text the pointer went down.
    text_drag: Option<(Field, Place)>,
    /// Cut while writing, or copied anywhere.
    pub(crate) clip: Clip,
    /// The text of the message being read, and what's selected in it.
    pub read: crate::reading::Reader,
    pub toast: Option<(String, Instant, bool)>,
    pub dwell: Option<Instant>,
    pub last_click: Option<(Instant, usize)>,
    pub(crate) undo: Vec<Undo>,
    keep_pos: Option<usize>,
    pub hits: Hits,
    /// Pages in the keys overlay, as last drawn.
    pub help_pages: usize,
    pub quit: bool,
    /// Sync with real accounts; None for the demo mailbox.
    pub live: Option<crate::live::Live>,
    /// Something to do once a message's text has arrived.
    pub after_body: Option<(usize, crate::live::Then)>,
    /// Messages whose pictures from the web you asked to see.
    pub web_ok: std::collections::HashSet<usize>,
    pub pictures: crate::pictures::Pictures,
    pub crypt: crate::crypt::Crypt,
    pub spell: crate::spell::Spelling,
    /// HTML read once per message: (message, hash of the HTML, the result).
    pub html_docs: std::cell::RefCell<HashMap<usize, (u64, std::rc::Rc<crate::html::Doc>)>>,
}

const OPENER: &str = if cfg!(target_os = "macos") { "open" } else { "xdg-open" };

/// Set while drawing frames for screenshots and tests: nothing opens.
pub static STAY_INSIDE: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(cfg!(test));

/// Open a file or a web address with what the system uses for it.
pub fn open_outside(what: &str) -> bool {
    if STAY_INSIDE.load(std::sync::atomic::Ordering::Relaxed) {
        return true;
    }
    spawn_opener(what)
}

/// The system's opener, started and left to it.
pub fn spawn_opener(what: &str) -> bool {
    std::process::Command::new(OPENER)
        .arg(what)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .is_ok()
}

impl App {
    pub fn new(opts: Options, keymap: Keymap, settings: Settings) -> Self {
        let mut store = Store::demo();
        for a in store.accounts.iter_mut() {
            if let Some(sig) = settings.signatures.get(&a.address) {
                a.signature = sig.clone();
            }
        }
        App::with_store(store, None, opts, keymap, settings)
    }

    pub fn with_store(
        store: Store,
        live: Option<crate::live::Live>,
        opts: Options,
        keymap: Keymap,
        settings: Settings,
    ) -> Self {
        let mut app = App {
            store,
            keymap,
            settings,
            theme: opts.theme,
            icons: opts.icons,
            depth: opts.depth.unwrap_or_else(Depth::detect),
            focus: Focus::List,
            view: if opts.threaded { View::Threaded } else { View::Flat },
            folder: 0,
            search: None,
            rows: Vec::new(),
            sel: None,
            marked: Default::default(),
            mark_anchor: None,
            stopped: Default::default(),
            unfolded: Default::default(),
            unsubscribing: Vec::new(),
            invites: HashMap::new(),
            clocks: None,
            osc: None,
            in_tmux: false,
            focused: None,
            last_input: None,
            notices: Vec::new(),
            list_offset: 0,
            list_page: 10,
            sidebar_offset: 0,
            reader_scroll: 0,
            reader_max: 0,
            reader_page: 10,
            filter: String::new(),
            overlay: None,
            compose: None,
            contacts: Vec::new(),
            sidebar_visible: true,
            full_header: false,
            big_reader: false,
            big_compose: false,
            remember: false,
            unsaved: Default::default(),
            save_due: false,
            rail: false,
            sidebar_w: 26,
            list_pct: 45,
            drag: None,
            text_drag: None,
            clip: Clip::default(),
            read: Default::default(),
            toast: None,
            dwell: None,
            last_click: None,
            undo: Vec::new(),
            keep_pos: None,
            hits: Hits::default(),
            help_pages: 1,
            quit: false,
            live,
            after_body: None,
            web_ok: Default::default(),
            pictures: Default::default(),
            html_docs: Default::default(),
            crypt: Default::default(),
            spell: Default::default(),
        };
        app.rebuild();
        app
    }

    pub fn theme(&self) -> &'static Theme {
        &THEMES[self.theme % THEMES.len()]
    }

    /// Note a choice to write back into the config file. The next tick
    /// does, which comes before the next frame: a choice you can see is one
    /// that's kept, even if the terminal's window closes right after.
    pub(crate) fn chose(&mut self, key: &'static str) {
        self.unsaved.insert(key);
        self.save_due = true;
    }

    /// Write the choices made since the last time into the config file,
    /// so tuimail opens next time as it was left. Only what was chosen
    /// here is written: a colour depth found out from this terminal, or a
    /// flag given for one run, stays out of it.
    pub fn save_choices(&mut self) -> Result<(), String> {
        self.save_due = false;
        let keys = std::mem::take(&mut self.unsaved);
        if keys.is_empty() || !self.remember || STAY_INSIDE.load(std::sync::atomic::Ordering::Relaxed) {
            return Ok(());
        }
        let mut kept = crate::config::remember(&self.choices(&keys));
        // Muted folders are in their accounts' tables; the demo's aren't kept.
        if kept.is_ok() && keys.contains("muted") && self.live.is_some() {
            let muted: Vec<_> = self.store.accounts.iter().map(|a| (a.address.as_str(), a.muted.as_slice())).collect();
            kept = crate::config::remember_muted(&muted);
        }
        if kept.is_err() {
            // Tried again with the next choice, and on quitting.
            self.unsaved.extend(keys);
        }
        kept
    }

    /// The config file's name and value for each choice.
    pub(crate) fn choices(
        &self,
        keys: &std::collections::BTreeSet<&'static str>,
    ) -> Vec<(&'static str, crate::config::Setting)> {
        use crate::config::Setting::{Flag, Number, Text};
        keys.iter()
            .filter_map(|&k| {
                let v = match k {
                    "theme" => Text(self.theme().config_name()),
                    "icons" => Text(self.icons.config_name().into()),
                    "color" => Text(self.depth.config_name().into()),
                    "threaded" => Flag(self.view == View::Threaded),
                    "full_header" => Flag(self.full_header),
                    "maximise_reading" => Flag(self.big_reader),
                    "maximise_writing" => Flag(self.big_compose),
                    "send_html" => Flag(self.settings.send_html),
                    "prefer_html" => Flag(self.settings.prefer_html),
                    "spelling" => Flag(self.settings.spelling),
                    "folders" => Flag(self.sidebar_visible),
                    "folders_width" => Number(self.sidebar_w.into()),
                    "list_height" => Number(self.list_pct.into()),
                    _ => return None,
                };
                Some((k, v))
            })
            .collect()
    }

    pub fn toast(&mut self, msg: impl Into<String>) {
        self.toast = Some((msg.into(), Instant::now(), false));
    }

    pub fn warn(&mut self, msg: impl Into<String>) {
        self.toast = Some((msg.into(), Instant::now(), true));
    }

    /// The action that opens the palette from here.
    fn palette_action(&self) -> Action {
        if self.compose.is_some() { Action::WritingPalette } else { Action::Palette }
    }

    /// The key that opens the palette from here, or "" if it has none.
    pub fn palette_key(&self) -> String {
        self.keymap.hint(self.palette_action())
    }

    /// A message as it's shown: the palette's key in it ("Ctrl+K › …") is
    /// the one that works here.
    pub fn keyed(&self, text: &str) -> String {
        match self.palette_key() {
            k if k.is_empty() => text.to_string(),
            k => text.replace("Ctrl+K ›", &format!("{k} ›")),
        }
    }

    pub(crate) fn undo_hint(&self) -> String {
        format!("{} undo", self.keymap.hint(Action::Undo))
    }

    // ── rows ─────────────────────────────────────────────────────────────

    pub fn in_view(&self, m: &Message) -> bool {
        match &self.search {
            Some(q) => {
                let q = search::parse(q);
                // What was found by its text counts too.
                let fts = self.live.as_ref().and_then(|l| l.fts.as_ref()).filter(|(w, _)| *w == q.words());
                q.matches_with(&self.store, m, fts.map(|(_, hits)| hits))
            }
            None => self.store.in_folder(&self.store.folders[self.folder], m),
        }
    }

    pub fn rebuild(&mut self) {
        self.store.waiting = crate::waiting::find(&self.store, &self.stopped);
        let query = self.search.as_deref().map(search::parse);
        let words = query.as_ref().map(|q| q.words()).unwrap_or_default();
        let fts = match self.live.as_mut() {
            Some(l) if !words.is_empty() => Some(l.search(&words)),
            _ => None,
        };
        let st = &self.store;
        let folder = &st.folders[self.folder];
        let q = self.filter.to_lowercase();
        let matches = |id: usize| {
            if q.is_empty() {
                return true;
            }
            let m = &st.messages[id];
            [&m.subject, &m.from.name, &m.from.addr, &m.body].iter().any(|s| s.to_lowercase().contains(&q))
        };
        let in_view: Vec<usize> = st
            .messages
            .iter()
            .filter(|m| match &query {
                Some(q) => q.matches_with(st, m, fts),
                None => st.in_folder(folder, m),
            })
            .map(|m| m.id)
            .collect();

        let mut rows = Vec::new();
        match self.view {
            View::Flat => {
                let mut ids: Vec<usize> = in_view.into_iter().filter(|&id| matches(id)).collect();
                ids.sort_by_key(|&id| std::cmp::Reverse(st.messages[id].date));
                let mut last: Option<Bucket> = None;
                for id in ids {
                    let b = bucket(&st.messages[id].date, &st.now);
                    if last.as_ref() != Some(&b) {
                        push_header(&mut rows, b.clone());
                        last = Some(b);
                    }
                    rows.push(Row::Msg(MsgRow { id, depth: 0, guides: vec![], last: true, count: 0 }));
                }
            }
            View::Threaded => {
                let mut threads: BTreeMap<usize, Vec<usize>> = BTreeMap::new();
                for &id in &in_view {
                    threads.entry(st.messages[id].thread).or_default().push(id);
                }
                // Conversation view: pull in your own replies from Sent.
                let conversational =
                    query.is_none() && !matches!(folder.role, Role::Sent | Role::Drafts | Role::Spam | Role::Trash);
                if conversational {
                    let present: HashSet<usize> = in_view.iter().copied().collect();
                    for m in st.messages.iter().filter(|m| m.folder == Role::Sent && !m.deleted) {
                        if present.contains(&m.id) {
                            continue;
                        }
                        if let Some(members) = threads.get_mut(&m.thread)
                            && members.iter().any(|&o| st.messages[o].account == m.account)
                        {
                            members.push(m.id);
                        }
                    }
                }
                let mut list: Vec<(usize, Vec<usize>)> =
                    threads.into_iter().filter(|(_, ids)| ids.iter().any(|&id| matches(id))).collect();
                let latest = |ids: &Vec<usize>| ids.iter().map(|&i| st.messages[i].date).max();
                list.sort_by_key(|a| std::cmp::Reverse(latest(&a.1)));

                let mut last: Option<Bucket> = None;
                for (_, mut ids) in list {
                    ids.sort_by_key(|&i| st.messages[i].date);
                    let newest = ids.iter().map(|&i| st.messages[i].date).max().unwrap_or(st.now);
                    let b = bucket(&newest, &st.now);
                    if last.as_ref() != Some(&b) {
                        push_header(&mut rows, b.clone());
                        last = Some(b);
                    }
                    let set: HashSet<usize> = ids.iter().copied().collect();
                    let mut children: HashMap<usize, Vec<usize>> = HashMap::new();
                    let mut roots = Vec::new();
                    for &id in &ids {
                        let mut p = st.messages[id].parent;
                        while let Some(pid) = p {
                            if set.contains(&pid) {
                                break;
                            }
                            p = st.messages[pid].parent;
                        }
                        match p {
                            Some(pid) => children.entry(pid).or_default().push(id),
                            None => roots.push(id),
                        }
                    }
                    let count = ids.len();
                    for (i, root) in roots.iter().enumerate() {
                        walk(*root, &children, 0, Vec::new(), true, if i == 0 { count } else { 0 }, &mut rows);
                    }
                }
            }
        }
        self.rows = rows;
        if !self.marked.is_empty() {
            let listed: HashSet<usize> = self.msg_ids().into_iter().collect();
            self.marked.retain(|id| listed.contains(id));
            if self.marked.is_empty() {
                self.mark_anchor = None;
            }
        }
        let still_there = self.sel.is_some_and(|id| self.row_of(id).is_some());
        if !still_there {
            let ids = self.msg_ids();
            self.sel = match self.keep_pos.take() {
                Some(p) if !ids.is_empty() => Some(ids[p.min(ids.len() - 1)]),
                _ => ids.first().copied(),
            };
            self.reader_scroll = 0;
            self.dwell = self.sel.map(|_| Instant::now());
        }
        self.keep_pos = None;
    }

    pub(crate) fn msg_ids(&self) -> Vec<usize> {
        self.rows
            .iter()
            .filter_map(|r| match r {
                Row::Msg(m) => Some(m.id),
                _ => None,
            })
            .collect()
    }

    pub fn row_of(&self, id: usize) -> Option<usize> {
        self.rows.iter().position(|r| matches!(r, Row::Msg(m) if m.id == id))
    }

    /// How many messages a page up and a page down are from the selected
    /// one. The list holds `list_page` rows, headers and the space above
    /// them too, so both ends of a page are on screen and no mail is skipped.
    fn pages(&self) -> (isize, isize) {
        let Some(s) = self.sel.and_then(|id| self.row_of(id)) else { return (1, 1) };
        let msgs = |rows: &[Row]| rows.iter().filter(|r| matches!(r, Row::Msg(_))).count().max(1) as isize;
        // Going up, a message can bring its header with it.
        let top = (s + 2).saturating_sub(self.list_page).min(s);
        let bottom = (s + self.list_page).clamp(s + 1, self.rows.len());
        (msgs(&self.rows[top..s]), msgs(&self.rows[s + 1..bottom]))
    }

    fn sel_pos(&self) -> Option<usize> {
        let id = self.sel?;
        self.msg_ids().iter().position(|&m| m == id)
    }

    pub(crate) fn select_id(&mut self, id: usize) {
        if self.sel != Some(id) {
            self.sel = Some(id);
            self.reader_scroll = 0;
            self.dwell = Some(Instant::now());
        }
    }

    fn move_sel(&mut self, delta: isize) {
        let ids = self.msg_ids();
        if ids.is_empty() {
            return;
        }
        let cur = self.sel.and_then(|id| ids.iter().position(|&m| m == id)).unwrap_or(0) as isize;
        let next = (cur.saturating_add(delta)).clamp(0, ids.len() as isize - 1) as usize;
        self.select_id(ids[next]);
    }

    /// Shift+↑↓: move, marking everything from where the run began.
    fn extend_marks(&mut self, delta: isize) {
        let Some(start) = self.sel else { return };
        let anchor = *self.mark_anchor.get_or_insert(start);
        self.move_sel(delta);
        self.mark_run(anchor);
    }

    /// Mark everything between the anchor and the selection.
    fn mark_run(&mut self, anchor: usize) {
        let Some(sel) = self.sel else { return };
        let ids = self.msg_ids();
        let (Some(a), Some(b)) = (ids.iter().position(|&i| i == anchor), ids.iter().position(|&i| i == sel)) else {
            return;
        };
        let (lo, hi) = (a.min(b), a.max(b));
        self.marked = ids[lo..=hi].iter().copied().collect();
        self.mark_anchor = Some(anchor);
    }

    /// Ctrl+click: one message in or out of the marks.
    pub(crate) fn toggle_mark(&mut self, id: usize) {
        if self.marked.is_empty()
            && let Some(sel) = self.sel.filter(|&s| s != id)
        {
            // The one you were on is part of what you're gathering.
            self.marked.insert(sel);
        }
        if !self.marked.remove(&id) {
            self.marked.insert(id);
        }
        self.mark_anchor = Some(id);
        self.select_id(id);
    }

    /// Shift+click: everything from the anchor to here.
    pub(crate) fn mark_to(&mut self, id: usize) {
        let anchor = self.mark_anchor.or(self.sel).unwrap_or(id);
        self.select_id(id);
        self.mark_run(anchor);
    }

    fn mark_all(&mut self) {
        self.marked = self.msg_ids().into_iter().collect();
        self.mark_anchor = self.sel;
        let n = self.marked.len();
        self.toast(format!("{n} selected · Esc clears"));
    }

    pub fn clear_marks(&mut self) -> bool {
        self.mark_anchor = None;
        !std::mem::take(&mut self.marked).is_empty()
    }

    /// Folders the sidebar lets you walk through right now.
    pub fn sidebar_folders(&self) -> Vec<usize> {
        if self.rail {
            self.store
                .folders
                .iter()
                .enumerate()
                .filter(|(_, f)| f.role.is_unified() || f.role == Role::Inbox)
                .map(|(i, _)| i)
                .collect()
        } else {
            (0..self.store.folders.len()).collect()
        }
    }

    pub fn select_folder(&mut self, idx: usize) {
        if idx >= self.store.folders.len() || (idx == self.folder && self.search.is_none()) {
            return;
        }
        self.folder = idx;
        self.search = None;
        self.filter.clear();
        self.sel = None;
        self.list_offset = 0;
        self.rebuild();
    }

    fn step_folder(&mut self, delta: isize) {
        let list = self.sidebar_folders();
        let cur = list.iter().position(|&f| f == self.folder).unwrap_or(0) as isize;
        let next = cur.saturating_add(delta).clamp(0, list.len() as isize - 1) as usize;
        self.select_folder(list[next]);
    }

    /// The messages an action applies to: the selected one, or in threaded
    /// view the whole conversation as it appears in this folder.
    pub(crate) fn targets(&self) -> Vec<usize> {
        if !self.marked.is_empty() {
            let mut ids: Vec<usize> = self.msg_ids().into_iter().filter(|i| self.marked.contains(i)).collect();
            if self.view == View::Threaded {
                let threads: HashSet<usize> = ids.iter().map(|&i| self.store.messages[i].thread).collect();
                ids =
                    self.msg_ids().into_iter().filter(|&i| threads.contains(&self.store.messages[i].thread)).collect();
            }
            return ids;
        }
        let Some(id) = self.sel else { return Vec::new() };
        if self.view == View::Threaded {
            let thread = self.store.messages[id].thread;
            self.msg_ids()
                .into_iter()
                .filter(|&i| self.store.messages[i].thread == thread && self.in_view(&self.store.messages[i]))
                .collect()
        } else {
            vec![id]
        }
    }

    fn signature_for(&self, account: usize) -> String {
        self.store.accounts[account].signature.clone()
    }

    // ── time ─────────────────────────────────────────────────────────────

    pub fn tick(&mut self) {
        if self.save_due
            && let Err(e) = self.save_choices()
        {
            self.warn(format!("Couldn't remember that for next time: {e}"));
        }
        // A sleep shows as the wall clock running ahead of the monotonic
        // one, which stops while the computer sleeps.
        let (wall, mono) = (std::time::SystemTime::now(), Instant::now());
        if let Some((w, m)) = self.clocks
            && let Ok(ahead) = wall.duration_since(w)
            && ahead.saturating_sub(mono - m) > SLEPT
        {
            self.woke();
        }
        self.clocks = Some((wall, mono));
        if self.overlay.is_none() && self.compose.is_none() {
            self.drag_on();
        }
        self.after_crashes();
        if let Some(t) = self.dwell
            && t.elapsed() >= READ_DWELL
            && self.compose.is_none()
        {
            self.dwell = None;
            if let Some(id) = self.sel {
                self.mark_seen(id);
            }
        }
        if let Some((_, t, warn)) = &self.toast {
            let life = if *warn { TOAST_FOR * 2 } else { TOAST_FOR };
            if t.elapsed() > life {
                self.toast = None;
            }
        }
        if let Some(c) = &self.compose
            && c.dirty
            && c.last_edit.elapsed() > AUTOSAVE_AFTER
            && !c.is_blank()
            && !c.untouched()
        {
            self.save_draft();
        }
        self.pump();
        self.poll_account();
        self.service_pictures();
        self.service_pgp();
        self.poll_unsubscribing();
        self.service_invites();
    }

    // ── actions ──────────────────────────────────────────────────────────

    pub fn run(&mut self, a: Action) {
        match a {
            Action::Quit => {
                self.keep_what_was_written();
                self.quit = true;
            }
            Action::Help => self.overlay = Some(Overlay::Help(0)),
            Action::About => self.overlay = Some(Overlay::About),
            Action::Palette | Action::WritingPalette => self.open_palette(),
            Action::NextTheme => {
                self.theme = (self.theme + 1) % THEMES.len();
                self.chose("theme");
                let t = self.theme();
                self.toast(format!("Theme: {} — {}", t.name, t.blurb));
            }
            Action::NextIcons => {
                self.icons = self.icons.next();
                self.chose("icons");
                self.toast(format!("Icons: {}", self.icons.label()));
            }
            Action::NextDepth => {
                self.depth = self.depth.next();
                self.chose("color");
                self.toast(format!("Colour: {}", self.depth.label()));
            }
            Action::ToggleSidebar => {
                self.sidebar_visible = !self.sidebar_visible;
                self.chose("folders");
                if !self.sidebar_visible && self.focus == Focus::Sidebar {
                    self.focus = Focus::List;
                }
            }
            Action::Maximise if self.compose.is_some() => {
                self.big_compose = !self.big_compose;
                self.chose("maximise_writing");
                self.toast(if self.big_compose { "Writing: maximised" } else { "Writing: usual size" });
            }
            Action::Maximise => {
                self.big_reader = !self.big_reader;
                self.chose("maximise_reading");
                // Other widths break lines elsewhere: stay at the same text.
                self.read.keep_place();
                self.toast(if self.big_reader { "Reading: maximised" } else { "Reading: usual size" });
            }
            Action::ToggleThreads => {
                self.chose("threaded");
                self.view = match self.view {
                    View::Flat => View::Threaded,
                    View::Threaded => View::Flat,
                };
                self.rebuild();
                self.toast(match self.view {
                    View::Flat => "Flat list",
                    View::Threaded => "Threaded conversations",
                });
            }
            Action::Undo => self.undo(),
            Action::New => {
                let acct = self.current_account();
                let mut c = Compose::new(acct, &self.signature_for(acct));
                c.html = self.settings.send_html;
                self.open_compose(c.begin());
            }
            Action::Reply | Action::ReplyAll | Action::Forward => {
                let Some(id) = self.sel else {
                    self.warn("Select a message first");
                    return;
                };
                if !self.need_body(id, crate::live::Then::Run(a)) {
                    return;
                }
                let from = self.store.answers_as(id);
                let sig = self.store.accounts[self.store.messages[id].account].signature_of(&from).to_string();
                // Sealed mail is answered from what it said inside.
                let kept = self.unsealed(id).map(|u| std::mem::replace(&mut self.store.messages[id], u));
                let mut c = match a {
                    Action::Forward => Compose::forward(&self.store, id, &sig),
                    _ => Compose::reply(&self.store, id, a == Action::ReplyAll, &sig, self.settings.reply_top),
                };
                // A reply answers in kind: plain text to plain text.
                c.html = self.settings.send_html
                    && (a == Action::Forward || crate::compose::has_html(&self.store.messages[id]));
                if let Some(original) = kept {
                    self.store.messages[id] = original;
                    self.carry_sealed_parts(&mut c, id);
                    if a != Action::Forward {
                        self.pgp_reply_defaults(&mut c, id);
                    }
                }
                self.open_compose(c.begin());
            }
            Action::Delete if self.sel.is_some_and(|id| self.is_queued(id)) => {
                if let Some(id) = self.sel {
                    self.unqueue_to_drafts(id);
                }
            }
            Action::Archive | Action::Move | Action::Labels | Action::Star | Action::ToggleRead
                if self.sel.is_some_and(|id| self.is_queued(id)) =>
            {
                let open = self.keymap.hint(Action::Delete);
                self.toast(format!("It hasn't gone yet · Enter edits it, {open} keeps it as a draft"));
            }
            Action::Archive => self.archive(),
            Action::Delete => self.delete(),
            Action::Move => self.open_picker(PickKind::Move),
            Action::Labels => self.open_picker(PickKind::Labels),
            Action::Star => {
                if let Some(id) = self.sel {
                    let on = !self.store.messages[id].flagged;
                    let ids = if self.marked.is_empty() { vec![id] } else { self.targets() };
                    // Several: star them all, unless they all are.
                    let on = if ids.len() > 1 { !ids.iter().all(|&i| self.store.messages[i].flagged) } else { on };
                    let label = match (on, ids.len()) {
                        (true, 1) => "Starred".to_string(),
                        (false, 1) => "Star removed".to_string(),
                        (true, n) => format!("Starred {n} messages"),
                        (false, n) => format!("Stars removed from {n} messages"),
                    };
                    self.perform(label, ids, move |m| m.flagged = on);
                }
            }
            Action::ToggleRead => {
                if let Some(id) = self.sel {
                    let ids = self.targets();
                    // Several: read them all, unless they all are.
                    let unread = if self.marked.is_empty() {
                        !self.store.messages[id].unread
                    } else {
                        !ids.iter().any(|&i| self.store.messages[i].unread)
                    };
                    self.dwell = None;
                    let what = if unread { "unread" } else { "read" };
                    let label = if self.marked.is_empty() {
                        format!("Marked {what}")
                    } else {
                        format!("Marked {} messages {what}", ids.len())
                    };
                    self.perform(label, ids, move |m| m.unread = unread);
                }
            }
            Action::OpenHtml => self.open_html(),
            Action::ToggleHtml => self.toggle_html(),
            Action::FullHeader => {
                self.full_header = !self.full_header;
                self.chose("full_header");
                self.reader_scroll = 0;
                self.toast(if self.full_header { "Full header" } else { "Short header" });
            }
            Action::AllHeaders => self.open_headers(),
            Action::LoadPictures => self.load_pictures(),
            Action::Send => self.send(),
            Action::SaveDraft => {
                if self.compose.as_ref().is_some_and(|c| c.is_blank()) {
                    self.toast("Nothing to save yet");
                } else {
                    self.save_draft();
                    // Asked for, so it stays.
                    if let Some(c) = self.compose.as_deref_mut() {
                        c.keep();
                    }
                    self.toast("Draft saved");
                }
            }
            Action::Attach => self.open_files(),
            Action::Preview => {
                if self.compose.as_deref().is_some_and(|c| !c.html && !c.preview) {
                    let k = self.keymap.hint(Action::PlainText);
                    self.toast(format!("Plain text only: it goes as you see it · {k} adds HTML"));
                    return;
                }
                if let Some(c) = self.compose.as_deref_mut() {
                    c.deselect();
                    c.preview = !c.preview;
                    c.field = Field::Body;
                    c.body.scroll = 0;
                }
            }
            Action::Sync => self.check_mail(),
            // With a cursor in the message, its text is what's here.
            Action::SelectAll if self.select_whole_message() => {}
            Action::SelectAll => self.mark_all(),
            Action::MarkAllRead => self.mark_all_read(),
            Action::Spam => self.spam(true),
            Action::NotSpam => self.spam(false),
            Action::Unsubscribe => self.ask_unsubscribe(),
            Action::StopWaiting => self.stop_waiting(),
            Action::SearchServer => self.ask_server(),
            Action::NewFolder => self.ask_new_folder(),
            Action::ToggleMute => self.toggle_mute(),
            Action::RenameFolder => self.ask_rename_folder(),
            Action::DeleteFolder => self.ask_delete_folder(),
            Action::EmptyTrash => self.ask_empty(Role::Trash),
            Action::EmptySpam => self.ask_empty(Role::Spam),
            Action::AccountSettings => self.open_account_settings(),
            Action::PgpKeys => self.open_keys(),
            Action::OpenText => self.open_text(),
            Action::RemoveAccount => self.ask_remove_account(),
            Action::AddAccount => self.open_add_account(),
            Action::SignIn => self.open_sign_in(),
            Action::MakeKey => self.make_key(),
            Action::ExportKey => self.export_key(),
            Action::BackupKey => self.backup_key(),
            Action::ImportKey => self.open_import_key(),
            Action::Encrypt => self.toggle_encrypt(),
            Action::PlainText => {
                if let Some(c) = self.compose.as_deref_mut() {
                    c.html = !c.html;
                    c.preview = false;
                    c.dirty = true;
                    c.last_edit = Instant::now();
                    let msg = if c.html {
                        "With HTML: your Markdown becomes formatting"
                    } else {
                        "Plain text only: it goes as you see it"
                    };
                    self.toast(msg);
                }
            }
            Action::HtmlDefault => {
                self.settings.send_html = !self.settings.send_html;
                self.chose("send_html");
                self.toast(if self.settings.send_html {
                    "New mail goes with HTML made from your Markdown"
                } else {
                    "New mail goes as plain text only"
                });
            }
            Action::SignOnly => self.toggle_sign(),
            Action::LookupKeys => self.lookup_keys(),
            Action::FixSpelling => self.fix_spelling(),
            Action::Rewrap => {
                if self.compose.as_deref_mut().is_some_and(|c| !c.rewrap()) {
                    let send = self.keymap.hint(Action::Send);
                    self.toast(format!("No paragraph to re-wrap here · {send} sends"));
                }
            }
            Action::SelectText => match self.compose.as_deref_mut() {
                Some(c) => c.toggle_select(),
                None => self.select_in_message(),
            },
            Action::CopyText if self.compose.is_none() => self.copy_from_message(),
            Action::CopyText => match self.compose.as_deref_mut().and_then(Compose::copy) {
                Some(text) => self.copy_out(text, "Copied · Ctrl+U pastes it".into()),
                None => self.nothing_selected(),
            },
            Action::CheckSpelling => {
                self.settings.spelling = !self.settings.spelling;
                self.chose("spelling");
                self.toast(if self.settings.spelling {
                    "Misspelt words are marked as you write"
                } else {
                    "Spelling isn't checked"
                });
                if self.compose.is_some() {
                    self.ready_spelling();
                }
            }
        }
    }

    pub(crate) fn current_account(&self) -> usize {
        self.store.folders[self.folder]
            .account
            .or_else(|| self.sel.map(|id| self.store.messages[id].account))
            .unwrap_or(0)
    }

    /// Have the selection stay where it is in the list when what's selected
    /// leaves it.
    pub(crate) fn keep_place(&mut self) {
        self.keep_pos = self.sel_pos();
    }

    fn perform(&mut self, label: String, ids: Vec<usize>, f: impl Fn(&mut Message)) {
        if ids.is_empty() {
            return;
        }
        let before: Vec<(usize, Snapshot)> = ids.iter().map(|&i| (i, Snapshot::of(&self.store.messages[i]))).collect();
        for &i in &ids {
            f(&mut self.store.messages[i]);
        }
        self.push_changes(&before);
        self.undo.push(Undo::State { label: label.clone(), before });
        self.keep_pos = self.sel_pos();
        self.rebuild();
        let hint = self.undo_hint();
        self.toast(format!("{label} · {hint}"));
    }

    fn undo(&mut self) {
        match self.undo.pop() {
            None => self.toast("Nothing to undo"),
            Some(Undo::State { label, before }) => {
                let first = before.first().map(|(i, _)| *i);
                let now: Vec<(usize, Snapshot)> =
                    before.iter().map(|(i, _)| (*i, Snapshot::of(&self.store.messages[*i]))).collect();
                let gone = |m: &Message, live: &Option<crate::live::Live>| {
                    live.as_ref().is_some_and(|l| m.key != 0 && l.gone.contains(&m.key))
                };
                let mut lost = 0;
                for (i, s) in before {
                    if gone(&self.store.messages[i], &self.live) {
                        lost += 1;
                        continue;
                    }
                    s.restore(&mut self.store.messages[i]);
                }
                self.push_changes(&now);
                self.rebuild();
                if let Some(id) = first.filter(|id| self.row_of(*id).is_some()) {
                    self.select_id(id);
                }
                if lost > 0 {
                    self.warn("Too late to undo: the server has already deleted it");
                } else {
                    self.toast(format!("Undone: {label}"));
                }
            }
            Some(Undo::Waiting { label, keys }) => self.wait_again(&label, &keys),
            Some(Undo::Queued { id, compose }) => self.unsend(&id, compose),
            Some(Undo::Sent { id, original, mut compose }) => {
                self.store.messages[id].deleted = true;
                if let Some((o, was)) = original {
                    self.store.messages[o].replied = was;
                }
                if let Some(d) = compose.draft_id {
                    self.store.messages[d].deleted = false;
                }
                self.contacts = self.store.contacts();
                compose.keep();
                self.compose = Some(compose);
                self.rebuild();
                self.toast("Unsent — back to editing");
            }
        }
    }

    /// Whether the palette offers an action here: some only make sense
    /// for some messages.
    pub(crate) fn offered(&self, a: Action) -> bool {
        let here = self.sel.map(|id| &self.store.messages[id]);
        let in_spam = here.is_some_and(|m| m.folder == Role::Spam);
        // With a draft open, only what leaves it be: not the mail behind
        // it, and nothing that would open another in its place.
        if self.compose.is_some() && a.scope() == Scope::Main {
            return match a {
                Action::HtmlDefault
                | Action::PgpKeys
                | Action::MakeKey
                | Action::ImportKey
                | Action::ExportKey
                | Action::BackupKey => true,
                // The demo goes away when an account is added.
                Action::AddAccount | Action::SignIn => self.live.is_some(),
                _ => false,
            };
        }
        match a {
            Action::Spam => here.is_some() && !in_spam && !self.is_queued(self.sel.unwrap_or(0)),
            Action::NotSpam => in_spam,
            Action::Unsubscribe => here.is_some_and(|m| m.unsubscribe().is_some()),
            Action::StopWaiting => self.can_stop_waiting(),
            Action::SearchServer => self.can_ask_server(),
            Action::RenameFolder | Action::DeleteFolder => self.can_change_folder(),
            Action::ToggleMute => self.muted_here().is_some(),
            Action::EmptyTrash => self.can_empty(Role::Trash),
            Action::EmptySpam => self.can_empty(Role::Spam),
            // The demo's made-up accounts can't be taken out.
            Action::RemoveAccount => self.live.is_some(),
            Action::OpenText => here.is_some_and(|m| !m.body.is_empty()),
            Action::AllHeaders => here.is_some(),
            Action::SelectText => self.compose.is_some() || here.is_some(),
            Action::CopyText => self.compose.is_some() || self.read.sel.is_some_and(|s| s.range().is_some()),
            _ => true,
        }
    }

    /// What's in effect now for an action that switches something, for the
    /// palette to show beside it. None for actions that just do something.
    pub fn in_effect(&self, a: Action) -> Option<&'static str> {
        let on = |b: bool| if b { "on" } else { "off" };
        let parts = |html: bool| if html { "with HTML" } else { "text only" };
        let draft = self.compose.as_deref();
        Some(match a {
            Action::PlainText => parts(draft?.html),
            Action::Preview => on(draft?.preview),
            Action::Encrypt => on(draft?.encrypt),
            // Encrypted mail is always signed.
            Action::SignOnly => on(draft?.sign || draft?.encrypt),
            Action::HtmlDefault => parts(self.settings.send_html),
            Action::CheckSpelling => on(self.settings.spelling),
            Action::SelectText => on(draft.map_or(self.read.sel.is_some_and(|s| s.started()), |c| c.selecting())),
            Action::ToggleHtml if self.settings.prefer_html => "HTML",
            Action::ToggleHtml => "text",
            Action::Star | Action::ToggleRead => {
                let id = self.sel.filter(|&id| !self.is_queued(id))?;
                let ids = if self.marked.is_empty() { vec![id] } else { self.targets() };
                let is = |&i: &usize| {
                    let m = &self.store.messages[i];
                    if a == Action::Star { m.flagged } else { m.unread }
                };
                match (a, ids.iter().all(is), ids.iter().any(is)) {
                    (Action::Star, true, _) => "starred",
                    (Action::Star, _, true) => "some starred",
                    (Action::Star, ..) => "not starred",
                    (_, true, _) => "unread",
                    (_, _, true) => "some unread",
                    _ => "read",
                }
            }
            Action::Maximise => match draft.map_or(self.big_reader, |_| self.big_compose) {
                true => "maximised",
                false => "usual size",
            },
            Action::ToggleMute if self.muted_here()? => "muted",
            Action::ToggleMute => "not muted",
            Action::FullHeader if self.full_header => "full",
            Action::FullHeader => "short",
            Action::ToggleThreads if self.view == View::Threaded => "threaded",
            Action::ToggleThreads => "flat",
            Action::ToggleSidebar if self.sidebar_visible => "shown",
            Action::ToggleSidebar => "hidden",
            Action::NextTheme => self.theme().name,
            Action::NextIcons => self.icons.label(),
            Action::NextDepth => self.depth.label(),
            _ => return None,
        })
    }

    fn mark_all_read(&mut self) {
        let ids: Vec<usize> = self.msg_ids().into_iter().filter(|&i| self.store.messages[i].unread).collect();
        match ids.len() {
            0 => self.toast("Nothing unread here"),
            n => {
                self.dwell = None;
                let label =
                    if n == 1 { "Marked 1 message read".to_string() } else { format!("Marked {n} messages read") };
                self.perform(label, ids, |m| m.unread = false);
            }
        }
    }

    /// Spam out of the Inbox, or a mistake back into it.
    fn spam(&mut self, spam: bool) {
        let ids: Vec<usize> = self
            .targets()
            .into_iter()
            .filter(|&i| {
                let m = &self.store.messages[i];
                if spam {
                    !matches!(m.folder, Role::Spam | Role::Drafts | Role::Outbox)
                } else {
                    m.folder == Role::Spam
                }
            })
            .collect();
        if ids.is_empty() {
            return self.toast(if spam { "Nothing here to move to Spam" } else { "That isn't in Spam" });
        }
        if let Some(a) = ids
            .iter()
            .map(|&i| self.store.messages[i].account)
            .find(|&a| spam && self.store.folder_of(a, Role::Spam).is_none() && !self.is_remote(a))
        {
            return self.warn(format!("{} has no Spam folder", self.store.accounts[a].name));
        }
        let n = ids.len();
        let label = match (spam, n) {
            (true, 1) => "Moved to Spam".to_string(),
            (true, n) => format!("Moved {n} messages to Spam"),
            (false, 1) => "Not spam · back in the Inbox".to_string(),
            (false, n) => format!("{n} messages back in the Inbox"),
        };
        let role = if spam { Role::Spam } else { Role::Inbox };
        self.perform(label, ids, move |m| m.folder = role);
    }

    fn archive(&mut self) {
        let ids: Vec<usize> = self
            .targets()
            .into_iter()
            .filter(|&i| matches!(self.store.messages[i].folder, Role::Inbox | Role::Spam))
            .collect();
        let Some(&first) = ids.first() else {
            self.toast(if self.sel.is_some() { "Already archived" } else { "Nothing selected" });
            return;
        };
        let acct = self.store.messages[first].account;
        // A server account gets an Archive folder made the first time.
        if self.store.folder_of(acct, Role::Archive).is_none() && !self.is_remote(acct) {
            self.warn(format!("{} has no archive folder", self.store.accounts[acct].name));
            return;
        }
        let label = if ids.len() == 1 { "Archived".to_string() } else { format!("Archived {} messages", ids.len()) };
        self.perform(label, ids, |m| m.folder = Role::Archive);
    }

    fn delete(&mut self) {
        // A draft is discarded for good, so it goes only if it was picked
        // itself: never along with others in its conversation, nor they
        // with it.
        let picked: HashSet<usize> =
            if self.marked.is_empty() { self.sel.into_iter().collect() } else { self.marked.iter().copied().collect() };
        let is_draft = |i: usize| self.store.messages[i].folder == Role::Drafts;
        let threads: HashSet<usize> =
            picked.iter().filter(|&&i| !is_draft(i)).map(|&i| self.store.messages[i].thread).collect();
        let ids: Vec<usize> = self
            .targets()
            .into_iter()
            .filter(
                |&i| if is_draft(i) { picked.contains(&i) } else { threads.contains(&self.store.messages[i].thread) },
            )
            .collect();
        let Some(&first) = ids.first() else { return };
        let n = ids.len();
        let label = match self.store.messages[first].folder {
            Role::Trash if n > 1 => format!("Deleted {n} messages forever"),
            Role::Trash => "Deleted forever".into(),
            Role::Drafts if n > 1 => format!("Discarded {n} drafts"),
            Role::Drafts => "Draft discarded".into(),
            _ if !self.marked.is_empty() => format!("Moved {n} messages to Trash"),
            _ if n > 1 => "Moved conversation to Trash".into(),
            _ => "Moved to Trash".into(),
        };
        self.perform(label, ids, |m| {
            if matches!(m.folder, Role::Trash | Role::Drafts) {
                m.deleted = true;
            } else {
                m.folder = Role::Trash;
            }
        });
    }

    // ── compose ──────────────────────────────────────────────────────────

    pub(crate) fn open_compose(&mut self, c: Compose) {
        self.contacts = self.store.contacts();
        self.compose = Some(Box::new(c));
        self.overlay = None;
        self.keep_compose_attachments();
        self.ready_spelling();
    }

    /// Have the dictionaries read, and the names you write to known, before
    /// words are checked.
    fn ready_spelling(&mut self) {
        if !self.settings.spelling {
            return;
        }
        let problems = self.spell.load();
        if !problems.is_empty() {
            self.warn(problems.join("; "));
        }
        let people = self.contacts.iter().map(|c| c.addr.name.as_str());
        let yours = self.store.accounts.iter().flat_map(|a| {
            [a.name.as_str(), a.from_name.as_str()].into_iter().chain(a.aliases.iter().map(|x| x.addr.name.as_str()))
        });
        self.spell.know_names(people.chain(yours));
    }

    /// The next misspelt word, with what to do about it.
    fn fix_spelling(&mut self) {
        if !self.settings.spelling {
            let k = self.palette_key();
            let name = Action::CheckSpelling.label();
            return self.toast(format!("Spelling isn't checked · {k} › {name}"));
        }
        if !self.spell.ready() {
            return self.warn(self.spell.why_not());
        }
        let Some(c) = self.compose.as_deref_mut() else { return };
        // Asked for, the word at the cursor counts as finished.
        c.typing = false;
        match c.next_misspelt(&self.spell) {
            Some(spot) => c.open_fix(&self.spell, spot),
            None => {
                c.fix = None;
                self.toast("No misspelt words");
            }
        }
    }

    /// Do what's picked in the list under a misspelt word.
    fn take_remedy(&mut self) {
        let Some(c) = self.compose.as_deref_mut() else { return };
        let Some(fix) = c.fix.take() else { return };
        match fix.remedies.get(fix.sel) {
            Some(Remedy::Use(word)) => c.correct(fix.spot, word),
            Some(Remedy::Add) => match self.spell.add(&fix.word) {
                Ok(()) => self.toast(format!("“{}” is in your dictionary", fix.word)),
                Err(e) => self.warn(format!("“{}” is right until you quit, but couldn't be kept: {e}", fix.word)),
            },
            Some(Remedy::Ignore) => {
                c.ignored.insert(fix.word);
            }
            None => {}
        }
    }

    fn save_draft(&mut self) {
        let Some(c) = self.compose.as_deref_mut() else { return };
        if c.is_blank() {
            return;
        }
        let id = c.draft_id.unwrap_or(self.store.messages.len());
        if c.message_id.is_empty() {
            c.message_id = crate::mime::new_message_id(&c.address(&self.store));
        }
        let mut msg = c.to_message(&self.store, id, Role::Drafts);
        if c.encrypt {
            self.crypt.private.insert(id);
        } else {
            self.crypt.private.remove(&id);
        }
        if let Some(old) = c.draft_id.and_then(|d| self.store.messages.get(d)) {
            msg.thread = old.thread;
            // Keep the server's identity until its new copy replaces it.
            msg.key = old.key;
            msg.mailbox = old.mailbox.clone();
            msg.uid = old.uid;
        }
        c.thread = Some(msg.thread);
        if id < self.store.messages.len() {
            self.store.messages[id] = msg;
        } else {
            self.store.messages.push(msg);
        }
        c.draft_id = Some(id);
        c.dirty = false;
        c.saved_at = Some(Instant::now());
        let (mid, sign) = (c.message_id.clone(), c.sign);
        self.remember_signing(mid, sign);
    }

    /// Make a draft of the message being written, as it's about to close.
    /// Returns whether there was anything to keep: a reply with nothing
    /// written in it leaves no draft, nor one saved before it was erased.
    fn keep_what_was_written(&mut self) -> bool {
        let Some(c) = self.compose.as_ref() else { return false };
        if c.untouched() {
            if let Some(d) = c.draft_id {
                self.store.messages[d].deleted = true;
            }
            return false;
        }
        if c.is_blank() {
            return false;
        }
        self.save_draft();
        self.store_draft_remotely();
        true
    }

    fn close_compose(&mut self) {
        let Some(acct) = self.compose.as_ref().map(|c| c.account) else { return };
        if self.keep_what_was_written() {
            self.toast(format!("Draft saved in {} › Drafts", self.store.accounts[acct].name));
        }
        self.compose = None;
        self.rebuild();
    }

    /// Put the open draft on its server, replacing the older copy there.
    fn store_draft_remotely(&mut self) {
        let Some(c) = self.compose.as_ref() else { return };
        let Some(id) = c.draft_id else { return };
        if !self.is_remote(self.store.messages[id].account) {
            return;
        }
        let old = self.store.messages[id].key;
        let replace = (old != 0).then_some(old);
        if let (Some(live), true) = (self.live.as_mut(), old != 0) {
            // The new copy will arrive under a new key.
            live.index.remove(&old);
        }
        self.store.messages[id].key = 0;
        self.upload_draft(id, replace);
    }

    fn send(&mut self) {
        let Some(c) = self.compose.as_deref_mut() else { return };
        match c.check() {
            Err(e) => {
                c.warning = Some(e);
                c.confirm = false;
                return;
            }
            Ok(Some(w)) if !c.confirm => {
                c.warning = Some(w);
                c.confirm = true;
                return;
            }
            _ => {}
        }
        if self.live.as_ref().is_some_and(|l| l.is_remote(c.account)) {
            self.queue_send();
            return;
        }
        let id = self.store.messages.len();
        if c.message_id.is_empty() {
            c.message_id = crate::mime::new_message_id(&c.address(&self.store));
        }
        let msg = c.to_message(&self.store, id, Role::Sent);
        let acct = c.account;
        let original = c.reply_to.map(|o| (o, self.store.messages[o].replied));
        if let Some(d) = c.draft_id {
            self.store.messages[d].deleted = true;
        }
        self.store.messages.push(msg);
        if let Some((o, _)) = original {
            self.store.messages[o].replied = true;
        }
        let Some(compose) = self.compose.take() else { return };
        self.undo.push(Undo::Sent { id, original, compose });
        self.rebuild();
        let hint = self.undo_hint();
        self.toast(format!("Sent from {} · {hint}", self.store.accounts[acct].name));
    }

    fn key_compose(&mut self, ev: &KeyEvent) {
        let Some(c) = self.compose.as_deref_mut() else { return };
        if let Some(fix) = c.fix.as_mut() {
            let n = fix.remedies.len();
            match ev.code {
                KeyCode::Down => fix.sel = (fix.sel + 1) % n,
                KeyCode::Up => fix.sel = (fix.sel + n - 1) % n,
                KeyCode::Enter => return self.take_remedy(),
                KeyCode::Esc => c.fix = None,
                // Anything else is typing, and goes on below.
                _ => {
                    c.fix = None;
                    return self.key_compose(ev);
                }
            }
            return;
        }
        if ev.code == KeyCode::Esc {
            if !c.suggestions.is_empty() {
                c.suggestions.clear();
            } else if c.selecting() {
                c.deselect();
            } else if c.preview {
                c.preview = false;
            } else {
                self.close_compose();
            }
            return;
        }
        if c.field == Field::From && matches!(ev.code, KeyCode::Left | KeyCode::Right) {
            let all = self.store.identities();
            let now = (c.account, c.address(&self.store));
            let at = all.iter().position(|x| *x == now).unwrap_or(0);
            let step = if ev.code == KeyCode::Right { 1 } else { all.len() - 1 };
            let (account, from) = &all[(at + step) % all.len()];
            c.set_from(*account, from, self.store.accounts[*account].signature_of(from));
            return;
        }
        let pastes = ev.code == KeyCode::Char('u') && ev.modifiers.contains(KeyModifiers::CONTROL);
        let nothing = pastes && c.in_text() && self.clip.text().is_empty();
        c.handle(ev, &self.contacts, &mut self.clip);
        if nothing {
            self.toast("Nothing to paste yet · Ctrl+K cuts");
        }
        if let Some(text) = self.clip.take_owed() {
            crate::clipboard::put(&text, &mut self.notices);
        }
    }

    // ── palette & pickers ────────────────────────────────────────────────

    fn open_palette(&mut self) {
        let items = self.palette_items("");
        self.overlay = Some(Overlay::Palette(Palette { input: LineInput::default(), items, sel: 0 }));
    }

    fn palette_items(&self, q: &str) -> Vec<Item> {
        let st = &self.store;
        let q = q.trim();
        // Each group is ranked by its best match. "Search all mail" sits at a
        // fixed rank: a strong match on a command or folder goes above it,
        // a scattered one below.
        let mut groups: Vec<(i32, Vec<Item>)> = Vec::new();
        let mut add = |mut v: Vec<(i32, Item)>| {
            if v.is_empty() {
                return;
            }
            v.sort_by_key(|(s, _)| std::cmp::Reverse(*s));
            let best = v[0].0;
            groups.push((best, v.into_iter().map(|(_, i)| i).collect()));
        };
        let strong = 12 * q.chars().filter(|c| !c.is_whitespace()).count() as i32;

        // With nothing typed, actions are laid out by what they're for. A
        // search ranks them all together, so the best match stays on top.
        let mut acts = Vec::new();
        let writing = self.compose.is_some();
        for (section, actions) in SECTIONS {
            for &a in *actions {
                if (a.scope() == Scope::Compose && !writing) || !self.offered(a) {
                    continue;
                }
                // Those for any text are in both sections.
                if a.scope() == Scope::Text && writing != (*section == SECTIONS[0].0) {
                    continue;
                }
                if let Some((s, hits)) = fuzzy::score(q, a.label()) {
                    let item = Item {
                        cmd: Cmd::Run(a),
                        group: if q.is_empty() { section } else { "Actions" },
                        label: a.label().into(),
                        detail: self.keymap.hint(a),
                        hits,
                    };
                    acts.push((s, item));
                }
            }
        }
        add(acts);
        if let Some(id) = self.sel.filter(|_| !writing) {
            let opened = self.unsealed(id);
            let m = opened.as_ref().unwrap_or(&st.messages[id]);
            let mut here = Vec::new();
            for (i, a) in m.attachments.iter().enumerate() {
                for (verb, t) in [("Open", Target::Attachment(i)), ("Save to Downloads:", Target::Save(i))] {
                    let label = format!("{verb} {}", a.name);
                    if let Some((s, hits)) = fuzzy::score(q, &label) {
                        let item =
                            Item { cmd: Cmd::Open(t), group: "This message", label, detail: a.size.clone(), hits };
                        here.push((s, item));
                    }
                }
            }
            let mut notes: Vec<(String, String)> = m.footnotes().into_iter().collect();
            notes.sort();
            for (n, url) in notes {
                let label = format!("Open link [{n}] {url}");
                if let Some((s, hits)) = fuzzy::score(q, &label) {
                    let item = Item {
                        cmd: Cmd::Open(Target::Link(url)),
                        group: "This message",
                        label,
                        detail: String::new(),
                        hits,
                    };
                    here.push((s, item));
                }
            }
            add(here);
        }
        let mut folders = Vec::new();
        for (i, f) in st.folders.iter().enumerate().filter(|_| !writing) {
            let label = match f.account {
                Some(a) => format!("{} › {}", st.accounts[a].name, f.name),
                None => f.name.to_string(),
            };
            if let Some((s, hits)) = fuzzy::score(q, &label) {
                let detail = match st.unread_told(f) {
                    _ if st.is_muted(f) => "muted".into(),
                    0 => String::new(),
                    n => format!("{n} unread"),
                };
                folders.push((s, Item { cmd: Cmd::Folder(i), group: "Folders", label, detail, hits }));
            }
        }
        add(folders);
        let mut themes = Vec::new();
        for (i, t) in THEMES.iter().enumerate() {
            let label = format!("Theme: {}", t.name);
            if let Some((s, hits)) = fuzzy::score(q, &label) {
                let detail = if i == self.theme { "current".into() } else { t.blurb.into() };
                themes.push((s, Item { cmd: Cmd::Theme(i), group: "Themes", label, detail, hits }));
            }
        }
        add(themes);

        if !q.is_empty() && !writing {
            let query = search::parse(q);
            let mut found: Vec<&Message> = st.messages.iter().filter(|m| query.matches(st, m)).collect();
            found.sort_by_key(|m| std::cmp::Reverse(m.date));
            let search = Item {
                cmd: Cmd::Search(q.to_string()),
                group: "Search",
                label: format!("Search all mail for “{q}”"),
                detail: match found.len() {
                    0 => "nothing yet".into(),
                    1 => "1 message".into(),
                    n => format!("{n} messages"),
                },
                hits: Vec::new(),
            };
            let mut items = vec![search];
            if q.chars().count() >= 2 {
                for m in found.iter().take(5) {
                    let who = st.sender(m);
                    items.push(Item {
                        cmd: Cmd::Message(m.id, q.to_string()),
                        group: "Messages",
                        label: format!(
                            "{who} — {}",
                            self.sealed_line(m.id).map(|(s, _)| s).unwrap_or_else(|| m.subject.clone())
                        ),
                        detail: fmt::compact_date(&m.date, &st.now),
                        hits: Vec::new(),
                    });
                }
            }
            groups.push((strong - 1, items));
        }
        if !q.is_empty() {
            groups.sort_by_key(|(s, _)| std::cmp::Reverse(*s));
        }
        groups.into_iter().flat_map(|(_, items)| items).collect()
    }

    pub(crate) fn execute(&mut self, cmd: Cmd) {
        self.overlay = None;
        match cmd {
            Cmd::Run(a) => self.run(a),
            Cmd::Folder(i) => {
                if i == self.folder && self.search.is_some() {
                    self.search = None;
                    self.rebuild();
                }
                self.select_folder(i);
                self.focus = Focus::List;
            }
            Cmd::Theme(i) => {
                self.theme = i;
                self.chose("theme");
                self.toast(format!("Theme: {}", self.theme().name));
            }
            Cmd::Search(q) => self.open_search(q),
            Cmd::Message(id, q) => {
                self.open_search(q);
                if self.row_of(id).is_some() {
                    self.select_id(id);
                }
            }
            Cmd::Open(t) => self.open_target(t),
        }
    }

    fn open_search(&mut self, q: String) {
        self.search = Some(q);
        if let Some(l) = self.live.as_mut() {
            l.forget_asked();
        }
        self.filter.clear();
        self.sel = None;
        self.list_offset = 0;
        self.focus = Focus::List;
        self.rebuild();
    }

    fn open_picker(&mut self, kind: PickKind) {
        let targets = self.targets();
        let Some(&first) = targets.first() else {
            self.warn("Select a message first");
            return;
        };
        // Folders and labels belong to one account.
        let acct = self.store.messages[first].account;
        if targets.iter().any(|&i| self.store.messages[i].account != acct) {
            let what = if kind == PickKind::Move { "Moving" } else { "Labelling" };
            self.warn(format!("{what} works within one account; these are in more than one"));
            return;
        }
        let m = &self.store.messages[first];
        let acct = m.account;
        let all: Vec<(String, usize)> = self
            .store
            .folders
            .iter()
            .enumerate()
            .filter(|(_, f)| {
                f.account == Some(acct)
                    && match kind {
                        PickKind::Move => f.role != Role::Label && f.role != m.folder,
                        PickKind::Labels => f.role == Role::Label,
                    }
            })
            .map(|(i, f)| (f.name.to_string(), i))
            .collect();
        if all.is_empty() {
            self.warn(format!("{} doesn't use labels", self.store.accounts[acct].name));
            return;
        }
        let shown = (0..all.len()).map(|i| (i, Vec::new())).collect();
        self.overlay = Some(Overlay::Pick(Picker { kind, input: LineInput::default(), all, shown, sel: 0, targets }));
    }

    fn pick(&mut self, folder_idx: usize, kind: PickKind, targets: Vec<usize>) {
        let f = &self.store.folders[folder_idx];
        let (name, role, path) = (f.name.clone(), f.role, f.path.clone());
        match kind {
            PickKind::Move => {
                self.overlay = None;
                self.perform(format!("Moved to {name}"), targets, move |m| {
                    m.folder = role;
                    if role == Role::Folder {
                        m.mailbox = path.clone();
                    }
                });
            }
            PickKind::Labels => {
                let all_have = targets.iter().all(|&i| self.store.messages[i].labels.contains(&path));
                let label = if all_have { format!("Removed “{name}”") } else { format!("Labelled “{name}”") };
                self.perform(label, targets, move |m| {
                    if all_have {
                        m.labels.retain(|l| *l != path);
                    } else if !m.labels.contains(&path) {
                        m.labels.push(path.clone());
                    }
                });
            }
        }
    }

    fn open_files(&mut self) {
        self.open_files_for(FilePurpose::Attach);
    }

    pub fn open_files_for(&mut self, purpose: FilePurpose) {
        let home = std::env::var_os("HOME").map(PathBuf::from).unwrap_or_else(|| PathBuf::from("/"));
        let downloads = home.join("Downloads");
        let dir = if downloads.is_dir() { downloads } else { home };
        let mut f = Files {
            purpose,
            dir,
            entries: Vec::new(),
            shown: Vec::new(),
            input: LineInput::default(),
            sel: 0,
            error: None,
        };
        f.load();
        self.overlay = Some(Overlay::Files(f));
    }

    fn attach(&mut self, path: PathBuf, size: u64) {
        let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        if let Some(c) = self.compose.as_deref_mut() {
            c.attachments.push(Attachment {
                name: name.clone(),
                size: human_size(size),
                path: Some(path),
                section: None,
                origin: 0,
                cid: String::new(),
                mime: String::new(),
            });
            c.dirty = true;
            c.last_edit = Instant::now();
            c.warning = None;
            c.confirm = false;
        }
        self.toast(format!("Attached {name}"));
    }

    pub(crate) fn open_target(&mut self, t: Target) {
        let Some(id) = self.sel else { return };
        match t {
            Target::Link(url) => {
                let lower = url.to_ascii_lowercase();
                if let Some(rest) = url.get(..7).filter(|p| p.eq_ignore_ascii_case("mailto:")).map(|_| &url[7..]) {
                    // Written here, from the account the message came to.
                    let (to, query) = rest.split_once('?').unwrap_or((rest, ""));
                    let acct = self.store.messages[id].account;
                    let from = self.store.answers_as(id);
                    let mut c = Compose::new(acct, self.store.accounts[acct].signature_of(&from));
                    c.from = from;
                    c.html = self.settings.send_html;
                    c.to.set(&crate::html::url_decode(to).replace(',', ", "));
                    for (k, v) in query.split('&').filter_map(|kv| kv.split_once('=')) {
                        let v = crate::html::url_decode(v);
                        match k.to_ascii_lowercase().as_str() {
                            "subject" => c.subject.set(&v.chars().filter(|c| !c.is_control()).collect::<String>()),
                            "cc" => c.cc.set(&v),
                            _ => {}
                        }
                    }
                    self.open_compose(c.begin());
                } else if url.contains(".example") {
                    self.toast(format!("Demo link, not opened: {url}"));
                } else if lower.starts_with("https://") || lower.starts_with("http://") || lower.starts_with("mailto:")
                {
                    self.launch(&url);
                } else {
                    self.warn(format!("Not opening {url}: only web and mail links open"));
                }
            }
            Target::LoadPictures => self.load_pictures(),
            Target::Unfold => {
                self.unfolded.insert(id);
            }
            Target::Unsubscribe => self.ask_unsubscribe(),
            Target::FullHeader => self.execute(Cmd::Run(Action::FullHeader)),
            Target::Attachment(i) | Target::Save(i) => {
                let list = match self.unsealed(id) {
                    Some(m) => m.attachments,
                    None => self.store.messages[id].attachments.clone(),
                };
                let Some(a) = list.get(i).cloned() else { return };
                let save = matches!(t, Target::Save(_));
                if let Some(section) = a.section.as_deref().filter(|s| s.starts_with("pgp:")) {
                    self.open_sealed_part(id, section, save);
                    return;
                }
                if !save
                    && crate::crypt::is_key(&a)
                    && let Some(p) = &a.path
                {
                    self.import_key_file(p);
                    return;
                }
                let Some(path) = a.path.clone() else {
                    if a.section.is_some() && self.fetch_attachment(id, i, matches!(t, Target::Attachment(_))) {
                        return;
                    }
                    self.toast(format!("{} is demo data — nothing to open yet", a.name));
                    return;
                };
                if matches!(t, Target::Save(_)) {
                    self.save_copy(&path, &a.name);
                } else {
                    self.launch(&path.to_string_lossy());
                }
            }
        }
    }

    /// Open a message's HTML in the browser: what recipients of your
    /// Markdown saw, or (later) the original of an HTML message.
    fn open_html(&mut self) {
        let Some(id) = self.sel else { return };
        let m = &self.store.messages[id];
        match (&m.html_body, m.html) {
            (Some(html), _) => {
                let path = std::env::temp_dir().join(format!("tuimail-{}-{id}.html", std::process::id()));
                match write_private(&path, crate::html::for_browser(html).as_bytes()) {
                    Ok(()) => self.launch(&path.to_string_lossy()),
                    Err(e) => self.warn(format!("Couldn't write the HTML: {e}")),
                }
            }
            (None, true) if m.key != 0 => self.toast("The HTML isn't here yet"),
            (None, true) => self.toast("Demo message — there's no original HTML to open yet"),
            (None, false) => self.toast("This message is plain text"),
        }
    }

    /// Whether what's listed can come from any account, so each message
    /// has to say which one is its own.
    pub fn mixes_accounts(&self) -> bool {
        self.search.is_some() || self.store.folders[self.folder].role.is_unified()
    }

    /// Whether the reader shows this message's HTML.
    pub fn shows_html(&self, m: &Message) -> bool {
        (m.html || self.settings.prefer_html) && m.html_body.as_deref().is_some_and(|h| !h.trim().is_empty())
    }

    /// The message's HTML, read once.
    pub fn html_doc(&self, m: &Message) -> Option<std::rc::Rc<crate::html::Doc>> {
        use std::hash::{Hash, Hasher};
        let html = m.html_body.as_deref()?;
        let mut h = std::collections::hash_map::DefaultHasher::new();
        html.hash(&mut h);
        let hash = h.finish();
        let mut docs = self.html_docs.borrow_mut();
        if let Some((k, d)) = docs.get(&m.id)
            && *k == hash
        {
            return Some(d.clone());
        }
        if docs.len() > 64 {
            docs.clear();
        }
        let d = std::rc::Rc::new(crate::html::parse(html));
        docs.insert(m.id, (hash, d.clone()));
        Some(d)
    }

    /// Mail that has both opens as its text or its HTML: one choice, for
    /// all of it. Mail with only one of them shows what it has.
    fn toggle_html(&mut self) {
        let html = !self.settings.prefer_html;
        self.settings.prefer_html = html;
        self.chose("prefer_html");
        self.reader_scroll = 0;
        let only = self.sel.is_some_and(|id| {
            // Sealed mail goes by what it said inside, as the reader does.
            let opened = self.unsealed(id);
            let m = opened.as_ref().unwrap_or(&self.store.messages[id]);
            m.body_state == crate::data::BodyState::Ready && self.shows_html(m) != html
        });
        self.toast(match (html, only) {
            (true, false) => "Showing HTML, in all mail that has it",
            (true, true) => "Showing HTML, in all mail that has it · this message is only text",
            (false, false) => "Showing text, in all mail that has it",
            (false, true) => "Showing text, in all mail that has it · this message is only HTML",
        });
    }

    fn load_pictures(&mut self) {
        let Some(id) = self.sel else { return };
        if !self.settings.remote_images {
            self.toast("Pictures from the web are off (remote_images = \"never\")");
            return;
        }
        let n = self.web_pictures(&self.store.messages[id]);
        if n == 0 {
            self.toast("No pictures from the web here");
            return;
        }
        self.web_ok.insert(id);
        self.toast(format!(
            "Loading {} from the web",
            if n == 1 { "1 picture".into() } else { format!("{n} pictures") }
        ));
    }

    /// The message's text, in whatever opens text files: for one too long
    /// to read here, or to search with something else.
    fn open_text(&mut self) {
        let Some(id) = self.sel else { return };
        let m = &self.store.messages[id];
        let text = self.unsealed(id).map(|u| u.body.clone()).unwrap_or_else(|| m.body.clone());
        let name: String =
            m.subject.chars().take(60).map(|c| if c.is_alphanumeric() || c == ' ' { c } else { '_' }).collect();
        let name = if name.trim().is_empty() { "message".to_string() } else { name.trim().to_string() };
        let dir = std::env::temp_dir().join(format!("tuimail-{}-private", std::process::id()));
        let made = {
            use std::os::unix::fs::DirBuilderExt;
            std::fs::DirBuilder::new().recursive(true).mode(0o700).create(&dir)
        };
        let path = dir.join(format!("{name}.txt"));
        match made
            .map_err(|e| e.to_string())
            .and_then(|_| crate::openpgp::write_private(&path, text.as_bytes()).map_err(|e| e.to_string()))
        {
            Ok(()) => {
                crate::live::quarantine(&path);
                self.launch(&path.to_string_lossy());
            }
            Err(e) => self.warn(format!("Couldn't write the text out: {e}")),
        }
    }

    pub fn launch(&mut self, what: &str) {
        if open_outside(what) {
            self.toast(format!("Opening {what}"));
        } else {
            self.warn(format!("Couldn't run {}", OPENER));
        }
    }

    fn save_copy(&mut self, from: &std::path::Path, name: &str) {
        let Some(home) = std::env::var_os("HOME").map(PathBuf::from) else { return };
        let dir = home.join("Downloads");
        let base = std::path::Path::new(name);
        let stem = base.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
        let ext = base.extension().map(|e| format!(".{}", e.to_string_lossy())).unwrap_or_default();
        let mut dest = dir.join(name);
        let mut n = 1;
        while dest.exists() {
            dest = dir.join(format!("{stem} ({n}){ext}"));
            n += 1;
        }
        match std::fs::copy(from, &dest) {
            Ok(_) => self.toast(format!("Saved to {}", dest.display())),
            Err(e) => self.warn(format!("Couldn't save: {e}")),
        }
    }

    // ── keys ─────────────────────────────────────────────────────────────

    pub fn on_key(&mut self, ev: KeyEvent) {
        self.touched();
        let key = Key::from_event(&ev);
        if key != Key::new(KeyCode::Char('k'), KeyModifiers::CONTROL) {
            self.clip.settle();
        }
        if self.overlay.is_some() {
            self.key_overlay(&ev, key);
            return;
        }
        let in_compose = self.compose.is_some();
        if let Some(a) = self.keymap.lookup(key, in_compose) {
            // Delete edits the filter while one is being typed.
            let editing_filter = a == Action::Delete && ev.code == KeyCode::Delete && !self.filter.is_empty();
            if !editing_filter {
                if let Some(c) = self.compose.as_deref_mut().filter(|_| a != Action::FixSpelling) {
                    c.fix = None;
                }
                self.run(a);
                return;
            }
        }
        if in_compose {
            self.key_compose(&ev);
            return;
        }
        if self.focus == Focus::Reader && self.key_reading(&ev) {
            return;
        }
        let plain = (ev.modifiers - KeyModifiers::SHIFT).is_empty();
        match ev.code {
            KeyCode::Tab => self.cycle_focus(1),
            KeyCode::BackTab => self.cycle_focus(-1),
            KeyCode::Esc => {
                if self.clear_marks() {
                    self.toast("Selection cleared");
                } else if !self.filter.is_empty() {
                    self.filter.clear();
                    self.rebuild();
                } else if self.focus == Focus::Reader {
                    self.focus = Focus::List;
                } else if self.search.is_some() {
                    self.search = None;
                    self.sel = None;
                    self.rebuild();
                    self.toast("Back to the folder");
                }
            }
            _ => match self.focus {
                Focus::Sidebar => self.key_sidebar(ev.code),
                Focus::List => self.key_list(ev.code, plain, ev.modifiers.contains(KeyModifiers::SHIFT)),
                Focus::Reader => self.key_reader(ev.code, plain),
            },
        }
    }

    pub fn on_paste(&mut self, text: &str) {
        self.clip.settle();
        match self.overlay.as_mut() {
            Some(Overlay::AccountSettings(f)) => f.paste(text),
            Some(Overlay::Confirm(_) | Overlay::Keys(_) | Overlay::Headers(_)) => {}
            Some(Overlay::Palette(p)) => {
                p.input.insert_str(text);
                self.refresh_overlay();
            }
            Some(Overlay::Pick(p)) => {
                p.input.insert_str(text);
                self.refresh_overlay();
            }
            Some(Overlay::Files(f)) => {
                f.input.insert_str(text);
                self.refresh_overlay();
            }
            Some(Overlay::Help(_) | Overlay::About) => {}
            Some(Overlay::Account(_)) => self.paste_account(text),
            Some(Overlay::Ask(a)) => a.input.insert_str(text.trim()),
            Some(Overlay::FolderName(f)) => {
                f.input.insert_str(text.trim());
                f.error = None;
            }
            None => {
                if let Some(c) = self.compose.as_deref_mut() {
                    c.paste(text, &self.contacts);
                } else {
                    self.filter.push_str(&text.replace('\n', " "));
                    self.focus = Focus::List;
                    self.rebuild();
                }
            }
        }
    }

    fn refresh_overlay(&mut self) {
        let q = match self.overlay.as_ref() {
            Some(Overlay::Palette(p)) => p.input.text(),
            Some(Overlay::Pick(p)) => p.input.text(),
            Some(Overlay::Files(_)) => {
                if let Some(Overlay::Files(f)) = self.overlay.as_mut() {
                    f.refilter();
                }
                return;
            }
            _ => return,
        };
        let items = matches!(self.overlay, Some(Overlay::Palette(_))).then(|| self.palette_items(&q));
        match self.overlay.as_mut() {
            Some(Overlay::Palette(p)) => {
                p.items = items.unwrap_or_default();
                p.sel = 0;
            }
            Some(Overlay::Pick(p)) => {
                let mut scored: Vec<(i32, usize, Vec<usize>)> = p
                    .all
                    .iter()
                    .enumerate()
                    .filter_map(|(i, (label, _))| fuzzy::score(&q, label).map(|(s, h)| (s, i, h)))
                    .collect();
                if !q.is_empty() {
                    scored.sort_by_key(|(s, _, _)| std::cmp::Reverse(*s));
                }
                p.shown = scored.into_iter().map(|(_, i, h)| (i, h)).collect();
                p.sel = 0;
            }
            _ => {}
        }
    }

    fn key_overlay(&mut self, ev: &KeyEvent, key: Key) {
        let palette_key = self.keymap.keys_for(self.palette_action()).contains(&key);
        let headers_key = self.keymap.keys_for(Action::AllHeaders).contains(&key);
        let Some(ov) = self.overlay.as_mut() else { return };
        match ov {
            Overlay::Headers(_) if headers_key => self.overlay = None,
            Overlay::Headers(_) => self.key_headers(ev),
            Overlay::Account(_) => self.key_account(ev),
            Overlay::Ask(_) => self.key_ask(ev),
            Overlay::FolderName(_) => self.key_folder_name(ev),
            Overlay::Confirm(_) => self.key_confirm(ev),
            Overlay::AccountSettings(_) => self.key_account_settings(ev),
            Overlay::Keys(_) => self.key_keys(ev),
            Overlay::Help(page) => match ev.code {
                KeyCode::Right | KeyCode::Down | KeyCode::PageDown | KeyCode::Char(' ')
                    if *page + 1 < self.help_pages =>
                {
                    *page += 1
                }
                KeyCode::Left | KeyCode::Up | KeyCode::PageUp if *page > 0 => *page -= 1,
                _ => self.overlay = None,
            },
            Overlay::About => self.overlay = None,
            Overlay::Palette(p) => match ev.code {
                KeyCode::Esc => self.overlay = None,
                _ if palette_key => self.overlay = None,
                KeyCode::Up => p.sel = p.sel.saturating_sub(1),
                KeyCode::Down => p.sel = (p.sel + 1).min(p.items.len().saturating_sub(1)),
                KeyCode::PageUp => p.sel = p.sel.saturating_sub(8),
                KeyCode::PageDown => p.sel = (p.sel + 8).min(p.items.len().saturating_sub(1)),
                KeyCode::Enter => {
                    if let Some(cmd) = p.items.get(p.sel).map(|i| i.cmd.clone()) {
                        self.execute(cmd);
                    }
                }
                _ => {
                    if p.input.handle(ev) == Outcome::Edited {
                        self.refresh_overlay();
                    }
                }
            },
            Overlay::Pick(p) => match ev.code {
                KeyCode::Esc => self.overlay = None,
                KeyCode::Up => p.sel = p.sel.saturating_sub(1),
                KeyCode::Down => p.sel = (p.sel + 1).min(p.shown.len().saturating_sub(1)),
                KeyCode::Enter => {
                    if let Some(&(i, _)) = p.shown.get(p.sel) {
                        let (folder, kind, targets) = (p.all[i].1, p.kind, p.targets.clone());
                        self.pick(folder, kind, targets);
                    }
                }
                _ => {
                    if p.input.handle(ev) == Outcome::Edited {
                        self.refresh_overlay();
                    }
                }
            },
            Overlay::Files(f) => match ev.code {
                KeyCode::Esc => self.overlay = None,
                KeyCode::Up => f.sel = f.sel.saturating_sub(1),
                KeyCode::Down => f.sel = (f.sel + 1).min(f.shown.len().saturating_sub(1)),
                KeyCode::PageUp => f.sel = f.sel.saturating_sub(10),
                KeyCode::PageDown => f.sel = (f.sel + 10).min(f.shown.len().saturating_sub(1)),
                KeyCode::Backspace | KeyCode::Left if f.input.is_empty() => f.up(),
                KeyCode::Enter | KeyCode::Right => {
                    if let Some(&(i, _)) = f.shown.get(f.sel) {
                        let e = &f.entries[i];
                        let path = f.dir.join(&e.name);
                        if e.dir {
                            f.dir = path;
                            f.input = LineInput::default();
                            f.load();
                        } else if ev.code == KeyCode::Enter {
                            let size = e.size;
                            let purpose = f.purpose;
                            self.overlay = None;
                            match purpose {
                                FilePurpose::Attach => self.attach(path, size),
                                FilePurpose::ImportKey => self.import_key_file(&path),
                            }
                        }
                    }
                }
                _ => {
                    if f.input.handle(ev) == Outcome::Edited {
                        f.refilter();
                    }
                }
            },
        }
    }

    fn cycle_focus(&mut self, dir: isize) {
        let order: &[Focus] = if self.sidebar_visible {
            &[Focus::Sidebar, Focus::List, Focus::Reader]
        } else {
            &[Focus::List, Focus::Reader]
        };
        let i = order.iter().position(|f| *f == self.focus).unwrap_or(0) as isize;
        self.focus = order[(i + dir).rem_euclid(order.len() as isize) as usize];
    }

    fn key_sidebar(&mut self, code: KeyCode) {
        match code {
            KeyCode::Up => self.step_folder(-1),
            KeyCode::Down => self.step_folder(1),
            KeyCode::Home => self.step_folder(isize::MIN / 2),
            KeyCode::End => self.step_folder(isize::MAX / 2),
            KeyCode::Enter | KeyCode::Right => {
                if self.search.is_some() {
                    self.search = None;
                    self.rebuild();
                }
                self.focus = Focus::List;
            }
            _ => {}
        }
    }

    fn open_selected(&mut self) {
        let Some(id) = self.sel else { return };
        let m = &self.store.messages[id];
        if self.is_queued(id) {
            self.edit_queued(id);
        } else if m.folder == Role::Drafts && !m.deleted {
            if self.need_body(id, crate::live::Then::OpenDraft) {
                self.open_draft(id);
            }
        } else if self.focus == Focus::Reader && crate::ui::reader::has_folds(m) && !self.unfolded.contains(&id) {
            // In the message, Enter shows the quotes folded away.
            self.unfolded.insert(id);
        } else {
            self.focus = Focus::Reader;
        }
    }

    pub fn open_draft(&mut self, id: usize) {
        // An encrypted draft opens as what it says, and stays encrypted.
        use crate::crypt::{Kind, Sealed};
        let kind = crate::crypt::kind_of(&self.store.messages[id]);
        if kind.is_some() && !self.crypt.private.contains(&id) {
            match self.crypt.opened.get(&id) {
                Some(Sealed::Open(_)) => {}
                // Someone's PGP quoted in the text: the draft is still yours.
                Some(Sealed::Failed(_)) if kind == Some(Kind::Inline) => {}
                Some(Sealed::Failed(_)) => return self.warn("This draft is encrypted to a key tuimail can't read"),
                _ => return self.toast("Opening the encrypted draft… press Enter again in a moment"),
            }
        }
        let sealed =
            matches!(self.crypt.opened.get(&id), Some(Sealed::Open(u)) if u.encrypted) && kind == Some(Kind::Mime);
        let kept = self.unsealed(id).map(|u| std::mem::replace(&mut self.store.messages[id], u));
        let mut c = Compose::from_draft(&self.store, id);
        if let Some(original) = kept {
            self.store.messages[id] = original;
            self.carry_sealed_parts(&mut c, id);
        }
        c.encrypt = sealed || self.crypt.private.contains(&id);
        c.sign = self.to_be_signed(&c.message_id);
        self.open_compose(c);
    }

    fn key_list(&mut self, code: KeyCode, plain: bool, shift: bool) {
        let (up, down) = self.pages();
        match code {
            KeyCode::Up if shift => self.extend_marks(-1),
            KeyCode::Down if shift => self.extend_marks(1),
            KeyCode::PageUp if shift => self.extend_marks(-up),
            KeyCode::PageDown if shift => self.extend_marks(down),
            KeyCode::Home if shift => self.extend_marks(isize::MIN / 2),
            KeyCode::End if shift => self.extend_marks(isize::MAX / 2),
            KeyCode::Up => self.move_sel(-1),
            KeyCode::Down => self.move_sel(1),
            KeyCode::PageUp => self.move_sel(-up),
            KeyCode::PageDown => self.move_sel(down),
            KeyCode::Home => self.move_sel(isize::MIN / 2),
            KeyCode::End => self.move_sel(isize::MAX / 2),
            KeyCode::Enter => self.open_selected(),
            KeyCode::Right => self.focus = Focus::Reader,
            KeyCode::Left if self.sidebar_visible => self.focus = Focus::Sidebar,
            KeyCode::Backspace | KeyCode::Delete => {
                if self.filter.pop().is_some() {
                    self.rebuild();
                }
            }
            KeyCode::Char(' ') if self.filter.is_empty() => self.scroll_reader(self.reader_page as i32),
            KeyCode::Char(c) if plain => {
                self.filter.push(c);
                self.rebuild();
            }
            _ => {}
        }
    }

    fn key_reader(&mut self, code: KeyCode, plain: bool) {
        let page = self.reader_page.max(1) as i32;
        match code {
            KeyCode::Up => self.scroll_reader(-1),
            KeyCode::Down => self.scroll_reader(1),
            KeyCode::PageUp => self.scroll_reader(-page),
            KeyCode::PageDown | KeyCode::Char(' ') => self.scroll_reader(page),
            KeyCode::Home => self.reader_scroll = 0,
            KeyCode::End => self.reader_scroll = self.reader_max,
            KeyCode::Left => self.focus = Focus::List,
            KeyCode::Enter => self.open_selected(),
            KeyCode::Char(c) if plain => {
                self.focus = Focus::List;
                self.filter.push(c);
                self.rebuild();
            }
            _ => {}
        }
    }

    fn scroll_reader(&mut self, delta: i32) {
        let v = (self.reader_scroll as i32 + delta).clamp(0, self.reader_max as i32);
        self.reader_scroll = v as u16;
    }

    // ── mouse ────────────────────────────────────────────────────────────

    pub fn on_mouse(&mut self, ev: MouseEvent) {
        if !matches!(ev.kind, MouseEventKind::Moved) {
            self.touched();
            self.clip.settle();
        }
        let pos = Position::new(ev.column, ev.row);
        let down = matches!(ev.kind, MouseEventKind::Down(MouseButton::Left));
        let scroll = match ev.kind {
            MouseEventKind::ScrollDown => 1,
            MouseEventKind::ScrollUp => -1,
            _ => 0,
        };
        let none = KeyModifiers::empty();

        if self.overlay.is_some() || self.compose.is_some() {
            self.read.let_go();
        }
        if self.overlay.is_some() {
            if down {
                if let Some(&(_, i)) = self.hits.overlay.iter().find(|(r, _)| r.contains(pos)) {
                    match self.overlay.as_mut() {
                        Some(Overlay::Palette(p)) => p.sel = i,
                        Some(Overlay::Pick(p)) => p.sel = i,
                        Some(Overlay::Files(f)) => f.sel = i,
                        // Enter would change the key in use: too much for a click.
                        Some(Overlay::Keys(k)) => return k.sel = i,
                        _ => {}
                    }
                    let enter = KeyEvent::new(KeyCode::Enter, none);
                    self.key_overlay(&enter, Key::new(KeyCode::Enter, none));
                } else if !self.hits.overlay_area.contains(pos)
                    || matches!(self.overlay, Some(Overlay::Help(_) | Overlay::About))
                {
                    self.overlay = None;
                }
            } else if scroll != 0 && !matches!(self.overlay, Some(Overlay::About)) {
                let code = if scroll > 0 { KeyCode::Down } else { KeyCode::Up };
                // Text goes by three lines at a time, as in the reader.
                let lines = if matches!(self.overlay, Some(Overlay::Headers(_))) { 3 } else { 1 };
                for _ in 0..lines {
                    self.key_overlay(&KeyEvent::new(code, none), Key::new(code, none));
                }
            }
            return;
        }

        if let Some(c) = self.compose.as_deref_mut() {
            if down {
                self.text_drag = None;
                if let Some(&(_, i)) = self.hits.remedies.iter().find(|(r, _)| r.contains(pos)) {
                    if let Some(fix) = c.fix.as_mut() {
                        fix.sel = i;
                    }
                    return self.take_remedy();
                }
                c.fix = None;
                c.typing = false;
                if let Some(&(_, i)) = self.hits.suggestions.iter().find(|(r, _)| r.contains(pos)) {
                    c.suggest_sel = i;
                    c.accept_suggestion();
                } else if let Some((_, f)) = self.hits.compose_fields.iter().find(|(r, _)| r.contains(pos)) {
                    // Where a selection was started, a click is its other end.
                    if c.field != *f || !c.held() {
                        c.deselect();
                    }
                    c.field = *f;
                    c.suggestions.clear();
                    if let Some(hit) = self.hits.compose_text.iter().find(|(r, t, _)| t == f && r.contains(pos)) {
                        let at = pointed(c, hit, pos);
                        c.point(None, at);
                        self.text_drag = Some((*f, at));
                    }
                    if let Some(&(_, spot)) = self.hits.misspelt.iter().find(|(r, _)| r.contains(pos)) {
                        c.open_fix(&self.spell, spot);
                    }
                }
            } else if scroll != 0 && self.hits.compose_area.contains(pos) {
                let code = if scroll > 0 { KeyCode::Down } else { KeyCode::Up };
                c.fix = None;
                if c.field != Field::Body {
                    c.deselect();
                }
                c.field = Field::Body;
                for _ in 0..3 {
                    c.handle(&KeyEvent::new(code, none), &self.contacts, &mut self.clip);
                }
            } else if let (MouseEventKind::Drag(MouseButton::Left), Some((f, from))) = (ev.kind, self.text_drag) {
                if let Some(hit) = self.hits.compose_text.iter().find(|h| h.1 == f && c.field == f) {
                    let to = pointed(c, hit, pos);
                    // A click that trembles isn't a selection.
                    if to != from || c.selecting() {
                        c.fix = None;
                        c.point(Some(from), to);
                    }
                }
            } else if matches!(ev.kind, MouseEventKind::Up(_)) {
                self.text_drag = None;
            }
            return;
        }

        match ev.kind {
            MouseEventKind::Down(MouseButton::Left) => {
                if self.hits.side_handle == Some(ev.column) && self.hits.sidebar_area.contains(pos) {
                    self.drag = Some(Divider::Sidebar);
                    return;
                }
                if self.hits.list_handle == Some(ev.row) && ev.column >= self.hits.list_area.x {
                    self.drag = Some(Divider::List);
                    return;
                }
                if let Some(&(_, fi)) = self.hits.sidebar.iter().find(|(r, _)| r.contains(pos)) {
                    self.focus = Focus::Sidebar;
                    self.select_folder(fi);
                    return;
                }
                if let Some(&(_, id)) = self.hits.list.iter().find(|(r, _)| r.contains(pos)) {
                    self.focus = Focus::List;
                    // Ctrl (or ⌘ where the terminal passes it) gathers;
                    // Shift takes everything in between.
                    if ev.modifiers.intersects(KeyModifiers::CONTROL | KeyModifiers::SUPER) {
                        self.toggle_mark(id);
                        self.last_click = None;
                        return;
                    }
                    if ev.modifiers.contains(KeyModifiers::SHIFT) {
                        self.mark_to(id);
                        self.last_click = None;
                        return;
                    }
                    let double = self.last_click.is_some_and(|(t, prev)| prev == id && t.elapsed() < DOUBLE_CLICK);
                    // A plain click on another message lets the marks go.
                    if !self.marked.contains(&id) {
                        self.clear_marks();
                    }
                    self.select_id(id);
                    if double {
                        self.open_selected();
                    }
                    self.last_click = Some((Instant::now(), id));
                    return;
                }
                if self.hits.reader_area.contains(pos) {
                    // Links and such open as the button comes up, so that
                    // text can be selected from there.
                    let target = self.hits.reader.iter().find(|(r, _)| r.contains(pos)).map(|(_, t)| t.clone());
                    self.press_message(pos, target);
                }
            }
            MouseEventKind::Drag(MouseButton::Left) => match self.drag {
                Some(Divider::Sidebar) => {
                    self.sidebar_w = (ev.column.saturating_sub(self.hits.sidebar_area.x) + 1).clamp(18, 44);
                }
                Some(Divider::List) => {
                    let top = self.hits.body_top;
                    let h = self.hits.list_area.height + self.hits.reader_area.height;
                    // Dragged to a size of its own, it's no longer maximised.
                    if self.big_reader && Some(ev.row) != self.hits.list_handle {
                        self.big_reader = false;
                        self.read.keep_place();
                        self.chose("maximise_reading");
                    }
                    if h > 0 && !self.big_reader {
                        let pct = (ev.row.saturating_sub(top) as u32 * 100 / h as u32) as u16;
                        self.list_pct = pct.clamp(20, 80);
                    }
                }
                None => self.drag_message(pos),
            },
            MouseEventKind::Up(MouseButton::Left) => match self.drag.take() {
                Some(Divider::Sidebar) => self.chose("folders_width"),
                // Still maximised: it was a click, and nothing moved.
                Some(Divider::List) if self.big_reader => {}
                Some(Divider::List) => self.chose("list_height"),
                None => self.release_message(),
            },
            // The button came up where the terminal couldn't tell.
            MouseEventKind::Moved => self.release_message(),
            _ if scroll != 0 => {
                if self.hits.reader_area.contains(pos) {
                    self.scroll_reader(3 * scroll);
                } else if self.hits.list_area.contains(pos) {
                    self.move_sel(scroll as isize);
                } else if self.hits.sidebar_area.contains(pos) {
                    self.step_folder(scroll as isize);
                }
            }
            _ => {}
        }
    }
}

/// The place under the pointer in the text being written. Past its edges,
/// it's just out of view, so dragging there scrolls.
fn pointed(c: &Compose, (r, field, scroll): &(Rect, Field, usize), pos: Position) -> Place {
    let along = |at: u16, start: u16, len: u16, scroll: usize| match at.checked_sub(start) {
        None => scroll.saturating_sub(1),
        Some(d) => scroll + d.min(len) as usize,
    };
    if *field == Field::Body {
        c.place_at(along(pos.y, r.y, r.height, *scroll), pos.x.saturating_sub(r.x) as usize)
    } else {
        c.place_at(0, along(pos.x, r.x, r.width, *scroll))
    }
}

impl Files {
    fn load(&mut self) {
        self.entries.clear();
        self.error = None;
        match std::fs::read_dir(&self.dir) {
            Ok(rd) => {
                for e in rd.flatten() {
                    let name = e.file_name().to_string_lossy().into_owned();
                    let meta = e.metadata().ok();
                    let dir = meta.as_ref().is_some_and(|m| m.is_dir());
                    let size = meta.map(|m| m.len()).unwrap_or(0);
                    self.entries.push(FileEntry { name, dir, size });
                }
                self.entries.sort_by(|a, b| b.dir.cmp(&a.dir).then(a.name.to_lowercase().cmp(&b.name.to_lowercase())));
            }
            Err(e) => self.error = Some(e.to_string()),
        }
        self.refilter();
    }

    fn refilter(&mut self) {
        let q = self.input.text();
        let hidden_ok = q.starts_with('.');
        let mut scored: Vec<(i32, usize, Vec<usize>)> = self
            .entries
            .iter()
            .enumerate()
            .filter(|(_, e)| hidden_ok || !e.name.starts_with('.'))
            .filter_map(|(i, e)| fuzzy::score(&q, &e.name).map(|(s, h)| (s, i, h)))
            .collect();
        if !q.is_empty() {
            scored.sort_by_key(|(s, _, _)| std::cmp::Reverse(*s));
        }
        self.shown = scored.into_iter().map(|(_, i, h)| (i, h)).collect();
        self.sel = 0;
    }

    fn up(&mut self) {
        let Some(parent) = self.dir.parent().map(|p| p.to_path_buf()) else { return };
        let from = self.dir.file_name().map(|n| n.to_string_lossy().into_owned());
        self.dir = parent;
        self.input = LineInput::default();
        self.load();
        if let Some(from) = from
            && let Some(pos) = self.shown.iter().position(|(i, _)| self.entries[*i].name == from)
        {
            self.sel = pos;
        }
    }
}

pub use crate::data::human_size;

fn walk(
    id: usize,
    children: &HashMap<usize, Vec<usize>>,
    depth: u8,
    guides: Vec<bool>,
    last: bool,
    count: usize,
    out: &mut Vec<Row>,
) {
    out.push(Row::Msg(MsgRow { id, depth, guides: guides.clone(), last, count }));
    if let Some(kids) = children.get(&id) {
        let n = kids.len();
        for (i, k) in kids.iter().enumerate() {
            let mut g = guides.clone();
            if depth > 0 {
                g.push(!last);
            }
            walk(*k, children, depth.saturating_add(1), g, i + 1 == n, 0, out);
        }
    }
}

/// Write a file only you can read.
pub fn write_private(path: &std::path::Path, data: &[u8]) -> std::io::Result<()> {
    use std::io::Write;
    #[cfg(unix)]
    use std::os::unix::fs::OpenOptionsExt;
    let _ = std::fs::remove_file(path);
    let mut o = std::fs::OpenOptions::new();
    o.write(true).create_new(true);
    #[cfg(unix)]
    o.mode(0o600);
    o.open(path)?.write_all(data)
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    pub(crate) fn app() -> App {
        let settings = Settings::default();
        let opts = Options { theme: 0, icons: IconSet::Unicode, depth: Some(Depth::True), threaded: false };
        App::new(opts, Keymap::defaults(), settings)
    }

    fn press(app: &mut App, spec: &str) {
        let k = Key::parse(spec).unwrap();
        app.on_key(KeyEvent::new(k.code, k.mods));
    }

    fn type_text(app: &mut App, s: &str) {
        for c in s.chars() {
            app.on_key(KeyEvent::new(KeyCode::Char(c), KeyModifiers::empty()));
        }
    }

    #[test]
    fn several_at_once() {
        let mut a = app();
        let ids = a.msg_ids();
        press(&mut a, "shift+down");
        press(&mut a, "shift+down");
        assert_eq!(a.marked.len(), 3);
        // Back up a step: the run shrinks.
        press(&mut a, "shift+up");
        assert_eq!(a.marked.iter().copied().collect::<Vec<_>>(), {
            let mut v = ids[..2].to_vec();
            v.sort();
            v
        });
        press(&mut a, "shift+down");
        press(&mut a, "ctrl+e");
        for &id in &ids[..3] {
            assert_eq!(a.store.messages[id].folder, Role::Archive);
        }
        assert!(a.marked.is_empty(), "archived marks go with their messages");
        assert_eq!(a.toast.as_ref().unwrap().0.split(" · ").next(), Some("Archived 3 messages"));
        press(&mut a, "ctrl+z");
        for &id in &ids[..3] {
            assert_eq!(a.store.messages[id].folder, Role::Inbox, "one undo brings back all three");
        }

        // Star them all, then all again takes the stars off.
        a.marked = ids[3..5].iter().copied().collect();
        press(&mut a, "ctrl+s");
        assert!(ids[3..5].iter().all(|&i| a.store.messages[i].flagged));
        assert_eq!(a.marked.len(), 2, "stars keep the selection");
        press(&mut a, "ctrl+s");
        assert!(ids[3..5].iter().all(|&i| !a.store.messages[i].flagged));

        // Esc lets the marks go first, and only then the rest.
        press(&mut a, "esc");
        assert!(a.marked.is_empty());

        // Everything here.
        press(&mut a, "ctrl+a");
        assert_eq!(a.marked.len(), a.msg_ids().len());
        press(&mut a, "esc");

        // A plain click elsewhere drops them; Ctrl+click gathers.
        a.toggle_mark(ids[1]);
        assert_eq!(a.marked.len(), 2, "the message you were on comes along");
        a.toggle_mark(ids[4]);
        a.toggle_mark(ids[1]);
        assert_eq!(a.marked.len(), 2);
        a.mark_to(ids[6]);
        assert_eq!(a.marked.len(), 6, "from the last Ctrl+click (ids[1]) to here");
        let mut a = app();
        let ids = a.msg_ids();
        a.toggle_mark(ids[2]);
        a.mark_to(ids[4]);
        assert_eq!(a.marked.len(), 3);
    }

    #[test]
    fn mark_all_read_and_spam() {
        let mut a = app();
        let unread = |a: &App| a.msg_ids().into_iter().filter(|&i| a.store.messages[i].unread).count();
        assert!(unread(&a) > 1);
        a.run(Action::MarkAllRead);
        assert_eq!(unread(&a), 0);
        a.run(Action::Undo);
        assert!(unread(&a) > 1);

        // Gmail has a Spam folder in the demo.
        let gmail = a.store.accounts.iter().position(|x| x.name == "Gmail").unwrap();
        let inbox = a.store.folder_of(gmail, Role::Inbox).unwrap();
        a.select_folder(inbox);
        let id = a.sel.unwrap();
        assert!(a.offered(Action::Spam) && !a.offered(Action::NotSpam));
        a.run(Action::Spam);
        assert_eq!(a.store.messages[id].folder, Role::Spam);
        let spam = a.store.folder_of(gmail, Role::Spam).unwrap();
        a.select_folder(spam);
        a.select_id(id);
        assert!(a.offered(Action::NotSpam) && !a.offered(Action::Spam));
        a.run(Action::NotSpam);
        assert_eq!(a.store.messages[id].folder, Role::Inbox);
    }

    #[test]
    fn archive_and_undo() {
        let mut a = app();
        let id = a.sel.unwrap();
        press(&mut a, "ctrl+e");
        assert_eq!(a.store.messages[id].folder, Role::Archive);
        assert!(a.row_of(id).is_none());
        press(&mut a, "ctrl+z");
        assert_eq!(a.store.messages[id].folder, Role::Inbox);
        assert_eq!(a.sel, Some(id));
    }

    #[test]
    fn delete_twice_is_forever() {
        let mut a = app();
        let id = a.sel.unwrap();
        press(&mut a, "ctrl+d");
        assert_eq!(a.store.messages[id].folder, Role::Trash);
        let trash = a.store.folder_of(a.store.messages[id].account, Role::Trash).unwrap();
        a.select_folder(trash);
        a.select_id(id);
        press(&mut a, "ctrl+d");
        assert!(a.store.messages[id].deleted);
    }

    #[test]
    fn a_draft_goes_alone_from_its_conversation() {
        let mut a = app();
        let original = a.sel.unwrap();
        for text in ["One", "Two", "Three"] {
            a.select_id(original);
            press(&mut a, "ctrl+r");
            type_text(&mut a, text);
            press(&mut a, "esc");
        }
        let n = a.store.messages.len();
        let ids = [n - 3, n - 2, n - 1];
        let thread = a.store.messages[original].thread;
        assert!(
            ids.iter().all(|&i| a.store.messages[i].folder == Role::Drafts && a.store.messages[i].thread == thread)
        );
        let left = |a: &App| ids.iter().filter(|&&i| !a.store.messages[i].deleted).count();
        a.view = View::Threaded;
        let drafts = a.store.folder_of(a.store.messages[original].account, Role::Drafts).unwrap();
        a.select_folder(drafts);
        // The first as well as one in the middle: only that one goes.
        for id in ids {
            a.select_id(id);
            press(&mut a, "ctrl+d");
            assert!(a.store.messages[id].deleted && left(&a) == 2);
            press(&mut a, "ctrl+z");
            assert_eq!(left(&a), 3);
        }
        // Those marked go, and no others.
        a.marked = [ids[0], ids[2]].into_iter().collect();
        press(&mut a, "ctrl+d");
        assert!(left(&a) == 1 && !a.store.messages[ids[1]].deleted);
        press(&mut a, "ctrl+z");
        // Deleting the conversation where it's listed with its drafts, as in
        // a search, leaves them.
        a.search = Some(format!("subject:\"{}\"", a.store.messages[original].subject));
        a.rebuild();
        assert!(ids.iter().chain([&original]).all(|&i| a.row_of(i).is_some()));
        a.select_id(original);
        a.delete();
        assert_eq!((a.store.messages[original].folder, left(&a)), (Role::Trash, 3));
    }

    #[test]
    fn reply_send_and_unsend() {
        let mut a = app();
        let id = a.sel.unwrap();
        press(&mut a, "ctrl+r");
        assert!(a.compose.is_some());
        type_text(&mut a, "Lovely, see you then.");
        let before = a.store.messages.len();
        press(&mut a, "ctrl+y");
        assert!(a.compose.is_none(), "sent");
        assert_eq!(a.store.messages.len(), before + 1);
        let sent = a.store.messages.last().unwrap();
        assert_eq!(sent.folder, Role::Sent);
        assert!(sent.body.starts_with("Lovely, see you then."));
        // The welcome message is plain text, so the reply is too.
        assert!(sent.html_body.is_none(), "answered in kind");
        assert!(a.store.messages[id].replied);
        press(&mut a, "ctrl+z");
        assert!(a.compose.is_some(), "back to editing");
        assert!(a.store.messages.last().unwrap().deleted);
    }

    #[test]
    fn escape_keeps_a_draft() {
        let mut a = app();
        press(&mut a, "ctrl+n");
        type_text(&mut a, "ada");
        press(&mut a, "enter"); // accept the suggestion
        let drafts_before = a.store.messages.iter().filter(|m| m.folder == Role::Drafts && !m.deleted).count();
        press(&mut a, "esc");
        assert!(a.compose.is_none());
        let drafts = a.store.messages.iter().filter(|m| m.folder == Role::Drafts && !m.deleted).count();
        assert_eq!(drafts, drafts_before + 1);
        let d = a.store.messages.iter().rfind(|m| m.folder == Role::Drafts).unwrap();
        assert_eq!(d.to.first().map(|x| x.addr.as_str()), Some("ada@lindqvist.example"));
    }

    #[test]
    fn nothing_written_leaves_no_draft() {
        let drafts = |a: &App| a.store.messages.iter().filter(|m| m.folder == Role::Drafts && !m.deleted).count();
        let saved = |a: &App| a.toast.as_ref().is_some_and(|t| t.0.contains("Draft saved"));
        // A message with people to answer, a file, and a signature to swap.
        let start = || {
            let mut a = app();
            let has_file = |m: &Message| !m.attachments.is_empty() && !m.is_mine() && m.folder == Role::Inbox;
            let id = a.store.messages.iter().position(has_file).unwrap();
            a.sel = Some(id);
            a.store.accounts[a.store.messages[id].account].signature = "Sam\nof the studio".into();
            a
        };
        // Saves itself, as it would a moment after the last key.
        let autosave = |a: &mut App| {
            let c = a.compose.as_mut().unwrap();
            (c.dirty, c.last_edit) = (true, Instant::now() - AUTOSAVE_AFTER * 2);
            a.tick();
        };
        for top in [false, true] {
            for key in ["ctrl+r", "alt+r", "ctrl+f", "ctrl+n"] {
                let open = |what: &[&str]| {
                    let mut a = start();
                    a.settings.reply_top = top;
                    let before = drafts(&a);
                    press(&mut a, key);
                    what.iter().for_each(|k| press(&mut a, k));
                    (a, before)
                };
                let (mut a, before) = open(&[]);
                autosave(&mut a);
                assert_eq!(drafts(&a), before, "{key}: nothing to save");
                press(&mut a, "esc");
                assert!(a.compose.is_none() && drafts(&a) == before && !saved(&a), "{key}");
                // Quitting is the same.
                let (mut a, before) = open(&[]);
                a.run(Action::Quit);
                assert!(a.quit && drafts(&a) == before, "{key}");
                // Typed, saved by itself, and taken back.
                let (mut a, before) = open(&[]);
                a.compose.as_mut().unwrap().field = Field::Body;
                type_text(&mut a, "x");
                autosave(&mut a);
                assert_eq!(drafts(&a), before + 1, "{key}");
                press(&mut a, "backspace");
                press(&mut a, "esc");
                assert_eq!((drafts(&a), saved(&a)), (before, false), "{key}");
                // Sent from another address, with its signature.
                let (mut a, before) = open(&[]);
                a.compose.as_mut().unwrap().field = Field::From;
                press(&mut a, "right");
                press(&mut a, "esc");
                assert_eq!(drafts(&a), before, "{key}: only From is different");
                // Anything written is kept, and so is what you save yourself.
                let (mut a, before) = open(&[]);
                a.compose.as_mut().unwrap().field = Field::Body;
                type_text(&mut a, "x");
                press(&mut a, "esc");
                assert!(drafts(&a) == before + 1 && saved(&a), "{key}");
                if key != "ctrl+n" {
                    let (mut a, before) = open(&["ctrl+s", "esc"]);
                    assert_eq!(drafts(&a), before + 1, "{key}: saved on purpose");
                    a.compose = None;
                }
            }
        }
        // Leaving a file out of a forward is a change.
        let mut a = start();
        let before = drafts(&a);
        press(&mut a, "ctrl+f");
        a.compose.as_mut().unwrap().attachments.clear();
        press(&mut a, "esc");
        assert_eq!(drafts(&a), before + 1);
        // A draft that's only opened stays, and so does what was sent and
        // taken back, with nothing typed in either.
        let id = a.store.messages.iter().position(|m| m.folder == Role::Drafts && !m.deleted).unwrap();
        a.open_draft(id);
        press(&mut a, "esc");
        assert_eq!(drafts(&a), before + 1);
        let mut a = start();
        let before = drafts(&a);
        press(&mut a, "ctrl+r");
        a.run(Action::Send);
        if a.compose.is_some() {
            a.run(Action::Send); // it asked first
        }
        assert!(a.compose.is_none());
        press(&mut a, "ctrl+z");
        press(&mut a, "esc");
        assert_eq!(drafts(&a), before + 1, "taken back, so it's kept");
    }

    #[test]
    fn palette_search_and_folders() {
        let mut a = app();
        press(&mut a, "ctrl+k");
        type_text(&mut a, "porto");
        press(&mut a, "enter");
        assert_eq!(a.search.as_deref(), Some("porto"));
        assert!(a.rows.iter().filter(|r| matches!(r, Row::Msg(_))).count() >= 3);
        press(&mut a, "esc");
        assert!(a.search.is_none());
        press(&mut a, "ctrl+k");
        type_text(&mut a, "studio inbox");
        press(&mut a, "enter");
        assert_eq!(a.store.folders[a.folder].account, Some(3));
    }

    #[test]
    fn palette_sections() {
        // Every action has one place, bar the palette itself, and those for
        // any text: they have one for reading and one for writing.
        for a in Action::ALL {
            let places = SECTIONS.iter().flat_map(|(_, v)| v.iter()).filter(|&&b| b == a).count();
            let want = match a {
                Action::Palette | Action::WritingPalette => 0,
                _ if a.scope() == Scope::Text => 2,
                _ => 1,
            };
            assert_eq!(places, want, "{a:?}");
        }
        let headings = |a: &App, q: &str| {
            let mut v: Vec<&str> = a.palette_items(q).iter().map(|i| i.group).collect();
            v.dedup();
            v
        };
        let mut a = app();
        let all = headings(&a, "");
        assert_eq!(all[..8], ["Write", "Organise", "Read", "View", "Manage folders", "Accounts", "PGP", "tuimail"]);
        // Each heading comes once.
        assert_eq!(all.iter().collect::<std::collections::HashSet<_>>().len(), all.len());
        // Typing ranks actions together, whatever their section.
        let found = a.palette_items("key");
        assert!(found.iter().filter(|i| i.group == "Actions").count() > 3);
        assert_eq!(headings(&a, "key").iter().filter(|g| **g == "Actions").count(), 1);
        assert!(matches!(a.palette_items("archive")[0].cmd, Cmd::Run(Action::Archive)));
        let at = |a: &App, want: Action| -> Vec<&str> {
            let items = a.palette_items("");
            items.iter().filter(|i| matches!(i.cmd, Cmd::Run(b) if b == want)).map(|i| i.group).collect()
        };
        assert_eq!(at(&a, Action::SelectText), ["Read"]);
        assert!(at(&a, Action::CopyText).is_empty(), "nothing is selected");
        // What the draft can do comes first while writing, and only then.
        press(&mut a, "ctrl+n");
        assert_eq!(headings(&a, "")[..2], ["This draft", "Write"]);
        assert!(matches!(a.palette_items("")[0].cmd, Cmd::Run(Action::Send)));
        assert_eq!((at(&a, Action::SelectText), at(&a, Action::CopyText)), (vec!["This draft"], vec!["This draft"]));
    }

    #[test]
    fn about_says_what_this_is_and_which_version() {
        use crate::ui::tests::render_text;
        let mut a = app();
        press(&mut a, "ctrl+k");
        type_text(&mut a, "about");
        press(&mut a, "enter");
        assert!(matches!(a.overlay, Some(Overlay::About)));
        let text = render_text(&mut a, 120, 40);
        let version = format!("Version {}", crate::version());
        for want in [" About ", env!("CARGO_PKG_DESCRIPTION"), &version, "any key closes"] {
            assert!(text.contains(want), "no {want:?} in {text}");
        }
        // Scrolling on from the palette doesn't take it away; a key does.
        let none = KeyModifiers::empty();
        a.on_mouse(MouseEvent { kind: MouseEventKind::ScrollDown, column: 60, row: 10, modifiers: none });
        assert!(matches!(a.overlay, Some(Overlay::About)));
        press(&mut a, "x");
        assert!(a.overlay.is_none() && a.filter.is_empty());
        // It fits the smallest window there's room to draw in.
        a.run(Action::About);
        let text = render_text(&mut a, 40, 10);
        assert!(text.contains(&version) && text.contains("any key closes"), "{text}");
    }

    #[test]
    fn the_palette_opens_while_writing_and_spares_the_draft() {
        use crate::ui::tests::render_text;
        let mut a = writing("one two three");
        // Ctrl+K edits, as everywhere text is typed; Ctrl+X is the palette.
        press(&mut a, "ctrl+home");
        press(&mut a, "ctrl+right");
        press(&mut a, "ctrl+k");
        assert!(a.overlay.is_none());
        let text = draft(&a).body.text();
        assert!(text.len() < "one two three".len() && "one two three".starts_with(&text), "{text:?}");
        press(&mut a, "ctrl+z");
        assert_eq!(draft(&a).body.text(), "one two three");
        assert!(render_text(&mut a, 120, 40).contains("Ctrl+X commands"));
        press(&mut a, "ctrl+x");
        assert!(matches!(a.overlay, Some(Overlay::Palette(_))));
        assert!(render_text(&mut a, 120, 40).contains("Sign this message"));
        press(&mut a, "ctrl+x");
        assert!(a.overlay.is_none() && a.compose.is_some(), "the same key closes it");

        // Nothing in it is about the mail behind, whatever's typed.
        for q in ["", "a", "reply", "new", "inbox", "porto", "archive", "open"] {
            for i in a.palette_items(q) {
                assert!(matches!(i.cmd, Cmd::Run(_) | Cmd::Theme(_)), "{q:?} offers {}", i.label);
            }
        }
        // And everything in it leaves the draft as it was written.
        let all: Vec<Cmd> = a.palette_items("").into_iter().map(|i| i.cmd).collect();
        assert!(all.iter().any(|c| matches!(c, Cmd::Run(Action::SignOnly))));
        assert!(all.iter().any(|c| matches!(c, Cmd::Run(Action::MakeKey))));
        for cmd in all {
            if matches!(cmd, Cmd::Run(Action::Send)) {
                continue;
            }
            let said = format!("{cmd:?}");
            a.execute(cmd);
            assert_eq!(a.compose.as_deref().map(|c| c.body.text()).as_deref(), Some("one two three"), "{said}");
        }
        a.overlay = None;

        // Messages name the key that works where they're read.
        a.toast("No PGP key · Ctrl+K › Make a PGP key");
        assert!(render_text(&mut a, 140, 40).contains("Ctrl+X › Make a PGP key"));
        a.compose.as_mut().unwrap().warning = Some("No key for Bo · Ctrl+K › Look up keys".into());
        assert!(render_text(&mut a, 140, 40).contains("Ctrl+X › Look up keys"));
        a.compose = None;
        let screen = render_text(&mut a, 140, 40);
        assert!(screen.contains("Ctrl+K › Make a PGP key"), "{screen}");
        a.toast = None;
        assert!(render_text(&mut a, 140, 40).contains("Ctrl+K commands"));
    }

    #[test]
    fn move_and_label_pickers() {
        let mut a = app();
        let gmail_inbox = a.store.folder_of(1, Role::Inbox).unwrap();
        a.select_folder(gmail_inbox);
        let id = a.sel.unwrap();
        press(&mut a, "ctrl+l");
        type_text(&mut a, "rece");
        press(&mut a, "enter");
        assert!(a.store.messages[id].labels.iter().any(|l| l == "Receipts"));
        press(&mut a, "esc");
        press(&mut a, "ctrl+g");
        type_text(&mut a, "trash");
        press(&mut a, "enter");
        assert_eq!(a.store.messages[id].folder, Role::Trash);
    }

    /// An app with British English to check against, writing a message.
    fn writing(body: &str) -> App {
        let mut a = app();
        a.spell = crate::spell::Spelling::for_locale("en_GB.UTF-8", &Default::default());
        press(&mut a, "ctrl+n");
        a.compose.as_mut().unwrap().field = Field::Body;
        type_text(&mut a, body);
        a
    }

    fn draft(a: &App) -> &Compose {
        a.compose.as_deref().unwrap()
    }

    #[test]
    fn ctrl_j_rewraps_every_paragraph_selected() {
        let mut a = writing("");
        let quote = "> one\n> two\n>\n> three\n> four\n\n> five\n> six";
        let body = &mut a.compose.as_deref_mut().unwrap().body;
        *body = crate::editor::TextArea::new(quote);
        body.set_cursor(0, 0);
        press(&mut a, "alt+a");
        for _ in 0..4 {
            press(&mut a, "down");
        }
        press(&mut a, "end");
        press(&mut a, "ctrl+j");
        assert_eq!(draft(&a).body.text(), "> one two\n>\n> three four\n\n> five\n> six");
        assert!(!draft(&a).selecting());
        press(&mut a, "ctrl+z");
        assert_eq!(draft(&a).body.text(), quote);
    }

    #[test]
    fn selecting_cutting_and_pasting_while_writing() {
        use crate::ui::tests::render_text;
        let body = |a: &App| draft(a).body.text();
        let toast = |a: &App| a.toast.as_ref().map(|t| t.0.clone()).unwrap_or_default();
        let mut a = writing("one two");
        press(&mut a, "enter");
        type_text(&mut a, "three");
        assert!(render_text(&mut a, 120, 40).contains("Alt+A select"));
        // Nothing cut yet: Ctrl+U says so and leaves the text be.
        press(&mut a, "ctrl+u");
        assert_eq!((body(&a).as_str(), toast(&a).contains("Nothing to paste")), ("one two\nthree", true));
        press(&mut a, "alt+6");
        assert!(toast(&a).contains("Alt+A starts"), "{}", toast(&a));

        // Alt+A, plain arrows (up from the first line stays in the text),
        // and the keys that matter then.
        press(&mut a, "alt+a");
        press(&mut a, "up");
        press(&mut a, "up");
        assert_eq!((draft(&a).field, draft(&a).body.cursor()), (Field::Body, (0, 0)));
        for w in [80, 120] {
            let screen = render_text(&mut a, w, 40);
            for want in ["Ctrl+K cut", "Alt+6 copy", "Ctrl+U paste", "Ctrl+J re-wrap", "Esc cancel"] {
                assert_eq!(screen.matches(want).count(), 1, "{w}, {want}: {screen}");
            }
        }
        // Esc drops it, and only then closes the window.
        press(&mut a, "esc");
        assert!(a.compose.is_some() && !draft(&a).selecting());
        press(&mut a, "alt+a");
        press(&mut a, "ctrl+right");
        press(&mut a, "ctrl+k");
        assert_eq!((body(&a).as_str(), draft(&a).selecting()), (" two\nthree", false));
        press(&mut a, "ctrl+end");
        press(&mut a, "ctrl+u");
        press(&mut a, "ctrl+u");
        assert_eq!(body(&a), " two\nthreeoneone");
        press(&mut a, "ctrl+z");
        assert_eq!(body(&a), " two\nthreeone", "each paste is undone by itself");

        // Cuts in a row add up; anything in between starts anew.
        press(&mut a, "ctrl+home");
        for _ in 0..3 {
            press(&mut a, "ctrl+k");
        }
        assert_eq!((body(&a).as_str(), a.clip.text()), ("", " two\nthreeone"));
        press(&mut a, "ctrl+u");
        press(&mut a, "ctrl+home");
        press(&mut a, "ctrl+k");
        assert_eq!((body(&a).as_str(), a.clip.text()), ("\nthreeone", " two"));

        // What was selected is for the system's clipboard too. Cutting to
        // the end of a line leaves that alone, unless it adds to some.
        let mut clip = Clip::default();
        let mut key = |a: &mut App, spec: &str| {
            let k = Key::parse(spec).unwrap();
            let c = a.compose.as_mut().unwrap();
            c.handle(&KeyEvent::new(k.code, k.mods), &[], &mut clip);
            clip.take_owed()
        };
        let mut w = writing("one two");
        press(&mut w, "enter");
        type_text(&mut w, "three");
        press(&mut w, "ctrl+home");
        assert_eq!(key(&mut w, "ctrl+k"), None);
        assert_eq!(key(&mut w, "ctrl+k"), None);
        clip.settle();
        let mut key = |a: &mut App, spec: &str| {
            let k = Key::parse(spec).unwrap();
            let c = a.compose.as_mut().unwrap();
            c.handle(&KeyEvent::new(k.code, k.mods), &[], &mut clip);
            clip.take_owed()
        };
        assert_eq!(key(&mut w, "shift+right"), None);
        assert_eq!(key(&mut w, "ctrl+k").as_deref(), Some("t"));
        assert_eq!(key(&mut w, "ctrl+k").as_deref(), Some("three"));

        // Copied, into the subject, where a line break is a space; what's
        // selected there makes way for it. The same with the terminal's paste.
        let mut a = writing("one");
        press(&mut a, "enter");
        type_text(&mut a, "two");
        press(&mut a, "shift+up");
        press(&mut a, "shift+home");
        press(&mut a, "alt+6");
        assert_eq!((body(&a).as_str(), a.clip.text(), draft(&a).selecting()), ("one\ntwo", "one\ntwo", false));
        a.compose.as_mut().unwrap().field = Field::Subject;
        type_text(&mut a, "Hi there");
        press(&mut a, "shift+up");
        press(&mut a, "ctrl+u");
        assert_eq!((draft(&a).subject.text().as_str(), draft(&a).field), ("one two", Field::Subject));
        press(&mut a, "alt+a");
        press(&mut a, "ctrl+left");
        assert!(!render_text(&mut a, 120, 40).contains("re-wrap"), "only in the text");
        a.on_paste("2");
        assert_eq!(draft(&a).subject.text(), "one 2");
        // Leaving a field drops what was selected in it.
        press(&mut a, "alt+a");
        press(&mut a, "home");
        press(&mut a, "tab");
        press(&mut a, "shift+tab");
        assert!(draft(&a).field == Field::Subject && !draft(&a).selecting());

        // Recipients complete after a cut as they do after typing.
        a.compose.as_mut().unwrap().field = Field::To;
        type_text(&mut a, "priyaxx");
        assert!(draft(&a).suggestions.is_empty());
        press(&mut a, "shift+left");
        press(&mut a, "shift+left");
        press(&mut a, "ctrl+k");
        assert!(draft(&a).to.text() == "priya" && !draft(&a).suggestions.is_empty());
        // Alt+A puts them away: the arrows are for the text now.
        press(&mut a, "alt+a");
        assert!(draft(&a).suggestions.is_empty() && draft(&a).held());

        // From, with no text of its own, leads to the body. What was cut is
        // there for the next message.
        a.compose.as_mut().unwrap().field = Field::From;
        press(&mut a, "alt+a");
        assert!(draft(&a).field == Field::Body && draft(&a).held());
        press(&mut a, "ctrl+p");
        assert!(draft(&a).preview && !draft(&a).selecting());
        press(&mut a, "ctrl+k");
        assert_eq!(body(&a), "one\ntwo", "nothing is cut from the preview");
        a.compose = None;
        press(&mut a, "ctrl+n");
        a.compose.as_mut().unwrap().field = Field::Subject;
        press(&mut a, "ctrl+u");
        assert_eq!(draft(&a).subject.text(), "xx");
    }

    #[test]
    fn f7_goes_through_the_misspelt_words() {
        let mut a = writing("I recieve teh colour");
        a.compose.as_mut().unwrap().subject.set("Definately");
        let word = |a: &App| draft(a).fix.as_ref().map(|f| f.word.clone());
        // The cursor is at the end: round to the subject, then down the body.
        for want in ["Definately", "recieve", "teh", "Definately", "recieve"] {
            press(&mut a, "f7");
            assert_eq!(word(&a).as_deref(), Some(want));
        }
        press(&mut a, "enter");
        assert_eq!(draft(&a).body.line(0), "I receive teh colour");
        assert_eq!((draft(&a).body.cursor(), word(&a)), ((0, 9), None), "after the word, the list gone");
        assert!(draft(&a).dirty);
        press(&mut a, "ctrl+z");
        assert_eq!(draft(&a).body.line(0), "I recieve teh colour");
        // Others than the first; round the ends of the list.
        press(&mut a, "f7");
        press(&mut a, "f7");
        assert_eq!(word(&a).as_deref(), Some("teh"));
        press(&mut a, "down");
        let second = draft(&a).fix.as_ref().unwrap().remedies[1].clone();
        press(&mut a, "enter");
        let Remedy::Use(second) = second else { panic!("{second:?}") };
        assert_eq!(draft(&a).body.line(0), format!("I recieve {second} colour"));
        // In the subject.
        a.compose.as_mut().unwrap().field = Field::To;
        press(&mut a, "f7");
        press(&mut a, "enter");
        assert_eq!((draft(&a).subject.text().as_str(), draft(&a).field), ("Definitely", Field::Subject));
        // Esc closes the list, and only then the window; typing goes on typing.
        press(&mut a, "f7");
        press(&mut a, "esc");
        assert!(a.compose.is_some() && word(&a).is_none());
        press(&mut a, "f7");
        type_text(&mut a, "d");
        assert_eq!((draft(&a).body.line(0), word(&a)), (format!("I recieved {second} colour"), None));
        // Any other action closes it as well.
        press(&mut a, "f7");
        assert!(word(&a).is_some());
        press(&mut a, "ctrl+s");
        assert!(word(&a).is_none());
        let mut a = writing("All is well here");
        press(&mut a, "f7");
        assert!(word(&a).is_none() && a.toast.as_ref().unwrap().0.contains("No misspelt words"));
    }

    #[test]
    fn words_can_be_added_or_ignored() {
        let mut a = writing("qwzx and tuimail and qwzx");
        press(&mut a, "ctrl+home");
        press(&mut a, "f7");
        press(&mut a, "up"); // the last: ignore it here
        press(&mut a, "enter");
        press(&mut a, "f7");
        assert_eq!(draft(&a).fix.as_ref().unwrap().word, "tuimail", "both are ignored");
        press(&mut a, "up");
        press(&mut a, "up");
        press(&mut a, "enter");
        assert!(a.toast.as_ref().unwrap().0.contains("“tuimail” is in your dictionary"));
        press(&mut a, "f7");
        assert!(draft(&a).fix.is_none());
        // The next message knows the one, not the other.
        let spell = std::mem::take(&mut a.spell);
        let mut b = writing("");
        b.spell = spell;
        type_text(&mut b, "qwzx and tuimail ");
        press(&mut b, "ctrl+home");
        press(&mut b, "f7");
        press(&mut b, "f7");
        assert_eq!(draft(&b).fix.as_ref().unwrap().word, "qwzx");
    }

    #[test]
    fn spelling_can_be_off_or_have_no_dictionary() {
        let mut a = writing("teh ");
        a.run(Action::CheckSpelling);
        assert!(a.unsaved.contains("spelling"));
        assert!(matches!(a.choices(&a.unsaved)[..], [("spelling", crate::config::Setting::Flag(false))]));
        press(&mut a, "f7");
        assert!(draft(&a).fix.is_none() && a.toast.as_ref().unwrap().0.contains("Check spelling as you write"));
        a.run(Action::CheckSpelling);
        press(&mut a, "f7");
        assert!(draft(&a).fix.is_some());
        let mut a = writing("");
        a.spell = crate::spell::Spelling::for_locale("de_DE.UTF-8", &Default::default());
        press(&mut a, "f7");
        assert!(a.toast.as_ref().unwrap().0.contains("de_DE"));
    }
}
