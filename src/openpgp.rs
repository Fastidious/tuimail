//! OpenPGP in Rust (rPGP): your key, other people's keys, and the pieces
//! PGP/MIME (RFC 3156) is made of. Keys are Ed25519 for signing and
//! X25519 for encryption, in the v4 format GnuPG and Thunderbird read.
//! Messages are SEIPD v1 with AES-256, which every OpenPGP app opens.

use std::collections::HashMap;
use std::io::Cursor;
use std::path::{Path, PathBuf};

use pgp::composed::{
    ArmorOptions, CleartextSignedMessage, Deserializable, DetachedSignature, EncryptionCaps, KeyType, Message,
    MessageBuilder, SecretKeyParamsBuilder, SignedPublicKey, SignedPublicSubKey, SignedSecretKey, SubkeyParamsBuilder,
};
use pgp::crypto::ecc_curve::ECCCurve;
use pgp::crypto::hash::HashAlgorithm;
use pgp::crypto::sym::SymmetricKeyAlgorithm;
use pgp::ser::Serialize;
use pgp::types::{KeyDetails, Password, VerifyingKey};
use rand::rngs::OsRng;

type Res<T> = Result<T, String>;

fn err(e: impl std::fmt::Display) -> String {
    e.to_string()
}

/// A key's fingerprint, as GnuPG shows it: 40 capital hex digits.
pub fn fingerprint(k: &impl KeyDetails) -> String {
    hex(k.fingerprint().as_bytes())
}

fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02X}")).collect()
}

/// "A1B2 C3D4 …" in groups of four, for people to compare.
pub fn spaced(fpr: &str) -> String {
    fpr.as_bytes().chunks(4).map(|c| String::from_utf8_lossy(c).into_owned()).collect::<Vec<_>>().join(" ")
}

// ── keys ────────────────────────────────────────────────────────────────

/// A new key for an address: Ed25519 to certify and sign, with an X25519
/// subkey to encrypt to. No expiry and no passphrase: it lives in the
/// system keychain.
pub fn generate(name: &str, address: &str) -> Res<SignedSecretKey> {
    let uid = if name.trim().is_empty() { format!("<{address}>") } else { format!("{} <{address}>", name.trim()) };
    let mut enc = SubkeyParamsBuilder::default();
    enc.key_type(KeyType::ECDH(ECCCurve::Curve25519Legacy))
        .can_sign(false)
        .can_encrypt(EncryptionCaps::All)
        .can_authenticate(false);
    let mut params = SecretKeyParamsBuilder::default();
    params
        .key_type(KeyType::Ed25519Legacy)
        .can_certify(true)
        .can_sign(true)
        .can_encrypt(EncryptionCaps::None)
        .primary_user_id(uid)
        .preferred_symmetric_algorithms(vec![SymmetricKeyAlgorithm::AES256, SymmetricKeyAlgorithm::AES128].into())
        .preferred_hash_algorithms(vec![HashAlgorithm::Sha256, HashAlgorithm::Sha512].into())
        .subkeys(vec![enc.build().map_err(err)?]);
    params.build().map_err(err)?.generate(OsRng).map_err(err)
}

pub fn armor_public(k: &SignedPublicKey) -> String {
    k.to_armored_string(ArmorOptions::default()).unwrap_or_default()
}

pub fn armor_secret(k: &SignedSecretKey) -> String {
    k.to_armored_string(ArmorOptions::default()).unwrap_or_default()
}

/// A backup of a secret key, locked with a passphrase, for GnuPG or
/// another app to import.
pub fn locked_backup(k: &SignedSecretKey, passphrase: &str) -> Res<String> {
    let mut k = k.clone();
    let pw = Password::from(passphrase);
    k.primary_key.set_password(OsRng, &pw).map_err(err)?;
    for s in &mut k.secret_subkeys {
        s.key.set_password(OsRng, &pw).map_err(err)?;
    }
    Ok(armor_secret(&k))
}

/// Public keys in a file or an attachment: armored or binary, one or
/// many. A secret key gives up its public half.
pub fn read_public(bytes: &[u8]) -> Res<Vec<SignedPublicKey>> {
    let mut out = Vec::new();
    if let Ok(keys) = SignedPublicKey::from_reader_many(Cursor::new(bytes)) {
        out.extend(keys.0.flatten());
    }
    if out.is_empty()
        && let Ok(keys) = SignedSecretKey::from_reader_many(Cursor::new(bytes))
    {
        out.extend(keys.0.flatten().map(|k| k.to_public_key()));
    }
    out.retain(|k| k.verify_bindings().is_ok());
    if out.is_empty() { Err("no OpenPGP key in it".into()) } else { Ok(out) }
}

