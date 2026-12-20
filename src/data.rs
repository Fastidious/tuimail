//! Mail model and a hand-written demo mailbox used until real sync exists.

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;

use chrono::{DateTime, Duration, Local, NaiveTime, TimeZone};

#[derive(Clone, Copy, PartialEq, Eq, Debug, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Role {
    AllInboxes,
    Unread,
    Flagged,
    /// Where you wrote last and nobody has answered (see `waiting`).
    Waiting,
    Inbox,
    Drafts,
    Sent,
    Archive,
    Spam,
    Trash,
    /// Written and sent, not yet taken by the server.
    Outbox,
    /// A Gmail label: messages carry it alongside their folder.
    Label,
    /// Any other mailbox on the server.
    Folder,
}

impl Role {
    pub fn is_unified(self) -> bool {
        matches!(self, Role::AllInboxes | Role::Unread | Role::Flagged | Role::Waiting | Role::Outbox)
    }
}

pub struct Account {
    pub name: String,
    pub address: String,
    /// Hue (degrees) used for this account's dot and accents.
    pub hue: f32,
    pub signature: String,
    /// Backed by a server (not the demo mailbox).
    pub remote: bool,
    /// Your name in the From line; empty sends the bare address.
    pub from_name: String,
    /// Other addresses its mail comes to, which you can send from too.
    pub aliases: Vec<Alias>,
    /// The paths of its muted folders and labels.
    pub muted: Vec<String>,
}

/// Another address of an account's.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Alias {
    /// The address, with a name of its own if it has one.
    pub addr: Addr,
    /// Its own signature; None uses the account's.
    pub signature: Option<String>,
}

/// An account's aliases, each with its signature if `signatures` has one.
pub fn aliases(list: &[Addr], signatures: &HashMap<String, String>) -> Vec<Alias> {
    let sig = |a: &Addr| signatures.iter().find(|(k, _)| k.eq_ignore_ascii_case(&a.addr)).map(|(_, v)| v.clone());
    list.iter().map(|a| Alias { signature: sig(a), addr: a.clone() }).collect()
}

impl Account {
    fn alias(&self, address: &str) -> Option<&Alias> {
        self.aliases.iter().find(|a| a.addr.addr.eq_ignore_ascii_case(address))
    }

    /// Whether this is the account's address, or an alias of it.
    pub fn is_me(&self, address: &str) -> bool {
        self.address.eq_ignore_ascii_case(address) || self.alias(address).is_some()
    }

    /// The From line for one of the account's addresses; any other address
    /// (an alias since removed, or "") gives the account's own.
    pub fn from(&self, address: &str) -> Addr {
        match self.alias(address) {
            Some(a) if !a.addr.name.is_empty() => a.addr.clone(),
            Some(a) => Addr::new(&self.from_name, &a.addr.addr),
            None => Addr::new(&self.from_name, &self.address),
        }
    }

    /// The signature for one of the account's addresses.
    pub fn signature_of(&self, address: &str) -> &str {
        self.alias(address).and_then(|a| a.signature.as_deref()).unwrap_or(&self.signature)
    }
}

#[derive(Clone, Debug)]
pub struct Folder {
    pub account: Option<usize>,
    pub name: String,
    pub role: Role,
    /// The mailbox name on the server (or the Gmail label); the display
    /// name for demo folders.
    pub path: String,
}

impl Folder {
    /// Whether this is the one at a path. An Inbox goes by any capitals.
    pub fn is_at(&self, path: &str) -> bool {
        self.path == path || (self.role == Role::Inbox && self.path.eq_ignore_ascii_case(path))
    }
}

/// How much of a message's body we have.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BodyState {
    /// In memory.
    Ready,
    /// In the local cache, not loaded yet.
    Cached,
    /// Only on the server.
    Remote,
    /// Being fetched.
    Loading,
}

#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub struct Addr {
    pub name: String,
    pub addr: String,
}

impl Addr {
    pub fn new(name: &str, addr: &str) -> Self {
        Addr { name: name.to_string(), addr: addr.to_string() }
    }

    /// An address as a message or a person wrote it. Outlook puts quotes
    /// around an address it has no name for, and some mail has them in the
    /// address itself; none can end in one. A name that only says the
    /// address again is no name.
    pub fn written(name: &str, addr: &str) -> Self {
        let bare = |s: &str| {
            let s = s.trim();
            let inner = ['\'', '"'].iter().find_map(|&q| s.strip_prefix(q)?.strip_suffix(q));
            inner.map(str::trim).filter(|i| !i.is_empty()).unwrap_or(s).to_string()
        };
        let (name, addr) = (name.trim(), bare(addr));
        Addr::new(if bare(name).eq_ignore_ascii_case(&addr) { "" } else { name }, &addr)
    }

    /// "Name <addr>", or just the address when there is no name.
    pub fn full(&self) -> String {
        if self.name.is_empty() { self.addr.clone() } else { format!("{} <{}>", self.name, self.addr) }
    }

    pub fn short(&self) -> &str {
        if self.name.is_empty() { &self.addr } else { &self.name }
    }

    /// Parse "Name <addr>" or a bare address.
    pub fn parse(s: &str) -> Option<Addr> {
        let s = s.trim();
        if s.is_empty() {
            return None;
        }
        if let (Some(lt), true) = (s.rfind('<'), s.ends_with('>')) {
            let addr = s[lt + 1..s.len() - 1].trim();
            let name = s[..lt].trim().trim_matches('"').trim();
            return Some(Addr::written(name, addr));
        }
        Some(Addr::written("", s))
    }

    pub fn looks_valid(&self) -> bool {
        let Some((local, domain)) = self.addr.split_once('@') else { return false };
        !local.is_empty() && domain.contains('.') && !domain.starts_with('.') && !self.addr.contains(' ')
    }
}

