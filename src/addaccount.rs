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
use crate::lookup::Found;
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
/// Who hosts the mail, for an address whose domain doesn't say.
pub const SERVICE: usize = 7;

/// What SERVICE offers, in order.
pub const SERVICES: [(Provider, &str); 4] = [
    (Provider::Imap, "Another server"),
    (Provider::ICloud, "iCloud"),
    (Provider::Gmail, "Gmail"),
    (Provider::Outlook, "Outlook.com"),
];

/// What a check found: for a Microsoft sign-in, its tokens.
type Checked = Result<Option<oauth::Tokens>, String>;

/// What looking the address's domain up has come to.
#[derive(Default)]
pub struct Lookup {
    /// The domain asked about last.
    domain: String,
    coming: Option<Receiver<Found>>,
    /// What it filled in, to take out again for another domain.
    filled: Vec<(usize, String)>,
    /// It picked the service, rather than you.
    picked: bool,
    /// What to say about it.
    pub note: String,
}

pub struct AccountForm {
    pub inputs: [LineInput; 8],
    pub field: usize,
    /// The service picked for an address on a domain of its own.
    pub service: Provider,
    /// The address has been typed: what it needs can show. Until then the
    /// window doesn't change under someone halfway through a domain.
    settled: bool,
    pub error: Option<String>,
    pub checking: Option<(Receiver<Checked>, Instant)>,
    /// Outlook.com: the sign-in under way in the browser, and since when.
    pub signin: Option<(oauth::Pending, Instant)>,
    /// The browser didn't open: the page has to be opened by hand.
    pub no_browser: bool,
    pub lookup: Lookup,
}