/// A secret key, unlocked with its passphrase if it has one.
pub fn read_secret(bytes: &[u8], passphrase: &str) -> Res<SignedSecretKey> {
    let (mut k, _) =
        SignedSecretKey::from_reader_single(Cursor::new(bytes)).map_err(|_| "no secret key in it".to_string())?;
    k.verify_bindings().map_err(err)?;
    let pw = Password::from(passphrase);
    if k.primary_key.secret_params().is_encrypted() {
        k.primary_key.remove_password(&pw).map_err(|_| "wrong passphrase".to_string())?;
    }
    for s in &mut k.secret_subkeys {
        if s.key.secret_params().is_encrypted() {
            s.key.remove_password(&pw).map_err(|_| "wrong passphrase".to_string())?;
        }
    }
    Ok(k)
}

/// The addresses in a key's user IDs, lower case.
pub fn addresses(k: &SignedPublicKey) -> Vec<String> {
    k.details.users.iter().filter_map(|u| u.id.as_str()).filter_map(address_in).collect()
}

/// The name in a key's first user ID: "Jonas Berg" from "Jonas Berg <j@b>".
pub fn name(k: &SignedPublicKey) -> String {
    let uid = k.details.users.first().and_then(|u| u.id.as_str()).unwrap_or("");
    match uid.find('<') {
        Some(i) if i > 0 => uid[..i].trim().trim_matches('"').to_string(),
        _ => address_in(uid).unwrap_or_default(),
    }
}

fn address_in(uid: &str) -> Option<String> {
    let a = match (uid.rfind('<'), uid.rfind('>')) {
        (Some(s), Some(e)) if s < e => &uid[s + 1..e],
        _ => uid,
    };
    let a = a.trim();
    a.contains('@').then(|| a.to_lowercase())
}

/// Subkeys that may be encrypted to: bound for encryption, not expired.
fn encryption_subkeys(k: &SignedPublicKey) -> Vec<&SignedPublicSubKey> {
    let now = chrono::Utc::now();
    k.public_subkeys
        .iter()
        .filter(|s| s.key.algorithm().can_encrypt())
        .filter(|s| {
            let Some(sig) = s.signatures.iter().max_by_key(|g| g.created().map(|t| t.as_secs())) else {
                return false;
            };
            let flags = sig.key_flags();
            let usable = flags.encrypt_comms() || flags.encrypt_storage();
            let created = s.key.created_at().as_secs() as i64;
            let fresh = match sig.key_expiration_time() {
                Some(d) => d.as_secs().is_none_or(|secs| created + secs as i64 > now.timestamp()),
                None => true,
            };
            usable && fresh
        })
        .collect()
}

/// Whether mail can be encrypted to this key.
pub fn can_encrypt_to(k: &SignedPublicKey) -> bool {
    !encryption_subkeys(k).is_empty() && k.details.revocation_signatures.is_empty()
}

// ── messages ────────────────────────────────────────────────────────────

/// Encrypt (and sign) data for the recipients and for yourself. Hidden
/// recipients (Bcc) are encrypted to anonymously, so nobody else sees
/// their keys in the message.
pub fn encrypt(
    data: Vec<u8>,
    to: &[&SignedPublicKey],
    hidden: &[&SignedPublicKey],
    signer: Option<&SignedSecretKey>,
) -> Res<String> {
    let mut b = MessageBuilder::from_bytes("", data).seipd_v1(OsRng, SymmetricKeyAlgorithm::AES256);
    let mut any = false;
    for (k, anonymous) in to.iter().map(|k| (k, false)).chain(hidden.iter().map(|k| (k, true))) {
        for sub in encryption_subkeys(k) {
            if anonymous {
                b.encrypt_to_key_anonymous(OsRng, &sub.key).map_err(err)?;
            } else {
                b.encrypt_to_key(OsRng, &sub.key).map_err(err)?;
            }
            any = true;
        }
    }
    if !any {
        return Err("no key to encrypt to".into());
    }
    if let Some(s) = signer {
        b.sign(&s.primary_key, Password::empty(), HashAlgorithm::Sha256);
    }
    b.to_armored_string(OsRng, ArmorOptions::default()).map_err(err)
}

