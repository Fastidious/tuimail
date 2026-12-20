//! Sending, for accounts with a server. Send puts the message in the
//! outbox, where it waits out the undo window; then it goes to the
//! account's SMTP server, and once that has it, a copy goes in Sent and the
//! draft it came from is removed. Trouble on the way retries by itself;
//! a refusal waits in the Outbox for you.

use std::path::PathBuf;
use std::time::{Duration, Instant};

use chrono::Local;

use crate::app::{App, Undo};
use crate::compose::Compose;
use crate::data::{self, Attachment, Message, Role, Store};
use crate::live::{Live, safe_name};
use crate::mime;
use crate::outbox::{Item, Stage};
use crate::smtp::{Envelope, SendError};
use crate::sync::{Change, Op, Purpose, SendJob, State};

/// A message in the outbox, and where it shows.
pub struct Queued {
    pub item: Item,
    /// Its message in the store.
    pub msg: usize,
    /// With a server now; waiting to hear back.
    pub flight: bool,
}

impl Queued {
    /// Still to go out, so it belongs in the Outbox folder.
    pub fn unsent(&self) -> bool {
        self.item.stage != Stage::Sent
    }
}

fn now_secs() -> i64 {
    chrono::Utc::now().timestamp()
}

/// Gaps between tries when the network or the server says "later".
fn backoff(attempts: u32) -> i64 {
    const GAPS: [i64; 6] = [30, 60, 120, 300, 600, 900];
    GAPS[(attempts as usize).saturating_sub(1).min(GAPS.len() - 1)]
}

/// "in 40 s", "in 3 min".
fn soon(secs: i64) -> String {
    match secs.max(1) {
        s @ 0..=59 => format!("in {s} s"),
        s => format!("in {} min", (s + 59) / 60),
    }
}

/// Recipients for the envelope: everyone, once each, Bcc included.
fn recipients(m: &Message) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for a in m.to.iter().chain(&m.cc).chain(&m.bcc) {
        if !out.iter().any(|x| x.eq_ignore_ascii_case(&a.addr)) {
            out.push(a.addr.clone());
        }
    }
    out
}

/// A message rebuilt from what the outbox kept, as it shows after a restart.
pub fn message_from_raw(raw: &[u8], account: usize, id: usize, folder: Role) -> Message {
    let own = mime::parse_own(raw);
    let h = own.header;
    let mut m = Message::blank(id, account, folder, h.date.unwrap_or_else(Local::now));
    m.from = h.from.unwrap_or_default();
    m.to = h.to;
    m.cc = h.cc;
    m.bcc = h.bcc;
    m.subject = h.subject;
    m.message_id = h.message_id;
    m.in_reply_to = h.in_reply_to;
    m.references = h.references;
    m.body = own.text;
    m.html_body = own.html;
    m.mine = true;
    m.unread = false;
    m.attachments = own
        .attachments
        .into_iter()
        .map(|(name, size)| Attachment {
            name,
            size: data::human_size(size as u64),
            path: None,
            section: None,
            origin: 0,
            cid: String::new(),
            mime: String::new(),
        })
        .collect();
    m
}

impl Live {
    /// Take in what the outbox held when tuimail last stopped.
    pub fn load_outbox(&mut self, store: &mut Store) {
        let Some(ob) = self.outbox.as_ref() else { return };
        for item in ob.list() {
            let Some(account) = self.accounts.iter().position(|a| a.address.eq_ignore_ascii_case(&item.account)) else {
                continue;
            };
            let Ok(raw) = ob.raw(&item.id) else { continue };
            let folder = if item.stage == Stage::Sent { Role::Sent } else { Role::Outbox };
            let id = store.messages.len();
            let mut m = message_from_raw(&raw, account, id, folder);
            m.thread = store.next_thread();
            store.messages.push(m);
            self.queue.push(Queued { item, msg: id, flight: false });
        }
    }

    pub fn has_outbox(&self) -> bool {
        self.queue.iter().any(Queued::unsent)
    }

    fn save(&self, item: &Item) {
        if let Some(ob) = self.outbox.as_ref() {
            let _ = ob.save(item);
        }
    }

    fn account_of(&self, item: &Item) -> Option<usize> {
        self.accounts.iter().position(|a| a.address.eq_ignore_ascii_case(&item.account))
    }

