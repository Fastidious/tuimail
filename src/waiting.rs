//! Waiting: conversations where you wrote last and nobody has answered.
//! Worked out from the mail that's here; what you stop waiting for is kept
//! with your data.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

use chrono::Duration;

use crate::app::{App, Undo};
use crate::data::{Addr, Message, Role, Store};

/// How far back a wait can have begun.
const DAYS: i64 = 30;

/// An address's name with the punctuation out: "no-reply" is "noreply".
fn local_part(address: &str) -> String {
    let local = address.split('@').next().unwrap_or_default();
    local.chars().filter(|c| c.is_alphanumeric()).flat_map(char::to_lowercase).collect()
}

/// A server saying a message couldn't be delivered: not an answer.
fn bounce(from: &Addr) -> bool {
    matches!(local_part(&from.addr).as_str(), "mailerdaemon" | "postmaster")
}

/// An address nobody reads, so nobody will answer from it.
fn robot(a: &Addr) -> bool {
    let name = local_part(&a.addr);
    name.contains("noreply")
        || name.contains("donotreply")
        || bounce(a)
        || matches!(
            name.as_str(),
            "bounce" | "bounces" | "notification" | "notifications" | "unsubscribe" | "listserv" | "majordomo"
        )
}

/// The messages of yours that wait for an answer: the newest of their
/// conversations, to someone who could give one.
pub fn find(st: &Store, stopped: &Stopped) -> HashSet<usize> {
    let since = st.now - Duration::days(DAYS);
    let counts =
        |m: &Message| !m.deleted && !matches!(m.folder, Role::Trash | Role::Spam | Role::Drafts | Role::Outbox);
    let mut newest: HashMap<usize, &Message> = HashMap::new();
    for m in st.messages.iter().filter(|m| m.date >= since && counts(m) && !bounce(&m.from)) {
        let at = newest.entry(m.thread).or_insert(m);
        if (m.date, m.id) > (at.date, at.id) {
            *at = m;
        }
    }
    newest.retain(|_, m| {
        st.is_me(&m.from.addr)
            && m.to.iter().chain(&m.cc).chain(&m.bcc).any(|a| !st.is_me(&a.addr) && !robot(a))
            && !m.subject.trim().eq_ignore_ascii_case("unsubscribe")
            && !stopped.has(m)
    });
    if newest.is_empty() {
        return HashSet::new();
    }
    // Nobody owes a mailing list an answer. And a reply from a computer
    // whose clock is slow is still a reply.
    for m in &st.messages {
        let Some(mine) = newest.get(&m.thread) else { continue };
        let answers = m.parent == Some(mine.id) && counts(m) && !bounce(&m.from) && !st.is_me(&m.from.addr);
        if !m.list.is_empty() || answers {
            newest.remove(&m.thread);
        }
    }
    newest.into_values().map(|m| m.id).collect()
}

/// What you've stopped waiting for: the message that began the wait, so
/// writing again begins another.
#[derive(Default)]
pub struct Stopped {
    /// Message-ID, and when you stopped (Unix seconds).
    ids: HashMap<String, i64>,
    file: Option<PathBuf>,
}

impl Stopped {
    /// Read them from a file, and keep them there.
    pub fn open(file: PathBuf) -> Stopped {
        // A wait that old is over anyway.
        let since = chrono::Utc::now().timestamp() - 2 * DAYS * 86_400;
        let text = std::fs::read_to_string(&file).unwrap_or_default();
        let line = |l: &str| l.split_once(' ').and_then(|(at, id)| Some((id.to_string(), at.parse::<i64>().ok()?)));
        let ids = text.lines().filter_map(line).filter(|(_, at)| *at >= since).collect();
        Stopped { ids, file: Some(file) }
    }

    /// Demo mail has no Message-IDs, and isn't kept.
    fn key(m: &Message) -> String {
        if m.message_id.is_empty() { format!("#{}", m.id) } else { m.message_id.clone() }
    }

    fn has(&self, m: &Message) -> bool {
        !self.ids.is_empty() && self.ids.contains_key(&Stopped::key(m))
    }

    fn save(&self) -> Result<(), String> {
        let Some(file) = self.file.as_deref() else { return Ok(()) };
        let mut lines: Vec<String> = self.ids.iter().map(|(id, at)| format!("{at} {id}\n")).collect();
        lines.sort();
        std::fs::create_dir_all(file.parent().unwrap_or(Path::new("."))).map_err(|e| e.to_string())?;
        crate::openpgp::write_private(file, lines.concat().as_bytes())
    }
}

impl App {
    /// The waits in the conversations picked.
    fn waits_here(&self) -> Vec<usize> {
        let threads: HashSet<usize> = self.targets().into_iter().map(|id| self.store.messages[id].thread).collect();
        let mut ids: Vec<usize> = self
            .store
            .waiting
            .iter()
            .copied()
            .filter(|&id| threads.contains(&self.store.messages[id].thread))
            .collect();
        ids.sort_unstable();
        ids
    }

    pub fn can_stop_waiting(&self) -> bool {
        !self.waits_here().is_empty()
    }