/// A detached signature over exactly these bytes, for multipart/signed.
pub fn sign_detached(data: &[u8], signer: &SignedSecretKey) -> Res<String> {
    let sig = DetachedSignature::sign_binary_data(
        OsRng,
        &signer.primary_key,
        &Password::empty(),
        HashAlgorithm::Sha256,
        data,
    )
    .map_err(err)?;
    sig.to_armored_string(ArmorOptions::default()).map_err(err)
}

/// What a signature says.
#[derive(Clone, Debug, PartialEq)]
pub enum Verdict {
    Unsigned,
    /// Checked against a key you have.
    Good {
        fingerprint: String,
        name: String,
        addresses: Vec<String>,
    },
    /// The signature doesn't match the message: changed on the way, or forged.
    Bad,
    /// Signed with a key you don't have.
    Unknown {
        id: String,
    },
}

/// Finds a public key by a fingerprint or key ID (hex) of it or any of its
/// subkeys.
pub trait Lookup {
    fn by_id(&self, id: &str) -> Option<SignedPublicKey>;
}

/// The issuer IDs in a signature, as hex: fingerprints first.
fn issuers(sig: &pgp::packet::Signature) -> Vec<String> {
    let mut ids: Vec<String> = sig.issuer_fingerprint().iter().map(|f| hex(f.as_bytes())).collect();
    ids.extend(sig.issuer_key_id().iter().map(|k| hex(k.as_ref())));
    ids
}

/// A key a signature may have been made with: a primary key or a subkey.
enum Signer<'a> {
    Primary(&'a SignedPublicKey),
    Sub(&'a SignedPublicSubKey),
}

impl Signer<'_> {
    fn check(&self, f: &dyn Fn(&dyn VerifyingKey) -> bool) -> bool {
        match self {
            Signer::Primary(k) => f(*k),
            Signer::Sub(k) => f(*k),
        }
    }
}

fn judge(ids: &[String], keys: &dyn Lookup, check: &dyn Fn(&Signer) -> bool) -> Verdict {
    let Some(key) = ids.iter().find_map(|id| keys.by_id(id)) else {
        return Verdict::Unknown { id: ids.first().cloned().unwrap_or_default() };
    };
    let good = check(&Signer::Primary(&key)) || key.public_subkeys.iter().any(|s| check(&Signer::Sub(s)));
    if good {
        Verdict::Good { fingerprint: fingerprint(&key), name: name(&key), addresses: addresses(&key) }
    } else {
        Verdict::Bad
    }
}

/// A decrypted message: the data inside, and its signature.
#[derive(Debug)]
pub struct Opened {
    pub data: Vec<u8>,
    pub verdict: Verdict,
    pub encrypted: bool,
}

/// Decrypt with any of your keys, and check the signature inside.
pub fn decrypt(armored: &[u8], secrets: &[&SignedSecretKey], keys: &dyn Lookup) -> Res<Opened> {
    let (msg, _) =
        Message::from_reader(Cursor::new(armored.to_vec())).map_err(|_| "not an OpenPGP message".to_string())?;
    let encrypted = msg.is_encrypted();
    let msg = if encrypted {
        let pws: Vec<Password> = secrets.iter().map(|_| Password::empty()).collect();
        msg.decrypt_with_keys(pws.iter().collect(), secrets.to_vec()).map_err(|e| match e {
            pgp::errors::Error::MissingKey => "it isn't encrypted to any key of yours".to_string(),
            other => format!("couldn't decrypt it: {other}"),
        })?
    } else {
        msg
    };
    let mut msg = if msg.is_compressed() { msg.decompress().map_err(err)? } else { msg };
    let data = msg.as_data_vec().map_err(err)?;
    let verdict = match &msg {
        Message::Signed { reader, .. } => match reader.signature(0) {
            Ok(Some(sig)) => {
                let ids = issuers(sig);
                judge(&ids, keys, &|k| k.check(&|v| msg.verify(v).is_ok()))
            }
            _ => Verdict::Bad,
        },
        _ => Verdict::Unsigned,
    };
    Ok(Opened { data, verdict, encrypted })
}

/// Check a detached signature (multipart/signed) over these bytes.
pub fn verify_detached(data: &[u8], signature: &[u8], keys: &dyn Lookup) -> Verdict {
    let Ok((sig, _)) = DetachedSignature::from_reader_single(Cursor::new(signature)) else {
        return Verdict::Bad;
    };
    let ids = issuers(&sig.signature);
    judge(&ids, keys, &|k| match k {
        Signer::Primary(p) => sig.verify(*p, data).is_ok(),
        Signer::Sub(s) => sig.verify(*s, data).is_ok(),
    })
}