    fn sent_path(&self, account: usize) -> String {
        self.folders[account].iter().find(|f| f.role == Role::Sent).map(|f| f.path.clone()).unwrap_or_default()
    }
}

impl App {
    /// Send from the compose window: into the outbox, to go once the undo
    /// window has passed.
    pub(crate) fn queue_send(&mut self) {
        let Some(c) = self.compose.as_deref_mut() else { return };
        let mut files = Vec::new();
        for a in &c.attachments {
            let problem = match &a.path {
                Some(p) => match std::fs::read(p) {
                    Ok(bytes) => {
                        files.push((a.name.clone(), bytes));
                        None
                    }
                    Err(e) => Some(format!("Can't read {}: {e}", a.name)),
                },
                None if a.section.is_some() => {
                    Some(format!("Still fetching {} from the server · send again in a moment", a.name))
                }
                None => Some(format!("{} has no file to send", a.name)),
            };
            if let Some(p) = problem {
                c.warning = Some(p);
                c.confirm = false;
                return;
            }
        }
        let account = c.account;
        let address = c.address(&self.store);
        if c.message_id.is_empty() {
            c.message_id = mime::new_message_id(&address);
        }
        let id = self.store.messages.len();
        let msg = c.to_message(&self.store, id, Role::Outbox);
        let (encrypt, sign) = (c.encrypt, c.sign);
        let sealed = self.seal_message(
            &mime::Outgoing {
                from: &msg.from,
                to: &msg.to,
                cc: &msg.cc,
                bcc: &msg.bcc,
                subject: &msg.subject,
                body: &msg.body,
                html: msg.html_body.as_deref(),
                message_id: &msg.message_id,
                in_reply_to: &msg.in_reply_to,
                references: &msg.references,
                date: msg.date,
                attachments: files,
            },
            encrypt,
            sign,
            false,
        );
        let Some(c) = self.compose.as_deref_mut() else { return };
        let raw = match sealed {
            Ok(raw) => raw,
            Err(e) => {
                c.warning = Some(e);
                c.confirm = false;
                return;
            }
        };
        if encrypt {
            self.crypt.private.insert(id);
        }
        let reply_key = c.reply_to.map(|o| self.store.messages[o].key).unwrap_or(0);
        let delay = self.settings.send_delay.as_secs() as i64;
        let item = Item {
            id: mime::token(),
            account: self.store.accounts[account].address.clone(),
            sender: address,
            rcpts: recipients(&msg),
            message_id: msg.message_id.clone(),
            reply_key,
            due: now_secs() + delay,
            ..Default::default()
        };
        let Some(live) = self.live.as_mut() else { return };
        let kept = match live.outbox.as_ref() {
            Some(ob) => ob.put(&item, &raw),
            None => Err("there's nowhere to keep it".into()),
        };
        if let Err(e) = kept {
            c.warning = Some(format!("Couldn't keep the message to send: {e}"));
            c.confirm = false;
            return;
        }
        // The draft it came from goes out of sight; the server's copy is
        // removed once the message is sent.
        if let Some(d) = c.draft_id {
            self.store.messages[d].deleted = true;
        }
        let item_id = item.id.clone();
        live.queue.push(Queued { item, msg: id, flight: false });
        self.store.messages.push(msg);
        let Some(compose) = self.compose.take() else { return };
        // So it's signed again if it comes back from the Outbox to be edited.
        self.remember_signing(compose.message_id.clone(), compose.sign);
        self.undo.push(Undo::Queued { id: item_id, compose });
        self.refresh_folders();
        self.rebuild();
        // The status line counts down, with the key to take it back.
        let who = self.live.as_ref().and_then(|l| l.queue.last()).map(|q| q.msg).map(|m| {
            let m = &self.store.messages[m];
            let first = m.to.first().or(m.cc.first()).or(m.bcc.first()).map(|a| a.short().to_string());
            let n = m.to.len() + m.cc.len() + m.bcc.len();
            match (first, n) {
                (Some(a), 1) => a,
                (Some(a), n) => format!("{a} and {} more", n - 1),
                (None, _) => "everyone".into(),
            }
        });
        self.toast(format!("Sending to {}", who.unwrap_or_default()));
    }

