//! Changing and removing accounts after they're added.

use std::time::Duration;

use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

use crate::account::keychain;
use crate::app::{App, Overlay};
use crate::editor::{LineInput, TextArea};
use crate::lists::{Confirm, Confirmed};

/// The account settings window.
pub struct Settings {
    pub account: usize,
    pub name: LineInput,
    pub from_name: LineInput,
    pub signature: TextArea,
    /// 0 name, 1 your name, 2 signature.
    pub field: usize,
    pub error: Option<String>,
}

impl App {
    /// The account to change: the one you're reading in, or the only one.
    fn account_here(&self) -> usize {
        self.sel.map(|id| self.store.messages[id].account).unwrap_or_else(|| self.current_account())
    }

    pub fn open_account_settings(&mut self) {
        let i = self.account_here();
        let a = &self.store.accounts[i];
        self.overlay = Some(Overlay::AccountSettings(Box::new(Settings {
            account: i,
            name: LineInput::new(&a.name),
            from_name: LineInput::new(&a.from_name),
            signature: TextArea::new(&a.signature),
            field: 0,
            error: None,
        })));
    }

    pub fn key_account_settings(&mut self, ev: &KeyEvent) {
        let Some(Overlay::AccountSettings(f)) = self.overlay.as_mut() else { return };
        let ctrl = ev.modifiers.contains(KeyModifiers::CONTROL);
        match ev.code {
            KeyCode::Esc => self.overlay = None,
            KeyCode::Char('s') if ctrl => self.save_account_settings(),
            KeyCode::Tab => f.field = (f.field + 1) % 3,
            KeyCode::BackTab => f.field = (f.field + 2) % 3,
            KeyCode::Enter if f.field < 2 => self.save_account_settings(),
            KeyCode::Up if f.field > 0 && (f.field < 2 || f.signature.cursor_vrow() == 0) => f.field -= 1,
            KeyCode::Down if f.field < 2 => f.field += 1,
            _ => {
                f.error = None;
                match f.field {
                    0 => {
                        f.name.handle(ev);
                    }
                    1 => {
                        f.from_name.handle(ev);
                    }
                    _ => {
                        f.signature.handle(ev);
                    }
                }
            }
        }
    }

    fn save_account_settings(&mut self) {
        let Some(Overlay::AccountSettings(f)) = self.overlay.as_ref() else { return };
        let (i, name, from_name, signature) = (f.account, f.name.text(), f.from_name.text(), f.signature.text());
        let remote = self.is_remote(i);
        let address = self.store.accounts[i].address.clone();
        if remote && let Err(e) = crate::config::set_account_details(&address, &name, &from_name, &signature) {
            if let Some(Overlay::AccountSettings(f)) = self.overlay.as_mut() {
                f.error = Some(format!("Couldn't save: {e}"));
            }
            return;
        }
        self.overlay = None;
        let a = &mut self.store.accounts[i];
        if !name.trim().is_empty() {
            a.name = name.trim().to_string();
        }
        a.from_name = from_name.trim().to_string();
        a.signature = signature.trim_end().to_string();
        if let Some(live) = self.live.as_mut().filter(|_| remote) {
            let l = &mut live.accounts[i];
            if !name.trim().is_empty() {
                l.name = name.trim().to_string();
            }
            l.from_name = from_name.trim().to_string();
        }
        if signature.trim().is_empty() {
            self.settings.signatures.remove(&address);
        } else {
            self.settings.signatures.insert(address, signature.trim_end().to_string());
        }
        let name = self.store.accounts[i].name.clone();
        self.toast(if remote { format!("Saved {name}") } else { format!("Saved {name} · in the demo mailbox only") });
    }

    pub fn ask_remove_account(&mut self) {
        let i = self.account_here();
        if !self.is_remote(i) {
            return self.toast("The demo mailbox's accounts can't be removed · Ctrl+K › Add account… adds yours");
        }
        if self.compose.is_some() {
            return self.toast("Close the message you're writing first");
        }
        let a = &self.store.accounts[i];
        let (name, address) = (a.name.clone(), a.address.clone());
        if let Some(live) = self.live.as_ref() {
            let waiting = live.queue.iter().filter(|q| q.item.account.eq_ignore_ascii_case(&address)).count();
            if waiting > 0 {
                let what = if waiting == 1 { "A message".to_string() } else { format!("{waiting} messages") };
                return self.warn(format!("{what} from {name} still wait in the Outbox · send or delete them first"));
            }
            if live.queue.iter().any(|q| q.flight) {
                return self.toast("A message is being sent · try again in a moment");
            }
        }
        self.overlay = Some(Overlay::Confirm(Box::new(Confirm {
            title: "Remove account".into(),
            lines: vec![
                format!("Remove {name} ({address}) from tuimail?"),
                "Its settings, saved password and the mail cached here are deleted. Your mail stays on the \
                 server, for your other apps and for adding it again; a PGP key of yours stays too."
                    .into(),
            ],
            yes: "Enter remove".into(),
            then: Confirmed::RemoveAccount(i),
        })));
    }

