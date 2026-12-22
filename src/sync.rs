//! Background sync. Each account gets its own thread, async runtime, IMAP
//! connection and cache handle. The UI sends [`Op`]s and reads [`Event`]s;
//! the worker keeps the cache in step with the server, which is always the
//! source of truth: other mail apps keep working alongside this one.

use std::collections::{HashMap, HashSet, VecDeque};
use std::path::PathBuf;
use std::sync::mpsc::Sender;
use std::time::{Duration, Instant};

use async_imap::extensions::idle::IdleResponse;
use async_imap::types::{Fetch, Flag, Mailbox, NameAttribute};
use futures::TryStreamExt;
use imap_proto::rfc4315::UidSetMember;
use imap_proto::{MailboxDatum, Response, ResponseCode, SectionPath, Status};
use tokio::sync::mpsc::{UnboundedReceiver, UnboundedSender, unbounded_channel};

use crate::account::{Account, Login};
use crate::cache::{Cache, FolderRow, MessageRow, Wanted, role_name};
use crate::data::{Addr, Role};
use crate::flowed::Flow;
use crate::folders::{Counted, Job, path_for};
use crate::mend::Mended;
use crate::mime;
use crate::smtp::{self, SendError};

/// What a session runs over: TLS, or a test's stand-in.
trait Wire: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin + Send + std::fmt::Debug {}
impl<T: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin + Send + std::fmt::Debug> Wire for T {}

type Session = async_imap::Session<Mended<Box<dyn Wire>>>;

/// What the UI asks a worker to do.
#[derive(Debug)]
pub enum Op {
    /// Look for new mail everywhere now.
    Refresh,
    /// The computer slept: see if the connection lived, and catch up.
    Wake,
    /// Fetch a message's body because someone is reading it.
    Body(i64),
    /// Fetch every header of a message, to show them.
    Headers(i64),
    /// Find the messages with all these words, in Trash and Spam too if
    /// `bins`. `left` is the folders still to look in, once it's begun.
    Search {
        id: u64,
        words: Vec<String>,
        bins: bool,
        left: Option<Vec<String>>,
    },
    /// Fetch an attachment into `dest`.
    Attachment {
        key: i64,
        section: String,
        dest: PathBuf,
        purpose: Purpose,
    },
    /// Make, rename, delete or empty a folder.
    Folder(Job),
    /// Change flags, folder or labels; or delete for good.
    Change(Change),
    /// Store a draft on the server, replacing an older copy.
    Draft {
        raw: Vec<u8>,
        replace: Option<i64>,
    },
    /// Put a message that went out in Sent, unless the server already did.
    FileSent {
        id: String,
        raw: Vec<u8>,
        message_id: String,
    },
    Stop,
}

/// Why an attachment is being fetched.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Purpose {
    /// Open it with its app.
    Open,
    /// Save it in Downloads.
    Save,
    /// Keep it for a message being written (a forward or a draft).
    Keep,
    /// A picture to show in the message.
    Show,
    /// The whole message, to decrypt or check its signature.
    Pgp,
    /// A calendar invitation, to show what it's for.
    Invite,
}

/// A message for the account's SMTP server.
#[derive(Debug)]
pub struct SendJob {
    pub id: String,
    pub env: smtp::Envelope,
    pub data: Vec<u8>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(default)]
pub struct Change {
    /// Where the cache keeps it until the server has it; 0 if it doesn't.
    #[serde(skip)]
    pub id: i64,
    /// Not to be made together with others: that was tried.
    #[serde(skip)]
    pub alone: bool,
    pub key: i64,
    pub seen: Option<bool>,
    pub flagged: Option<bool>,
    pub answered: Option<bool>,
    /// Move to the folder with this role…
    pub role: Option<Role>,
    /// …or, for `Role::Folder`, to this mailbox.
    pub mailbox: Option<String>,
    pub add_labels: Vec<String>,
    pub remove_labels: Vec<String>,
    pub expunge: bool,
}

impl Change {
    pub fn is_empty(&self) -> bool {
        *self == Change { key: self.key, id: self.id, alone: self.alone, ..Default::default() }
    }

    /// The same thing done to another message, so both can go at once.
    fn goes_with(&self, o: &Change) -> bool {
        let what = |c: &Change| Change { key: 0, id: 0, ..c.clone() };
        !self.alone && !o.alone && what(self) == what(o)
    }

    /// Flags to add and to take away.
    fn flags(&self) -> (Vec<&'static str>, Vec<&'static str>) {
        let all = [(self.seen, "\\Seen"), (self.flagged, "\\Flagged"), (self.answered, "\\Answered")];
        let want = |v: bool| all.iter().filter(|(w, _)| *w == Some(v)).map(|(_, f)| *f).collect();
        (want(true), want(false))
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum State {
    Connecting,
    Syncing {
        folder: String,
        done: usize,
        total: usize,
    },
    Idle,
    Offline(String),
    /// The server turned the password down; we wait for a new one.
    Refused(String),
}

/// What a worker tells the UI. `account` is the account's index.
#[derive(Debug)]
pub enum Event {
    /// A message's List-Unsubscribe, found after its row was made.
    List {
        key: i64,
        list: String,
    },
    /// Where messages want replies, found after their rows were made.
    ReplyTo {
        found: Vec<(i64, Vec<Addr>)>,
    },
    /// Someone's Autocrypt header, in mail that just arrived.
    Autocrypt {
        from: String,
        value: String,
        date: i64,
    },
    State {
        account: usize,
        state: State,
    },
    Folders {
        account: usize,
        folders: Vec<FolderRow>,
    },
    /// A folder has another path on the server; its mail is the same.
    Renamed {
        account: usize,
        from: String,
        to: String,
    },
    /// A folder was deleted here, rather than by another app.
    Deleted {
        account: usize,
        path: String,
    },
    /// What's in a folder, for `Job::Count`.
    Counted {
        account: usize,
        path: String,
        result: Result<Counted, String>,
    },
    /// Any other `Job` is over: what was done, or why it wasn't.
    FolderDone {
        account: usize,
        result: Result<String, String>,
    },
    /// New or changed messages, as the cache now holds them.
    Rows {
        account: usize,
        rows: Vec<MessageRow>,
    },
    Removed {
        keys: Vec<i64>,
    },
    /// Bodies now in the cache (from backfill, or joined up because they
    /// flow), with their previews.
    Cached {
        previews: Vec<(i64, String)>,
    },
    Body {
        key: i64,
        body: String,
        html: Option<String>,
    },
    BodyFailed {
        key: i64,
        error: String,
    },
    /// Messages here with the words of `Op::Search`, from one more folder;
    /// `done` once there are no others.
    Found {
        account: usize,
        id: u64,
        keys: Vec<i64>,
        done: bool,
        error: Option<String>,
    },
    /// A message's whole header block, as it was sent.
    Headers {
        key: i64,
        result: Result<String, String>,
    },
    Attachment {
        key: i64,
        section: String,
        result: Result<PathBuf, String>,
        purpose: Purpose,
    },
    /// An outbox message went to the SMTP server (or didn't).
    Sent {
        account: usize,
        id: String,
        result: Result<(), SendError>,
    },
    /// A sent message's copy is in Sent (or couldn't be put there).
    Filed {
        id: String,
        error: Option<String>,
    },
    /// A change went through (or didn't); `row` is the message as it now is.
    Applied {
        account: usize,
        key: i64,
        row: Option<Box<MessageRow>>,
        error: Option<String>,
    },
    NewMail {
        account: usize,
        count: usize,
        latest: String,
    },
    Problem {
        account: usize,
        text: String,
    },
}

pub struct Handle {
    pub ops: UnboundedSender<Op>,
    /// Messages to send; dropping it lets the sender finish and stop.
    pub mail: Option<UnboundedSender<SendJob>>,
    pub thread: Option<std::thread::JoinHandle<()>>,
}

impl Handle {
    pub fn send(&self, op: Op) {
        let _ = self.ops.send(op);
    }

    pub fn send_mail(&self, job: SendJob) -> bool {
        self.mail.as_ref().is_some_and(|m| m.send(job).is_ok())
    }
}

impl Drop for Handle {
    fn drop(&mut self) {
        let _ = self.ops.send(Op::Stop);
    }
}

/// What an account signs in with: a password, or a Microsoft sign-in that
/// hands out short-lived tokens.
#[derive(Clone)]
pub enum Secret {
    Password(String),
    Microsoft(std::sync::Arc<crate::oauth::Session>),
}

impl Secret {
    /// What to sign in with on the next connection.
    async fn login(&self) -> Result<Login, Fail> {
        match self {
            Secret::Password(p) => Ok(Login::Password(p.clone())),
            Secret::Microsoft(s) => match s.access().await {
                Ok(token) => Ok(Login::Bearer(token)),
                Err(crate::oauth::Trouble::Revoked(why)) => {
                    Err(Fail::Refused(format!("Microsoft wants you to sign in again ({why}) · Ctrl+K › Sign in again")))
                }
                Err(crate::oauth::Trouble::Net(why)) => Err(Fail::Net(why)),
            },
        }
    }

    /// The server turned the token down; true if a fresh one is worth a try.
    async fn stale(&self) -> bool {
        match self {
            Secret::Password(_) => false,
            Secret::Microsoft(s) => {
                s.forget().await;
                true
            }
        }
    }
}

pub const SYNC_STACK: usize = 256 << 20;

/// A connection that died while the computer slept: made again at once.
const LOST_TO_SLEEP: &str = "the connection didn't survive the sleep";

/// Start syncing an account. The password was read before this (keychain
/// access stays off the async runtime).
pub fn spawn(index: usize, account: Account, secret: Secret, events: Sender<Event>) -> Handle {
    let (tx, rx) = unbounded_channel();
    let (mail_tx, mail_rx) = unbounded_channel();
    let thread = std::thread::Builder::new()
        .name(format!("sync-{}", account.address))
        // Parsing a BODYSTRUCTURE recurses once per level of nesting, and a
        // sender chooses the nesting: room for far more than any server
        // passes on. Only the pages used are ever memory.
        .stack_size(SYNC_STACK)
        .spawn(move || {
            let rt = match tokio::runtime::Builder::new_current_thread().enable_all().build() {
                Ok(rt) => rt,
                Err(e) => {
                    let _ = events.send(Event::State { account: index, state: State::Offline(e.to_string()) });
                    return;
                }
            };
            let cache = match Cache::open_default() {
                Ok(c) => c,
                Err(e) => {
                    let _ = events.send(Event::State { account: index, state: State::Offline(e) });
                    return;
                }
            };
            let sender = outgoing(index, account.clone(), secret.clone(), mail_rx, events.clone());
            let mut w = Worker::new(index, account, secret, cache, events, rx);
            rt.block_on(async move {
                // Sending runs beside syncing, so a slow upload never holds
                // up new mail, and an offline IMAP server doesn't stop SMTP.
                let sender = tokio::spawn(sender);
                w.run().await;
                let _ = tokio::time::timeout(Duration::from_secs(30), sender).await;
            });
        })
        .ok();
    Handle { ops: tx, mail: Some(mail_tx), thread }
}

/// Send each message as it comes, one connection each.
async fn outgoing(
    index: usize,
    account: Account,
    secret: Secret,
    mut jobs: UnboundedReceiver<SendJob>,
    events: Sender<Event>,
) {
    while let Some(job) = jobs.recv().await {
        let mut result = send_with(&account, &secret, &job).await;
        // An expired token gets one fresh try.
        if matches!(result, Err(SendError::Auth(_))) && secret.stale().await {
            result = send_with(&account, &secret, &job).await;
        }
        match &result {
            Ok(()) => crate::note!("account {index}: sent a message ({} bytes)", job.data.len()),
            Err(e) => crate::note!("account {index}: sending failed: {}", crate::log::scrub(e.text())),
        }
        if events.send(Event::Sent { account: index, id: job.id, result }).is_err() {
            return;
        }
    }
}

async fn send_with(account: &Account, secret: &Secret, job: &SendJob) -> Result<(), SendError> {
    match secret.login().await {
        Ok(how) => smtp::send(account, &how, &job.env, &job.data).await,
        Err(Fail::Refused(why)) => Err(SendError::Auth(why)),
        Err(f) => Err(SendError::Later(f.text())),
    }
}

/// Try logging in, for the Add account window. Blocks.
pub fn test_login(account: &Account, how: &Login) -> Result<(), String> {
    let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().map_err(|e| e.to_string())?;
    rt.block_on(check_login(account, how))
}

/// Sign in to both servers and out again.
pub async fn check_login(account: &Account, how: &Login) -> Result<(), String> {
    let mut s = connect(account, how).await.map_err(|f| f.text())?;
    let _ = s.logout().await;
    smtp::check(account, how)
        .await
        .map_err(|e| format!("Reading works, but sending through {} doesn't: {}", account.smtp_host, e.text()))
}

/// SASL XOAUTH2 for IMAP: the token first; an empty answer to the
/// details a refusal brings.
struct Xoauth2(Option<String>);

impl async_imap::Authenticator for Xoauth2 {
    type Response = String;
    fn process(&mut self, _challenge: &[u8]) -> String {
        self.0.take().unwrap_or_default()
    }
}

#[derive(Debug)]
enum Fail {
    /// The connection is no good any more.
    Net(String),
    /// The server won't do this one thing; the connection is fine.
    No(String),
    Refused(String),
    Stop,
}

impl Fail {
    fn text(self) -> String {
        match self {
            Fail::Net(s) | Fail::No(s) | Fail::Refused(s) => s,
            Fail::Stop => "stopped".into(),
        }
    }
}

impl From<async_imap::error::Error> for Fail {
    fn from(e: async_imap::error::Error) -> Self {
        match e {
            async_imap::error::Error::No(_) | async_imap::error::Error::Bad(_) => Fail::No(said(&e)),
            _ => Fail::Net(said(&e)),
        }
    }
}

/// An error in words. The library quotes the answer it couldn't read, which
/// can be someone's mail: that never goes to the screen or the log.
fn said(e: &async_imap::error::Error) -> String {
    use async_imap::error::Error;
    const UNREADABLE: &str = "the server sent something tuimail can't read";
    match e {
        Error::Io(e) => {
            let text = e.to_string();
            if text.contains("during parsing of") { UNREADABLE.into() } else { text }
        }
        Error::Parse(_) => UNREADABLE.into(),
        e => e.to_string(),
    }
}

impl From<std::io::Error> for Fail {
    fn from(e: std::io::Error) -> Self {
        Fail::Net(e.to_string())
    }
}

impl From<rusqlite::Error> for Fail {
    fn from(e: rusqlite::Error) -> Self {
        Fail::Net(format!("cache: {e}"))
    }
}

async fn connect(account: &Account, how: &Login) -> Result<Session, Fail> {
    let tcp = crate::net::tcp(&account.host, account.port).await.map_err(Fail::Net)?;
    let tcp = if account.starttls() {
        let mut plain = async_imap::Client::new(tcp);
        plain.read_response().await?.ok_or(Fail::Net("no greeting".into()))?;
        plain
            .run_command_and_check_ok("STARTTLS", None)
            .await
            .map_err(|e| Fail::Net(format!("STARTTLS: {}", said(&e))))?;
        plain.into_inner()
    } else {
        tcp
    };
    let tls = crate::net::tls(tcp, &account.host, account.ca_file.as_deref()).await.map_err(Fail::Net)?;
    let wire: Box<dyn Wire> = Box::new(tls);
    let mut client = async_imap::Client::new(Mended::new(wire));
    if !account.starttls() {
        client.read_response().await?.ok_or(Fail::Net("no greeting".into()))?;
    }
    let signed = match how {
        Login::Password(password) => client.login(&account.username, password).await,
        Login::Bearer(token) => {
            let sasl = Xoauth2(Some(crate::oauth::xoauth2(&account.username, token)));
            match client.authenticate("XOAUTH2", sasl).await {
                Err((async_imap::error::Error::No(m) | async_imap::error::Error::Bad(m), _)) => {
                    return Err(Fail::Refused(format!(
                        "{} turned the Microsoft sign-in down ({}) · Ctrl+K › Sign in again",
                        account.host,
                        m.trim()
                    )));
                }
                other => other,
            }
        }
    };
    match signed {
        Ok(s) => Ok(s),
        Err((async_imap::error::Error::No(m) | async_imap::error::Error::Bad(m), _)) => Err(Fail::Refused(format!(
            "{} refused the password ({}) · Ctrl+K › Add account… to enter it again",
            account.host,
            m.trim()
        ))),
        Err((e, _)) => Err(e.into()),
    }
}

fn quote(s: &str) -> String {
    format!("\"{}\"", s.replace('\\', "\\\\").replace('"', "\\\""))
}

/// What to ask a server for messages with all these words.
fn search_for(words: &[String], gmail: bool) -> String {
    let plain = |w: &String| w.replace(|c: char| c.is_control() || c == '"', " ");
    let what = if gmail {
        // Gmail's own index, quicker than reading everything; the quotes
        // keep a word from being one of its operators.
        let all: Vec<String> = words.iter().map(|w| format!("\"{}\"", plain(w))).collect();
        format!("X-GM-RAW {}", quote(&all.join(" ")))
    } else {
        words.iter().map(|w| format!("TEXT {}", quote(&plain(w)))).collect::<Vec<_>>().join(" ")
    };
    if what.is_ascii() { what } else { format!("CHARSET UTF-8 {what}") }
}

/// The list's line for a message: the start of its text.
fn preview_of(body: &str) -> String {
    let mut preview = crate::data::snippet_of(body);
    if preview.len() > 240 {
        let cut = (0..=240).rev().find(|i| preview.is_char_boundary(*i)).unwrap_or(0);
        preview.truncate(cut);
    }
    preview
}

/// The same parts, the plain text's flow now known.
fn with_flow(parts: &[mime::Part], flow: Flow) -> Vec<mime::Part> {
    parts.iter().map(|p| if p.kind == 'p' { mime::Part { flow, ..p.clone() } } else { p.clone() }).collect()
}

/// "1,3,5:9" from a list of UIDs.
pub fn uid_set(uids: &[u32]) -> String {
    let mut v: Vec<u32> = uids.to_vec();
    v.sort_unstable();
    v.dedup();
    let mut out = Vec::new();
    let mut i = 0;
    while i < v.len() {
        let start = v[i];
        let mut end = start;
        while i + 1 < v.len() && v[i + 1] == end + 1 {
            i += 1;
            end = v[i];
        }
        out.push(if start == end { start.to_string() } else { format!("{start}:{end}") });
        i += 1;
    }
    out.join(",")
}

/// List-Unsubscribe from a message's header fields, as kept ("" if none).
pub(crate) fn list_of(raw: &[u8]) -> String {
    match mime::raw_header(raw, "List-Unsubscribe") {
        Some(v) => crate::data::Unsubscribe::keep(&v, mime::raw_header(raw, "List-Unsubscribe-Post").as_deref()),
        None => String::new(),
    }
}

/// A message's flags after adding and taking away these.
fn with_flags(old: &[String], add: &[&str], remove: &[&str]) -> Vec<String> {
    let kept = old.iter().filter(|f| !remove.contains(&f.as_str()) && !add.contains(&f.as_str())).cloned();
    kept.chain(add.iter().map(|f| f.to_string())).collect()
}

/// What to STORE for a change's Gmail labels.
fn label_changes(c: &Change) -> Vec<String> {
    [('+', &c.add_labels), ('-', &c.remove_labels)]
        .into_iter()
        .filter(|(_, l)| !l.is_empty())
        .map(|(sign, l)| format!("{sign}X-GM-LABELS ({})", l.iter().map(|x| quote(x)).collect::<Vec<_>>().join(" ")))
        .collect()
}

fn flag_text(f: &Flag<'_>) -> String {
    match f {
        Flag::Seen => "\\Seen".into(),
        Flag::Answered => "\\Answered".into(),
        Flag::Flagged => "\\Flagged".into(),
        Flag::Deleted => "\\Deleted".into(),
        Flag::Draft => "\\Draft".into(),
        Flag::Recent => "\\Recent".into(),
        Flag::MayCreate => "\\*".into(),
        Flag::Custom(c) => c.to_string(),
    }
}

/// A message's Gmail labels. Gmail quotes its own, as in "\\Inbox", and
/// imap-proto leaves the backslash escaped.
fn labels_of(f: &Fetch) -> Option<Vec<String>> {
    let plain = |l: &str| if l.starts_with("\\\\") { l[1..].to_string() } else { l.to_string() };
    f.gmail_labels().map(|l| l.iter().map(|x| plain(x)).collect())
}

fn gmail_role(labels: &[String], flags: &[String]) -> &'static str {
    let has = |l: &str| labels.iter().any(|x| x.eq_ignore_ascii_case(l));
    if has("\\Draft") || flags.iter().any(|f| f == "\\Draft") {
        "drafts"
    } else if has("\\Inbox") {
        "inbox"
    } else if has("\\Sent") {
        "sent"
    } else {
        "archive"
    }
}

const HEADERS: &str = "BODY.PEEK[HEADER.FIELDS (FROM REPLY-TO TO CC SUBJECT DATE MESSAGE-ID IN-REPLY-TO REFERENCES AUTOCRYPT \
                       LIST-UNSUBSCRIBE LIST-UNSUBSCRIBE-POST)]";
/// For rows kept from before List-Unsubscribe was fetched with the rest.
const LIST_HEADERS: &str = "BODY.PEEK[HEADER.FIELDS (LIST-UNSUBSCRIBE LIST-UNSUBSCRIBE-POST)]";
const BATCH: usize = 400;
/// Messages changed with one command. Not so many that someone opening one
/// meanwhile waits long.
const GROUP: usize = 250;
/// Bodies are kept for this long.
const BODY_DAYS: i64 = 365;
/// Text parts larger than this wait until the message is opened.
const BODY_MAX: u32 = 2_000_000;

#[derive(Default)]
struct Caps {
    gmail: bool,
    condstore: bool,
    mv: bool,
    uidplus: bool,
    idle: bool,
}

/// Which mailboxes to sync and what each is for.
#[derive(Default)]
struct Plan {
    folders: Vec<FolderRow>,
    sync: Vec<String>,
    primary: String,
    roles: HashMap<&'static str, String>,
}

impl Plan {
    fn role_of(&self, path: &str) -> &str {
        self.folders.iter().find(|f| f.path == path).map(|f| f.role.as_str()).unwrap_or("folder")
    }
    /// Whether the server still has it, as far as we know.
    fn has(&self, path: &str) -> bool {
        self.sync.iter().any(|p| p == path) || self.folders.iter().any(|f| f.path == path)
    }
    fn path(&self, role: &str) -> Option<&String> {
        self.roles.get(role)
    }
}

fn display_name(path: &str, delim: Option<&str>) -> String {
    let decoded = mime::utf7_decode(path);
    let d = delim.unwrap_or("/");
    let stripped = decoded
        .strip_prefix(&format!("INBOX{d}"))
        .or_else(|| decoded.strip_prefix(&format!("Inbox{d}")))
        .unwrap_or(&decoded);
    if d.is_empty() { stripped.to_string() } else { stripped.replace(d, "/") }
}

fn role_by_name(path: &str, delim: Option<&str>) -> Option<&'static str> {
    let last = match delim {
        Some(d) if !d.is_empty() => path.rsplit(d).next().unwrap_or(path),
        _ => path,
    };
    Some(match last.to_ascii_lowercase().as_str() {
        "sent" | "sent items" | "sent messages" | "sent mail" => "sent",
        "drafts" | "draft" => "drafts",
        "trash" | "deleted items" | "deleted messages" | "bin" => "trash",
        "junk" | "spam" | "junk e-mail" | "junk email" | "bulk mail" => "spam",
        "archive" | "archives" => "archive",
        _ => return None,
    })
}