    /// Take a message back before it goes: Ctrl+Z after Send.
    pub(crate) fn unsend(&mut self, id: &str, mut compose: Box<Compose>) {
        let Some(live) = self.live.as_mut() else { return };
        let Some(i) = live.queue.iter().position(|q| q.item.id == id) else {
            self.toast("Too late to undo: it's sent");
            return;
        };
        if live.queue[i].flight || live.queue[i].item.stage == Stage::Sent {
            self.toast("Too late to undo: it's on its way");
            return;
        }
        let q = live.queue.remove(i);
        if let Some(ob) = live.outbox.as_ref() {
            ob.remove(id);
        }
        self.store.messages[q.msg].deleted = true;
        if let Some(d) = compose.draft_id {
            self.store.messages[d].deleted = false;
        }
        self.contacts = self.store.contacts();
        compose.keep();
        self.compose = Some(compose);
        self.refresh_folders();
        self.rebuild();
        self.toast("Unsent — back to editing");
    }

    /// Hand what's due to the servers. Returns whether anything changed.
    pub(crate) fn run_outbox(&mut self) -> bool {
        let Some(live) = self.live.as_mut() else { return false };
        let now = now_secs();
        let mut changed = false;
        for qi in 0..live.queue.len() {
            let q = &live.queue[qi];
            if q.flight || q.item.due > now || q.item.stage == Stage::Stuck {
                continue;
            }
            let Some(account) = live.account_of(&q.item) else { continue };
            let raw = match live.outbox.as_ref().map(|ob| ob.raw(&q.item.id)) {
                Some(Ok(raw)) => raw,
                Some(Err(e)) => {
                    let q = &mut live.queue[qi];
                    q.item.stage = Stage::Stuck;
                    q.item.error = format!("its copy on disk is gone ({e})");
                    changed = true;
                    continue;
                }
                None => continue,
            };
            let handle = live.handles.get(account).and_then(|h| h.as_ref());
            let q = &mut live.queue[qi];
            match (q.item.stage, handle) {
                (Stage::Waiting, Some(h)) => {
                    let env = Envelope { from: q.item.sender.clone(), to: q.item.rcpts.clone() };
                    let job = SendJob { id: q.item.id.clone(), env, data: mime::without_bcc(&raw) };
                    q.flight = h.send_mail(job);
                    changed = true;
                }
                (Stage::Sent, Some(h)) => {
                    h.send(Op::FileSent { id: q.item.id.clone(), raw, message_id: q.item.message_id.clone() });
                    q.flight = true;
                }
                (_, None) => {
                    // No connection for this account (a password to enter,
                    // Microsoft sign-in): say why, and look again soon.
                    let why = match &live.states[account] {
                        State::Refused(m) => m.clone(),
                        _ => "not connected".into(),
                    };
                    if q.item.error != why {
                        q.item.error = why;
                        changed = true;
                    }
                    q.item.due = now + 30;
                }
                (Stage::Stuck, _) => {}
            }
        }
        changed
    }

    /// The SMTP server took the message, or didn't.
    pub(crate) fn on_sent(&mut self, account: usize, id: &str, result: Result<(), SendError>) {
        let Some(live) = self.live.as_mut() else { return };
        let Some(qi) = live.queue.iter().position(|q| q.item.id == id) else { return };
        let now = now_secs();
        let sent_path = live.sent_path(account);
        let q = &mut live.queue[qi];
        q.flight = false;
        let msg = q.msg;
        match result {
            Ok(()) => {
                q.item.stage = Stage::Sent;
                q.item.error.clear();
                q.item.attempts = 0;
                // A moment for a server that files sent mail itself.
                q.item.due = now + 3;
                let item = q.item.clone();
                live.save(&item);
                let m = &mut self.store.messages[msg];
                m.folder = Role::Sent;
                m.mailbox = sent_path;
                m.date = Local::now();
                let who = match (m.to.first().or(m.cc.first()).or(m.bcc.first()), item.rcpts.len()) {
                    (Some(a), 1) => a.short().to_string(),
                    (Some(a), n) => format!("{} and {} more", a.short(), n - 1),
                    (None, _) => "everyone".into(),
                };
                if item.reply_key != 0
                    && let Some(&o) = live.index.get(&item.reply_key)
                {
                    self.store.messages[o].replied = true;
                    *live.pending.entry(item.reply_key).or_default() += 1;
                    live.change(
                        account,
                        vec![Change { key: item.reply_key, answered: Some(true), ..Default::default() }],
                    );
                }
                self.toast(format!("Sent to {who}"));
            }
            Err(SendError::Later(e)) => {
                q.item.attempts += 1;
                q.item.due = now + backoff(q.item.attempts);
                q.item.error = e;
                let item = q.item.clone();
                live.save(&item);
            }
            Err(SendError::Refused(e) | SendError::Auth(e)) => {
                q.item.stage = Stage::Stuck;
                q.item.error = e.clone();
                let item = q.item.clone();
                live.save(&item);
                self.warn(format!("Not sent: {e} · it's in the Outbox"));
            }
        }
        self.refresh_folders();
        self.rebuild();
    }

