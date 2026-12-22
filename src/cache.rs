//! The local copy of your mail: SQLite in WAL mode, so the UI and the sync
//! workers each keep a connection. The server stays the source of truth;
//! everything here can be thrown away and fetched again.

use std::collections::HashSet;
use std::path::{Path, PathBuf};

use rusqlite::{Connection, OptionalExtension, params};

use crate::data::{Addr, Role};
use crate::flowed::Flow;
use crate::mime::Part;
use crate::sync::Change;

/// Bumped when what the cache keeps changes enough to fetch it again.
const VERSION: i64 = 2;
/// Bumped when what's kept only needs putting right, by `Cache::repair`.
const REPAIRED: i64 = 3;

const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS folders (
    account     TEXT NOT NULL,
    path        TEXT NOT NULL,
    name        TEXT NOT NULL,
    role        TEXT NOT NULL,
    uidvalidity INTEGER NOT NULL DEFAULT 0,
    uidnext     INTEGER NOT NULL DEFAULT 0,
    modseq      INTEGER NOT NULL DEFAULT 0,
    count       INTEGER NOT NULL DEFAULT 0,
    PRIMARY KEY (account, path)
);
CREATE TABLE IF NOT EXISTS messages (
    id          INTEGER PRIMARY KEY AUTOINCREMENT,
    account     TEXT NOT NULL,
    mailbox     TEXT NOT NULL,
    uid         INTEGER NOT NULL,
    gm_msgid    INTEGER,
    role        TEXT NOT NULL,
    message_id  TEXT NOT NULL DEFAULT '',
    in_reply_to TEXT NOT NULL DEFAULT '',
    refs        TEXT NOT NULL DEFAULT '',
    sender      TEXT NOT NULL DEFAULT '',
    recipients  TEXT NOT NULL DEFAULT '',
    copies      TEXT NOT NULL DEFAULT '',
    subject     TEXT NOT NULL DEFAULT '',
    date        INTEGER NOT NULL DEFAULT 0,
    size        INTEGER NOT NULL DEFAULT 0,
    flags       TEXT NOT NULL DEFAULT '',
    labels      TEXT NOT NULL DEFAULT '',
    parts       TEXT NOT NULL DEFAULT '',
    preview     TEXT NOT NULL DEFAULT '',
    has_body    INTEGER NOT NULL DEFAULT 0,
    body        TEXT,
    html        TEXT,
    list        TEXT,
    reply_to    TEXT,
    UNIQUE (account, mailbox, uid)
);
CREATE INDEX IF NOT EXISTS messages_by_date ON messages (account, has_body, date);
CREATE TABLE IF NOT EXISTS synced (
    account TEXT PRIMARY KEY,
    at      INTEGER NOT NULL
);
CREATE TABLE IF NOT EXISTS unsent (
    id      INTEGER PRIMARY KEY AUTOINCREMENT,
    account TEXT NOT NULL,
    change  TEXT NOT NULL
);
CREATE TABLE IF NOT EXISTS signed (
    message_id TEXT PRIMARY KEY
);
CREATE VIRTUAL TABLE IF NOT EXISTS search USING fts5 (
    subject, people, body,
    content = '', contentless_delete = 1,
    tokenize = 'unicode61 remove_diacritics 2'
);
";

/// Where the cache lives: $XDG_CACHE_HOME/tuimail, ~/Library/Caches/tuimail
/// on macOS, ~/.cache/tuimail elsewhere.
pub fn dir() -> Option<PathBuf> {
    if let Some(x) = std::env::var_os("XDG_CACHE_HOME").map(PathBuf::from).filter(|p| p.is_absolute()) {
        return Some(x.join("tuimail"));
    }
    let home = PathBuf::from(std::env::var_os("HOME")?);
    if cfg!(target_os = "macos") {
        Some(home.join("Library/Caches/tuimail"))
    } else {
        Some(home.join(".cache/tuimail"))
    }
}

pub fn role_name(r: Role) -> &'static str {
    match r {
        Role::Inbox => "inbox",
        Role::Drafts => "drafts",
        Role::Sent => "sent",
        Role::Archive => "archive",
        Role::Spam => "spam",
        Role::Trash => "trash",
        Role::Label => "label",
        Role::AllInboxes | Role::Unread | Role::Flagged | Role::Waiting | Role::Folder | Role::Outbox => "folder",
    }
}

pub fn role_from(s: &str) -> Role {
    match s {
        "inbox" => Role::Inbox,
        "drafts" => Role::Drafts,
        "sent" => Role::Sent,
        "archive" => Role::Archive,
        "spam" => Role::Spam,
        "trash" => Role::Trash,
        "label" => Role::Label,
        _ => Role::Folder,
    }
}

/// A mailbox on the server, and how far we've synced it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct FolderRow {
    pub path: String,
    pub name: String,
    pub role: String,
    pub uidvalidity: u32,
    pub uidnext: u32,
    pub modseq: u64,
    pub count: u32,
}