/// A message signed in its text ("-----BEGIN PGP SIGNED MESSAGE-----"):
/// the text without the armour, and the signature's verdict.
pub fn verify_cleartext(text: &str, keys: &dyn Lookup) -> Option<(String, Verdict)> {
    let start = text.find("-----BEGIN PGP SIGNED MESSAGE-----")?;
    // The end that follows the start: an earlier one is someone's quote.
    let end = text[start..].find("-----END PGP SIGNATURE-----")? + start + "-----END PGP SIGNATURE-----".len();
    let (msg, _) = CleartextSignedMessage::from_string(&text[start..end]).ok()?;
    let ids: Vec<String> = msg.signatures().iter().flat_map(issuers).collect();
    let verdict = judge(&ids, keys, &|k| match k {
        Signer::Primary(p) => msg.verify(*p).is_ok(),
        Signer::Sub(s) => msg.verify(*s).is_ok(),
    });
    let inner = format!("{}{}{}", &text[..start], msg.signed_text(), &text[end..]);
    Some((inner, verdict))
}

/// The first armoured message in some text.
pub fn armored_block(text: &str) -> Option<&str> {
    let start = text.find("-----BEGIN PGP MESSAGE-----")?;
    let end = text[start..].find("-----END PGP MESSAGE-----")? + start + "-----END PGP MESSAGE-----".len();
    Some(&text[start..end])
}

// ── Autocrypt and WKD ───────────────────────────────────────────────────

/// The Autocrypt header's value: your address and key, folded.
pub fn autocrypt(address: &str, k: &SignedPublicKey) -> String {
    let data = k.to_bytes().unwrap_or_default();
    let b64 = crate::mime::base64_encode(&data);
    let folded: Vec<&str> = b64.as_bytes().chunks(76).map(|c| std::str::from_utf8(c).unwrap_or("")).collect();
    format!("addr={address}; keydata=\r\n {}", folded.join("\r\n "))
}

/// An Autocrypt header someone sent: their address and key.
pub fn parse_autocrypt(value: &str) -> Option<(String, Vec<SignedPublicKey>)> {
    let mut addr = None;
    let mut data = None;
    for attr in value.split(';') {
        let (k, v) = attr.split_once('=')?;
        match k.trim() {
            "addr" => addr = Some(v.trim().to_lowercase()),
            "keydata" => data = Some(v.split_whitespace().collect::<String>()),
            "prefer-encrypt" => {}
            // Unknown attributes that matter make the header unusable.
            other if !other.starts_with('_') => return None,
            _ => {}
        }
    }
    let bytes = crate::mime::decode_binary(data?.as_bytes(), "base64");
    let keys = read_public(&bytes).ok()?;
    Some((addr?, keys))
}

/// Where Web Key Directory keeps someone's key: the advanced address,
/// then the direct one.
pub fn wkd_urls(address: &str) -> Vec<String> {
    let Some((local, domain)) = address.rsplit_once('@') else { return Vec::new() };
    let domain = domain.to_lowercase();
    let digest = ring::digest::digest(&ring::digest::SHA1_FOR_LEGACY_USE_ONLY, local.to_lowercase().as_bytes());
    let hu = zbase32(digest.as_ref());
    let l = crate::http::encode(local);
    vec![
        format!("https://openpgpkey.{domain}/.well-known/openpgpkey/{domain}/hu/{hu}?l={l}"),
        format!("https://{domain}/.well-known/openpgpkey/hu/{hu}?l={l}"),
    ]
}

/// keys.openpgp.org, which only gives out keys whose address was confirmed.
pub fn keyserver_url(address: &str) -> String {
    format!("https://keys.openpgp.org/vks/v1/by-email/{}", crate::http::encode(address))
}

fn zbase32(data: &[u8]) -> String {
    const ALPHABET: &[u8; 32] = b"ybndrfg8ejkmcpqxot1uwisza345h769";
    let mut out = String::new();
    let mut buffer: u32 = 0;
    let mut bits = 0;
    for &b in data {
        buffer = (buffer << 8) | b as u32;
        bits += 8;
        while bits >= 5 {
            out.push(ALPHABET[((buffer >> (bits - 5)) & 31) as usize] as char);
            bits -= 5;
        }
    }
    if bits > 0 {
        out.push(ALPHABET[((buffer << (5 - bits)) & 31) as usize] as char);
    }
    out
}

// ── the keyring ─────────────────────────────────────────────────────────

/// Where a key came from, which decides what may replace it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Origin {
    /// You added it: a file, an attachment, a lookup.
    Added,
    /// From an Autocrypt header in their mail.
    Autocrypt,
}