#[derive(Clone, Debug)]
pub struct Attachment {
    pub name: String,
    pub size: String,
    /// Where the bytes live on disk: files you attached, or ones fetched.
    pub path: Option<PathBuf>,
    /// The part on the server ("2", "1.3"), for mail that was synced.
    pub section: Option<String>,
    /// Cache key of the message the part is in; 0 when it isn't synced.
    pub origin: i64,
    /// Content-ID, for pictures the HTML shows in place.
    pub cid: String,
    /// "image/png", …; may be empty for files you attached.
    pub mime: String,
}

#[derive(Clone, Debug)]
pub struct Message {
    pub id: usize,
    /// Row in the local cache; 0 for demo and unsaved mail.
    pub key: i64,
    pub account: usize,
    pub folder: Role,
    /// The mailbox it lives in on the server ("" for demo mail).
    pub mailbox: String,
    pub uid: Option<u32>,
    pub message_id: String,
    pub in_reply_to: String,
    pub references: Vec<String>,
    /// Sent from one of your addresses.
    pub mine: bool,
    pub body_state: BodyState,
    /// A short preview kept with the headers, for mail whose body isn't loaded.
    pub preview: String,
    pub labels: Vec<String>,
    pub thread: usize,
    pub parent: Option<usize>,
    pub from: Addr,
    pub to: Vec<Addr>,
    pub cc: Vec<Addr>,
    pub bcc: Vec<Addr>,
    /// Where it asks for replies; empty means its sender.
    pub reply_to: Vec<Addr>,
    pub date: DateTime<Local>,
    pub subject: String,
    pub body: String,
    /// HTML part generated from Markdown, for messages written here.
    pub html_body: Option<String>,
    pub unread: bool,
    pub flagged: bool,
    pub replied: bool,
    pub html: bool,
    /// Gone for good (deleted from Trash, or a discarded draft).
    pub deleted: bool,
    pub attachments: Vec<Attachment>,
    /// A mailing list's way out (List-Unsubscribe), as kept: see
    /// [`Unsubscribe::read`].
    pub list: String,
}

/// How to leave a mailing list.
#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub struct Unsubscribe {
    /// RFC 8058: a POST to the web address does it, with nothing to fill in.
    pub one_click: bool,
    pub web: Option<String>,
    pub mailto: Option<String>,
}

impl Unsubscribe {
    /// Kept as one string: "1" or "0" (one click or not), then the
    /// List-Unsubscribe value.
    pub fn keep(value: &str, post: Option<&str>) -> String {
        let one = post.is_some_and(|p| p.replace(' ', "").eq_ignore_ascii_case("List-Unsubscribe=One-Click"));
        format!("{}{}", if one { '1' } else { '0' }, value.trim())
    }

    pub fn read(kept: &str) -> Option<Unsubscribe> {
        let (flag, value) = (kept.get(..1)?, kept.get(1..)?);
        let mut u = Unsubscribe::default();
        // <https://…>, <mailto:…>: the first of each kind.
        for part in value.split(',') {
            let Some(addr) = part.trim().strip_prefix('<').and_then(|r| r.split_once('>')).map(|(a, _)| a.trim())
            else {
                continue;
            };
            let lower = addr.to_ascii_lowercase();
            if lower.starts_with("https://") && u.web.is_none() {
                u.web = Some(addr.to_string());
            } else if lower.starts_with("mailto:") && u.mailto.is_none() {
                u.mailto = Some(addr.to_string());
            }
        }
        // One click needs a web address to post to (and never plain http).
        u.one_click = flag == "1" && u.web.is_some();
        (u.web.is_some() || u.mailto.is_some()).then_some(u)
    }
}

impl Message {
    pub fn unsubscribe(&self) -> Option<Unsubscribe> {
        Unsubscribe::read(&self.list)
    }

    fn unread(&mut self) -> &mut Self {
        self.unread = true;
        self
    }
    fn flagged(&mut self) -> &mut Self {
        self.flagged = true;
        self
    }
    fn replied(&mut self) -> &mut Self {
        self.replied = true;
        self
    }
    /// An HTML-only message: its text is read from the HTML.
    fn html(&mut self, html: &str) -> &mut Self {
        self.html = true;
        self.body = crate::html::to_text(html);
        self.html_body = Some(html.to_string());
        self
    }
    fn labels(&mut self, l: &[&str]) -> &mut Self {
        self.labels.extend(l.iter().map(|s| s.to_string()));
        self
    }
    fn attach(&mut self, a: &[(&str, &str)]) -> &mut Self {
        self.attachments.extend(a.iter().map(|&(name, size)| Attachment {
            name: name.into(),
            size: size.into(),
            path: None,
            section: None,
            origin: 0,
            cid: String::new(),
            mime: String::new(),
        }));
        self
    }

    /// An empty message to fill in.
    pub fn blank(id: usize, account: usize, folder: Role, date: DateTime<Local>) -> Message {
        Message {
            id,
            key: 0,
            account,
            folder,
            mailbox: String::new(),
            uid: None,
            message_id: String::new(),
            in_reply_to: String::new(),
            references: Vec::new(),
            mine: false,
            body_state: BodyState::Ready,
            preview: String::new(),
            labels: Vec::new(),
            thread: id,
            parent: None,
            from: Addr::new("", ""),
            to: Vec::new(),
            cc: Vec::new(),
            bcc: Vec::new(),
            date,
            subject: String::new(),
            body: String::new(),
            html_body: None,
            unread: false,
            flagged: false,
            replied: false,
            html: false,
            deleted: false,
            attachments: Vec::new(),
            list: String::new(),
            reply_to: Vec::new(),
        }
    }

    pub fn is_mine(&self) -> bool {
        self.mine
    }