    /// The copy went in Sent: the outbox is done with it.
    pub(crate) fn on_filed(&mut self, id: &str, error: Option<String>) {
        let Some(live) = self.live.as_mut() else { return };
        let Some(qi) = live.queue.iter().position(|q| q.item.id == id) else { return };
        let q = &mut live.queue[qi];
        q.flight = false;
        match error {
            Some(e) if q.item.attempts < 5 => {
                q.item.attempts += 1;
                q.item.due = now_secs() + 60;
                q.item.error = e;
                let item = q.item.clone();
                live.save(&item);
            }
            other => {
                live.queue.remove(qi);
                if let Some(ob) = live.outbox.as_ref() {
                    ob.remove(id);
                }
                if let Some(e) = other {
                    self.warn(format!("Sent, but no copy went in Sent: {e}"));
                }
            }
        }
    }

    /// F5: try everything waiting now, refused ones too.
    pub(crate) fn retry_outbox(&mut self) -> usize {
        let Some(live) = self.live.as_mut() else { return 0 };
        let now = now_secs();
        let mut n = 0;
        for q in live.queue.iter_mut().filter(|q| !q.flight && q.unsent()) {
            q.item.stage = Stage::Waiting;
            q.item.due = now;
            n += 1;
        }
        n
    }

    fn queued_at(&self, msg: usize) -> Option<usize> {
        self.live.as_ref()?.queue.iter().position(|q| q.msg == msg && q.unsent())
    }

    /// Take a message out of the outbox and make it a draft again, with its
    /// attachments on disk. Returns the draft.
    fn unqueue(&mut self, msg: usize) -> Option<usize> {
        let qi = self.queued_at(msg)?;
        let live = self.live.as_mut()?;
        if live.queue[qi].flight {
            self.toast("It's being sent right now");
            return None;
        }
        let q = live.queue.remove(qi);
        let raw = live.outbox.as_ref().and_then(|ob| ob.raw(&q.item.id).ok()).unwrap_or_default();
        let files = keep_files(&raw, &q.item.id);
        if let Some(ob) = live.outbox.as_ref() {
            ob.remove(&q.item.id);
        }
        let m = &self.store.messages[msg];
        let (account, mid) = (m.account, m.message_id.clone());
        // The draft it was sent from, if it's still here (hidden).
        let old =
            self.store.messages.iter().position(|d| {
                d.folder == Role::Drafts && d.account == account && !mid.is_empty() && d.message_id == mid
            });
        let mut draft = self.store.messages[msg].clone();
        draft.folder = Role::Drafts;
        draft.deleted = false;
        for a in draft.attachments.iter_mut() {
            if a.path.is_none() {
                a.path = files.iter().find(|(n, _)| *n == a.name).map(|(_, p)| p.clone());
            }
        }
        self.store.messages[msg].deleted = true;
        let id = match old {
            Some(d) => {
                let keep = &self.store.messages[d];
                draft.id = d;
                draft.key = keep.key;
                draft.mailbox = keep.mailbox.clone();
                draft.uid = keep.uid;
                draft.thread = keep.thread;
                self.store.messages[d] = draft;
                d
            }
            None => {
                let d = self.store.messages.len();
                draft.id = d;
                self.store.messages.push(draft);
                d
            }
        };
        self.refresh_folders();
        self.rebuild();
        Some(id)
    }