/// One message's headers and state, as stored.
#[derive(Clone, Debug, Default)]
pub struct MessageRow {
    pub id: i64,
    pub account: String,
    pub mailbox: String,
    pub uid: u32,
    pub gm_msgid: Option<u64>,
    pub role: String,
    pub message_id: String,
    pub in_reply_to: String,
    pub references: Vec<String>,
    pub from: Addr,
    pub to: Vec<Addr>,
    pub cc: Vec<Addr>,
    pub subject: String,
    /// Unix seconds.
    pub date: i64,
    pub size: u32,
    pub flags: Vec<String>,
    pub labels: Vec<String>,
    pub parts: Vec<Part>,
    pub preview: String,
    pub has_body: bool,
    /// List-Unsubscribe as kept (see `data::Unsubscribe`); None if this
    /// row is from before it was fetched.
    pub list: Option<String>,
    /// Where it asks for replies, if it says; None if this row is from
    /// before that was fetched.
    pub reply_to: Option<Vec<Addr>>,
}

impl MessageRow {
    pub fn has_flag(&self, f: &str) -> bool {
        self.flags.iter().any(|x| x.eq_ignore_ascii_case(f))
    }
}

/// A message whose body we still need: where it lives and which parts to get.
#[derive(Clone, Debug)]
pub struct Wanted {
    pub id: i64,
    pub mailbox: String,
    pub uid: u32,
    pub parts: Vec<Part>,
}

const SEP: char = '\u{1e}';
const UNIT: char = '\u{1f}';

fn join_addrs(list: &[Addr]) -> String {
    list.iter().map(|a| format!("{}{UNIT}{}", a.name, a.addr)).collect::<Vec<_>>().join(&SEP.to_string())
}

/// Read as they'd be from the message: rows kept by older versions have
/// them as they were written.
fn split_addrs(s: &str) -> Vec<Addr> {
    if s.is_empty() {
        return Vec::new();
    }
    s.split(SEP)
        .map(|p| match p.split_once(UNIT) {
            Some((n, a)) => Addr::written(n, a),
            None => Addr::written("", p),
        })
        .collect()
}

fn join(list: &[String]) -> String {
    list.join(&SEP.to_string())
}

fn split(s: &str) -> Vec<String> {
    if s.is_empty() { Vec::new() } else { s.split(SEP).map(str::to_string).collect() }
}

/// Parts are kept as one line each: kind, section, mime, charset, encoding,
/// size, name, Content-ID, flow — kind being p (plain text), h (HTML) or a
/// (attachment).
fn join_parts(parts: &[Part]) -> String {
    parts
        .iter()
        .map(|p| {
            [
                p.kind.to_string().as_str(),
                &p.section,
                &p.mime,
                p.charset.as_deref().unwrap_or(""),
                &p.encoding,
                &p.size.to_string(),
                &p.name,
                &p.cid,
                p.flow.code(),
            ]
            .join(&UNIT.to_string())
        })
        .collect::<Vec<_>>()
        .join(&SEP.to_string())
}

fn split_parts(s: &str) -> Vec<Part> {
    if s.is_empty() {
        return Vec::new();
    }
    s.split(SEP)
        .filter_map(|line| {
            let f: Vec<&str> = line.split(UNIT).collect();
            // Rows kept before flow was looked for don't know it.
            let (kind, section, mime, charset, encoding, size, name, cid, flow) = match f[..] {
                [k, s, m, c, e, z, n] => (k, s, m, c, e, z, n, "", "?"),
                [k, s, m, c, e, z, n, i] => (k, s, m, c, e, z, n, i, "?"),
                [k, s, m, c, e, z, n, i, w] => (k, s, m, c, e, z, n, i, w),
                _ => return None,
            };
            let flow = if mime == "text/plain" { Flow::from_code(flow) } else { Flow::Fixed };
            Some(Part {
                flow,
                kind: kind.chars().next()?,
                section: section.into(),
                mime: mime.into(),
                charset: (!charset.is_empty()).then(|| charset.to_string()),
                encoding: encoding.into(),
                size: size.parse().unwrap_or(0),
                name: name.into(),
                cid: cid.into(),
            })
        })
        .collect()
}

fn people(m: &MessageRow) -> String {
    std::iter::once(&m.from)
        .chain(&m.to)
        .chain(&m.cc)
        .map(|a| format!("{} {}", a.name, a.addr))
        .collect::<Vec<_>>()
        .join(" ")
}

/// Turn what someone typed into an FTS5 query: every word must appear,
/// matching as a prefix; quoted phrases stay phrases.
pub fn fts_query(terms: &[String]) -> Option<String> {
    let parts: Vec<String> = terms
        .iter()
        .map(|t| t.trim())
        .filter(|t| !t.is_empty())
        .map(|t| {
            let q = t.replace('"', "\"\"");
            if t.contains(' ') { format!("\"{q}\"") } else { format!("\"{q}\"*") }
        })
        .collect();
    (!parts.is_empty()).then(|| parts.join(" AND "))
}

pub struct Cache {
    conn: Connection,
}

