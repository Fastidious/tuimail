//! The Add account window: your name, an address and an app password,
//! checked against the servers (reading and sending) before anything is
//! saved. Outlook.com signs in with a Microsoft account in the browser
//! instead.

use std::sync::mpsc::{Receiver, channel};
use std::time::Instant;

use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

use crate::account::{Account, AccountConfig, Login, Provider, keychain};
use crate::app::{App, Overlay};
use crate::editor::{LineInput, Outcome};
use crate::oauth;
use crate::sync::Secret;

pub const NAME: usize = 0;
pub const ADDRESS: usize = 1;
pub const SERVER: usize = 2;
pub const SMTP: usize = 3;
pub const USERNAME: usize = 4;
pub const PASSWORD: usize = 5;
/// The address the browser ended on, after signing in with Microsoft.
pub const CODE: usize = 6;

/// What a check found: for a Microsoft sign-in, its tokens.
type Checked = Result<Option<oauth::Tokens>, String>;

pub struct AccountForm {
    pub inputs: [LineInput; 7],
    pub field: usize,
    pub error: Option<String>,
    pub checking: Option<(Receiver<Checked>, Instant)>,
    /// Outlook.com: the sign-in under way in the browser, and since when.
    pub signin: Option<(oauth::Pending, Instant)>,
    /// The browser didn't open: the page has to be opened by hand.
    pub no_browser: bool,
}

impl AccountForm {
    pub fn new() -> Self {
        AccountForm {
            inputs: Default::default(),
            field: NAME,
            error: None,
            checking: None,
            signin: None,
            no_browser: false,
        }
    }

    /// For an account that's already here: its name and address filled in.
    pub fn for_account(a: &Account) -> Self {
        let mut f = AccountForm::new();
        f.inputs[NAME].insert_str(&a.from_name);
        f.inputs[ADDRESS].insert_str(&a.address);
        if a.username != a.address {
            f.inputs[USERNAME].insert_str(&a.username);
        }
        f.field = if a.provider == Provider::Outlook { ADDRESS } else { PASSWORD };
        f
    }

    /// Waiting on you to paste the browser's address.
    pub fn pasting(&self) -> bool {
        self.signin.as_ref().is_some_and(|(p, _)| p.pastes())
    }

    pub fn address(&self) -> String {
        self.inputs[ADDRESS].text().trim().to_string()
    }

    pub fn provider(&self) -> Provider {
        Provider::detect(&self.address())
    }

    /// The fields that apply: the servers only for providers we don't know.
    pub fn fields(&self) -> Vec<usize> {
        match self.provider() {
            Provider::Imap => vec![NAME, ADDRESS, SERVER, SMTP, USERNAME, PASSWORD],
            Provider::Outlook if self.pasting() => vec![NAME, ADDRESS, CODE],
            Provider::Outlook => vec![NAME, ADDRESS],
            _ => vec![NAME, ADDRESS, USERNAME, PASSWORD],
        }
    }

    /// What the sending server will be if you leave it blank.
    pub fn smtp_guess(&self) -> String {
        let server = self.inputs[SERVER].text();
        match crate::account::parse_server(&server, 993) {
            Ok((host, _)) => crate::account::guess_smtp(&host),
            Err(_) => "smtp.example.com".into(),
        }
    }

    fn step(&mut self, dir: isize) {
        let f = self.fields();
        let at = f.iter().position(|x| *x == self.field).unwrap_or(0) as isize;
        self.field = f[(at + dir).clamp(0, f.len() as isize - 1) as usize];
    }

    pub fn config(&self) -> AccountConfig {
        let address = self.address();
        let provider = self.provider();
        let server = self.inputs[SERVER].text().trim().to_string();
        let smtp = self.inputs[SMTP].text().trim().to_string();
        let user = self.inputs[USERNAME].text().trim().to_string();
        let name = self.inputs[NAME].text().trim().to_string();
        AccountConfig {
            from_name: (!name.is_empty()).then_some(name),
            address: address.clone(),
            provider: Some(provider.config_name().into()),
            imap: (provider == Provider::Imap && !server.is_empty()).then_some(server),
            smtp: (provider == Provider::Imap && !smtp.is_empty()).then_some(smtp),
            username: (provider != Provider::Outlook && !user.is_empty() && user != address).then_some(user),
            ..Default::default()
        }
    }