const ROLE_ORDER: [&str; 6] = ["inbox", "drafts", "sent", "archive", "spam", "trash"];

fn canonical(role: &str, gmail: bool) -> &'static str {
    match role {
        "inbox" => "Inbox",
        "drafts" => "Drafts",
        "sent" => "Sent",
        "archive" => "Archive",
        "spam" if gmail => "Spam",
        "spam" => "Junk",
        "trash" => "Trash",
        _ => "",
    }
}

/// A mailbox as LIST described it.
struct Listed {
    path: String,
    attrs: Vec<String>,
    delim: Option<String>,
}

fn attr_text(a: &NameAttribute<'_>) -> String {
    match a {
        NameAttribute::NoInferiors => "\\Noinferiors".into(),
        NameAttribute::NoSelect => "\\Noselect".into(),
        NameAttribute::Marked => "\\Marked".into(),
        NameAttribute::Unmarked => "\\Unmarked".into(),
        NameAttribute::All => "\\All".into(),
        NameAttribute::Archive => "\\Archive".into(),
        NameAttribute::Drafts => "\\Drafts".into(),
        NameAttribute::Flagged => "\\Flagged".into(),
        NameAttribute::Junk => "\\Junk".into(),
        NameAttribute::Sent => "\\Sent".into(),
        NameAttribute::Trash => "\\Trash".into(),
        NameAttribute::Extension(e) => e.to_string(),
        _ => String::new(),
    }
}

/// Decide what each mailbox is for and which to sync. Gmail (when it says
/// so and has an All Mail) syncs All Mail, Spam and Trash, its other
/// folders being labels; everyone else syncs every mailbox.
fn build_plan(list: &[Listed], gmail_caps: bool) -> (Plan, bool) {
    let has = |l: &Listed, a: &str| l.attrs.iter().any(|x| x.eq_ignore_ascii_case(a));
    let gmail = gmail_caps && list.iter().any(|l| has(l, "\\All"));
    let special = |l: &Listed| -> Option<&'static str> {
        for (attr, role) in [
            ("\\All", "archive"),
            ("\\Archive", "archive"),
            ("\\Drafts", "drafts"),
            ("\\Sent", "sent"),
            ("\\Junk", "spam"),
            ("\\Trash", "trash"),
        ] {
            if has(l, attr) && !(gmail && attr == "\\Archive") {
                return Some(role);
            }
        }
        if gmail && (has(l, "\\Flagged") || has(l, "\\Important")) {
            return Some("skip");
        }
        None
    };
    let mut plan = Plan::default();
    let mut role_of: Vec<Option<&'static str>> = vec![None; list.len()];
    // Special-use attributes first, then names, so "Sent" the folder
    // doesn't beat the one the server marked \Sent.
    for (i, l) in list.iter().enumerate() {
        if has(l, "\\Noselect") || has(l, "\\NonExistent") {
            role_of[i] = Some("skip");
        } else if l.path.eq_ignore_ascii_case("INBOX") {
            role_of[i] = Some("inbox");
        } else if let Some(r) = special(l) {
            role_of[i] = Some(r);
        }
        if let Some(r) = role_of[i].filter(|r| *r != "skip") {
            if plan.roles.contains_key(r) {
                role_of[i] = None;
            } else {
                plan.roles.insert(r, l.path.clone());
            }
        }
    }
    for (i, l) in list.iter().enumerate() {
        if role_of[i].is_some() || gmail {
            continue;
        }
        if let Some(r) = role_by_name(&l.path, l.delim.as_deref()).filter(|r| !plan.roles.contains_key(r)) {
            plan.roles.insert(r, l.path.clone());
            role_of[i] = Some(r);
        }
    }
    // Gmail keeps its own folders beside All Mail. One that isn't marked as
    // anything (Chats) is still Gmail's, not a label of yours.
    let own = list.iter().find(|l| gmail && has(l, "\\All")).and_then(|l| {
        let end = l.path.rfind(l.delim.as_deref().filter(|d| !d.is_empty())?)?;
        Some(&l.path[..=end])
    });
    for (i, l) in list.iter().enumerate() {
        let (name, role) = match role_of[i] {
            Some("skip") => continue,
            None if own.is_some_and(|o| l.path.starts_with(o)) => continue,
            Some(r) => (canonical(r, gmail).to_string(), r),
            None if gmail => (display_name(&l.path, l.delim.as_deref()), "label"),
            None => (display_name(&l.path, l.delim.as_deref()), "folder"),
        };
        plan.folders.push(FolderRow { path: l.path.clone(), name, role: role.into(), ..Default::default() });
    }
    let rank = |role: &str| ROLE_ORDER.iter().position(|r| *r == role).unwrap_or(ROLE_ORDER.len());
    plan.folders.sort_by(|a, b| {
        rank(&a.role).cmp(&rank(&b.role)).then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
    });
    if gmail {
        plan.primary = plan.path("archive").cloned().unwrap_or_else(|| "INBOX".into());
        plan.sync = ["archive", "spam", "trash"].iter().filter_map(|r| plan.path(r).cloned()).collect();
    } else {
        plan.primary = plan.path("inbox").cloned().unwrap_or_else(|| "INBOX".into());
        // Inbox first, then what you look at most, Junk and Trash last.
        let order = |role: &str| match role {
            "inbox" => 0,
            "sent" => 1,
            "drafts" => 2,
            "archive" => 3,
            "spam" => 5,
            "trash" => 6,
            _ => 4,
        };
        let mut list: Vec<&FolderRow> = plan.folders.iter().collect();
        list.sort_by_key(|f| order(&f.role));
        plan.sync = list.into_iter().map(|f| f.path.clone()).collect();
    }
    (plan, gmail)
}

enum Wake {
    Op(Option<Op>),
    Data,
    Timeout,
}

/// Wait in IDLE until the server has news, `dur` passes, or the UI sends
/// something. The session comes back either way.
async fn idle(s: Session, ops: &mut UnboundedReceiver<Op>, dur: Duration) -> Result<(Session, Wake), Fail> {
    let mut handle = s.idle();
    handle.init().await?;
    let wake = {
        let (fut, stop) = handle.wait_with_timeout(dur);
        tokio::pin!(fut);
        tokio::select! {
            r = &mut fut => match r? {
                IdleResponse::NewData(_) => Wake::Data,
                IdleResponse::Timeout => Wake::Timeout,
                IdleResponse::ManualInterrupt => Wake::Op(None),
            },
            op = ops.recv() => {
                drop(stop);
                let _ = (&mut fut).await;
                Wake::Op(Some(op.unwrap_or(Op::Stop)))
            }
        }
    };
    // After a sleep the connection is often gone; don't wait long to find out.
    let woke = matches!(wake, Wake::Op(Some(Op::Wake)));
    let lost = |f: Fail| if woke { Fail::Net(LOST_TO_SLEEP.into()) } else { f };
    let s = tokio::time::timeout(Duration::from_secs(if woke { 10 } else { 30 }), handle.done())
        .await
        .map_err(|_| lost(Fail::Net("the server stopped answering".into())))?
        .map_err(|e| lost(e.into()))?;
    Ok((s, wake))
}

/// The server's reason for not doing a command, or which one it was.
fn turned_down(why: Option<&str>, cmd: &str) -> Fail {
    let what = cmd.split(' ').take(2).collect::<Vec<_>>().join(" ");
    Fail::No(format!("server said no: {}", why.unwrap_or(&what)))
}

/// UID SEARCH. The library's own takes a refusal for "none of them", and
/// mail would be taken for gone on the strength of it.
async fn search_uids(s: &mut Session, query: &str) -> Result<HashSet<u32>, Fail> {
    let cmd = format!("UID SEARCH {query}");
    let id = s.run_command(&cmd).await?;
    let mut found = HashSet::new();
    loop {
        let Some(res) = s.read_response().await? else { return Err(Fail::Net("connection lost".into())) };
        match res.parsed() {
            Response::Done { tag, status, outcome } if *tag == id => {
                return match status {
                    Status::Ok => Ok(found),
                    _ => Err(turned_down(outcome.information.as_deref(), &cmd)),
                };
            }
            Response::MailboxData(MailboxDatum::Search(uids)) => found.extend(uids.iter().copied()),
            _ => {}
        }
    }
}

/// Run a command and gather COPYUID / APPENDUID codes from its responses.
async fn run_codes(s: &mut Session, cmd: &str) -> Result<Vec<(u32, u32)>, Fail> {
    let id = s.run_command(cmd).await?;
    let mut map = Vec::new();
    let take = |code: &Option<ResponseCode<'_>>, map: &mut Vec<(u32, u32)>| match code {
        Some(ResponseCode::CopyUid(_, src, dst)) => {
            let expand = |set: &Vec<UidSetMember>| -> Vec<u32> {
                set.iter()
                    .flat_map(|m| match m {
                        UidSetMember::Uid(u) => vec![*u],
                        UidSetMember::UidRange(r) => r.clone().collect(),
                    })
                    .collect()
            };
            map.extend(expand(src).into_iter().zip(expand(dst)));
        }
        Some(ResponseCode::AppendUid(_, dst)) => {
            for m in dst {
                if let UidSetMember::Uid(u) = m {
                    map.push((0, *u));
                }
            }
        }
        _ => {}
    };
    loop {
        let Some(res) = s.read_response().await? else { return Err(Fail::Net("connection lost".into())) };
        match res.parsed() {
            Response::Done { tag, status, outcome } if *tag == id => {
                take(&outcome.code, &mut map);
                return match status {
                    Status::Ok => Ok(map),
                    _ => Err(turned_down(outcome.information.as_deref(), cmd)),
                };
            }
            Response::Data { status: Status::Ok, outcome } => take(&outcome.code, &mut map),
            _ => {}
        }
    }
}

async fn list_folders(s: &mut Session) -> Result<Vec<Listed>, Fail> {
    let names: Vec<async_imap::types::Name> = s.list(Some(""), Some("*")).await?.try_collect().await?;
    let listed = names.iter().map(|n| Listed {
        path: n.name().to_string(),
        attrs: n.attributes().iter().map(attr_text).collect(),
        delim: n.delimiter().map(str::to_string),
    });
    Ok(listed.collect())
}

/// The rest of a listed folder's path, if it's inside this one.
fn inside<'a>(l: &'a Listed, path: &str) -> Option<&'a str> {
    let separator = l.delim.as_deref().filter(|d| !d.is_empty())?;
    l.path.strip_prefix(path).filter(|rest| rest.starts_with(separator))
}

/// What a server puts between folders, and what it keeps them all under:
/// some have every folder inside INBOX, which isn't shown.
fn layout_of(listed: &[Listed]) -> (String, String) {
    let separator = listed.iter().find_map(|l| l.delim.clone().filter(|d| !d.is_empty())).unwrap_or_default();
    let mut others = listed.iter().filter(|l| !l.path.eq_ignore_ascii_case("INBOX")).peekable();
    let prefix = others.peek().and_then(|l| prefix_in(&l.path, &separator)).unwrap_or_default();
    let all = !prefix.is_empty() && others.all(|l| l.path.starts_with(&prefix));
    (separator, if all { prefix } else { String::new() })
}

/// "INBOX." if the path begins with it, as the server writes it.
fn prefix_in(path: &str, separator: &str) -> Option<String> {
    let start = path.get(..5 + separator.len())?;
    (!separator.is_empty() && start[..5].eq_ignore_ascii_case("INBOX") && start[5..] == *separator)
        .then(|| start.to_string())
}

struct Worker {
    index: usize,
    account: Account,
    secret: Secret,
    cache: Cache,
    events: Sender<Event>,
    ops: UnboundedReceiver<Op>,
    pending: VecDeque<Op>,
    caps: Caps,
    plan: Plan,
    selected: Option<String>,
    synced_once: bool,
    last_full: Instant,
    backfill_done: bool,
    /// Every message's Reply-To is known.
    reply_to_done: bool,
    /// Where the look at older cached text for format=flowed has got to;
    /// None once it's done.
    rewrap_from: Option<i64>,
    /// Asked to look everywhere for new mail.
    refresh: bool,
    /// Labels changed on another device: some may be new, or gone.
    relist: bool,
    /// Mailboxes to sync soon (a change landed there).
    dirty: Vec<String>,
    /// Connections lost over a change, one after the other.
    lost: u8,
}

impl Worker {
    fn new(
        index: usize,
        account: Account,
        secret: Secret,
        cache: Cache,
        events: Sender<Event>,
        ops: UnboundedReceiver<Op>,
    ) -> Worker {
        Worker {
            index,
            account,
            secret,
            cache,
            events,
            ops,
            pending: VecDeque::new(),
            caps: Caps::default(),
            plan: Plan::default(),
            selected: None,
            synced_once: false,
            last_full: Instant::now(),
            backfill_done: false,
            reply_to_done: false,
            rewrap_from: Some(0),
            refresh: false,
            relist: false,
            dirty: Vec::new(),
            lost: 0,
        }
    }

    fn emit(&self, e: Event) {
        let _ = self.events.send(e);
    }

    fn state(&self, state: State) {
        self.emit(Event::State { account: self.index, state });
    }

    fn me(&self) -> String {
        self.account.address.clone()
    }

    async fn run(&mut self) {
        let mut backoff = Duration::from_secs(5);
        let mut fresh_try = true;
        loop {
            self.state(State::Connecting);
            let session = match self.secret.login().await {
                Ok(how) => connect(&self.account, &how).await,
                Err(f) => Err(f),
            };
            let fail = match session {
                Ok(s) => {
                    backoff = Duration::from_secs(5);
                    fresh_try = true;
                    match self.serve(s).await {
                        Ok(()) => return,
                        Err(f) => f,
                    }
                }
                Err(f) => f,
            };
            self.selected = None;
            // Lost to a sleep: straight back, without showing offline.
            if matches!(&fail, Fail::Net(m) if m == LOST_TO_SLEEP) {
                backoff = Duration::from_secs(5);
                continue;
            }
            // A token the server turned down may only have run out: one
            // more try with a new one.
            if matches!(fail, Fail::Refused(_)) && fresh_try && self.secret.stale().await {
                fresh_try = false;
                continue;
            }
            match fail {
                Fail::Stop => return,
                Fail::Refused(msg) => {
                    // Don't keep knocking with a password the server refused;
                    // accounts get locked that way. Wait to be asked again.
                    self.state(State::Refused(msg));
                    loop {
                        match self.ops.recv().await {
                            None | Some(Op::Stop) => return,
                            Some(Op::Refresh) => break,
                            Some(Op::Wake) => {}
                            Some(op) => self.pending.push_back(op),
                        }
                    }
                }
                Fail::Net(msg) | Fail::No(msg) => {
                    self.state(State::Offline(msg));
                    let until = tokio::time::sleep(backoff);
                    tokio::pin!(until);
                    loop {
                        tokio::select! {
                            _ = &mut until => break,
                            op = self.ops.recv() => match op {
                                None | Some(Op::Stop) => return,
                                Some(Op::Refresh) => break,
                                // Awake again, perhaps somewhere with a network.
                                Some(Op::Wake) => {
                                    backoff = Duration::from_secs(5) / 2;
                                    break;
                                }
                                Some(op) => self.pending.push_back(op),
                            }
                        }
                    }
                    backoff = (backoff * 2).min(Duration::from_secs(300));
                }
            }
        }
    }

    async fn serve(&mut self, mut s: Session) -> Result<(), Fail> {
        let caps = s.capabilities().await?;
        self.caps = Caps {
            gmail: caps.has_str("X-GM-EXT-1"),
            condstore: caps.has_str("CONDSTORE"),
            mv: caps.has_str("MOVE"),
            uidplus: caps.has_str("UIDPLUS"),
            idle: caps.has_str("IDLE"),
        };
        self.plan(&mut s).await?;
        self.run_ops(&mut s).await?;
        self.sync_all(&mut s, true).await?;
        self.synced_once = true;
        loop {
            self.run_ops(&mut s).await?;
            if std::mem::take(&mut self.refresh) {
                self.sync_all(&mut s, false).await?;
                continue;
            }
            if std::mem::take(&mut self.relist) {
                self.plan(&mut s).await?;
                continue;
            }
            if let Some(path) = self.dirty.pop() {
                self.dirty.retain(|p| *p != path);
                if !self.plan.has(&path) {
                    continue;
                }
                self.sync_folder(&mut s, &path).await?;
                continue;
            }
            if !self.reply_to_done && self.learn_reply_to(&mut s).await? {
                continue;
            }
            if !self.backfill_done && self.backfill(&mut s).await? {
                continue;
            }
            if self.rewrap_from.is_some() && self.rewrap(&mut s).await? {
                continue;
            }
            self.state(State::Idle);
            let full_due = self.last_full.elapsed() >= Duration::from_secs(300);
            let wake = if full_due {
                Wake::Timeout
            } else if self.caps.idle {
                let primary = self.plan.primary.clone();
                self.select(&mut s, &primary).await?;
                let left =
                    Duration::from_secs(300).saturating_sub(self.last_full.elapsed()).max(Duration::from_secs(5));
                let (back, wake) = idle(s, &mut self.ops, left).await?;
                s = back;
                wake
            } else {
                tokio::select! {
                    _ = tokio::time::sleep(Duration::from_secs(60)) => Wake::Data,
                    op = self.ops.recv() => Wake::Op(Some(op.unwrap_or(Op::Stop))),
                }
            };
            match wake {
                Wake::Op(None) => {}
                Wake::Op(Some(Op::Stop)) => {
                    let _ = s.logout().await;
                    return Ok(());
                }
                Wake::Op(Some(Op::Refresh)) => self.sync_all(&mut s, false).await?,
                Wake::Op(Some(Op::Wake)) => {
                    self.check_alive(&mut s).await?;
                    self.sync_all(&mut s, false).await?;
                }
                Wake::Op(Some(op)) => self.pending.push_back(op),
                Wake::Data => {
                    let primary = self.plan.primary.clone();
                    self.sync_folder(&mut s, &primary).await?;
                }
                Wake::Timeout => self.sync_all(&mut s, false).await?,
            }
        }
    }

    /// After a sleep: a NOOP, quickly, or the connection counts as lost and
    /// a new one is made at once.
    async fn check_alive(&mut self, s: &mut Session) -> Result<(), Fail> {
        match tokio::time::timeout(Duration::from_secs(10), s.noop()).await {
            Ok(Ok(())) => {
                self.refresh = true;
                Ok(())
            }
            _ => {
                crate::note!("account {}: the connection didn't survive the sleep; reconnecting", self.index);
                Err(Fail::Net(LOST_TO_SLEEP.into()))
            }
        }
    }

    /// Take what the UI sent, then do it. Stop comes back as an error so
    /// every caller unwinds.
    async fn run_ops(&mut self, s: &mut Session) -> Result<(), Fail> {
        while let Some(op) = self.next_op() {
            match op {
                Op::Stop => {
                    let _ = s.logout().await;
                    return Err(Fail::Stop);
                }
                Op::Refresh => self.refresh = true,
                Op::Wake => self.check_alive(s).await?,
                Op::Body(key) => match self.fetch_one_body(s, key).await {
                    Ok(()) => {}
                    Err(Fail::Stop) => return Err(Fail::Stop),
                    Err(Fail::No(error)) => self.emit(Event::BodyFailed { key, error }),
                    Err(Fail::Net(e) | Fail::Refused(e)) => {
                        self.emit(Event::BodyFailed { key, error: e.clone() });
                        return Err(Fail::Net(e));
                    }
                },
                Op::Headers(key) => match self.fetch_headers(s, key).await {
                    Ok(head) => self.emit(Event::Headers { key, result: Ok(head) }),
                    Err(Fail::Stop) => return Err(Fail::Stop),
                    Err(Fail::No(e)) => self.emit(Event::Headers { key, result: Err(e) }),
                    Err(Fail::Net(e) | Fail::Refused(e)) => {
                        self.emit(Event::Headers { key, result: Err(e.clone()) });
                        return Err(Fail::Net(e));
                    }
                },
                Op::Folder(job) => self.folder_job(s, job).await?,
                Op::Search { id, words, bins, left } => self.search(s, id, words, bins, left).await?,
                Op::Attachment { key, section, dest, purpose } => {
                    let result = self.fetch_attachment(s, key, &section, &dest).await;
                    let lost = matches!(result, Err(Fail::Net(ref e)) if e.contains("connection"));
                    let result = result.map(|_| dest.clone()).map_err(Fail::text);
                    self.emit(Event::Attachment { key, section, result, purpose });
                    if lost {
                        return Err(Fail::Net("connection lost".into()));
                    }
                }
                Op::Change(c) => {
                    let mut group = vec![c];
                    while group.len() < GROUP
                        && let Some(Op::Change(next)) = self.pending.front()
                        && next.goes_with(&group[0])
                        && let Some(Op::Change(next)) = self.pending.pop_front()
                    {
                        group.push(next);
                    }
                    self.make(s, group).await?;
                }
                Op::Draft { raw, replace } => {
                    if let Err(e) = self.store_draft(s, &raw, replace).await {
                        self.emit(Event::Problem {
                            account: self.index,
                            text: format!("draft not saved: {}", e.text()),
                        });
                    }
                }
                Op::FileSent { id, raw, message_id } => {
                    let result = self.file_sent(s, &raw, &message_id).await;
                    if let Err(Fail::Stop) = result {
                        return Err(Fail::Stop);
                    }
                    let lost = matches!(result, Err(Fail::Net(ref e)) if e.contains("onnection"));
                    self.emit(Event::Filed { id, error: result.err().map(Fail::text) });
                    if lost {
                        return Err(Fail::Net("connection lost".into()));
                    }
                }
            }
        }
        Ok(())
    }

    // ── making, renaming, deleting and emptying folders ─────────────────