#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
struct Meta {
    origin: Origin,
    /// When the mail it came in was sent, for Autocrypt.
    seen: i64,
}

/// Other people's public keys, kept as files in the data folder.
pub struct Keyring {
    /// None: kept in memory only (the demo mailbox, tests).
    dir: Option<PathBuf>,
    keys: Vec<SignedPublicKey>,
    meta: HashMap<String, Meta>,
}

impl Keyring {
    pub fn memory() -> Keyring {
        Keyring { dir: None, keys: Vec::new(), meta: HashMap::new() }
    }

    pub fn open(dir: PathBuf) -> Keyring {
        let mut keys = Vec::new();
        if let Ok(entries) = std::fs::read_dir(&dir) {
            for e in entries.flatten() {
                if e.path().extension().is_some_and(|x| x == "asc")
                    && let Ok(bytes) = std::fs::read(e.path())
                    && let Ok(mut ks) = read_public(&bytes)
                {
                    keys.append(&mut ks);
                }
            }
        }
        let meta =
            std::fs::read(dir.join("keys.json")).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default();
        Keyring { dir: Some(dir), keys, meta }
    }

    /// Where a key came from, and when it was last seen in mail.
    pub fn about(&self, fpr: &str) -> Option<(Origin, i64)> {
        self.meta.get(fpr).map(|m| (m.origin, m.seen))
    }

    pub fn all(&self) -> &[SignedPublicKey] {
        &self.keys
    }

    /// The newest usable key for an address.
    pub fn for_address(&self, address: &str) -> Option<&SignedPublicKey> {
        let a = address.to_lowercase();
        self.keys
            .iter()
            .filter(|k| addresses(k).contains(&a) && can_encrypt_to(k))
            .max_by_key(|k| k.primary_key.created_at().as_secs())
    }

    /// Add keys, or replace older copies of them. Autocrypt keys don't
    /// replace a key you added yourself, nor news from newer mail.
    pub fn add(&mut self, keys: Vec<SignedPublicKey>, origin: Origin, seen: i64) -> Res<Vec<String>> {
        let mut added = Vec::new();
        for k in keys {
            let fpr = fingerprint(&k);
            if origin == Origin::Autocrypt {
                // Another key for the same address from older mail, or one
                // you chose: keep what's there.
                let addrs = addresses(&k);
                let older = self.keys.iter().any(|o| {
                    let of = fingerprint(o);
                    of != fpr
                        && addresses(o).iter().any(|a| addrs.contains(a))
                        && self.meta.get(&of).is_none_or(|m| m.origin == Origin::Added || m.seen > seen)
                });
                if older || self.meta.get(&fpr).is_some_and(|m| m.origin == Origin::Added) {
                    continue;
                }
                // The address now has a newer key from Autocrypt; drop the old.
                let stale: Vec<String> = self
                    .keys
                    .iter()
                    .filter(|o| fingerprint(o) != fpr && addresses(o).iter().any(|a| addrs.contains(a)))
                    .map(fingerprint)
                    .collect();
                for s in stale {
                    self.remove(&s);
                }
            }
            if let Some(dir) = &self.dir {
                std::fs::create_dir_all(dir).map_err(err)?;
                write_private(&dir.join(format!("{fpr}.asc")), armor_public(&k).as_bytes())?;
            }
            self.keys.retain(|o| fingerprint(o) != fpr);
            self.keys.push(k);
            self.meta.insert(fpr.clone(), Meta { origin, seen });
            added.push(fpr);
        }
        self.save_meta()?;
        Ok(added)
    }

    pub fn remove(&mut self, fpr: &str) {
        self.keys.retain(|k| fingerprint(k) != fpr);
        self.meta.remove(fpr);
        if let Some(dir) = &self.dir {
            let _ = std::fs::remove_file(dir.join(format!("{fpr}.asc")));
        }
    }

    fn save_meta(&self) -> Res<()> {
        let Some(dir) = &self.dir else { return Ok(()) };
        let json = serde_json::to_vec_pretty(&self.meta).map_err(err)?;
        write_private(&dir.join("keys.json"), &json)
    }
}

impl Lookup for Keyring {
    fn by_id(&self, id: &str) -> Option<SignedPublicKey> {
        let id = id.to_uppercase();
        let hit = |fpr: String| fpr == id || (id.len() == 16 && fpr.ends_with(&id));
        self.keys
            .iter()
            .find(|k| hit(fingerprint(*k)) || k.public_subkeys.iter().any(|s| hit(fingerprint(&s.key))))
            .cloned()
    }
}

