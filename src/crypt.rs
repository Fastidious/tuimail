//! PGP in tuimail: your keys (secret halves in the system keychain),
//! other people's (in the data folder), opening mail as you read it, and
//! sealing it as you send. What a message said inside its encryption stays
//! in memory: never in the cache, never in the search index.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{Receiver, channel};

use ::pgp::composed::{SignedPublicKey, SignedSecretKey};

use crate::account::keychain;
use crate::app::{App, Overlay};
use crate::compose::Compose;
use crate::data::{Attachment, Message, human_size};
use crate::openpgp::{self as op, Keyring, Origin, Verdict};
use crate::seal::{self, Found, How, Inner};

/// One of your keys: always its public half; the secret half once it's
/// read from the keychain.
pub struct Own {
    pub public: SignedPublicKey,
    pub secret: Option<SignedSecretKey>,
}

/// A message being opened, or opened.
pub enum Sealed {
    Opening,
    Open(Box<Unsealed>),
    Failed(String),
}

pub struct Unsealed {
    pub inner: Inner,
    pub encrypted: bool,
    pub verdict: Verdict,
}

/// Keys found by a lookup: (address, keys or why not).
type Found_ = Vec<(String, Result<Vec<SignedPublicKey>, String>)>;

pub struct Crypt {
    pub ring: Keyring,
    /// Your keys, by address in lower case.
    pub own: HashMap<String, Own>,
    /// Where your public keys are kept; None in memory only.
    own_dir: Option<PathBuf>,
    pub opened: HashMap<usize, Sealed>,
    pub lookup: Option<Receiver<Found_>>,
    /// The demo mailbox's mail as a server would send it.
    pub demo_raw: HashMap<usize, Vec<u8>>,
    /// Messages written here to go encrypted (drafts, the Outbox): their
    /// text in memory is what you wrote, but copies elsewhere are sealed.
    pub private: std::collections::HashSet<usize>,
    /// Drafts to sign when they go, by Message-ID.
    pub signed: std::collections::HashSet<String>,
}

impl Default for Crypt {
    fn default() -> Self {
        Crypt::memory()
    }
}

/// The keychain entry holding an address's secret key.
pub fn keychain_name(address: &str) -> String {
    format!("{address} (PGP)")
}

/// The keys window: yours first, then everyone else's.
pub struct KeyList {
    pub rows: Vec<KeyRow>,
    pub sel: usize,
}

pub struct KeyRow {
    /// Your address, for one of yours.
    pub mine: Option<String>,
    pub who: String,
    pub fpr: String,
    pub detail: String,
}

/// A passphrase being asked for, and what it's for.
pub struct Ask {
    pub title: String,
    pub prompt: String,
    pub input: crate::editor::LineInput,
    pub error: Option<String>,
    pub then: Then,
}

pub enum Then {
    /// A backup of this address's key: first the passphrase, then again.
    Backup { address: String, first: Option<String> },
    /// A locked secret key in this file.
    Unlock { path: PathBuf },
}

impl Crypt {
    pub fn memory() -> Crypt {
        Crypt {
            ring: Keyring::memory(),
            own: HashMap::new(),
            own_dir: None,
            opened: HashMap::new(),
            lookup: None,
            demo_raw: HashMap::new(),
            private: Default::default(),
            signed: Default::default(),
        }
    }

    /// Keys from the data folder: everyone else's, and the public halves
    /// of yours.
    pub fn open(dir: PathBuf) -> Crypt {
        let mut c = Crypt::memory();
        c.ring = Keyring::open(dir.join("keys"));
        let own_dir = dir.join("keys").join("own");
        if let Ok(entries) = std::fs::read_dir(&own_dir) {
            for e in entries.flatten() {
                if let Ok(bytes) = std::fs::read(e.path())
                    && let Ok(keys) = op::read_public(&bytes)
                {
                    for k in keys {
                        for a in op::addresses(&k) {
                            c.own.insert(a, Own { public: k.clone(), secret: None });
                        }
                    }
                }
            }
        }
        c.own_dir = Some(own_dir);
        c
    }

    /// Read your secret keys from the keychain. Call before the terminal
    /// is taken over: a keychain may want to ask.
    pub fn unlock(&mut self) -> Vec<String> {
        let mut problems = Vec::new();
        for (address, own) in self.own.iter_mut() {
            match keychain::get(&keychain_name(address)).and_then(|s| op::read_secret(s.as_bytes(), "")) {
                Ok(k) if op::fingerprint(&k.primary_key) == op::fingerprint(&own.public) => own.secret = Some(k),
                Ok(_) => problems.push(format!("{address}: the PGP key in the keychain isn't the one tuimail has")),
                Err(e) => problems.push(format!("{address}: couldn't read your PGP key ({e})")),
            }
        }
        problems
    }

    fn own_publics(&self) -> Vec<SignedPublicKey> {
        let mut v: Vec<SignedPublicKey> = self.own.values().map(|o| o.public.clone()).collect();
        v.dedup_by_key(|k| op::fingerprint(k));
        v
    }

    fn secrets(&self) -> Vec<&SignedSecretKey> {
        self.own.values().filter_map(|o| o.secret.as_ref()).collect()
    }

    pub fn secret_for(&self, address: &str) -> Option<&SignedSecretKey> {
        self.own.get(&address.to_lowercase()).and_then(|o| o.secret.as_ref())
    }

    /// A key to encrypt to: someone else's, or one of yours.
    pub fn key_for(&self, address: &str) -> Option<SignedPublicKey> {
        let a = address.to_lowercase();
        self.own.get(&a).map(|o| o.public.clone()).or_else(|| self.ring.for_address(&a).cloned())
    }

    /// Open a whole message (PGP/MIME) as it came from the server.
    pub fn unseal_raw(&self, raw: &[u8]) -> Option<Sealed> {
        let pubs = self.own_publics();
        let keys = op::Both(&pubs, &self.ring);
        Some(match seal::find(raw) {
            Found::Encrypted(armored) => match op::decrypt(&armored, &self.secrets(), &keys) {
                Ok(o) => {
                    // Signed in a layer of its own, inside (RFC 3156 6.1).
                    let (data, verdict) = match seal::find(&o.data) {
                        Found::Signed { data, signature } => {
                            let v = op::verify_detached(&data, &signature, &keys);
                            (data, v)
                        }
                        _ => (o.data, o.verdict),
                    };
                    Sealed::Open(Box::new(Unsealed { inner: seal::read_inner(&data), encrypted: true, verdict }))
                }
                Err(e) if self.secrets().is_empty() && !self.own.is_empty() => {
                    Sealed::Failed(format!("{e}; your secret key couldn't be read from the keychain"))
                }
                Err(e) => Sealed::Failed(e),
            },
            Found::Signed { data, signature } => {
                let verdict = op::verify_detached(&data, &signature, &keys);
                Sealed::Open(Box::new(Unsealed { inner: seal::read_inner(&data), encrypted: false, verdict }))
            }
            Found::Neither => return None,
        })
    }

