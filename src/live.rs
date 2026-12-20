//! The app's side of syncing: building the mailbox from the cache, taking
//! in what the workers report, and turning what you do into changes on the
//! server.

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::mpsc::{Receiver, Sender, channel};
use std::time::{Duration, Instant};

use chrono::{DateTime, Datelike, Local, TimeZone};

use crate::account::{Account, AccountConfig, Provider, keychain};
use crate::app::{App, Snapshot};
use crate::cache::{Cache, FolderRow, MessageRow, role_from};
use crate::data::{self, Attachment, BodyState, Folder, Message, Role, Store};
use crate::keys::Action;
use crate::mime;
use crate::oauth;
use crate::outbox::Outbox;
use crate::sending::Queued;
use crate::sync::{self, Change, Event, Op, Purpose, State};

/// Account colours, in the order accounts are added.
const HUES: [f32; 8] = [205.0, 14.0, 262.0, 96.0, 330.0, 170.0, 45.0, 290.0];
/// How long a delete-forever waits, so undo can still catch it.
pub const EXPUNGE_AFTER: Duration = Duration::from_secs(8);

/// Saves an account's new refresh token in the keychain, from a thread of
/// its own (the keychain stays off the async runtime).
pub fn keep_token(address: &str) -> oauth::Save {
    let key = oauth::keychain_name(address);
    Box::new(move |token: &str| {
        let (key, token) = (key.clone(), token.to_string());
        std::thread::spawn(move || keychain::set(&key, &token)).join().unwrap_or_else(|_| Err("keychain".into()))
    })
}

pub struct Live {
    pub cache: Cache,
    /// Connection details, by account index.
    pub accounts: Vec<Account>,
    pub handles: Vec<Option<sync::Handle>>,
    pub states: Vec<State>,
    pub events: Receiver<Event>,
    pub tx: Sender<Event>,
    /// Cache key → message index.
    pub index: HashMap<i64, usize>,
    /// Keys with changes on their way to the server; what the server says
    /// about them meanwhile is stale.
    pub pending: HashMap<i64, u32>,
    /// Deletes waiting out the undo window.
    pub delayed: Vec<(Instant, usize, Change)>,
    /// Deletes that went out and can't come back.
    pub gone: HashSet<i64>,
    /// Last full-text search: the words and what matched.
    pub fts: Option<(Vec<String>, HashSet<i64>)>,
    /// Accounts with something being done to a folder.
    pub folder_jobs: HashSet<usize>,
    /// The last search put to the servers too.
    pub asked: Option<crate::serversearch::Asked>,
    /// Each account's folders, as the server listed them.
    pub folders: Vec<Vec<Folder>>,
    /// Problems already told about, so a flapping connection doesn't nag.
    pub told: HashSet<(usize, String)>,
    /// When each account was last up to date, and when it went offline.
    pub synced: Vec<Option<DateTime<Local>>>,
    pub offline_since: Vec<Option<DateTime<Local>>>,
    /// Where messages wait to go out, and what's in it.
    pub outbox: Option<Outbox>,
    pub queue: Vec<Queued>,
}

fn user_labels(labels: &[String]) -> Vec<String> {
    labels.iter().filter(|l| !l.starts_with('\\')).cloned().collect()
}

/// Rough decoded size from the encoded size the server reports.
fn decoded_size(p: &mime::Part) -> u64 {
    if p.encoding == "base64" { p.size as u64 * 3 / 4 } else { p.size as u64 }
}

pub fn to_message(row: &MessageRow, account: usize, id: usize, me: &data::Account) -> Message {
    let date = Local.timestamp_opt(row.date, 0).single().unwrap_or_else(Local::now);
    let mut m = Message::blank(id, account, role_from(&row.role), date);
    m.thread = id;
    update(&mut m, row);
    m.message_id = row.message_id.clone();
    m.in_reply_to = row.in_reply_to.clone();
    m.references = row.references.clone();
    m.list = row.list.clone().unwrap_or_default();
    m.from = row.from.clone();
    m.to = row.to.clone();
    m.cc = row.cc.clone();
    m.reply_to = row.reply_to.clone().unwrap_or_default();
    m.subject = row.subject.clone();
    m.mine = me.is_me(&row.from.addr);
    m.body_state = if row.has_body { BodyState::Cached } else { BodyState::Remote };
    m.preview = row.preview.clone();
    let has_plain = row.parts.iter().any(|p| p.kind == 'p');
    m.html = !has_plain && row.parts.iter().any(|p| p.kind == 'h');
    m.attachments = row
        .parts
        .iter()
        .filter(|p| p.kind == 'a')
        .map(|p| Attachment {
            name: p.name.clone(),
            size: data::human_size(decoded_size(p)),
            path: None,
            section: Some(p.section.clone()),
            origin: row.id,
            cid: p.cid.clone(),
            mime: p.mime.clone(),
        })
        .collect();
    m
}

/// Bring a message's state in line with its cache row.
fn update(m: &mut Message, row: &MessageRow) {
    m.key = row.id;
    m.mailbox = row.mailbox.clone();
    m.uid = Some(row.uid);
    m.folder = role_from(&row.role);
    m.labels = user_labels(&row.labels);
    m.unread = !row.has_flag("\\Seen");
    m.flagged = row.has_flag("\\Flagged");
    m.replied = row.has_flag("\\Answered");
    m.deleted = false;
}

/// The message sent from here that a server's copy with another Message-ID
/// is of: to the same people, with the same subject, and the nearest in
/// time. Within a day, as it may have waited to go.
fn sent_as(messages: &[Message], account: usize, row: &MessageRow) -> Option<usize> {
    let people = |to: &[data::Addr], cc: &[data::Addr]| {
        let mut all: Vec<String> = to.iter().chain(cc).map(|a| a.addr.to_lowercase()).collect();
        all.sort();
        all
    };
    let whom = people(&row.to, &row.cc);
    messages
        .iter()
        .filter(|m| m.key == 0 && m.account == account && m.folder == Role::Sent)
        .filter(|m| m.subject.split_whitespace().eq(row.subject.split_whitespace()) && people(&m.to, &m.cc) == whom)
        .map(|m| ((m.date.timestamp() - row.date).abs(), m.id))
        .filter(|(apart, _)| *apart < 86_400)
        .min()
        .map(|(_, id)| id)
}

pub fn folders_of(account: usize, rows: &[FolderRow]) -> Vec<Folder> {
    let rank = |r: Role| match r {
        Role::Inbox => 0,
        Role::Drafts => 1,
        Role::Sent => 2,
        Role::Archive => 3,
        Role::Spam => 4,
        Role::Trash => 5,
        _ => 6,
    };
    let mut out: Vec<Folder> = rows
        .iter()
        .map(|f| Folder {
            account: Some(account),
            name: f.name.clone(),
            role: role_from(&f.role),
            path: f.path.clone(),
        })
        .collect();
    out.sort_by(|a, b| rank(a.role).cmp(&rank(b.role)).then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase())));
    if !out.iter().any(|f| f.role == Role::Inbox) {
        out.insert(0, Folder { account: Some(account), name: "Inbox".into(), role: Role::Inbox, path: "INBOX".into() });
    }
    out
}

fn unified(outbox: bool) -> Vec<Folder> {
    let f = |name: &str, role| Folder { account: None, name: name.into(), role, path: String::new() };
    let mut out = vec![
        f("All Inboxes", Role::AllInboxes),
        f("Unread", Role::Unread),
        f("Flagged", Role::Flagged),
        f("Waiting", Role::Waiting),
    ];
    // Only while something waits to go out.
    if outbox {
        out.push(f("Outbox", Role::Outbox));
    }
    out
}

/// Accounts from the config that can sync, and problems with the rest.
pub fn accounts(configs: &[AccountConfig]) -> (Vec<Account>, Vec<String>) {
    let mut ok = Vec::new();
    let mut problems = Vec::new();
    for c in configs {
        match Account::from_config(c) {
            Ok(a) if ok.iter().any(|o: &Account| o.address.eq_ignore_ascii_case(&a.address)) => {
                problems.push(format!("{} is listed twice", a.address));
            }
            Ok(a) => ok.push(a),
            Err(e) => problems.push(e),
        }
    }
    (ok, problems)
}

impl Live {
    /// Build the mailbox from the cache; workers start separately.
    pub fn open(accounts: Vec<Account>, signatures: &HashMap<String, String>) -> Result<(Store, Live), String> {
        let cache = Cache::open_default()?;
        let (tx, events) = channel();
        let mut store = Store::empty();
        let mut live = Live {
            cache,
            accounts: Vec::new(),
            handles: Vec::new(),
            states: Vec::new(),
            events,
            tx,
            index: HashMap::new(),
            pending: HashMap::new(),
            delayed: Vec::new(),
            gone: HashSet::new(),
            fts: None,
            asked: None,
            folder_jobs: HashSet::new(),
            folders: Vec::new(),
            told: HashSet::new(),
            synced: Vec::new(),
            offline_since: Vec::new(),
            outbox: Outbox::open_default().ok(),
            queue: Vec::new(),
        };
        for a in accounts {
            live.add(&mut store, a, signatures);
        }
        live.load_outbox(&mut store);
        store.folders = live.all_folders();
        store.rethread();
        Ok((store, live))
    }

    /// Add an account and what the cache holds for it.
    pub fn add(&mut self, store: &mut Store, a: Account, signatures: &HashMap<String, String>) -> usize {
        let i = store.accounts.len();
        store.accounts.push(data::Account {
            name: a.name.clone(),
            address: a.address.clone(),
            hue: HUES[i % HUES.len()],
            signature: signatures.get(&a.address).cloned().unwrap_or_default(),
            remote: true,
            from_name: a.from_name.clone(),
            aliases: data::aliases(&a.aliases, signatures),
            muted: a.muted.clone(),
        });
        let rows = self.cache.folders(&a.address).unwrap_or_default();
        self.folders.push(folders_of(i, &rows));
        for row in self.cache.messages(&a.address).unwrap_or_default() {
            let id = store.messages.len();
            self.index.insert(row.id, id);
            store.messages.push(to_message(&row, i, id, &store.accounts[i]));
        }
        // What hadn't reached the server when tuimail last closed still
        // counts, and goes once the account's worker starts.
        for c in self.cache.unsent(&a.address).unwrap_or_default() {
            let Some(&id) = self.index.get(&c.key) else { continue };
            take_on(&mut store.messages[id], &c);
            *self.pending.entry(c.key).or_default() += 1;
            if c.expunge {
                self.gone.insert(c.key);
            }
        }
        let synced =
            self.cache.synced(&a.address).and_then(|t| DateTime::from_timestamp(t, 0)).map(|t| t.with_timezone(&Local));
        self.synced.push(synced);
        self.offline_since.push(None);
        self.accounts.push(a);
        self.handles.push(None);
        self.states.push(State::Connecting);
        i
    }

    /// An empty live mailbox on an in-memory cache, for tests.
    #[cfg(test)]
    pub fn for_test(accounts: Vec<Account>) -> (Store, Live) {
        Live::for_test_with(Cache::memory(), accounts)
    }