/// Keys to look in: yours, then everyone else's.
pub struct Both<'a>(pub &'a [SignedPublicKey], pub &'a Keyring);

impl Lookup for Both<'_> {
    fn by_id(&self, id: &str) -> Option<SignedPublicKey> {
        let id = id.to_uppercase();
        let hit = |fpr: String| fpr == id || (id.len() == 16 && fpr.ends_with(&id));
        self.0
            .iter()
            .find(|k| hit(fingerprint(*k)) || k.public_subkeys.iter().any(|s| hit(fingerprint(&s.key))))
            .cloned()
            .or_else(|| self.1.by_id(&id))
    }
}

/// Write a file only you can read.
pub fn write_private(path: &Path, data: &[u8]) -> Res<()> {
    use std::io::Write;
    use std::os::unix::fs::OpenOptionsExt;
    let tmp = path.with_extension("tmp");
    let mut f =
        std::fs::OpenOptions::new().write(true).create(true).truncate(true).mode(0o600).open(&tmp).map_err(err)?;
    f.write_all(data).map_err(err)?;
    f.sync_all().map_err(err)?;
    std::fs::rename(&tmp, path).map_err(err)
}

#[cfg(test)]
pub mod tests {
    use super::*;

    pub struct Keys(pub Vec<SignedPublicKey>);
    impl Lookup for Keys {
        fn by_id(&self, id: &str) -> Option<SignedPublicKey> {
            Both(&self.0, &Keyring::memory()).by_id(id)
        }
    }

    #[test]
    fn keys_round_trip() {
        let k = generate("Ada Lindqvist", "ada@example.com").unwrap();
        let p = k.to_public_key();
        assert_eq!(addresses(&p), vec!["ada@example.com".to_string()]);
        assert_eq!(name(&p), "Ada Lindqvist");
        assert!(can_encrypt_to(&p));
        assert_eq!(fingerprint(&p).len(), 40);
        let armored = armor_public(&p);
        assert!(armored.starts_with("-----BEGIN PGP PUBLIC KEY BLOCK-----"));
        assert_eq!(fingerprint(&read_public(armored.as_bytes()).unwrap()[0]), fingerprint(&p));
        // A locked backup needs its passphrase.
        let backup = locked_backup(&k, "correct horse").unwrap();
        assert!(read_secret(backup.as_bytes(), "wrong").is_err());
        let back = read_secret(backup.as_bytes(), "correct horse").unwrap();
        assert_eq!(fingerprint(&back.primary_key), fingerprint(&k.primary_key));
        // The public half of a secret key file.
        assert_eq!(fingerprint(&read_public(armor_secret(&k).as_bytes()).unwrap()[0]), fingerprint(&k.primary_key));
        assert!(read_public(b"hello").is_err());
    }

    #[test]
    fn messages_round_trip() {
        let ada = generate("Ada", "ada@example.com").unwrap();
        let jonas = generate("Jonas Berg", "jonas@example.org").unwrap();
        let eve = generate("Eve", "eve@example.net").unwrap();
        let known = Keys(vec![ada.to_public_key(), jonas.to_public_key()]);

        let sealed =
            encrypt(b"meet at ten".to_vec(), &[&ada.to_public_key()], &[&eve.to_public_key()], Some(&jonas)).unwrap();
        assert!(sealed.starts_with("-----BEGIN PGP MESSAGE-----"));
        let opened = decrypt(sealed.as_bytes(), &[&ada], &known).unwrap();
        assert_eq!(opened.data, b"meet at ten");
        assert!(opened.encrypted);
        assert!(matches!(&opened.verdict, Verdict::Good { name, .. } if name == "Jonas Berg"), "{:?}", opened.verdict);
        // The hidden recipient can read it too; someone else can't.
        assert_eq!(decrypt(sealed.as_bytes(), &[&eve], &known).unwrap().data, b"meet at ten");
        let other = generate("", "other@example.com").unwrap();
        assert!(decrypt(sealed.as_bytes(), &[&other], &known).unwrap_err().contains("isn't encrypted to"));
        // Signed by a key we don't have.
        let unknown = decrypt(sealed.as_bytes(), &[&ada], &Keys(vec![])).unwrap();
        assert!(matches!(unknown.verdict, Verdict::Unknown { .. }));

        // Detached signatures, over exact bytes.
        let part = b"Content-Type: text/plain\r\n\r\nhello\r\n";
        let sig = sign_detached(part, &jonas).unwrap();
        assert!(matches!(verify_detached(part, sig.as_bytes(), &known), Verdict::Good { .. }));
        assert_eq!(verify_detached(b"Content-Type: text/plain\r\n\r\nhellO\r\n", sig.as_bytes(), &known), Verdict::Bad);
    }