    /// Open PGP written into the text itself.
    pub fn unseal_text(&self, body: &str) -> Option<Sealed> {
        let pubs = self.own_publics();
        let keys = op::Both(&pubs, &self.ring);
        if let Some(block) = op::armored_block(body) {
            return Some(match op::decrypt(block.as_bytes(), &self.secrets(), &keys) {
                Ok(o) => {
                    let text = String::from_utf8_lossy(&o.data);
                    let text = body.replacen(block, text.trim_end(), 1);
                    let inner = Inner { text, ..Default::default() };
                    // Armour may be only signed (gpg --sign --armor).
                    Sealed::Open(Box::new(Unsealed { inner, encrypted: o.encrypted, verdict: o.verdict }))
                }
                Err(e) => Sealed::Failed(e),
            });
        }
        let (text, verdict) = op::verify_cleartext(body, &keys)?;
        let inner = Inner { text, ..Default::default() };
        Some(Sealed::Open(Box::new(Unsealed { inner, encrypted: false, verdict })))
    }
}

/// How a message is sealed, as far as its parts and text tell.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    /// PGP/MIME: the whole message is needed.
    Mime,
    /// Armour in the text.
    Inline,
}

pub fn kind_of(m: &Message) -> Option<Kind> {
    let mime = m.attachments.iter().any(|a| {
        let t = a.mime.to_ascii_lowercase();
        t == "application/pgp-encrypted" || t == "application/pgp-signature"
    });
    if mime {
        Some(Kind::Mime)
    } else if m.body.contains("-----BEGIN PGP MESSAGE-----") || m.body.contains("-----BEGIN PGP SIGNED MESSAGE-----") {
        Some(Kind::Inline)
    } else {
        None
    }
}

/// A key file, by its name or type.
pub fn is_key(a: &Attachment) -> bool {
    let n = a.name.to_ascii_lowercase();
    a.mime.eq_ignore_ascii_case("application/pgp-keys")
        || (n.ends_with(".asc") && !n.contains("signature") && n != "encrypted.asc")
        || n.ends_with(".pgp") && n.contains("key")
}

impl App {
    /// Each tick: open the message being read if it's sealed, and take in
    /// keys a lookup found.
    pub fn service_pgp(&mut self) {
        self.poll_lookup();
        let Some(id) = self.sel else { return };
        if self.crypt.opened.contains_key(&id) {
            return;
        }
        let m = &self.store.messages[id];
        let Some(kind) = kind_of(m) else { return };
        match kind {
            Kind::Inline => {
                if let Some(s) = self.crypt.unseal_text(&m.body) {
                    self.crypt.opened.insert(id, s);
                }
            }
            Kind::Mime => {
                if let Some(raw) = self.crypt.demo_raw.get(&id) {
                    let s = self.crypt.unseal_raw(raw).unwrap_or(Sealed::Failed("not PGP/MIME after all".into()));
                    self.crypt.opened.insert(id, s);
                    return;
                }
                let Some(live) = self.live.as_ref() else { return };
                let Some(dir) = crate::cache::dir() else { return };
                let dest = dir.join("attachments").join(m.key.to_string()).join("whole.eml");
                live.send(
                    m.account,
                    crate::sync::Op::Attachment {
                        key: m.key,
                        section: String::new(),
                        dest,
                        purpose: crate::sync::Purpose::Pgp,
                    },
                );
                self.crypt.opened.insert(id, Sealed::Opening);
            }
        }
    }

    /// The whole of a sealed message arrived from the server.
    pub fn on_pgp_raw(&mut self, key: i64, result: Result<PathBuf, String>) {
        let Some(&id) = self.live.as_ref().and_then(|l| l.index.get(&key)) else { return };
        let s = match result {
            Ok(path) => {
                let raw = std::fs::read(&path);
                // The server keeps it; no copy here, signed or not.
                let _ = std::fs::remove_file(&path);
                match raw {
                    Ok(raw) => self.crypt.unseal_raw(&raw).unwrap_or(Sealed::Failed("not PGP/MIME after all".into())),
                    Err(e) => Sealed::Failed(e.to_string()),
                }
            }
            Err(e) => Sealed::Failed(format!("couldn't fetch it: {e}")),
        };
        self.crypt.opened.insert(id, s);
    }

    /// The message as it reads once opened: the real subject, the text,
    /// the files inside. None if it isn't sealed or isn't open yet.
    pub fn unsealed(&self, id: usize) -> Option<Message> {
        let Some(Sealed::Open(u)) = self.crypt.opened.get(&id) else { return None };
        let mut m = self.store.messages[id].clone();
        if let Some(s) = &u.inner.subject {
            m.subject = s.clone();
        }
        m.body = u.inner.text.clone();
        m.html = u.inner.text.trim().is_empty() && u.inner.html.is_some();
        m.html_body = u.inner.html.clone();
        if kind_of(&self.store.messages[id]) == Some(Kind::Mime) {
            m.attachments = u
                .inner
                .attachments
                .iter()
                .enumerate()
                .map(|(i, (name, mime, data))| Attachment {
                    name: name.clone(),
                    size: human_size(data.len() as u64),
                    path: None,
                    section: Some(format!("pgp:{i}")),
                    origin: 0,
                    cid: String::new(),
                    mime: mime.clone(),
                })
                .collect();
        }
        Some(m)
    }

    /// How the list shows a sealed message: its subject from inside once
    /// opened, and no gibberish for a snippet.
    pub fn sealed_line(&self, id: usize) -> Option<(String, String)> {
        let m = &self.store.messages[id];
        match self.crypt.opened.get(&id) {
            Some(Sealed::Open(u)) => {
                let subject = u.inner.subject.clone().unwrap_or_else(|| m.subject.clone());
                Some((subject, crate::data::snippet_of(&u.inner.text)))
            }
            _ if m.subject == seal::HIDDEN_SUBJECT => Some(("Encrypted message".into(), String::new())),
            _ if kind_of(m) == Some(Kind::Mime)
                && m.attachments.iter().any(|a| a.mime.eq_ignore_ascii_case("application/pgp-encrypted")) =>
            {
                Some((m.subject.clone(), String::new()))
            }
            _ => None,
        }
    }

    /// Whether an opened message carried files.
    pub fn unsealed_files(&self, id: usize) -> bool {
        matches!(self.crypt.opened.get(&id), Some(Sealed::Open(u)) if !u.inner.attachments.is_empty())
    }

    /// The bytes of a file inside an opened message.
    pub fn sealed_part(&self, id: usize, section: &str) -> Option<(&str, &[u8])> {
        let i: usize = section.strip_prefix("pgp:")?.parse().ok()?;
        let Some(Sealed::Open(u)) = self.crypt.opened.get(&id) else { return None };
        u.inner.attachments.get(i).map(|(n, _, d)| (n.as_str(), d.as_slice()))
    }

    /// Files forwarded from inside an opened message: written where only
    /// you can read them, for the new message to carry.
    pub fn carry_sealed_parts(&self, c: &mut Compose, id: usize) {
        let dir = std::env::temp_dir().join(format!("tuimail-{}-private", std::process::id()));
        for a in c.attachments.iter_mut() {
            let Some(section) = a.section.clone().filter(|s| s.starts_with("pgp:")) else { continue };
            let Some((name, data)) = self.sealed_part(id, &section) else { continue };
            let made = {
                use std::os::unix::fs::DirBuilderExt;
                std::fs::DirBuilder::new().recursive(true).mode(0o700).create(&dir)
            };
            let safe: String = name.chars().map(|ch| if ch == '/' || ch.is_control() { '_' } else { ch }).collect();
            let path = dir.join(format!("{}-{safe}", crate::mime::token()));
            if made.is_ok() && op::write_private(&path, data).is_ok() {
                a.path = Some(path);
                a.section = None;
                a.origin = 0;
            }
        }
    }