    #[cfg(test)]
    pub fn for_test_with(cache: Cache, accounts: Vec<Account>) -> (Store, Live) {
        let (tx, events) = channel();
        let mut store = Store::empty();
        let mut live = Live {
            cache,
            accounts: Vec::new(),
            handles: Vec::new(),
            states: Vec::new(),
            events,
            tx,
            index: HashMap::new(),
            pending: HashMap::new(),
            delayed: Vec::new(),
            gone: HashSet::new(),
            fts: None,
            asked: None,
            folder_jobs: HashSet::new(),
            folders: Vec::new(),
            told: HashSet::new(),
            synced: Vec::new(),
            offline_since: Vec::new(),
            outbox: Some(crate::sending::test_outbox()),
            queue: Vec::new(),
        };
        for a in accounts {
            live.add(&mut store, a, &HashMap::new());
        }
        store.folders = live.all_folders();
        (store, live)
    }

    pub fn all_folders(&self) -> Vec<Folder> {
        let mut out = unified(self.has_outbox());
        for f in &self.folders {
            out.extend(f.iter().cloned());
        }
        out
    }

    /// Start a worker for each account whose password we can read.
    pub fn start(&mut self) -> Vec<String> {
        let mut problems = Vec::new();
        for i in 0..self.accounts.len() {
            if let Err(e) = self.start_one(i) {
                problems.push(e);
            }
        }
        problems
    }

    pub fn start_one(&mut self, i: usize) -> Result<(), String> {
        let a = self.accounts[i].clone();
        if a.provider == Provider::Outlook {
            return match keychain::get(&oauth::keychain_name(&a.address)) {
                Ok(refresh) => {
                    let session =
                        oauth::Session::new(a.client_id(), oauth::TOKEN, refresh, None, keep_token(&a.address));
                    self.start_with(i, sync::Secret::Microsoft(session));
                    Ok(())
                }
                Err(_) => {
                    let msg = "sign in with your Microsoft account · Ctrl+K › Sign in again".to_string();
                    self.states[i] = State::Refused(msg.clone());
                    Err(format!("{}: {msg}", a.address))
                }
            };
        }
        match a.password() {
            Ok(pw) => {
                self.start_with(i, sync::Secret::Password(pw));
                Ok(())
            }
            Err(e) => {
                self.states[i] = State::Refused(e.clone());
                Err(format!("{}: {e} · Ctrl+K › Add account… saves it", a.address))
            }
        }
    }

    /// Start an account's worker with what it signs in with.
    pub fn start_with(&mut self, i: usize, secret: sync::Secret) {
        let a = self.accounts[i].clone();
        self.handles[i] = Some(sync::spawn(i, a, secret, self.tx.clone()));
        self.forget_asked_of(i);
        self.send_unsent(i);
    }

    /// Don't wait for what an account's last worker was asked and won't
    /// answer now.
    fn forget_asked_of(&mut self, i: usize) {
        self.folder_jobs.remove(&i);
        if let Some(a) = self.asked.as_mut() {
            a.give_up_on(i);
        }
    }

    /// Give an account's new worker the changes no worker finished.
    fn send_unsent(&self, i: usize) {
        for c in self.cache.unsent(&self.accounts[i].address).unwrap_or_default() {
            self.send(i, Op::Change(c));
        }
    }

    /// Send changes to the server, keeping them until it has them.
    pub fn change(&mut self, account: usize, mut changes: Vec<Change>) {
        if let Err(e) = self.cache.keep_changes(&self.accounts[account].address, &mut changes) {
            crate::note!("account {account}: couldn't keep {} changes: {e}", changes.len());
        }
        for c in changes {
            self.send(account, Op::Change(c));
        }
    }

    /// Ask every worker to finish what it's doing and log out, waiting up
    /// to `wait` for them. Changes that don't get done in that time are
    /// made when the account next starts.
    pub fn shutdown(&mut self, wait: Duration) {
        // There's no undoing these any more.
        for (_, account, c) in std::mem::take(&mut self.delayed) {
            self.change(account, vec![c]);
        }
        let threads: Vec<_> = self
            .handles
            .iter_mut()
            .filter_map(|h| h.as_mut())
            .filter_map(|h| {
                // Senders finish what they have, then stop.
                h.mail = None;
                h.send(Op::Stop);
                h.thread.take()
            })
            .collect();
        let deadline = Instant::now() + wait;
        while Instant::now() < deadline && threads.iter().any(|t| !t.is_finished()) {
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    pub fn send(&self, account: usize, op: Op) {
        if let Some(Some(h)) = self.handles.get(account) {
            h.send(op);
        }
    }

    pub fn is_remote(&self, account: usize) -> bool {
        account < self.accounts.len()
    }

    /// Full-text matches for these words, from the cache, and from the
    /// servers if they've been asked.
    pub fn search(&mut self, words: &[String]) -> &HashSet<i64> {
        let fresh = self.fts.as_ref().is_none_or(|(w, _)| w != words);
        if fresh {
            let mut hits = self.cache.search(words);
            if let Some(a) = self.asked.as_ref().filter(|a| a.words == words) {
                hits.extend(&a.hits);
            }
            self.fts = Some((words.to_vec(), hits));
        }
        &self.fts.as_ref().expect("just set").1
    }
}

/// Show a change the server doesn't have yet.
fn take_on(m: &mut Message, c: &Change) {
    if let Some(seen) = c.seen {
        m.unread = !seen;
    }
    m.flagged = c.flagged.unwrap_or(m.flagged);
    m.replied = c.answered.unwrap_or(m.replied);
    m.folder = c.role.unwrap_or(m.folder);
    if let Some(mailbox) = &c.mailbox {
        m.mailbox = mailbox.clone();
    }
    m.labels.retain(|l| !c.remove_labels.contains(l) && !c.add_labels.contains(l));
    m.labels.extend(c.add_labels.iter().cloned());
    m.deleted |= c.expunge;
}

/// What changed between a snapshot and the message now, as a server change.
pub fn change_between(before: &Snapshot, m: &Message) -> Change {
    let mut c = Change { key: m.key, ..Default::default() };
    if before.unread != m.unread {
        c.seen = Some(!m.unread);
    }
    if before.flagged != m.flagged {
        c.flagged = Some(m.flagged);
    }
    if before.folder != m.folder || (m.folder == Role::Folder && before.mailbox != m.mailbox) {
        c.role = Some(m.folder);
        if m.folder == Role::Folder {
            c.mailbox = Some(m.mailbox.clone());
        }
    }
    c.add_labels = m.labels.iter().filter(|l| !before.labels.contains(l)).cloned().collect();
    c.remove_labels = before.labels.iter().filter(|l| !m.labels.contains(l)).cloned().collect();
    c.expunge = !before.deleted && m.deleted;
    c
}

pub fn risky(name: &str) -> bool {
    const EXT: [&str; 24] = [
        "app",
        "command",
        "sh",
        "bash",
        "zsh",
        "tool",
        "pkg",
        "mpkg",
        "terminal",
        "jar",
        "scpt",
        "applescript",
        "workflow",
        "py",
        "pl",
        "rb",
        "exe",
        "bat",
        "cmd",
        "desktop",
        "appimage",
        "run",
        "bin",
        "dylib",
    ];
    let ext = name.rsplit_once('.').map(|(_, e)| e.to_ascii_lowercase()).unwrap_or_default();
    EXT.contains(&ext.as_str())
}

/// A file name that's safe to put in a directory: no paths, no dot files.
pub fn safe_name(name: &str) -> String {
    let base = name.rsplit(['/', '\\']).next().unwrap_or(name);
    let cleaned: String = base.chars().map(|c| if c.is_control() || c == ':' { '_' } else { c }).collect();
    let trimmed = cleaned.trim().trim_start_matches('.');
    if trimmed.is_empty() { "attachment".into() } else { trimmed.to_string() }
}

/// Mark a file as downloaded, so macOS asks before running it.
pub fn quarantine(path: &std::path::Path) {
    if cfg!(target_os = "macos") {
        let stamp = format!("0081;{:x};tuimail;", chrono::Utc::now().timestamp());
        let _ = std::process::Command::new("xattr")
            .args(["-w", "com.apple.quarantine", &stamp])
            .arg(path)
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status();
    }
}

pub fn downloads_target(name: &str) -> Option<PathBuf> {
    let home = PathBuf::from(std::env::var_os("HOME")?);
    let dir = home.join("Downloads");
    Some(free_name(&dir, &safe_name(name)))
}

/// Where to write a file by this name without writing over another: "name
/// (1).ext" and so on.
pub fn free_name(dir: &std::path::Path, name: &str) -> PathBuf {
    let base = std::path::Path::new(name);
    let stem = base.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
    let ext = base.extension().map(|e| format!(".{}", e.to_string_lossy())).unwrap_or_default();
    let mut dest = dir.join(name);
    let mut n = 1;
    while dest.exists() {
        dest = dir.join(format!("{stem} ({n}){ext}"));
        n += 1;
    }
    dest
}

/// What to do once a message's body arrives.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Then {
    Run(crate::keys::Action),
    OpenDraft,
}

impl App {
    pub fn is_remote(&self, account: usize) -> bool {
        self.live.is_some() && self.store.accounts.get(account).is_some_and(|a| a.remote)
    }

    /// Send what changed on these messages to their servers.
    pub fn push_changes(&mut self, before: &[(usize, Snapshot)]) {
        let Some(live) = self.live.as_mut() else { return };
        let mut changes: HashMap<usize, Vec<Change>> = HashMap::new();
        for (i, snap) in before {
            let m = &self.store.messages[*i];
            if m.key == 0 || !live.is_remote(m.account) {
                continue;
            }
            // Undoing a delete that hasn't gone out yet: just drop it.
            if snap.deleted && !m.deleted {
                live.delayed.retain(|(_, _, c)| c.key != m.key);
                if let Some(n) = live.pending.get_mut(&m.key) {
                    *n = n.saturating_sub(1);
                }
            }
            let c = change_between(snap, m);
            if c.is_empty() {
                continue;
            }
            *live.pending.entry(m.key).or_default() += 1;
            if c.expunge {
                live.delayed.push((Instant::now() + EXPUNGE_AFTER, m.account, c));
            } else {
                changes.entry(m.account).or_default().push(c);
            }
        }
        for (account, changes) in changes {
            live.change(account, changes);
        }
    }

    /// Mark read after the dwell, on the server too.
    pub fn mark_seen(&mut self, id: usize) {
        let m = &self.store.messages[id];
        if !m.unread {
            return;
        }
        let snap = Snapshot::of(m);
        self.store.messages[id].unread = false;
        self.push_changes(&[(id, snap)]);
    }

    /// Run once per loop: take in worker news, send delayed deletes, load
    /// the body being read.
    pub fn pump(&mut self) -> bool {
        let mut changed = self.take_events();
        if let Some(live) = self.live.as_mut() {
            let now = Instant::now();
            let (due, wait): (Vec<_>, Vec<_>) = live.delayed.drain(..).partition(|(t, _, _)| *t <= now);
            live.delayed = wait;
            let mut changes: HashMap<usize, Vec<Change>> = HashMap::new();
            for (_, account, c) in due {
                live.gone.insert(c.key);
                changes.entry(account).or_default().push(c);
            }
            for (account, changes) in changes {
                live.change(account, changes);
            }
        }
        changed |= self.run_outbox();
        changed |= self.ensure_body();
        changed
    }