impl AccountForm {
    pub fn new() -> Self {
        AccountForm {
            inputs: Default::default(),
            field: NAME,
            service: Provider::Imap,
            settled: false,
            error: None,
            checking: None,
            signin: None,
            no_browser: false,
            lookup: Lookup::default(),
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
        if a.provider == Provider::Imap {
            f.inputs[SERVER].insert_str(&format!("{}:{}", a.host, a.port));
            f.inputs[SMTP].insert_str(&format!("{}:{}", a.smtp_host, a.smtp_port));
        }
        f.service = a.provider;
        f.settled = true;
        // It has its servers: nothing to look for.
        f.lookup.domain = f.domain();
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

    /// The provider the address itself gives away.
    fn known(&self) -> Option<Provider> {
        Some(Provider::detect(&self.address())).filter(|p| *p != Provider::Imap)
    }

    pub fn provider(&self) -> Provider {
        self.known().unwrap_or(self.service)
    }

    fn has_domain(&self) -> bool {
        self.address().split_once('@').is_some_and(|(_, domain)| !domain.is_empty())
    }

    fn domain(&self) -> String {
        self.address().rsplit_once('@').map(|(_, d)| d.to_ascii_lowercase()).unwrap_or_default()
    }

    /// The domain to look up, once it's been typed and unless it's a
    /// service's own.
    fn next_lookup(&mut self) -> Option<String> {
        let domain = self.domain();
        if self.field == ADDRESS || domain.is_empty() || domain == self.lookup.domain {
            return None;
        }
        // What was found for another domain goes.
        let old = std::mem::take(&mut self.lookup);
        for (i, text) in old.filled {
            if self.inputs[i].text() == text {
                self.inputs[i].set("");
            }
        }
        if old.picked {
            self.service = Provider::Imap;
        }
        self.lookup.domain = domain.clone();
        self.known().is_none().then_some(domain)
    }

    /// Take in what was found, unless you've said already.
    fn take_found(&mut self, found: Found) {
        self.lookup.note.clear();
        if self.service != Provider::Imap || !self.inputs[SERVER].is_empty() {
            return;
        }
        let domain = &self.lookup.domain;
        self.lookup.note = match found {
            Found::Nothing => format!("{domain} doesn't say which servers it uses."),
            Found::Service(p) => {
                let note = format!("{} has the mail of {domain}, so that's picked.", p.name());
                self.service = p;
                self.lookup.picked = true;
                self.error = None;
                if !self.fields().contains(&self.field) {
                    self.field = SERVICE;
                }
                note
            }
            Found::Servers(s) => {
                let note = format!("These are the servers {domain} gives. Check them before you go on.");
                let login = if s.short_login { self.address() } else { String::new() };
                let login = login.rsplit_once('@').map(|(l, _)| l.to_string()).unwrap_or_default();
                for (i, text) in [(SERVER, s.imap), (SMTP, s.smtp), (USERNAME, login)] {
                    if !text.is_empty() && self.inputs[i].is_empty() {
                        self.inputs[i].set(&text);
                        self.lookup.filled.push((i, text));
                    }
                }
                self.error = None;
                note
            }
        };
    }

    /// iCloud with a domain of your own: Apple signs you in with your
    /// @icloud.com address, not this one.
    pub fn icloud_domain(&self) -> bool {
        self.known().is_none() && self.service == Provider::ICloud
    }

    /// The fields that apply: who hosts the mail only when the address
    /// doesn't say, and the servers only for providers we don't know.
    pub fn fields(&self) -> Vec<usize> {
        let mut v = vec![NAME, ADDRESS];
        if !self.has_domain() {
            v.push(PASSWORD);
            return v;
        }
        if self.known().is_none() {
            v.push(SERVICE);
        }
        match self.provider() {
            Provider::Imap => v.extend([SERVER, SMTP, USERNAME, PASSWORD]),
            Provider::Outlook if self.pasting() => v.push(CODE),
            Provider::Outlook => {}
            Provider::Gmail | Provider::ICloud => v.extend([USERNAME, PASSWORD]),
        }
        v
    }

    /// Still typing an address we can't place yet.
    fn unplaced(&self) -> bool {
        !self.settled && self.has_domain() && self.known().is_none()
    }

    /// The fields to draw.
    pub fn shown(&self) -> Vec<usize> {
        if self.unplaced() { vec![NAME, ADDRESS, PASSWORD] } else { self.fields() }
    }

    fn pick_service(&mut self, dir: isize) {
        let n = SERVICES.len() as isize;
        let at = SERVICES.iter().position(|(p, _)| *p == self.service).unwrap_or(0) as isize;
        self.service = SERVICES[(at + dir).rem_euclid(n) as usize].0;
        self.error = None;
        self.signin = None;
        self.no_browser = false;
        // Your choice, whatever the lookup says.
        self.lookup.coming = None;
        self.lookup.picked = false;
        self.lookup.note.clear();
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
        self.settled |= self.field == ADDRESS && self.has_domain();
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
        if self.unplaced() {
            return String::new();
        }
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
            KeyCode::Left if f.field == SERVICE => f.pick_service(-1),
            KeyCode::Right | KeyCode::Char(' ') if f.field == SERVICE => f.pick_service(1),
            _ if f.field == SERVICE => {}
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
        self.look_up();
    }

    /// Look the address's domain up, once it's been typed.
    fn look_up(&mut self) {
        let Some(Overlay::Account(f)) = self.overlay.as_mut() else { return };
        let Some(domain) = f.next_lookup() else { return };
        // Tests and screenshots don't go online.
        if crate::app::STAY_INSIDE.load(std::sync::atomic::Ordering::Relaxed) {
            return;
        }
        f.lookup.note = format!("Looking {domain} up…");
        let (tx, rx) = channel();
        std::thread::spawn(move || {
            let _ = tx.send(crate::lookup::find(&domain));
        });
        f.lookup.coming = Some(rx);
    }

    pub fn paste_account(&mut self, text: &str) {
        if let Some(Overlay::Account(f)) = self.overlay.as_mut()
            && f.field != SERVICE
        {
            let field = f.field;
            f.inputs[field].insert_str(text.trim());
            f.error = None;
        }
    }

    fn submit_account(&mut self) {
        let Some(Overlay::Account(f)) = self.overlay.as_mut() else { return };
        f.settled |= f.has_domain();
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
        } else if existing.is_none() && f.provider() == Provider::Imap && f.inputs[SERVER].is_empty() {
            Some((SERVER, "Which server? e.g. imap.example.com".to_string()))
        } else if existing.is_none() && f.icloud_domain() && !f.inputs[USERNAME].text().contains('@') {
            Some((USERNAME, "Your @icloud.com address: Apple signs you in with that one".to_string()))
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
        // What the domain says about its servers. Not while they're being
        // checked: what's saved has to be what was tried.
        if let Some(Overlay::Account(f)) = self.overlay.as_mut()
            && f.checking.is_none()
            && f.signin.is_none()
            && let Some(rx) = &f.lookup.coming
        {
            match rx.try_recv() {
                Err(std::sync::mpsc::TryRecvError::Empty) => {}
                found => {
                    f.lookup.coming = None;
                    f.take_found(found.unwrap_or(Found::Nothing));
                }
            }
        }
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

#[cfg(test)]
mod tests {
    use super::*;

    fn form(address: &str) -> AccountForm {
        let mut f = AccountForm::new();
        f.inputs[ADDRESS].set(address);
        f
    }

    fn press(app: &mut App, code: KeyCode) {
        app.key_account(&KeyEvent::new(code, KeyModifiers::NONE));
    }

    fn shown(app: &App) -> &AccountForm {
        match &app.overlay {
            Some(Overlay::Account(f)) => f,
            _ => panic!("the window is open"),
        }
    }

    #[test]
    fn servers_are_asked_for_only_when_needed() {
        assert_eq!(form("").shown(), [NAME, ADDRESS, PASSWORD], "nothing typed, nothing assumed");
        assert_eq!(form("ann@icloud.com").shown(), [NAME, ADDRESS, USERNAME, PASSWORD]);
        assert_eq!(form("ann@outlook.com").shown(), [NAME, ADDRESS]);
        // Halfway through typing, the window holds still.
        let mut f = form("ann@exam");
        assert_eq!(f.shown(), [NAME, ADDRESS, PASSWORD]);
        assert_eq!(f.describe(), "");
        f.field = ADDRESS;
        f.step(1);
        assert_eq!(f.field, SERVICE, "then it asks who hosts the mail");
        assert_eq!(f.shown(), [NAME, ADDRESS, SERVICE, SERVER, SMTP, USERNAME, PASSWORD]);
    }

    #[test]
    fn icloud_with_your_own_domain() {
        let mut app = crate::app::tests::app();
        app.open_add_account();
        press(&mut app, KeyCode::Enter);
        for c in "ann@example.org".chars() {
            press(&mut app, KeyCode::Char(c));
        }
        press(&mut app, KeyCode::Enter);
        assert_eq!(shown(&app).field, SERVICE);
        press(&mut app, KeyCode::Char('x')); // not a text field
        press(&mut app, KeyCode::Right);
        let f = shown(&app);
        assert_eq!(f.provider(), Provider::ICloud);
        assert_eq!(f.shown(), [NAME, ADDRESS, SERVICE, USERNAME, PASSWORD], "no servers to fill in");
        assert!(f.describe().contains("imap.mail.me.com"), "{}", f.describe());

        // Apple wants the @icloud.com address, so it's asked for.
        app.submit_account();
        assert_eq!(shown(&app).field, USERNAME);
        assert!(shown(&app).error.as_deref().unwrap().contains("@icloud.com"));
        assert!(shown(&app).checking.is_none());
        for c in "ann@icloud.com".chars() {
            press(&mut app, KeyCode::Char(c));
        }
        let a = Account::from_config(&shown(&app).config()).unwrap();
        assert_eq!((a.address.as_str(), a.username.as_str()), ("ann@example.org", "ann@icloud.com"));
        assert_eq!((a.provider, a.host.as_str(), a.smtp_port), (Provider::ICloud, "imap.mail.me.com", 587));
        // The password next, not the check.
        app.submit_account();
        assert_eq!(shown(&app).field, PASSWORD);
    }

    #[test]
    fn what_the_domain_says_is_filled_in() {
        use crate::lookup::Servers;
        let typed = |address: &str| {
            let mut f = form(address);
            f.field = ADDRESS;
            assert_eq!(f.next_lookup(), None, "not while it's being typed");
            f.step(1);
            f
        };
        assert_eq!(typed("ann@gmail.com").next_lookup(), None, "it says so itself");
        let mut f = typed("ann@Example.org");
        assert_eq!(f.next_lookup().as_deref(), Some("example.org"));
        assert_eq!(f.next_lookup(), None, "once");
        let servers =
            Servers { imap: "mx.example.org:993".into(), smtp: "mx.example.org:587".into(), short_login: true };
        f.take_found(Found::Servers(servers.clone()));
        let a = Account::from_config(&f.config()).unwrap();
        assert_eq!((a.host.as_str(), a.smtp_host.as_str(), a.smtp_port), ("mx.example.org", "mx.example.org", 587));
        assert_eq!((a.username.as_str(), a.smtp_tls), ("ann", false));
        // Another domain: what was filled in goes, what you typed stays.
        f.inputs[SMTP].set("out.example.org");
        f.inputs[ADDRESS].set("ann@example.net");
        assert_eq!(f.next_lookup().as_deref(), Some("example.net"));
        assert!(f.inputs[SERVER].is_empty() && f.inputs[USERNAME].is_empty());
        assert_eq!(f.inputs[SMTP].text(), "out.example.org");
        // A service it knows is picked, and let go for the next domain.
        f.field = SERVER;
        f.take_found(Found::Service(Provider::ICloud));
        assert_eq!((f.provider(), f.field), (Provider::ICloud, SERVICE), "{}", f.lookup.note);
        f.inputs[ADDRESS].set("ann@example.com");
        assert!(f.next_lookup().is_some() && f.provider() == Provider::Imap);
        // What you've said already counts for more.
        f.inputs[SERVER].set("mine.example.com");
        f.take_found(Found::Servers(servers));
        assert_eq!(f.inputs[SERVER].text(), "mine.example.com");
        f.pick_service(1);
        f.take_found(Found::Service(Provider::Gmail));
        assert_eq!(f.provider(), Provider::ICloud);
    }

    #[test]
    fn what_was_found_is_said() {
        use crate::ui::tests::render_text;
        let mut app = crate::app::tests::app();
        app.open_add_account();
        let Some(Overlay::Account(f)) = app.overlay.as_mut() else { panic!("it's open") };
        f.inputs[ADDRESS].set("ann@example.org");
        f.field = ADDRESS;
        f.step(1);
        f.next_lookup();
        let imap = "imap.example.org:993".to_string();
        f.take_found(Found::Servers(crate::lookup::Servers { imap, ..Default::default() }));
        for (w, h) in [(100, 30), (64, 24)] {
            let shown = render_text(&mut app, w, h);
            assert!(
                shown.contains("imap.example.org:993") && shown.contains("the servers example.org gives"),
                "{shown}"
            );
            assert!(shown.contains("App password") && shown.contains("Esc"), "{shown}");
        }
    }

    #[test]
    fn signing_in_again_keeps_the_service() {
        let cfg = AccountConfig {
            address: "ann@example.org".into(),
            imap: Some("mail.example.org:143".into()),
            ..Default::default()
        };
        let f = AccountForm::for_account(&Account::from_config(&cfg).unwrap());
        assert_eq!(f.inputs[SERVER].text(), "mail.example.org:143");
        assert_eq!(f.field, PASSWORD);
        let cfg = AccountConfig { provider: Some("icloud".into()), imap: None, ..cfg };
        let f = AccountForm::for_account(&Account::from_config(&cfg).unwrap());
        assert_eq!(f.provider(), Provider::ICloud);
    }
}