    pub fn stop_waiting(&mut self) {
        let ids = self.waits_here();
        let label = match ids[..] {
            [] => return self.toast("Nobody here owes you an answer"),
            [id] => {
                let m = &self.store.messages[id];
                format!("Stopped waiting for {}", self.store.people(m.account, &m.to))
            }
            _ => format!("Stopped waiting for {} answers", ids.len()),
        };
        let keys: Vec<String> = ids.iter().map(|&id| Stopped::key(&self.store.messages[id])).collect();
        let now = chrono::Utc::now().timestamp();
        self.stopped.ids.extend(keys.iter().map(|k| (k.clone(), now)));
        self.marked.clear();
        self.keep_place();
        self.undo.push(Undo::Waiting { label: label.clone(), keys });
        let hint = self.undo_hint();
        self.waits_changed(format!("{label} · {hint}"));
    }

    pub fn wait_again(&mut self, label: &str, keys: &[String]) {
        for k in keys {
            self.stopped.ids.remove(k);
        }
        self.waits_changed(format!("Undone: {label}"));
    }

    fn waits_changed(&mut self, said: String) {
        let saved = self.stopped.save();
        self.rebuild();
        match saved {
            Ok(()) => self.toast(said),
            Err(e) => self.warn(format!("Couldn't remember that for next time: {e}")),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::keys::Action;

    /// A message in conversation `thread`, `hours` ago.
    fn add(st: &mut Store, thread: usize, from: &str, to: &str, hours: i64) -> usize {
        let id = st.messages.len();
        let mut m = Message::blank(id, 0, Role::Archive, st.now - Duration::hours(hours));
        (m.from, m.to) = (Addr::new("", from), vec![Addr::new("", to)]);
        (m.thread, m.message_id) = (thread, format!("<{id}@x.example>"));
        st.messages.push(m);
        id
    }

    #[test]
    fn you_wait_until_somebody_answers() {
        let mut st = Store::demo();
        st.messages.clear();
        let me = st.accounts[0].address.clone();
        let other = st.accounts[1].address.clone();
        let none = Stopped::default();
        let waits = |st: &Store| {
            let mut v: Vec<usize> = find(st, &none).into_iter().collect();
            v.sort_unstable();
            v
        };
        let ada = "ada@x.example";
        add(&mut st, 1, ada, &me, 50);
        let mine = add(&mut st, 1, &me, ada, 40);
        assert_eq!(waits(&st), [mine]);
        // A bounce isn't an answer, nor is one thrown away.
        add(&mut st, 1, "MAILER-DAEMON@x.example", &me, 39);
        let reply = add(&mut st, 1, ada, &me, 30);
        st.messages[reply].folder = Role::Trash;
        assert_eq!(waits(&st), [mine]);
        st.messages[reply].folder = Role::Inbox;
        assert!(waits(&st).is_empty());
        // Writing again waits again, from another of your accounts too.
        let again = add(&mut st, 1, &other, ada, 20);
        assert_eq!(waits(&st), [again]);
        // Answered by a computer that thinks it's yesterday.
        let slow = add(&mut st, 1, ada, &me, 28);
        st.messages[slow].parent = Some(again);
        assert!(waits(&st).is_empty());
        // Nobody to answer, or nobody who would.
        for (thread, to) in
            [(2, me.as_str()), (3, &other), (4, "No-Reply@shop.example"), (5, "notifications@x.example")]
        {
            add(&mut st, thread, &me, to, 5);
        }
        let list = add(&mut st, 6, "bo@x.example", "list@x.example", 24 * 90);
        st.messages[list].list = "x".into();
        add(&mut st, 6, &me, "list@x.example", 5);
        let leave = add(&mut st, 7, &me, "leave@x.example", 5);
        st.messages[leave].subject = "unsubscribe".into();
        add(&mut st, 8, &me, ada, 24 * 31);
        assert!(waits(&st).is_empty());
        // One person among them is enough.
        let both = add(&mut st, 9, &me, "noreply@x.example", 24 * 29);
        st.messages[both].cc = vec![Addr::new("", ada)];
        assert_eq!(waits(&st), [both]);
    }

    #[test]
    fn stopping_is_undone_and_remembered() {
        let dir = std::env::temp_dir().join(format!("tuimail-waiting-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let file = dir.join("waiting.txt");
        let mut app = crate::app::tests::app();
        let me = app.store.accounts[0].address.clone();
        let id = add(&mut app.store, 900_001, &me, "ada@x.example", 3);
        app.stopped = Stopped::open(file.clone());
        app.rebuild();
        let waiting = app.store.folders.iter().position(|f| f.role == Role::Waiting).unwrap();
        app.select_folder(waiting);
        app.select_id(id);
        let before = app.msg_ids().len();
        assert!(app.offered(Action::StopWaiting));
        app.run(Action::StopWaiting);
        assert!(app.msg_ids().len() == before - 1 && !app.msg_ids().contains(&id));
        assert!(Stopped::open(file.clone()).has(&app.store.messages[id]), "kept for next time");
        app.run(Action::Undo);
        assert!(app.msg_ids().contains(&id));
        assert!(!Stopped::open(file).has(&app.store.messages[id]));
        let _ = std::fs::remove_dir_all(dir);
    }
}