    /// The server line shown under the fields.
    pub fn describe(&self) -> String {
        let p = self.provider();
        match Account::from_config(&self.config()) {
            Ok(a) => format!(
                "{} · reads from {}:{} · sends through {}:{}",
                p.name(),
                a.host,
                a.port,
                a.smtp_host,
                a.smtp_port
            ),
            Err(_) if self.address().contains('@') => format!("{} · which server?", p.name()),
            Err(_) => String::new(),
        }
    }
}

impl Default for AccountForm {
    fn default() -> Self {
        AccountForm::new()
    }
}

impl App {
    pub fn open_add_account(&mut self) {
        self.overlay = Some(Overlay::Account(Box::default()));
    }

    /// Sign an account in again: the one that needs it, else the one in
    /// view. Outlook.com goes straight to Microsoft's page.
    pub fn open_sign_in(&mut self) {
        let Some(live) = self.live.as_ref() else {
            self.open_add_account();
            return;
        };
        let refused = live.states.iter().position(|s| matches!(s, crate::sync::State::Refused(_)));
        let shown = self.store.folders.get(self.folder).and_then(|f| f.account);
        let Some(i) = refused.or(shown).or((live.accounts.len() == 1).then_some(0)) else {
            self.open_add_account();
            return;
        };
        let a = live.accounts[i].clone();
        self.overlay = Some(Overlay::Account(Box::new(AccountForm::for_account(&a))));
        if a.provider == Provider::Outlook {
            self.submit_account();
        }
    }

    pub fn key_account(&mut self, ev: &KeyEvent) {
        let Some(Overlay::Account(f)) = self.overlay.as_mut() else { return };
        if f.checking.is_some() {
            if ev.code == KeyCode::Esc {
                f.checking = None;
                f.error = Some("Stopped checking".into());
            }
            return;
        }
        let ctrl = ev.modifiers.contains(KeyModifiers::CONTROL);
        match ev.code {
            KeyCode::Esc => self.overlay = None,
            KeyCode::Char('o') if ctrl => {
                if let Some((p, _)) = &f.signin {
                    f.no_browser = !crate::app::open_outside(&p.url);
                }
            }
            KeyCode::Tab | KeyCode::Down => f.step(1),
            KeyCode::BackTab | KeyCode::Up => f.step(-1),
            KeyCode::Enter | KeyCode::Char('j') if ctrl => self.submit_account(),
            KeyCode::Enter => {
                if f.fields().last() == Some(&f.field) {
                    self.submit_account();
                } else {
                    f.step(1);
                }
            }
            _ => {
                let field = f.field;
                if f.inputs[field].handle(ev) == Outcome::Edited {
                    f.error = None;
                    // Another address: another sign-in.
                    if field == ADDRESS {
                        f.signin = None;
                        f.no_browser = false;
                    }
                    if !f.fields().contains(&f.field) {
                        f.field = ADDRESS;
                    }
                }
            }
        }
    }

    pub fn paste_account(&mut self, text: &str) {
        if let Some(Overlay::Account(f)) = self.overlay.as_mut() {
            let field = f.field;
            f.inputs[field].insert_str(text.trim());
            f.error = None;
        }
    }