impl Cache {
    pub fn open(path: &Path) -> rusqlite::Result<Cache> {
        if let Some(parent) = path.parent() {
            let _ = std::fs::create_dir_all(parent);
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                let _ = std::fs::set_permissions(parent, std::fs::Permissions::from_mode(0o700));
            }
        }
        let conn = Connection::open(path)?;
        conn.busy_timeout(std::time::Duration::from_secs(10))?;
        conn.pragma_update(None, "journal_mode", "wal")?;
        conn.pragma_update(None, "synchronous", "normal")?;
        // Caches from before pictures (no Content-IDs) start again: the
        // server has everything.
        let version: i64 = conn.query_row("PRAGMA user_version", [], |r| r.get(0))?;
        if version < VERSION {
            conn.execute_batch(
                "DROP TABLE IF EXISTS messages; DROP TABLE IF EXISTS folders; DROP TABLE IF EXISTS search; \
                 DROP TABLE IF EXISTS pending; DROP TABLE IF EXISTS contacts; \
                 DROP TABLE IF EXISTS unsent;",
            )?;
        }
        conn.execute_batch(SCHEMA)?;
        // Added later: kept rows start without it (NULL: not known yet).
        for column in ["list", "reply_to"] {
            let has: bool =
                conn.query_row("SELECT COUNT(*) FROM pragma_table_info('messages') WHERE name = ?1", [column], |r| {
                    r.get(0)
                })?;
            if !has {
                conn.execute_batch(&format!("ALTER TABLE messages ADD COLUMN {column} TEXT"))?;
            }
        }
        // Finds the rows still to ask about; empty once they're all known.
        conn.execute_batch(
            "CREATE INDEX IF NOT EXISTS messages_reply_to_unknown ON messages (account, date) WHERE reply_to IS NULL",
        )?;
        let mut cache = Cache { conn };
        if version < REPAIRED {
            cache.transaction(Cache::repair)?;
        }
        Ok(cache)
    }

    /// Gmail's own labels were kept with their backslash doubled, so its
    /// Inbox, Sent and Drafts were all taken for Archive. Only what changes
    /// is fetched again, so the rows kept are put right here.
    fn repair(&self) -> rusqlite::Result<()> {
        self.conn.execute_batch(
            r"UPDATE messages SET labels =
                  substr(replace(char(30) || labels, char(30) || '\\', char(30) || '\'), 2)
              WHERE instr(char(30) || labels, char(30) || '\\') > 0;
              UPDATE messages SET role = CASE
                  WHEN instr(char(30) || labels || char(30), char(30) || '\Draft' || char(30)) > 0 THEN 'drafts'
                  WHEN instr(char(30) || labels || char(30), char(30) || '\Inbox' || char(30)) > 0 THEN 'inbox'
                  WHEN instr(char(30) || labels || char(30), char(30) || '\Sent' || char(30)) > 0 THEN 'sent'
                  ELSE role END
              WHERE role = 'archive' AND labels != '';",
        )?;
        self.conn.pragma_update(None, "user_version", REPAIRED)
    }

    pub fn open_default() -> Result<Cache, String> {
        let dir = dir().ok_or("no home directory for the cache")?;
        Cache::open(&dir.join("mail.sqlite")).map_err(|e| format!("cache: {e}"))
    }

    #[cfg(test)]
    pub fn memory() -> Cache {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch(SCHEMA).unwrap();
        Cache { conn }
    }

    pub fn transaction<T>(&mut self, f: impl FnOnce(&Cache) -> rusqlite::Result<T>) -> rusqlite::Result<T> {
        self.conn.execute_batch("BEGIN IMMEDIATE")?;
        match f(self) {
            Ok(v) => {
                self.conn.execute_batch("COMMIT")?;
                Ok(v)
            }
            Err(e) => {
                let _ = self.conn.execute_batch("ROLLBACK");
                Err(e)
            }
        }
    }

    // ── folders ─────────────────────────────────────────────────────────

    pub fn folders(&self, account: &str) -> rusqlite::Result<Vec<FolderRow>> {
        let mut st = self
            .conn
            .prepare("SELECT path, name, role, uidvalidity, uidnext, modseq, count FROM folders WHERE account = ?1")?;
        let rows = st.query_map([account], |r| {
            Ok(FolderRow {
                path: r.get(0)?,
                name: r.get(1)?,
                role: r.get(2)?,
                uidvalidity: r.get(3)?,
                uidnext: r.get(4)?,
                modseq: r.get::<_, i64>(5)? as u64,
                count: r.get(6)?,
            })
        })?;
        rows.collect()
    }

    pub fn folder(&self, account: &str, path: &str) -> rusqlite::Result<Option<FolderRow>> {
        Ok(self.folders(account)?.into_iter().find(|f| f.path == path))
    }

    /// Record the server's folder list, keeping sync state for folders we
    /// already knew. Folders that are gone take their messages with them;
    /// the ids of those messages are returned.
    pub fn set_folders(&self, account: &str, list: &[FolderRow]) -> rusqlite::Result<Vec<i64>> {
        let known = self.folders(account)?;
        let mut gone = Vec::new();
        for f in &known {
            if !list.iter().any(|n| n.path == f.path) {
                gone.extend(self.clear_mailbox(account, &f.path)?);
                self.conn.execute("DELETE FROM folders WHERE account = ?1 AND path = ?2", params![account, f.path])?;
            }
        }
        for f in list {
            self.conn.execute(
                "INSERT INTO folders (account, path, name, role) VALUES (?1, ?2, ?3, ?4)
                 ON CONFLICT (account, path) DO UPDATE SET name = excluded.name, role = excluded.role",
                params![account, f.path, f.name, f.role],
            )?;
        }
        Ok(gone)
    }

    /// A mailbox has another name on the server: its mail stays. Anything
    /// kept under the new name was another mailbox's, long gone; the ids of
    /// its messages are returned.
    pub fn rename_mailbox(&self, account: &str, from: &str, to: &str) -> rusqlite::Result<Vec<i64>> {
        let gone = self.clear_mailbox(account, to)?;
        self.conn.execute("DELETE FROM folders WHERE account = ?1 AND path = ?2", params![account, to])?;
        for sql in [
            "UPDATE folders SET path = ?3 WHERE account = ?1 AND path = ?2",
            "UPDATE messages SET mailbox = ?3 WHERE account = ?1 AND mailbox = ?2",
        ] {
            self.conn.execute(sql, params![account, from, to])?;
        }
        Ok(gone)
    }

    pub fn set_folder_state(&self, account: &str, f: &FolderRow) -> rusqlite::Result<()> {
        self.conn.execute(
            "UPDATE folders SET uidvalidity = ?3, uidnext = ?4, modseq = ?5, count = ?6 WHERE account = ?1 AND path = ?2",
            params![account, f.path, f.uidvalidity, f.uidnext, f.modseq as i64, f.count],
        )?;
        Ok(())
    }

    // ── messages ────────────────────────────────────────────────────────

    /// Insert or update a message's headers and state; returns its id.
    /// Many writes as one, for tests that fill a cache.
    #[cfg(test)]
    pub fn batch(&self, f: impl FnOnce(&Cache)) {
        self.conn.execute_batch("BEGIN").unwrap();
        f(self);
        self.conn.execute_batch("COMMIT").unwrap();
    }

    pub fn put(&self, m: &MessageRow) -> rusqlite::Result<i64> {
        let id: i64 = self.conn.query_row(
            "INSERT INTO messages (account, mailbox, uid, gm_msgid, role, message_id, in_reply_to, refs, sender,
                                   recipients, copies, subject, date, size, flags, labels, parts, preview, list,
                                   reply_to)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17, ?18, ?19, ?20)
             ON CONFLICT (account, mailbox, uid) DO UPDATE SET
                gm_msgid = excluded.gm_msgid, role = excluded.role, flags = excluded.flags, labels = excluded.labels,
                list = COALESCE(excluded.list, messages.list),
                reply_to = COALESCE(excluded.reply_to, messages.reply_to)
             RETURNING id",
            params![
                m.account,
                m.mailbox,
                m.uid,
                m.gm_msgid.map(|v| v as i64),
                m.role,
                m.message_id,
                m.in_reply_to,
                m.references.join(" "),
                join_addrs(std::slice::from_ref(&m.from)),
                join_addrs(&m.to),
                join_addrs(&m.cc),
                m.subject,
                m.date,
                m.size,
                m.flags.join(" "),
                join(&m.labels),
                join_parts(&m.parts),
                m.preview,
                m.list,
                m.reply_to.as_deref().map(join_addrs),
            ],
            |r| r.get(0),
        )?;
        self.conn.execute("DELETE FROM search WHERE rowid = ?1", [id])?;
        let body: Option<String> =
            self.conn.query_row("SELECT body FROM messages WHERE id = ?1", [id], |r| r.get(0)).optional()?.flatten();
        self.conn.execute(
            "INSERT INTO search (rowid, subject, people, body) VALUES (?1, ?2, ?3, ?4)",
            params![id, m.subject, people(m), body.unwrap_or_default()],
        )?;
        Ok(id)
    }

    fn row(r: &rusqlite::Row<'_>) -> rusqlite::Result<MessageRow> {
        let refs: String = r.get(8)?;
        let flags: String = r.get(15)?;
        Ok(MessageRow {
            id: r.get(0)?,
            account: r.get(1)?,
            mailbox: r.get(2)?,
            uid: r.get(3)?,
            gm_msgid: r.get::<_, Option<i64>>(4)?.map(|v| v as u64),
            role: r.get(5)?,
            message_id: r.get(6)?,
            in_reply_to: r.get(7)?,
            references: refs.split_whitespace().map(str::to_string).collect(),
            from: split_addrs(&r.get::<_, String>(9)?).into_iter().next().unwrap_or_default(),
            to: split_addrs(&r.get::<_, String>(10)?),
            cc: split_addrs(&r.get::<_, String>(11)?),
            subject: r.get(12)?,
            date: r.get(13)?,
            size: r.get(14)?,
            flags: flags.split_whitespace().map(str::to_string).collect(),
            labels: split(&r.get::<_, String>(16)?),
            parts: split_parts(&r.get::<_, String>(17)?),
            preview: r.get(18)?,
            has_body: r.get(19)?,
            list: r.get(20)?,
            reply_to: r.get::<_, Option<String>>(21)?.map(|s| split_addrs(&s)),
        })
    }

    const COLUMNS: &'static str = "id, account, mailbox, uid, gm_msgid, role, message_id, in_reply_to, refs, sender,
        recipients, copies, subject, date, size, flags, labels, parts, preview, has_body, list, reply_to";

    /// Every message of an account, oldest first.
    pub fn messages(&self, account: &str) -> rusqlite::Result<Vec<MessageRow>> {
        let mut st =
            self.conn.prepare(&format!("SELECT {} FROM messages WHERE account = ?1 ORDER BY date", Self::COLUMNS))?;
        let rows = st.query_map([account], Self::row)?;
        rows.collect()
    }

    pub fn message(&self, id: i64) -> rusqlite::Result<Option<MessageRow>> {
        self.conn
            .query_row(&format!("SELECT {} FROM messages WHERE id = ?1", Self::COLUMNS), [id], Self::row)
            .optional()
    }

    pub fn find(&self, account: &str, mailbox: &str, uid: u32) -> rusqlite::Result<Option<MessageRow>> {
        self.conn
            .query_row(
                &format!("SELECT {} FROM messages WHERE account = ?1 AND mailbox = ?2 AND uid = ?3", Self::COLUMNS),
                params![account, mailbox, uid],
                Self::row,
            )
            .optional()
    }

    /// Drafts with this Message-ID: what a message was before it was sent.
    pub fn drafts_with(&self, account: &str, message_id: &str) -> rusqlite::Result<Vec<MessageRow>> {
        let mut st = self.conn.prepare(&format!(
            "SELECT {} FROM messages WHERE account = ?1 AND message_id = ?2 AND role = 'drafts'",
            Self::COLUMNS
        ))?;
        let rows = st.query_map(params![account, message_id], Self::row)?;
        rows.collect()
    }

    /// UIDs we hold for a mailbox, with their ids.
    pub fn uids(&self, account: &str, mailbox: &str) -> rusqlite::Result<Vec<(u32, i64)>> {
        let mut st = self.conn.prepare("SELECT uid, id FROM messages WHERE account = ?1 AND mailbox = ?2")?;
        let rows = st.query_map(params![account, mailbox], |r| Ok((r.get(0)?, r.get(1)?)))?;
        rows.collect()
    }

    /// Flags and labels we hold for a mailbox, by UID.
    pub fn states(
        &self,
        account: &str,
        mailbox: &str,
    ) -> rusqlite::Result<std::collections::HashMap<u32, (i64, String, String)>> {
        let mut st =
            self.conn.prepare("SELECT uid, id, flags, labels FROM messages WHERE account = ?1 AND mailbox = ?2")?;
        let rows = st.query_map(params![account, mailbox], |r| Ok((r.get(0)?, (r.get(1)?, r.get(2)?, r.get(3)?))))?;
        rows.collect()
    }

    pub fn set_flags(
        &self,
        id: i64,
        flags: &[String],
        labels: Option<&[String]>,
        role: Option<&str>,
    ) -> rusqlite::Result<()> {
        self.conn.execute("UPDATE messages SET flags = ?2 WHERE id = ?1", params![id, flags.join(" ")])?;
        if let Some(l) = labels {
            self.conn.execute("UPDATE messages SET labels = ?2 WHERE id = ?1", params![id, join(l)])?;
        }
        if let Some(r) = role {
            self.conn.execute("UPDATE messages SET role = ?2 WHERE id = ?1", params![id, r])?;
        }
        Ok(())
    }

    /// A message now lives somewhere else on the server.
    pub fn relocate(&self, id: i64, mailbox: &str, uid: u32, role: &str) -> rusqlite::Result<()> {
        // A copy may already be there from a sync that raced us.
        let account: String = self.conn.query_row("SELECT account FROM messages WHERE id = ?1", [id], |r| r.get(0))?;
        if let Some(dup) = self.find(&account, mailbox, uid)?.filter(|d| d.id != id) {
            self.remove(&[dup.id])?;
        }
        self.conn.execute(
            "UPDATE messages SET mailbox = ?2, uid = ?3, role = ?4 WHERE id = ?1",
            params![id, mailbox, uid, role],
        )?;
        Ok(())
    }

    pub fn remove(&self, ids: &[i64]) -> rusqlite::Result<()> {
        for id in ids {
            self.conn.execute("DELETE FROM messages WHERE id = ?1", [id])?;
            self.conn.execute("DELETE FROM search WHERE rowid = ?1", [id])?;
        }
        Ok(())
    }

    /// Forget everything kept for an account (it was removed); returns the
    /// keys its messages had.
    pub fn forget_account(&self, account: &str) -> rusqlite::Result<Vec<i64>> {
        let ids: Vec<i64> = {
            let mut st = self.conn.prepare("SELECT id FROM messages WHERE account = ?1")?;
            st.query_map([account], |r| r.get(0))?.collect::<rusqlite::Result<_>>()?
        };
        let tx = self.conn.unchecked_transaction()?;
        for id in &ids {
            tx.execute("DELETE FROM search WHERE rowid = ?1", [id])?;
        }
        tx.execute(
            "DELETE FROM signed WHERE message_id IN (SELECT message_id FROM messages WHERE account = ?1)",
            [account],
        )?;
        tx.execute("DELETE FROM messages WHERE account = ?1", [account])?;
        tx.execute("DELETE FROM folders WHERE account = ?1", [account])?;
        tx.execute("DELETE FROM synced WHERE account = ?1", [account])?;
        tx.execute("DELETE FROM unsent WHERE account = ?1", [account])?;
        tx.commit()?;
        Ok(ids)
    }

    // ── changes on their way to the server ──────────────────────────────

    /// Keep changes until the server has them; each gets its id here.
    pub fn keep_changes(&self, account: &str, changes: &mut [Change]) -> rusqlite::Result<()> {
        let tx = self.conn.unchecked_transaction()?;
        let mut ids = Vec::with_capacity(changes.len());
        {
            let mut st = tx.prepare("INSERT INTO unsent (account, change) VALUES (?1, ?2)")?;
            for c in changes.iter() {
                let text = serde_json::to_string(c).map_err(|e| rusqlite::Error::ToSqlConversionFailure(e.into()))?;
                ids.push(st.insert(params![account, text])?);
            }
        }
        tx.commit()?;
        for (c, id) in changes.iter_mut().zip(ids) {
            c.id = id;
        }
        Ok(())
    }

    /// Changes the server doesn't have yet, in the order they were made.
    pub fn unsent(&self, account: &str) -> rusqlite::Result<Vec<Change>> {
        let mut st = self.conn.prepare("SELECT id, change FROM unsent WHERE account = ?1 ORDER BY id")?;
        let rows = st.query_map([account], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?)))?;
        let mut out = Vec::new();
        for row in rows {
            let (id, text) = row?;
            if let Ok(c) = serde_json::from_str::<Change>(&text) {
                out.push(Change { id, ..c });
            }
        }
        Ok(out)
    }

    /// The server has these, or won't take them.
    pub fn done_with(&self, changes: &[Change]) -> rusqlite::Result<()> {
        let tx = self.conn.unchecked_transaction()?;
        for c in changes.iter().filter(|c| c.id != 0) {
            tx.execute("DELETE FROM unsent WHERE id = ?1", [c.id])?;
        }
        tx.commit()
    }

    /// When an account was last wholly up to date (seconds since 1970).
    pub fn synced(&self, account: &str) -> Option<i64> {
        self.conn.query_row("SELECT at FROM synced WHERE account = ?1", [account], |r| r.get(0)).ok()
    }

    pub fn set_synced(&self, account: &str, at: i64) {
        let _ = self.conn.execute(
            "INSERT INTO synced (account, at) VALUES (?1, ?2) ON CONFLICT (account) DO UPDATE SET at = excluded.at",
            rusqlite::params![account, at],
        );
    }

    /// Whether a draft is one to sign when it goes.
    pub fn signed(&self, message_id: &str) -> bool {
        self.conn.query_row("SELECT 1 FROM signed WHERE message_id = ?1", [message_id], |_| Ok(())).is_ok()
    }

    pub fn set_signed(&self, message_id: &str, sign: bool) {
        let sql = if sign {
            "INSERT OR IGNORE INTO signed (message_id) VALUES (?1)"
        } else {
            "DELETE FROM signed WHERE message_id = ?1"
        };
        let _ = self.conn.execute(sql, [message_id]);
    }

    /// Forget a mailbox's messages (its UIDVALIDITY changed, or it's gone).
    pub fn clear_mailbox(&self, account: &str, mailbox: &str) -> rusqlite::Result<Vec<i64>> {
        let ids: Vec<i64> = self.uids(account, mailbox)?.into_iter().map(|(_, id)| id).collect();
        self.remove(&ids)?;
        self.conn.execute(
            "UPDATE folders SET uidvalidity = 0, uidnext = 0, modseq = 0, count = 0 WHERE account = ?1 AND path = ?2",
            params![account, mailbox],
        )?;
        Ok(ids)
    }

    // ── bodies ──────────────────────────────────────────────────────────

    pub fn set_list(&self, id: i64, list: &str) -> rusqlite::Result<()> {
        self.conn.execute("UPDATE messages SET list = ?2 WHERE id = ?1", params![id, list])?;
        Ok(())
    }

    /// Messages we haven't asked where they want replies, newest first: id,
    /// mailbox and UID.
    pub fn unknown_reply_to(&self, account: &str, limit: usize) -> rusqlite::Result<Vec<(i64, String, u32)>> {
        let mut st = self.conn.prepare(
            "SELECT id, mailbox, uid FROM messages
             WHERE account = ?1 AND reply_to IS NULL ORDER BY date DESC LIMIT ?2",
        )?;
        let rows = st.query_map(params![account, limit as i64], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?;
        rows.collect()
    }

    pub fn set_reply_to(&self, id: i64, to: &[Addr]) -> rusqlite::Result<()> {
        self.conn.execute("UPDATE messages SET reply_to = ?2 WHERE id = ?1", params![id, join_addrs(to)])?;
        Ok(())
    }

    pub fn set_body(&self, id: i64, body: &str, html: Option<&str>, preview: &str) -> rusqlite::Result<()> {
        self.conn.execute(
            "UPDATE messages SET body = ?2, html = ?3, preview = ?4, has_body = 1 WHERE id = ?1",
            params![id, body, html, preview],
        )?;
        let (subject, people): (String, String) = self.conn.query_row(
            "SELECT subject, sender || ' ' || recipients || ' ' || copies FROM messages WHERE id = ?1",
            [id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )?;
        let people = people.replace([SEP, UNIT], " ");
        self.conn.execute("DELETE FROM search WHERE rowid = ?1", [id])?;
        self.conn.execute(
            "INSERT INTO search (rowid, subject, people, body) VALUES (?1, ?2, ?3, ?4)",
            params![id, subject, people, body],
        )?;
        Ok(())
    }

    pub fn body(&self, id: i64) -> rusqlite::Result<Option<(String, Option<String>)>> {
        self.conn
            .query_row("SELECT body, html FROM messages WHERE id = ?1 AND has_body = 1", [id], |r| {
                Ok((r.get::<_, Option<String>>(0)?.unwrap_or_default(), r.get(1)?))
            })
            .optional()
    }

    /// Messages since `since` (Unix seconds) without a body, newest first.
    pub fn wanted(&self, account: &str, since: i64, limit: usize) -> rusqlite::Result<Vec<Wanted>> {
        let mut st = self.conn.prepare(
            "SELECT id, mailbox, uid, parts FROM messages
             WHERE account = ?1 AND has_body = 0 AND date >= ?2 ORDER BY date DESC LIMIT ?3",
        )?;
        let rows = st.query_map(params![account, since, limit as i64], |r| {
            Ok(Wanted {
                id: r.get(0)?,
                mailbox: r.get(1)?,
                uid: r.get(2)?,
                parts: split_parts(&r.get::<_, String>(3)?),
            })
        })?;
        rows.collect()
    }

    /// Messages with a body kept, from before tuimail looked at whether
    /// their text flows: a scan of up to `scan` rows after id `after`, and
    /// where the next scan starts (None when there's no more).
    pub fn unknown_flow(&self, account: &str, after: i64, scan: usize) -> rusqlite::Result<(Vec<Wanted>, Option<i64>)> {
        let mut st = self.conn.prepare(
            "SELECT id, mailbox, uid, parts FROM messages
             WHERE account = ?1 AND has_body = 1 AND id > ?2 ORDER BY id LIMIT ?3",
        )?;
        let rows: Vec<Wanted> = st
            .query_map(params![account, after, scan as i64], |r| {
                Ok(Wanted {
                    id: r.get(0)?,
                    mailbox: r.get(1)?,
                    uid: r.get(2)?,
                    parts: split_parts(&r.get::<_, String>(3)?),
                })
            })?
            .collect::<rusqlite::Result<_>>()?;
        let next = (rows.len() == scan).then(|| rows.last().map(|w| w.id)).flatten();
        let unknown =
            rows.into_iter().filter(|w| w.parts.iter().any(|p| p.kind == 'p' && p.flow == Flow::Unknown)).collect();
        Ok((unknown, next))
    }

    pub fn set_parts(&self, id: i64, parts: &[Part]) -> rusqlite::Result<()> {
        self.conn.execute("UPDATE messages SET parts = ?2 WHERE id = ?1", params![id, join_parts(parts)])?;
        Ok(())
    }

    /// A row as an older tuimail kept it: no flow known, and this body
    /// (none: not fetched yet).
    #[cfg(test)]
    pub fn age(&self, id: i64, body: Option<&str>) {
        let kept: String = self.conn.query_row("SELECT parts FROM messages WHERE id = ?1", [id], |r| r.get(0)).unwrap();
        let old: Vec<&str> = kept.split(SEP).map(|p| p.rsplit_once(UNIT).unwrap().0).collect();
        let old = old.join(&SEP.to_string());
        self.conn
            .execute(
                "UPDATE messages SET parts = ?2, body = ?3, has_body = ?4 WHERE id = ?1",
                params![id, old, body, body.is_some()],
            )
            .unwrap();
    }

    /// Mark a message as having no readable body, so backfill moves on.
    pub fn no_body(&self, id: i64) -> rusqlite::Result<()> {
        self.conn.execute("UPDATE messages SET has_body = 1, body = COALESCE(body, '') WHERE id = ?1", [id])?;
        Ok(())
    }

    // ── search ──────────────────────────────────────────────────────────

    /// Ids of messages whose subject, people or body hold every term.
    pub fn search(&self, terms: &[String]) -> HashSet<i64> {
        let Some(q) = fts_query(terms) else { return HashSet::new() };
        let Ok(mut st) = self.conn.prepare("SELECT rowid FROM search WHERE search MATCH ?1 LIMIT 20000") else {
            return HashSet::new();
        };
        st.query_map([q], |r| r.get(0)).map(|rows| rows.filter_map(Result::ok).collect()).unwrap_or_default()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn addresses_kept_with_quotes_are_read_without() {
        let kept = format!("'bo@example.net'{UNIT}'bo@example.net'{SEP}Cy{UNIT}cy@example.net{SEP}di@example.net");
        let read: Vec<String> = split_addrs(&kept).iter().map(Addr::full).collect();
        assert_eq!(read, ["bo@example.net", "Cy <cy@example.net>", "di@example.net"]);
    }

    #[test]
    fn older_caches_learn_where_gmails_mail_is() {
        let dir = std::env::temp_dir().join(format!("tuimail-cache-labels-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let path = dir.join("mail.sqlite");
        let c = Cache::open(&path).unwrap();
        let put = |uid, role: &str, labels: &[&str]| {
            let labels = labels.iter().map(|l| l.to_string()).collect();
            c.put(&MessageRow { role: role.into(), labels, ..row(uid, "from before") }).unwrap()
        };
        let ids = [
            put(1, "archive", &[r"\\Important", r"\\Inbox"]),
            put(2, "archive", &["Travel", r"\\Sent"]),
            put(3, "archive", &["Inbox", r"\\Important"]),
            put(4, "trash", &[r"\\Inbox"]),
        ];
        c.conn.pragma_update(None, "user_version", VERSION).unwrap();
        drop(c);
        let c = Cache::open(&path).unwrap();
        let now = ids.map(|id| c.message(id).unwrap().unwrap());
        assert_eq!(now.each_ref().map(|r| r.role.as_str()), ["inbox", "sent", "archive", "trash"]);
        assert_eq!(now[0].labels, [r"\Important", r"\Inbox"]);
        assert_eq!(now[1].labels, ["Travel", r"\Sent"]);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn older_caches_learn_where_replies_go() {
        let dir = std::env::temp_dir().join(format!("tuimail-cache-reply-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let path = dir.join("mail.sqlite");
        let c = Cache::open(&path).unwrap();
        let old = c.put(&row(1, "from before")).unwrap();
        c.conn
            .execute_batch("DROP INDEX messages_reply_to_unknown; ALTER TABLE messages DROP COLUMN reply_to")
            .unwrap();
        drop(c);
        let c = Cache::open(&path).unwrap();
        let to = vec![Addr { name: "List".into(), addr: "list@example.org".into() }];
        c.put(&MessageRow { reply_to: Some(to.clone()), ..row(2, "new") }).unwrap();
        assert_eq!(c.unknown_reply_to("me@example.org", 10).unwrap(), vec![(old, "INBOX".to_string(), 1)]);
        c.set_reply_to(old, &[]).unwrap();
        assert!(c.unknown_reply_to("me@example.org", 10).unwrap().is_empty());
        // Seeing a message again doesn't forget it.
        let id = c.put(&row(2, "new")).unwrap();
        assert_eq!(c.message(id).unwrap().unwrap().reply_to, Some(to));
        let _ = std::fs::remove_dir_all(dir);
    }

    fn row(uid: u32, subject: &str) -> MessageRow {
        MessageRow {
            account: "me@example.org".into(),
            mailbox: "INBOX".into(),
            uid,
            role: "inbox".into(),
            from: Addr { name: "Ann Example".into(), addr: "ann@example.org".into() },
            to: vec![Addr { name: String::new(), addr: "me@example.org".into() }],
            subject: subject.into(),
            date: 1_800_000_000 + uid as i64,
            flags: vec!["\\Seen".into()],
            parts: vec![Part {
                kind: 'p',
                section: "1".into(),
                mime: "text/plain".into(),
                charset: Some("utf-8".into()),
                encoding: "quoted-printable".into(),
                size: 120,
                name: String::new(),
                cid: String::new(),
                flow: Flow::Flowed,
            }],
            ..Default::default()
        }
    }

    #[test]
    fn stores_searches_and_forgets() {
        let mut c = Cache::memory();
        c.set_folders(
            "me@example.org",
            &[FolderRow { path: "INBOX".into(), name: "Inbox".into(), role: "inbox".into(), ..Default::default() }],
        )
        .unwrap();
        let (a, b) = c
            .transaction(|c| Ok((c.put(&row(1, "Bread recipes")).unwrap(), c.put(&row(2, "Porto in May")).unwrap())))
            .unwrap();
        assert_eq!(c.put(&row(1, "Bread recipes")).unwrap(), a, "same uid, same row");
        let all = c.messages("me@example.org").unwrap();
        assert_eq!(all.len(), 2);
        assert_eq!(all[0].parts[0].encoding, "quoted-printable");
        assert_eq!(all[0].parts[0].flow, Flow::Flowed);
        assert_eq!(all[0].from.name, "Ann Example");
        assert_eq!(c.search(&["bre".into()]), HashSet::from([a]));
        assert_eq!(c.search(&["ann".into(), "porto".into()]), HashSet::from([b]));
        c.set_body(b, "We could take the night train.", None, "We could take the night train.").unwrap();
        assert_eq!(c.search(&["night train".into()]), HashSet::from([b]));
        assert_eq!(c.wanted("me@example.org", 0, 10).unwrap().iter().map(|w| w.id).collect::<Vec<_>>(), vec![a]);
        c.relocate(b, "Archive", 7, "archive").unwrap();
        assert_eq!(c.find("me@example.org", "Archive", 7).unwrap().map(|m| m.id), Some(b));
        assert_eq!(c.clear_mailbox("me@example.org", "INBOX").unwrap(), vec![a]);
        assert!(c.search(&["bread".into()]).is_empty());
    }

    #[test]
    fn changes_are_kept_until_the_server_has_them() {
        let c = Cache::memory();
        let mut made = vec![
            Change { key: 4, seen: Some(true), ..Default::default() },
            Change { key: 2, role: Some(Role::Archive), add_labels: vec!["Travel".into()], ..Default::default() },
        ];
        c.keep_changes("me@example.org", &mut made).unwrap();
        c.keep_changes("you@example.org", &mut [Change { key: 9, expunge: true, ..Default::default() }]).unwrap();
        assert!(made.iter().all(|c| c.id != 0));
        assert_eq!(c.unsent("me@example.org").unwrap(), made, "as they were, in order");
        c.done_with(&made[..1]).unwrap();
        assert_eq!(c.unsent("me@example.org").unwrap(), made[1..]);
        c.forget_account("me@example.org").unwrap();
        assert!(c.unsent("me@example.org").unwrap().is_empty());
        assert_eq!(c.unsent("you@example.org").unwrap().len(), 1);
    }

    #[test]
    fn rows_from_before_flow_are_found_and_fixed() {
        let mut c = Cache::memory();
        let (a, b) = c.transaction(|c| Ok((c.put(&row(1, "Old"))?, c.put(&row(2, "New"))?))).unwrap();
        c.set_body(a, "text \nmore", None, "text more").unwrap();
        c.set_body(b, "new", None, "new").unwrap();
        c.age(a, Some("text \nmore"));
        assert_eq!(c.message(a).unwrap().unwrap().parts[0].flow, Flow::Unknown);
        let (found, next) = c.unknown_flow("me@example.org", 0, 10).unwrap();
        assert_eq!(found.iter().map(|w| w.id).collect::<Vec<_>>(), vec![a]);
        assert_eq!(next, None);
        assert_eq!(c.unknown_flow("me@example.org", 0, 1).unwrap().1, Some(a), "scans go on from where they stopped");
        let mut parts = found[0].parts.clone();
        parts[0].flow = Flow::Fixed;
        c.set_parts(a, &parts).unwrap();
        assert!(c.unknown_flow("me@example.org", 0, 10).unwrap().0.is_empty());
        assert_eq!(c.message(a).unwrap().unwrap().parts[0].flow, Flow::Fixed);
    }
}
