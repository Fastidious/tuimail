//! Folders and labels: making, renaming and deleting them, and emptying
//! Trash and Spam. Each is done on the server first, and shows here once it
//! has happened there. What deletes asks first, with the server's own count
//! of the messages, and touches only the ones it counted.

use ratatui::crossterm::event::{KeyCode, KeyEvent};

use crate::app::{App, Overlay};
use crate::data::{Folder, Role};
use crate::editor::{LineInput, Outcome};
use crate::lists::{Confirm, Confirmed};
use crate::sync::{Op, State};

/// What to do to a folder. Paths are the server's, names are as people
/// write them: "Work/Clients" is a folder inside another.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Job {
    New {
        name: String,
    },
    Rename {
        path: String,
        name: String,
    },
    /// Say what's in it, before deleting or emptying it.
    Count {
        path: String,
    },
    /// Move its mail to the Trash, then delete it. A Gmail label only goes.
    Delete {
        path: String,
    },
    /// Delete these messages for good.
    Empty {
        path: String,
        counted: Counted,
    },
}

/// The messages in a folder, by the server's count.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Counted {
    pub uids: Vec<u32>,
    /// The numbers mean something only while this is the same.
    pub uidvalidity: u32,
}

/// The window that asks for a folder's name.
pub struct NameForm {
    pub title: String,
    pub hint: String,
    pub input: LineInput,
    pub error: Option<String>,
    account: usize,
    /// The folder to rename; None for a new one.
    renames: Option<(String, String)>,
}

fn messages(n: usize) -> String {
    if n == 1 { "1 message".into() } else { format!("{n} messages") }
}

impl App {
    /// The folder in view, if it's an account's: one that can be muted.
    fn folder_here(&self) -> Option<&Folder> {
        let f = self.store.folders.get(self.folder)?;
        (self.search.is_none() && f.account.is_some()).then_some(f)
    }

    /// The folder of yours in view: one that can be renamed or deleted.
    fn own_folder(&self) -> Option<&Folder> {
        self.folder_here().filter(|f| matches!(f.role, Role::Folder | Role::Label))
    }

    /// Whether the folder in view is muted; None if it can't be.
    pub fn muted_here(&self) -> Option<bool> {
        self.folder_here().map(|f| self.store.is_muted(f))
    }

    pub fn toggle_mute(&mut self) {
        let Some(f) = self.folder_here().cloned() else { return self.toast("Open the folder to mute first") };
        let account = f.account.unwrap_or(0);
        let mute = !self.store.is_muted(&f);
        let muted = &mut self.store.accounts[account].muted;
        muted.retain(|p| !f.is_at(p));
        if mute {
            muted.push(f.path);
        }
        self.mutes_changed(account);
        self.toast(format!("{} is {}", f.name, if mute { "muted" } else { "no longer muted" }));
    }

    fn mutes_changed(&mut self, account: usize) {
        if let Some(a) = self.live.as_mut().and_then(|l| l.accounts.get_mut(account)) {
            a.muted = self.store.accounts[account].muted.clone();
        }
        self.chose("muted");
    }

    pub fn can_change_folder(&self) -> bool {
        self.own_folder().is_some()
    }

    /// The Trash or Spam of the account in view.
    fn bin(&self, role: Role) -> Option<&Folder> {
        let account = self.current_account();
        self.store.folders.iter().find(|f| f.account == Some(account) && f.role == role)
    }

    pub fn can_empty(&self, role: Role) -> bool {
        self.bin(role).is_some()
    }