    /// First line of real content: no quotes, no greeting-only lines.
    pub fn snippet(&self) -> String {
        if self.body.is_empty() {
            return self.preview.clone();
        }
        snippet_of(&self.body)
    }

    /// Footnote links in the body: "[1] https://…" lines.
    pub fn footnotes(&self) -> HashMap<String, String> {
        self.body
            .lines()
            .filter_map(|l| {
                let l = l.trim();
                let rest = l.strip_prefix('[')?;
                let (n, url) = rest.split_once("] ")?;
                (n.chars().all(|c| c.is_ascii_digit()) && url.starts_with("http"))
                    .then(|| (n.to_string(), url.trim().to_string()))
            })
            .collect()
    }
}

pub fn human_size(n: u64) -> String {
    match n {
        0..=999 => format!("{n} B"),
        1_000..=999_999 => format!("{} KB", n / 1000),
        _ => format!("{:.1} MB", n as f64 / 1_000_000.0),
    }
}

/// First line of real content of a body: no quotes, no greeting-only lines.
pub fn snippet_of(body: &str) -> String {
    let mut out = String::new();
    for line in body.lines() {
        let t = line.trim();
        if t.is_empty() || t.starts_with('>') || t == "--" {
            continue;
        }
        // A picture's description, from HTML.
        if t.starts_with('[') && t.ends_with(']') && !t[1..].contains('[') {
            continue;
        }
        if t.starts_with("On ") && t.ends_with("wrote:") {
            continue;
        }
        if out.is_empty() && t.ends_with(',') && t.len() < 24 {
            continue; // "Hi both," and friends
        }
        if !out.is_empty() {
            out.push(' ');
        }
        out.push_str(t);
        if out.len() > 160 {
            break;
        }
    }
    out
}

/// Who you've written to or heard from, and you, for address completion.
#[derive(Clone, Debug)]
pub struct Contact {
    pub addr: Addr,
    pub count: usize,
    pub last: DateTime<Local>,
    /// An address of yours: offered after everybody else's.
    pub mine: bool,
}

pub enum When {
    /// Minutes before now.
    Ago(i64),
    /// Days before today, at hour:minute.
    Day(i64, u32, u32),
}

pub struct Store {
    pub accounts: Vec<Account>,
    pub folders: Vec<Folder>,
    pub messages: Vec<Message>,
    pub now: DateTime<Local>,
    /// Your messages nobody has answered, as of the last rebuild.
    pub waiting: HashSet<usize>,
}

impl Store {
    pub fn empty() -> Store {
        Store {
            accounts: Vec::new(),
            folders: Vec::new(),
            messages: Vec::new(),
            now: Local::now(),
            waiting: HashSet::new(),
        }
    }

    pub fn in_folder(&self, f: &Folder, m: &Message) -> bool {
        if m.deleted {
            return false;
        }
        match f.role {
            Role::AllInboxes => m.folder == Role::Inbox,
            Role::Unread => m.unread && matches!(m.folder, Role::Inbox | Role::Archive),
            Role::Flagged => m.flagged && !matches!(m.folder, Role::Trash | Role::Spam),
            Role::Waiting => self.waiting.contains(&m.id),
            Role::Label => {
                Some(m.account) == f.account
                    && m.labels.contains(&f.path)
                    && !matches!(m.folder, Role::Trash | Role::Spam)
            }
            Role::Folder => Some(m.account) == f.account && m.mailbox == f.path,
            Role::Outbox => m.folder == Role::Outbox,
            r => Some(m.account) == f.account && m.folder == r,
        }
    }

    pub fn unread_in(&self, f: &Folder) -> usize {
        self.messages.iter().filter(|m| m.unread && self.in_folder(f, m)).count()
    }

    pub fn is_muted(&self, f: &Folder) -> bool {
        f.account.is_some_and(|a| self.accounts[a].muted.iter().any(|p| f.is_at(p)))
    }

    /// Whether a message is in one of these muted folders. In the Inbox
    /// it's the Inbox that says, whatever its labels.
    fn hushed(&self, muted: &[&Folder], m: &Message) -> bool {
        muted.iter().any(|f| (f.role == Role::Inbox) == (m.folder == Role::Inbox) && self.in_folder(f, m))
    }

    /// The unread mail a folder makes known: none if it's muted, and a
    /// unified view leaves out what's in a muted one.
    pub fn unread_told(&self, f: &Folder) -> usize {
        if self.is_muted(f) {
            return 0;
        }
        let muted: Vec<&Folder> = match f.role.is_unified() {
            true => self.folders.iter().filter(|f| self.is_muted(f)).collect(),
            false => Vec::new(),
        };
        self.messages.iter().filter(|m| m.unread && self.in_folder(f, m) && !self.hushed(&muted, m)).count()
    }

    pub fn inbox_muted(&self, account: usize) -> bool {
        self.folder_of(account, Role::Inbox).is_some_and(|i| self.is_muted(&self.folders[i]))
    }

    pub fn total_in(&self, f: &Folder) -> usize {
        self.messages.iter().filter(|m| self.in_folder(f, m)).count()
    }

    pub fn folder_of(&self, account: usize, role: Role) -> Option<usize> {
        self.folders.iter().position(|f| f.account == Some(account) && f.role == role)
    }

    /// Whether this is an address of yours, in any account.
    pub fn is_me(&self, address: &str) -> bool {
        self.accounts.iter().any(|a| a.is_me(address))
    }

    /// Everything you can send from: each account's address, then its
    /// aliases.
    pub fn identities(&self) -> Vec<(usize, String)> {
        let all = self.accounts.iter().enumerate();
        all.flat_map(|(i, a)| {
            std::iter::once(a.address.clone()).chain(a.aliases.iter().map(|x| x.addr.addr.clone())).map(move |s| (i, s))
        })
        .collect()
    }

