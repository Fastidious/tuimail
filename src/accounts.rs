//! Changing and removing accounts after they're added.

use std::collections::HashMap;
use std::time::Duration;

use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

use crate::account::keychain;
use crate::app::{App, Overlay};
use crate::data::{Addr, Alias};
use crate::editor::{LineInput, TextArea};
use crate::lists::{Confirm, Confirmed};

/// One of an account's addresses in the settings window: how it appears in
/// From, and its signature.
pub struct Sender {
    pub address: String,
    pub from_name: LineInput,
    pub signature: TextArea,
    /// The config gives this alias no signature at all, rather than the
    /// account's.
    pub unsigned: bool,
}

impl Sender {
    fn new(address: &str, from_name: &str, signature: Option<&str>) -> Sender {
        Sender {
            address: address.into(),
            from_name: LineInput::new(from_name),
            signature: TextArea::new(signature.unwrap_or_default()),
            unsigned: signature == Some(""),
        }
    }

    /// As an alias is kept: None is the account's signature.
    fn own_signature(&self) -> Option<String> {
        let text = self.signature.text().trim_end().to_string();
        (!text.is_empty() || self.unsigned).then_some(text)
    }
}

/// The account settings window.
pub struct Settings {
    pub account: usize,
    pub name: LineInput,
    /// Your other addresses in this account, with commas between.
    pub aliases: LineInput,
    /// The account's own address, then its aliases.
    pub senders: Vec<Sender>,
    /// The one whose name and signature show.
    pub at: usize,
    /// Which row has the keys: NAME, ALIASES, ...
    pub field: usize,
    pub error: Option<String>,
}

pub const NAME: usize = 0;
pub const ALIASES: usize = 1;
pub const ADDRESS: usize = 2;
pub const FROM_NAME: usize = 3;
pub const SIGNATURE: usize = 4;

impl Settings {
    /// Make the addresses what the Aliases row says, keeping the names and
    /// signatures of those still there, and pick the first new one. False,
    /// and says why, if one isn't an address.
    fn take_aliases(&mut self, signatures: &HashMap<String, String>) -> bool {
        let list = match crate::account::parse_aliases(self.aliases.text().split(','), &self.senders[0].address) {
            Ok(l) => l,
            Err(e) => {
                self.field = ALIASES;
                self.error = Some(e);
                return false;
            }
        };
        let picked = self.senders[self.at].address.clone();
        let mut old = self.senders.split_off(1);
        let mut new = None;
        for a in crate::data::aliases(&list, signatures) {
            let mut s = match old.iter().position(|s| s.address.eq_ignore_ascii_case(&a.addr.addr)) {
                Some(i) => old.swap_remove(i),
                None => {
                    new.get_or_insert(self.senders.len());
                    Sender::new("", "", a.signature.as_deref())
                }
            };
            s.address = a.addr.addr;
            if !a.addr.name.is_empty() {
                s.from_name = LineInput::new(&a.addr.name);
            }
            self.senders.push(s);
        }
        self.at = new.or_else(|| self.senders.iter().position(|s| s.address == picked)).unwrap_or(0);
        self.aliases = LineInput::new(&addresses(&self.senders));
        true
    }

    /// To the next row, or the one before. There's nothing to pick on
    /// Address when there's only one.
    fn go(&mut self, by: isize, signatures: &HashMap<String, String>) {
        if self.field == ALIASES && !self.take_aliases(signatures) {
            return;
        }
        loop {
            self.field = (self.field as isize + by).rem_euclid(SIGNATURE as isize + 1) as usize;
            if self.field != ADDRESS || self.senders.len() > 1 {
                return;
            }
        }
    }

    pub fn paste(&mut self, text: &str) {
        let line = text.lines().next().unwrap_or_default();
        let s = &mut self.senders[self.at];
        match self.field {
            NAME => self.name.insert_str(line),
            ALIASES => self.aliases.insert_str(line),
            ADDRESS => {}
            FROM_NAME => s.from_name.insert_str(line),
            _ => s.signature.insert_str(text),
        }
    }
}

/// The aliases, as the Aliases row shows them.
fn addresses(senders: &[Sender]) -> String {
    senders.iter().skip(1).map(|s| s.address.as_str()).collect::<Vec<_>>().join(", ")
}

impl App {
    /// The account to change: the one you're reading in, or the only one.
    fn account_here(&self) -> usize {
        self.sel.map(|id| self.store.messages[id].account).unwrap_or_else(|| self.current_account())
    }

    pub fn open_account_settings(&mut self) {
        let i = self.account_here();
        let a = &self.store.accounts[i];
        let mut senders = vec![Sender::new(&a.address, &a.from_name, Some(&a.signature))];
        senders.extend(a.aliases.iter().map(|x| Sender::new(&x.addr.addr, &x.addr.name, x.signature.as_deref())));
        self.overlay = Some(Overlay::AccountSettings(Box::new(Settings {
            account: i,
            name: LineInput::new(&a.name),
            aliases: LineInput::new(&addresses(&senders)),
            senders,
            at: 0,
            field: NAME,
            error: None,
        })));
    }