    fn submit_account(&mut self) {
        let Some(Overlay::Account(f)) = self.overlay.as_mut() else { return };
        let cfg = f.config();
        let password = f.inputs[PASSWORD].text();
        // An account that's already here gets its password replaced, with
        // the server details it already has.
        let existing = self
            .live
            .as_ref()
            .and_then(|l| l.accounts.iter().find(|a| a.address.eq_ignore_ascii_case(&cfg.address)).cloned());
        if cfg.address.contains('@') && f.provider() == Provider::Outlook {
            return self.sign_in_microsoft(existing);
        }
        let problem = if !cfg.address.contains('@') {
            Some((ADDRESS, "Type the full email address".to_string()))
        } else if f.provider() == Provider::Imap && f.inputs[SERVER].is_empty() {
            Some((SERVER, "Which server? e.g. imap.example.com".to_string()))
        } else if password.is_empty() {
            Some((PASSWORD, "The app password, please".to_string()))
        } else {
            None
        };
        if let Some((field, msg)) = problem {
            f.field = field;
            f.error = Some(msg);
            return;
        }
        let account = match existing.map(Ok).unwrap_or_else(|| Account::from_config(&cfg)) {
            Ok(a) => a,
            Err(e) => {
                f.error = Some(e);
                return;
            }
        };
        let (tx, rx) = channel();
        std::thread::spawn(move || {
            let _ = tx.send(crate::sync::test_login(&account, &Login::Password(password)).map(|()| None));
        });
        f.checking = Some((rx, Instant::now()));
        f.error = None;
    }

    /// Outlook.com: open Microsoft's page; then take the address the
    /// browser ended on, swap its code for tokens and check both servers.
    fn sign_in_microsoft(&mut self, existing: Option<Account>) {
        let Some(Overlay::Account(f)) = self.overlay.as_mut() else { return };
        let code = match &f.signin {
            None => {
                let client_id = existing.as_ref().map(|a| a.client_id()).unwrap_or(oauth::THUNDERBIRD);
                match oauth::Pending::begin(client_id) {
                    Ok(p) => {
                        f.no_browser = !crate::app::open_outside(&p.url);
                        f.signin = Some((p, Instant::now()));
                        f.inputs[CODE] = LineInput::default();
                        if f.pasting() {
                            f.field = CODE;
                        }
                        f.error = None;
                    }
                    Err(e) => f.error = Some(e),
                }
                return;
            }
            Some((p, _)) if p.pastes() => match p.code_from(&f.inputs[CODE].text()) {
                Ok(code) => code,
                Err(e) => {
                    f.field = CODE;
                    f.error = Some(e);
                    return;
                }
            },
            // Waiting for the browser to come back by itself.
            Some(_) => return,
        };
        self.redeem(code, existing);
    }

    /// Swap a sign-in code for tokens, and try them on both servers.
    fn redeem(&mut self, code: String, existing: Option<Account>) {
        let Some(Overlay::Account(f)) = self.overlay.as_mut() else { return };
        let Some((p, _)) = &f.signin else { return };
        let grant = p.grant(code);
        let account = match existing.map(Ok).unwrap_or_else(|| Account::from_config(&f.config())) {
            Ok(a) => a,
            Err(e) => {
                f.error = Some(e);
                return;
            }
        };
        let (tx, rx) = channel();
        std::thread::spawn(move || {
            let result = match tokio::runtime::Builder::new_current_thread().enable_all().build() {
                Ok(rt) => rt.block_on(async {
                    let t = grant.redeem(oauth::TOKEN).await.map_err(|e| e.text().to_string())?;
                    crate::sync::check_login(&account, &Login::Bearer(t.access.clone())).await?;
                    Ok(Some(t))
                }),
                Err(e) => Err(e.to_string()),
            };
            let _ = tx.send(result);
        });
        f.checking = Some((rx, Instant::now()));
        f.error = None;
    }

    fn existing_account(&self, address: &str) -> Option<Account> {
        self.live.as_ref().and_then(|l| l.accounts.iter().find(|a| a.address.eq_ignore_ascii_case(address)).cloned())
    }