    /// The address of yours to answer a message from: the one it was sent
    /// from if it's yours, the one it came to, or the account's own.
    pub fn answers_as(&self, id: usize) -> String {
        let m = &self.messages[id];
        let a = &self.accounts[m.account];
        let mut seen = std::iter::once(&m.from).chain(&m.to).chain(&m.cc);
        a.from(seen.find(|x| a.is_me(&x.addr)).map_or("", |x| x.addr.as_str())).addr
    }

    /// What to call someone on a message. One of this account's own
    /// addresses goes by the name you gave it, then the one it was sent
    /// with.
    pub fn called(&self, account: usize, a: &Addr) -> String {
        let me = &self.accounts[account];
        let name = if me.is_me(&a.addr) { me.from(&a.addr).name } else { String::new() };
        if name.trim().is_empty() { a.short().to_string() } else { name }
    }

    /// Display a recipient list, by name.
    pub fn people(&self, account: usize, list: &[Addr]) -> String {
        list.iter().map(|a| self.called(account, a)).collect::<Vec<_>>().join(", ")
    }

    pub fn contacts(&self) -> Vec<Contact> {
        let mut mine: std::collections::HashSet<String> =
            self.identities().into_iter().map(|(_, a)| a.to_lowercase()).collect();
        let mut map: HashMap<String, Contact> = HashMap::new();
        for m in self.messages.iter().filter(|m| !m.deleted && m.folder != Role::Spam) {
            for a in std::iter::once(&m.from).chain(&m.to).chain(&m.cc) {
                let key = a.addr.to_lowercase();
                if key.is_empty() || mine.contains(&key) {
                    continue;
                }
                let c =
                    map.entry(key).or_insert_with(|| Contact { addr: a.clone(), count: 0, last: m.date, mine: false });
                c.count += 1;
                if m.date > c.last {
                    c.last = m.date;
                }
                if c.addr.name.is_empty() && !a.name.is_empty() {
                    c.addr.name = a.name.clone();
                }
            }
        }
        let mut all: Vec<Contact> = map.into_values().collect();
        for (i, address) in self.identities() {
            // Once each, though accounts may share one.
            if mine.remove(&address.to_lowercase()) && !address.is_empty() {
                let addr = self.accounts[i].from(&address);
                all.push(Contact { addr, count: 0, last: DateTime::default(), mine: true });
            }
        }
        all
    }

    /// Work out conversations from Message-ID, In-Reply-To and References.
    /// Demo mail (no Message-IDs) keeps the threads it was written with.
    pub fn rethread(&mut self) {
        let mut by_id: HashMap<&str, usize> = HashMap::new();
        for m in &self.messages {
            if !m.message_id.is_empty() && !m.deleted {
                by_id.entry(m.message_id.as_str()).or_insert(m.id);
            }
        }
        let parents: Vec<Option<usize>> = self
            .messages
            .iter()
            .map(|m| {
                if m.message_id.is_empty() && m.in_reply_to.is_empty() && m.references.is_empty() {
                    return m.parent;
                }
                let found = |r: &str| by_id.get(r).copied().filter(|&p| p != m.id);
                found(&m.in_reply_to).or_else(|| m.references.iter().rev().find_map(|r| found(r)))
            })
            .collect();
        let roots: Vec<usize> = (0..self.messages.len())
            .map(|i| {
                let mut at = i;
                for _ in 0..200 {
                    match parents[at] {
                        Some(p) if p != i => at = p,
                        _ => break,
                    }
                }
                at
            })
            .collect();
        for (i, m) in self.messages.iter_mut().enumerate() {
            if m.message_id.is_empty() && m.in_reply_to.is_empty() && m.references.is_empty() {
                continue;
            }
            m.parent = parents[i];
            m.thread = roots[i];
        }
    }

    /// What to call whoever sent a message. Yours go by your name, for the
    /// address they were sent from.
    pub fn sender(&self, m: &Message) -> String {
        let name = self.called(m.account, &m.from);
        if name.is_empty() && m.is_mine() { self.accounts[m.account].address.clone() } else { name }
    }

    pub fn next_thread(&self) -> usize {
        self.messages.iter().map(|m| m.thread).max().unwrap_or(0) + 1
    }

