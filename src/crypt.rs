//! PGP in tuimail: your keys (secret halves in the system keychain),
//! other people's (in the data folder), opening mail as you read it, and
//! sealing it as you send. What a message said inside its encryption stays
//! in memory: never in the cache, never in the search index.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{Receiver, channel};

use ::pgp::composed::{SignedPublicKey, SignedSecretKey};
use ::pgp::types::KeyDetails;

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

/// When a key was made.
fn made(k: &SignedPublicKey) -> i64 {
    k.primary_key.created_at().as_secs() as i64
}

/// What a key of yours is called in Downloads: by its own number, as an
/// address can have several.
fn key_file(address: &str, fpr: &str, what: &str) -> String {
    format!("{address}-{}{what}.asc", &fpr[fpr.len().saturating_sub(8)..])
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
    /// Your keys, by address in lower case, each with at least one. The
    /// first is the one in use: it signs, your copies are encrypted to it,
    /// and it's the one other people get. They all open mail.
    pub own: HashMap<String, Vec<Own>>,
    /// Where your public keys are kept; None in memory only. `<address>.asc`
    /// is the one in use, and `<address>/<fingerprint>.asc` each of them.
    own_dir: Option<PathBuf>,
    /// Where their secret halves are.
    chain: Chain,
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

/// The system keychain, or what stands in for it in tests.
#[derive(Clone, Copy)]
struct Chain {
    get: fn(&str) -> Result<String, String>,
    set: fn(&str, &str) -> Result<(), String>,
    delete: fn(&str) -> Result<(), String>,
}

impl Chain {
    const SYSTEM: Chain = Chain { get: keychain::get, set: keychain::set, delete: keychain::delete };

    /// The secret half of the key with this fingerprint.
    fn secret(&self, address: &str, fpr: &str) -> Result<SignedSecretKey, String> {
        let read = |name: &str| {
            let k = (self.get)(name).and_then(|s| op::read_secret(s.as_bytes(), ""))?;
            if op::fingerprint(&k.primary_key) == fpr { Ok(k) } else { Err("the keychain has another one".to_string()) }
        };
        read(&entry(address, fpr))
            .or_else(|e| read(&only_entry(address)).map_err(|old| if absent(&e) { old } else { e }))
    }

    fn forget(&self, address: &str, fpr: &str) -> Result<(), String> {
        (self.delete)(&entry(address, fpr))?;
        let old = only_entry(address);
        match (self.get)(&old) {
            Ok(s) if op::read_secret(s.as_bytes(), "").is_ok_and(|k| op::fingerprint(&k.primary_key) == fpr) => {
                (self.delete)(&old)
            }
            Err(e) if !absent(&e) => Err(e),
            _ => Ok(()),
        }
    }
}

/// The keychain entry holding one of your secret keys. Each has its own, so
/// keeping one never costs you another.
fn entry(address: &str, fpr: &str) -> String {
    format!("{address} (PGP {fpr})")
}

/// Where versions before 0.2.2 kept the only key an address could have.
/// It's read from there still.
fn only_entry(address: &str) -> String {
    format!("{address} (PGP)")
}

/// Whether the keychain said it has no such entry, rather than that it
/// couldn't look.
fn absent(e: &str) -> bool {
    e.starts_with("no password saved")
}

/// Off the screen's thread: some keychains run a runtime of their own.
fn aside(f: impl FnOnce() -> Result<(), String> + Send + 'static) -> Result<(), String> {
    std::thread::spawn(f).join().unwrap_or_else(|_| Err("the keychain stopped".into()))
}

/// The end of a fingerprint, as keys are told apart on screen.
fn id(fpr: &str) -> String {
    op::spaced(&fpr[fpr.len().saturating_sub(16)..])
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
    /// One of yours that could be put in use instead of the one that is.
    pub spare: bool,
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
    /// A backup of this key of yours: first the passphrase, then again.
    Backup { address: String, fpr: String, first: Option<String> },
    /// A locked secret key in this file.
    Unlock { path: PathBuf },
}

impl Crypt {
    pub fn memory() -> Crypt {
        Crypt {
            ring: Keyring::memory(),
            own: HashMap::new(),
            own_dir: None,
            chain: Chain::SYSTEM,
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
        let files = |dir: &Path| -> Vec<(String, PathBuf)> {
            let entries = std::fs::read_dir(dir).into_iter().flatten().flatten();
            entries.map(|e| (e.file_name().to_string_lossy().into_owned(), e.path())).collect()
        };
        let read = |path: &Path| std::fs::read(path).ok().and_then(|b| op::read_public(&b).ok()).unwrap_or_default();
        let mut used = HashMap::new();
        for (name, path) in files(&own_dir) {
            let (address, found) = match name.strip_suffix(".asc") {
                Some(address) if path.is_file() => {
                    let found = read(&path);
                    if let Some(k) = found.first() {
                        used.insert(address.to_lowercase(), op::fingerprint(k));
                    }
                    (address, found)
                }
                _ => (name.as_str(), files(&path).iter().flat_map(|(_, p)| read(p)).collect()),
            };
            let keys = c.own.entry(address.to_lowercase()).or_default();
            for public in found {
                let fpr = op::fingerprint(&public);
                if keys.iter().all(|o| op::fingerprint(&o.public) != fpr) {
                    keys.push(Own { public, secret: None });
                }
            }
        }
        c.own.retain(|_, keys| !keys.is_empty());
        for (address, keys) in c.own.iter_mut() {
            // The one in use leads; the others go by age, newest first.
            keys.sort_by_key(|o| {
                let leads = used.get(address) == Some(&op::fingerprint(&o.public));
                (!leads, std::cmp::Reverse(made(&o.public)))
            });
        }
        c.own_dir = Some(own_dir);
        c
    }

    /// Read your secret keys from the keychain. Call before the terminal
    /// is taken over: a keychain may want to ask.
    pub fn unlock(&mut self) -> Vec<String> {
        let mut problems = Vec::new();
        for (address, own) in self.own.iter_mut().flat_map(|(a, keys)| keys.iter_mut().map(move |o| (a, o))) {
            let fpr = op::fingerprint(&own.public);
            match self.chain.secret(address, &fpr) {
                Ok(k) => own.secret = Some(k),
                Err(e) => problems.push(format!("{address}: couldn't read your PGP key {} ({e})", id(&fpr))),
            }
        }
        problems
    }

    /// The key in use for an address.
    fn in_use(&self, address: &str) -> Option<&Own> {
        self.own.get(&address.to_lowercase())?.first()
    }

    fn find(&self, address: &str, fpr: &str) -> Option<usize> {
        self.own.get(address)?.iter().position(|o| op::fingerprint(&o.public) == fpr)
    }

    /// The file of the key in use, and of any one of an address's keys.
    fn files(&self, address: &str, fpr: &str) -> Result<(PathBuf, PathBuf), String> {
        let dir = self.own_dir.as_ref().ok_or("there's no data folder")?;
        let each = dir.join(address);
        std::fs::create_dir_all(&each).map_err(|e| e.to_string())?;
        Ok((dir.join(format!("{address}.asc")), each.join(format!("{fpr}.asc"))))
    }

    /// Take in a secret key of yours: the secret half to the keychain, the
    /// public half beside the other keys, if this is `real`. An address's
    /// first key is the one in use; another joins it and takes no one's
    /// place.
    fn keep(&mut self, address: &str, key: SignedSecretKey, real: bool) -> Result<(), String> {
        let public = key.to_public_key();
        let fpr = op::fingerprint(&public);
        let at = self.find(address, &fpr);
        if real {
            let (chain, name, armored) = (self.chain, entry(address, &fpr), op::armor_secret(&key));
            aside(move || (chain.set)(&name, &armored))
                .map_err(|e| format!("Couldn't keep the key in the keychain: {e}"))?;
            let (used, each) = self.files(address, &fpr)?;
            let armored = op::armor_public(&public);
            op::write_private(&each, armored.as_bytes())?;
            if at == Some(0) || !self.own.contains_key(address) {
                op::write_private(&used, armored.as_bytes())?;
            }
        }
        let own = Own { public, secret: Some(key) };
        let keys = self.own.entry(address.to_string()).or_default();
        match at {
            Some(i) => keys[i] = own,
            None => keys.push(own),
        }
        // What couldn't be opened before might be now.
        self.opened.retain(|_, s| !matches!(s, Sealed::Failed(_)));
        Ok(())
    }

    /// Sign with this one of an address's keys from now on.
    fn put_in_use(&mut self, address: &str, fpr: &str, real: bool) -> Result<(), String> {
        let at = self.find(address, fpr).ok_or("that key is gone")?;
        let keys = &self.own[address];
        if real && at > 0 {
            // One from before 0.2.2 has no file but that of the key in use.
            let (used, each) = self.files(address, &op::fingerprint(&keys[0].public))?;
            op::write_private(&each, op::armor_public(&keys[0].public).as_bytes())?;
            op::write_private(&used, op::armor_public(&keys[at].public).as_bytes())?;
        }
        if let Some(keys) = self.own.get_mut(address) {
            keys[..=at].rotate_right(1);
        }
        Ok(())
    }

    /// The key to use if this one goes: the next that can sign.
    fn heir(&self, address: &str, fpr: &str) -> Option<String> {
        let keys = self.own.get(address)?;
        if op::fingerprint(&keys[0].public) != fpr {
            return None;
        }
        let next = keys[1..].iter().find(|o| o.secret.is_some()).or(keys.get(1))?;
        Some(op::fingerprint(&next.public))
    }

    /// One of your keys, gone for good: from the keychain and the data folder.
    fn discard(&mut self, address: &str, fpr: &str, real: bool) -> Result<(), String> {
        if let Some(next) = self.heir(address, fpr) {
            self.put_in_use(address, &next, real)?;
        }
        let Some(at) = self.find(address, fpr) else { return Ok(()) };
        if real {
            let (chain, a, f) = (self.chain, address.to_string(), fpr.to_string());
            aside(move || chain.forget(&a, &f)).map_err(|e| format!("Couldn't delete it from the keychain: {e}"))?;
            let (used, each) = self.files(address, fpr)?;
            let _ = std::fs::remove_file(&each);
            if self.own[address].len() == 1 {
                let _ = std::fs::remove_file(used);
                let _ = each.parent().map(std::fs::remove_dir);
            }
        }
        if let Some(keys) = self.own.get_mut(address) {
            keys.remove(at);
            if keys.is_empty() {
                self.own.remove(address);
            }
        }
        Ok(())
    }

    fn own_publics(&self) -> Vec<SignedPublicKey> {
        let mut v: Vec<SignedPublicKey> = self.own.values().flatten().map(|o| o.public.clone()).collect();
        v.dedup_by_key(|k| op::fingerprint(k));
        v
    }

    fn secrets(&self) -> Vec<&SignedSecretKey> {
        self.own.values().flatten().filter_map(|o| o.secret.as_ref()).collect()
    }

    pub fn secret_for(&self, address: &str) -> Option<&SignedSecretKey> {
        self.in_use(address).and_then(|o| o.secret.as_ref())
    }

    /// A key to encrypt to: someone else's, or one of yours.
    pub fn key_for(&self, address: &str) -> Option<SignedPublicKey> {
        let a = address.to_lowercase();
        self.in_use(&a).map(|o| o.public.clone()).or_else(|| self.ring.for_address(&a).cloned())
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
        if self.crypt.own.contains_key(&from) || self.store.is_me(&from) {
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

    /// The address whose key is meant: the one you're writing from, or the
    /// account's. Keys belong to addresses, so an alias has its own.
    fn pgp_address(&self) -> String {
        let own = || self.store.accounts[self.pgp_account()].address.clone();
        self.compose.as_ref().map_or_else(own, |c| c.address(&self.store)).to_lowercase()
    }

    pub fn make_key(&mut self) {
        let address = self.pgp_address();
        if self.crypt.own.contains_key(&address) {
            self.toast(format!("You have a PGP key for {address} · Ctrl+K › Export my PGP key shares it"));
            return;
        }
        let name = self.store.accounts[self.pgp_account()].from(&address).name;
        let key = match op::generate(&name, &address) {
            Ok(k) => k,
            Err(e) => return self.warn(format!("Couldn't make a key: {e}")),
        };
        let fpr = op::fingerprint(&key.primary_key);
        if let Err(e) = self.crypt.keep(&address, key, self.is_remote_world()) {
            return self.warn(e);
        }
        self.toast(format!("Made a PGP key for {address} · {}", id(&fpr)));
    }

    /// Real keychains and files, rather than the demo mailbox, tests and
    /// screenshots.
    fn is_remote_world(&self) -> bool {
        self.live.is_some() && !crate::app::STAY_INSIDE.load(std::sync::atomic::Ordering::Relaxed)
    }

    pub fn export_key(&mut self) {
        let address = self.pgp_address();
        let Some(own) = self.crypt.in_use(&address) else {
            return self.toast(format!("No PGP key for {address} yet · Ctrl+K › Make a PGP key"));
        };
        let text = op::armor_public(&own.public);
        match self.write_download(&key_file(&address, &op::fingerprint(&own.public), ""), text.as_bytes()) {
            Ok(path) => self.toast(format!("Your public key is in {} · share it freely", path.display())),
            Err(e) => self.warn(format!("Couldn't write the key: {e}")),
        }
    }

    pub fn backup_key(&mut self) {
        let address = self.pgp_address();
        let Some(k) = self.crypt.secret_for(&address) else {
            return self.toast(format!("No PGP key for {address} to back up"));
        };
        let fpr = op::fingerprint(&k.primary_key);
        self.ask_backup(address, fpr);
    }

    fn ask_backup(&mut self, address: String, fpr: String) {
        self.overlay = Some(Overlay::Ask(Box::new(Ask {
            title: format!("Back up your PGP key {}", id(&fpr)),
            prompt: "A passphrase to lock the backup with".into(),
            input: Default::default(),
            error: None,
            then: Then::Backup { address, fpr, first: None },
        })));
    }

    fn write_download(&self, name: &str, data: &[u8]) -> Result<PathBuf, String> {
        let home = std::env::var_os("HOME").map(PathBuf::from).ok_or("no home folder")?;
        let dir = home.join("Downloads");
        let dir = if dir.is_dir() { dir } else { home };
        // Never over what's there: it may be the backup of another key.
        let path = crate::live::free_name(&dir, name);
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
        let Some(address) = addrs.iter().find(|a| self.store.is_me(a)).cloned() else {
            return self.warn(format!("That key is for {}, which isn't one of your accounts", addrs.join(", ")));
        };
        let fpr = op::fingerprint(&public);
        let had = self.crypt.find(&address, &fpr).is_some();
        if let Err(e) = self.crypt.keep(&address, k, self.is_remote_world()) {
            return self.warn(e);
        }
        if self.crypt.own[&address].len() == 1 {
            return self.toast(format!("Your PGP key for {address} is ready"));
        }
        // It joins the others: show them, to see which is in use.
        self.show_keys(&fpr);
        self.toast(if had { "You had that key already" } else { "Added to your PGP keys" });
    }

    pub fn key_ask(&mut self, ev: &ratatui::crossterm::event::KeyEvent) {
        use ratatui::crossterm::event::KeyCode;
        let Some(Overlay::Ask(a)) = self.overlay.as_mut() else { return };
        match ev.code {
            KeyCode::Esc => self.overlay = None,
            KeyCode::Enter => {
                let typed = a.input.text();
                match &mut a.then {
                    Then::Backup { address, fpr, first: None } => {
                        if typed.chars().count() < 8 {
                            a.error = Some("At least 8 characters, please".into());
                            return;
                        }
                        let (address, fpr) = (address.clone(), fpr.clone());
                        a.then = Then::Backup { address, fpr, first: Some(typed) };
                        a.prompt = "The same passphrase again".into();
                        a.input = Default::default();
                        a.error = None;
                    }
                    Then::Backup { address, fpr, first: Some(first) } => {
                        if *first != typed {
                            a.error = Some("Those don't match; start again".into());
                            let (address, fpr) = (address.clone(), fpr.clone());
                            a.then = Then::Backup { address, fpr, first: None };
                            a.prompt = "A passphrase to lock the backup with".into();
                            a.input = Default::default();
                            return;
                        }
                        let (address, fpr) = (address.clone(), fpr.clone());
                        self.overlay = None;
                        let at = self.crypt.find(&address, &fpr);
                        let Some(k) = at.and_then(|i| self.crypt.own[&address][i].secret.as_ref()) else { return };
                        match op::locked_backup(k, &typed) {
                            Ok(text) => {
                                match self.write_download(&key_file(&address, &fpr, "-secret"), text.as_bytes()) {
                                    Ok(p) => self
                                        .toast(format!("Backup in {} · keep it and the passphrase safe", p.display())),
                                    Err(e) => self.warn(format!("Couldn't write the backup: {e}")),
                                }
                            }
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
        let mut own: Vec<(&String, &Vec<Own>)> = self.crypt.own.iter().collect();
        own.sort_by_key(|(a, _)| a.to_string());
        for (address, n, o) in own.iter().flat_map(|(a, keys)| keys.iter().enumerate().map(move |(n, o)| (a, n, o))) {
            let what = match (n, self.crypt.own[*address].len()) {
                _ if o.secret.is_none() => "yours · its secret half couldn't be read",
                (0, 1) => "yours · its secret half is in the keychain",
                (0, _) => "yours, in use · it signs, and goes with your mail",
                _ => "yours · opens mail encrypted to it",
            };
            let made = chrono::DateTime::from_timestamp(made(&o.public), 0)
                .map(|d| d.with_timezone(&chrono::Local).format(" · made %-d %b %Y").to_string())
                .unwrap_or_default();
            rows.push(KeyRow {
                mine: Some(address.to_string()),
                who: address.to_string(),
                fpr: op::fingerprint(&o.public),
                detail: format!("{what}{made}"),
                spare: n > 0 && o.secret.is_some(),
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
                KeyRow { mine: None, who, fpr, detail, spare: false }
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

    /// The keys window as things are now, on this key if it's there.
    fn show_keys(&mut self, fpr: &str) {
        let was = if let Some(Overlay::Keys(k)) = &self.overlay { k.sel } else { 0 };
        let rows = self.key_rows();
        let sel = rows.iter().position(|r| r.fpr == fpr).unwrap_or(was.min(rows.len().saturating_sub(1)));
        self.overlay = (!rows.is_empty()).then_some(Overlay::Keys(KeyList { rows, sel }));
    }

    pub fn key_keys(&mut self, ev: &ratatui::crossterm::event::KeyEvent) {
        use ratatui::crossterm::event::KeyCode;
        let Some(Overlay::Keys(k)) = self.overlay.as_mut() else { return };
        match ev.code {
            KeyCode::Esc => self.overlay = None,
            KeyCode::Up => k.sel = k.sel.saturating_sub(1),
            KeyCode::Down => k.sel = (k.sel + 1).min(k.rows.len().saturating_sub(1)),
            KeyCode::Enter => {
                let Some(row) = k.rows.get(k.sel).filter(|r| r.spare) else { return };
                let (Some(address), fpr) = (row.mine.clone(), row.fpr.clone()) else { return };
                if let Err(e) = self.crypt.put_in_use(&address, &fpr, self.is_remote_world()) {
                    return self.warn(format!("Couldn't change to that key: {e}"));
                }
                self.show_keys(&fpr);
                self.toast(format!("{} signs for {address} from now on", id(&fpr)));
            }
            KeyCode::Char('s') if ev.modifiers.contains(ratatui::crossterm::event::KeyModifiers::CONTROL) => {
                let Some(row) = k.rows.get(k.sel) else { return };
                let (Some(address), fpr) = (row.mine.clone(), row.fpr.clone()) else { return };
                let at = self.crypt.find(&address, &fpr);
                if at.is_none_or(|i| self.crypt.own[&address][i].secret.is_none()) {
                    return self.warn("Its secret half couldn't be read, so there's nothing to back up");
                }
                self.ask_backup(address, fpr);
            }
            KeyCode::Backspace | KeyCode::Delete => {
                let Some(row) = k.rows.get(k.sel) else { return };
                let (fpr, who) = (row.fpr.clone(), row.who.clone());
                match row.mine.clone() {
                    Some(address) => {
                        let mut lines = vec![
                            format!("Delete your PGP key {} for {address}?", id(&fpr)),
                            "Mail encrypted to it can't be read any more, here or anywhere, unless you have a backup \
                             of it. Esc goes back, and Ctrl+S there makes one."
                                .into(),
                        ];
                        if let Some(next) = self.crypt.heir(&address, &fpr) {
                            lines.push(format!("{} signs from then on.", id(&next)));
                        }
                        self.overlay = Some(Overlay::Confirm(Box::new(crate::lists::Confirm {
                            title: "Delete your PGP key".into(),
                            lines,
                            yes: "Enter delete it".into(),
                            then: crate::lists::Confirmed::DeleteOwnKey(address, fpr),
                        })));
                    }
                    None => {
                        self.crypt.ring.remove(&fpr);
                        self.show_keys(&fpr);
                        self.toast(format!("Removed {who}'s key"));
                    }
                }
            }
            _ => {}
        }
    }

    pub fn delete_own_key(&mut self, address: &str, fpr: &str) {
        match self.crypt.discard(address, fpr, self.is_remote_world()) {
            Ok(()) => self.toast(format!("Deleted your PGP key {} for {address}", id(fpr))),
            Err(e) => self.warn(e),
        }
    }

    // ── writing ─────────────────────────────────────────────────────────

    /// Ctrl+L in the compose window.
    pub fn toggle_encrypt(&mut self) {
        let Some(c) = self.compose.as_deref() else { return };
        let address = c.address(&self.store);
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
        let address = c.address(&self.store);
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
        let address = c.address(&self.store);
        if encrypted && self.crypt.secret_for(&address).is_some() && self.missing_keys(c).is_empty() {
            c.encrypt = true;
        }
    }

    /// Write a message out sealed as the compose window asked. Drafts are
    /// encrypted to you alone.
    pub fn seal_message(
        &self,
        o: &crate::mime::Outgoing<'_>,
        encrypt: bool,
        sign: bool,
        draft: bool,
    ) -> Result<Vec<u8>, String> {
        let address = o.from.addr.to_lowercase();
        let secret = self.crypt.secret_for(&address);
        let mine = self.crypt.in_use(&address).map(|o| o.public.clone());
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
    app.crypt.own.insert(my_addr.clone(), vec![Own { public: mine.to_public_key(), secret: Some(mine.clone()) }]);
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

        // Encrypting signs as well, so signing is offered only without it.
        // Every key is in view, the last ones on the bottom edge.
        let keys = |app: &mut App, w: u16, want: &[&str]| {
            let screen = crate::ui::tests::render_text(app, w, 40);
            for k in want {
                assert!(screen.contains(k), "{k} at {w}: {screen}");
            }
            screen
        };
        let screen = keys(&mut app, 120, &["Ctrl+L don't encrypt", "Ctrl+S save", "F6 maximise ─ Esc close"]);
        assert!(!screen.contains("Ctrl+G"), "{screen}");
        app.toggle_encrypt();
        for w in [106, 120] {
            keys(&mut app, w, &["Ctrl+L encrypt   Ctrl+G sign", "Ctrl+S save", "F6 maximise ─ Esc close"]);
        }
        app.toggle_sign();
        keys(&mut app, 120, &["Ctrl+L encrypt   Ctrl+G unsign", "Ctrl+S save", "Esc close"]);
        keys(&mut app, 80, &["Esc close"]);
        app.toggle_sign();
        app.toggle_encrypt();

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
        let me = app.crypt.own.values().next().unwrap()[0].public.clone();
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
        app.crypt.keep(&me.to_lowercase(), mine.clone(), false).unwrap();
        let ada = op::generate("Ada", "ada@lindqvist.example").unwrap();
        let bo = op::generate("Bo", "bo@example.org").unwrap();
        app.crypt.ring.add(vec![ada.to_public_key()], Origin::Added, 0).unwrap();
        app.crypt.ring.add(vec![bo.to_public_key()], Origin::Added, 0).unwrap();
        let from = Addr { name: "Me".into(), addr: me.clone() };
        let to = [Addr { name: "Ada".into(), addr: "ada@lindqvist.example".into() }];
        let bcc = [Addr { name: "Bo".into(), addr: "bo@example.org".into() }];

        let raw = app.seal_message(&outgoing(&from, &to, &bcc), true, false, false).unwrap();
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
        let raw = app.seal_message(&outgoing(&from, &to, &bcc), true, false, true).unwrap();
        let Found::Encrypted(armored) = seal::find(&raw) else { panic!("not encrypted") };
        assert!(op::decrypt(&armored, &[&ada], &keys).is_err());
        assert!(op::decrypt(&armored, &[&mine], &keys).is_ok());
        assert!(!String::from_utf8_lossy(&raw).contains("Autocrypt:"));

        // Nobody's key, no message.
        let carol = [Addr { name: "Carol".into(), addr: "carol@example.net".into() }];
        let e = app.seal_message(&outgoing(&from, &carol, &[]), true, false, false).unwrap_err();
        assert!(e.contains("carol@example.net"), "{e}");

        // Signing only: readable by all, and checks out.
        let raw = app.seal_message(&outgoing(&from, &carol, &[]), false, true, false).unwrap();
        let opened = app.crypt.unseal_raw(&raw).unwrap();
        let Sealed::Open(u) = opened else { panic!("didn't open") };
        assert!(!u.encrypted);
        assert!(matches!(u.verdict, Verdict::Good { .. }));

        // Autocrypt off: no header.
        app.settings.autocrypt = false;
        let raw = app.seal_message(&outgoing(&from, &carol, &[]), false, false, false).unwrap();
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
        app.crypt.keep(&me.to_lowercase(), mine.clone(), false).unwrap();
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

    /// A keychain for tests, with the names of its entries to look at.
    static SAFE: std::sync::Mutex<std::collections::BTreeMap<String, String>> =
        std::sync::Mutex::new(std::collections::BTreeMap::new());

    fn safe() -> Chain {
        Chain {
            get: |a| SAFE.lock().unwrap().get(a).cloned().ok_or(format!("no password saved for {a}")),
            set: |a, s| {
                if a.starts_with("locked@") {
                    return Err("keychain: it's locked".into());
                }
                SAFE.lock().unwrap().insert(a.into(), s.into());
                Ok(())
            },
            delete: |a| {
                SAFE.lock().unwrap().remove(a);
                Ok(())
            },
        }
    }

    /// Two keys for one address, kept, changed over, read back and deleted,
    /// starting from the one key an older version kept.
    fn two_keys_one_address(chain: Chain, me: &str) {
        let dir = std::env::temp_dir().join(format!("tuimail-own-{me}"));
        let _ = std::fs::remove_dir_all(&dir);
        let own = dir.join("keys").join("own");
        std::fs::create_dir_all(&own).unwrap();
        let (old, new) = (op::generate("Me", me).unwrap(), op::generate("Me", me).unwrap());
        let (f_old, f_new) = (op::fingerprint(&old.primary_key), op::fingerprint(&new.primary_key));
        // As 0.2.1 left it.
        std::fs::write(own.join(format!("{me}.asc")), op::armor_public(&old.to_public_key())).unwrap();
        let (name, armored) = (only_entry(me), op::armor_secret(&old));
        aside(move || (chain.set)(&name, &armored)).unwrap();

        let again = || {
            let mut c = Crypt::open(dir.clone());
            c.chain = chain;
            let (c, problems) = std::thread::spawn(move || {
                let problems = c.unlock();
                (c, problems)
            })
            .join()
            .unwrap();
            assert!(problems.is_empty(), "{problems:?}");
            c
        };
        let order = |c: &Crypt| -> Vec<String> {
            c.own.get(me).map(|k| k.iter().map(|o| op::fingerprint(&o.public)).collect()).unwrap_or_default()
        };
        let signs = |c: &Crypt| c.secret_for(me).map(|k| op::fingerprint(&k.primary_key));
        let opens = |c: &Crypt| {
            for k in [&old, &new] {
                let k = k.to_public_key();
                for (to, hidden) in [(vec![&k], vec![]), (vec![], vec![&k])] {
                    let sealed = op::encrypt(b"four".to_vec(), &to, &hidden, None).unwrap();
                    assert!(matches!(c.unseal_text(&sealed), Some(Sealed::Open(u)) if u.inner.text.contains("four")));
                }
            }
        };

        let mut c = again();
        assert_eq!((order(&c), signs(&c)), (vec![f_old.clone()], Some(f_old.clone())));
        // Another joins it, and takes nothing away.
        c.keep(me, new.clone(), true).unwrap();
        for c in [&c, &again()] {
            assert_eq!((order(c), signs(c)), (vec![f_old.clone(), f_new.clone()], Some(f_old.clone())));
            opens(c);
        }
        // Changed over, and back, and over again.
        for f in [&f_new, &f_old, &f_new] {
            c.put_in_use(me, f, true).unwrap();
            for c in [&c, &again()] {
                assert_eq!((order(c).len(), signs(c)), (2, Some(f.clone())));
                opens(c);
            }
        }
        // The same one again is still one.
        c.keep(me, new.clone(), true).unwrap();
        assert_eq!(order(&again()), [f_new.clone(), f_old.clone()]);
        // Without the one in use, the other takes over.
        assert_eq!(c.heir(me, &f_new), Some(f_old.clone()));
        c.discard(me, &f_new, true).unwrap();
        for c in [&c, &again()] {
            assert_eq!((order(c), signs(c)), (vec![f_old.clone()], Some(f_old.clone())));
        }
        c.discard(me, &f_old, true).unwrap();
        assert!(order(&c).is_empty() && order(&again()).is_empty());
        assert_eq!(std::fs::read_dir(&own).unwrap().count(), 0);
        for name in [only_entry(me), entry(me, &f_old), entry(me, &f_new)] {
            assert!(std::thread::spawn(move || (chain.get)(&name)).join().unwrap().is_err(), "nothing stays behind");
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn an_address_can_have_several_keys() {
        two_keys_one_address(safe(), &format!("two-{}@example.org", std::process::id()));
        // A keychain that won't take one leaves things as they were.
        let dir = std::env::temp_dir().join(format!("tuimail-own-locked-{}", std::process::id()));
        let mut c = Crypt::open(dir.clone());
        c.chain = safe();
        let k = op::generate("Me", "locked@example.org").unwrap();
        assert!(c.keep("locked@example.org", k, true).unwrap_err().contains("locked"));
        assert!(c.own.is_empty() && !dir.exists());
    }

    /// The same with the Secret Service, in a throwaway container only.
    #[cfg(target_os = "linux")]
    #[test]
    #[ignore]
    fn an_address_can_have_several_keys_in_the_secret_service() {
        if std::env::var("TUIMAIL_LINUX_CONTAINER").as_deref() == Ok("1") {
            two_keys_one_address(Chain::SYSTEM, &format!("tuimail-test-{}@localhost", std::process::id()));
        }
    }

    #[test]
    fn importing_a_key_adds_it_and_you_choose() {
        use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
        let mut app = crate::app::tests::app();
        let me = app.store.accounts[0].address.to_lowercase();
        let (a, b) = (op::generate("Me", &me).unwrap(), op::generate("Me", &me).unwrap());
        let (fa, fb) = (op::fingerprint(&a.primary_key), op::fingerprint(&b.primary_key));
        app.import_key_bytes(op::armor_secret(&a).as_bytes(), None);
        assert!(app.overlay.is_none() && app.toast.as_ref().unwrap().0.ends_with("is ready"));
        // Mail to the second can't be opened, until it's here.
        app.crypt.opened.insert(3, Sealed::Failed("it isn't encrypted to any key of yours".into()));
        app.import_key_bytes(op::armor_secret(&b).as_bytes(), None);
        assert!(!app.crypt.opened.contains_key(&3), "it's tried again");
        let rows = |app: &App| match &app.overlay {
            Some(Overlay::Keys(k)) => k.rows.iter().map(|r| (r.fpr.clone(), r.spare)).collect::<Vec<_>>(),
            _ => panic!("the keys window is open"),
        };
        assert_eq!(rows(&app), [(fa.clone(), false), (fb.clone(), true)]);
        let screen = crate::ui::tests::render_text(&mut app, 120, 40);
        assert!(screen.contains("yours, in use") && screen.contains("opens mail encrypted to it"), "{screen}");
        assert!(screen.contains("Enter use this one") && screen.contains("Ctrl+S back up"), "on the new one: {screen}");
        let signer = |app: &App| op::fingerprint(&app.crypt.secret_for(&me).unwrap().primary_key);
        assert_eq!(signer(&app), fa, "the first still signs");
        // A click picks a row, no more.
        let at = app.hits.overlay[1].0;
        app.on_mouse(MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column: at.x + 4,
            row: at.y,
            modifiers: KeyModifiers::empty(),
        });
        assert_eq!(signer(&app), fa);
        app.on_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::empty()));
        assert_eq!(signer(&app), fb);
        assert_eq!(rows(&app), [(fb.clone(), false), (fa.clone(), true)]);
        // What goes out is the one in use: the header, the signature, your copy.
        let from = Addr { name: "Me".into(), addr: me.clone() };
        let raw = app.seal_message(&outgoing(&from, &[], &[]), true, false, true).unwrap();
        let Found::Encrypted(sealed) = seal::find(&raw) else { panic!("not encrypted") };
        let keys = op::tests::Keys(vec![b.to_public_key()]);
        assert!(op::decrypt(&sealed, &[&a], &keys).is_err());
        assert!(matches!(op::decrypt(&sealed, &[&b], &keys).unwrap().verdict, Verdict::Good { .. }));
        // A backup is of the key picked, and named for it.
        app.on_key(KeyEvent::new(KeyCode::Down, KeyModifiers::empty()));
        app.on_key(KeyEvent::new(KeyCode::Char('s'), KeyModifiers::CONTROL));
        let Some(Overlay::Ask(ask)) = &app.overlay else { panic!("it asks for a passphrase") };
        assert!(matches!(&ask.then, Then::Backup { fpr, .. } if *fpr == fa) && ask.title.ends_with(&id(&fa)));
        assert_eq!(key_file(&me, &fa, "-secret"), format!("{me}-{}-secret.asc", &fa[32..]));
        // Deleting the one in use says who takes over.
        app.open_keys();
        app.on_key(KeyEvent::new(KeyCode::Delete, KeyModifiers::empty()));
        let Some(Overlay::Confirm(c)) = &app.overlay else { panic!("it asks") };
        assert!(c.lines[0].contains(&id(&fb)) && c.lines[2].starts_with(&id(&fa)), "{:?}", c.lines);
        app.on_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::empty()));
        assert_eq!((signer(&app), app.crypt.own[&me].len()), (fa, 1));
    }

    #[test]
    fn a_download_never_takes_anothers_place() {
        let dir = std::env::temp_dir().join(format!("tuimail-free-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        for want in ["me-secret.asc", "me-secret (1).asc", "me-secret (2).asc"] {
            let path = crate::live::free_name(&dir, "me-secret.asc");
            assert_eq!(path, dir.join(want));
            std::fs::write(path, "a key").unwrap();
        }
        let _ = std::fs::remove_dir_all(&dir);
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