    async fn folder_job(&mut self, s: &mut Session, job: Job) -> Result<(), Fail> {
        // What was done, or why it wasn't, and the connection if it went.
        let told = |e: Fail| match e {
            Fail::Stop => None,
            Fail::No(e) => Some((e, false)),
            Fail::Net(e) | Fail::Refused(e) => Some((e, true)),
        };
        let account = self.index;
        if let Job::Count { path } = job {
            let (result, lost) = match self.count(s, &path).await {
                Ok(counted) => (Ok(counted), false),
                Err(e) => {
                    let (e, lost) = told(e).ok_or(Fail::Stop)?;
                    (Err(e), lost)
                }
            };
            self.emit(Event::Counted { account, path, result });
            return if lost { Err(Fail::Net("connection lost".into())) } else { Ok(()) };
        }
        let result = match &job {
            Job::New { name } => self.new_folder(s, name).await,
            Job::Rename { path, name } => self.rename_folder(s, path, name).await,
            Job::Delete { path } => self.delete_folder(s, path).await,
            Job::Empty { path, counted } => self.empty_folder(s, path, counted).await,
            Job::Count { .. } => unreachable!("counted above"),
        };
        // However far it got, look at what there is now.
        self.refresh = true;
        let (result, lost) = match result {
            Ok(said) => (Ok(said), false),
            Err(e) => {
                let (e, lost) = told(e).ok_or(Fail::Stop)?;
                (Err(e), lost)
            }
        };
        self.emit(Event::FolderDone { account, result });
        if lost { Err(Fail::Net("connection lost".into())) } else { Ok(()) }
    }

    /// A folder in the plan: its role and its name. Nothing is done to one
    /// that isn't there, or that isn't for doing it to.
    fn folder_with(&self, path: &str, roles: &[&str]) -> Result<(String, String), Fail> {
        match self.plan.folders.iter().find(|f| f.path == path) {
            Some(f) if roles.contains(&f.role.as_str()) => Ok((f.role.clone(), f.name.clone())),
            Some(f) => Err(Fail::No(format!("{} can't be changed like that", f.name))),
            None => Err(Fail::No("that folder isn't there any more".into())),
        }
    }

    /// The folders the server has now; an empty list is one that failed.
    async fn listed_now(&mut self, s: &mut Session) -> Result<Vec<Listed>, Fail> {
        let listed = list_folders(s).await?;
        if listed.is_empty() { Err(Fail::No("the server didn't list its folders".into())) } else { Ok(listed) }
    }

    /// Everything in a mailbox, as the server has it now.
    async fn all_in(&mut self, s: &mut Session, path: &str) -> Result<Counted, Fail> {
        let mb = self.select(s, path).await?;
        let mut uids: Vec<u32> =
            if mb.exists == 0 { Vec::new() } else { search_uids(s, "ALL").await?.into_iter().collect() };
        uids.sort_unstable();
        Ok(Counted { uids, uidvalidity: mb.uid_validity.unwrap_or(0) })
    }

    async fn count(&mut self, s: &mut Session, path: &str) -> Result<Counted, Fail> {
        let (role, _) = self.folder_with(path, &["folder", "label", "trash", "spam"])?;
        if matches!(role.as_str(), "folder" | "label") {
            self.nothing_inside(s, path).await?;
        }
        self.all_in(s, path).await
    }

    async fn nothing_inside(&mut self, s: &mut Session, path: &str) -> Result<(), Fail> {
        let listed = self.listed_now(s).await?;
        if !listed.iter().any(|l| l.path == path) {
            return Err(Fail::No("that folder isn't there any more".into()));
        }
        if listed.iter().any(|l| inside(l, path).is_some()) {
            return Err(Fail::No("there are others inside it · delete those first".into()));
        }
        Ok(())
    }

    async fn new_folder(&mut self, s: &mut Session, name: &str) -> Result<String, Fail> {
        let listed = self.listed_now(s).await?;
        let (separator, prefix) = layout_of(&listed);
        let path = path_for(name, &separator, &prefix).map_err(Fail::No)?;
        if listed.iter().any(|l| l.path == path) {
            return Err(Fail::No(format!("there's a {name} already")));
        }
        s.create(&path).await?;
        self.subscribe(s, &path, true).await?;
        self.plan(s).await?;
        Ok(format!("made {name}"))
    }

    /// Other apps may show only what's subscribed to. Not every server
    /// minds, or lets you.
    async fn subscribe(&mut self, s: &mut Session, path: &str, on: bool) -> Result<(), Fail> {
        let done = if on { s.subscribe(path).await } else { s.unsubscribe(path).await };
        match done.map_err(Fail::from) {
            Err(Fail::No(_)) | Ok(()) => Ok(()),
            Err(e) => Err(e),
        }
    }

    async fn rename_folder(&mut self, s: &mut Session, from: &str, name: &str) -> Result<String, Fail> {
        let (_, old) = self.folder_with(from, &["folder", "label"])?;
        let listed = self.listed_now(s).await?;
        let (separator, prefix) = layout_of(&listed);
        let prefix = prefix_in(from, &separator).unwrap_or(prefix);
        let to = path_for(name, &separator, &prefix).map_err(Fail::No)?;
        if listed.iter().any(|l| l.path == to) {
            return Err(Fail::No(format!("there's a {name} already")));
        }
        if to.strip_prefix(from).is_some_and(|rest| !separator.is_empty() && rest.starts_with(&separator)) {
            return Err(Fail::No("it can't go inside itself".into()));
        }
        // Not while it's open: some servers mind.
        let primary = self.plan.primary.clone();
        self.select(s, &primary).await?;
        s.rename(from, &to).await?;
        // The ones inside it went along.
        let moved: Vec<(String, String)> = listed
            .iter()
            .filter_map(|l| if l.path == from { Some("") } else { inside(l, from) })
            .map(|rest| (format!("{from}{rest}"), format!("{to}{rest}")))
            .collect();
        for (a, b) in &moved {
            let gone = self.cache.rename_mailbox(&self.me(), a, b)?;
            if !gone.is_empty() {
                self.emit(Event::Removed { keys: gone });
            }
            self.emit(Event::Renamed { account: self.index, from: a.clone(), to: b.clone() });
            self.subscribe(s, b, true).await?;
            self.subscribe(s, a, false).await?;
        }
        self.plan(s).await?;
        for (a, _) in &moved {
            self.relabel(s, a).await?;
        }
        Ok(format!("{old} is now {name}"))
    }

    async fn delete_folder(&mut self, s: &mut Session, path: &str) -> Result<String, Fail> {
        let (_, name) = self.folder_with(path, &["folder", "label"])?;
        self.nothing_inside(s, path).await?;
        // A Gmail label's mail is in All Mail, and stays there.
        let binned = if self.caps.gmail { 0 } else { self.move_all_to_trash(s, path).await? };
        let primary = self.plan.primary.clone();
        self.select(s, &primary).await?;
        if let Err(e) = s.delete(path).await.map_err(Fail::from) {
            return Err(match e {
                Fail::No(e) if binned > 0 => Fail::No(format!("{e} · its mail is in the Trash, the folder stays")),
                e => e,
            });
        }
        self.emit(Event::Deleted { account: self.index, path: path.to_string() });
        self.subscribe(s, path, false).await?;
        self.plan(s).await?;
        self.relabel(s, path).await?;
        Ok(match binned {
            0 => format!("deleted {name}"),
            1 => format!("deleted {name} · its message is in the Trash"),
            n => format!("deleted {name} · its {n} messages are in the Trash"),
        })
    }

    /// Empty a folder into the Trash, and make sure of it: whatever is left
    /// in it goes with it.
    async fn move_all_to_trash(&mut self, s: &mut Session, path: &str) -> Result<usize, Fail> {
        let mut moved = HashSet::new();
        // More than once, for mail that comes in meanwhile.
        for _ in 0..5 {
            let mut uids = self.all_in(s, path).await?.uids;
            if !self.caps.mv && !self.caps.uidplus {
                // Copied, and only marked as deleted here.
                uids.retain(|u| !moved.contains(u));
            } else if uids.iter().any(|u| moved.contains(u)) {
                break;
            }
            if uids.is_empty() {
                return Ok(moved.len());
            }
            let Some(trash) = self.plan.path("trash").cloned() else {
                return Err(Fail::No("there's no Trash for its mail to go to · nothing was deleted".into()));
            };
            for some in uids.chunks(GROUP) {
                self.move_uids(s, path, some, &trash).await?;
                moved.extend(some.iter().copied());
            }
        }
        Err(Fail::No("not all of its mail would move to the Trash, so the folder stays".into()))
    }

    async fn empty_folder(&mut self, s: &mut Session, path: &str, counted: &Counted) -> Result<String, Fail> {
        let (_, name) = self.folder_with(path, &["trash", "spam"])?;
        let now = self.all_in(s, path).await?;
        if now.uidvalidity != counted.uidvalidity {
            return Err(Fail::No(format!(
                "{name} has changed on the server since it was counted · nothing was deleted"
            )));
        }
        let (go, stay): (Vec<u32>, Vec<u32>) =
            now.uids.into_iter().partition(|u| counted.uids.binary_search(u).is_ok());
        if !self.caps.uidplus && !go.is_empty() {
            // This server deletes everything that's marked, whoever marked it.
            let marked = search_uids(s, "DELETED").await?;
            if marked.iter().any(|u| counted.uids.binary_search(u).is_err()) {
                return Err(Fail::No("another app is deleting mail there · nothing was deleted".into()));
            }
        }
        for some in go.chunks(GROUP) {
            self.expunge_uids(s, uid_set(some)).await?;
        }
        let gone: Vec<i64> = self
            .cache
            .uids(&self.me(), path)?
            .into_iter()
            .filter(|(u, _)| go.binary_search(u).is_ok())
            .map(|(_, id)| id)
            .collect();
        self.cache.remove(&gone)?;
        self.emit(Event::Removed { keys: gone });
        let n = go.len();
        let what = if n == 1 { "1 message".to_string() } else { format!("{n} messages") };
        Ok(match stay.len() {
            0 => format!("{name} is empty · {what} deleted"),
            _ => format!("{what} deleted from {name} · what came in since is still there"),
        })
    }

    /// Gmail changed the labels of every message that had this one.
    async fn relabel(&mut self, s: &mut Session, label: &str) -> Result<(), Fail> {
        let Some(all) = self.plan.path("archive").cloned().filter(|_| self.caps.gmail) else { return Ok(()) };
        let had = |r: &MessageRow| r.mailbox == all && r.labels.iter().any(|l| l == label);
        let rows: Vec<(u32, i64)> =
            self.cache.messages(&self.me())?.iter().filter(|r| had(r)).map(|r| (r.uid, r.id)).collect();
        for some in rows.chunks(GROUP) {
            self.refresh_rows(s, &all, some).await?;
            let rows =
                some.iter().filter_map(|(_, id)| self.cache.message(*id).transpose()).collect::<Result<_, _>>()?;
            self.emit(Event::Rows { account: self.index, rows });
        }
        Ok(())
    }

    /// Look for words in one folder. The rest go to the back of the queue,
    /// so a message opened meanwhile doesn't wait for all of them.
    async fn search(
        &mut self,
        s: &mut Session,
        id: u64,
        words: Vec<String>,
        bins: bool,
        left: Option<Vec<String>>,
    ) -> Result<(), Fail> {
        let mut left = left.unwrap_or_else(|| {
            let look = |p: &&String| bins || !matches!(self.plan.role_of(p), "trash" | "spam");
            self.plan.sync.iter().filter(look).cloned().collect()
        });
        let (mut keys, mut error, mut lost) = (Vec::new(), None, None);
        if !left.is_empty() {
            let path = left.remove(0);
            match self.search_folder(s, &path, &words).await {
                Ok(found) => keys = found,
                Err(Fail::Stop) => return Err(Fail::Stop),
                Err(Fail::No(e)) => error = Some(e),
                Err(Fail::Net(e) | Fail::Refused(e)) => (error, lost) = (Some(e.clone()), Some(e)),
            }
        }
        let done = left.is_empty() || lost.is_some();
        self.emit(Event::Found { account: self.index, id, keys, done, error });
        if !done {
            self.pending.push_back(Op::Search { id, words, bins, left: Some(left) });
        }
        lost.map_or(Ok(()), |e| Err(Fail::Net(e)))
    }

    /// The messages kept from a folder that have all these words.
    async fn search_folder(&mut self, s: &mut Session, path: &str, words: &[String]) -> Result<Vec<i64>, Fail> {
        // Renamed or deleted since the search began.
        if !self.plan.has(path) {
            return Ok(Vec::new());
        }
        let now = self.select(s, path).await?.uid_validity;
        let known = self.cache.folder(&self.me(), path)?.map_or(0, |f| f.uidvalidity);
        // Numbered afresh: what's kept has other numbers until the next sync.
        if known != 0 && now.is_some_and(|n| i64::from(n) != i64::from(known)) {
            return Ok(Vec::new());
        }
        let q = search_for(words, self.caps.gmail);
        // Some servers read every message to answer.
        let found = tokio::time::timeout(Duration::from_secs(120), search_uids(s, &q))
            .await
            .map_err(|_| Fail::Net("the server took too long to search".into()))??;
        let kept = self.cache.uids(&self.me(), path)?;
        Ok(kept.into_iter().filter(|(uid, _)| found.contains(uid)).map(|(_, key)| key).collect())
    }

    /// What to do next, out of everything asked for by now: a message (or
    /// its headers) someone is waiting to read, the one they opened last
    /// first, and then the rest in order.
    fn next_op(&mut self) -> Option<Op> {
        while let Ok(op) = self.ops.try_recv() {
            self.pending.push_back(op);
        }
        match self.pending.iter().rposition(|o| matches!(o, Op::Body(_) | Op::Headers(_))) {
            Some(i) => self.pending.remove(i),
            None => self.pending.pop_front(),
        }
    }

    /// Make one change, to one message or to many at once, and tell the UI
    /// how it went. If the connection goes, it's made again on the next.
    async fn make(&mut self, s: &mut Session, mut group: Vec<Change>) -> Result<(), Fail> {
        let many = group.len() > 1;
        let result = if many { self.apply_all(s, &group).await } else { self.apply(s, &group[0]).await.map(|()| true) };
        let (error, lost) = match result {
            Ok(true) => (None, None),
            // One at a time, then, so that what's wrong with one message
            // doesn't keep the others from changing.
            Ok(false) | Err(Fail::No(_)) if many => {
                self.again(group, true);
                return Ok(());
            }
            Ok(false) => (None, None),
            Err(Fail::Stop) => return Err(Fail::Stop),
            Err(Fail::No(e) | Fail::Refused(e)) => (Some(e), None),
            Err(Fail::Net(e)) => {
                self.lost += 1;
                // A change that ends every connection isn't tried for ever.
                if many || self.lost < 3 {
                    self.again(group, self.lost > 1);
                    return Err(Fail::Net(e));
                }
                (Some(e.clone()), Some(e))
            }
        };
        self.lost = 0;
        self.cache.done_with(&group)?;
        for c in group.drain(..) {
            let row = self.cache.message(c.key)?.map(Box::new);
            self.emit(Event::Applied { account: self.index, key: c.key, row, error: error.clone() });
        }
        lost.map_or(Ok(()), |e| Err(Fail::Net(e)))
    }

    /// Put changes back at the front of the queue, in order.
    fn again(&mut self, group: Vec<Change>, alone: bool) {
        for c in group.into_iter().rev() {
            self.pending.push_front(Op::Change(Change { alone: alone || c.alone, ..c }));
        }
    }

    async fn select(&mut self, s: &mut Session, path: &str) -> Result<Mailbox, Fail> {
        let mb = if self.caps.condstore { s.select_condstore(path).await } else { s.select(path).await };
        match mb {
            Ok(mb) => {
                self.selected = Some(path.to_string());
                Ok(mb)
            }
            Err(e) => {
                self.selected = None;
                Err(e.into())
            }
        }
    }

    async fn ensure(&mut self, s: &mut Session, path: &str) -> Result<(), Fail> {
        if self.selected.as_deref() != Some(path) {
            self.select(s, path).await?;
        }
        Ok(())
    }

    // ── folders ─────────────────────────────────────────────────────────

    async fn plan(&mut self, s: &mut Session) -> Result<(), Fail> {
        let listed = list_folders(s).await?;
        // Every server has an INBOX, so an empty list is one that failed.
        // Believing it would throw away all the mail kept here.
        if listed.is_empty() {
            crate::note!("account {}: the server listed no folders", self.index);
            return if self.plan.folders.is_empty() {
                Err(Fail::Net("the server didn't list its folders".into()))
            } else {
                Ok(())
            };
        }
        let (plan, gmail) = build_plan(&listed, self.caps.gmail);
        self.caps.gmail = gmail;
        if plan.folders == self.plan.folders {
            return Ok(());
        }
        crate::note!(
            "account {}: {} folders, syncing {} · gmail={} condstore={} move={} uidplus={} idle={}",
            self.index,
            listed.len(),
            plan.sync.len(),
            self.caps.gmail,
            self.caps.condstore,
            self.caps.mv,
            self.caps.uidplus,
            self.caps.idle
        );
        let gone = self.cache.set_folders(&self.me(), &plan.folders)?;
        if !gone.is_empty() {
            self.emit(Event::Removed { keys: gone });
        }
        self.emit(Event::Folders { account: self.index, folders: plan.folders.clone() });
        self.plan = plan;
        Ok(())
    }

    // ── sync ────────────────────────────────────────────────────────────

    async fn sync_all(&mut self, s: &mut Session, first: bool) -> Result<(), Fail> {
        // Folders and labels come and go on other devices too.
        if !first {
            self.plan(s).await?;
        }
        let paths = self.plan.sync.clone();
        for path in &paths {
            // Renamed or deleted from here since this began.
            if !self.plan.has(path) {
                continue;
            }
            if !first && *path != self.plan.primary && !self.changed(s, path).await? {
                continue;
            }
            self.sync_folder(s, path).await?;
            self.run_ops(s).await?;
        }
        self.last_full = Instant::now();
        if !first {
            self.backfill_done = false;
        }
        Ok(())
    }

    /// Ask STATUS whether a mailbox changed since we last looked.
    async fn changed(&mut self, s: &mut Session, path: &str) -> Result<bool, Fail> {
        let Some(known) = self.cache.folder(&self.me(), path)? else { return Ok(true) };
        if known.uidvalidity == 0 {
            return Ok(true);
        }
        let items = if self.caps.condstore {
            "(MESSAGES UIDNEXT UIDVALIDITY HIGHESTMODSEQ)"
        } else {
            "(MESSAGES UIDNEXT UIDVALIDITY)"
        };
        let st = match s.status(path, items).await {
            Ok(st) => st,
            Err(_) => return Ok(true),
        };
        Ok(st.uid_validity != Some(known.uidvalidity)
            || st.uid_next != Some(known.uidnext)
            || st.exists != known.count
            || (self.caps.condstore && st.highest_modseq.unwrap_or(0) != known.modseq))
    }

    fn header_query(&self) -> String {
        let gm = if self.caps.gmail { " X-GM-LABELS X-GM-MSGID" } else { "" };
        format!("(UID FLAGS INTERNALDATE RFC822.SIZE BODYSTRUCTURE {HEADERS}{gm})")
    }

    fn row_from(&self, f: &Fetch, path: &str) -> Option<MessageRow> {
        let uid = f.uid?;
        let h = f.header().map(mime::parse_header).unwrap_or_default();
        let flags: Vec<String> = f.flags().map(|x| flag_text(&x)).collect();
        let labels = labels_of(f).unwrap_or_default();
        let role = if self.caps.gmail && self.plan.path("archive").is_some_and(|p| p == path) {
            gmail_role(&labels, &flags).to_string()
        } else {
            self.plan.role_of(path).to_string()
        };
        let date = h.date.map(|d| d.timestamp()).or_else(|| f.internal_date().map(|d| d.timestamp())).unwrap_or(0);
        let layout = f.bodystructure().map(mime::layout).unwrap_or_default();
        if let (Some(value), Some(from)) = (f.header().and_then(|r| mime::raw_header(r, "Autocrypt")), &h.from) {
            self.emit(Event::Autocrypt { from: from.addr.clone(), value, date });
        }
        let list = f.header().map(list_of).unwrap_or_default();
        Some(MessageRow {
            id: 0,
            account: self.me(),
            mailbox: path.to_string(),
            uid,
            gm_msgid: f.gmail_msg_id().copied(),
            role,
            message_id: h.message_id,
            in_reply_to: h.in_reply_to,
            references: h.references,
            from: h.from.unwrap_or_default(),
            to: h.to,
            cc: h.cc,
            subject: h.subject,
            date,
            size: f.size.unwrap_or(0),
            flags,
            labels,
            parts: layout.parts(),
            preview: String::new(),
            has_body: false,
            list: Some(list),
            reply_to: Some(h.reply_to),
        })
    }