    /// Open or save a file from inside an opened message. Opening writes
    /// it where only you can read it; a key is added instead.
    pub fn open_sealed_part(&mut self, id: usize, section: &str, save: bool) {
        let Some((name, data)) = self.sealed_part(id, section) else { return };
        let (name, data) = (name.to_string(), data.to_vec());
        let attachment = Attachment {
            name: name.clone(),
            size: String::new(),
            path: None,
            section: None,
            origin: 0,
            cid: String::new(),
            mime: String::new(),
        };
        if !save && is_key(&attachment) {
            return self.import_key_bytes(&data, None);
        }
        let safe: String =
            name.chars().map(|c| if c == '/' || c == '\\' || c.is_control() { '_' } else { c }).collect();
        if save {
            match self.write_download(&safe, &data) {
                Ok(p) => self.toast(format!("Saved to {}", p.display())),
                Err(e) => self.warn(format!("Couldn't save {name}: {e}")),
            }
            return;
        }
        let dir = std::env::temp_dir().join(format!("tuimail-{}-private", std::process::id()));
        let made = {
            use std::os::unix::fs::DirBuilderExt;
            std::fs::DirBuilder::new().recursive(true).mode(0o700).create(&dir)
        };
        let path = dir.join(&safe);
        match made.map_err(|e| e.to_string()).and_then(|_| op::write_private(&path, &data)) {
            Ok(()) if crate::live::risky(&name) => {
                crate::live::quarantine(&path);
                self.warn(format!("{name} could run code, so it wasn't opened · saved in {}", path.display()));
            }
            Ok(()) => {
                crate::live::quarantine(&path);
                self.launch(&path.to_string_lossy());
            }
            Err(e) => self.warn(format!("Couldn't open {name}: {e}")),
        }
    }

    /// The line under the header: what the encryption and signature say,
    /// and whether it's a warning.
    pub fn pgp_note(&self, id: usize) -> Option<(String, bool)> {
        let m = &self.store.messages[id];
        let Some(kind) = kind_of(m) else {
            // Written here, and sealed on its way out.
            return self.crypt.private.contains(&id).then(|| {
                let what = if m.folder == crate::data::Role::Drafts {
                    "kept encrypted on the server"
                } else {
                    "sent encrypted and signed"
                };
                (format!("Encrypted · {what}"), false)
            });
        };
        let encrypted_parts = kind == Kind::Mime
            && m.attachments.iter().any(|a| a.mime.eq_ignore_ascii_case("application/pgp-encrypted"));
        let encrypted_text = kind == Kind::Inline && m.body.contains("-----BEGIN PGP MESSAGE-----");
        let sealed = match self.crypt.opened.get(&id) {
            Some(Sealed::Open(u)) => u.encrypted,
            _ => encrypted_parts || encrypted_text,
        };
        let lead = if sealed { "Encrypted" } else { "" };
        let join = |rest: String| if lead.is_empty() { rest } else { format!("{lead} · {rest}") };
        Some(match self.crypt.opened.get(&id) {
            None | Some(Sealed::Opening) => (join("opening…".into()), false),
            Some(Sealed::Failed(e)) => {
                let hint =
                    if self.crypt.own.is_empty() { " · Ctrl+K › Make a PGP key, or Import a PGP key" } else { "" };
                (join(format!("couldn't open it: {e}{hint}")), true)
            }
            Some(Sealed::Open(u)) => {
                let from = m.from.addr.to_lowercase();
                match &u.verdict {
                    Verdict::Unsigned => (join("not signed".into()), false),
                    Verdict::Good { name, addresses, .. } if addresses.contains(&from) || m.is_mine() => {
                        let who = if m.is_mine() {
                            "you".to_string()
                        } else if name.is_empty() {
                            from
                        } else {
                            name.clone()
                        };
                        (join(format!("signed by {who} ✓")), false)
                    }
                    Verdict::Good { name, addresses, .. } => {
                        let a = addresses.first().cloned().unwrap_or_default();
                        (join(format!("signed by {name} <{a}>, which isn't the sender's address")), true)
                    }
                    Verdict::Bad => (join("the signature doesn't match: changed on the way, or forged".into()), true),
                    Verdict::Unknown { id } => {
                        let short = &id[id.len().saturating_sub(16)..];
                        (join(format!("signed by a key you don't have ({})", op::spaced(short))), false)
                    }
                }
            }
        })
    }

    /// Someone's Autocrypt header: their key, kept if it's newer news.
    pub fn on_autocrypt(&mut self, from: &str, value: &str, date: i64) {
        let from = from.to_lowercase();
        if self.crypt.own.contains_key(&from)
            || self.store.accounts.iter().any(|a| a.address.eq_ignore_ascii_case(&from))
        {
            return;
        }
        let Some((addr, keys)) = op::parse_autocrypt(value) else { return };
        if addr != from {
            return;
        }
        let keys: Vec<SignedPublicKey> = keys.into_iter().filter(|k| op::addresses(k).contains(&addr)).collect();
        if !keys.is_empty() {
            let _ = self.crypt.ring.add(keys, Origin::Autocrypt, date);
        }
    }

    // ── your keys ───────────────────────────────────────────────────────

    fn pgp_account(&self) -> usize {
        self.compose.as_ref().map(|c| c.account).unwrap_or_else(|| self.current_account())
    }

    pub fn make_key(&mut self) {
        let acct = &self.store.accounts[self.pgp_account()];
        let address = acct.address.to_lowercase();
        if self.crypt.own.contains_key(&address) {
            self.toast(format!("You have a PGP key for {address} · Ctrl+K › Export my PGP key shares it"));
            return;
        }
        let name = self.store.accounts[self.pgp_account()].from_name.clone();
        let key = match op::generate(&name, &address) {
            Ok(k) => k,
            Err(e) => return self.warn(format!("Couldn't make a key: {e}")),
        };
        if let Err(e) = self.keep_own(&address, key.clone()) {
            return self.warn(e);
        }
        let fpr = op::fingerprint(&key.primary_key);
        self.toast(format!("Made a PGP key for {address} · {}", op::spaced(&fpr[fpr.len() - 16..])));
    }

    /// Keep a secret key of yours: the secret half in the keychain, the
    /// public half beside the other keys.
    fn keep_own(&mut self, address: &str, key: SignedSecretKey) -> Result<(), String> {
        let public = key.to_public_key();
        if self.is_remote_world() {
            // On its own thread: some keychains run a runtime of their own.
            let (name, armored) = (keychain_name(address), op::armor_secret(&key));
            std::thread::spawn(move || keychain::set(&name, &armored))
                .join()
                .unwrap_or_else(|_| Err("the keychain stopped".into()))
                .map_err(|e| format!("Couldn't keep the key in the keychain: {e}"))?;
            if let Some(dir) = &self.crypt.own_dir {
                std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
                op::write_private(&dir.join(format!("{address}.asc")), op::armor_public(&public).as_bytes())?;
            }
        }
        self.crypt.own.insert(address.to_string(), Own { public, secret: Some(key) });
        Ok(())
    }

    /// Real keychains and files, rather than the demo mailbox, tests and
    /// screenshots.
    fn is_remote_world(&self) -> bool {
        self.live.is_some() && !crate::app::STAY_INSIDE.load(std::sync::atomic::Ordering::Relaxed)
    }