    #[test]
    fn autocrypt_and_wkd() {
        let k = generate("Ada", "ada@example.com").unwrap().to_public_key();
        let header = autocrypt("ada@example.com", &k);
        assert!(header.lines().all(|l| l.trim_end().len() <= 78));
        let (addr, keys) = parse_autocrypt(&header).unwrap();
        assert_eq!((addr.as_str(), fingerprint(&keys[0])), ("ada@example.com", fingerprint(&k)));
        assert!(parse_autocrypt("addr=a@b; keydata=AAAA; critical=1").is_none());
        // The example from the WKD draft.
        assert_eq!(
            wkd_urls("Joe.Doe@Example.ORG")[0],
            "https://openpgpkey.example.org/.well-known/openpgpkey/example.org/hu/iy9q119eutrkn8s1mk4r39qejnbu3n5q?l=Joe.Doe"
        );
    }

    #[test]
    fn the_keyring_prefers_what_you_chose_and_newer_mail() {
        let dir = std::env::temp_dir().join(format!("tuimail-keys-{}", crate::mime::token()));
        let mut ring = Keyring::open(dir.clone());
        let a1 = generate("Ada", "ada@example.com").unwrap().to_public_key();
        let a2 = generate("Ada", "ada@example.com").unwrap().to_public_key();
        let a3 = generate("Ada", "ada@example.com").unwrap().to_public_key();
        ring.add(vec![a1.clone()], Origin::Autocrypt, 100).unwrap();
        // Older mail doesn't replace it; newer mail does.
        ring.add(vec![a2.clone()], Origin::Autocrypt, 50).unwrap();
        assert_eq!(ring.all().len(), 1);
        ring.add(vec![a2.clone()], Origin::Autocrypt, 200).unwrap();
        assert_eq!(fingerprint(ring.for_address("ADA@example.com").unwrap()), fingerprint(&a2));
        // A key you add stays, whatever Autocrypt brings later.
        ring.add(vec![a3.clone()], Origin::Added, 0).unwrap();
        ring.add(vec![a1.clone()], Origin::Autocrypt, 300).unwrap();
        assert!(ring.all().iter().all(|k| fingerprint(k) != fingerprint(&a1)));
        // Kept on disk, only for you.
        let again = Keyring::open(dir.clone());
        assert_eq!(again.all().len(), ring.all().len());
        let mode = std::fs::metadata(dir.join(format!("{}.asc", fingerprint(&a3)))).unwrap().permissions();
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(mode.mode() & 0o777, 0o600);
        assert!(again.by_id(&fingerprint(&a3)[24..]).is_some());
        let _ = std::fs::remove_dir_all(dir);
    }

    /// Talks with GnuPG both ways, in a throwaway keyring:
    /// TUIMAIL_GNUPGHOME=/some/scratch/dir cargo test gnupg -- --ignored
    #[test]
    #[ignore = "needs gpg and a scratch GNUPGHOME"]
    fn gnupg_reads_ours_and_we_read_theirs() {
        use std::process::{Command, Stdio};
        let home = PathBuf::from(std::env::var("TUIMAIL_GNUPGHOME").expect("TUIMAIL_GNUPGHOME"));
        let real = PathBuf::from(std::env::var("HOME").unwrap()).join(".gnupg");
        assert_ne!(home.canonicalize().ok(), real.canonicalize().ok(), "never the real keyring");
        std::fs::create_dir_all(&home).unwrap();
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&home, std::fs::Permissions::from_mode(0o700)).unwrap();
        let gpg = |args: &[&str], input: &[u8]| -> (bool, Vec<u8>, String) {
            let mut c = Command::new("gpg")
                .env("GNUPGHOME", &home)
                .args(["--batch", "--yes", "--no-tty", "--pinentry-mode", "loopback", "--passphrase", ""])
                .args(args)
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .spawn()
                .unwrap();
            use std::io::Write;
            c.stdin.take().unwrap().write_all(input).unwrap();
            let out = c.wait_with_output().unwrap();
            (out.status.success(), out.stdout, String::from_utf8_lossy(&out.stderr).into_owned())
        };