    async fn sync_folder(&mut self, s: &mut Session, path: &str) -> Result<(), Fail> {
        let me = self.me();
        let name = self.plan.folders.iter().find(|f| f.path == path).map(|f| f.name.clone()).unwrap_or(path.into());
        let mb = self.select(s, path).await?;
        if crate::log::on() {
            // Folders by role: their names are yours.
            let role = self
                .plan
                .folders
                .iter()
                .find(|f| f.path == path)
                .map(|f| format!("{:?}", f.role).to_lowercase())
                .unwrap_or_else(|| "folder".into());
            crate::note!("account {}: syncing {role} ({} messages)", self.index, mb.exists);
        }
        let validity = mb.uid_validity.unwrap_or(0);
        let mut known = self.cache.folder(&me, path)?.unwrap_or(FolderRow { path: path.into(), ..Default::default() });
        if known.uidvalidity != 0 && known.uidvalidity != validity {
            let gone = self.cache.clear_mailbox(&me, path)?;
            self.emit(Event::Removed { keys: gone });
            known = FolderRow { path: path.into(), ..Default::default() };
        }
        let had_state = known.uidvalidity != 0;

        // New messages, newest first, in batches.
        let mut have: HashSet<u32> = self.cache.uids(&me, path)?.into_iter().map(|(u, _)| u).collect();
        let uidnext = mb.uid_next.unwrap_or(0);
        let mut fresh = Vec::new();
        if mb.exists > 0 && (uidnext == 0 || uidnext > known.uidnext || have.len() < mb.exists as usize) {
            let from = if had_state { known.uidnext.max(1) } else { 1 };
            let found = search_uids(s, &format!("UID {from}:*")).await?;
            let mut new: Vec<u32> = found.into_iter().filter(|u| *u >= from && !have.contains(u)).collect();
            if had_state && have.len() + new.len() < mb.exists as usize {
                // Something older is missing (an interrupted first sync).
                let all = search_uids(s, "ALL").await?;
                new = all.into_iter().filter(|u| !have.contains(u)).collect();
            }
            new.sort_unstable_by(|a, b| b.cmp(a));
            let total = new.len();
            let query = self.header_query();
            for (n, chunk) in new.chunks(BATCH).enumerate() {
                self.state(State::Syncing { folder: name.clone(), done: n * BATCH, total });
                let fetched: Vec<Fetch> = s.uid_fetch(uid_set(chunk), &query).await?.try_collect().await?;
                let mut rows: Vec<MessageRow> = fetched.iter().filter_map(|f| self.row_from(f, path)).collect();
                self.cache.transaction(|c| {
                    for r in rows.iter_mut() {
                        r.id = c.put(r)?;
                    }
                    Ok(())
                })?;
                have.extend(rows.iter().map(|r| r.uid));
                if self.synced_once {
                    fresh.extend(rows.iter().filter(|r| r.role == "inbox" && !r.has_flag("\\Seen")).cloned());
                }
                self.emit(Event::Rows { account: self.index, rows });
                // Let the UI's requests through between batches.
                if !self.ops.is_empty() {
                    self.run_ops(s).await?;
                    // Renamed or deleted: there's no more of it to fetch here.
                    if !self.plan.has(path) {
                        return Ok(());
                    }
                    self.select(s, path).await?;
                }
            }
        }

        // Flags (and Gmail labels) that changed on other devices.
        if had_state {
            let gm = if self.caps.gmail { " X-GM-LABELS" } else { "" };
            let query = match (self.caps.condstore, mb.highest_modseq) {
                (true, Some(m)) if known.modseq > 0 && m > known.modseq => {
                    Some(format!("(UID FLAGS{gm}) (CHANGEDSINCE {})", known.modseq))
                }
                (true, Some(_)) if known.modseq > 0 => None,
                _ => Some(format!("(UID FLAGS{gm})")),
            };
            if let Some(q) = query
                && mb.exists > 0
            {
                let fetched: Vec<Fetch> = s.uid_fetch("1:*", &q).await?.try_collect().await?;
                let states = self.cache.states(&me, path)?;
                let mut changed = Vec::new();
                for f in &fetched {
                    let Some(uid) = f.uid else { continue };
                    let Some((id, old_flags, old_labels)) = states.get(&uid) else { continue };
                    let mut flags: Vec<String> = f.flags().map(|x| flag_text(&x)).filter(|x| x != "\\Recent").collect();
                    flags.sort();
                    let mut old: Vec<String> =
                        old_flags.split_whitespace().filter(|x| *x != "\\Recent").map(str::to_string).collect();
                    old.sort();
                    let labels = labels_of(f);
                    let labels_changed = labels.as_ref().is_some_and(|l| l.join("\u{1e}") != *old_labels);
                    if labels_changed {
                        // Not Gmail's own, like \\Inbox: those only say where
                        // a message is.
                        let yours = |l: &&str| !l.is_empty() && !l.starts_with('\\');
                        let now: HashSet<&str> =
                            labels.iter().flatten().map(String::as_str).filter(|l| yours(l)).collect();
                        let before: HashSet<&str> = old_labels.split('\u{1e}').filter(yours).collect();
                        self.relist |= now != before;
                    }
                    if flags != old || labels_changed {
                        let role = labels
                            .as_ref()
                            .filter(|_| self.plan.path("archive").is_some_and(|p| p == path))
                            .map(|l| gmail_role(l, &flags));
                        self.cache.set_flags(*id, &flags, labels.as_deref(), role)?;
                        changed.push(*id);
                    }
                }
                if !changed.is_empty() {
                    let rows = changed.iter().filter_map(|id| self.cache.message(*id).ok().flatten()).collect();
                    self.emit(Event::Rows { account: self.index, rows });
                }
            }
        }

        // Messages removed elsewhere.
        if have.len() != mb.exists as usize {
            let on_server: HashSet<u32> =
                if mb.exists == 0 { HashSet::new() } else { search_uids(s, "ALL").await?.into_iter().collect() };
            let gone: Vec<i64> = self
                .cache
                .uids(&me, path)?
                .into_iter()
                .filter(|(u, _)| !on_server.contains(u))
                .map(|(_, id)| id)
                .collect();
            if !gone.is_empty() {
                self.cache.remove(&gone)?;
                self.emit(Event::Removed { keys: gone });
            }
        }

        known.uidvalidity = validity;
        known.uidnext = uidnext;
        known.modseq = mb.highest_modseq.unwrap_or(0);
        known.count = mb.exists;
        self.cache.set_folder_state(&me, &known)?;
        if !fresh.is_empty() {
            fresh.sort_by_key(|r| std::cmp::Reverse(r.date));
            let r = &fresh[0];
            let who = if r.from.name.is_empty() { r.from.addr.clone() } else { r.from.name.clone() };
            let latest = format!("{who} — {}", if r.subject.is_empty() { "(no subject)" } else { &r.subject });
            self.emit(Event::NewMail { account: self.index, count: fresh.len(), latest });
        }
        Ok(())
    }

    // ── bodies ──────────────────────────────────────────────────────────

    /// Fetch bodies for a group of messages in one mailbox with the same
    /// part layout. Returns (id, plain text, html).
    async fn fetch_bodies(
        &mut self,
        s: &mut Session,
        list: &[Wanted],
    ) -> Result<Vec<(i64, String, Option<String>)>, Fail> {
        let Some(first) = list.first() else { return Ok(Vec::new()) };
        let layout = mime::Layout::from_parts(&first.parts);
        let texts: Vec<&mime::Part> = layout.plain.iter().chain(&layout.html).collect();
        if texts.is_empty() {
            return Ok(list.iter().map(|w| (w.id, String::new(), None)).collect());
        }
        self.ensure(s, &first.mailbox).await?;
        // Rows kept before flow was looked for: ask again how their text is.
        let unknown = |w: &Wanted| w.parts.iter().any(|p| p.kind == 'p' && p.flow == Flow::Unknown);
        let query = format!(
            "(UID {}{})",
            texts.iter().map(|p| format!("BODY.PEEK[{}]", p.section)).collect::<Vec<_>>().join(" "),
            if list.iter().any(unknown) { " BODYSTRUCTURE" } else { "" }
        );
        // Same sections across the group; charsets and encodings differ.
        let by_uid: HashMap<u32, &Wanted> = list.iter().map(|w| (w.uid, w)).collect();
        let uids: Vec<u32> = list.iter().map(|w| w.uid).collect();
        let fetched: Vec<Fetch> = s.uid_fetch(uid_set(&uids), &query).await?.try_collect().await?;
        let mut out = Vec::new();
        for f in &fetched {
            let Some(w) = f.uid.and_then(|u| by_uid.get(&u)) else { continue };
            let mut own = mime::Layout::from_parts(&w.parts);
            if let Some(p) = own.plain.as_mut()
                && p.flow == Flow::Unknown
            {
                p.flow = f.bodystructure().map(mime::layout).and_then(|l| l.plain).map(|q| q.flow).unwrap_or_default();
                self.cache.set_parts(w.id, &with_flow(&w.parts, p.flow))?;
            }
            let get = |p: &mime::Part| {
                let path = SectionPath::Part(p.section.split('.').filter_map(|n| n.parse().ok()).collect(), None);
                f.section(&path).map(|b| mime::decode_text(b, p))
            };
            let id = &w.id;
            let plain = own.plain.as_ref().and_then(get);
            let html = own.html.as_ref().and_then(get);
            let body = match (&plain, &html) {
                (Some(p), _) if !p.trim().is_empty() => p.clone(),
                (_, Some(h)) => mime::html_to_text(h),
                (Some(p), None) => p.clone(),
                (None, None) => String::new(),
            };
            out.push((*id, body, html));
        }
        Ok(out)
    }

    /// Find out, for text cached before tuimail read format=flowed, whether
    /// it flows, and join it up if so. One scan of the cache per call; false
    /// once it's all been looked at.
    async fn rewrap(&mut self, s: &mut Session) -> Result<bool, Fail> {
        let Some(from) = self.rewrap_from else { return Ok(false) };
        let (list, next) = self.cache.unknown_flow(&self.me(), from, 2000)?;
        let mut by_box: HashMap<String, Vec<Wanted>> = HashMap::new();
        for w in list {
            by_box.entry(w.mailbox.clone()).or_default().push(w);
        }
        let mut previews = Vec::new();
        for (mailbox, list) in by_box {
            // A mailbox the server won't open is left for another time,
            // rather than taken for a lost connection.
            if self.selected.as_deref() != Some(mailbox.as_str()) {
                let mb =
                    if self.caps.condstore { s.select_condstore(&mailbox).await } else { s.select(&mailbox).await };
                self.selected = None;
                match mb {
                    Ok(_) => self.selected = Some(mailbox.clone()),
                    Err(async_imap::error::Error::No(_) | async_imap::error::Error::Bad(_)) => continue,
                    Err(e) => return Err(e.into()),
                }
            }
            for chunk in list.chunks(250) {
                let by_uid: HashMap<u32, &Wanted> = chunk.iter().map(|w| (w.uid, w)).collect();
                let uids: Vec<u32> = chunk.iter().map(|w| w.uid).collect();
                let fetched: Vec<Fetch> =
                    s.uid_fetch(uid_set(&uids), "(UID BODYSTRUCTURE)").await?.try_collect().await?;
                self.cache.transaction(|c| {
                    for f in &fetched {
                        let Some(w) = f.uid.and_then(|u| by_uid.get(&u)) else { continue };
                        let Some(bs) = f.bodystructure() else { continue };
                        let flow = mime::layout(bs).plain.map(|p| p.flow).unwrap_or_default();
                        c.set_parts(w.id, &with_flow(&w.parts, flow))?;
                        if !flow.is_flowed() {
                            continue;
                        }
                        if let Some((body, html)) = c.body(w.id)? {
                            let body = flow.apply(body);
                            let preview = preview_of(&body);
                            c.set_body(w.id, &body, html.as_deref(), &preview)?;
                            previews.push((w.id, preview));
                        }
                    }
                    Ok(())
                })?;
                // Someone wants something: what's been looked at stays so,
                // and the rest is found again.
                if !self.ops.is_empty() {
                    self.emit(Event::Cached { previews });
                    return Ok(true);
                }
            }
        }
        if !previews.is_empty() {
            self.emit(Event::Cached { previews });
        }
        self.rewrap_from = next;
        Ok(next.is_some())
    }

    fn keep_body(&self, id: i64, body: &str, html: Option<&str>) -> Result<String, Fail> {
        let preview = preview_of(body);
        self.cache.set_body(id, body, html, &preview)?;
        Ok(preview)
    }

    async fn fetch_one_body(&mut self, s: &mut Session, key: i64) -> Result<(), Fail> {
        // A row from before List-Unsubscribe was kept: fetch it now.
        if let Some(row) = self.cache.message(key)?
            && row.list.is_none()
        {
            self.ensure(s, &row.mailbox).await?;
            let query = format!("(UID {LIST_HEADERS})");
            let fetched: Vec<Fetch> = s.uid_fetch(row.uid.to_string(), &query).await?.try_collect().await?;
            let list = fetched.iter().find_map(|f| f.header()).map(list_of).unwrap_or_default();
            self.cache.set_list(key, &list)?;
            if !list.is_empty() {
                self.emit(Event::List { key, list });
            }
        }
        if let Some((body, html)) = self.cache.body(key)? {
            self.emit(Event::Body { key, body, html });
            return Ok(());
        }
        let Some(row) = self.cache.message(key)? else {
            self.emit(Event::BodyFailed { key, error: "message is gone".into() });
            return Ok(());
        };
        let w = Wanted { id: key, mailbox: row.mailbox, uid: row.uid, parts: row.parts };
        let got = self.fetch_bodies(s, std::slice::from_ref(&w)).await?;
        match got.into_iter().next() {
            Some((id, body, html)) => {
                self.keep_body(id, &body, html.as_deref())?;
                self.emit(Event::Body { key, body, html });
            }
            None => self.emit(Event::BodyFailed { key, error: "the server didn't send it".into() }),
        }
        Ok(())
    }

    /// Every header of a message, as it was sent. Not kept: they're big,
    /// and seldom looked at.
    async fn fetch_headers(&mut self, s: &mut Session, key: i64) -> Result<String, Fail> {
        let row = self.cache.message(key)?.ok_or(Fail::No("the message is gone".into()))?;
        self.ensure(s, &row.mailbox).await?;
        let fetched: Vec<Fetch> =
            s.uid_fetch(row.uid.to_string(), "(UID BODY.PEEK[HEADER])").await?.try_collect().await?;
        let Some(raw) = fetched.iter().find_map(|f| f.header()) else {
            // A connection that closes reads as an empty answer: ask which.
            s.noop().await?;
            return Err(Fail::No("the server didn't send them".into()));
        };
        Ok(String::from_utf8_lossy(raw).into_owned())
    }

    /// Ask where mail kept from before Reply-To was fetched wants its
    /// replies, a batch at a time. False when it's all known.
    async fn learn_reply_to(&mut self, s: &mut Session) -> Result<bool, Fail> {
        let unknown = self.cache.unknown_reply_to(&self.me(), 500)?;
        if unknown.is_empty() {
            self.reply_to_done = true;
            return Ok(false);
        }
        let mut boxes: HashMap<String, HashMap<u32, i64>> = HashMap::new();
        for (id, mailbox, uid) in unknown {
            boxes.entry(mailbox).or_default().insert(uid, id);
        }
        for (mailbox, mut ids) in boxes {
            self.ensure(s, &mailbox).await?;
            let uids: Vec<u32> = ids.keys().copied().collect();
            let query = "(UID BODY.PEEK[HEADER.FIELDS (REPLY-TO)])";
            let fetched: Vec<Fetch> = s.uid_fetch(uid_set(&uids), query).await?.try_collect().await?;
            let mut known: Vec<(i64, Vec<Addr>)> = Vec::new();
            for f in &fetched {
                let Some(id) = f.uid.and_then(|u| ids.remove(&u)) else { continue };
                known.push((id, f.header().map(|h| mime::parse_header(h).reply_to).unwrap_or_default()));
            }
            if !ids.is_empty() {
                // A connection that closes reads as a short answer: ask
                // which, before taking the rest to be gone.
                s.noop().await?;
                known.extend(ids.into_values().map(|id| (id, Vec::new())));
            }
            self.cache.transaction(|c| known.iter().try_for_each(|(id, to)| c.set_reply_to(*id, to)))?;
            known.retain(|(_, to)| !to.is_empty());
            if !known.is_empty() {
                self.emit(Event::ReplyTo { found: known });
            }
        }
        Ok(true)
    }

    /// Fetch one batch of the last year's bodies. False when done.
    async fn backfill(&mut self, s: &mut Session) -> Result<bool, Fail> {
        let since = chrono::Utc::now().timestamp() - BODY_DAYS * 86_400;
        let wanted = self.cache.wanted(&self.me(), since, 120)?;
        if wanted.is_empty() {
            self.backfill_done = true;
            return Ok(false);
        }
        self.state(State::Syncing { folder: "Message text".into(), done: 0, total: 0 });
        // Group by mailbox and part layout so each group is one FETCH.
        let mut groups: HashMap<(String, String), Vec<Wanted>> = HashMap::new();
        let mut skipped = Vec::new();
        for w in wanted {
            let layout = mime::Layout::from_parts(&w.parts);
            let big = layout.plain.iter().chain(&layout.html).any(|p| p.size > BODY_MAX);
            if big {
                skipped.push(w.id);
                continue;
            }
            let key = layout.plain.iter().chain(&layout.html).map(|p| p.section.as_str()).collect::<Vec<_>>().join(",");
            groups.entry((w.mailbox.clone(), key)).or_default().push(w);
        }
        for id in skipped {
            // Leave it for when it's opened.
            self.cache.no_body(id)?;
        }
        let mut previews = Vec::new();
        for (_, list) in groups {
            for chunk in list.chunks(40) {
                let got = self.fetch_bodies(s, chunk).await?;
                let returned: HashSet<i64> = got.iter().map(|g| g.0).collect();
                self.cache.transaction(|c| {
                    for (id, body, html) in &got {
                        let preview = preview_of(body);
                        c.set_body(*id, body, html.as_deref(), &preview)?;
                        previews.push((*id, preview));
                    }
                    for w in chunk.iter().filter(|w| !returned.contains(&w.id)) {
                        c.no_body(w.id)?;
                    }
                    Ok(())
                })?;
                if !self.ops.is_empty() {
                    self.emit(Event::Cached { previews: std::mem::take(&mut previews) });
                    return Ok(true);
                }
            }
        }
        self.emit(Event::Cached { previews });
        Ok(true)
    }

    async fn fetch_attachment(&mut self, s: &mut Session, key: i64, section: &str, dest: &PathBuf) -> Result<(), Fail> {
        let row = self.cache.message(key)?.ok_or(Fail::Net("message is gone".into()))?;
        let part = row.parts.iter().find(|p| p.section == section).cloned();
        let encoding = part.map(|p| p.encoding).unwrap_or_default();
        self.ensure(s, &row.mailbox).await?;
        let fetched: Vec<Fetch> =
            s.uid_fetch(row.uid.to_string(), format!("(UID BODY.PEEK[{section}])")).await?.try_collect().await?;
        let path = SectionPath::Part(section.split('.').filter_map(|n| n.parse().ok()).collect(), None);
        // No section: the whole message.
        let bytes = fetched
            .iter()
            .find_map(|f| if section.is_empty() { f.body() } else { f.section(&path) })
            .ok_or(Fail::Net("the server didn't send it".into()))?;
        let data = mime::decode_binary(bytes, &encoding);
        if let Some(dir) = dest.parent() {
            std::fs::create_dir_all(dir)?;
        }
        std::fs::write(dest, data)?;
        Ok(())
    }

    // ── changes ─────────────────────────────────────────────────────────

    /// Change flags or labels of a message, or of a set of them (`uid_set`).
    /// Not the library's own, which takes a refusal for success.
    async fn store(&mut self, s: &mut Session, uids: impl std::fmt::Display, what: &str) -> Result<(), Fail> {
        run_codes(s, &format!("UID STORE {uids} {what}")).await.map(|_| ())
    }

    async fn store_flags(
        &mut self,
        s: &mut Session,
        uids: impl std::fmt::Display,
        (add, remove): (&[&str], &[&str]),
    ) -> Result<(), Fail> {
        for (sign, flags) in [('+', add), ('-', remove)] {
            if !flags.is_empty() {
                self.store(s, &uids, &format!("{sign}FLAGS.SILENT ({})", flags.join(" "))).await?;
            }
        }
        Ok(())
    }

    async fn expunge_uids(&mut self, s: &mut Session, uids: impl std::fmt::Display) -> Result<(), Fail> {
        self.store(s, &uids, "+FLAGS.SILENT (\\Deleted)").await?;
        if self.caps.uidplus {
            let _: Vec<u32> = s.uid_expunge(uids.to_string()).await?.try_collect().await?;
        } else {
            let _: Vec<u32> = s.expunge().await?.try_collect().await?;
        }
        Ok(())
    }

    /// Move a message; returns its UID in the new mailbox if the server said.
    async fn move_uid(&mut self, s: &mut Session, from: &str, uid: u32, to: &str) -> Result<Option<u32>, Fail> {
        Ok(self.move_uids(s, from, &[uid], to).await?.get(&uid).copied())
    }

    /// Move messages; returns their old and new UIDs, as far as the server
    /// said.
    async fn move_uids(
        &mut self,
        s: &mut Session,
        from: &str,
        uids: &[u32],
        to: &str,
    ) -> Result<HashMap<u32, u32>, Fail> {
        self.ensure(s, from).await?;
        let set = uid_set(uids);
        let map = if self.caps.mv {
            run_codes(s, &format!("UID MOVE {set} {}", quote(to))).await?
        } else {
            let map = run_codes(s, &format!("UID COPY {set} {}", quote(to))).await?;
            self.store(s, &set, "+FLAGS.SILENT (\\Deleted)").await?;
            if self.caps.uidplus {
                let _: Vec<u32> = s.uid_expunge(&set).await?.try_collect().await?;
            }
            map
        };
        Ok(map.into_iter().collect())
    }

    /// Find a message in a mailbox by its Gmail id or Message-ID.
    async fn locate(&mut self, s: &mut Session, mailbox: &str, row: &MessageRow) -> Result<Option<u32>, Fail> {
        self.select(s, mailbox).await?;
        let q = match (row.gm_msgid, row.message_id.is_empty()) {
            (Some(g), _) if self.caps.gmail => format!("X-GM-MSGID {g}"),
            (_, false) => format!("HEADER Message-ID {}", quote(&row.message_id)),
            _ => return Ok(None),
        };
        Ok(search_uids(s, &q).await?.into_iter().max())
    }

    /// Fetch messages' flags and labels and record them: (UID, id) each.
    async fn refresh_rows(&mut self, s: &mut Session, mailbox: &str, rows: &[(u32, i64)]) -> Result<(), Fail> {
        self.ensure(s, mailbox).await?;
        let gm = if self.caps.gmail { " X-GM-LABELS" } else { "" };
        let uids: Vec<u32> = rows.iter().map(|r| r.0).collect();
        let fetched: Vec<Fetch> = s.uid_fetch(uid_set(&uids), format!("(UID FLAGS{gm})")).await?.try_collect().await?;
        for (uid, id) in rows {
            let Some(f) = fetched.iter().find(|f| f.uid == Some(*uid)) else { continue };
            let flags: Vec<String> = f.flags().map(|x| flag_text(&x)).collect();
            let labels = labels_of(f);
            let role = if self.caps.gmail && self.plan.path("archive").is_some_and(|p| p == mailbox) {
                labels.as_ref().map(|l| gmail_role(l, &flags).to_string())
            } else {
                Some(self.plan.role_of(mailbox).to_string())
            };
            self.cache.set_flags(*id, &flags, labels.as_deref(), role.as_deref())?;
        }
        Ok(())
    }

    async fn apply(&mut self, s: &mut Session, c: &Change) -> Result<(), Fail> {
        let Some(row) = self.cache.message(c.key)? else { return Ok(()) };
        let mut mailbox = row.mailbox.clone();
        let mut uid = row.uid;

        // Flags first: they travel with the message if it moves.
        let (add, remove) = c.flags();
        if !add.is_empty() || !remove.is_empty() {
            self.ensure(s, &mailbox).await?;
            self.store_flags(s, uid, (&add, &remove)).await?;
            self.cache.set_flags(row.id, &with_flags(&row.flags, &add, &remove), None, None)?;
        }

        // Gmail labels.
        if self.caps.gmail && (!c.add_labels.is_empty() || !c.remove_labels.is_empty()) {
            let all = self.plan.path("archive").cloned();
            if all.as_deref() == Some(mailbox.as_str()) {
                self.ensure(s, &mailbox).await?;
                for what in label_changes(c) {
                    self.store(s, uid, &what).await?;
                }
                self.refresh_rows(s, &mailbox, &[(uid, row.id)]).await?;
            }
        }

        // Folder.
        let target: Option<String> = match c.role {
            Some(Role::Folder) => c.mailbox.clone(),
            Some(r) => Some(role_name(r).to_string()),
            None => None,
        };
        if let Some(target) = target.filter(|_| !c.expunge) {
            if self.caps.gmail {
                self.gmail_move(s, &row, &target).await?;
            } else {
                let dest = self.destination(s, c.role == Some(Role::Folder), &target).await?;
                if dest != mailbox {
                    let new_uid = match self.move_uid(s, &mailbox, uid, &dest).await? {
                        Some(u) => Some(u),
                        None => self.locate(s, &dest, &row).await?,
                    };
                    match new_uid {
                        Some(u) => {
                            let role = self.plan.role_of(&dest).to_string();
                            self.cache.relocate(row.id, &dest, u, &role)?;
                            mailbox = dest;
                            uid = u;
                        }
                        None => {
                            // We'll meet it again when that folder syncs.
                            self.cache.remove(&[row.id])?;
                            self.emit(Event::Removed { keys: vec![row.id] });
                            self.dirty.push(dest);
                            return Ok(());
                        }
                    }
                }
            }
        }

        if c.expunge {
            let row = self.cache.message(c.key)?.unwrap_or(row);
            self.delete_forever(s, &row).await?;
            self.cache.remove(&[row.id])?;
        }
        let _ = (mailbox, uid);
        Ok(())
    }