    /// Called each tick: finish adding once the server said yes.
    pub fn poll_account(&mut self) {
        // The browser came back to tuimail by itself.
        let back = match self.overlay.as_mut() {
            Some(Overlay::Account(f)) if f.checking.is_none() => {
                f.signin.as_ref().and_then(|(p, _)| p.back.as_ref()).and_then(|rx| rx.try_recv().ok())
            }
            _ => None,
        };
        match back {
            Some(Ok(code)) => {
                let address = match self.overlay.as_ref() {
                    Some(Overlay::Account(f)) => f.address(),
                    _ => return,
                };
                let existing = self.existing_account(&address);
                self.redeem(code, existing);
            }
            Some(Err(e)) => {
                if let Some(Overlay::Account(f)) = self.overlay.as_mut() {
                    f.signin = None;
                    f.error = Some(e);
                }
            }
            None => {}
        }
        let Some(Overlay::Account(f)) = self.overlay.as_mut() else { return };
        let Some((rx, _)) = &f.checking else { return };
        let result = match rx.try_recv() {
            Ok(r) => r,
            Err(std::sync::mpsc::TryRecvError::Empty) => return,
            Err(_) => Err("the check stopped unexpectedly".into()),
        };
        f.checking = None;
        let tokens = match result {
            Ok(t) => t,
            Err(e) if f.provider() == Provider::Outlook => {
                // A code works once: the next try is a new sign-in.
                f.signin = None;
                f.field = ADDRESS;
                f.error = Some(format!("{e} · Enter to try again"));
                return;
            }
            Err(e) => {
                let sending = e.starts_with("Reading works");
                f.field = if sending && f.fields().contains(&SMTP) { SMTP } else { PASSWORD };
                f.error = Some(e);
                return;
            }
        };
        let cfg = f.config();
        let existing = self.existing_account(&cfg.address);
        let client_id = existing.as_ref().map(|a| a.client_id().to_string()).unwrap_or(oauth::THUNDERBIRD.into());
        let Some(Overlay::Account(f)) = self.overlay.as_mut() else { return };
        let (secret, saved) = match tokens {
            Some(t) => {
                let saved = keychain::set(&oauth::keychain_name(&cfg.address), &t.refresh);
                let session = oauth::Session::new(
                    &client_id,
                    oauth::TOKEN,
                    t.refresh,
                    Some((t.access, t.expires)),
                    crate::live::keep_token(&cfg.address),
                );
                (Secret::Microsoft(session), saved)
            }
            None => {
                let password = f.inputs[PASSWORD].text();
                let saved = keychain::set(&cfg.address, &password);
                (Secret::Password(password), saved)
            }
        };
        if let Err(e) = saved {
            f.error = Some(format!("Couldn't save the sign-in in the keychain: {e}"));
            return;
        }
        let microsoft = matches!(secret, Secret::Microsoft(_));
        let existing = self
            .live
            .as_ref()
            .and_then(|l| l.accounts.iter().position(|a| a.address.eq_ignore_ascii_case(&cfg.address)));
        if let Some(i) = existing {
            self.overlay = None;
            let name = self.store.accounts[i].name.clone();
            if let Some(live) = self.live.as_mut() {
                live.handles[i] = None;
                live.told.retain(|(a, _)| *a != i);
                live.start_with(i, secret);
            }
            self.toast(if microsoft {
                format!("Signed in to {name} · syncing")
            } else {
                format!("Password saved for {name} · syncing")
            });
            return;
        }
        let saved = crate::config::append_account(&cfg);
        let account = match Account::from_config(&cfg) {
            Ok(a) => a,
            Err(e) => {
                f.error = Some(e);
                return;
            }
        };
        self.overlay = None;
        let name = account.name.clone();
        match self.add_live_account(account, secret) {
            Ok(()) => match saved {
                Ok(path) => self.toast(format!("Added {name} · syncing · saved in {}", crate::config::shown(&path))),
                Err(e) => self.warn(format!("Added {name} for now, but couldn't update the config: {e}")),
            },
            Err(e) => self.warn(e),
        }
    }

    /// Start syncing a new account, leaving the demo mailbox if that's
    /// what was showing.
    fn add_live_account(&mut self, account: Account, secret: Secret) -> Result<(), String> {
        if self.live.is_none() {
            let (store, live) = crate::live::Live::open(Vec::new(), &self.settings.signatures)?;
            self.store = store;
            self.live = Some(live);
            self.undo.clear();
            self.folder = 0;
            self.sel = None;
            self.search = None;
        }
        let Some(live) = self.live.as_mut() else { return Ok(()) };
        let i = live.add(&mut self.store, account, &self.settings.signatures);
        self.store.folders = live.all_folders();
        self.store.rethread();
        live.start_with(i, secret);
        self.rebuild();
        Ok(())
    }
}