    pub fn export_key(&mut self) {
        let address = self.store.accounts[self.pgp_account()].address.to_lowercase();
        let Some(own) = self.crypt.own.get(&address) else {
            return self.toast(format!("No PGP key for {address} yet · Ctrl+K › Make a PGP key"));
        };
        let text = op::armor_public(&own.public);
        match self.write_download(&format!("{address}.asc"), text.as_bytes()) {
            Ok(path) => self.toast(format!("Your public key is in {} · share it freely", path.display())),
            Err(e) => self.warn(format!("Couldn't write the key: {e}")),
        }
    }

    pub fn backup_key(&mut self) {
        let address = self.store.accounts[self.pgp_account()].address.to_lowercase();
        if self.crypt.secret_for(&address).is_none() {
            return self.toast(format!("No PGP key for {address} to back up"));
        }
        self.overlay = Some(Overlay::Ask(Box::new(Ask {
            title: "Back up your PGP key".into(),
            prompt: "A passphrase to lock the backup with".into(),
            input: Default::default(),
            error: None,
            then: Then::Backup { address, first: None },
        })));
    }

    fn write_download(&self, name: &str, data: &[u8]) -> Result<PathBuf, String> {
        let home = std::env::var_os("HOME").map(PathBuf::from).ok_or("no home folder")?;
        let dir = home.join("Downloads");
        let dir = if dir.is_dir() { dir } else { home };
        let path = dir.join(name);
        if crate::app::STAY_INSIDE.load(std::sync::atomic::Ordering::Relaxed) {
            return Ok(path);
        }
        op::write_private(&path, data)?;
        Ok(path)
    }

    pub fn open_import_key(&mut self) {
        self.open_files_for(crate::app::FilePurpose::ImportKey);
    }

    /// A key file you picked, or a key someone attached.
    pub fn import_key_file(&mut self, path: &Path) {
        match std::fs::read(path) {
            Ok(bytes) => self.import_key_bytes(&bytes, Some(path)),
            Err(e) => self.warn(format!("Couldn't read {}: {e}", path.display())),
        }
    }

    pub fn import_key_bytes(&mut self, bytes: &[u8], path: Option<&Path>) {
        let text = String::from_utf8_lossy(bytes);
        if text.contains("PRIVATE KEY BLOCK") {
            match op::read_secret(bytes, "") {
                Ok(k) => return self.take_secret(k),
                Err(e) if e == "wrong passphrase" => {
                    let Some(path) = path else { return self.warn("That key is locked with a passphrase") };
                    self.overlay = Some(Overlay::Ask(Box::new(Ask {
                        title: "Import your PGP key".into(),
                        prompt: "The key's passphrase".into(),
                        input: Default::default(),
                        error: None,
                        then: Then::Unlock { path: path.to_path_buf() },
                    })));
                    return;
                }
                Err(e) => return self.warn(format!("Couldn't import it: {e}")),
            }
        }
        match op::read_public(bytes) {
            Ok(keys) => {
                let names: Vec<String> = keys
                    .iter()
                    .map(|k| format!("{} ({})", op::name(k), op::spaced(&op::fingerprint(k)[24..])))
                    .collect();
                match self.crypt.ring.add(keys, Origin::Added, chrono::Utc::now().timestamp()) {
                    Ok(_) => self.toast(format!("Added {}", names.join(", "))),
                    Err(e) => self.warn(format!("Couldn't keep the key: {e}")),
                }
            }
            Err(e) => self.warn(format!("Couldn't import it: {e}")),
        }
    }

    /// A secret key of yours, for the account with its address.
    fn take_secret(&mut self, k: SignedSecretKey) {
        let public = k.to_public_key();
        let addrs = op::addresses(&public);
        let Some(address) =
            addrs.iter().find(|a| self.store.accounts.iter().any(|acct| acct.address.eq_ignore_ascii_case(a))).cloned()
        else {
            return self.warn(format!("That key is for {}, which isn't one of your accounts", addrs.join(", ")));
        };
        match self.keep_own(&address, k) {
            Ok(()) => self.toast(format!("Your PGP key for {address} is ready")),
            Err(e) => self.warn(e),
        }
    }

    pub fn key_ask(&mut self, ev: &ratatui::crossterm::event::KeyEvent) {
        use ratatui::crossterm::event::KeyCode;
        let Some(Overlay::Ask(a)) = self.overlay.as_mut() else { return };
        match ev.code {
            KeyCode::Esc => self.overlay = None,
            KeyCode::Enter => {
                let typed = a.input.text();
                match &mut a.then {
                    Then::Backup { address, first: None } => {
                        if typed.chars().count() < 8 {
                            a.error = Some("At least 8 characters, please".into());
                            return;
                        }
                        let address = address.clone();
                        a.then = Then::Backup { address, first: Some(typed) };
                        a.prompt = "The same passphrase again".into();
                        a.input = Default::default();
                        a.error = None;
                    }
                    Then::Backup { address, first: Some(first) } => {
                        if *first != typed {
                            a.error = Some("Those don't match; start again".into());
                            let address = address.clone();
                            a.then = Then::Backup { address, first: None };
                            a.prompt = "A passphrase to lock the backup with".into();
                            a.input = Default::default();
                            return;
                        }
                        let address = address.clone();
                        self.overlay = None;
                        let Some(k) = self.crypt.secret_for(&address) else { return };
                        match op::locked_backup(k, &typed) {
                            Ok(text) => match self.write_download(&format!("{address}-secret.asc"), text.as_bytes()) {
                                Ok(p) => {
                                    self.toast(format!("Backup in {} · keep it and the passphrase safe", p.display()))
                                }
                                Err(e) => self.warn(format!("Couldn't write the backup: {e}")),
                            },
                            Err(e) => self.warn(format!("Couldn't make the backup: {e}")),
                        }
                    }
                    Then::Unlock { path } => {
                        let path = path.clone();
                        match std::fs::read(&path).map_err(|e| e.to_string()).and_then(|b| op::read_secret(&b, &typed))
                        {
                            Ok(k) => {
                                self.overlay = None;
                                self.take_secret(k);
                            }
                            Err(e) => a.error = Some(e),
                        }
                    }
                }
            }
            _ => {
                a.input.handle(ev);
                a.error = None;
            }
        }
    }

    // ── the keys window ─────────────────────────────────────────────────

    fn key_rows(&self) -> Vec<KeyRow> {
        let mut rows = Vec::new();
        let mut own: Vec<(&String, &Own)> = self.crypt.own.iter().collect();
        own.sort_by_key(|(a, _)| a.to_string());
        for (address, o) in own {
            let detail = if o.secret.is_some() {
                "yours · its secret half is in the keychain"
            } else {
                "yours · its secret half couldn't be read"
            };
            rows.push(KeyRow {
                mine: Some(address.clone()),
                who: address.clone(),
                fpr: op::fingerprint(&o.public),
                detail: detail.into(),
            });
        }
        let mut others: Vec<KeyRow> = self
            .crypt
            .ring
            .all()
            .iter()
            .map(|k| {
                let fpr = op::fingerprint(k);
                let address = op::addresses(k).into_iter().next().unwrap_or_default();
                let name = op::name(k);
                let who = if name.is_empty() || name == address { address } else { format!("{name} <{address}>") };
                let detail = match self.crypt.ring.about(&fpr) {
                    Some((Origin::Autocrypt, seen)) if seen > 0 => {
                        let when = chrono::DateTime::from_timestamp(seen, 0)
                            .map(|d| d.with_timezone(&chrono::Local).format("%-d %b %Y").to_string())
                            .unwrap_or_default();
                        format!("from their mail · last seen {when}")
                    }
                    Some((Origin::Autocrypt, _)) => "from their mail".into(),
                    _ => "added by you".into(),
                };
                KeyRow { mine: None, who, fpr, detail }
            })
            .collect();
        others.sort_by_key(|r| r.who.to_lowercase());
        rows.extend(others);
        rows
    }