        // Their key, made by GnuPG.
        let (ok, _, e) = gpg(&["--quick-gen-key", "Gee Pee <gee@example.org>", "ed25519", "sign", "never"], b"");
        assert!(ok, "{e}");
        let (_, list, _) = gpg(&["--with-colons", "--list-keys", "gee@example.org"], b"");
        let list = String::from_utf8(list).unwrap();
        let fpr = list.lines().find(|l| l.starts_with("fpr:")).unwrap().split(':').nth(9).unwrap().to_string();
        let (ok, _, e) = gpg(&["--quick-add-key", &fpr, "cv25519", "encr", "never"], b"");
        assert!(ok, "{e}");
        let (_, theirs, _) = gpg(&["--armor", "--export", "gee@example.org"], b"");
        let gee = read_public(&theirs).unwrap().remove(0);
        assert!(can_encrypt_to(&gee));

        // Ours, made here; GnuPG takes the public key and the locked backup.
        let ada = generate("Ada Lindqvist", "ada@example.com").unwrap();
        let (ok, _, e) = gpg(&["--import"], armor_public(&ada.to_public_key()).as_bytes());
        assert!(ok, "{e}");
        let backup = locked_backup(&ada, "pass phrase").unwrap();
        let mut c = Command::new("gpg");
        let out = c
            .env("GNUPGHOME", &home)
            .args(["--batch", "--yes", "--pinentry-mode", "loopback", "--passphrase", "pass phrase", "--import"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        use std::io::Write;
        let mut out = out;
        out.stdin.take().unwrap().write_all(backup.as_bytes()).unwrap();
        let out = out.wait_with_output().unwrap();
        assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
        let (_, secrets, _) = gpg(&["--with-colons", "--list-secret-keys", "ada@example.com"], b"");
        assert!(String::from_utf8_lossy(&secrets).contains("sec:"), "GnuPG has our secret key");

        let known = tests::Keys(vec![ada.to_public_key(), gee.clone()]);
        // GnuPG writes to us, signed: we read it and check who it's from.
        let (ok, sealed, e) = gpg(
            &[
                "--armor",
                "--trust-model",
                "always",
                "--local-user",
                "gee@example.org",
                "--sign",
                "--encrypt",
                "--recipient",
                "ada@example.com",
            ],
            b"from gnupg with love",
        );
        assert!(ok, "{e}");
        let opened = decrypt(&sealed, &[&ada], &known).unwrap();
        assert_eq!(opened.data, b"from gnupg with love");
        assert!(matches!(&opened.verdict, Verdict::Good { name, .. } if name == "Gee Pee"), "{:?}", opened.verdict);

        // We write to GnuPG, signed, with a hidden recipient as well.
        let other = generate("", "bcc@example.net").unwrap();
        let ours = encrypt(b"from tuimail".to_vec(), &[&gee], &[&other.to_public_key()], Some(&ada)).unwrap();
        let (ok, plain, e) = gpg(&["--trust-model", "always", "--decrypt"], ours.as_bytes());
        assert!(ok, "{e}");
        assert_eq!(plain, b"from tuimail");
        assert!(e.contains("Good signature from \"Ada Lindqvist <ada@example.com>\""), "{e}");

        // Detached signatures both ways, over a MIME part with CRLFs.
        let part = b"Content-Type: text/plain; charset=utf-8\r\n\r\nsigned, not sealed\r\n";
        let ours = sign_detached(part, &ada).unwrap();
        let sig_path = home.join("part.sig");
        let data_path = home.join("part.txt");
        std::fs::write(&sig_path, &ours).unwrap();
        std::fs::write(&data_path, part).unwrap();
        let (ok, _, e) = gpg(&["--verify", sig_path.to_str().unwrap(), data_path.to_str().unwrap()], b"");
        assert!(ok && e.contains("Good signature"), "{e}");
        let (ok, theirs, e) = gpg(&["--armor", "--local-user", "gee@example.org", "--detach-sign"], part);
        assert!(ok, "{e}");
        assert!(matches!(verify_detached(part, &theirs, &known), Verdict::Good { .. }));

        // A message signed in its text.
        let (ok, clear, e) = gpg(&["--local-user", "gee@example.org", "--clearsign"], b"plain words\n");
        assert!(ok, "{e}");
        let (text, verdict) =
            verify_cleartext(&format!("Hello,\n\n{}\nbye", String::from_utf8_lossy(&clear)), &known).unwrap();
        assert!(text.contains("plain words") && !text.contains("BEGIN PGP"), "{text}");
        assert!(matches!(verdict, Verdict::Good { .. }), "{verdict:?}");
    }
}