    /// Take an account out: from the config, the keychain and the cache.
    /// Everything else starts again from the accounts that are left, as it
    /// would on opening tuimail.
    pub fn remove_account(&mut self, i: usize) {
        let Some(mut live) = self.live.take() else { return };
        let gone = live.accounts[i].clone();
        // Tests and screenshots leave the real config and keychain alone.
        let real = !crate::app::STAY_INSIDE.load(std::sync::atomic::Ordering::Relaxed);
        if real && let Err(e) = crate::config::remove_account(&gone.address) {
            self.live = Some(live);
            return self.warn(format!("Couldn't remove it from the config: {e}"));
        }
        // Changes still in their undo window go now, then everyone stops.
        for (_, account, c) in std::mem::take(&mut live.delayed) {
            live.send(account, crate::sync::Op::Change(c));
        }
        live.shutdown(Duration::from_secs(3));
        let keys = live.cache.forget_account(&gone.address).unwrap_or_default();
        if let Some(dir) = crate::cache::dir().filter(|_| real) {
            for k in keys {
                let _ = std::fs::remove_dir_all(dir.join("attachments").join(k.to_string()));
            }
        }
        // Only what tuimail itself put there: a password it was given, or
        // a Microsoft sign-in.
        let mut names = Vec::new();
        if gone.provider == crate::account::Provider::Outlook {
            names.push(crate::oauth::keychain_name(&gone.address));
        } else if gone.password_command.is_none() {
            names.push(gone.address.clone());
        }
        let forgot = if real && !names.is_empty() {
            std::thread::spawn(move || names.iter().try_for_each(|n| keychain::delete(n)))
                .join()
                .unwrap_or_else(|_| Err("the keychain stopped".into()))
        } else {
            Ok(())
        };
        let rest: Vec<crate::account::Account> =
            live.accounts.iter().enumerate().filter(|(j, _)| *j != i).map(|(_, a)| a.clone()).collect();
        drop(live);

        self.reset_views();
        if rest.is_empty() {
            self.store = crate::data::Store::demo();
            self.live = None;
            crate::crypt::demo(self);
        } else {
            match crate::live::Live::open(rest, &self.settings.signatures) {
                Ok((store, mut live)) => {
                    let trouble = live.start();
                    self.store = store;
                    self.live = Some(live);
                    if !trouble.is_empty() {
                        self.warn(trouble.join("; "));
                    }
                }
                Err(e) => {
                    self.store = crate::data::Store::demo();
                    self.warn(format!("Removed {}, but couldn't open the others: {e}", gone.name));
                    return;
                }
            }
        }
        self.rebuild();
        match forgot {
            Ok(()) => self.toast(format!("Removed {} · its mail is still on the server", gone.name)),
            Err(e) => self.warn(format!("Removed {}, but its password stays in the keychain ({e})", gone.name)),
        }
    }

    /// Forget everything that points at messages or accounts by number.
    fn reset_views(&mut self) {
        self.undo.clear();
        self.folder = 0;
        self.sel = None;
        self.search = None;
        self.filter.clear();
        self.clear_marks();
        self.unfolded.clear();
        self.invites.clear();
        self.web_ok.clear();
        self.html_docs.borrow_mut().clear();
        self.crypt.opened.clear();
        self.crypt.private.clear();
        self.crypt.demo_raw.clear();
        self.overlay = None;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::keys::Action;
    use ratatui::crossterm::event::KeyEvent;

    fn key(app: &mut App, code: KeyCode, mods: KeyModifiers) {
        app.on_key(KeyEvent::new(code, mods));
    }

    #[test]
    fn settings_change_what_you_see() {
        let mut app = crate::app::tests::app();
        app.run(Action::AccountSettings);
        let i = match &app.overlay {
            Some(Overlay::AccountSettings(f)) => f.account,
            _ => panic!("the window opens"),
        };
        let none = KeyModifiers::empty();
        // Name: replace it.
        for _ in 0..30 {
            key(&mut app, KeyCode::Backspace, none);
        }
        for c in "Home".chars() {
            key(&mut app, KeyCode::Char(c), none);
        }
        key(&mut app, KeyCode::Tab, none);
        key(&mut app, KeyCode::Tab, none);
        // The signature takes more than one line.
        for c in "Sam".chars() {
            key(&mut app, KeyCode::Char(c), none);
        }
        key(&mut app, KeyCode::Enter, none);
        for c in "Studio".chars() {
            key(&mut app, KeyCode::Char(c), none);
        }
        assert!(app.overlay.is_some(), "Enter in the signature is a new line");
        key(&mut app, KeyCode::Char('s'), KeyModifiers::CONTROL);
        assert!(app.overlay.is_none());
        assert_eq!(app.store.accounts[i].name, "Home");
        assert!(app.store.accounts[i].signature.ends_with("Sam\nStudio"), "{:?}", app.store.accounts[i].signature);
    }

    #[test]
    fn the_demo_keeps_its_accounts() {
        let mut app = crate::app::tests::app();
        let n = app.store.accounts.len();
        app.run(Action::RemoveAccount);
        assert!(app.overlay.is_none());
        assert_eq!(app.store.accounts.len(), n);
    }

    #[test]
    fn removing_the_last_account_goes_back_to_the_demo() {
        let (mut app, _tx) = crate::live::tests::live_app();
        assert_eq!(app.store.accounts.len(), 1);
        app.run(Action::RemoveAccount);
        let Some(Overlay::Confirm(c)) = &app.overlay else { panic!("it asks first") };
        assert!(c.lines[0].contains("me@example.org"));
        assert!(c.lines[1].contains("stays on the server"));
        key(&mut app, KeyCode::Esc, KeyModifiers::empty());
        assert!(app.overlay.is_none() && app.live.is_some(), "Esc keeps it");
        app.run(Action::RemoveAccount);
        key(&mut app, KeyCode::Enter, KeyModifiers::empty());
        assert!(app.live.is_none());
        assert!(app.store.accounts.iter().all(|a| a.address != "me@example.org"));
        assert!(app.toast.as_ref().unwrap().0.contains("still on the server"));
    }
}