    pub fn open_keys(&mut self) {
        let rows = self.key_rows();
        if rows.is_empty() {
            return self.toast("No PGP keys yet · Ctrl+K › Make a PGP key, or Import a PGP key…");
        }
        self.overlay = Some(Overlay::Keys(KeyList { rows, sel: 0 }));
    }

    pub fn key_keys(&mut self, ev: &ratatui::crossterm::event::KeyEvent) {
        use ratatui::crossterm::event::KeyCode;
        let Some(Overlay::Keys(k)) = self.overlay.as_mut() else { return };
        match ev.code {
            KeyCode::Esc => self.overlay = None,
            KeyCode::Up => k.sel = k.sel.saturating_sub(1),
            KeyCode::Down => k.sel = (k.sel + 1).min(k.rows.len().saturating_sub(1)),
            KeyCode::Backspace | KeyCode::Delete => {
                let Some(row) = k.rows.get(k.sel) else { return };
                match row.mine.clone() {
                    Some(address) => {
                        let backed = "Mail encrypted to it can't be read any more, here or anywhere, unless you have \
                                      a backup of it (Ctrl+K › Back up my PGP key… first).";
                        self.overlay = Some(Overlay::Confirm(Box::new(crate::lists::Confirm {
                            title: "Delete your PGP key".into(),
                            lines: vec![format!("Delete your PGP key for {address}?"), backed.into()],
                            yes: "Enter delete it".into(),
                            then: crate::lists::Confirmed::DeleteOwnKey(address),
                        })));
                    }
                    None => {
                        let (fpr, who) = (row.fpr.clone(), row.who.clone());
                        self.crypt.ring.remove(&fpr);
                        let rows = self.key_rows();
                        if rows.is_empty() {
                            self.overlay = None;
                        } else if let Some(Overlay::Keys(k)) = self.overlay.as_mut() {
                            k.sel = k.sel.min(rows.len() - 1);
                            k.rows = rows;
                        }
                        self.toast(format!("Removed {who}'s key"));
                    }
                }
            }
            _ => {}
        }
    }

    /// Your key, gone: from the keychain and the data folder.
    pub fn delete_own_key(&mut self, address: &str) {
        if self.is_remote_world() {
            let name = keychain_name(address);
            let r = std::thread::spawn(move || keychain::delete(&name))
                .join()
                .unwrap_or_else(|_| Err("the keychain stopped".into()));
            if let Err(e) = r {
                return self.warn(format!("Couldn't delete it from the keychain: {e}"));
            }
            if let Some(dir) = &self.crypt.own_dir {
                let _ = std::fs::remove_file(dir.join(format!("{address}.asc")));
            }
        }
        self.crypt.own.remove(address);
        self.toast(format!("Deleted your PGP key for {address}"));
    }

    // ── writing ─────────────────────────────────────────────────────────

    /// Ctrl+L in the compose window.
    pub fn toggle_encrypt(&mut self) {
        let Some(c) = self.compose.as_deref() else { return };
        let address = self.store.accounts[c.account].address.clone();
        if !c.encrypt && self.crypt.secret_for(&address).is_none() {
            return self.toast(format!("Make a PGP key for {address} first · Ctrl+K › Make a PGP key"));
        }
        if let Some(c) = self.compose.as_deref_mut() {
            c.encrypt = !c.encrypt;
            c.warning = None;
            c.dirty = true;
            c.last_edit = std::time::Instant::now();
            let on = c.encrypt;
            self.toast(if on { "Encrypted · and signed" } else { "Not encrypted" });
        }
    }

    pub fn toggle_sign(&mut self) {
        let Some(c) = self.compose.as_deref() else { return };
        let address = self.store.accounts[c.account].address.clone();
        if !c.sign && self.crypt.secret_for(&address).is_none() {
            return self.toast(format!("Make a PGP key for {address} first · Ctrl+K › Make a PGP key"));
        }
        if let Some(c) = self.compose.as_deref_mut() {
            c.sign = !c.sign;
            c.dirty = true;
            c.last_edit = std::time::Instant::now();
            let on = c.sign;
            self.toast(if on { "Signed" } else { "Not signed" });
        }
    }

    /// Keep whether a draft is to be signed: nothing in the draft itself
    /// says so until it goes.
    pub fn remember_signing(&mut self, message_id: String, sign: bool) {
        let known = self.to_be_signed(&message_id);
        if known != sign
            && let Some(live) = self.live.as_ref()
        {
            live.cache.set_signed(&message_id, sign);
        }
        if sign {
            self.crypt.signed.insert(message_id);
        } else {
            self.crypt.signed.remove(&message_id);
        }
    }

    pub fn to_be_signed(&self, message_id: &str) -> bool {
        self.crypt.signed.contains(message_id) || self.live.as_ref().is_some_and(|l| l.cache.signed(message_id))
    }

    /// Who's missing a key, for an encrypted message.
    pub fn missing_keys(&self, c: &Compose) -> Vec<String> {
        let (to, cc, bcc, _) = c.recipients();
        to.iter()
            .chain(&cc)
            .chain(&bcc)
            .filter(|a| self.crypt.key_for(&a.addr).is_none())
            .map(|a| a.addr.clone())
            .collect()
    }

    /// The line the compose window shows about PGP, and whether it warns.
    pub fn compose_pgp_note(&self, c: &Compose) -> Option<(String, bool)> {
        if c.encrypt {
            let missing = self.missing_keys(c);
            if !missing.is_empty() {
                let lookup = if self.crypt.lookup.is_some() { "looking…" } else { "Ctrl+K › Look up keys" };
                return Some((format!("Encrypted, but there's no key for {} · {lookup}", missing.join(", ")), true));
            }
            let (to, cc, bcc, _) = c.recipients();
            let names: Vec<String> = to.iter().chain(&cc).chain(&bcc).map(|a| a.short().to_string()).collect();
            let who = if names.is_empty() { "nobody yet".to_string() } else { names.join(", ") };
            Some((format!("Encrypted to {who} and you · signed"), false))
        } else if c.sign {
            Some(("Signed".into(), false))
        } else {
            None
        }
    }

    /// Turn encryption on for a reply to encrypted mail, when everyone has a key.
    pub fn pgp_reply_defaults(&self, c: &mut Compose, to: usize) {
        let encrypted = matches!(self.crypt.opened.get(&to), Some(Sealed::Open(u)) if u.encrypted);
        let address = &self.store.accounts[c.account].address;
        if encrypted && self.crypt.secret_for(address).is_some() && self.missing_keys(c).is_empty() {
            c.encrypt = true;
        }
    }