    fn kind(&self, account: usize) -> &'static str {
        let labels = |l: &crate::live::Live| l.accounts[account].provider == crate::account::Provider::Gmail;
        if self.live.as_ref().is_some_and(labels) { "label" } else { "folder" }
    }

    /// Whether the account's server can be asked now; if not, it's said.
    fn can_reach(&mut self, account: usize) -> bool {
        let Some(live) = self.live.as_ref().filter(|l| account < l.accounts.len()) else {
            self.toast("The demo mailbox's folders stay as they are");
            return false;
        };
        let name = &self.store.accounts[account].name;
        if matches!(live.states.get(account), None | Some(State::Offline(_) | State::Refused(_))) {
            let said = format!("{name} isn't connected · try again once it is");
            self.warn(said);
            return false;
        }
        if live.folder_jobs.contains(&account) {
            let said = format!("{name} is still busy with the last one");
            self.toast(said);
            return false;
        }
        true
    }

    fn start_job(&mut self, account: usize, job: Job) {
        let Some(live) = self.live.as_mut() else { return };
        live.folder_jobs.insert(account);
        live.send(account, Op::Folder(job));
    }

    pub fn ask_new_folder(&mut self) {
        let account = self.current_account();
        if !self.can_reach(account) {
            return;
        }
        let kind = self.kind(account);
        self.overlay = Some(Overlay::FolderName(Box::new(NameForm {
            title: format!("New {kind} · {}", self.store.accounts[account].name),
            hint: "Work/Clients makes Clients inside Work.".into(),
            input: LineInput::default(),
            error: None,
            account,
            renames: None,
        })));
    }

    pub fn ask_rename_folder(&mut self) {
        let Some(f) = self.own_folder() else { return self.toast("Open the folder to rename first") };
        let (account, path, name) = (f.account.unwrap_or(0), f.path.clone(), f.name.clone());
        if !self.can_reach(account) {
            return;
        }
        let mut input = LineInput::default();
        input.insert_str(&name);
        self.overlay = Some(Overlay::FolderName(Box::new(NameForm {
            title: format!("Rename {name} · {}", self.store.accounts[account].name),
            hint: "Its mail, and any folders inside it, come along.".into(),
            input,
            error: None,
            account,
            renames: Some((path, name)),
        })));
    }

    pub fn key_folder_name(&mut self, ev: &KeyEvent) {
        let Some(Overlay::FolderName(f)) = self.overlay.as_mut() else { return };
        match ev.code {
            KeyCode::Esc => self.overlay = None,
            KeyCode::Enter => {
                let name = f.input.text().trim().to_string();
                let account = f.account;
                let was = f.renames.clone();
                if was.as_ref().is_some_and(|(_, old)| *old == name) {
                    self.overlay = None;
                    return;
                }
                let taken = self.store.folders.iter().any(|o| o.account == Some(account) && o.name.to_lowercase() == name.to_lowercase())
                        // Its own name in other capitals is fine.
                        && was.as_ref().is_none_or(|(_, old)| old.to_lowercase() != name.to_lowercase());
                let problem = if taken { Some(format!("There's a {name} already")) } else { name_problem(&name) };
                if problem.is_some() {
                    f.error = problem;
                    return;
                }
                self.overlay = None;
                // It may have gone offline while the name was typed.
                if !self.can_reach(account) {
                    return;
                }
                let job = match was {
                    Some((path, _)) => Job::Rename { path, name },
                    None => Job::New { name },
                };
                self.start_job(account, job);
            }
            _ => {
                if f.input.handle(ev) == Outcome::Edited {
                    f.error = None;
                }
            }
        }
    }

    pub fn ask_delete_folder(&mut self) {
        let Some(f) = self.own_folder() else { return self.toast("Open the folder to delete first") };
        let (account, path, name) = (f.account.unwrap_or(0), f.path.clone(), f.name.clone());
        let title = format!("Delete {} · {}", self.kind(account), self.store.accounts[account].name);
        self.count_first(account, path, title, format!("Delete {name}?"), false);
    }

    pub fn ask_empty(&mut self, role: Role) {
        let Some(f) = self.bin(role) else { return self.toast("This account doesn't have one") };
        let (account, path, name) = (f.account.unwrap_or(0), f.path.clone(), f.name.clone());
        let title = format!("Empty {name} · {}", self.store.accounts[account].name);
        self.count_first(account, path, title, format!("Delete everything in {name} for good?"), true);
    }

    /// Open the window at once, with nothing to press until the server has
    /// counted: an Enter meant for something else does no harm.
    fn count_first(&mut self, account: usize, path: String, title: String, question: String, empty: bool) {
        if !self.can_reach(account) {
            return;
        }
        self.start_job(account, Job::Count { path: path.clone() });
        self.overlay = Some(Overlay::Confirm(Box::new(Confirm {
            title,
            lines: vec![question, "Asking the server how many messages are in it…".into()],
            yes: String::new(),
            then: Confirmed::Counting { account, path, empty },
        })));
    }

    /// The count came: the window can be answered now, if it's still open.
    pub fn on_counted(&mut self, account: usize, path: &str, result: Result<Counted, String>) {
        if let Some(live) = self.live.as_mut() {
            live.folder_jobs.remove(&account);
        }
        let label = self.kind(account) == "label";
        let Some(Overlay::Confirm(c)) = self.overlay.as_mut() else { return };
        let Confirmed::Counting { account: a, path: p, empty } = &c.then else { return };
        if *a != account || p != path {
            return;
        }
        let empty = *empty;
        let counted = match result {
            Ok(counted) => counted,
            Err(e) => {
                self.overlay = None;
                let name = self.store.accounts[account].name.clone();
                return self.warn(format!("{name}: {e}"));
            }
        };
        let n = counted.uids.len();
        if empty {
            if n == 0 {
                self.overlay = None;
                return self.toast("There's nothing in it");
            }
            c.lines[1] = format!("{}, by the server's count. There's no getting them back.", messages(n));
            c.yes = format!("Enter delete {}", messages(n));
            c.then = Confirmed::Empty { account, path: path.to_string(), counted };
        } else {
            let its = if n == 1 { "Its message" } else { "Its messages" };
            c.lines[1] = match n {
                0 => "There's no mail in it.".to_string(),
                _ if label => format!("{} stay in All Mail, without the label.", messages(n)),
                _ => format!("{its} ({n}, by the server's count) move to the Trash first."),
            };
            c.yes = "Enter delete".into();
            c.then = Confirmed::DeleteFolder { account, path: path.to_string() };
        }
    }

    pub fn delete_folder(&mut self, account: usize, path: String) {
        if self.can_reach(account) {
            self.start_job(account, Job::Delete { path });
        }
    }

    pub fn empty_folder(&mut self, account: usize, path: String, counted: Counted) {
        if self.can_reach(account) {
            self.start_job(account, Job::Empty { path, counted });
        }
    }

    /// A folder has another name on the server: stay in it.
    pub fn on_renamed(&mut self, account: usize, from: &str, to: &str) {
        let here = |f: &&mut Folder| f.account == Some(account) && f.path == from;
        if let Some(f) = self.store.folders.iter_mut().find(here) {
            f.path = to.to_string();
        }
        for m in self.store.messages.iter_mut().filter(|m| m.account == account && m.mailbox == from) {
            m.mailbox = to.to_string();
        }
        if let Some(p) = self.store.accounts[account].muted.iter_mut().find(|p| *p == from) {
            *p = to.to_string();
            self.mutes_changed(account);
        }
    }

    /// Another made later by the same name starts unmuted.
    pub fn on_deleted(&mut self, account: usize, path: &str) {
        let muted = &mut self.store.accounts[account].muted;
        if muted.iter().any(|p| p == path) {
            muted.retain(|p| p != path);
            self.mutes_changed(account);
        }
    }

    pub fn on_folder_done(&mut self, account: usize, result: Result<String, String>) {
        if let Some(live) = self.live.as_mut() {
            live.folder_jobs.remove(&account);
        }
        let name = self.store.accounts[account].name.clone();
        match result {
            Ok(said) => self.toast(format!("{name}: {said}")),
            Err(e) => self.warn(format!("{name}: {e}")),
        }
    }
}