    pub fn demo() -> Store {
        let now = Local::now();
        let account = |name: &str, address: &str, hue: f32, sig: &str| Account {
            name: name.into(),
            address: address.into(),
            hue,
            signature: sig.to_string(),
            remote: false,
            from_name: DEMO_NAME.into(),
            aliases: Vec::new(),
            muted: Vec::new(),
        };
        let accounts = vec![
            account("iCloud", "you@icloud.example", 205.0, ""),
            account("Gmail", "you@gmail.example", 14.0, ""),
            account("Outlook", "you@outlook.example", 262.0, "Harbourworks · Operations"),
            account("Studio", "you@studio.example", 96.0, "Studio — type & identity"),
        ];
        let f = |account: Option<usize>, name: &str, role: Role| Folder {
            account,
            name: name.into(),
            role,
            path: name.into(),
        };
        let folders = vec![
            f(None, "All Inboxes", Role::AllInboxes),
            f(None, "Unread", Role::Unread),
            f(None, "Flagged", Role::Flagged),
            f(None, "Waiting", Role::Waiting),
            f(Some(0), "Inbox", Role::Inbox),
            f(Some(0), "Drafts", Role::Drafts),
            f(Some(0), "Sent", Role::Sent),
            f(Some(0), "Archive", Role::Archive),
            f(Some(0), "Trash", Role::Trash),
            f(Some(1), "Inbox", Role::Inbox),
            f(Some(1), "Drafts", Role::Drafts),
            f(Some(1), "Sent", Role::Sent),
            f(Some(1), "All Mail", Role::Archive),
            f(Some(1), "Spam", Role::Spam),
            f(Some(1), "Trash", Role::Trash),
            f(Some(1), "Travel", Role::Label),
            f(Some(1), "Receipts", Role::Label),
            f(Some(1), "Family", Role::Label),
            f(Some(2), "Inbox", Role::Inbox),
            f(Some(2), "Drafts", Role::Drafts),
            f(Some(2), "Sent", Role::Sent),
            f(Some(2), "Archive", Role::Archive),
            f(Some(2), "Trash", Role::Trash),
            f(Some(3), "Inbox", Role::Inbox),
            f(Some(3), "Drafts", Role::Drafts),
            f(Some(3), "Sent", Role::Sent),
            f(Some(3), "Archive", Role::Archive),
            f(Some(3), "Trash", Role::Trash),
        ];

        let mut b = Builder { now, msgs: Vec::new(), accounts: accounts.iter().map(|a| a.address.clone()).collect() };
        use Role::{Archive, Drafts, Inbox, Sent, Spam};
        use When::*;

        // ── iCloud · the allotment ─────────────────────────────────────────
        let ada = ("Ada Lindqvist", "ada@lindqvist.example");
        let a0 = b
            .add(0, Inbox, 0, None, ada, &[YOU], Day(2, 19, 4), "Saturday at the allotment?", ALLOTMENT_1)
            .replied()
            .id;
        let a1 =
            b.add(0, Sent, 0, Some(a0), YOU, &[ada], Day(2, 21, 17), "Re: Saturday at the allotment?", ALLOTMENT_2).id;
        b.add(0, Inbox, 0, Some(a1), ada, &[YOU], Ago(38), "Re: Saturday at the allotment?", ALLOTMENT_3).unread();
        // The first thing anyone sees: what this is, and how to start.
        b.add(
            0,
            Inbox,
            19,
            None,
            ("tuimail", "welcome@tuimail.invalid"),
            &[YOU],
            Ago(1),
            "Welcome to tuimail",
            WELCOME,
        )
        .unread();
        b.add(0, Drafts, 13, None, YOU, &[ada], Ago(92), "Notes for Saturday", DRAFT_NOTES);
        b.add(0, Inbox, 15, None, ada, &[YOU], Day(33, 17, 20), "Seed swap at the community hall", SEED_SWAP);

        // ── Gmail ─────────────────────────────────────────────────────────
        let rail = ("Northwind Rail", "bookings@northwind-rail.example");
        b.add(1, Inbox, 1, None, rail, &[YOU], Ago(131), "Your booking: Lisbon → Porto, Sun 3 Jan", "")
            .html(RAIL)
            .labels(&["Travel"])
            .attach(&[("ticket-NR4H2K.pdf", "82 KB")]);
        let slow = ("The Slow Letter", "hello@slowletter.example");
        b.add(1, Inbox, 2, None, slow, &[YOU], Day(1, 7, 2), "No. 48 — On keeping a commonplace book", "")
            .html(NEWSLETTER)
            .unread();
        let lena = ("Lena Bergström", "lena.b@mailbox.example");
        let l0 = b
            .add(1, Inbox, 6, None, lena, &[YOU], Day(1, 12, 30), "Mum's birthday — ideas?", BIRTHDAY_1)
            .labels(&["Family"])
            .replied()
            .id;
        let l1 = b.add(1, Sent, 6, Some(l0), YOU, &[lena], Day(1, 13, 5), "Re: Mum's birthday — ideas?", BIRTHDAY_2).id;
        b.add(1, Inbox, 6, Some(l1), lena, &[YOU], Ago(55), "Re: Mum's birthday — ideas?", BIRTHDAY_3)
            .labels(&["Family"])
            .unread();
        let lumen = ("Lumen Books", "orders@lumenbooks.example");
        b.add(1, Inbox, 7, None, lumen, &[YOU], Day(5, 11, 48), "Your receipt from Lumen Books", "")
            .html(RECEIPT)
            .labels(&["Receipts"]);
        let tomas = ("Tomás Ferreira", "tomas@ferreira.example");
        let p0 = b.add(1, Sent, 14, None, YOU, &[tomas], Day(4, 18, 2), "Porto — dinner recommendations?", PORTO_1).id;
        b.add(1, Inbox, 14, Some(p0), tomas, &[YOU], Day(4, 21, 40), "Re: Porto — dinner recommendations?", PORTO_2)
            .labels(&["Travel"]);
        let prize = ("Prize Desk", "winner@prize-desk.example");
        b.add(1, Spam, 12, None, prize, &[YOU], Day(1, 3, 12), "Congratulations!!! You have been selected", "")
            .html(SPAM);

        // ── Outlook · work ────────────────────────────────────────────────
        let priya = ("Priya Raman", "priya@harbourworks.example");
        let jonas = ("Jonas Weber", "jonas@harbourworks.example");
        let all_hands = ("Everyone at Harbourworks", "everyone@harbourworks.example");
        let q0 = b
            .add(2, Inbox, 3, None, priya, &[YOU, jonas], Day(3, 10, 15), "Q1 plan — draft v3", PLAN_1)
            .attach(&[("q1-plan-v3.pdf", "1.2 MB")])
            .id;
        let q1 = b
            .add(2, Inbox, 3, Some(q0), jonas, &[priya, YOU], Day(2, 9, 2), "Re: Q1 plan — draft v3", PLAN_2)
            .replied()
            .id;
        let q2 = b.add(2, Sent, 3, Some(q1), YOU, &[priya, jonas], Day(1, 16, 40), "Re: Q1 plan — draft v3", PLAN_3).id;
        b.add(2, Inbox, 3, Some(q2), priya, &[YOU, jonas], Ago(262), "Re: Q1 plan — draft v3", PLAN_4)
            .unread()
            .flagged();
        b.add(2, Inbox, 11, None, jonas, &[all_hands], Day(9, 13, 0), "Lunch & learn: Rust in production", LUNCH);
        b.add(2, Inbox, 18, None, priya, &[YOU, jonas], Ago(95), "Invitation: Q1 plan review", INVITE)
            .attach(&[("invite.ics", "3 KB")]);
        let people = ("Harbourworks People Team", "people@harbourworks.example");
        b.add(2, Inbox, 16, None, people, &[all_hands], Day(26, 9, 15), "Holiday schedule for December", HOLIDAYS);

        // ── iCloud · friends ──────────────────────────────────────────────
        b.add(0, Inbox, 5, None, tomas, &[YOU], Day(1, 20, 11), "Photos from the coast", PHOTOS).unread().attach(&[
            ("praia-01.jpg", "3.1 MB"),
            ("praia-02.jpg", "2.8 MB"),
            ("pao-da-mare.jpg", "2.4 MB"),
        ]);
        let oskar = ("Oskar Nyberg", "oskar@nyberg.example");
        b.add(0, Inbox, 8, None, oskar, &[YOU], Day(6, 22, 3), "Re: Keyboard build log", KEYBOARD);
        let library = ("City Library", "noreply@library.example");
        b.add(0, Archive, 17, None, library, &[YOU], Day(28, 10, 0), "Your loans are due on Friday", LIBRARY);

        // ── Studio · generic IMAP ─────────────────────────────────────────
        let mei = ("Mei Chen", "mei@chen-type.example");
        b.add(3, Inbox, 9, None, mei, &[YOU], Day(12, 9, 30), "Proofs: specimen poster, round 2", PROOFS)
            .flagged()
            .attach(&[("specimen-proof-r2.pdf", "4.6 MB")]);
        b.add(3, Inbox, 4, None, mei, &[YOU], Day(3, 14, 22), "Invoice 2026-118 — specimen poster", INVOICE)
            .replied()
            .attach(&[("invoice-2026-118.pdf", "64 KB")]);
        let rafael = ("Rafael Okafor", "rafael@okafor-studio.example");
        let r0 =
            b.add(3, Inbox, 10, None, rafael, &[YOU], Day(2, 15, 3), "Logo feedback, round 2", LOGO_1).replied().id;
        b.add(3, Sent, 10, Some(r0), YOU, &[rafael], Day(2, 17, 40), "Re: Logo feedback, round 2", LOGO_2);

        Store { accounts, folders, messages: b.msgs, now, waiting: HashSet::new() }
    }
}