    /// The mailbox a move ends in, away from Gmail: the one named, or the
    /// one with that role.
    async fn destination(&mut self, s: &mut Session, named: bool, target: &str) -> Result<String, Fail> {
        if named {
            return Ok(target.to_string());
        }
        match self.plan.path(target).cloned() {
            Some(p) => Ok(p),
            None if target == "archive" || target == "spam" => {
                // Made the first time it's needed, as other apps do.
                let name = if target == "archive" { "Archive" } else { "Junk" };
                s.create(name).await?;
                self.plan(s).await?;
                Ok(self.plan.path(target).cloned().unwrap_or_else(|| name.into()))
            }
            None => Err(Fail::No(format!("this account has no {target} folder"))),
        }
    }

    /// Make the same change to many messages, with a command or two for
    /// each mailbox they're in. False, with nothing done, if this change
    /// has to be made one message at a time.
    async fn apply_all(&mut self, s: &mut Session, group: &[Change]) -> Result<bool, Fail> {
        let c = &group[0];
        let mut boxes: Vec<(String, Vec<MessageRow>)> = Vec::new();
        for c in group {
            let Some(row) = self.cache.message(c.key)? else { continue };
            match boxes.iter_mut().find(|(b, _)| *b == row.mailbox) {
                Some((_, rows)) => rows.push(row),
                None => boxes.push((row.mailbox.clone(), vec![row])),
            }
        }
        let all_mail = self.plan.path("archive").filter(|_| self.caps.gmail).cloned();
        let within = |these: &[Option<&String>]| boxes.iter().all(|(b, _)| these.contains(&Some(b)));
        let dest = match c.role.filter(|_| !c.expunge) {
            None => None,
            Some(r @ (Role::Trash | Role::Spam)) if self.caps.gmail => {
                let name = role_name(r);
                Some(self.plan.path(name).cloned().ok_or(Fail::No(format!("no {name} folder")))?)
            }
            // A label to put on or take off, in All Mail. Out of Trash or
            // Spam, each has to be looked for where it went.
            Some(Role::Inbox | Role::Archive) if self.caps.gmail && within(&[all_mail.as_ref()]) => None,
            Some(_) if self.caps.gmail => return Ok(false),
            Some(Role::Folder) => c.mailbox.clone(),
            Some(r) => Some(self.destination(s, false, role_name(r)).await?),
        };
        // Without UIDPLUS the server doesn't say where they went; and in
        // Gmail, only what's in Trash or Spam is deleted there and then.
        if (dest.is_some() && !self.caps.uidplus)
            || (c.expunge && self.caps.gmail && !within(&[self.plan.path("trash"), self.plan.path("spam")]))
        {
            return Ok(false);
        }
        let (add, remove) = c.flags();
        for (mailbox, rows) in &boxes {
            let uids: Vec<u32> = rows.iter().map(|r| r.uid).collect();
            let set = uid_set(&uids);
            // Flags first: they travel with the messages if those move.
            if !add.is_empty() || !remove.is_empty() {
                self.ensure(s, mailbox).await?;
                self.store_flags(s, &set, (&add, &remove)).await?;
                self.cache.transaction(|k| {
                    rows.iter().try_for_each(|r| k.set_flags(r.id, &with_flags(&r.flags, &add, &remove), None, None))
                })?;
            }
            if all_mail.as_ref() == Some(mailbox) {
                let mut labels = label_changes(c);
                match c.role.filter(|_| !c.expunge) {
                    Some(Role::Inbox) => labels.push("+X-GM-LABELS (\\Inbox)".into()),
                    Some(Role::Archive) => labels.push("-X-GM-LABELS (\\Inbox)".into()),
                    _ => {}
                }
                if !labels.is_empty() {
                    self.ensure(s, mailbox).await?;
                    for what in &labels {
                        self.store(s, &set, what).await?;
                    }
                    let rows: Vec<(u32, i64)> = rows.iter().map(|r| (r.uid, r.id)).collect();
                    self.refresh_rows(s, mailbox, &rows).await?;
                }
            }
            if let Some(dest) = dest.as_ref().filter(|d| *d != mailbox) {
                let moved = self.move_uids(s, mailbox, &uids, dest).await?;
                let role = self.plan.role_of(dest).to_string();
                self.cache.transaction(|k| {
                    rows.iter()
                        .filter_map(|r| Some((r.id, *moved.get(&r.uid)?)))
                        .try_for_each(|(id, uid)| k.relocate(id, dest, uid, &role))
                })?;
                // Any it said nothing about weren't there to move. Wherever
                // they are, we'll meet them again when that folder syncs.
                let gone: Vec<i64> = rows.iter().filter(|r| !moved.contains_key(&r.uid)).map(|r| r.id).collect();
                if !gone.is_empty() {
                    self.cache.remove(&gone)?;
                    self.emit(Event::Removed { keys: gone });
                    self.dirty.push(dest.clone());
                }
            }
            if c.expunge {
                self.ensure(s, mailbox).await?;
                self.expunge_uids(s, &set).await?;
                self.cache.remove(&rows.iter().map(|r| r.id).collect::<Vec<_>>())?;
            }
        }
        Ok(true)
    }

    async fn delete_forever(&mut self, s: &mut Session, row: &MessageRow) -> Result<(), Fail> {
        let trash = self.plan.path("trash").cloned();
        let spam = self.plan.path("spam").cloned();
        let in_bin = Some(&row.mailbox) == trash.as_ref() || Some(&row.mailbox) == spam.as_ref();
        if self.caps.gmail && !in_bin {
            // In Gmail, expunging from All Mail only takes labels away; the
            // message has to go through the Trash.
            let trash = trash.ok_or(Fail::No("this account has no Trash".into()))?;
            let new_uid = match self.move_uid(s, &row.mailbox, row.uid, &trash).await? {
                Some(u) => Some(u),
                None => self.locate(s, &trash, row).await?,
            };
            if let Some(u) = new_uid {
                self.ensure(s, &trash).await?;
                self.expunge_uids(s, u).await?;
            }
            return Ok(());
        }
        self.ensure(s, &row.mailbox).await?;
        self.expunge_uids(s, row.uid).await
    }

    async fn gmail_move(&mut self, s: &mut Session, row: &MessageRow, target: &str) -> Result<(), Fail> {
        let all = self.plan.path("archive").cloned().ok_or(Fail::No("no All Mail folder".into()))?;
        let cur = row.mailbox.clone();
        match target {
            "trash" | "spam" => {
                let dest = self.plan.path(target).cloned().ok_or(Fail::No(format!("no {target} folder")))?;
                if dest == cur {
                    return Ok(());
                }
                let new_uid = match self.move_uid(s, &cur, row.uid, &dest).await? {
                    Some(u) => Some(u),
                    None => self.locate(s, &dest, row).await?,
                };
                match new_uid {
                    Some(u) => self.cache.relocate(row.id, &dest, u, target)?,
                    None => {
                        self.cache.remove(&[row.id])?;
                        self.emit(Event::Removed { keys: vec![row.id] });
                    }
                }
            }
            "inbox" | "archive" | "sent" | "drafts" => {
                let mut uid = row.uid;
                if cur != all {
                    // Out of Trash or Spam: back into the Inbox, then find it
                    // in All Mail.
                    self.move_uid(s, &cur, row.uid, "INBOX").await?;
                    match self.locate(s, &all, row).await? {
                        Some(u) => {
                            self.cache.relocate(row.id, &all, u, "inbox")?;
                            uid = u;
                        }
                        None => {
                            self.cache.remove(&[row.id])?;
                            self.emit(Event::Removed { keys: vec![row.id] });
                            return Ok(());
                        }
                    }
                }
                self.ensure(s, &all).await?;
                match target {
                    "inbox" => self.store(s, uid, "+X-GM-LABELS (\\Inbox)").await?,
                    "archive" => self.store(s, uid, "-X-GM-LABELS (\\Inbox)").await?,
                    _ => {}
                }
                self.refresh_rows(s, &all, &[(uid, row.id)]).await?;
            }
            _ => {}
        }
        Ok(())
    }

    /// Gmail and Outlook.com put what you send in Sent themselves; for the
    /// rest, look for it first so a server that does too doesn't end up
    /// with two.
    async fn file_sent(&mut self, s: &mut Session, raw: &[u8], message_id: &str) -> Result<(), Fail> {
        if !message_id.is_empty() {
            self.drop_drafts(s, message_id).await?;
        }
        let Some(sent) = self.plan.path("sent").cloned() else { return Ok(()) };
        let watch = if self.caps.gmail { self.plan.primary.clone() } else { sent.clone() };
        if !self.caps.gmail && !self.account.provider.files_sent() {
            self.select(s, &sent).await?;
            let there = !message_id.is_empty()
                && !search_uids(s, &format!("HEADER Message-ID {}", quote(message_id))).await?.is_empty();
            if !there {
                s.append(&sent, Some("(\\Seen)"), None, raw).await?;
            }
        }
        self.dirty.push(watch);
        Ok(())
    }

    /// Once a message is sent, the drafts it was saved as go: they share
    /// its Message-ID. Ask the server, since a draft saved moments ago may
    /// not be in the cache yet.
    async fn drop_drafts(&mut self, s: &mut Session, message_id: &str) -> Result<(), Fail> {
        let Some(drafts) = self.plan.path("drafts").cloned() else { return Ok(()) };
        self.ensure(s, &drafts).await?;
        let uids = search_uids(s, &format!("HEADER Message-ID {}", quote(message_id))).await?;
        for uid in uids {
            let row = MessageRow {
                account: self.me(),
                mailbox: drafts.clone(),
                uid,
                message_id: message_id.to_string(),
                role: "drafts".into(),
                ..Default::default()
            };
            let _ = self.delete_forever(s, &row).await;
        }
        for row in self.cache.drafts_with(&self.me(), message_id)? {
            self.cache.remove(&[row.id])?;
            self.emit(Event::Removed { keys: vec![row.id] });
        }
        Ok(())
    }