    fn take_events(&mut self) -> bool {
        let Some(live) = self.live.as_mut() else { return false };
        let mut events = Vec::new();
        while let Ok(e) = live.events.try_recv() {
            events.push(e);
            if events.len() >= 4000 {
                break;
            }
        }
        if events.is_empty() {
            return false;
        }
        let mut rebuild = false;
        let mut rethread = false;
        let mut folders_changed = false;
        for e in events {
            match e {
                Event::State { account, state } => self.on_state(account, state),
                Event::Folders { account, folders } => {
                    if let Some(live) = self.live.as_mut() {
                        live.folders[account] = folders_of(account, &folders);
                        folders_changed = true;
                    }
                }
                Event::Rows { account, rows } => {
                    rethread |= self.on_rows(account, rows);
                    rebuild = true;
                }
                Event::Removed { keys } => {
                    let Some(live) = self.live.as_mut() else { continue };
                    for k in keys {
                        if let Some(id) = live.index.remove(&k) {
                            self.store.messages[id].deleted = true;
                        }
                        live.pending.remove(&k);
                    }
                    rebuild = true;
                }
                Event::Cached { previews } => {
                    let Some(live) = self.live.as_ref() else { continue };
                    for (k, p) in previews {
                        if let Some(&id) = live.index.get(&k) {
                            let m = &mut self.store.messages[id];
                            // Ready ones read it again: their text may have
                            // changed (joined up, if it flows).
                            if matches!(m.body_state, BodyState::Remote | BodyState::Ready) {
                                m.body_state = BodyState::Cached;
                            }
                            m.preview = p;
                        }
                    }
                }
                Event::Body { key, body, html } => self.on_body(key, body, html),
                Event::Autocrypt { from, value, date } => self.on_autocrypt(&from, &value, date),
                Event::List { key, list } => {
                    if let Some(&id) = self.live.as_ref().and_then(|l| l.index.get(&key)) {
                        self.store.messages[id].list = list;
                    }
                }
                Event::ReplyTo { found } => {
                    let Some(live) = self.live.as_ref() else { continue };
                    for (key, to) in found {
                        if let Some(&id) = live.index.get(&key) {
                            self.store.messages[id].reply_to = to;
                        }
                    }
                }
                Event::BodyFailed { key, error } => {
                    let Some(&id) = self.live.as_ref().and_then(|l| l.index.get(&key)) else { continue };
                    self.store.messages[id].body_state = BodyState::Remote;
                    if self.sel == Some(id) {
                        self.warn(format!("Couldn't fetch this message: {error}"));
                    }
                }
                Event::Headers { key, result } => self.on_headers(key, result),
                Event::Renamed { account, from, to } => {
                    self.on_renamed(account, &from, &to);
                    rebuild = true;
                }
                Event::Deleted { account, path } => self.on_deleted(account, &path),
                Event::Counted { account, path, result } => self.on_counted(account, &path, result),
                Event::FolderDone { account, result } => self.on_folder_done(account, result),
                Event::Found { account, id, keys, done, error } => self.on_found(account, id, keys, done, error),
                Event::Attachment { key, section, result, purpose } => match purpose {
                    Purpose::Keep => self.on_kept(key, &section, result),
                    Purpose::Show => self.on_picture(key, &section, result),
                    Purpose::Pgp => self.on_pgp_raw(key, result),
                    Purpose::Invite => self.on_invite(key, result),
                    p => self.on_attachment(key, &section, result, p == Purpose::Open),
                },
                Event::Sent { account, id, result } => self.on_sent(account, &id, result),
                Event::Filed { id, error } => self.on_filed(&id, error),
                Event::Applied { key, row, error, account } => {
                    let Some(live) = self.live.as_mut() else { continue };
                    let left = match live.pending.get_mut(&key) {
                        Some(n) => {
                            *n = n.saturating_sub(1);
                            *n
                        }
                        None => 0,
                    };
                    if left == 0 {
                        live.pending.remove(&key);
                    }
                    if let Some(e) = &error {
                        let name = self.store.accounts[account].name.clone();
                        self.warn(format!("{name}: {e}"));
                    }
                    if left == 0
                        && let Some(row) = row
                        && let Some(&id) = self.live.as_ref().and_then(|l| l.index.get(&row.id))
                    {
                        update(&mut self.store.messages[id], &row);
                        rebuild = true;
                    }
                }
                // Only mail in the Inbox comes this way.
                Event::NewMail { account, .. } if self.store.inbox_muted(account) => {}
                Event::NewMail { account, count, latest } => {
                    let name = &self.store.accounts[account].name;
                    let more = if count > 1 { format!(" and {} more", count - 1) } else { String::new() };
                    self.toast(format!("New in {name}: {latest}{more}"));
                }
                Event::Problem { account, text } => {
                    let name = self.store.accounts[account].name.clone();
                    self.warn(format!("{name}: {text}"));
                }
            }
        }
        if folders_changed {
            self.refresh_folders();
            rebuild = true;
        }
        if rethread {
            self.store.rethread();
        }
        if rebuild {
            self.store.now = Local::now();
            if let Some(l) = self.live.as_mut() {
                l.fts = None;
            }
            self.rebuild();
        }
        true
    }

    fn on_state(&mut self, account: usize, state: State) {
        let Some(live) = self.live.as_mut() else { return };
        let name = self.store.accounts[account].name.clone();
        // Offline shows in the status line; a refused password needs telling.
        let note = match &state {
            State::Refused(m) => Some(m.clone()),
            _ => None,
        };
        if matches!(state, State::Idle) {
            live.told.retain(|(a, _)| *a != account);
            let now = Local::now();
            // Kept for next time too, now and then.
            if live.synced[account].is_none_or(|t| (now - t).num_seconds() >= 60) {
                live.cache.set_synced(&live.accounts[account].address, now.timestamp());
            }
            live.synced[account] = Some(now);
            live.offline_since[account] = None;
        }
        match &state {
            State::Offline(m) | State::Refused(m) => {
                if live.offline_since[account].is_none() {
                    live.offline_since[account] = Some(Local::now());
                }
                if live.states[account] != state {
                    crate::note!(
                        "account {account}: {} ({})",
                        if matches!(state, State::Offline(_)) { "offline" } else { "refused" },
                        crate::log::scrub(m)
                    );
                }
            }
            State::Idle if live.states[account] != State::Idle => crate::note!("account {account}: up to date"),
            State::Connecting if live.states[account] != State::Connecting => {
                crate::note!(
                    "account {account}: connecting to {}:{}",
                    live.accounts[account].host,
                    live.accounts[account].port
                )
            }
            _ => {}
        }
        live.states[account] = state;
        if let Some(m) = note
            && live.told.insert((account, m.clone()))
        {
            self.warn(format!("{name}: {m}"));
        }
    }

    /// Returns whether threads need working out again.
    fn on_rows(&mut self, account: usize, rows: Vec<MessageRow>) -> bool {
        let Some(live) = self.live.as_mut() else { return false };
        let mut added = false;
        // An account's first sync brings everything: none of it is news.
        let news = live.synced[account].is_some();
        let mut arrived = Vec::new();
        for row in rows {
            if let Some(&id) = live.index.get(&row.id) {
                if !live.pending.contains_key(&row.id) {
                    update(&mut self.store.messages[id], &row);
                }
                continue;
            }
            // The server's copy of a draft written here, or of what was sent.
            let role = role_from(&row.role);
            let local = (matches!(role, Role::Drafts | Role::Sent) && !row.message_id.is_empty())
                .then(|| {
                    self.store.messages.iter().position(|m| {
                        m.key == 0 && m.account == account && m.folder == role && m.message_id == row.message_id
                    })
                })
                .flatten()
                .or_else(|| {
                    let renamed = role == Role::Sent && live.accounts[account].provider.renames_sent();
                    renamed.then(|| sent_as(&self.store.messages, account, &row)).flatten()
                });
            if let Some(id) = local {
                let m = &mut self.store.messages[id];
                let deleted = m.deleted;
                update(m, &row);
                m.deleted = deleted;
                if m.message_id != row.message_id {
                    // Answers will name the server's.
                    m.message_id = row.message_id.clone();
                    added = true;
                }
                live.index.insert(row.id, id);
                continue;
            }
            let id = self.store.messages.len();
            live.index.insert(row.id, id);
            self.store.messages.push(to_message(&row, account, id, &self.store.accounts[account]));
            added = true;
            arrived.push(id);
        }
        if news && !arrived.is_empty() {
            self.tell_new(&arrived);
        }
        added
    }

    fn on_body(&mut self, key: i64, body: String, html: Option<String>) {
        let Some(&id) = self.live.as_ref().and_then(|l| l.index.get(&key)) else { return };
        let m = &mut self.store.messages[id];
        m.body = body;
        m.html_body = html;
        m.body_state = BodyState::Ready;
        if self.sel == Some(id) {
            self.reader_scroll = 0;
        }
        if let Some((want, then)) = self.after_body
            && want == id
        {
            self.after_body = None;
            match then {
                Then::Run(a) => self.run(a),
                Then::OpenDraft => self.open_draft(id),
            }
        }
    }

    fn on_attachment(&mut self, key: i64, section: &str, result: Result<PathBuf, String>, open: bool) {
        let id = self.live.as_ref().and_then(|l| l.index.get(&key)).copied();
        match result {
            Err(e) => self.warn(format!("Couldn't fetch the attachment: {e}")),
            Ok(path) => {
                quarantine(&path);
                if let Some(id) = id
                    && open
                    && let Some(a) =
                        self.store.messages[id].attachments.iter_mut().find(|a| a.section.as_deref() == Some(section))
                {
                    a.path = Some(path.clone());
                }
                let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
                let key_file = id.and_then(|id| {
                    self.store.messages[id].attachments.iter().find(|a| a.section.as_deref() == Some(section)).cloned()
                });
                if open && key_file.is_some_and(|a| crate::crypt::is_key(&a)) {
                    self.import_key_file(&path);
                } else if open && risky(&name) {
                    self.warn(format!("{name} could run code, so it wasn't opened · saved in {}", path.display()));
                } else if open {
                    self.launch(&path.to_string_lossy());
                } else {
                    self.toast(format!("Saved to {}", path.display()));
                }
            }
        }
    }

    /// Load the body of the message being read, from the cache or the server.
    fn ensure_body(&mut self) -> bool {
        let Some(id) = self.sel else { return false };
        self.load_body(id)
    }

    /// True if anything changed. Leaves the message Ready, or Loading while
    /// the server is asked.
    pub fn load_body(&mut self, id: usize) -> bool {
        let Some(live) = self.live.as_mut() else { return false };
        let m = &mut self.store.messages[id];
        match m.body_state {
            BodyState::Ready | BodyState::Loading => false,
            BodyState::Cached => {
                if let Ok(Some((body, html))) = live.cache.body(m.key) {
                    m.body = body;
                    m.html_body = html;
                    m.body_state = BodyState::Ready;
                } else {
                    m.body_state = BodyState::Remote;
                }
                true
            }
            BodyState::Remote => {
                m.body_state = BodyState::Loading;
                live.send(m.account, Op::Body(m.key));
                true
            }
        }
    }

    /// Make sure a message's text is here before acting on it; if not, ask
    /// for it and act when it arrives.
    pub fn need_body(&mut self, id: usize, then: Then) -> bool {
        self.load_body(id);
        if self.store.messages[id].body_state == BodyState::Ready {
            return true;
        }
        self.after_body = Some((id, then));
        self.toast("Fetching the message…");
        false
    }