/// Stands for "this account's own address" in the demo data.
const YOU: (&str, &str) = (DEMO_NAME, "");

/// Whose mail the demo is.
const DEMO_NAME: &str = "Sam Rivera";

struct Builder {
    now: DateTime<Local>,
    msgs: Vec<Message>,
    accounts: Vec<String>,
}

impl Builder {
    fn at(&self, w: When) -> DateTime<Local> {
        match w {
            When::Ago(m) => self.now - Duration::minutes(m),
            When::Day(d, h, mi) => {
                let fallback = self.now - Duration::days(d);
                let date = fallback.date_naive();
                let t = NaiveTime::from_hms_opt(h, mi, 0).unwrap_or_default();
                Local.from_local_datetime(&date.and_time(t)).earliest().unwrap_or(fallback)
            }
        }
    }

    fn addr(&self, account: usize, (name, addr): (&str, &str)) -> Addr {
        if addr.is_empty() { Addr::new(name, &self.accounts[account]) } else { Addr::new(name, addr) }
    }

    #[allow(clippy::too_many_arguments)]
    fn add(
        &mut self,
        account: usize,
        folder: Role,
        thread: usize,
        parent: Option<usize>,
        from: (&str, &str),
        to: &[(&str, &str)],
        when: When,
        subject: &str,
        body: &str,
    ) -> &mut Message {
        let id = self.msgs.len();
        let date = self.at(when);
        let from = self.addr(account, from);
        let to = to.iter().map(|a| self.addr(account, *a)).collect();
        let mut m = Message::blank(id, account, folder, date);
        m.thread = thread;
        m.parent = parent;
        m.mine = from.addr == self.accounts[account];
        m.from = from;
        m.to = to;
        m.subject = subject.to_string();
        m.body = body.to_string();
        self.msgs.push(m);
        self.msgs.last_mut().expect("just pushed")
    }
}

const ALLOTMENT_1: &str = "Hi!

The forecast finally looks kind to us — dry from Friday night, about 9° by late morning. Shall we finally tackle the raised beds on Saturday?

I can bring the spare spade, twine and a flask of something hot. If you still have the seed potatoes from the market, bring those and we'll chit them in the shed.

Around 10? I'll be there from half nine either way.

Ada";

const ALLOTMENT_2: &str = "Ten is perfect. I have the potatoes, and a bag of broad beans that need to go in before they sprout in the cupboard.

I'll bring lunch — soup and the good bread.

> Shall we finally tackle the raised beds on Saturday?

Yes. Finally.";

const ALLOTMENT_3: &str = "Soup AND the good bread. You're on.

One small thing: the gate code changed last week, it's now 4471. They put a note on the noticeboard, but nobody reads the noticeboard.

See you at ten.

> Ten is perfect. I have the potatoes, and a bag of broad beans that need to go in before they sprout in the cupboard.
>
> > Shall we finally tackle the raised beds on Saturday?

Ada";