    /// Enter on a message in the Outbox: back to editing it.
    pub(crate) fn edit_queued(&mut self, msg: usize) {
        if let Some(d) = self.unqueue(msg) {
            self.open_draft(d);
            self.toast("Taken out of the Outbox · Send when it's ready");
        }
    }

    /// Delete on a message in the Outbox: keep it as a draft instead.
    pub(crate) fn unqueue_to_drafts(&mut self, msg: usize) {
        let Some(d) = self.unqueue(msg) else { return };
        let old = self.store.messages[d].key;
        if let (Some(live), true) = (self.live.as_mut(), old != 0) {
            live.index.remove(&old);
        }
        self.store.messages[d].key = 0;
        self.upload_draft(d, (old != 0).then_some(old));
        self.toast("Moved to Drafts · it won't be sent");
    }

    /// Whether this message waits in the Outbox (so most actions don't apply).
    pub fn is_queued(&self, msg: usize) -> bool {
        self.queued_at(msg).is_some()
    }

    /// A message in the Outbox as it's kept to be sent; None if it isn't in
    /// there.
    pub fn queued_raw(&self, msg: usize) -> Option<Result<Vec<u8>, String>> {
        let live = self.live.as_ref()?;
        let q = &live.queue[self.queued_at(msg)?];
        Some(live.outbox.as_ref()?.raw(&q.item.id))
    }

    /// Where a message in the Outbox stands, for the reader: the words, and
    /// whether it's a problem.
    pub fn outbox_note(&self, msg: usize) -> Option<(String, bool)> {
        let q = &self.live.as_ref()?.queue[self.queued_at(msg)?];
        let left = q.item.due - now_secs();
        let note = match q.item.stage {
            _ if q.flight => ("Sending now…".to_string(), false),
            Stage::Stuck => (format!("Not sent: {} · Enter to edit it, F5 to try again", q.item.error), true),
            Stage::Waiting if !q.item.error.is_empty() => {
                (format!("Waiting to send, trying again {} · {}", soon(left), q.item.error), true)
            }
            Stage::Waiting if left > 0 => (format!("Sending {} · {}", soon(left), self.undo_hint()), false),
            _ => ("Waiting to send".to_string(), false),
        };
        Some(note)
    }

    /// The status line while messages are on their way: (text, warn, busy).
    pub fn outbox_summary(&self) -> Option<(String, bool, bool)> {
        let live = self.live.as_ref()?;
        let now = now_secs();
        let unsent: Vec<&Queued> = live.queue.iter().filter(|q| q.unsent()).collect();
        let plural = |n: usize| if n == 1 { "1 message".to_string() } else { format!("{n} messages") };
        let flying = unsent.iter().filter(|q| q.flight).count();
        if flying > 0 {
            return Some((format!("Sending {}…", plural(flying)), false, true));
        }
        if let Some(q) = unsent
            .iter()
            .filter(|q| q.item.stage == Stage::Waiting && q.item.error.is_empty() && q.item.due > now)
            .min_by_key(|q| q.item.due)
        {
            return Some((format!("Sending {} · {}", soon(q.item.due - now), self.undo_hint()), false, true));
        }
        let stuck = unsent.iter().filter(|q| q.item.stage == Stage::Stuck).count();
        if stuck > 0 {
            return Some((format!("{} not sent · see the Outbox", plural(stuck)), true, false));
        }
        let waiting: Vec<&&Queued> = unsent.iter().filter(|q| q.item.stage == Stage::Waiting).collect();
        let next = waiting.iter().map(|q| q.item.due).min()?;
        Some((format!("{} waiting to send · trying again {}", plural(waiting.len()), soon(next - now)), true, false))
    }

    /// At quit: send what's waiting, give it `wait` to finish, and say how
    /// many are still in the outbox.
    pub fn finish_sending(&mut self, wait: Duration) -> usize {
        let Some(live) = self.live.as_mut() else { return 0 };
        let now = now_secs();
        // Quitting ends the undo window.
        for q in live.queue.iter_mut().filter(|q| q.item.stage == Stage::Waiting && q.item.attempts == 0) {
            q.item.due = q.item.due.min(now);
        }
        let deadline = Instant::now() + wait;
        loop {
            // And the pause before filing, for what has just gone.
            if let Some(live) = self.live.as_mut() {
                let now = now_secs();
                for q in live.queue.iter_mut().filter(|q| q.item.stage == Stage::Sent) {
                    q.item.due = q.item.due.min(now);
                }
            }
            self.pump();
            let Some(live) = self.live.as_ref() else { return 0 };
            let now = now_secs();
            let busy = live.queue.iter().any(|q| {
                let connected = live.account_of(&q.item).and_then(|a| live.handles.get(a)).is_some_and(|h| h.is_some());
                q.flight
                    || (connected && q.item.stage == Stage::Sent)
                    || (connected && q.item.stage == Stage::Waiting && q.item.due <= now)
            });
            if !busy || Instant::now() >= deadline {
                return live.queue.iter().filter(|q| q.unsent()).count();
            }
            std::thread::sleep(Duration::from_millis(50));
        }
    }