    async fn store_draft(&mut self, s: &mut Session, raw: &[u8], replace: Option<i64>) -> Result<(), Fail> {
        let drafts = self.plan.path("drafts").cloned().ok_or(Fail::Net("this account has no Drafts folder".into()))?;
        s.append(&drafts, Some("(\\Draft \\Seen)"), None, raw).await?;
        self.selected = None;
        if let Some(old) = replace.and_then(|k| self.cache.message(k).ok().flatten())
            && self.delete_forever(s, &old).await.is_ok()
        {
            self.cache.remove(&[old.id])?;
            self.emit(Event::Removed { keys: vec![old.id] });
        }
        let path = if self.caps.gmail { self.plan.primary.clone() } else { drafts };
        self.dirty.push(path);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    use crate::account::AccountConfig;
    use crate::data::Addr;
    use std::sync::mpsc::Receiver;

    fn wait(rx: &Receiver<Event>, secs: u64, what: &str, mut want: impl FnMut(&Event) -> bool) -> Event {
        let deadline = Instant::now() + Duration::from_secs(secs);
        loop {
            let left = deadline.saturating_duration_since(Instant::now());
            match rx.recv_timeout(left) {
                Ok(e) => {
                    if let Event::State { state: State::Offline(m) | State::Refused(m), .. } = &e {
                        panic!("worker went offline: {m}");
                    }
                    if want(&e) {
                        return e;
                    }
                }
                Err(_) => panic!("timed out waiting for {what}"),
            }
        }
    }

    fn seed(subject: &str, body: &str, from: &str, id: &str, reply_to: &str, attach: bool) -> Vec<u8> {
        let from = Addr::new("Ann Example", from);
        let to = [Addr::new("", "me@localhost")];
        let refs: Vec<String> = if reply_to.is_empty() { vec![] } else { vec![reply_to.to_string()] };
        mime::build(&mime::Outgoing {
            from: &from,
            to: &to,
            cc: &[],
            bcc: &[],
            subject,
            body,
            html: None,
            message_id: id,
            in_reply_to: reply_to,
            references: &refs,
            date: chrono::Local::now(),
            attachments: if attach { vec![("notes.txt".into(), b"seed potatoes, twine".to_vec())] } else { vec![] },
        })
    }

    #[test]
    fn imap_signs_in_with_a_token() {
        use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
        let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
        rt.block_on(async {
            for accept in [true, false] {
                let (client, server) = tokio::io::duplex(1 << 16);
                let srv = tokio::spawn(async move {
                    let (r, mut w) = tokio::io::split(server);
                    let mut r = BufReader::new(r);
                    w.write_all(b"* OK IMAP4rev1 ready\r\n").await.unwrap();
                    let mut line = String::new();
                    r.read_line(&mut line).await.unwrap();
                    let (tag, rest) = line.split_once(' ').unwrap();
                    assert_eq!(rest, "AUTHENTICATE XOAUTH2\r\n");
                    let tag = tag.to_string();
                    w.write_all(b"+ \r\n").await.unwrap();
                    let mut sasl = String::new();
                    r.read_line(&mut sasl).await.unwrap();
                    if accept {
                        w.write_all(format!("{tag} OK AUTHENTICATE completed.\r\n").as_bytes()).await.unwrap();
                    } else {
                        // The details of a refusal, answered with an empty line.
                        w.write_all(b"+ eyJzdGF0dXMiOiI0MDEifQ==\r\n").await.unwrap();
                        let mut empty = String::new();
                        r.read_line(&mut empty).await.unwrap();
                        assert_eq!(empty, "\r\n");
                        w.write_all(format!("{tag} NO AUTHENTICATE failed.\r\n").as_bytes()).await.unwrap();
                    }
                    sasl
                });
                let mut c = async_imap::Client::new(client);
                c.read_response().await.unwrap();
                let got =
                    c.authenticate("XOAUTH2", Xoauth2(Some(crate::oauth::xoauth2("ada@outlook.com", "T0K")))).await;
                assert_eq!(got.is_ok(), accept);
                if !accept {
                    assert!(matches!(got, Err((async_imap::error::Error::No(_), _))));
                }
                let sasl = srv.await.unwrap();
                assert_eq!(
                    mime::decode_binary(sasl.trim_end().as_bytes(), "base64"),
                    b"user=ada@outlook.com\x01auth=Bearer T0K\x01\x01"
                );
            }
        });
    }

    /// One message the library can't read, between two it can: all three
    /// arrive, and the connection goes on.
    #[test]
    fn one_odd_message_doesnt_stop_the_rest() {
        use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
        let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
        let odd = "* 2 FETCH (UID 12 FLAGS () BODYSTRUCTURE ((\"TEXT\" \"PLAIN\" () NIL NIL NIL 40 NIL)\
                   (\"IMAGE\" \"PNG\" (\"NAME\" \"a \"b\".png\") NIL NIL \"BASE64\" 9) \"MIXED\"))\r\n";
        let talk = |mended: bool| {
            rt.block_on(async move {
                let (client, server) = tokio::io::duplex(64);
                let srv = tokio::spawn(async move {
                    let (r, mut w) = tokio::io::split(server);
                    let mut r = BufReader::new(r);
                    w.write_all(b"* OK ready\r\n").await.unwrap();
                    let mut line = String::new();
                    while r.read_line(&mut line).await.unwrap_or(0) > 0 {
                        let tag = line.split(' ').next().unwrap().to_string();
                        let mut say = String::new();
                        if line.contains("FETCH") {
                            say += "* 1 FETCH (UID 11 FLAGS ())\r\n";
                            say += odd;
                            say += "* 3 FETCH (UID 13 FLAGS ())\r\n";
                        }
                        say += &format!("{tag} OK done\r\n");
                        if w.write_all(say.as_bytes()).await.is_err() {
                            return;
                        }
                        line.clear();
                    }
                });
                // The same either way, so the test shows what the mending does.
                let got = if mended {
                    let mut c = async_imap::Client::new(Mended::new(client));
                    c.read_response().await.unwrap();
                    let mut s = c.login("ada", "pw").await.map_err(|e| e.0).unwrap();
                    let got: Result<Vec<Fetch>, _> = s.uid_fetch("1:*", "(UID)").await.unwrap().try_collect().await;
                    s.noop().await.expect("the connection goes on");
                    got
                } else {
                    let mut c = async_imap::Client::new(client);
                    c.read_response().await.unwrap();
                    let mut s = c.login("ada", "pw").await.map_err(|e| e.0).unwrap();
                    s.uid_fetch("1:*", "(UID)").await.unwrap().try_collect().await
                };
                srv.abort();
                got
            })
        };
        let error = talk(false).expect_err("by itself, the library gives up");
        assert!(error.to_string().contains("PLAIN"), "and quotes the mail: {error}");
        assert_eq!(said(&error), "the server sent something tuimail can't read");
        let got = talk(true).unwrap();
        assert_eq!(got.iter().filter_map(|f| f.uid).collect::<Vec<_>>(), [11, 12, 13]);
        let l = mime::layout(got[1].bodystructure().unwrap());
        assert_eq!(l.plain.unwrap().section, "1");
        assert_eq!(l.attachments.len(), 1);
    }

    /// What the made-up server says to a command.
    enum Say {
        /// These lines, then OK.
        Ok(String),
        No,
        /// Nothing: it hangs up.
        Bye,
    }

    /// A worker for a made-up Gmail with `n` unread messages in All Mail,
    /// UIDs from 1, none with its text here yet.
    fn gmail_worker(n: u32) -> (Worker, UnboundedSender<Op>, Receiver<Event>, Vec<i64>) {
        let cfg = AccountConfig { address: "me@gmail.com".into(), ..Default::default() };
        let account = Account::from_config(&cfg).unwrap();
        let cache = Cache::memory();
        let part = mime::Part {
            kind: 'p',
            section: "1".into(),
            mime: "text/plain".into(),
            charset: None,
            encoding: "7bit".into(),
            size: 5,
            name: String::new(),
            cid: String::new(),
            flow: Flow::Fixed,
        };
        let row = |uid| MessageRow {
            account: "me@gmail.com".into(),
            mailbox: "All".into(),
            uid,
            gm_msgid: Some(uid.into()),
            role: "inbox".into(),
            labels: vec!["\\Inbox".into()],
            parts: vec![part.clone()],
            list: Some(String::new()),
            reply_to: Some(Vec::new()),
            ..Default::default()
        };
        let keys = (1..=n).map(|uid| cache.put(&row(uid)).unwrap()).collect();
        let (tx, events) = std::sync::mpsc::channel();
        let (ops, rx) = unbounded_channel();
        let mut w = Worker::new(0, account, Secret::Password("pw".into()), cache, tx, rx);
        w.caps = Caps { gmail: true, condstore: false, mv: true, uidplus: true, idle: true };
        let listed: Vec<Listed> =
            listed(&[("\\All", "All"), ("\\Trash", "Bin"), ("\\Junk", "Spam"), ("\\HasNoChildren", "INBOX")]);
        w.plan = build_plan(&listed, true).0;
        (w, ops, events, keys)
    }

    /// Run what the worker was asked to do against a server that answers
    /// with `answer`: the commands it got, and how that ended.
    fn against(
        w: &mut Worker,
        mut answer: impl FnMut(&str) -> Say + Send + 'static,
    ) -> (Vec<String>, Result<(), Fail>) {
        use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
        let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
        rt.block_on(async {
            let (client, server) = tokio::io::duplex(1 << 16);
            let srv = tokio::spawn(async move {
                let (r, mut out) = tokio::io::split(server);
                let mut r = BufReader::new(r);
                out.write_all(b"* OK ready\r\n").await.unwrap();
                let (mut line, mut got) = (String::new(), Vec::new());
                while r.read_line(&mut line).await.unwrap_or(0) > 0 {
                    let (tag, command) = line.trim_end().split_once(' ').unwrap();
                    let say = if command.starts_with("LOGIN") {
                        Say::Ok(String::new())
                    } else {
                        got.push(command.to_string());
                        answer(command)
                    };
                    let text = match say {
                        Say::Ok(lines) => format!("{lines}{tag} OK done\r\n"),
                        Say::No => format!("{tag} NO not this one\r\n"),
                        Say::Bye => return got,
                    };
                    out.write_all(text.as_bytes()).await.unwrap();
                    line.clear();
                }
                got
            });
            let wire: Box<dyn Wire> = Box::new(client);
            let mut c = async_imap::Client::new(Mended::new(wire));
            c.read_response().await.unwrap();
            let mut s = c.login("me", "pw").await.map_err(|e| e.0).unwrap();
            w.selected = None;
            let mut end = w.run_ops(&mut s).await;
            if end.is_ok() && std::mem::take(&mut w.refresh) {
                end = w.sync_all(&mut s, false).await;
            }
            while end.is_ok() && !w.reply_to_done {
                end = w.learn_reply_to(&mut s).await.map(|_| ());
            }
            drop(s);
            (srv.await.unwrap(), end)
        })
    }

    fn applied(events: &Receiver<Event>) -> Vec<(i64, Option<String>)> {
        let of = |e| if let Event::Applied { key, error, .. } = e { Some((key, error)) } else { None };
        events.try_iter().filter_map(of).collect()
    }

    /// Ask for the same change to all of these, the way the UI does.
    fn ask(w: &Worker, ops: &UnboundedSender<Op>, keys: &[i64], what: Change) {
        let mut changes: Vec<Change> = keys.iter().map(|&key| Change { key, ..what.clone() }).collect();
        w.cache.keep_changes("me@gmail.com", &mut changes).unwrap();
        changes.into_iter().for_each(|c| ops.send(Op::Change(c)).unwrap());
    }

    const READ: &str = "+FLAGS.SILENT (\\Seen)";

    #[test]
    fn many_changes_go_together_and_an_opened_message_before_them() {
        let (mut w, ops, events, keys) = gmail_worker(600);
        ask(&w, &ops, &keys, Change { seen: Some(true), ..Default::default() });
        // Two are opened while the first command is under way.
        let (reader, opened) = (ops.clone(), [keys[500], keys[6]]);
        let mut first = true;
        let (got, end) = against(&mut w, move |command| {
            if command.starts_with("UID STORE") && std::mem::take(&mut first) {
                opened.iter().for_each(|k| reader.send(Op::Body(*k)).unwrap());
            }
            let uid = command.strip_prefix("UID FETCH ").and_then(|c| c.split(' ').next());
            Say::Ok(uid.map(|u| format!("* 1 FETCH (UID {u} BODY[1] {{5}}\r\nhello)\r\n")).unwrap_or_default())
        });
        end.unwrap();
        let want = [
            "SELECT \"All\"".to_string(),
            format!("UID STORE 1:250 {READ}"),
            // The one on screen now, then the one before it.
            "UID FETCH 7 (UID BODY.PEEK[1])".into(),
            "UID FETCH 501 (UID BODY.PEEK[1])".into(),
            format!("UID STORE 251:500 {READ}"),
            format!("UID STORE 501:600 {READ}"),
        ];
        assert_eq!(got, want);
        let told = applied(&events);
        assert_eq!(told.len(), 600);
        assert!(told.iter().all(|(_, e)| e.is_none()));
        assert!(keys.iter().all(|k| w.cache.message(*k).unwrap().unwrap().has_flag("\\Seen")));
        assert!(w.cache.unsent("me@gmail.com").unwrap().is_empty());
    }

    #[test]
    fn all_headers_come_ahead_of_changes_and_leave_the_mail_unread() {
        let (mut w, ops, events, keys) = gmail_worker(2);
        ask(&w, &ops, &keys, Change { flagged: Some(true), ..Default::default() });
        ops.send(Op::Headers(keys[0])).unwrap();
        ops.send(Op::Headers(keys[1])).unwrap();
        ops.send(Op::Headers(999)).unwrap();
        let head = "Received: from a\r\n\tby b\r\nSubject: Caf\u{e9}\r\n\r\n";
        let (got, end) = against(&mut w, move |command| match command {
            c if c.starts_with("UID FETCH 1 ") => {
                Say::Ok(format!("* 1 FETCH (UID 1 BODY[HEADER] {{{}}}\r\n{head})\r\n", head.len()))
            }
            c if c.starts_with("UID FETCH") => Say::No,
            _ => Say::Ok(String::new()),
        });
        end.unwrap();
        // PEEK: looking at the headers doesn't mark the message read.
        let want = [
            "SELECT \"All\"",
            "UID FETCH 2 (UID BODY.PEEK[HEADER])",
            // It sent nothing: is the connection still there?
            "NOOP",
            "UID FETCH 1 (UID BODY.PEEK[HEADER])",
            "UID STORE 1:2 +FLAGS.SILENT (\\Flagged)",
        ];
        assert_eq!(got, want);
        let told: Vec<(i64, Result<String, String>)> = events
            .try_iter()
            .filter_map(|e| if let Event::Headers { key, result } = e { Some((key, result)) } else { None })
            .collect();
        assert_eq!(told.len(), 3);
        assert!(told[0].0 == 999 && told[0].1.is_err(), "{told:?}");
        assert!(told[1].0 == keys[1] && told[1].1.is_err(), "refused, and said so: {told:?}");
        assert_eq!(told[2], (keys[0], Ok(head.to_string())));

        // A connection lost over it is told too, and made again.
        ops.send(Op::Headers(keys[0])).unwrap();
        let bye = |c: &str| if c.starts_with("UID FETCH") { Say::Bye } else { Say::Ok(String::new()) };
        assert!(matches!(against(&mut w, bye).1, Err(Fail::Net(_))));
        assert!(events.try_iter().any(|e| matches!(e, Event::Headers { result: Err(_), .. })));
    }

    #[test]
    fn labels_come_and_go_without_connecting_again() {
        let (mut w, ops, events, _) = gmail_worker(1);
        // Refresh against a Gmail with these labels, the first on its only
        // message: the labels the UI is told of, if it's told.
        let mut refresh = |labels: &[&str], listed: bool| {
            let on_it = labels.first().map(|l| format!("\"{l}\"")).unwrap_or_default();
            let mut list = String::new();
            if listed {
                let own = [("\\All", "All Mail"), ("\\Trash", "Bin"), ("\\Junk", "Spam"), ("\\HasNoChildren", "Chats")];
                list += "* LIST (\\HasNoChildren) \"/\" \"INBOX\"\r\n";
                own.iter().for_each(|(a, n)| list += &format!("* LIST ({a}) \"/\" \"[Gmail]/{n}\"\r\n"));
                labels.iter().for_each(|l| list += &format!("* LIST (\\HasNoChildren) \"/\" \"{l}\"\r\n"));
            }
            ops.send(Op::Refresh).unwrap();
            let (got, end) = against(&mut w, move |command| {
                Say::Ok(match command {
                    c if c.starts_with("LIST") => list.clone(),
                    c if c.starts_with("SELECT") && c.contains("All Mail") => {
                        "* 1 EXISTS\r\n* OK [UIDVALIDITY 5] ok\r\n* OK [UIDNEXT 2] ok\r\n".into()
                    }
                    c if c.starts_with("SELECT") => "* 0 EXISTS\r\n* OK [UIDVALIDITY 5] ok\r\n".into(),
                    c if c.starts_with("UID SEARCH") => "* SEARCH 1\r\n".into(),
                    c if c.starts_with("UID FETCH") => {
                        format!("* 1 FETCH (UID 1 FLAGS () X-GM-LABELS (\\Inbox {on_it}))\r\n").replace(" )", ")")
                    }
                    _ => String::new(),
                })
            });
            end.unwrap();
            assert_eq!(got.iter().filter(|c| c.starts_with("LIST")).count(), 1, "{got:?}");
            let told = events.try_iter().filter_map(|e| match e {
                Event::Folders { folders, .. } => {
                    Some(folders.into_iter().filter(|f| f.role == "label").map(|f| f.name).collect::<Vec<_>>())
                }
                _ => None,
            });
            (told.last(), std::mem::take(&mut w.relist))
        };
        let names = |l: &[&str]| Some(l.iter().map(|s| s.to_string()).collect::<Vec<_>>());
        // Chats is Gmail's own, not a label.
        assert_eq!(refresh(&["Car", "Travel"], true).0, names(&["Car", "Travel"]));
        assert_eq!(refresh(&["Car", "Travel"], true), (None, false), "nothing new, nothing told");
        // Gone from Gmail, and so from a message: worth asking for the list
        // again even when that's noticed first.
        assert_eq!(refresh(&["Travel"], true), (names(&["Travel"]), true));
        // A list that failed isn't taken to mean everything's gone.
        assert_eq!(refresh(&["Travel"], false), (None, false));
        assert_eq!(refresh(&["Travel"], true), (None, false), "still known");
        assert_eq!(refresh(&[], true), (names(&[]), true));
    }

    #[test]
    fn mail_from_before_is_asked_where_replies_go() {
        let (mut w, _ops, events, _) = gmail_worker(1);
        let old = |uid| MessageRow { account: "me@gmail.com".into(), mailbox: "All".into(), uid, ..Default::default() };
        let keys: Vec<i64> = (7..=9).map(|u| w.cache.put(&old(u)).unwrap()).collect();
        // The connection goes before it has all come: nothing is taken to
        // be without one.
        let (_, end) = against(&mut w, |c| if c.starts_with("UID FETCH") { Say::Bye } else { Say::Ok(String::new()) });
        assert!(matches!(end, Err(Fail::Net(_))));
        assert_eq!(w.cache.unknown_reply_to("me@gmail.com", 10).unwrap().len(), 3);
        // One asks, one doesn't, and one is gone.
        let (got, end) = against(&mut w, |c| {
            let one = |uid: u32, h: &str| {
                format!("* {uid} FETCH (UID {uid} BODY[HEADER.FIELDS (REPLY-TO)] {{{}}}\r\n{h})\r\n", h.len())
            };
            let asks = "Reply-To: The list <list@example.org>,\r\n ann@example.org\r\n\r\n";
            Say::Ok(if c.starts_with("UID FETCH") { one(7, asks) + &one(8, "\r\n") } else { String::new() })
        });
        end.unwrap();
        assert_eq!(got.iter().filter(|c| c.starts_with("UID FETCH 7:9 ")).count(), 1, "{got:?}");
        assert!(w.reply_to_done && w.cache.unknown_reply_to("me@gmail.com", 10).unwrap().is_empty());
        let told: Vec<_> = events
            .try_iter()
            .filter_map(|e| if let Event::ReplyTo { found } = e { Some(found) } else { None })
            .collect();
        let to = vec![Addr::new("The list", "list@example.org"), Addr::new("", "ann@example.org")];
        assert_eq!(told, vec![vec![(keys[0], to)]]);
    }

    #[test]
    fn searching_goes_folder_by_folder() {
        let found = |events: &Receiver<Event>| -> Vec<(Vec<i64>, bool, Option<String>)> {
            let of = |e| if let Event::Found { keys, done, error, .. } = e { Some((keys, done, error)) } else { None };
            events.try_iter().filter_map(of).collect()
        };
        let search = |words: &[&str], bins| Op::Search {
            id: 1,
            words: words.iter().map(|w| w.to_string()).collect(),
            bins,
            left: None,
        };
        let (mut w, ops, events, keys) = gmail_worker(3);
        ops.send(search(&["kiln", "in the \\ shed"], false)).unwrap();
        // UID 9 hasn't been synced yet.
        let (got, end) = against(&mut w, |c| {
            Say::Ok(if c.starts_with("UID SEARCH") { "* SEARCH 3 9 1\r\n".into() } else { String::new() })
        });
        end.unwrap();
        assert_eq!(got, ["SELECT \"All\"", r#"UID SEARCH X-GM-RAW "\"kiln\" \"in the \\ shed\"""#]);
        assert_eq!(found(&events), [(vec![keys[0], keys[2]], true, None)]);
        // Trash and Spam when asked, and one refusal doesn't stop the rest.
        let (mut w, ops, events, _) = gmail_worker(1);
        ops.send(search(&["kiln"], true)).unwrap();
        let mut refused = false;
        let (got, end) = against(&mut w, move |c| {
            if c.starts_with("UID SEARCH") && !std::mem::replace(&mut refused, true) {
                return Say::No;
            }
            Say::Ok(String::new())
        });
        end.unwrap();
        assert_eq!(got.iter().filter(|c| c.starts_with("SELECT")).count(), 3, "{got:?}");
        let said = found(&events);
        assert_eq!(said.iter().map(|f| f.1).collect::<Vec<_>>(), [false, false, true]);
        assert!(said[0].2.is_some() && said[1].2.is_none() && said[2].2.is_none());
        // A connection that goes ends it, and it isn't tried again.
        let (mut w, ops, events, _) = gmail_worker(1);
        ops.send(search(&["kiln"], true)).unwrap();
        let (_, end) = against(&mut w, |c| if c.starts_with("UID SEARCH") { Say::Bye } else { Say::Ok(String::new()) });
        assert!(end.is_err() && w.pending.is_empty());
        assert!(matches!(found(&events)[..], [(_, true, Some(_))]));
        let words = |w: &[&str]| w.iter().map(|w| w.to_string()).collect::<Vec<_>>();
        assert_eq!(search_for(&words(&["olá", "a\r\nb"]), false), "CHARSET UTF-8 TEXT \"olá\" TEXT \"a  b\"");
    }

    #[test]
    fn a_refused_search_isnt_an_empty_folder() {
        let (mut w, ops, events, keys) = gmail_worker(2);
        ops.send(Op::Refresh).unwrap();
        // Everything's as it was, but the server won't list it just now.
        let (got, end) = against(&mut w, |c| match c {
            c if c.starts_with("LIST") => Say::Ok(
                "* LIST (\\All) \"/\" \"All\"\r\n* LIST (\\Trash) \"/\" \"Bin\"\r\n\
                 * LIST (\\Junk) \"/\" \"Spam\"\r\n* LIST () \"/\" \"INBOX\"\r\n"
                    .into(),
            ),
            c if c.starts_with("SELECT") => Say::Ok("* 2 EXISTS\r\n* OK [UIDVALIDITY 5] ok\r\n".into()),
            c if c.starts_with("UID SEARCH") => Say::No,
            _ => Say::Ok(String::new()),
        });
        assert!(got.iter().any(|c| c.starts_with("UID SEARCH")), "{got:?}");
        assert!(matches!(end, Err(Fail::No(_))), "it's said, and tried again later");
        assert!(keys.iter().all(|&k| w.cache.message(k).unwrap().is_some()), "the mail stays");
        assert!(!events.try_iter().any(|e| matches!(e, Event::Removed { .. })));
    }

    /// A worker for a server with a folder of yours, and what it lists.
    fn folder_worker(more: &str) -> (Worker, UnboundedSender<Op>, Receiver<Event>, String) {
        let (mut w, ops, events, _) = gmail_worker(0);
        w.caps = Caps { mv: true, uidplus: true, ..Default::default() };
        let have = [("", "INBOX"), ("\\Trash", "Trash"), ("\\Junk", "Junk"), ("", "Kiln")];
        w.plan = build_plan(&listed(&have), false).0;
        let lines: String = have.iter().map(|(a, p)| format!("* LIST ({a}) \"/\" \"{p}\"\r\n")).collect();
        (w, ops, events, format!("{lines}{more}"))
    }

    /// How the job ended, as the UI is told.
    fn outcome(events: &Receiver<Event>) -> Result<String, String> {
        let of = |e| if let Event::FolderDone { result, .. } = e { Some(result) } else { None };
        let mut all: Vec<_> = events.try_iter().filter_map(of).collect();
        assert_eq!(all.len(), 1);
        all.remove(0)
    }

    #[test]
    fn a_folder_goes_only_once_its_mail_is_in_the_trash() {
        let delete = || Op::Folder(Job::Delete { path: "Kiln".into() });
        // Run it against a server where `search` answers each look inside.
        let run = |more: &str, search: Vec<Option<&'static str>>| {
            let (mut w, ops, events, list) = folder_worker(more);
            ops.send(delete()).unwrap();
            let mut search = search.into_iter();
            let (got, _) = against(&mut w, move |c| match c {
                c if c.starts_with("LIST") => Say::Ok(list.clone()),
                "SELECT \"Kiln\"" => Say::Ok("* 3 EXISTS\r\n* OK [UIDVALIDITY 5] ok\r\n".into()),
                c if c.starts_with("UID SEARCH ALL") => match search.next().flatten() {
                    Some(uids) => Say::Ok(format!("* SEARCH {uids}\r\n")),
                    None => Say::No,
                },
                _ => Say::Ok(String::new()),
            });
            let what = |c: &String| c.starts_with("UID MOVE") || c.starts_with("DELETE");
            (got.into_iter().filter(what).collect::<Vec<_>>(), outcome(&events))
        };
        // One more comes in while the first three move.
        let (got, end) = run("", vec![Some("1 2 3"), Some("4"), Some("")]);
        assert_eq!(got, ["UID MOVE 1:3 \"Trash\"", "UID MOVE 4 \"Trash\"", "DELETE \"Kiln\""]);
        assert!(end.unwrap().contains("its 4 messages are in the Trash"));
        // It won't say what's in it: that's not the same as empty.
        let (got, end) = run("", vec![None]);
        assert!(got.is_empty() && end.is_err());
        let (got, end) = run("", vec![Some("1 2 3"), None]);
        assert!(got == ["UID MOVE 1:3 \"Trash\""] && end.is_err(), "{got:?}");
        // They say they moved, and haven't.
        let (got, end) = run("", vec![Some("1 2 3"), Some("1 2 3")]);
        assert!(!got.iter().any(|c| c.starts_with("DELETE")) && end.unwrap_err().contains("the folder stays"));
        // One with others inside isn't touched.
        let (got, end) = run("* LIST () \"/\" \"Kiln/Glazes\"\r\n", vec![Some("1 2 3"), Some("")]);
        assert!(got.is_empty() && end.unwrap_err().contains("inside it"));
        // Nor are the ones every account has.
        for path in ["INBOX", "Trash", "Gone"] {
            let (mut w, ops, events, list) = folder_worker("");
            ops.send(Op::Folder(Job::Delete { path: path.into() })).unwrap();
            let (got, _) =
                against(&mut w, move |c| Say::Ok(if c.starts_with("LIST") { list.clone() } else { String::new() }));
            assert!(outcome(&events).is_err() && !got.iter().any(|c| c.starts_with("DELETE")), "{path}");
        }
    }

    #[test]
    fn a_folder_that_goes_during_a_sync_is_left_out_of_it() {
        let (mut w, ops, events, list) = folder_worker("");
        ops.send(Op::Refresh).unwrap();
        let (later, mut asked, mut gone) = (ops.clone(), false, false);
        let (got, end) = against(&mut w, move |c| {
            // Asked for while the inbox is being looked at.
            if c == "SELECT \"INBOX\"" && !std::mem::replace(&mut asked, true) {
                later.send(Op::Folder(Job::Delete { path: "Kiln".into() })).unwrap();
            }
            gone |= c.starts_with("DELETE");
            match c {
                c if c.starts_with("LIST") && gone => Say::Ok(list.replace("* LIST () \"/\" \"Kiln\"\r\n", "")),
                c if c.starts_with("LIST") => Say::Ok(list.clone()),
                c if gone && (c.starts_with("SELECT \"Kiln") || c.starts_with("STATUS \"Kiln")) => Say::No,
                _ => Say::Ok(String::new()),
            }
        });
        end.unwrap();
        assert!(outcome(&events).is_ok());
        let after = got.iter().skip_while(|c| !c.starts_with("DELETE")).filter(|c| c.contains("Kiln")).count();
        assert_eq!(after, 2, "deleted, and unsubscribed from: {got:?}");
    }

    #[test]
    fn emptying_deletes_what_was_counted_and_nothing_else() {
        let run = |uidplus: bool, uidvalidity: u32, marked: &'static str| {
            let (mut w, ops, events, list) = folder_worker("");
            w.caps.uidplus = uidplus;
            let counted = Counted { uids: vec![1, 2, 3, 7], uidvalidity };
            ops.send(Op::Folder(Job::Empty { path: "Trash".into(), counted })).unwrap();
            let (got, _) = against(&mut w, move |c| {
                Say::Ok(match c {
                    c if c.starts_with("LIST") => list.clone(),
                    "SELECT \"Trash\"" => "* 4 EXISTS\r\n* OK [UIDVALIDITY 5] ok\r\n".into(),
                    // 7 is gone already; 9 came in after the count.
                    "UID SEARCH ALL" => "* SEARCH 1 2 3 9\r\n".into(),
                    "UID SEARCH DELETED" => format!("* SEARCH {marked}\r\n"),
                    _ => String::new(),
                })
            });
            let what = |c: &String| c.contains("STORE") || c.contains("EXPUNGE");
            (got.into_iter().filter(what).collect::<Vec<_>>(), outcome(&events))
        };
        let (got, end) = run(true, 5, "");
        assert_eq!(got, ["UID STORE 1:3 +FLAGS.SILENT (\\Deleted)", "UID EXPUNGE 1:3"]);
        assert!(end.unwrap().contains("still there"));
        // Numbered afresh: those are other messages now.
        let (got, end) = run(true, 6, "");
        assert!(got.is_empty() && end.unwrap_err().contains("nothing was deleted"));
        // A server that deletes all that's marked, and something else is.
        let (got, end) = run(false, 5, "9");
        assert!(got.is_empty() && end.is_err(), "{got:?}");
        assert_eq!(run(false, 5, "2").0, ["UID STORE 1:3 +FLAGS.SILENT (\\Deleted)", "EXPUNGE"]);
    }

    #[test]
    fn folders_are_named_the_servers_way() {
        let list = |paths: &[&str], separator: &str| -> Vec<Listed> {
            let of = |p: &&str| Listed { path: p.to_string(), attrs: vec![], delim: Some(separator.into()) };
            paths.iter().map(of).collect()
        };
        assert_eq!(layout_of(&list(&["INBOX", "INBOX.Sent", "INBOX.Kiln"], ".")), (".".into(), "INBOX.".into()));
        assert_eq!(layout_of(&list(&["INBOX", "INBOX/Kiln", "Sent"], "/")), ("/".into(), String::new()));
        assert_eq!(layout_of(&list(&["INBOX"], "/")), ("/".into(), String::new()));
        let l = &list(&["Kiln.Glazes"], ".")[0];
        assert_eq!((inside(l, "Kiln"), inside(l, "Kil"), inside(l, "Kiln.Glazes")), (Some(".Glazes"), None, None));
    }

    /// Folders and searching on a real server, as `real_server` has it.
    #[test]
    #[ignore]
    fn real_folders() {
        let Ok(server) = std::env::var("TUIMAIL_IMAP_TEST") else { return };
        let _turn = ONE_AT_A_TIME.lock().unwrap_or_else(|e| e.into_inner());
        let tmp = std::env::temp_dir().join(format!("tuimail-folders-{}", std::process::id()));
        // SAFETY: as in real_server.
        unsafe { std::env::set_var("XDG_CACHE_HOME", &tmp) };
        let user = format!("folders{}@localhost", std::process::id());
        let cfg = AccountConfig {
            address: user.clone(),
            provider: Some("imap".into()),
            imap: Some(server),
            ca_file: std::env::var("TUIMAIL_IMAP_CA").ok(),
            ..Default::default()
        };
        let account = Account::from_config(&cfg).unwrap();
        let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
        let count = |path: &str| -> Option<u32> {
            rt.block_on(async {
                let mut s = session(&account, "testpass").await;
                let n = s.examine(path).await.ok().map(|m| m.exists);
                let _ = s.logout().await;
                n
            })
        };
        rt.block_on(async {
            let mut s = session(&account, "testpass").await;
            for m in ["Drafts", "Sent", "Trash", "Junk", "Pots", "Pots/Big"] {
                let _ = s.create(m).await;
            }
            for (to, n, text) in
                [("Pots", 1, "Glaze olá"), ("Pots", 2, "Plain"), ("Pots/Big", 3, "Olá again"), ("Trash", 4, "Old")]
            {
                let raw = seed("A pot", text, "ann@example.org", &format!("<p{n}@example.org>"), "", false);
                s.append(to, Some("()"), None, raw).await.unwrap();
            }
            let _ = s.logout().await;
        });
        let (tx, rx) = std::sync::mpsc::channel();
        let h = spawn(0, account.clone(), Secret::Password("testpass".into()), tx);
        wait(&rx, 60, "idle", |e| matches!(e, Event::State { state: State::Idle, .. }));
        let cache = Cache::open(&tmp.join("tuimail").join("mail.sqlite")).unwrap();
        let has = |path: &str| cache.uids(&user, path).unwrap().len();
        assert_eq!((has("Pots"), has("Pots/Big")), (2, 1));
        let done = |job: Job| {
            h.send(Op::Folder(job));
            match wait(&rx, 30, "the job", |e| matches!(e, Event::FolderDone { .. })) {
                Event::FolderDone { result, .. } => result,
                _ => unreachable!(),
            }
        };
        let counted = |path: &str| {
            h.send(Op::Folder(Job::Count { path: path.into() }));
            match wait(&rx, 30, "the count", |e| matches!(e, Event::Counted { .. })) {
                Event::Counted { result, .. } => result,
                _ => unreachable!(),
            }
        };
        // The server's own search, in words that aren't ASCII.
        let search = |words: &[&str]| {
            h.send(Op::Search { id: 1, words: words.iter().map(|w| w.to_string()).collect(), bins: false, left: None });
            let mut all = Vec::new();
            loop {
                let Event::Found { keys, done, error, .. } =
                    wait(&rx, 30, "an answer", |e| matches!(e, Event::Found { .. }))
                else {
                    unreachable!()
                };
                assert_eq!(error, None);
                all.extend(keys);
                if done {
                    return all.len();
                }
            }
        };
        assert_eq!((search(&["glaze"]), search(&["olá"]), search(&["pot", "olá"]), search(&["kaolin"])), (1, 2, 2, 0));

        done(Job::New { name: "Entwürfe & co/Più".into() }).unwrap();
        assert_eq!(count("Entw&APw-rfe &- co/Pi&APk-"), Some(0));
        assert!(done(Job::New { name: "Pots".into() }).is_err(), "there's one");
        // Renamed, with the one inside it; the mail here is the same mail.
        let before: HashSet<i64> = cache.uids(&user, "Pots").unwrap().iter().map(|u| u.1).collect();
        done(Job::Rename { path: "Pots".into(), name: "Töpfe".into() }).unwrap();
        wait(&rx, 30, "idle", |e| matches!(e, Event::State { state: State::Idle, .. }));
        let after: HashSet<i64> = cache.uids(&user, "T&APY-pfe").unwrap().iter().map(|u| u.1).collect();
        assert_eq!((before, has("T&APY-pfe/Big")), (after, 1));
        assert_eq!((count("Pots"), count("T&APY-pfe"), count("T&APY-pfe/Big")), (None, Some(2), Some(1)));
        // Not while there's one inside it; then its mail goes to the Trash.
        assert!(counted("T&APY-pfe").is_err() && done(Job::Delete { path: "T&APY-pfe".into() }).is_err());
        assert_eq!(count("T&APY-pfe"), Some(2));
        assert_eq!(counted("T&APY-pfe/Big").unwrap().uids.len(), 1);
        done(Job::Delete { path: "T&APY-pfe/Big".into() }).unwrap();
        done(Job::Delete { path: "T&APY-pfe".into() }).unwrap();
        assert_eq!((count("T&APY-pfe"), count("Trash")), (None, Some(4)));
        // Emptied: what was counted, not what came in since.
        let mine = counted("Trash").unwrap();
        assert_eq!(mine.uids.len(), 4);
        rt.block_on(async {
            let mut s = session(&account, "testpass").await;
            let raw = seed("Late", "Late", "ann@example.org", "<p9@example.org>", "", false);
            s.append("Trash", Some("()"), None, raw).await.unwrap();
            let _ = s.logout().await;
        });
        let stale = Counted { uidvalidity: mine.uidvalidity.wrapping_add(1), ..mine.clone() };
        assert!(done(Job::Empty { path: "Trash".into(), counted: stale }).is_err());
        assert_eq!(count("Trash"), Some(5));
        eprintln!("{}", done(Job::Empty { path: "Trash".into(), counted: mine }).unwrap());
        assert_eq!(count("Trash"), Some(1));
        wait(&rx, 30, "idle", |e| matches!(e, Event::State { state: State::Idle, .. }));
        assert_eq!(has("Trash"), 1, "the late one");
        h.send(Op::Stop);
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn gmails_own_labels_say_where_mail_is() {
        let (mut w, ops, _events, keys) = gmail_worker(4);
        ask(&w, &ops, &keys, Change { seen: Some(true), add_labels: vec!["Travel".into()], ..Default::default() });
        let (_, end) = against(&mut w, |command| {
            // Quoted, as Gmail sends them, and bare.
            let on = [r#""\\Important" "\\Inbox""#, r#""\\Sent" "Travel""#, r"\Inbox", r#""Travel""#];
            Say::Ok(match command {
                c if c.starts_with("UID FETCH") => {
                    (1..=4).map(|u| format!("* {u} FETCH (UID {u} FLAGS () X-GM-LABELS ({}))\r\n", on[u - 1])).collect()
                }
                _ => String::new(),
            })
        });
        end.unwrap();
        let rows: Vec<MessageRow> = keys.iter().map(|k| w.cache.message(*k).unwrap().unwrap()).collect();
        let roles: Vec<&str> = rows.iter().map(|r| r.role.as_str()).collect();
        assert_eq!(roles, ["inbox", "sent", "inbox", "archive"]);
        assert_eq!(rows[0].labels, ["\\Important", "\\Inbox"]);
        assert_eq!(rows[1].labels, ["\\Sent", "Travel"]);
    }

    #[test]
    fn changes_to_a_message_stay_in_order() {
        let (mut w, ops, _events, keys) = gmail_worker(3);
        ask(&w, &ops, &keys, Change { seen: Some(true), ..Default::default() });
        ask(&w, &ops, &keys[..2], Change { seen: Some(false), ..Default::default() });
        ask(&w, &ops, &keys, Change { role: Some(Role::Archive), ..Default::default() });
        ask(&w, &ops, &keys[1..], Change { role: Some(Role::Trash), ..Default::default() });
        let (got, end) = against(&mut w, |command| {
            Say::Ok(match command {
                c if c.starts_with("UID FETCH") => {
                    (1..=3).map(|u| format!("* {u} FETCH (UID {u} FLAGS () X-GM-LABELS (\"Travel\"))\r\n")).collect()
                }
                c if c.starts_with("UID MOVE") => "* OK [COPYUID 1 2:3 70:71] moved\r\n".into(),
                _ => String::new(),
            })
        });
        end.unwrap();
        let want = [
            "SELECT \"All\"",
            "UID STORE 1:3 +FLAGS.SILENT (\\Seen)",
            "UID STORE 1:2 -FLAGS.SILENT (\\Seen)",
            "UID STORE 1:3 -X-GM-LABELS (\\Inbox)",
            "UID FETCH 1:3 (UID FLAGS X-GM-LABELS)",
            "UID MOVE 2:3 \"Bin\"",
        ];
        assert_eq!(got, want);
        let at = |k: i64| w.cache.message(k).unwrap().map(|r| (r.mailbox, r.uid, r.role)).unwrap();
        assert_eq!(at(keys[0]), ("All".into(), 1, "archive".into()));
        assert_eq!(at(keys[1]), ("Bin".into(), 70, "trash".into()));
        assert_eq!(at(keys[2]), ("Bin".into(), 71, "trash".into()));
    }

    #[test]
    fn one_refused_message_doesnt_hold_the_others_back() {
        let (mut w, ops, events, keys) = gmail_worker(4);
        ask(&w, &ops, &keys, Change { flagged: Some(true), ..Default::default() });
        // Any command that has message 3 in it is refused.
        let (got, end) = against(&mut w, |command| match command {
            c if c.starts_with("UID STORE 1:4 ") || c.starts_with("UID STORE 3 ") => Say::No,
            _ => Say::Ok(String::new()),
        });
        end.unwrap();
        assert_eq!(got.iter().filter(|c| c.starts_with("UID STORE")).count(), 5, "{got:?}");
        let told = applied(&events);
        let refused: Vec<i64> = told.iter().filter(|(_, e)| e.is_some()).map(|(k, _)| *k).collect();
        assert_eq!((told.len(), refused), (4, vec![keys[2]]));
        let starred = |k: &&i64| w.cache.message(**k).unwrap().unwrap().has_flag("\\Flagged");
        assert_eq!(keys.iter().filter(starred).count(), 3);
        assert!(w.cache.unsent("me@gmail.com").unwrap().is_empty(), "a refusal is an answer too");
    }

    #[test]
    fn a_lost_connection_loses_no_changes() {
        let (mut w, ops, events, keys) = gmail_worker(3);
        ask(&w, &ops, &keys, Change { seen: Some(true), ..Default::default() });
        let hang_up = |command: &str| if command.starts_with("UID STORE") { Say::Bye } else { Say::Ok(String::new()) };
        assert!(matches!(against(&mut w, hang_up).1, Err(Fail::Net(_))));
        assert!(applied(&events).is_empty(), "nothing to tell yet");
        assert_eq!(w.cache.unsent("me@gmail.com").unwrap().len(), 3, "kept, if tuimail closes now");
        // Connected again, they go.
        let (got, end) = against(&mut w, |_| Say::Ok(String::new()));
        end.unwrap();
        assert_eq!(got[1], format!("UID STORE 1:3 {READ}"));
        assert_eq!(applied(&events).len(), 3);
        assert!(w.cache.unsent("me@gmail.com").unwrap().is_empty());

        // One that ends every connection is given up, and only that one.
        ask(&w, &ops, &keys, Change { flagged: Some(true), ..Default::default() });
        let bad = |c: &str| {
            if c.contains("STORE 1:3 ") || c.contains("STORE 1 ") { Say::Bye } else { Say::Ok(String::new()) }
        };
        let mut tries = 0;
        while against(&mut w, bad).1.is_err() {
            tries += 1;
            assert!(tries < 10, "it gives up");
        }
        let told = applied(&events);
        assert_eq!(
            told.iter().map(|(k, e)| (*k, e.is_some())).collect::<Vec<_>>(),
            [(keys[0], true), (keys[1], false), (keys[2], false)]
        );
    }

    async fn session(a: &Account, pw: &str) -> Session {
        connect(a, &Login::Password(pw.into())).await.expect("test login")
    }

    /// Waking from sleep, against a real server in a container:
    /// TUIMAIL_IMAP_TEST, TUIMAIL_IMAP_CA as for real_server, and
    /// TUIMAIL_PAUSE=container, which the test pauses to stand for a
    /// connection that died while the computer slept.
    #[test]
    #[ignore]
    fn real_wake() {
        let (Ok(server), Ok(container)) = (std::env::var("TUIMAIL_IMAP_TEST"), std::env::var("TUIMAIL_PAUSE")) else {
            return;
        };
        let _turn = ONE_AT_A_TIME.lock().unwrap_or_else(|e| e.into_inner());
        let tmp = std::env::temp_dir().join(format!("tuimail-wake-{}", std::process::id()));
        // SAFETY: as in real_server.
        unsafe { std::env::set_var("XDG_CACHE_HOME", &tmp) };
        let cfg = AccountConfig {
            address: format!("wake{}@localhost", std::process::id()),
            provider: Some("imap".into()),
            imap: Some(server),
            ca_file: std::env::var("TUIMAIL_IMAP_CA").ok(),
            ..Default::default()
        };
        let account = Account::from_config(&cfg).unwrap();
        let docker = |what: &str| {
            let ok = std::process::Command::new("docker").args([what, &container]).status().map(|s| s.success());
            assert_eq!(ok.ok(), Some(true), "docker {what}");
        };
        let (tx, rx) = std::sync::mpsc::channel();
        let h = spawn(0, account, Secret::Password("testpass".into()), tx);
        let idle = |e: &Event| matches!(e, Event::State { state: State::Idle, .. });
        wait(&rx, 30, "first sync", idle);

        // A sleep the connection lived through: a NOOP, a look round, idle again.
        h.send(Op::Wake);
        let t = Instant::now();
        wait(&rx, 15, "idle after a harmless wake", idle);
        eprintln!("lived through it: idle again after {:?}", t.elapsed());

        // One it didn't: the server stops answering.
        docker("pause");
        h.send(Op::Wake);
        let t = Instant::now();
        let mut saw = Vec::new();
        let deadline = Instant::now() + Duration::from_secs(60);
        while Instant::now() < deadline {
            if let Ok(Event::State { state, .. }) = rx.recv_timeout(Duration::from_secs(1)) {
                let offline = matches!(state, State::Offline(_));
                saw.push((t.elapsed().as_secs(), format!("{state:?}")));
                if offline {
                    break;
                }
            }
        }
        docker("unpause");
        eprintln!("while paused: {saw:?}");
        // Straight to a new connection, not a wait as offline.
        assert!(saw.first().is_some_and(|(at, s)| s == "Connecting" && *at <= 12), "{saw:?}");
        assert!(saw.iter().any(|(_, s)| s.starts_with("Offline")), "the new connection can't be made while paused");
        // Awake, the network back: at once, not after the back-off.
        h.send(Op::Wake);
        let t = Instant::now();
        wait(&rx, 20, "idle once the server is back", idle);
        eprintln!("back: idle after {:?}", t.elapsed());
        assert!(t.elapsed() < Duration::from_secs(15));
        h.send(Op::Stop);
        let _ = std::fs::remove_dir_all(&tmp);
    }

    /// Runs against a real IMAP server: set TUIMAIL_IMAP_TEST=host:port and
    /// TUIMAIL_IMAP_CA=ca.pem (any user, password "testpass"), then
    /// `cargo test -- --ignored real_server`.
    #[test]
    #[ignore]
    fn real_server() {
        let Ok(server) = std::env::var("TUIMAIL_IMAP_TEST") else { return };
        let _turn = ONE_AT_A_TIME.lock().unwrap_or_else(|e| e.into_inner());
        let tmp = std::env::temp_dir().join(format!("tuimail-it-{}", std::process::id()));
        // SAFETY: the server tests take turns (ONE_AT_A_TIME), and a worker
        // reads this only as it starts, before the next test can change it.
        unsafe { std::env::set_var("XDG_CACHE_HOME", &tmp) };
        let user = format!("it{}@localhost", std::process::id());
        let cfg = AccountConfig {
            address: user.clone(),
            provider: Some("imap".into()),
            imap: Some(server),
            ca_file: std::env::var("TUIMAIL_IMAP_CA").ok(),
            ..Default::default()
        };
        let account = Account::from_config(&cfg).expect("account");
        let pw = "testpass";
        let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();

        // Seed: a thread of two, one Latin-1 message, one with an attachment, one sent.
        rt.block_on(async {
            let mut s = session(&account, pw).await;
            for m in ["Drafts", "Sent", "Trash", "Junk"] {
                let _ = s.create(m).await;
            }
            let latin = b"From: Bo <bo@example.net>\r\nTo: me@localhost\r\nSubject: =?iso-8859-1?q?Caf=E9?=\r\nMessage-ID: <l1@example.net>\r\nDate: Thu, 17 Dec 2026 09:00:00 +0000\r\nMIME-Version: 1.0\r\nContent-Type: text/plain; charset=iso-8859-1\r\nContent-Transfer-Encoding: quoted-printable\r\n\r\nUn caf=E9 au lait, s'il vous pla=EEt.\r\n".to_vec();
            let msgs: Vec<(&str, Vec<u8>)> = vec![
                ("INBOX", seed("Saturday at the allotment?", "Bring the good twine.", "ann@example.org", "<a1@example.org>", "", false)),
                ("INBOX", seed("Re: Saturday at the allotment?", "And gloves.", "ann@example.org", "<a2@example.org>", "<a1@example.org>", false)),
                ("INBOX", latin),
                ("INBOX", seed("Seed list", "See the attached list.", "ann@example.org", "<a3@example.org>", "", true)),
                ("Sent", seed("Lunch", "Noon works.", "me@localhost", "<s1@localhost>", "", false)),
                ("INBOX", THUNDERBIRD.to_vec()),
            ];
            for (mbox, raw) in msgs {
                s.append(mbox, Some("()"), None, raw).await.expect("append");
            }
            let _ = s.logout().await;
        });

        let (tx, rx) = std::sync::mpsc::channel();
        let h = spawn(0, account.clone(), Secret::Password(pw.into()), tx);
        let folders = match wait(&rx, 30, "folders", |e| matches!(e, Event::Folders { .. })) {
            Event::Folders { folders, .. } => folders,
            _ => unreachable!(),
        };
        let roles: Vec<&str> = folders.iter().map(|f| f.role.as_str()).collect();
        for r in ["inbox", "drafts", "sent", "trash", "spam"] {
            assert!(roles.contains(&r), "missing {r} in {roles:?}");
        }
        wait(&rx, 60, "idle", |e| matches!(e, Event::State { state: State::Idle, .. }));

        let cache = Cache::open(&tmp.join("tuimail").join("mail.sqlite")).unwrap();
        let rows = cache.messages(&user).unwrap();
        assert_eq!(rows.len(), 6, "all seeded messages synced");
        assert!(rows.iter().all(|r| r.has_body), "bodies backfilled");
        let cafe = rows.iter().find(|r| r.message_id == "<l1@example.net>").unwrap();
        assert_eq!(cafe.subject, "Café");
        let cafe_body = cache.body(cafe.id).unwrap().unwrap().0;
        assert!(cafe_body.contains("Un café au lait"), "{cafe_body:?} {:?}", cafe.parts);
        assert_eq!(cache.search(&["twine".into()]).len(), 1, "body text is searchable");
        // Text sent flowed is whole again, quotes too.
        let flowed = rows.iter().find(|r| r.message_id == "<t1@example.net>").unwrap().id;
        assert_eq!(cache.body(flowed).unwrap().unwrap().0.trim_end(), JOINED);
        let reply = rows.iter().find(|r| r.message_id == "<a2@example.org>").unwrap();
        assert_eq!(reply.in_reply_to, "<a1@example.org>");
        let seeds = rows.iter().find(|r| r.message_id == "<a3@example.org>").unwrap();
        let part = seeds.parts.iter().find(|p| p.kind == 'a').expect("attachment listed").clone();
        assert_eq!(part.name, "notes.txt");

        // Read, star and archive the first one (Archive doesn't exist yet).
        let first = rows.iter().find(|r| r.message_id == "<a1@example.org>").unwrap().id;
        h.send(Op::Change(Change {
            key: first,
            seen: Some(true),
            flagged: Some(true),
            role: Some(Role::Archive),
            ..Default::default()
        }));
        match wait(&rx, 30, "archive", |e| matches!(e, Event::Applied { key, .. } if *key == first)) {
            Event::Applied { error, row, .. } => {
                assert_eq!(error, None);
                let row = row.expect("still there");
                assert_eq!(row.role, "archive");
                assert!(row.has_flag("\\Seen") && row.has_flag("\\Flagged"));
            }
            _ => unreachable!(),
        }

        // Trash, then delete for good.
        let cafe_id = cafe.id;
        h.send(Op::Change(Change { key: cafe_id, role: Some(Role::Trash), ..Default::default() }));
        wait(&rx, 30, "trash", |e| matches!(e, Event::Applied { key, error: None, .. } if *key == cafe_id));
        h.send(Op::Change(Change { key: cafe_id, expunge: true, ..Default::default() }));
        match wait(&rx, 30, "expunge", |e| matches!(e, Event::Applied { key, .. } if *key == cafe_id)) {
            Event::Applied { error, row, .. } => assert!(error.is_none() && row.is_none(), "{error:?}"),
            _ => unreachable!(),
        }

        // Many at once: read and archived, then trashed, then deleted.
        rt.block_on(async {
            let mut s = session(&account, pw).await;
            for i in 0..30 {
                let raw = seed("Digest", "News.", "list@example.org", &format!("<many{i}@example.org>"), "", false);
                s.append("INBOX", Some("()"), None, raw).await.expect("append");
            }
            let _ = s.logout().await;
        });
        h.send(Op::Refresh);
        let many = |role: &str| -> Vec<i64> {
            let rows = cache.messages(&user).unwrap();
            rows.iter().filter(|r| r.message_id.starts_with("<many") && r.role == role).map(|r| r.id).collect()
        };
        let t = Instant::now();
        while many("inbox").len() < 30 {
            assert!(t.elapsed() < Duration::from_secs(30), "the digests didn't arrive");
            let _ = rx.recv_timeout(Duration::from_millis(100));
        }
        let keys = many("inbox");
        let all_at_once = |what: Change, name: &str| {
            for &key in &keys {
                h.send(Op::Change(Change { key, ..what.clone() }));
            }
            let mut left: HashSet<i64> = keys.iter().copied().collect();
            while !left.is_empty() {
                match wait(&rx, 30, name, |e| matches!(e, Event::Applied { .. })) {
                    Event::Applied { key, error, .. } => {
                        assert_eq!(error, None, "{name}");
                        left.remove(&key);
                    }
                    _ => unreachable!(),
                }
            }
        };
        all_at_once(Change { seen: Some(true), role: Some(Role::Archive), ..Default::default() }, "archive many");
        assert_eq!(many("archive").len(), 30, "the same rows, where they went");
        let on_server = |mailbox: &'static str, what: &'static str| {
            rt.block_on(async {
                let mut s = session(&account, pw).await;
                s.select(mailbox).await.unwrap();
                let n = s.uid_search(what).await.unwrap().len();
                let _ = s.logout().await;
                n
            })
        };
        assert_eq!(on_server("Archive", "SEEN SUBJECT Digest"), 30);
        all_at_once(Change { role: Some(Role::Trash), ..Default::default() }, "trash many");
        assert_eq!((many("trash").len(), on_server("Trash", "SUBJECT Digest")), (30, 30));
        all_at_once(Change { expunge: true, ..Default::default() }, "delete many");
        assert_eq!((many("trash").len(), on_server("Trash", "ALL")), (0, 0));

        // The attachment, fetched and decoded.
        let dest = tmp.join("notes.txt");
        h.send(Op::Attachment {
            key: seeds.id,
            section: part.section.clone(),
            dest: dest.clone(),
            purpose: Purpose::Save,
        });
        match wait(&rx, 30, "attachment", |e| matches!(e, Event::Attachment { .. })) {
            Event::Attachment { result, .. } => assert_eq!(result.as_deref().ok(), Some(dest.as_path())),
            _ => unreachable!(),
        }
        assert_eq!(std::fs::read(&dest).unwrap(), b"seed potatoes, twine");

        // A draft lands in Drafts.
        let draft = seed("Plans", "Draft text", &user, "<d1@localhost>", "", false);
        h.send(Op::Draft { raw: draft, replace: None });
        wait(
            &rx,
            30,
            "draft",
            |e| matches!(e, Event::Rows { rows, .. } if rows.iter().any(|r| r.message_id == "<d1@localhost>" && r.role == "drafts")),
        );

        // New mail arrives while idling.
        wait(&rx, 30, "idle again", |e| matches!(e, Event::State { state: State::Idle, .. }));
        rt.block_on(async {
            let mut s = session(&account, pw).await;
            let raw = seed("Fresh", "Just in.", "cy@example.org", "<n1@example.org>", "", false);
            s.append("INBOX", Some("()"), None, raw).await.expect("append");
            let _ = s.logout().await;
        });
        match wait(&rx, 30, "new mail", |e| matches!(e, Event::NewMail { .. })) {
            Event::NewMail { count, latest, .. } => {
                assert_eq!(count, 1);
                assert!(latest.contains("Fresh"), "{latest}");
            }
            _ => unreachable!(),
        }

        // What the server holds now, seen by another client.
        rt.block_on(async {
            let mut s = session(&account, pw).await;
            s.select("Archive").await.expect("Archive was created");
            assert_eq!(s.uid_search("FLAGGED SEEN").await.unwrap().len(), 1);
            let trash = s.select("Trash").await.unwrap();
            assert_eq!(trash.exists, 0, "deleted for good");
            let inbox = s.select("INBOX").await.unwrap();
            assert_eq!(inbox.exists, 4);
            let _ = s.logout().await;
        });
        drop(h);

        // Mail an older tuimail kept without knowing it flows: text already
        // cached is joined up, and text not fetched yet comes joined.
        let sent = cache.messages(&user).unwrap().into_iter().find(|r| r.message_id == "<s1@localhost>").unwrap().id;
        cache.age(flowed, Some(std::str::from_utf8(THUNDERBIRD).unwrap().split_once("\r\n\r\n").unwrap().1));
        cache.age(sent, None);
        let (tx, rx) = std::sync::mpsc::channel();
        let h = spawn(0, account, Secret::Password(pw.into()), tx);
        let t = Instant::now();
        while cache.message(flowed).unwrap().unwrap().parts.iter().any(|p| p.kind == 'p' && p.flow != Flow::Flowed) {
            assert!(t.elapsed() < Duration::from_secs(30), "older text wasn't looked at");
            let _ = rx.recv_timeout(Duration::from_millis(200));
        }
        assert_eq!(cache.body(flowed).unwrap().unwrap().0.trim_end(), JOINED);
        let sent = cache.message(sent).unwrap().unwrap();
        assert!(sent.has_body, "fetched with its structure");
        assert!(sent.parts.iter().all(|p| p.kind != 'p' || p.flow == Flow::Flowed), "{:?}", sent.parts);
        drop(h);
        let _ = std::fs::remove_dir_all(&tmp);
    }

    /// Flowed the way Thunderbird sends it, with a quote.
    const THUNDERBIRD: &[u8] = b"From: Tess <tess@example.net>\r\nTo: me@localhost\r\nSubject: Train times\r\nMessage-ID: <t1@example.net>\r\nDate: Thu, 17 Dec 2026 11:00:00 +0000\r\nMIME-Version: 1.0\r\nContent-Type: text/plain; charset=UTF-8; format=flowed\r\nContent-Transfer-Encoding: 8bit\r\n\r\nThe 9:40 gets in at noon, which leaves us time for lunch before the \r\nmuseum opens.\r\n\r\n> Shall we take the early train, or is that too much for a holiday \r\n> morning?\r\n";
    const JOINED: &str = "The 9:40 gets in at noon, which leaves us time for lunch before the museum opens.\n\n> Shall we take the early train, or is that too much for a holiday morning?";

    /// The tests against real servers set the cache location, which the
    /// whole process shares, so they run one at a time.
    static ONE_AT_A_TIME: std::sync::Mutex<()> = std::sync::Mutex::new(());

    fn http_get(host: &str, path: &str) -> String {
        use std::io::{Read, Write};
        let mut s = std::net::TcpStream::connect(host).expect("mailpit");
        write!(s, "GET {path} HTTP/1.0\r\nHost: {host}\r\n\r\n").unwrap();
        let mut out = String::new();
        s.read_to_string(&mut out).unwrap();
        out
    }

    /// Send for real: TUIMAIL_IMAP_TEST (Dovecot), TUIMAIL_SMTP_TEST and
    /// TUIMAIL_SMTP_STARTTLS (Mailpit, TLS and STARTTLS), TUIMAIL_MAILPIT
    /// (the TLS one's web API), TUIMAIL_IMAP_CA. The SMTP servers take
    /// sam@localhost / testpass.
    #[test]
    #[ignore]
    fn real_send() {
        let (Ok(imap), Ok(smtp_at), Ok(api)) =
            (std::env::var("TUIMAIL_IMAP_TEST"), std::env::var("TUIMAIL_SMTP_TEST"), std::env::var("TUIMAIL_MAILPIT"))
        else {
            return;
        };
        let _turn = ONE_AT_A_TIME.lock().unwrap_or_else(|e| e.into_inner());
        let tmp = std::env::temp_dir().join(format!("tuimail-send-{}", std::process::id()));
        // SAFETY: as in real_server.
        unsafe { std::env::set_var("XDG_CACHE_HOME", &tmp) };
        let cfg = AccountConfig {
            address: "sam@localhost".into(),
            from_name: Some("Sam Example".into()),
            provider: Some("imap".into()),
            imap: Some(imap),
            smtp: Some(smtp_at),
            smtp_security: Some("tls".into()),
            ca_file: std::env::var("TUIMAIL_IMAP_CA").ok(),
            ..Default::default()
        };
        let account = Account::from_config(&cfg).expect("account");
        let pw = "testpass";
        let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
        rt.block_on(async {
            let mut s = session(&account, pw).await;
            for m in ["Drafts", "Sent", "Trash", "Junk"] {
                let _ = s.create(m).await;
            }
            let _ = s.logout().await;
        });

        // Both servers take the password; a wrong one is told apart.
        assert_eq!(test_login(&account, &Login::Password(pw.into())), Ok(()));
        let wrong = rt.block_on(smtp::check(&account, &Login::Password("not it".into())));
        assert!(matches!(wrong, Err(SendError::Auth(_))), "{wrong:?}");
        if let Ok(starttls) = std::env::var("TUIMAIL_SMTP_STARTTLS") {
            let a = Account::from_config(&AccountConfig { smtp: Some(starttls), smtp_security: None, ..cfg.clone() })
                .unwrap();
            assert!(a.smtp_starttls());
            assert_eq!(rt.block_on(smtp::check(&a, &Login::Password(pw.into()))), Ok(()));
        }

        let (tx, rx) = std::sync::mpsc::channel();
        let h = spawn(0, account.clone(), Secret::Password(pw.into()), tx);
        wait(&rx, 30, "first sync", |e| matches!(e, Event::State { state: State::Idle, .. }));
        let mid = mime::new_message_id("sam@localhost");
        let from = Addr::new("Sam Example", "sam@localhost");
        let to = [Addr::new("Ada", "ada@example.org")];
        let bcc = [Addr::new("Hidden", "hidden@example.org")];
        let body = "Thursday works.\n.a line that starts with a dot\n\n**Bring** the glaze.";
        let html = crate::markdown::to_html(body);
        let build = |bcc: &[Addr], html: Option<&str>| {
            mime::build(&mime::Outgoing {
                from: &from,
                to: &to,
                cc: &[],
                bcc,
                subject: "Kiln rota",
                body,
                html,
                message_id: &mid,
                in_reply_to: "",
                references: &[],
                date: chrono::Local::now(),
                attachments: vec![("rota.txt".into(), b"Mon: Ada".to_vec())],
            })
        };
        // Saved as a draft while it was written.
        h.send(Op::Draft { raw: build(&[], None), replace: None });
        let raw = build(&bcc, Some(&html));
        let env = smtp::Envelope {
            from: "sam@localhost".into(),
            to: vec!["ada@example.org".into(), "hidden@example.org".into()],
        };
        assert!(h.send_mail(SendJob { id: "t1".into(), env, data: mime::without_bcc(&raw) }));
        match wait(&rx, 30, "sent", |e| matches!(e, Event::Sent { .. })) {
            Event::Sent { id, result, .. } => assert_eq!((id.as_str(), result), ("t1", Ok(()))),
            _ => unreachable!(),
        }
        for id in ["t1", "t2"] {
            // Twice: the second time finds it there and adds nothing.
            h.send(Op::FileSent { id: id.into(), raw: raw.clone(), message_id: mid.clone() });
            match wait(&rx, 30, "filed", |e| matches!(e, Event::Filed { .. })) {
                Event::Filed { id: got, error } => assert_eq!((got.as_str(), error), (id, None)),
                _ => unreachable!(),
            }
        }
        drop(h);

        rt.block_on(async {
            let mut s = session(&account, pw).await;
            let q = format!("HEADER Message-ID {}", quote(&mid));
            s.select("Sent").await.unwrap();
            let sent = s.uid_search(&q).await.unwrap();
            assert_eq!(sent.len(), 1, "one copy in Sent");
            let uid = *sent.iter().next().unwrap();
            let f: Vec<Fetch> =
                s.uid_fetch(uid.to_string(), "(FLAGS BODY.PEEK[HEADER])").await.unwrap().try_collect().await.unwrap();
            let head = String::from_utf8_lossy(f[0].header().unwrap()).into_owned();
            assert!(head.contains("hidden@example.org"), "your copy keeps Bcc");
            assert!(f[0].flags().any(|x| matches!(x, Flag::Seen)));
            s.select("Drafts").await.unwrap();
            assert!(s.uid_search(&q).await.unwrap().is_empty(), "the draft is gone");
            let _ = s.logout().await;
        });

        // What arrived.
        let list = http_get(&api, "/api/v1/messages");
        assert!(list.contains(mid.trim_matches(['<', '>'])), "delivered: {list}");
        assert!(list.contains("hidden@example.org"), "Bcc got it too");
        let got = http_get(&api, "/api/v1/message/latest/raw");
        let got = got.split_once("\r\n\r\n").map(|(_, b)| b).unwrap_or(&got);
        // Mailpit puts its own Bcc line (from the envelope) and Received
        // above the message; ours starts at Date.
        let ours = &got[got.find("\nDate: ").expect("our headers")..];
        assert!(!ours.contains("hidden@example.org") && !ours.contains("\nBcc:"), "no Bcc in what they got");
        assert!(ours.contains("Subject: Kiln rota") && ours.contains("From: Sam Example <sam@localhost>"));
        assert!(ours.contains("\r\n.a line that starts with a dot"), "dots come through as written");
        assert!(ours.contains("text/html") && ours.contains("rota.txt"));
        let _ = std::fs::remove_dir_all(tmp);
    }

    /// PGP for real: encrypted mail from Dovecot opens, its sender's
    /// Autocrypt key is collected, nothing readable reaches the cache, and
    /// encrypted mail goes out through Mailpit sealed. As real_send.
    #[test]
    #[ignore]
    fn real_pgp() {
        use crate::openpgp as op;
        use crate::seal::{self, Found, How};
        let (Ok(imap), Ok(smtp_at), Ok(api)) =
            (std::env::var("TUIMAIL_IMAP_TEST"), std::env::var("TUIMAIL_SMTP_TEST"), std::env::var("TUIMAIL_MAILPIT"))
        else {
            return;
        };
        let _turn = ONE_AT_A_TIME.lock().unwrap_or_else(|e| e.into_inner());
        let tmp = std::env::temp_dir().join(format!("tuimail-pgp-{}", std::process::id()));
        // SAFETY: as in real_server.
        unsafe { std::env::set_var("XDG_CACHE_HOME", &tmp) };
        let user = format!("pgp{}@localhost", std::process::id());
        let cfg = AccountConfig {
            address: user.clone(),
            from_name: Some("Sam Example".into()),
            provider: Some("imap".into()),
            imap: Some(imap),
            smtp: Some(smtp_at),
            smtp_security: Some("tls".into()),
            ca_file: std::env::var("TUIMAIL_IMAP_CA").ok(),
            ..Default::default()
        };
        let account = Account::from_config(&cfg).expect("account");
        let pw = "testpass";
        let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();

        let sam = op::generate("Sam Example", &user).unwrap();
        let ada = op::generate("Ada", "ada@example.org").unwrap();
        let (sam_pub, ada_pub) = (sam.to_public_key(), ada.to_public_key());
        let secret = "the gate code is 4471";
        let me = [Addr::new("Sam Example", &user)];
        let from_ada = Addr::new("Ada", "ada@example.org");
        let o = mime::Outgoing {
            from: &from_ada,
            to: &me,
            cc: &[],
            bcc: &[],
            subject: "Allotment gate",
            body: secret,
            html: None,
            message_id: "<gate@example.org>",
            in_reply_to: "",
            references: &[],
            date: chrono::Local::now(),
            attachments: vec![("plot-map.txt".into(), b"plot 14, by the water butt".to_vec())],
        };
        let how = How::Encrypt { to: vec![&sam_pub, &ada_pub], hidden: vec![], signer: &ada };
        let raw = seal::build(&o, how, Some(&op::autocrypt("ada@example.org", &ada_pub))).unwrap();
        rt.block_on(async {
            let mut s = session(&account, pw).await;
            for m in ["Drafts", "Sent", "Trash", "Junk"] {
                let _ = s.create(m).await;
            }
            s.append("INBOX", Some("()"), None, &raw).await.expect("append");
            let _ = s.logout().await;
        });

        let (tx, rx) = std::sync::mpsc::channel();
        let h = spawn(0, account.clone(), Secret::Password(pw.into()), tx);
        let mut autocrypt = None;
        let mut row = None;
        let deadline = std::time::Instant::now() + Duration::from_secs(30);
        while (autocrypt.is_none() || row.is_none()) && std::time::Instant::now() < deadline {
            match rx.recv_timeout(Duration::from_secs(1)) {
                Ok(Event::Autocrypt { from, value, .. }) => autocrypt = Some((from, value)),
                Ok(Event::Rows { rows, .. }) => {
                    if let Some(r) = rows.into_iter().find(|r| r.message_id == "<gate@example.org>") {
                        row = Some(r);
                    }
                }
                _ => {}
            }
        }
        let (from, value) = autocrypt.expect("the Autocrypt header came with the headers");
        assert_eq!(from, "ada@example.org");
        let (addr, keys) = op::parse_autocrypt(&value).expect("it parses");
        assert_eq!(addr, "ada@example.org");
        assert_eq!(op::fingerprint(&keys[0]), op::fingerprint(&ada_pub));
        let row = row.expect("the message's row");
        assert_eq!(row.subject, "...");
        assert!(row.parts.iter().any(|p| p.mime == "application/pgp-encrypted"), "{:?}", row.parts);

        // The whole message, as the reader asks for it to open it.
        let dest = tmp.join("whole.eml");
        h.send(Op::Attachment { key: row.id, section: String::new(), dest: dest.clone(), purpose: Purpose::Pgp });
        let path = match wait(&rx, 30, "the whole message", |e| matches!(e, Event::Attachment { .. })) {
            Event::Attachment { result, purpose, .. } => {
                assert_eq!(purpose, Purpose::Pgp);
                result.expect("fetched")
            }
            _ => unreachable!(),
        };
        let whole = std::fs::read(&path).unwrap();
        let Found::Encrypted(armored) = seal::find(&whole) else { panic!("not PGP/MIME as fetched") };
        let keys = op::tests::Keys(vec![ada_pub.clone()]);
        let opened = op::decrypt(&armored, &[&sam], &keys).expect("Sam can read it");
        assert!(matches!(opened.verdict, op::Verdict::Good { .. }));
        let inner = seal::read_inner(&opened.data);
        assert_eq!(inner.subject.as_deref(), Some("Allotment gate"));
        assert!(inner.text.contains(secret));
        assert_eq!(inner.attachments[0].2, b"plot 14, by the water butt");

        // Let the body cache fill, then look: nothing readable in it.
        std::thread::sleep(Duration::from_secs(3));
        drop(h);
        std::thread::sleep(Duration::from_millis(500));
        let mut seen = 0;
        for e in walk(&tmp) {
            if e == path {
                continue;
            }
            let bytes = std::fs::read(&e).unwrap_or_default();
            seen += bytes.len();
            let text = String::from_utf8_lossy(&bytes);
            assert!(!text.contains("gate code") && !text.contains("Allotment gate"), "readable in {}", e.display());
        }
        assert!(seen > 0, "the cache has something in it");

        // Sending: sealed for Ada and Sam, and only that reaches Mailpit.
        let sam_smtp = Account::from_config(&AccountConfig { address: "sam@localhost".into(), ..cfg.clone() }).unwrap();
        let from_sam = Addr::new("Sam Example", "sam@localhost");
        let to_ada = [from_ada.clone()];
        let mid = mime::new_message_id("sam@localhost");
        let o = mime::Outgoing {
            from: &from_sam,
            to: &to_ada,
            cc: &[],
            bcc: &[],
            subject: "Re: Allotment gate",
            body: "Got it, see you at ten.",
            html: None,
            message_id: &mid,
            in_reply_to: "<gate@example.org>",
            references: &["<gate@example.org>".to_string()],
            date: chrono::Local::now(),
            attachments: vec![],
        };
        let how = How::Encrypt { to: vec![&sam_pub, &ada_pub], hidden: vec![], signer: &sam };
        let out = seal::build(&o, how, Some(&op::autocrypt("sam@localhost", &sam_pub))).unwrap();
        let env = smtp::Envelope { from: "sam@localhost".into(), to: vec!["ada@example.org".into()] };
        rt.block_on(smtp::send(&sam_smtp, &Login::Password(pw.into()), &env, &mime::without_bcc(&out))).expect("sent");
        let list = http_get(&api, "/api/v1/messages");
        assert!(list.contains(mid.trim_matches(['<', '>'])), "delivered: {list}");
        let got = http_get(&api, "/api/v1/message/latest/raw");
        assert!(got.contains("multipart/encrypted") && got.contains("Subject: ..."), "sealed as it went");
        assert!(!got.contains("see you at ten") && !got.contains("Allotment"), "nothing readable went");
        // Past the HTTP answer's own head; Mailpit's lines above ours are
        // only more header fields.
        let got = got.split_once("\r\n\r\n").map(|(_, b)| b).unwrap_or(&got);
        let Found::Encrypted(armored) = seal::find(got.as_bytes()) else { panic!("not sealed") };
        let keys = op::tests::Keys(vec![sam_pub.clone()]);
        let opened = op::decrypt(&armored, &[&ada], &keys).expect("Ada can read it");
        assert!(seal::read_inner(&opened.data).text.contains("see you at ten"));
        let _ = std::fs::remove_dir_all(tmp);
    }

    fn walk(dir: &std::path::Path) -> Vec<PathBuf> {
        let mut out = Vec::new();
        for e in std::fs::read_dir(dir).into_iter().flatten().flatten() {
            let p = e.path();
            if p.is_dir() {
                out.extend(walk(&p));
            } else {
                out.push(p);
            }
        }
        out
    }

    /// Time a first sync of an existing big mailbox: TUIMAIL_BULK_USER.
    #[test]
    #[ignore]
    fn bulk_timing() {
        let (Ok(server), Ok(user)) = (std::env::var("TUIMAIL_IMAP_TEST"), std::env::var("TUIMAIL_BULK_USER")) else {
            return;
        };
        let cfg = AccountConfig {
            address: user.clone(),
            provider: Some("imap".into()),
            imap: Some(server),
            ca_file: std::env::var("TUIMAIL_IMAP_CA").ok(),
            ..Default::default()
        };
        let account = Account::from_config(&cfg).unwrap();
        let (tx, rx) = std::sync::mpsc::channel();
        let start = Instant::now();
        let h = spawn(0, account, Secret::Password("testpass".into()), tx);
        let mut headers = None;
        loop {
            match rx.recv_timeout(Duration::from_secs(600)).expect("event") {
                Event::State { state: State::Syncing { folder, .. }, .. }
                    if folder == "Message text" && headers.is_none() =>
                {
                    headers = Some(start.elapsed());
                }
                Event::State { state: State::Idle, .. } => break,
                Event::State { state: State::Offline(m), .. } => panic!("{m}"),
                _ => {}
            }
        }
        println!("headers in {:?}, bodies done in {:?}", headers.unwrap_or_default(), start.elapsed());
        drop(h);
    }

    fn listed(rows: &[(&str, &str)]) -> Vec<Listed> {
        rows.iter()
            .map(|(attrs, path)| Listed {
                path: path.to_string(),
                attrs: attrs.split_whitespace().map(str::to_string).collect(),
                delim: Some("/".into()),
            })
            .collect()
    }

    #[test]
    fn gmail_folders_are_labels() {
        let list = listed(&[
            ("\\HasNoChildren", "INBOX"),
            ("\\HasNoChildren", "Receipts"),
            ("\\HasChildren", "Travel"),
            ("\\HasNoChildren", "Travel/2026"),
            ("\\HasChildren \\Noselect", "[Gmail]"),
            ("\\All \\HasNoChildren", "[Gmail]/All Mail"),
            ("\\Drafts \\HasNoChildren", "[Gmail]/Drafts"),
            ("\\HasNoChildren \\Important", "[Gmail]/Important"),
            ("\\HasNoChildren \\Sent", "[Gmail]/Sent Mail"),
            ("\\HasNoChildren \\Junk", "[Gmail]/Spam"),
            ("\\Flagged \\HasNoChildren", "[Gmail]/Starred"),
            ("\\HasNoChildren \\Trash", "[Gmail]/Trash"),
        ]);
        let (plan, gmail) = build_plan(&list, true);
        assert!(gmail);
        assert_eq!(plan.sync, vec!["[Gmail]/All Mail", "[Gmail]/Spam", "[Gmail]/Trash"]);
        assert_eq!(plan.primary, "[Gmail]/All Mail");
        let shown: Vec<(&str, &str)> = plan.folders.iter().map(|f| (f.name.as_str(), f.role.as_str())).collect();
        assert_eq!(
            shown,
            vec![
                ("Inbox", "inbox"),
                ("Drafts", "drafts"),
                ("Sent", "sent"),
                ("Archive", "archive"),
                ("Spam", "spam"),
                ("Trash", "trash"),
                ("Receipts", "label"),
                ("Travel", "label"),
                ("Travel/2026", "label"),
            ]
        );
    }

    #[test]
    fn icloud_and_dovecot_folders() {
        let list = listed(&[
            ("\\HasNoChildren", "Sent"),
            ("\\HasNoChildren \\Sent", "Sent Messages"),
            ("\\HasNoChildren \\Drafts", "Drafts"),
            ("\\HasNoChildren \\Trash", "Deleted Messages"),
            ("\\HasNoChildren \\Junk", "Junk"),
            ("\\HasNoChildren \\Archive", "Archive"),
            ("\\HasNoChildren", "INBOX"),
            ("\\HasNoChildren", "Notes"),
            ("\\HasNoChildren", "Trash"),
        ]);
        let (plan, gmail) = build_plan(&list, false);
        assert!(!gmail);
        assert_eq!(plan.path("sent").map(String::as_str), Some("Sent Messages"), "special-use beats the name");
        assert_eq!(plan.path("trash").map(String::as_str), Some("Deleted Messages"));
        assert_eq!(plan.sync.first().map(String::as_str), Some("INBOX"));
        assert_eq!(plan.sync.len(), 9);
        let extra: Vec<&str> = plan.folders.iter().filter(|f| f.role == "folder").map(|f| f.name.as_str()).collect();
        assert_eq!(extra, vec!["Notes", "Sent", "Trash"]);
        // No special-use at all: names decide.
        let (plan, _) = build_plan(&listed(&[("", "INBOX"), ("", "INBOX/Sent Items"), ("", "INBOX/Spam")]), false);
        assert_eq!(plan.path("sent").map(String::as_str), Some("INBOX/Sent Items"));
        assert_eq!(plan.path("spam").map(String::as_str), Some("INBOX/Spam"));
    }

    #[test]
    fn uid_sets_and_roles() {
        assert_eq!(uid_set(&[5, 1, 2, 3, 9, 8]), "1:3,5,8:9");
        assert_eq!(gmail_role(&["\\Inbox".into(), "\\Sent".into()], &[]), "inbox");
        assert_eq!(gmail_role(&["\\Sent".into()], &[]), "sent");
        assert_eq!(gmail_role(&["Travel".into()], &[]), "archive");
        assert_eq!(role_by_name("INBOX.Sent Items", Some(".")), Some("sent"));
        assert_eq!(display_name("INBOX.Clients.Acme", Some(".")), "Clients/Acme");
        assert_eq!(quote("a\"b\\c"), "\"a\\\"b\\\\c\"");
    }
}