const DRAFT_NOTES: &str = "Things to bring:

  - potatoes (in the hallway, don't forget them)
  - broad beans
  - soup, bread, two mugs
  - gloves — the good ones";

const SEED_SWAP: &str = "There's a seed swap at the community hall on the first Sunday of next month, 11 till 2.

I'm bringing far too many sunflower heads. You should bring the purple beans — people will fight over them.

Ada";

const RAIL: &str = r#"<!DOCTYPE html><html><head><meta charset="utf-8"><title>Booking confirmed</title>
<style>.preheader { display:none !important; } a.button { color:#fff; }</style></head>
<body style="margin:0;background:#f2efe9;font-family:Helvetica,Arial,sans-serif">
<div class="preheader">Your ticket for Sunday is inside. Have a good trip!&zwnj;&nbsp;&zwnj;&nbsp;&zwnj;&nbsp;</div>
<table role="presentation" width="100%" cellpadding="0" cellspacing="0"><tr><td align="center">
<table role="presentation" width="600" style="background:#ffffff">
<tr><td style="padding:24px"><img src="https://northwind-rail.example/img/logo.png" width="180" height="44" alt="Northwind Rail"></td></tr>
<tr><td style="padding:0 24px">
<h1 style="font-size:26px;color:#1a5c4a">Booking confirmed</h1>
<p>Reference <strong>NR4H2K</strong> &middot; 1 adult</p>
<table cellpadding="6" style="border-collapse:collapse">
<thead><tr><th align="left">Sun 3 Jan</th><th align="left">Station</th></tr></thead>
<tr><td>08:39</td><td>Lisboa Santa Apolónia</td></tr>
<tr><td>11:37</td><td>Porto Campanhã</td></tr>
</table>
<p>Coach 4 &middot; Seat 41 (window, quiet zone)</p>
<p>Your ticket is attached as a PDF. You can also <a href="https://northwind-rail.example/t/NR4H2K">show it on your phone</a>.</p>
<table role="presentation"><tr><td style="background:#1a5c4a;border-radius:4px;padding:12px 22px">
<a class="button" href="https://northwind-rail.example/manage">Change or cancel</a></td></tr></table>
<p style="font-size:12px;color:#8a8a8a">Changes are possible until 07:39 on the day of travel.</p>
</td></tr></table></td></tr></table>
<img src="https://northwind-rail.example/o.gif?u=8812" width="1" height="1" alt="">
</body></html>"#;

const NEWSLETTER: &str = r#"<!DOCTYPE html><html><head><meta charset="utf-8">
<style>@media (max-width:600px){ .wide { display:none } } .hide { display:none }</style></head>
<body style="background:#fbf8f2">
<span class="hide">Three people who still keep one, and an index that lasts a decade.</span>
<table role="presentation" width="100%"><tr><td align="center">
<table role="presentation" width="580">
<tr><td style="font-size:11px;letter-spacing:3px;text-transform:uppercase">The Slow Letter &middot; No. 48</td></tr>
<tr><td><img src="cid:commonplace@slowletter.example" width="580" height="300" alt="An open notebook beside a window"></td></tr>
<tr><td>
<h1>On keeping a commonplace book</h1>
<p>For most of the seventeenth century, educated readers kept a notebook of passages worth remembering, sorted under headings like <em>Friendship</em>, <em>Weather</em> and <em>Patience</em>. They called it a commonplace book, and it was less a diary than a garden: things planted on purpose, revisited, cut back.</p>
<blockquote>“Whatever I have read, I have made my own.” — from a reader’s notebook, 1652</blockquote>
<p>This week: three people who still keep one, <a href="https://slowletter.example/48/index">the index system</a> that makes one useful after a decade, and why the best notebooks are the ones with ugly handwriting.</p>
<h2>In this issue</h2>
<ul>
<li><strong>Reading</strong> &mdash; <a href="https://slowletter.example/48/paper-index">The case for a paper index</a></li>
<li><strong>Listening</strong> &mdash; <a href="https://slowletter.example/48/marginalia">An hour on marginalia</a></li>
<li><strong>Making</strong> &mdash; <a href="https://slowletter.example/48/binding">Bind your own notebook in an afternoon</a></li>
</ul>
<p>Until next Thursday,<br>Inès</p>
</td></tr>
<tr><td><hr></td></tr>
<tr><td><table role="presentation"><tr>
<td><a href="https://slowletter.example/archive">Archive</a></td>
<td><a href="https://slowletter.example/share/48">Forward to a friend</a></td>
<td><a href="https://slowletter.example/u/7f3a">Unsubscribe</a></td>
</tr></table></td></tr>
<tr><td style="font-size:11px;color:#999">You’re receiving this because you subscribed at slowletter.example.</td></tr>
</table></td></tr></table></body></html>"#;

const BIRTHDAY_1: &str = "Okay, it's three weeks away and I have nothing.

Last year was the scarf (a hit), the year before was the pottery class (she still talks about it). I'm thinking another experience rather than a thing?

Ideas welcome. Strange ideas especially welcome.

L x";

const BIRTHDAY_2: &str = "What about the botanical drawing workshop at the glasshouse? Saturday mornings, small group, and she's been sketching that orchid for months.

I can book it if you sort the card.";

const BIRTHDAY_3: &str = "YES. That's perfect. Book it, I'll do the card and the cake.

> I can book it if you sort the card.

Deal. Text me the date once it's booked.

L x";

const RECEIPT: &str = r#"<!DOCTYPE html><html><head><meta charset="utf-8"></head><body>
<div style="display:none;max-height:0;overflow:hidden">Order 58-1173 · 2 books · 27.49</div>
<table role="presentation" width="100%"><tr><td>
<img src="https://lumenbooks.example/logo.png" width="120" height="36" alt="Lumen Books">
<h2>Thanks for your order!</h2>
<p>Order <b>58-1173</b> &middot; paid by card ending 4421</p>
<table cellpadding="4">
<tr><th align="left">Book</th><th>Qty</th><th align="right">Price</th></tr>
<tr><td><i>The Rings of Saturn</i></td><td>1</td><td align="right">14.99</td></tr>
<tr><td><i>A Field Guide to Getting Lost</i></td><td>1</td><td align="right">12.50</td></tr>
<tr><td>Shipping</td><td></td><td align="right">0.00</td></tr>
<tr><td><b>Total</b></td><td></td><td align="right"><b>27.49</b></td></tr>
</table>
<p>We’ll <a href="https://lumenbooks.example/orders/58-1173">let you know when it ships</a>.</p>
</td></tr></table></body></html>"#;

const PORTO_1: &str = "We're in Porto for two nights in early January. Where should we eat? Somewhere you'd actually go, not somewhere from a list.";

const PORTO_2: &str = "Two places, both near the river:

  · Casa Aurora — tiny, eight tables, book ahead. Get whatever the fish is.
  · Taberna do Largo — no bookings, go early, order the octopus.

And have one coffee standing at the counter somewhere. It's the law.

> Somewhere you'd actually go, not somewhere from a list.

These are the ones I'd go to.

T.";

const SPAM: &str = r#"<html><body><p><b>Dear valued winner,</b></p>
<p>Claim your reward now by confirming your details at the link below. Offer expires in 24 hours!!!</p>
<p><a href="https://claim-reward.example/x?id=99">www.yourbank.example/secure</a></p></body></html>"#;

const PLAN_1: &str = "Hi both,

Attached is v3 of the Q1 plan. Main changes since Monday:

  1. The migration moves to February so it doesn't collide with the audit.
  2. We drop the second onboarding experiment; the first one needs a clean read before we change anything else.
  3. Budget for the contractor is now explicit (section 4).

Could you each send comments by Thursday? I'd like to share it with the wider team on Friday morning.

Thanks,
Priya

--
Priya Raman · Head of Operations
Harbourworks";

const PLAN_2: &str = "Looks good overall. Two notes:

  - February is fine for the migration, but we need the freeze window written down, otherwise it'll quietly turn into March.
  - Section 4: can we name a fallback if the contractor isn't available?

> Could you each send comments by Thursday?

Done :)

Jonas";

const PLAN_3: &str = "+1 to Jonas on the freeze window. I'd suggest 9–20 Feb, and I'm happy to own the comms for it.

Otherwise this reads really well. Thanks for pulling it together, Priya.";

const WELCOME: &str = "Welcome! This is a demo mailbox: four made-up accounts with a few weeks of mail, so you can try everything before connecting your own. Nothing here leaves your computer.

A few keys to start with:

    Ctrl+K   everything tuimail does, by name
    ↑ ↓      move · Enter opens · Esc goes back · Tab changes pane
    Ctrl+N   write a message (Markdown becomes HTML as it's sent)
    Ctrl+R   reply · Ctrl+F forward · Ctrl+E archive · Delete to Trash
    Ctrl+Z   undo whatever you just did
    Ctrl+T   threads on and off
    F1       every key · F2 the next look

To search, Ctrl+K and type: from:ada has:attachment \"good bread\". Shift+arrows or Ctrl+click pick several messages at once.

When you're ready, Ctrl+K › Add account… connects Gmail, iCloud, Outlook.com or any IMAP server. The demo goes away once an account is set up; your settings are in ~/.config/tuimail/config.toml.

Enjoy the calm.";

const INVITE: &str = "Q1 plan review

Let's go through v3 together before it goes to the board, with the freeze window decided.

Priya";

const PLAN_4: &str =
    "Perfect — I've put 9–20 Feb in as the freeze window and named Studio North as the contractor fallback.

v4 goes out Friday at 10. If anything's still bothering you, tell me before then and I'll fold it in.

> I'd suggest 9–20 Feb, and I'm happy to own the comms for it.

Yes please. Draft something short and I'll attach it.

Priya

--
Priya Raman · Head of Operations
Harbourworks";

const LUNCH: &str = "Next Wednesday at 12:30 in the big room (and on video for anyone remote).

Malin is going to walk through how her team replaced the old import service — what went well, what didn't, and the one thing she'd do differently.

Pizza is on the house. Vegetarian and vegan options this time, I promise.

Jonas";

const HOLIDAYS: &str = "Hello everyone,

The office closes at 15:00 on the 23rd and reopens on the 2nd. Support rota is in the shared calendar; swap shifts with each other directly and let us know.

Have a restful break.

People Team";

const PHOTOS: &str = "A few from Sunday. The light did that thing around four o'clock where everything goes gold and then, ten minutes later, blue.

The third one is the bakery we couldn't find the name of. It's called Pão da Maré. We're going back.

T.";

const KEYBOARD: &str = "Update: the plate arrived, the switches did not. Apparently they're 'in customs', which I'm choosing to believe is a nice room with a sofa.

In the meantime I lubed the stabilisers, which took two hours and one small injury.

> did you end up going with the brass plate?

Brass. It weighs as much as a small dog. No regrets.

Oskar";

const LIBRARY: &str = "Two of your loans are due back on Friday:

    The Overstory
    Braiding Sweetgrass

Renew online or at any branch [1].

[1] https://library.example/account";

const PROOFS: &str = "Round two proofs attached. I tightened the tracking on the display line and swapped the italic sample for the longer paragraph you suggested.

The paper stock sample should reach you on Wednesday — the warm white, 170 gsm.

Mei";

const INVOICE: &str = "Hello,

Please find attached the invoice for the specimen poster (two rounds of revisions, print-ready files delivered on the 9th).

Payment within 30 days to the account on the invoice. Thanks again — this was a lovely one to work on.

Warmly,
Mei";

const LOGO_1: &str = "Hi,

Round two looks much stronger. The client loves the second mark, though they asked whether the counter in the 'a' could open up a touch at small sizes.

Could we see it at 16 px and 24 px before Friday?

Rafael";

const LOGO_2: &str = "Good catch — it does close up below 20 px. I'll open the counter and send a sheet with 16, 24 and 32 px tomorrow morning.";