    /// How many are about to go when you quit.
    pub fn sending_at_quit(&self) -> usize {
        self.live.as_ref().map_or(0, |l| {
            l.queue.iter().filter(|q| q.item.stage == Stage::Waiting && (q.item.attempts == 0 || q.flight)).count()
        })
    }

    /// Fetch the attachments of a forward or a draft from the server, so
    /// they're ready to go when you send.
    pub(crate) fn keep_compose_attachments(&mut self) {
        let Some(live) = self.live.as_ref() else { return };
        let Some(c) = self.compose.as_deref_mut() else { return };
        let Some(dir) = crate::cache::dir() else { return };
        for a in c.attachments.iter_mut().filter(|a| a.path.is_none() && a.origin != 0) {
            let Some(section) = a.section.clone() else { continue };
            let Some(&id) = live.index.get(&a.origin) else { continue };
            let dest =
                dir.join("attachments").join(a.origin.to_string()).join(format!("{section}-{}", safe_name(&a.name)));
            if dest.exists() {
                a.path = Some(dest);
                continue;
            }
            let account = self.store.messages[id].account;
            live.send(account, Op::Attachment { key: a.origin, section, dest, purpose: Purpose::Keep });
        }
    }

    /// An attachment for the compose window arrived.
    pub(crate) fn on_kept(&mut self, key: i64, section: &str, result: Result<PathBuf, String>) {
        let Some(c) = self.compose.as_deref_mut() else { return };
        for a in c.attachments.iter_mut().filter(|a| a.origin == key && a.section.as_deref() == Some(section)) {
            match &result {
                Ok(p) => a.path = Some(p.clone()),
                Err(e) => c.warning = Some(format!("Couldn't fetch {}: {e}", a.name)),
            }
        }
    }
}

/// Write a queued message's attachments to disk, so it can be edited
/// again: (name, where).
fn keep_files(raw: &[u8], id: &str) -> Vec<(String, PathBuf)> {
    let Some(dir) = crate::cache::dir().map(|d| d.join("attachments").join(format!("out-{id}"))) else {
        return Vec::new();
    };
    let Some(msg) = mail_parser::MessageParser::new().parse(raw) else { return Vec::new() };
    let mut out = Vec::new();
    for a in msg.attachments() {
        let name = a.attachment_name().unwrap_or("attachment").to_string();
        let path = dir.join(safe_name(&name));
        if std::fs::create_dir_all(&dir).is_ok() && std::fs::write(&path, a.decoded()).is_ok() {
            out.push((name, path));
        }
    }
    out
}

/// What a fresh outbox for tests looks like.
#[cfg(test)]
pub fn test_outbox() -> crate::outbox::Outbox {
    crate::outbox::Outbox::open(std::env::temp_dir().join(format!("tuimail-test-outbox-{}", mime::token()))).unwrap()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn retry_gaps_and_words() {
        assert_eq!(backoff(1), 30);
        assert_eq!(backoff(3), 120);
        assert_eq!(backoff(40), 900);
        assert_eq!(soon(9), "in 9 s");
        assert_eq!(soon(61), "in 2 min");
        let mut m = Message::blank(0, 0, Role::Outbox, Local::now());
        m.to = vec![data::Addr::new("A", "a@x.example"), data::Addr::new("B", "b@x.example")];
        m.cc = vec![data::Addr::new("A again", "A@x.example")];
        m.bcc = vec![data::Addr::new("", "c@x.example")];
        assert_eq!(recipients(&m), vec!["a@x.example", "b@x.example", "c@x.example"]);
    }
}