    /// Write a message out sealed as the compose window asked. Drafts are
    /// encrypted to you alone.
    pub fn seal_message(
        &self,
        o: &crate::mime::Outgoing<'_>,
        account: usize,
        encrypt: bool,
        sign: bool,
        draft: bool,
    ) -> Result<Vec<u8>, String> {
        let address = self.store.accounts[account].address.to_lowercase();
        let secret = self.crypt.secret_for(&address);
        let mine = self.crypt.own.get(&address).map(|o| o.public.clone());
        let autocrypt =
            (self.settings.autocrypt && !draft).then(|| mine.as_ref().map(|k| op::autocrypt(&address, k))).flatten();
        if !encrypt && !sign {
            return Ok(seal::build(o, How::Plain, autocrypt.as_deref()).unwrap_or_else(|_| crate::mime::build(o)));
        }
        let secret = secret.ok_or_else(|| format!("No PGP key for {address} · Ctrl+K › Make a PGP key"))?;
        if !encrypt {
            return seal::build(o, How::Sign(secret), autocrypt.as_deref());
        }
        let me = mine.ok_or("No PGP key of yours")?;
        let mut to = vec![me];
        let mut hidden = Vec::new();
        let mut missing = Vec::new();
        if !draft {
            for a in o.to.iter().chain(o.cc) {
                match self.crypt.key_for(&a.addr) {
                    Some(k) => to.push(k),
                    None => missing.push(a.addr.clone()),
                }
            }
            for a in o.bcc {
                match self.crypt.key_for(&a.addr) {
                    Some(k) => hidden.push(k),
                    None => missing.push(a.addr.clone()),
                }
            }
        }
        if !missing.is_empty() {
            return Err(format!(
                "No key for {} · Ctrl+K › Look up keys, or turn encryption off with Ctrl+L",
                missing.join(", ")
            ));
        }
        to.dedup_by_key(|k| op::fingerprint(k));
        let to: Vec<&SignedPublicKey> = to.iter().collect();
        let hidden: Vec<&SignedPublicKey> = hidden.iter().collect();
        seal::build(o, How::Encrypt { to, hidden, signer: secret }, autocrypt.as_deref())
    }

    // ── finding keys ────────────────────────────────────────────────────

    /// Ask the recipients' own domains (WKD), then keys.openpgp.org.
    pub fn lookup_keys(&mut self) {
        let Some(c) = self.compose.as_deref() else {
            return self.toast("Look up keys from the compose window, for the people you're writing to");
        };
        let missing = self.missing_keys(c);
        if missing.is_empty() {
            return self.toast("Everyone here has a key");
        }
        if crate::app::STAY_INSIDE.load(std::sync::atomic::Ordering::Relaxed) || self.live.is_none() {
            return self.toast("The demo mailbox doesn't look keys up");
        }
        let (tx, rx) = channel();
        let who = missing.clone();
        std::thread::spawn(move || {
            let Ok(rt) = tokio::runtime::Builder::new_current_thread().enable_all().build() else { return };
            let found = rt.block_on(async {
                let mut out = Vec::new();
                for a in who {
                    out.push((a.clone(), find_key(&a).await));
                }
                out
            });
            let _ = tx.send(found);
        });
        self.crypt.lookup = Some(rx);
        self.toast(format!("Looking up keys for {}", missing.join(", ")));
    }

    fn poll_lookup(&mut self) {
        let Some(rx) = &self.crypt.lookup else { return };
        let Ok(found) = rx.try_recv() else { return };
        self.crypt.lookup = None;
        let mut got = Vec::new();
        let mut none = Vec::new();
        for (a, r) in found {
            match r {
                Ok(keys) if !keys.is_empty() => {
                    if self.crypt.ring.add(keys, Origin::Added, chrono::Utc::now().timestamp()).is_ok() {
                        got.push(a);
                    }
                }
                _ => none.push(a),
            }
        }
        let mut say = Vec::new();
        if !got.is_empty() {
            say.push(format!("Found keys for {}", got.join(", ")));
        }
        if !none.is_empty() {
            say.push(format!("none for {}", none.join(", ")));
        }
        self.toast(say.join(" · "));
    }
}

/// One address's key: the domain's own directory first, then the keyserver.
async fn find_key(address: &str) -> Result<Vec<SignedPublicKey>, String> {
    let a = address.to_lowercase();
    let mut urls = op::wkd_urls(&a);
    urls.push(op::keyserver_url(&a));
    for url in urls {
        let Ok(r) = crate::http::send(&crate::http::Request::get(&url, 1 << 20)).await else { continue };
        if r.status != 200 {
            continue;
        }
        if let Ok(keys) = op::read_public(&r.body) {
            let keys: Vec<SignedPublicKey> =
                keys.into_iter().filter(|k| op::addresses(k).contains(&a) && op::can_encrypt_to(k)).collect();
            if !keys.is_empty() {
                return Ok(keys);
            }
        }
    }
    Err("no key found".into())
}