    pub fn key_account_settings(&mut self, ev: &KeyEvent) {
        let Some(Overlay::AccountSettings(f)) = self.overlay.as_mut() else { return };
        let signatures = &self.settings.signatures;
        let ctrl = ev.modifiers.contains(KeyModifiers::CONTROL);
        let top = f.field < SIGNATURE || f.senders[f.at].signature.cursor_vrow() == 0;
        match ev.code {
            KeyCode::Esc => self.overlay = None,
            KeyCode::Char('s') if ctrl => self.save_account_settings(),
            KeyCode::Tab => f.go(1, signatures),
            KeyCode::BackTab => f.go(-1, signatures),
            KeyCode::Enter if f.field < SIGNATURE => self.save_account_settings(),
            KeyCode::Up if f.field > NAME && top => f.go(-1, signatures),
            KeyCode::Down if f.field < SIGNATURE => f.go(1, signatures),
            KeyCode::Left | KeyCode::Right if f.field == ADDRESS => {
                let n = f.senders.len();
                f.at = (f.at + if ev.code == KeyCode::Right { 1 } else { n - 1 }) % n;
            }
            _ => {
                f.error = None;
                let s = &mut f.senders[f.at];
                match f.field {
                    NAME => f.name.handle(ev),
                    ALIASES => f.aliases.handle(ev),
                    ADDRESS => return,
                    FROM_NAME => s.from_name.handle(ev),
                    _ => s.signature.handle(ev),
                };
            }
        }
    }

    fn save_account_settings(&mut self) {
        let Some(Overlay::AccountSettings(f)) = self.overlay.as_mut() else { return };
        if !f.take_aliases(&self.settings.signatures) {
            return;
        }
        let own = &f.senders[0];
        let (i, name) = (f.account, f.name.text());
        let (from_name, signature) = (own.from_name.text(), own.signature.text());
        let alias =
            |s: &Sender| Alias { addr: Addr::new(s.from_name.text().trim(), &s.address), signature: s.own_signature() };
        let aliases: Vec<Alias> = f.senders[1..].iter().map(alias).collect();
        let remote = self.is_remote(i);
        let address = self.store.accounts[i].address.clone();
        if remote && let Err(e) = crate::config::set_account_details(&address, &name, &from_name, &aliases, &signature)
        {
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
            l.aliases = aliases.iter().map(|x| x.addr.clone()).collect();
        }
        let known = &mut self.settings.signatures;
        for x in &aliases {
            known.retain(|k, _| !k.eq_ignore_ascii_case(&x.addr.addr));
            if let Some(s) = &x.signature {
                known.insert(x.addr.addr.clone(), s.clone());
            }
        }
        if signature.trim().is_empty() {
            known.remove(&address);
        } else {
            known.insert(address, signature.trim_end().to_string());
        }
        a.aliases = aliases;
        // What you sent from an alias is yours, and isn't once it's gone.
        let a = &self.store.accounts[i];
        for m in self.store.messages.iter_mut().filter(|m| m.account == i && m.folder != crate::data::Role::Outbox) {
            m.mine = a.is_me(&m.from.addr);
        }
        self.contacts = self.store.contacts();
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
        // An alias that isn't an address says so, and nothing is saved.
        app.on_paste("sam@studio");
        key(&mut app, KeyCode::Enter, none);
        assert!(matches!(&app.overlay, Some(Overlay::AccountSettings(f)) if f.error.is_some() && f.field == ALIASES));
        app.on_paste(".example, Sam R <sr@studio.example>,");
        // On to the first new one's name and signature.
        key(&mut app, KeyCode::Tab, none);
        let at = |app: &App| match &app.overlay {
            Some(Overlay::AccountSettings(f)) => (f.field, f.at, f.aliases.text()),
            _ => panic!("still open"),
        };
        assert_eq!(at(&app), (ADDRESS, 1, "sam@studio.example, sr@studio.example".into()));
        key(&mut app, KeyCode::Tab, none);
        app.on_paste("Sammy");
        key(&mut app, KeyCode::Tab, none);
        app.on_paste("The desk\nUpstairs");
        // Back up to pick the account's own address.
        for _ in 0..2 {
            key(&mut app, KeyCode::BackTab, none);
        }
        key(&mut app, KeyCode::Left, none);
        assert_eq!((at(&app).0, at(&app).1), (ADDRESS, 0));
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
        let a = &app.store.accounts[i];
        assert!(a.is_me("Sam@studio.example") && a.is_me("sr@studio.example") && !a.is_me("x@studio.example"));
        assert_eq!(a.from("sr@studio.example").full(), "Sam R <sr@studio.example>");
        assert_eq!(a.from("sam@studio.example").full(), "Sammy <sam@studio.example>");
        assert_eq!(a.signature_of("sam@studio.example"), "The desk\nUpstairs");
        assert_eq!(a.signature_of("sr@studio.example"), a.signature, "the account's, without one");
        assert!(app.store.accounts[i].signature.ends_with("Sam\nStudio"), "{:?}", app.store.accounts[i].signature);
        // It opens with them again; emptied, an alias goes back to the
        // account's, and one taken off the list is gone.
        app.run(Action::AccountSettings);
        let Some(Overlay::AccountSettings(f)) = app.overlay.as_mut() else { panic!("the window opens") };
        assert_eq!((f.senders[1].from_name.text(), f.senders[2].from_name.text()), ("Sammy".into(), "Sam R".into()));
        f.senders[1].signature = TextArea::new("");
        f.aliases = LineInput::new("SAM@studio.example");
        key(&mut app, KeyCode::Enter, none);
        let a = &app.store.accounts[i];
        assert_eq!(a.aliases.len(), 1);
        assert_eq!(
            (a.from("sam@studio.example").name, a.signature_of("sam@studio.example")),
            ("Sammy".into(), &*a.signature)
        );
        assert!(!app.settings.signatures.keys().any(|k| k.eq_ignore_ascii_case("sam@studio.example")));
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