    /// Open or save an attachment that's still on the server.
    pub fn fetch_attachment(&mut self, id: usize, i: usize, open: bool) -> bool {
        let Some(live) = self.live.as_ref() else { return false };
        let m = &self.store.messages[id];
        let Some(a) = m.attachments.get(i) else { return false };
        let Some(section) = a.section.clone() else { return false };
        let dest = if open {
            let Some(dir) = crate::cache::dir() else { return false };
            dir.join("attachments").join(m.key.to_string()).join(format!("{section}-{}", safe_name(&a.name)))
        } else {
            match downloads_target(&a.name) {
                Some(d) => d,
                None => return false,
            }
        };
        if open && dest.exists() {
            let shown = dest.to_string_lossy().into_owned();
            if risky(&a.name) {
                self.warn(format!("{} could run code, so it wasn't opened · saved in {shown}", a.name));
            } else {
                self.launch(&shown);
            }
            return true;
        }
        let name = a.name.clone();
        let purpose = if open { Purpose::Open } else { Purpose::Save };
        live.send(m.account, Op::Attachment { key: m.key, section, dest, purpose });
        self.toast(format!("Fetching {name}…"));
        true
    }

    /// Store a draft on its account's server, replacing the copy there.
    pub fn upload_draft(&mut self, id: usize, replace: Option<i64>) {
        let m = &self.store.messages[id];
        if !self.is_remote(m.account) {
            return;
        }
        let attachments = m
            .attachments
            .iter()
            .filter_map(|a| Some((a.name.clone(), std::fs::read(a.path.as_ref()?).ok()?)))
            .collect();
        let o = mime::Outgoing {
            from: &m.from,
            to: &m.to,
            cc: &m.cc,
            bcc: &m.bcc,
            subject: &m.subject,
            body: &m.body,
            // With its HTML part if it will have one, so it reopens the same.
            html: m.html_body.as_deref(),
            message_id: &m.message_id,
            in_reply_to: &m.in_reply_to,
            references: &m.references,
            date: m.date,
            attachments,
        };
        // A draft of encrypted mail is encrypted to you alone.
        let raw = if self.crypt.private.contains(&id) {
            match self.seal_message(&o, true, false, true) {
                Ok(raw) => raw,
                Err(e) => {
                    self.warn(format!("The draft stays here only: {e}"));
                    return;
                }
            }
        } else {
            mime::build(&o)
        };
        let account = m.account;
        if let Some(live) = self.live.as_ref() {
            live.send(account, Op::Draft { raw, replace });
        }
    }

    /// An account's sync thread that broke: say so, and let checking for mail start it.
    pub fn after_crashes(&mut self) {
        let reports = crate::crash::take();
        if let Some(p) = reports.last() {
            let again = match self.keymap.hint(Action::Sync) {
                k if k.is_empty() => String::new(),
                k => format!(" · {k} starts it again"),
            };
            self.warn(format!(
                "Syncing stopped because of a bug · a report (no mail in it) is in {}{again}",
                crate::config::shown(p)
            ));
        }
        let Some(live) = self.live.as_mut() else { return };
        for i in 0..live.handles.len() {
            let ended = live.handles[i].as_ref().is_some_and(|h| h.thread.as_ref().is_some_and(|t| t.is_finished()));
            if ended && !matches!(live.states[i], State::Offline(_)) {
                live.handles[i] = None;
                live.states[i] = State::Offline("stopped after a bug".into());
            } else if ended {
                live.handles[i] = None;
            }
        }
    }

    /// The computer slept: every account checks its connection.
    pub fn woke(&mut self) {
        let Some(live) = self.live.as_mut() else { return };
        for i in 0..live.accounts.len() {
            if live.handles[i].is_some() {
                live.send(i, Op::Wake);
            }
        }
        crate::log::note(format_args!("woke from sleep: checking {} connections", live.accounts.len()));
        self.retry_outbox();
    }

    pub fn check_mail(&mut self) {
        let Some(live) = self.live.as_mut() else {
            self.toast("This is the demo mailbox · “Add account…” connects a real one");
            return;
        };
        for i in 0..live.accounts.len() {
            if live.handles[i].is_none() {
                let _ = live.start_one(i);
            } else {
                live.send(i, Op::Refresh);
            }
        }
        match self.retry_outbox() {
            0 => self.toast("Checking for new mail…"),
            1 => self.toast("Checking for new mail, and sending 1 message…"),
            n => self.toast(format!("Checking for new mail, and sending {n} messages…")),
        }
    }

    /// Put the folder list back together after an account's changed,
    /// keeping the same folder open.
    pub(crate) fn refresh_folders(&mut self) {
        let Some(live) = self.live.as_ref() else { return };
        let cur = self.store.folders.get(self.folder).map(|f| (f.account, f.role, f.path.clone()));
        self.store.folders = live.all_folders();
        if let Some((account, role, path)) = cur {
            self.folder = self
                .store
                .folders
                .iter()
                .position(|f| f.account == account && f.role == role && f.path == path)
                .or_else(|| {
                    // Gone: the one with its part now, or the inbox if it
                    // was a label or a folder like any other.
                    let role = if matches!(role, Role::Label | Role::Folder) { Role::Inbox } else { role };
                    self.store.folders.iter().position(|f| f.account == account && f.role == role)
                })
                .unwrap_or(0);
        }
    }