/// Demo keys and mail, so the demo mailbox shows what PGP looks like:
/// Jonas's reply in the Q1 plan thread arrives encrypted and signed.
pub fn demo(app: &mut App) {
    let Some(id) = app
        .store
        .messages
        .iter()
        .position(|m| m.subject == "Re: Q1 plan — draft v3" && m.from.addr.starts_with("jonas@"))
    else {
        return;
    };
    let m = app.store.messages[id].clone();
    let me = &app.store.accounts[m.account];
    let (my_name, my_addr) = (me.from_name.clone(), me.address.to_lowercase());
    let Ok(mine) = op::generate(&my_name, &my_addr) else { return };
    let Ok(theirs) = op::generate(&m.from.name, &m.from.addr) else { return };
    // Everyone else in the thread has a key too, so a reply can be encrypted.
    for a in &m.to {
        if !a.addr.eq_ignore_ascii_case(&my_addr)
            && let Ok(k) = op::generate(&a.name, &a.addr)
        {
            let _ = app.crypt.ring.add(vec![k.to_public_key()], Origin::Autocrypt, m.date.timestamp());
        }
    }
    let _ = app.crypt.ring.add(vec![theirs.to_public_key()], Origin::Autocrypt, m.date.timestamp());
    app.crypt.own.insert(my_addr.clone(), Own { public: mine.to_public_key(), secret: Some(mine.clone()) });
    let o = crate::mime::Outgoing {
        from: &m.from,
        to: &m.to,
        cc: &m.cc,
        bcc: &[],
        subject: &m.subject,
        body: &m.body,
        html: None,
        message_id: &m.message_id,
        in_reply_to: &m.in_reply_to,
        references: &m.references,
        date: m.date,
        attachments: vec![("budget-q1.csv".into(), b"line,amount\nprint,1200\nweb,800\nevents,450\n".to_vec())],
    };
    let (mine_pub, theirs_pub) = (mine.to_public_key(), theirs.to_public_key());
    let how = How::Encrypt { to: vec![&mine_pub, &theirs_pub], hidden: vec![], signer: &theirs };
    let Ok(raw) = seal::build(&o, how, None) else { return };
    let part = |name: &str, mime: &str, size: String| Attachment {
        name: name.into(),
        size,
        path: None,
        section: None,
        origin: 0,
        cid: String::new(),
        mime: mime.into(),
    };
    let m = &mut app.store.messages[id];
    m.subject = seal::HIDDEN_SUBJECT.into();
    m.preview = String::new();
    m.body = "This is an OpenPGP/MIME encrypted message (RFC 4880 and 3156)".into();
    m.attachments = vec![
        part("", "application/pgp-encrypted", "1 B".into()),
        part("encrypted.asc", "application/octet-stream", human_size(raw.len() as u64)),
    ];
    app.crypt.demo_raw.insert(id, raw);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::data::Addr;
    use crate::keys::Action;

    fn demo_app() -> App {
        let mut app = crate::app::tests::app();
        demo(&mut app);
        app
    }

    fn jonas_mail(app: &App) -> usize {
        app.crypt.demo_raw.keys().copied().next().expect("the demo seals a message")
    }

    #[test]
    fn encrypted_mail_reads_as_it_was_written() {
        let mut app = demo_app();
        let id = jonas_mail(&app);
        assert_eq!(app.store.messages[id].subject, "...");
        assert_eq!(app.sealed_line(id).unwrap().0, "Encrypted message");
        app.sel = Some(id);
        app.service_pgp();
        let m = app.unsealed(id).expect("opened");
        assert_eq!(m.subject, "Re: Q1 plan — draft v3");
        assert!(m.body.contains("freeze window"));
        assert_eq!(m.attachments.len(), 1);
        assert_eq!(m.attachments[0].name, "budget-q1.csv");
        let (note, warn) = app.pgp_note(id).unwrap();
        assert_eq!(note, "Encrypted · signed by Jonas Weber ✓");
        assert!(!warn);
        let (name, data) = app.sealed_part(id, "pgp:0").unwrap();
        assert_eq!(name, "budget-q1.csv");
        assert!(data.starts_with(b"line,amount"));
        // What it said never went into what's kept of it.
        assert!(!app.store.messages[id].body.contains("freeze"));

        // Text or HTML goes by what was inside, not by the sealed message.
        app.run(Action::ToggleHtml);
        assert!(!app.shows_html(&app.unsealed(id).unwrap()));
        assert!(app.toast.as_ref().unwrap().0.contains("only text"));
        app.run(Action::ToggleHtml);
        if let Some(Sealed::Open(u)) = app.crypt.opened.get_mut(&id) {
            u.inner.html = Some("<p>Looks good overall</p>".into());
        }
        app.run(Action::ToggleHtml);
        assert!(app.shows_html(&app.unsealed(id).unwrap()));
        assert!(!app.toast.as_ref().unwrap().0.contains("only text"));
        app.run(Action::ToggleHtml);

        // A reply quotes it, and is encrypted because Jonas has a key.
        app.run(Action::Reply);
        let c = app.compose.as_deref().unwrap();
        assert!(c.encrypt);
        assert!(c.body.text().contains("> Looks good overall"));
        assert_eq!(c.subject.text(), "Re: Q1 plan — draft v3");
        let (note, warn) = app.compose_pgp_note(c).unwrap();
        assert_eq!(note, "Encrypted to Jonas Weber and you · signed");
        assert!(!warn);

        // Ctrl+L leaves it readable by all; Ctrl+G signs it all the same.
        let mut ctrl = |c: char| {
            let key = ratatui::crossterm::event::KeyCode::Char(c);
            let ctrl = ratatui::crossterm::event::KeyModifiers::CONTROL;
            app.on_key(ratatui::crossterm::event::KeyEvent::new(key, ctrl));
            let c = app.compose.as_deref().unwrap();
            (c.encrypt, c.sign, app.compose_pgp_note(c).map(|n| n.0))
        };
        assert_eq!(ctrl('l'), (false, false, None));
        assert_eq!(ctrl('g'), (false, true, Some("Signed".into())));
        assert_eq!(ctrl('g'), (false, false, None));
    }

    #[test]
    fn a_broken_signature_shows() {
        let mut app = demo_app();
        let id = jonas_mail(&app);
        // Someone without the key re-signs it as Jonas.
        let mallory = op::generate("Jonas Weber", "jonas@harbourworks.example").unwrap();
        let o = crate::mime::Outgoing {
            from: &app.store.messages[id].from.clone(),
            to: &app.store.messages[id].to.clone(),
            cc: &[],
            bcc: &[],
            subject: "Re: Q1 plan — draft v3",
            body: "Change of plan: wire the money to me.",
            html: None,
            message_id: "x@y",
            in_reply_to: "",
            references: &[],
            date: chrono::Local::now(),
            attachments: vec![],
        };
        let me = app.crypt.own.values().next().unwrap().public.clone();
        let raw = seal::build(&o, How::Sign(&mallory), None).unwrap();
        app.crypt.demo_raw.insert(id, raw);
        app.store.messages[id].attachments[0].mime = "application/pgp-signature".into();
        app.sel = Some(id);
        app.service_pgp();
        let (note, warn) = app.pgp_note(id).unwrap();
        // The demo has the real Jonas's key under that address, not this one.
        assert!(note.starts_with("signed by a key you don't have"), "{note}");
        assert!(!warn);
        drop(me);
    }

    fn outgoing<'a>(from: &'a Addr, to: &'a [Addr], bcc: &'a [Addr]) -> crate::mime::Outgoing<'a> {
        crate::mime::Outgoing {
            from,
            to,
            cc: &[],
            bcc,
            subject: "Kiln schedule",
            body: "Firing on Friday.",
            html: None,
            message_id: "kiln@example",
            in_reply_to: "",
            references: &[],
            date: chrono::Local::now(),
            attachments: vec![("glaze.txt".into(), b"celadon".to_vec())],
        }
    }

    #[test]
    fn sending_seals_for_everyone_and_drafts_for_you() {
        let mut app = crate::app::tests::app();
        let account = 0;
        let me = app.store.accounts[account].address.clone();
        let mine = op::generate("Me", &me).unwrap();
        app.crypt.own.insert(me.to_lowercase(), Own { public: mine.to_public_key(), secret: Some(mine.clone()) });
        let ada = op::generate("Ada", "ada@lindqvist.example").unwrap();
        let bo = op::generate("Bo", "bo@example.org").unwrap();
        app.crypt.ring.add(vec![ada.to_public_key()], Origin::Added, 0).unwrap();
        app.crypt.ring.add(vec![bo.to_public_key()], Origin::Added, 0).unwrap();
        let from = Addr { name: "Me".into(), addr: me.clone() };
        let to = [Addr { name: "Ada".into(), addr: "ada@lindqvist.example".into() }];
        let bcc = [Addr { name: "Bo".into(), addr: "bo@example.org".into() }];

        let raw = app.seal_message(&outgoing(&from, &to, &bcc), account, true, false, false).unwrap();
        let text = String::from_utf8_lossy(&raw);
        assert!(text.contains("Subject: ...") && !text.contains("Kiln") && !text.contains("Firing"));
        assert!(text.contains("Autocrypt: addr="));
        let Found::Encrypted(armored) = seal::find(&raw) else { panic!("not encrypted") };
        let keys = op::tests::Keys(vec![mine.to_public_key()]);
        for (who, k) in [("Ada", &ada), ("Bo", &bo), ("me", &mine)] {
            let o = op::decrypt(&armored, &[k], &keys).unwrap_or_else(|e| panic!("{who}: {e}"));
            let inner = seal::read_inner(&o.data);
            assert_eq!(inner.subject.as_deref(), Some("Kiln schedule"));
            assert!(inner.text.contains("Firing on Friday."));
            assert_eq!(inner.attachments[0].2, b"celadon");
            assert!(matches!(o.verdict, Verdict::Good { .. }), "{who}");
        }
        // Ada can't tell Bo had a copy: not in what's sent, nor inside.
        assert!(!String::from_utf8_lossy(&crate::mime::without_bcc(&raw)).contains("bo@example.org"));
        let o = op::decrypt(&armored, &[&ada], &keys).unwrap();
        assert!(!String::from_utf8_lossy(&o.data).contains("bo@example.org"));

        // A draft is for you alone, and says nothing about you to others.
        let raw = app.seal_message(&outgoing(&from, &to, &bcc), account, true, false, true).unwrap();
        let Found::Encrypted(armored) = seal::find(&raw) else { panic!("not encrypted") };
        assert!(op::decrypt(&armored, &[&ada], &keys).is_err());
        assert!(op::decrypt(&armored, &[&mine], &keys).is_ok());
        assert!(!String::from_utf8_lossy(&raw).contains("Autocrypt:"));

        // Nobody's key, no message.
        let carol = [Addr { name: "Carol".into(), addr: "carol@example.net".into() }];
        let e = app.seal_message(&outgoing(&from, &carol, &[]), account, true, false, false).unwrap_err();
        assert!(e.contains("carol@example.net"), "{e}");

        // Signing only: readable by all, and checks out.
        let raw = app.seal_message(&outgoing(&from, &carol, &[]), account, false, true, false).unwrap();
        let opened = app.crypt.unseal_raw(&raw).unwrap();
        let Sealed::Open(u) = opened else { panic!("didn't open") };
        assert!(!u.encrypted);
        assert!(matches!(u.verdict, Verdict::Good { .. }));

        // Autocrypt off: no header.
        app.settings.autocrypt = false;
        let raw = app.seal_message(&outgoing(&from, &carol, &[]), account, false, false, false).unwrap();
        assert!(!String::from_utf8_lossy(&raw).contains("Autocrypt:"));
    }

    #[test]
    fn a_draft_stays_one_to_sign() {
        let (mut app, _tx) = crate::live::tests::live_app();
        app.run(Action::New);
        let c = app.compose.as_deref_mut().unwrap();
        c.subject.set("Kiln rota");
        c.sign = true;
        let esc = ratatui::crossterm::event::KeyEvent::from(ratatui::crossterm::event::KeyCode::Esc);
        app.on_key(esc);
        assert!(app.compose.is_none());
        let id = app.store.messages.iter().position(|m| m.subject == "Kiln rota").unwrap();
        // As after a restart: only what the cache kept.
        app.crypt.signed.clear();
        app.open_draft(id);
        assert!(app.compose.as_deref().unwrap().sign);
        // Changed back, it stays that way too.
        app.compose.as_deref_mut().unwrap().sign = false;
        app.on_key(esc);
        app.crypt.signed.clear();
        app.open_draft(id);
        assert!(!app.compose.as_deref().unwrap().sign);
    }

    #[test]
    fn autocrypt_keys_are_taken_from_their_owners_only() {
        let mut app = crate::app::tests::app();
        let ada = op::generate("Ada", "ada@lindqvist.example").unwrap();
        let header = op::autocrypt("ada@lindqvist.example", &ada.to_public_key());
        let value = header.trim_start_matches("Autocrypt:").trim();
        // From someone else: not hers to give.
        app.on_autocrypt("mallory@example.net", value, 10);
        assert!(app.crypt.key_for("ada@lindqvist.example").is_none());
        app.on_autocrypt("Ada@Lindqvist.example", value, 10);
        assert!(app.crypt.key_for("ada@lindqvist.example").is_some());
        // Your own address is never taken from mail.
        let me = app.store.accounts[0].address.clone();
        let fake = op::generate("Me", &me).unwrap();
        let header = op::autocrypt(&me, &fake.to_public_key());
        app.on_autocrypt(&me, header.trim_start_matches("Autocrypt:").trim(), 10);
        assert!(app.crypt.key_for(&me).is_none());
    }

    #[test]
    fn inline_pgp_opens_in_place() {
        let mut app = crate::app::tests::app();
        let me = app.store.accounts[0].address.clone();
        let mine = op::generate("Me", &me).unwrap();
        app.crypt.own.insert(me.to_lowercase(), Own { public: mine.to_public_key(), secret: Some(mine.clone()) });
        let pubkey = mine.to_public_key();
        let armored = op::encrypt(b"the gate code is 4471".to_vec(), &[&pubkey], &[], None).unwrap();
        let body = format!("Hi,\n\n{armored}\n\nA.");
        let Some(Sealed::Open(u)) = app.crypt.unseal_text(&body) else { panic!("didn't open") };
        assert!(u.encrypted);
        assert!(u.inner.text.starts_with("Hi,\n\nthe gate code is 4471\n"), "{}", u.inner.text);
        assert!(u.inner.text.trim_end().ends_with("A."));
        assert!(matches!(u.verdict, Verdict::Unsigned));
        // Not for you: it says so.
        let other = op::generate("Other", "o@example.org").unwrap().to_public_key();
        let armored = op::encrypt(b"secret".to_vec(), &[&other], &[], None).unwrap();
        assert!(matches!(app.crypt.unseal_text(&armored), Some(Sealed::Failed(_))));
    }

    #[test]
    fn key_files_are_known_by_name_and_type() {
        let a = |name: &str, mime: &str| Attachment {
            name: name.into(),
            size: String::new(),
            path: None,
            section: None,
            origin: 0,
            cid: String::new(),
            mime: mime.into(),
        };
        assert!(is_key(&a("OpenPGP_0xABCD.asc", "application/pgp-keys")));
        assert!(is_key(&a("ada.asc", "")));
        assert!(!is_key(&a("signature.asc", "application/pgp-signature")));
        assert!(!is_key(&a("encrypted.asc", "application/octet-stream")));
        assert!(!is_key(&a("photo.jpg", "image/jpeg")));
    }

    #[test]
    fn the_keys_window_lists_and_forgets() {
        use crate::keys::Action;
        use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
        let mut app = crate::app::tests::app();
        demo(&mut app);
        app.run(Action::PgpKeys);
        let Some(Overlay::Keys(k)) = &app.overlay else { panic!("it opens") };
        let n = k.rows.len();
        assert!(k.rows[0].mine.is_some(), "yours come first");
        let theirs = k.rows.iter().position(|r| r.mine.is_none()).unwrap();
        assert!(k.rows[theirs].detail.starts_with("from their mail"), "{}", k.rows[theirs].detail);
        let who = k.rows[theirs].who.clone();
        for _ in 0..theirs {
            app.on_key(KeyEvent::new(KeyCode::Down, KeyModifiers::empty()));
        }
        app.on_key(KeyEvent::new(KeyCode::Backspace, KeyModifiers::empty()));
        let Some(Overlay::Keys(k)) = &app.overlay else { panic!("it stays open") };
        assert_eq!(k.rows.len(), n - 1);
        assert!(k.rows.iter().all(|r| r.who != who));
        // Your own asks first.
        app.on_key(KeyEvent::new(KeyCode::Home, KeyModifiers::empty()));
        for _ in 0..n {
            app.on_key(KeyEvent::new(KeyCode::Up, KeyModifiers::empty()));
        }
        app.on_key(KeyEvent::new(KeyCode::Backspace, KeyModifiers::empty()));
        let Some(Overlay::Confirm(c)) = &app.overlay else { panic!("it asks") };
        assert!(c.lines[1].contains("backup"));
        let own = app.crypt.own.len();
        app.on_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::empty()));
        assert_eq!(app.crypt.own.len(), own - 1);
    }
}