/// What's wrong with a folder's name, if anything.
pub fn name_problem(name: &str) -> Option<String> {
    let parts = || name.split('/');
    let problem = if name.is_empty() {
        "Type a name"
    } else if name.chars().count() > 200 {
        "That's too long"
    } else if name.chars().any(|c| c.is_control() || matches!(c, '*' | '%' | '\\' | '"')) {
        "Names can't have * % \\ or \" in them"
    } else if parts().any(|p| p.trim().is_empty() || p.trim() != p) {
        "There has to be a name on each side of /"
    } else {
        return None;
    };
    Some(problem.into())
}

/// A name as the server's path: its own separator, and the prefix it keeps
/// everything under, if it has one ("INBOX.").
pub fn path_for(name: &str, separator: &str, prefix: &str) -> Result<String, String> {
    if let Some(problem) = name_problem(name) {
        return Err(problem);
    }
    if separator.is_empty() && name.contains('/') {
        return Err("this server has no folders inside others".into());
    }
    if separator != "/" && !separator.is_empty() && name.contains(separator) {
        return Err(format!("names on this server can't have a {separator} in them"));
    }
    let parts: Vec<String> = name.split('/').map(crate::mime::utf7_encode).collect();
    Ok(format!("{prefix}{}", parts.join(separator)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_become_paths() {
        assert_eq!(path_for("Work/Clients", "/", "").unwrap(), "Work/Clients");
        assert_eq!(path_for("Work/Entwürfe & co", ".", "INBOX.").unwrap(), "INBOX.Work.Entw&APw-rfe &- co");
        for bad in ["", "a//b", "/a", "a/", "a / b", "all*", "a\nb", "say \"hi\""] {
            assert!(path_for(bad, "/", "").is_err(), "{bad:?}");
        }
        assert!(path_for("v1.2", ".", "").is_err(), "it would be a folder inside v1");
        assert!(path_for("a/b", "", "").is_err());
    }
}