    /// One line about sync for the status bar, and whether it's a warning.
    pub fn sync_summary(&self, wide: bool) -> (String, bool, bool) {
        let Some(live) = self.live.as_ref() else {
            let n = self.store.accounts.len();
            return (if wide { format!("Demo mailbox · {n} accounts") } else { "Demo".into() }, false, false);
        };
        if let Some(s) = self.outbox_summary() {
            return s;
        }
        let name = |i: usize| self.store.accounts[i].name.clone();
        for (i, s) in live.states.iter().enumerate() {
            match s {
                State::Refused(_) if live.accounts[i].provider == Provider::Outlook => {
                    return (format!("{} waits for Microsoft sign-in", name(i)), true, false);
                }
                State::Refused(_) => return (format!("{} needs its password", name(i)), true, false),
                State::Offline(why) => {
                    let mut text = format!("{} offline", name(i));
                    if wide {
                        text.push_str(&format!(": {why}"));
                    }
                    match live.synced[i] {
                        Some(t) => text.push_str(&format!(" · last up to date {}", when_short(t, self.store.now))),
                        None => text.push_str(" · retrying"),
                    }
                    // The key doesn't work from the compose window.
                    let k = self.keymap.hint(Action::Sync);
                    if wide && !k.is_empty() && self.compose.is_none() {
                        text.push_str(&format!(" · {k} tries now"));
                    }
                    return (text, true, false);
                }
                _ => {}
            }
        }
        for (i, s) in live.states.iter().enumerate() {
            if let State::Syncing { folder, done, total } = s {
                let what = if *total > 0 {
                    format!("{} · {folder} {} of {}", name(i), group(*done), group(*total))
                } else {
                    format!("{} · {folder}", name(i))
                };
                return (what, false, true);
            }
        }
        if let Some(i) = live.states.iter().position(|s| *s == State::Connecting) {
            return (format!("Connecting to {}", name(i)), false, true);
        }
        let n = live.accounts.len();
        let text = match (n, wide) {
            (0, _) => "No accounts".into(),
            (1, true) => format!("{} up to date", name(0)),
            (_, true) => format!("{n} accounts up to date"),
            (_, false) => "Up to date".into(),
        };
        (text, false, false)
    }
}

/// A time, as short as it can be said: 10:40, Tue 10:40, 12 Dec.
pub fn when_short(t: DateTime<Local>, now: DateTime<Local>) -> String {
    let days = (now.date_naive() - t.date_naive()).num_days();
    match days {
        0 => t.format("%H:%M").to_string(),
        1..=6 => t.format("%a %H:%M").to_string(),
        _ if t.year() == now.year() => t.format("%-d %b").to_string(),
        _ => t.format("%-d %b %Y").to_string(),
    }
}

/// 12345 → "12,345".
fn group(n: usize) -> String {
    let s = n.to_string();
    let mut out = String::new();
    for (i, c) in s.chars().enumerate() {
        if i > 0 && (s.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(c);
    }
    out
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    #[test]
    fn rows_become_messages_and_changes() {
        let row = MessageRow {
            id: 7,
            account: "me@example.org".into(),
            mailbox: "[Gmail]/All Mail".into(),
            uid: 42,
            role: "inbox".into(),
            from: data::Addr::new("Ann", "ann@example.org"),
            subject: "Hello".into(),
            date: 1_800_000_000,
            flags: vec!["\\Flagged".into()],
            labels: vec!["\\Inbox".into(), "Travel".into()],
            parts: vec![mime::Part {
                kind: 'a',
                section: "2".into(),
                mime: "application/pdf".into(),
                charset: None,
                encoding: "base64".into(),
                size: 4000,
                name: "plan.pdf".into(),
                cid: String::new(),
                flow: crate::flowed::Flow::Fixed,
            }],
            ..Default::default()
        };
        let m = to_message(&row, 0, 3, &data::Store::demo().accounts[0]);
        assert!(m.unread && m.flagged && !m.mine);
        assert_eq!(m.labels, vec!["Travel"]);
        assert_eq!(m.attachments[0].size, "3 KB");
        assert_eq!(m.body_state, BodyState::Remote);
        let before = Snapshot::of(&m);
        let mut after = m.clone();
        after.folder = Role::Archive;
        after.unread = false;
        after.labels.push("Receipts".into());
        let c = change_between(&before, &after);
        assert_eq!(c.role, Some(Role::Archive));
        assert_eq!(c.seen, Some(true));
        assert_eq!(c.add_labels, vec!["Receipts"]);
        assert!(!c.expunge);
        assert_eq!(group(1234567), "1,234,567");
        assert_eq!(safe_name("../../.ssh/id_rsa"), "id_rsa");
        assert_eq!(safe_name(".hidden"), "hidden");
    }

    pub(crate) fn live_app() -> (App, Sender<Event>) {
        use crate::app::{Options, Settings};
        let cfg = AccountConfig {
            address: "me@example.org".into(),
            imap: Some("imap.example.org".into()),
            ..Default::default()
        };
        let (store, live) = Live::for_test(vec![Account::from_config(&cfg).unwrap()]);
        let tx = live.tx.clone();
        let opts = Options {
            theme: 0,
            icons: crate::glyphs::IconSet::Unicode,
            depth: Some(crate::color::Depth::True),
            threaded: false,
        };
        let settings = Settings::default();
        (App::with_store(store, Some(live), opts, crate::keys::Keymap::defaults(), settings), tx)
    }

    fn row(id: i64, uid: u32, role: &str, mailbox: &str, subject: &str) -> MessageRow {
        MessageRow {
            id,
            account: "me@example.org".into(),
            mailbox: mailbox.into(),
            uid,
            role: role.into(),
            message_id: format!("<m{id}@example.org>"),
            from: data::Addr::new("Ann", "ann@example.org"),
            subject: subject.into(),
            date: Local::now().timestamp() - id * 60,
            flags: vec!["\\Seen".into()],
            ..Default::default()
        }
    }

    #[test]
    fn server_news_waits_for_our_changes() {
        let (mut app, tx) = live_app();
        let folders = vec![
            FolderRow { path: "INBOX".into(), name: "Inbox".into(), role: "inbox".into(), ..Default::default() },
            FolderRow { path: "Archive".into(), name: "Archive".into(), role: "archive".into(), ..Default::default() },
            FolderRow { path: "Trash".into(), name: "Trash".into(), role: "trash".into(), ..Default::default() },
        ];
        tx.send(Event::Folders { account: 0, folders }).unwrap();
        tx.send(Event::Rows {
            account: 0,
            rows: vec![row(1, 10, "inbox", "INBOX", "One"), row(2, 11, "inbox", "INBOX", "Two")],
        })
        .unwrap();
        app.pump();
        assert_eq!(app.store.messages.len(), 2);
        assert_eq!(app.store.folders.iter().filter(|f| f.account == Some(0)).count(), 3);
        assert_eq!(app.rows.iter().filter(|r| matches!(r, crate::app::Row::Msg(_))).count(), 2);

        // Archive the first; until the server confirms, its old state is stale.
        let first = app.sel.unwrap();
        let key = app.store.messages[first].key;
        app.run(crate::keys::Action::Archive);
        assert_eq!(app.store.messages[first].folder, Role::Archive);
        assert_eq!(app.live.as_ref().unwrap().pending.get(&key), Some(&1));
        tx.send(Event::Rows { account: 0, rows: vec![row(key, 10, "inbox", "INBOX", "One")] }).unwrap();
        app.pump();
        assert_eq!(app.store.messages[first].folder, Role::Archive, "stale news ignored");
        let moved = row(key, 3, "archive", "Archive", "One");
        tx.send(Event::Applied { account: 0, key, row: Some(Box::new(moved)), error: None }).unwrap();
        app.pump();
        let m = &app.store.messages[first];
        assert_eq!((m.folder, m.mailbox.as_str(), m.uid), (Role::Archive, "Archive", Some(3)));
        assert!(app.live.as_ref().unwrap().pending.is_empty());

        // Delete forever waits; undo in time takes it back.
        let second = app.store.messages.iter().position(|m| m.key == 2).unwrap();
        app.store.messages[second].folder = Role::Trash;
        app.folder = app.store.folder_of(0, Role::Trash).unwrap();
        app.rebuild();
        app.run(crate::keys::Action::Delete);
        assert!(app.store.messages[second].deleted);
        assert_eq!(app.live.as_ref().unwrap().delayed.len(), 1);
        app.run(crate::keys::Action::Undo);
        assert!(!app.store.messages[second].deleted);
        assert!(app.live.as_ref().unwrap().delayed.is_empty());

        // Gone on the server: gone here.
        tx.send(Event::Removed { keys: vec![2] }).unwrap();
        app.pump();
        assert!(app.store.messages[second].deleted);
    }

    #[test]
    fn a_search_with_nothing_says_what_to_try() {
        use crate::ui::tests::render_text;
        let (mut app, tx) = live_app();
        let mut old = row(1, 10, "inbox", "INBOX", "Kiln");
        old.date = Local.with_ymd_and_hms(2014, 10, 5, 12, 0, 0).unwrap().timestamp();
        tx.send(Event::Rows { account: 0, rows: vec![old, row(2, 11, "inbox", "INBOX", "Other")] }).unwrap();
        app.pump();
        let mut screen = |q: &str, w: u16| {
            app.search = Some(q.into());
            app.rebuild();
            render_text(&mut app, w, 40)
        };
        let long = "Older mail may have it · Ctrl+K › “Search the server too”";
        assert!(screen("October 2014", 160).contains(long));
        let narrow = screen("October 2014", 50);
        assert!(narrow.contains("Ctrl+K › Search the server too") && !narrow.contains("Older mail"), "{narrow}");
        // A date alone is known here: there's nothing to ask the server.
        let none = screen("on:2013", 160);
        assert!(none.contains("No mail matches “on:2013”") && !none.contains("Search the server too"), "{none}");
        let odd = screen("on:october", 160);
        assert!(odd.contains("Dates go like 2014, 2014-10 or 2014-10-05") && !odd.contains("Older mail"), "{odd}");
        let one = screen("on:2014-10", 160);
        assert!(one.contains("Kiln") && !one.contains("No mail matches"), "{one}");
    }

    #[test]
    fn all_headers_are_fetched_and_shown() {
        use crate::app::Overlay;
        use crate::keys::Action;
        use crate::ui::tests::render_text;
        let (mut app, tx) = live_app();
        let (ops, mut got) = tokio::sync::mpsc::unbounded_channel();
        app.live.as_mut().unwrap().handles[0] = Some(sync::Handle { ops, mail: None, thread: None });
        let rows = vec![row(1, 10, "inbox", "INBOX", "Kiln"), row(2, 11, "inbox", "INBOX", "Other")];
        tx.send(Event::Rows { account: 0, rows }).unwrap();
        app.pump();
        app.select_id(app.live.as_ref().unwrap().index[&1]);
        app.run(Action::AllHeaders);
        let asked = std::iter::from_fn(|| got.try_recv().ok()).filter(|o| matches!(o, Op::Headers(1))).count();
        assert_eq!(asked, 1);
        assert!(render_text(&mut app, 100, 30).contains("Fetching the headers…"));
        // Offline: it says so, and they still come once it's back.
        tx.send(Event::State { account: 0, state: State::Offline("no route".into()) }).unwrap();
        app.pump();
        assert!(render_text(&mut app, 100, 30).contains("is offline. The headers are on the server"));
        // Another message's, late, aren't shown for this one.
        tx.send(Event::Headers { key: 2, result: Ok("Subject: Other\r\n\r\n".into()) }).unwrap();
        tx.send(Event::Headers { key: 1, result: Ok("X-Kiln: 1280 degrees\r\n\r\n".into()) }).unwrap();
        app.pump();
        let shown = render_text(&mut app, 100, 30);
        assert!(shown.contains("Headers · Kiln") && shown.contains("X-Kiln: 1280 degrees"), "{shown}");
        assert!(!shown.contains("Fetching") && !shown.contains("Subject: Other"), "{shown}");
        tx.send(Event::Headers { key: 1, result: Err("not this one".into()) }).unwrap();
        app.pump();
        assert!(render_text(&mut app, 100, 30).contains("Couldn't fetch the headers: not this one"));
        // Closed before they come: nothing opens by itself.
        app.overlay = None;
        tx.send(Event::Headers { key: 1, result: Ok("A: b\r\n\r\n".into()) }).unwrap();
        app.pump();
        assert!(!matches!(app.overlay, Some(Overlay::Headers(_))));
        // Mail waiting in the Outbox has its own here, as it will go.
        let id = app.live.as_ref().unwrap().index[&1];
        app.store.messages[id].body_state = BodyState::Ready;
        app.run(Action::Reply);
        app.compose.as_mut().unwrap().body = crate::editor::TextArea::new("Thursday it is.");
        app.run(Action::Send);
        app.sel = Some(app.live.as_ref().unwrap().queue[0].msg);
        while got.try_recv().is_ok() {}
        app.run(Action::AllHeaders);
        assert!(got.try_recv().is_err(), "nothing to ask the server");
        let shown = render_text(&mut app, 100, 30);
        assert!(shown.contains("In-Reply-To: <m1@example.org>") && shown.contains("User-Agent: tuimail"), "{shown}");
    }

    #[test]
    fn deleting_waits_for_the_servers_count() {
        use crate::app::Overlay;
        use crate::folders::{Counted, Job};
        use crate::keys::Action;
        use crate::ui::tests::render_text;
        use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
        let (mut app, tx) = live_app();
        let (ops, mut got) = tokio::sync::mpsc::unbounded_channel();
        app.live.as_mut().unwrap().handles[0] = Some(sync::Handle { ops, mail: None, thread: None });
        let folder = |path: &str, role: &str| FolderRow {
            path: path.into(),
            name: path.into(),
            role: role.into(),
            ..Default::default()
        };
        let folders = vec![folder("INBOX", "inbox"), folder("Trash", "trash"), folder("Kiln", "folder")];
        tx.send(Event::Folders { account: 0, folders }).unwrap();
        tx.send(Event::Rows { account: 0, rows: vec![row(1, 10, "folder", "Kiln", "One")] }).unwrap();
        app.pump();
        let mut jobs = move || {
            std::iter::from_fn(|| got.try_recv().ok())
                .filter_map(|o| if let Op::Folder(j) = o { Some(j) } else { None })
                .collect::<Vec<_>>()
        };
        let press = |app: &mut App, code| app.on_key(KeyEvent::new(code, KeyModifiers::NONE));
        let at = |app: &App, path: &str| app.store.folders.iter().position(|f| f.path == path).unwrap();
        app.select_folder(at(&app, "INBOX"));
        assert!(
            !app.offered(Action::DeleteFolder) && !app.offered(Action::RenameFolder) && app.offered(Action::EmptyTrash)
        );
        assert!(!app.offered(Action::EmptySpam), "it has none");

        app.run(Action::EmptyTrash);
        assert_eq!(jobs(), [Job::Count { path: "Trash".into() }]);
        press(&mut app, KeyCode::Enter);
        assert!(jobs().is_empty() && matches!(app.overlay, Some(Overlay::Confirm(_))), "nothing to say yes to yet");
        let counted = Counted { uids: vec![4, 5], uidvalidity: 7 };
        let count = |path: &str, c: &Counted| Event::Counted { account: 0, path: path.into(), result: Ok(c.clone()) };
        tx.send(count("Trash", &counted)).unwrap();
        app.pump();
        let shown = render_text(&mut app, 100, 30);
        assert!(
            shown.contains("2 messages, by the server's count") && shown.contains("Enter delete 2 messages"),
            "{shown}"
        );
        press(&mut app, KeyCode::Enter);
        assert_eq!(jobs(), [Job::Empty { path: "Trash".into(), counted: counted.clone() }]);
        // One thing at a time; then what became of it.
        app.run(Action::EmptyTrash);
        assert!(jobs().is_empty() && app.overlay.is_none());
        tx.send(Event::FolderDone { account: 0, result: Ok("Trash is empty · 2 messages deleted".into()) }).unwrap();
        app.pump();
        assert!(render_text(&mut app, 100, 30).contains("Trash is empty"));

        // Closed before the count came: nothing opens by itself.
        app.select_folder(at(&app, "Kiln"));
        app.run(Action::DeleteFolder);
        press(&mut app, KeyCode::Esc);
        tx.send(count("Kiln", &counted)).unwrap();
        app.pump();
        assert!(app.overlay.is_none() && jobs() == [Job::Count { path: "Kiln".into() }]);

        // Another name, without leaving it.
        app.run(Action::RenameFolder);
        press(&mut app, KeyCode::Char('/'));
        press(&mut app, KeyCode::Enter);
        assert!(jobs().is_empty() && render_text(&mut app, 100, 30).contains("a name on each side of /"));
        press(&mut app, KeyCode::Backspace);
        press(&mut app, KeyCode::Char('s'));
        press(&mut app, KeyCode::Enter);
        assert_eq!(jobs(), [Job::Rename { path: "Kiln".into(), name: "Kilns".into() }]);
        tx.send(Event::Renamed { account: 0, from: "Kiln".into(), to: "Kilns".into() }).unwrap();
        let folders = vec![folder("INBOX", "inbox"), folder("Trash", "trash"), folder("Kilns", "folder")];
        tx.send(Event::Folders { account: 0, folders }).unwrap();
        tx.send(Event::FolderDone { account: 0, result: Ok("Kiln is now Kilns".into()) }).unwrap();
        app.pump();
        assert_eq!((app.store.folders[app.folder].path.as_str(), app.msg_ids().len()), ("Kilns", 1));
        // A name that's taken, whatever its capitals.
        app.run(Action::NewFolder);
        "kilns".chars().for_each(|c| press(&mut app, KeyCode::Char(c)));
        press(&mut app, KeyCode::Enter);
        assert!(jobs().is_empty() && render_text(&mut app, 100, 30).contains("There's a kilns already"));
        press(&mut app, KeyCode::Esc);
        // A new connection doesn't answer for the last one.
        app.run(Action::EmptyTrash);
        app.overlay = None;
        app.live.as_mut().unwrap().forget_asked_of(0);
        app.run(Action::EmptyTrash);
        assert_eq!(jobs().len(), 2);
        app.overlay = None;
        app.live.as_mut().unwrap().forget_asked_of(0);
        // Offline, nothing is begun.
        tx.send(Event::State { account: 0, state: State::Offline("no route".into()) }).unwrap();
        app.pump();
        app.run(Action::DeleteFolder);
        assert!(jobs().is_empty() && app.overlay.is_none());
    }

    #[test]
    fn the_server_finds_what_isnt_here() {
        use crate::app::Cmd;
        use crate::keys::Action;
        use crate::ui::tests::render_text;
        let (mut app, tx) = live_app();
        let (ops, mut got) = tokio::sync::mpsc::unbounded_channel();
        app.live.as_mut().unwrap().handles[0] = Some(sync::Handle { ops, mail: None, thread: None });
        let rows = vec![
            row(1, 10, "inbox", "INBOX", "About the kiln"),
            row(2, 11, "inbox", "INBOX", "Old one"),
            row(3, 12, "trash", "Trash", "Thrown away"),
            row(4, 13, "inbox", "INBOX", "Something else"),
        ];
        tx.send(Event::Rows { account: 0, rows }).unwrap();
        app.pump();
        assert!(!app.offered(Action::SearchServer), "not without a search");
        app.execute(Cmd::Search("from:ann".into()));
        assert!(!app.offered(Action::SearchServer), "who it's from is known here");
        app.execute(Cmd::Search("kiln".into()));
        assert_eq!(app.msg_ids().len(), 1);
        while got.try_recv().is_ok() {}
        assert!(app.offered(Action::SearchServer));
        app.run(Action::SearchServer);
        let Ok(Op::Search { id, words, bins: false, left: None }) = got.try_recv() else { panic!("it asks") };
        assert_eq!(words, ["kiln"]);
        assert!(render_text(&mut app, 120, 30).contains("asking the server…"));
        assert!(!app.offered(Action::SearchServer), "once");
        // Folder by folder; what's in the Trash stays out of it.
        let found = |id, keys, done| Event::Found { account: 0, id, keys, done, error: None };
        tx.send(found(id, vec![2], false)).unwrap();
        app.pump();
        assert!(app.msg_ids().len() == 2 && app.asking_server());
        tx.send(found(id, vec![1, 3], true)).unwrap();
        app.pump();
        assert!(app.msg_ids().len() == 2 && !app.asking_server());
        assert!(render_text(&mut app, 120, 30).contains("The server found 1 more message"));
        // What's done to one found that way is done, in threads as well.
        app.view = crate::app::View::Threaded;
        app.rebuild();
        app.select_id(app.live.as_ref().unwrap().index[&2]);
        assert_eq!(app.targets(), [app.live.as_ref().unwrap().index[&2]]);
        app.view = crate::app::View::Flat;
        // Mail coming in doesn't lose them; another search isn't theirs.
        tx.send(Event::Rows { account: 0, rows: vec![row(5, 14, "inbox", "INBOX", "New")] }).unwrap();
        app.pump();
        assert_eq!(app.msg_ids().len(), 2);
        app.execute(Cmd::Search("else".into()));
        tx.send(found(id, vec![2], true)).unwrap();
        app.pump();
        assert_eq!(app.msg_ids().len(), 1);
        // A server that can't is said, and can be asked again.
        app.run(Action::SearchServer);
        let error = Some("not supported".into());
        tx.send(Event::Found { account: 0, id: id + 1, keys: vec![], done: true, error }).unwrap();
        app.pump();
        assert!(render_text(&mut app, 120, 30).contains("couldn't search all its mail: not supported"));
        assert!(app.offered(Action::SearchServer));
        // Nor is one that's away left waiting for.
        tx.send(Event::State { account: 0, state: State::Offline("no route".into()) }).unwrap();
        app.pump();
        while got.try_recv().is_ok() {}
        app.run(Action::SearchServer);
        assert!(got.try_recv().is_err() && !app.asking_server());
    }

    #[test]
    fn sending_waits_retries_and_files() {
        use crate::keys::Action;
        use crate::outbox::Stage;
        use crate::smtp::SendError;
        let (mut app, tx) = live_app();
        let folders = vec![
            FolderRow { path: "INBOX".into(), name: "Inbox".into(), role: "inbox".into(), ..Default::default() },
            FolderRow { path: "Drafts".into(), name: "Drafts".into(), role: "drafts".into(), ..Default::default() },
            FolderRow { path: "Sent".into(), name: "Sent".into(), role: "sent".into(), ..Default::default() },
        ];
        tx.send(Event::Folders { account: 0, folders }).unwrap();
        tx.send(Event::Rows { account: 0, rows: vec![row(1, 10, "inbox", "INBOX", "Kiln")] }).unwrap();
        app.pump();
        let original = app.store.messages.iter().position(|m| m.key == 1).unwrap();
        app.store.messages[original].body = "Is Thursday good?".into();
        app.store.messages[original].body_state = BodyState::Ready;
        // It came to an alias, so that's who answers.
        app.store.accounts[0].aliases = data::aliases(&[data::Addr::new("", "kiln@example.org")], &HashMap::new());
        app.store.messages[original].to = vec![data::Addr::new("", "kiln@example.org")];
        app.select_id(original);
        app.run(Action::Reply);
        app.compose.as_mut().unwrap().body = crate::editor::TextArea::new("Thursday it is.");
        let clock = || chrono::Utc::now().timestamp();
        let before = clock();
        app.run(Action::Send);
        let after = clock();
        assert!(app.compose.is_none(), "{:?}", app.compose.as_ref().and_then(|c| c.warning.clone()));
        let live = app.live.as_ref().unwrap();
        assert_eq!(live.queue.len(), 1);
        let item = &live.queue[0].item;
        assert_eq!((item.sender.as_str(), &item.account), ("kiln@example.org", &live.accounts[0].address));
        assert!(item.message_id.ends_with("@example.org>"), "{}", item.message_id);
        assert_eq!(live.outbox.as_ref().unwrap().list().len(), 1, "kept on disk");
        assert!(app.store.folders.iter().any(|f| f.role == Role::Outbox), "the Outbox shows");
        // Ten seconds from then; how many are left depends on when it's asked.
        let due = live.queue[0].item.due;
        assert!((before + 10..=after + 10).contains(&due), "due {due}, sent between {before} and {after}");
        let said = app.sync_summary(true).0;
        let left =
            said.strip_prefix("Sending in ").and_then(|s| s.split_once(" s · ")).and_then(|(n, _)| n.parse().ok());
        assert!(left.is_some_and(|n: i64| (1..=10).contains(&n)), "{said}");

        // Undo takes it back to the compose window.
        app.run(Action::Undo);
        assert_eq!(app.compose.as_ref().map(|c| c.body.text()), Some("Thursday it is.".to_string()));
        assert!(app.live.as_ref().unwrap().queue.is_empty());
        assert!(app.live.as_ref().unwrap().outbox.as_ref().unwrap().list().is_empty());
        assert!(!app.store.folders.iter().any(|f| f.role == Role::Outbox));

        // No wait this time; with no connection it waits and says why.
        app.settings.send_delay = Duration::ZERO;
        app.run(Action::Send);
        app.pump();
        let msg = app.live.as_ref().unwrap().queue[0].msg;
        let (note, warn) = app.outbox_note(msg).unwrap();
        assert!(warn && note.contains("not connected"), "{note}");

        // The server refuses it: it stays, and says so.
        let id = app.live.as_ref().unwrap().queue[0].item.id.clone();
        let no = SendError::Refused("nobody@example.org: No such user (550 5.1.1)".into());
        tx.send(Event::Sent { account: 0, id, result: Err(no) }).unwrap();
        app.pump();
        assert_eq!(app.live.as_ref().unwrap().queue[0].item.stage, Stage::Stuck);
        assert!(app.sync_summary(true).1, "a warning");
        assert!(app.outbox_note(msg).unwrap().0.contains("No such user"));

        // Enter on it: back to editing, out of the outbox.
        app.edit_queued(msg);
        assert_eq!(app.compose.as_ref().map(|c| c.body.text()), Some("Thursday it is.".to_string()));
        assert!(app.live.as_ref().unwrap().queue.is_empty());

        // Send again; the server takes it.
        app.run(Action::Send);
        let (id, msg) = {
            let q = &app.live.as_ref().unwrap().queue[0];
            (q.item.id.clone(), q.msg)
        };
        tx.send(Event::Sent { account: 0, id: id.clone(), result: Ok(()) }).unwrap();
        app.pump();
        let m = &app.store.messages[msg];
        assert_eq!((m.folder, m.mailbox.as_str()), (Role::Sent, "Sent"));
        assert!(app.store.messages[original].replied, "the original is marked answered");
        assert!(app.live.as_ref().unwrap().pending.contains_key(&1));
        assert_eq!(app.live.as_ref().unwrap().queue[0].item.stage, Stage::Sent);
        assert!(!app.store.folders.iter().any(|f| f.role == Role::Outbox), "nothing left to go");

        // Filed in Sent: the outbox is done with it.
        tx.send(Event::Filed { id, error: None }).unwrap();
        app.pump();
        assert!(app.live.as_ref().unwrap().queue.is_empty());
        assert!(app.live.as_ref().unwrap().outbox.as_ref().unwrap().list().is_empty());

        // The server's copy takes the place of ours.
        let mut copy = row(9, 4, "sent", "Sent", "Re: Kiln");
        copy.message_id = app.store.messages[msg].message_id.clone();
        tx.send(Event::Rows { account: 0, rows: vec![copy] }).unwrap();
        app.pump();
        assert_eq!(app.store.messages[msg].key, 9);
        assert_eq!(app.store.messages.iter().filter(|m| m.subject == "Re: Kiln" && !m.deleted).count(), 1);
    }

    #[test]
    fn mail_sent_by_outlook_shows_once() {
        use crate::keys::Action;
        let (mut app, tx) = live_app();
        app.live.as_mut().unwrap().accounts[0].provider = Provider::Outlook;
        app.settings.send_delay = Duration::ZERO;
        let folders = vec![
            FolderRow { path: "INBOX".into(), name: "Inbox".into(), role: "inbox".into(), ..Default::default() },
            FolderRow { path: "Sent".into(), name: "Sent".into(), role: "sent".into(), ..Default::default() },
        ];
        tx.send(Event::Folders { account: 0, folders }).unwrap();
        tx.send(Event::Rows { account: 0, rows: vec![row(1, 10, "inbox", "INBOX", "Kiln")] }).unwrap();
        app.pump();
        let original = app.store.messages.iter().position(|m| m.key == 1).unwrap();
        app.store.messages[original].body_state = BodyState::Ready;
        let send = |app: &mut App| {
            app.select_folder(0);
            app.select_id(original);
            app.run(Action::Reply);
            app.compose.as_mut().unwrap().body = crate::editor::TextArea::new("Thursday it is.");
            app.run(Action::Send);
            let q = &app.live.as_ref().unwrap().queue[0];
            let (id, msg) = (q.item.id.clone(), q.msg);
            tx.send(Event::Sent { account: 0, id: id.clone(), result: Ok(()) }).unwrap();
            tx.send(Event::Filed { id, error: None }).unwrap();
            app.pump();
            msg
        };
        // Microsoft's copy has an ID of Microsoft's, and is otherwise the same.
        let copy = |app: &App, msg: usize, key: i64| {
            let m = &app.store.messages[msg];
            let mut r = row(key, key as u32, "sent", "Sent", &m.subject);
            r.message_id = format!("<{key}@namprd05.prod.outlook.com>");
            (r.from, r.to, r.date) = (m.from.clone(), m.to.clone(), m.date.timestamp() - 15);
            r
        };
        let shown = |app: &App| app.store.messages.iter().filter(|m| m.folder == Role::Sent && !m.deleted).count();
        let first = send(&mut app);
        // Mail like it that isn't it: to somebody else, or from long ago.
        let (mut other, mut old) = (copy(&app, first, 20), copy(&app, first, 21));
        other.to = vec![data::Addr::new("", "bo@example.net")];
        old.date -= 30 * 86400;
        tx.send(Event::Rows { account: 0, rows: vec![other, old] }).unwrap();
        app.pump();
        assert_eq!((app.store.messages[first].key, shown(&app)), (0, 3));
        tx.send(Event::Rows { account: 0, rows: vec![copy(&app, first, 22)] }).unwrap();
        app.pump();
        assert_eq!((app.store.messages[first].key, shown(&app)), (22, 3), "the server's copy takes the place of ours");
        // The same again is another message, with its own copy.
        let second = send(&mut app);
        assert_eq!(shown(&app), 4);
        tx.send(Event::Rows { account: 0, rows: vec![copy(&app, second, 23)] }).unwrap();
        app.pump();
        assert_eq!((app.store.messages[second].key, shown(&app)), (23, 4));
        // An answer names Microsoft's ID, and joins the conversation.
        let mut answer = row(24, 24, "inbox", "INBOX", "Re: Kiln");
        answer.in_reply_to = "<22@namprd05.prod.outlook.com>".into();
        tx.send(Event::Rows { account: 0, rows: vec![answer] }).unwrap();
        app.pump();
        let answer = app.store.messages.iter().find(|m| m.key == 24).unwrap();
        assert_eq!((answer.parent, answer.thread), (Some(first), app.store.messages[first].thread));
    }

    #[test]
    fn new_mail_is_told_once_it_is_news() {
        use crate::notify::{Mode, Osc};
        let (mut app, tx) = live_app();
        app.osc = Some(Osc::Nine);
        app.focused = Some(false);
        let folders =
            vec![FolderRow { path: "INBOX".into(), name: "Inbox".into(), role: "inbox".into(), ..Default::default() }];
        tx.send(Event::Folders { account: 0, folders }).unwrap();
        let unread = |id: i64, subject: &str| {
            let mut r = row(id, id as u32, "inbox", "INBOX", subject);
            r.flags.clear();
            r.date = Local::now().timestamp() - 60;
            r
        };
        // The first sync: nothing is news.
        tx.send(Event::Rows { account: 0, rows: vec![unread(1, "Old news")] }).unwrap();
        app.pump();
        assert!(app.take_notices().is_empty());
        tx.send(Event::State { account: 0, state: State::Idle }).unwrap();
        app.pump();
        tx.send(Event::Rows { account: 0, rows: vec![unread(2, "Saturday?")] }).unwrap();
        app.pump();
        assert_eq!(app.take_notices(), vec!["\x1b]9;Ann: Saturday?\x07".to_string()]);
        // Read already, or old: not news.
        let mut seen = unread(3, "Read elsewhere");
        seen.flags = vec!["\\Seen".into()];
        let mut old = unread(4, "From last year");
        old.date -= 400 * 86400;
        tx.send(Event::Rows { account: 0, rows: vec![seen, old] }).unwrap();
        app.pump();
        assert!(app.take_notices().is_empty());
        // Looking at it: no need.
        app.focused = Some(true);
        tx.send(Event::Rows { account: 0, rows: vec![unread(5, "x")] }).unwrap();
        app.pump();
        assert!(app.take_notices().is_empty());
        // Private: no who or what.
        app.focused = Some(false);
        app.settings.notifications = Mode::Private;
        tx.send(Event::Rows { account: 0, rows: vec![unread(6, "Secret plans"), unread(7, "More")] }).unwrap();
        app.pump();
        assert_eq!(app.take_notices(), vec!["\x1b]9;tuimail: 2 new messages\x07".to_string()]);
        app.settings.notifications = Mode::Off;
        tx.send(Event::Rows { account: 0, rows: vec![unread(8, "x")] }).unwrap();
        app.pump();
        assert!(app.take_notices().is_empty());
    }

    #[test]
    fn muted_folders_keep_quiet_and_keep_up() {
        use crate::keys::Action;
        use crate::notify::Osc;
        let (mut app, tx) = live_app();
        app.osc = Some(Osc::Nine);
        app.focused = Some(false);
        let folder = |path: &str, role: &str| FolderRow {
            path: path.into(),
            name: path.into(),
            role: role.into(),
            ..Default::default()
        };
        let list = |other: &str| Event::Folders {
            account: 0,
            folders: vec![folder("INBOX", "inbox"), folder(other, "folder")],
        };
        tx.send(list("Kiln")).unwrap();
        tx.send(Event::State { account: 0, state: State::Idle }).unwrap();
        app.pump();
        let mute = |app: &mut App, path: &str| {
            app.select_folder(0);
            app.select_folder(app.store.folders.iter().position(|f| f.path == path).unwrap());
            app.run(Action::ToggleMute);
            app.toast = None;
        };
        let comes = |app: &mut App, id: i64| {
            let mut r = row(id, id as u32, "inbox", "INBOX", "Saturday?");
            r.flags.clear();
            tx.send(Event::Rows { account: 0, rows: vec![r] }).unwrap();
            tx.send(Event::NewMail { account: 0, count: 1, latest: "Ann — Saturday?".into() }).unwrap();
            app.pump();
            (app.take_notices().len(), app.toast.take().is_some())
        };
        mute(&mut app, "INBOX");
        assert_eq!(comes(&mut app, 1), (0, false));
        mute(&mut app, "INBOX");
        assert_eq!(comes(&mut app, 2), (1, true));

        // Both copies of the account agree, so opening it again does too.
        let muted = |app: &App| {
            let kept = app.live.as_ref().unwrap().accounts[0].muted.clone();
            assert_eq!(app.store.accounts[0].muted, kept);
            kept
        };
        mute(&mut app, "Kiln");
        assert_eq!(muted(&app), ["Kiln"]);
        app.unsaved.clear();
        tx.send(Event::Renamed { account: 0, from: "Kiln".into(), to: "Kilns".into() }).unwrap();
        tx.send(list("Kilns")).unwrap();
        app.pump();
        assert_eq!(muted(&app), ["Kilns"]);
        assert!(app.unsaved.contains("muted"), "written down under its new name");
        tx.send(Event::Deleted { account: 0, path: "Kilns".into() }).unwrap();
        app.pump();
        assert!(muted(&app).is_empty());
    }

    #[test]
    fn changes_the_server_missed_are_there_next_time() {
        let (mut app, tx) = live_app();
        let live = app.live.as_mut().unwrap();
        let mut rows = vec![row(0, 1, "inbox", "INBOX", "One"), row(0, 2, "trash", "Trash", "Two")];
        for r in &mut rows {
            r.flags.clear();
            r.id = live.cache.put(r).unwrap();
        }
        let keys: Vec<i64> = rows.iter().map(|r| r.id).collect();
        tx.send(Event::Rows { account: 0, rows }).unwrap();
        app.pump();
        // Read and archive one; delete the other for good. No worker runs,
        // and tuimail closes before the time to undo that is up.
        let before: Vec<(usize, Snapshot)> = (0..2).map(|i| (i, Snapshot::of(&app.store.messages[i]))).collect();
        let m = &mut app.store.messages;
        (m[0].unread, m[0].folder, m[1].deleted) = (false, Role::Archive, true);
        app.push_changes(&before);
        let mut live = app.live.take().unwrap();
        assert_eq!(live.cache.unsent("me@example.org").unwrap().len(), 1, "the delete can still be undone");
        live.shutdown(Duration::ZERO);

        // Open again: they show as they were left, and go to the server.
        let (store, mut live) = Live::for_test_with(live.cache, live.accounts);
        let (one, two) = (&store.messages[live.index[&keys[0]]], &store.messages[live.index[&keys[1]]]);
        assert!(!one.unread && one.folder == Role::Archive && two.deleted);
        assert!(keys.iter().all(|k| live.pending[k] == 1), "until the server has them, its news is stale");
        let (ops, mut got) = tokio::sync::mpsc::unbounded_channel();
        live.handles[0] = Some(crate::sync::Handle { ops, mail: None, thread: None });
        live.send_unsent(0);
        let mut sent = Vec::new();
        while let Ok(Op::Change(c)) = got.try_recv() {
            sent.push(c);
        }
        assert_eq!(
            sent.iter().map(|c| (c.key, c.seen, c.role, c.expunge)).collect::<Vec<_>>(),
            [(keys[0], Some(true), Some(Role::Archive), false), (keys[1], None, None, true)]
        );
        assert!(sent.iter().all(|c| c.id != 0), "so the worker can say they're done");
    }

    #[test]
    fn a_label_deleted_while_its_open_leaves_for_the_inbox() {
        let (mut app, tx) = live_app();
        let folder = |path: &str, role: &str| FolderRow {
            path: path.into(),
            name: path.into(),
            role: role.into(),
            ..Default::default()
        };
        let mut folders =
            vec![folder("INBOX", "inbox"), folder("Car", "label"), folder("Notes", "label"), folder("Bin", "trash")];
        tx.send(Event::Folders { account: 0, folders: folders.clone() }).unwrap();
        app.pump();
        let open = |app: &App| app.store.folders[app.folder].path.clone();
        app.select_folder(app.store.folders.iter().position(|f| f.path == "Notes").unwrap());
        folders.remove(1);
        tx.send(Event::Folders { account: 0, folders: folders.clone() }).unwrap();
        app.pump();
        assert_eq!(open(&app), "Notes", "another one going changes nothing");
        folders.remove(1);
        tx.send(Event::Folders { account: 0, folders }).unwrap();
        app.pump();
        assert_eq!(open(&app), "INBOX");
        assert!(!app.store.folders.iter().any(|f| f.role == Role::Label));
    }

    #[test]
    fn a_sleep_wakes_every_account() {
        let (mut app, _tx) = live_app();
        let (ops, mut got) = tokio::sync::mpsc::unbounded_channel();
        app.live.as_mut().unwrap().handles[0] = Some(crate::sync::Handle { ops, mail: None, thread: None });
        app.tick();
        assert!(got.try_recv().is_err(), "no sleep yet");
        // The wall clock ran a minute ahead of the monotonic one.
        let (_, mono) = app.clocks.unwrap();
        app.clocks = Some((std::time::SystemTime::now() - Duration::from_secs(60), mono));
        app.tick();
        assert!(matches!(got.try_recv(), Ok(Op::Wake)));
        app.tick();
        assert!(got.try_recv().is_err(), "once");
    }

    #[test]
    fn offline_says_why_and_since_when() {
        let (mut app, tx) = live_app();
        tx.send(Event::State { account: 0, state: State::Idle }).unwrap();
        app.pump();
        let synced = app.live.as_ref().unwrap().synced[0].expect("up to date now");
        assert_eq!(app.live.as_ref().unwrap().cache.synced("me@example.org"), Some(synced.timestamp()), "and kept");
        tx.send(Event::State { account: 0, state: State::Offline("imap.example.org didn't answer".into()) }).unwrap();
        app.pump();
        let (text, warn, _) = app.sync_summary(true);
        assert!(warn);
        assert!(text.contains("offline: imap.example.org didn't answer"), "{text}");
        assert!(text.contains(&format!("last up to date {}", synced.format("%H:%M"))), "{text}");
        assert!(app.live.as_ref().unwrap().offline_since[0].is_some());
        let frame = crate::ui::tests::render_text(&mut app, 120, 30);
        assert!(frame.contains("offline"), "the sidebar says so too");

        // The key it names is the one that checks for mail, where that works.
        assert!(text.ends_with(" · F5 tries now"), "{text}");
        app.run(Action::New);
        assert!(!app.sync_summary(true).0.contains("tries now"), "not while writing");
        app.compose = None;
        let keys = |k: &str| [("check_mail".to_string(), crate::keys::KeyList::One(k.into()))].into();
        assert!(app.keymap.apply(&keys("f9")).is_empty());
        assert!(app.sync_summary(true).0.ends_with(" · F9 tries now"));
    }

    #[test]
    fn a_broken_sync_thread_is_told_and_restartable() {
        let (mut app, _tx) = live_app();
        let thread = std::thread::spawn(|| {});
        while !thread.is_finished() {
            std::thread::sleep(Duration::from_millis(5));
        }
        let (ops, _rx) = tokio::sync::mpsc::unbounded_channel();
        app.live.as_mut().unwrap().handles[0] = Some(crate::sync::Handle { ops, mail: None, thread: Some(thread) });
        crate::crash::add(std::path::PathBuf::from("/tmp/crash-test.txt"));
        app.tick();
        let live = app.live.as_ref().unwrap();
        assert!(live.handles[0].is_none(), "F5 can start it again");
        assert_eq!(live.states[0], State::Offline("stopped after a bug".into()));
        let said = &app.toast.as_ref().unwrap().0;
        assert!(said.contains("a report (no mail in it)") && said.ends_with(" · F5 starts it again"), "{said}");
    }
}

/// 100,000 messages: `cargo test --release live::perf -- --ignored --nocapture`
#[cfg(test)]
mod perf {
    use super::*;
    use crate::account::{Account, AccountConfig};
    use crate::app::{App, Options, Settings};
    use crate::cache::FolderRow;
    use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
    use std::time::Instant;

    const WORDS: &[&str] = &[
        "invoice",
        "plan",
        "porto",
        "lunch",
        "review",
        "garden",
        "release",
        "flight",
        "booking",
        "draft",
        "budget",
        "meeting",
        "notes",
        "photos",
        "rota",
        "allotment",
        "receipt",
        "order",
        "shipping",
        "welcome",
    ];

    fn fill(cache: &Cache, account: &str, n: usize) {
        let now = Local::now().timestamp();
        let folders = [("INBOX", "inbox", 6), ("Archive", "archive", 3), ("Sent", "sent", 1)];
        let rows: Vec<FolderRow> = folders
            .iter()
            .map(|(p, r, _)| FolderRow {
                path: p.to_string(),
                name: p.to_string(),
                role: r.to_string(),
                ..Default::default()
            })
            .collect();
        cache.set_folders(account, &rows).unwrap();
        cache.batch(|c| {
            for i in 0..n {
                let (mailbox, role, _) = folders[[0, 0, 0, 0, 0, 0, 1, 1, 1, 2][i % 10]];
                let w = |k: usize| WORDS[(i * 7 + k * 13) % WORDS.len()];
                // Threads of a few each.
                let thread = i / 4;
                let row = MessageRow {
                    account: account.into(),
                    mailbox: mailbox.into(),
                    uid: i as u32 + 1,
                    role: role.into(),
                    message_id: format!("<m{i}@{account}>"),
                    in_reply_to: if i % 4 == 0 { String::new() } else { format!("<m{}@{account}>", i - 1) },
                    references: if i % 4 == 0 { vec![] } else { vec![format!("<m{}@{account}>", thread * 4)] },
                    from: data::Addr::new(&format!("Person {}", i % 900), &format!("p{}@example.org", i % 900)),
                    to: vec![data::Addr::new("You", account)],
                    subject: format!("{} {} {} #{}", w(0), w(1), w(2), thread),
                    date: now - (i as i64) * 1800,
                    size: 4000,
                    flags: if i % 5 == 0 { vec![] } else { vec!["\\Seen".into()] },
                    preview: format!("{} {} and the {} for {}", w(3), w(4), w(5), w(6)),
                    list: Some(String::new()),
                    ..Default::default()
                };
                let id = c.put(&row).unwrap();
                if i % 10 == 0 {
                    let body = format!("{}\n\n{}", row.preview, "Some text of the message body.\n".repeat(20));
                    c.set_body(id, &body, None, &row.preview).unwrap();
                }
            }
        });
    }

    fn time<T>(what: &str, f: impl FnOnce() -> T) -> T {
        let t = Instant::now();
        let r = f();
        eprintln!("{what:<40} {:>10.1} ms", t.elapsed().as_secs_f64() * 1000.0);
        r
    }

    #[test]
    #[ignore]
    fn hundred_thousand() {
        let dir = std::env::temp_dir().join(format!("tuimail-perf-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("cache.sqlite");
        let _ = std::fs::remove_file(&path);
        {
            let cache = Cache::open(&path).unwrap();
            time("fill 100k (not part of the app)", || {
                fill(&cache, "me@example.org", 60_000);
                fill(&cache, "work@example.org", 40_000);
            });
        }
        let accounts: Vec<Account> = ["me@example.org", "work@example.org"]
            .iter()
            .map(|a| {
                Account::from_config(&AccountConfig {
                    address: a.to_string(),
                    imap: Some("imap.example.org".into()),
                    ..Default::default()
                })
                .unwrap()
            })
            .collect();
        let start = Instant::now();
        let cache = time("open cache", || Cache::open(&path).unwrap());
        let (store, live) = time("load messages", || Live::for_test_with(cache, accounts));
        let opts = Options {
            theme: 0,
            icons: crate::glyphs::IconSet::Unicode,
            depth: Some(crate::color::Depth::True),
            threaded: false,
        };
        let mut app = time("first list (All Inboxes)", || {
            App::with_store(store, Some(live), opts, crate::keys::Keymap::defaults(), Settings::default())
        });
        let mut t = ratatui::Terminal::new(ratatui::backend::TestBackend::new(200, 60)).unwrap();
        time("first frame", || t.draw(|f| crate::ui::draw(f, &mut app)).unwrap());
        eprintln!("{:<40} {:>10.1} ms", "STARTUP, all of it", start.elapsed().as_secs_f64() * 1000.0);
        eprintln!("messages: {}, listed: {}", app.store.messages.len(), app.msg_ids().len());

        let key = |app: &mut App, code: KeyCode| app.on_key(KeyEvent::new(code, KeyModifiers::empty()));
        app.focus = crate::app::Focus::List;
        let n = 300;
        let t0 = Instant::now();
        for _ in 0..n {
            key(&mut app, KeyCode::Down);
            app.tick();
            t.draw(|f| crate::ui::draw(f, &mut app)).unwrap();
        }
        eprintln!(
            "{:<40} {:>10.2} ms",
            "a step down + tick + frame (each)",
            t0.elapsed().as_secs_f64() * 1000.0 / n as f64
        );
        let t0 = Instant::now();
        for _ in 0..50 {
            key(&mut app, KeyCode::PageDown);
            t.draw(|f| crate::ui::draw(f, &mut app)).unwrap();
        }
        eprintln!("{:<40} {:>10.2} ms", "page down + frame (each)", t0.elapsed().as_secs_f64() * 1000.0 / 50.0);
        time("End + frame", || {
            key(&mut app, KeyCode::End);
            t.draw(|f| crate::ui::draw(f, &mut app)).unwrap();
        });
        let archive = app.store.folders.iter().position(|f| f.role == data::Role::Archive).unwrap();
        time("open Archive + frame", || {
            app.select_folder(archive);
            t.draw(|f| crate::ui::draw(f, &mut app)).unwrap();
        });
        let all = app.store.folders.iter().position(|f| f.role == data::Role::AllInboxes).unwrap();
        app.select_folder(all);
        time("threaded view + frame", || {
            app.run(crate::keys::Action::ToggleThreads);
            t.draw(|f| crate::ui::draw(f, &mut app)).unwrap();
        });
        app.run(crate::keys::Action::ToggleThreads);
        let t0 = Instant::now();
        app.run(crate::keys::Action::Palette);
        for c in "invoice".chars() {
            key(&mut app, KeyCode::Char(c));
            t.draw(|f| crate::ui::draw(f, &mut app)).unwrap();
        }
        eprintln!("{:<40} {:>10.2} ms", "palette: a letter + frame (each)", t0.elapsed().as_secs_f64() * 1000.0 / 7.0);
        app.overlay = None;
        time("search “invoice porto” + frame", || {
            app.execute(crate::app::Cmd::Search("invoice porto".into()));
            t.draw(|f| crate::ui::draw(f, &mut app)).unwrap();
        });
        eprintln!("found: {}", app.msg_ids().len());
        time("search “from:person 12” + frame", || {
            app.execute(crate::app::Cmd::Search("from:\"person 12\"".into()));
            t.draw(|f| crate::ui::draw(f, &mut app)).unwrap();
        });
        app.search = None;
        app.select_folder(all);
        time("select all + mark read", || {
            app.run(crate::keys::Action::SelectAll);
            app.run(crate::keys::Action::ToggleRead);
        });
        // A long message: a log, a digest.
        app.search = None;
        app.clear_marks();
        app.select_folder(all);
        let id = app.msg_ids()[0];
        app.select_id(id);
        let line = "2026-12-18 07:01:02 INFO something happened in the worker, and it was fine, mostly\n";
        app.store.messages[id].body = line.repeat(1_000_000 / line.len());
        app.store.messages[id].body_state = data::BodyState::Ready;
        app.focus = crate::app::Focus::Reader;
        time("1 MB message, first frame", || t.draw(|f| crate::ui::draw(f, &mut app)).unwrap());
        let t0 = Instant::now();
        for _ in 0..30 {
            key(&mut app, KeyCode::PageDown);
            t.draw(|f| crate::ui::draw(f, &mut app)).unwrap();
        }
        eprintln!(
            "{:<40} {:>10.2} ms",
            "1 MB message: page down + frame (each)",
            t0.elapsed().as_secs_f64() * 1000.0 / 30.0
        );
        let _ = std::fs::remove_dir_all(&dir);
    }
}
