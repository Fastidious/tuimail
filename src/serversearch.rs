//! Searching on the server too. The text of older mail isn't kept here, so
//! a search can't find words in it; the server can. Only when you ask: it
//! says which messages have the words, and nothing is fetched until you
//! open one.

use std::collections::HashSet;

use crate::app::App;
use crate::search::{self, Query};
use crate::sync::{Op, State};

/// The words asked about last, and what came back.
pub struct Asked {
    id: u64,
    pub words: Vec<String>,
    /// Cache keys of the messages with all of the words.
    pub hits: HashSet<i64>,
    /// Accounts that haven't finished looking.
    looking: HashSet<usize>,
    /// How many messages the search had before.
    before: usize,
    /// One of them couldn't; it's said once.
    failed: bool,
}

impl Asked {
    /// An account that won't answer any more; it can be asked again.
    pub fn give_up_on(&mut self, account: usize) {
        self.failed |= self.looking.remove(&account);
    }
}

impl crate::live::Live {
    /// Another search: what the last one's words found isn't for it. What
    /// still comes for that one is told apart by its number.
    pub fn forget_asked(&mut self) {
        if let Some(a) = self.asked.as_mut() {
            (a.words, a.hits, a.looking) = Default::default();
            self.fts = None;
        }
    }
}

impl App {
    fn query(&self) -> Option<Query> {
        self.search.as_deref().map(search::parse)
    }

    /// What was asked about the search on the screen.
    fn asked(&self) -> Option<&Asked> {
        let words = self.query()?.words();
        self.live.as_ref()?.asked.as_ref().filter(|a| a.words == words)
    }

    pub fn asking_server(&self) -> bool {
        self.asked().is_some_and(|a| !a.looking.is_empty())
    }

    /// There are words to look for, and they haven't been looked for yet.
    /// Everything else in a search is known here.
    pub fn can_ask_server(&self) -> bool {
        self.live.as_ref().is_some_and(|l| !l.accounts.is_empty())
            && self.query().is_some_and(|q| !q.words().is_empty())
            && self.asked().is_none_or(|a| a.failed && a.looking.is_empty())
    }

    /// How many messages the search on the screen has.
    fn found(&mut self) -> usize {
        let Some(q) = self.query() else { return 0 };
        let words = q.words();
        let hits = self.live.as_mut().filter(|_| !words.is_empty()).map(|l| l.search(&words));
        self.store.messages.iter().filter(|m| q.matches_with(&self.store, m, hits)).count()
    }

    pub fn ask_server(&mut self) {
        if !self.can_ask_server() {
            let why = if self.asking_server() {
                "Still looking on the server"
            } else if self.asked().is_some() {
                "The server has been asked already"
            } else {
                "Search for a word first; then the server can look too"
            };
            return self.toast(why);
        }
        let before = self.found();
        let (Some(q), Some(live)) = (self.query(), self.live.as_mut()) else { return };
        let words = q.words();
        let (mut looking, mut away) = (HashSet::new(), Vec::new());
        for (i, account) in self.store.accounts.iter().enumerate().take(live.accounts.len()) {
            if !q.in_account(&account.name) {
                continue;
            }
            match live.states.get(i) {
                Some(State::Offline(_) | State::Refused(_)) | None => away.push(account.name.clone()),
                _ => {
                    looking.insert(i);
                }
            }
        }
        let id = live.asked.as_ref().map_or(1, |a| a.id + 1);
        for &i in &looking {
            live.send(i, Op::Search { id, words: words.clone(), bins: q.says_where(), left: None });
        }
        let nobody = looking.is_empty();
        if !nobody {
            live.asked = Some(Asked { id, words, hits: HashSet::new(), looking, before, failed: !away.is_empty() });
        }
        if !away.is_empty() {
            self.warn(format!("Not connected, so not searched: {}", away.join(", ")));
        } else if nobody {
            self.toast("No account here goes by that name");
        }
    }

    /// One folder's answer, or an account's last.
    pub fn on_found(&mut self, account: usize, id: u64, keys: Vec<i64>, done: bool, error: Option<String>) {
        let Some(live) = self.live.as_mut() else { return };
        let Some(a) = live.asked.as_mut().filter(|a| a.id == id) else { return };
        a.hits.extend(keys);
        if done {
            a.looking.remove(&account);
        }
        let first_trouble = error.is_some() && !a.failed;
        a.failed |= error.is_some();
        let (finished, failed, before) = (a.looking.is_empty(), a.failed, a.before);
        live.fts = None;
        // They've gone on to something else.
        if self.asked().is_none() {
            return;
        }
        self.rebuild();
        if let Some(e) = error.filter(|_| first_trouble) {
            let name = self.store.accounts[account].name.clone();
            self.warn(format!("{name} couldn't search all its mail: {e}"));
        } else if finished && !failed {
            let more = self.found().saturating_sub(before);
            self.toast(match more {
                0 => "The server found nothing more".to_string(),
                1 => "The server found 1 more message".to_string(),
                n => format!("The server found {n} more messages"),
            });
        }
    }
}
