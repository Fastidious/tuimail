//! Mail accounts: what the config says, which servers a provider uses, and
//! where passwords live (the system keychain, or a command you name).

use serde::Deserialize;

use crate::data::Addr;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Provider {
    Gmail,
    ICloud,
    Outlook,
    Imap,
}

impl Provider {
    pub fn parse(s: &str) -> Option<Provider> {
        match s.to_ascii_lowercase().replace(['-', '_', ' '], "").as_str() {
            "gmail" | "google" | "googlemail" => Some(Provider::Gmail),
            "icloud" | "apple" | "me" => Some(Provider::ICloud),
            "outlook" | "hotmail" | "live" | "microsoft" | "outlookcom" => Some(Provider::Outlook),
            "imap" | "other" => Some(Provider::Imap),
            _ => None,
        }
    }

    /// Guess from the address's domain.
    pub fn detect(address: &str) -> Provider {
        let domain = address.rsplit('@').next().unwrap_or("").to_ascii_lowercase();
        match domain.as_str() {
            "gmail.com" | "googlemail.com" => Provider::Gmail,
            "icloud.com" | "me.com" | "mac.com" => Provider::ICloud,
            "outlook.com" | "hotmail.com" | "live.com" | "msn.com" | "outlook.co.uk" | "hotmail.co.uk" => {
                Provider::Outlook
            }
            _ => Provider::Imap,
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Provider::Gmail => "Gmail",
            Provider::ICloud => "iCloud",
            Provider::Outlook => "Outlook",
            Provider::Imap => "IMAP",
        }
    }

    pub fn config_name(self) -> &'static str {
        match self {
            Provider::Gmail => "gmail",
            Provider::ICloud => "icloud",
            Provider::Outlook => "outlook",
            Provider::Imap => "imap",
        }
    }

    /// The IMAP server, for providers we know.
    pub fn server(self) -> Option<(&'static str, u16)> {
        match self {
            Provider::Gmail => Some(("imap.gmail.com", 993)),
            Provider::ICloud => Some(("imap.mail.me.com", 993)),
            Provider::Outlook => Some(("outlook.office365.com", 993)),
            Provider::Imap => None,
        }
    }

    /// The SMTP server, for providers we know. Port 465 is TLS from the
    /// start; 587 upgrades with STARTTLS.
    pub fn smtp_server(self) -> Option<(&'static str, u16)> {
        match self {
            Provider::Gmail => Some(("smtp.gmail.com", 465)),
            Provider::ICloud => Some(("smtp.mail.me.com", 587)),
            Provider::Outlook => Some(("smtp-mail.outlook.com", 587)),
            Provider::Imap => None,
        }
    }

    /// Whether the server puts a copy of what you send in Sent by itself.
    /// For the rest, tuimail looks before adding one.
    pub fn files_sent(self) -> bool {
        matches!(self, Provider::Gmail | Provider::Outlook)
    }

    /// Whether the server gives what you send a Message-ID of its own, so
    /// its copy in Sent can't be told by the one it was sent with.
    pub fn renames_sent(self) -> bool {
        self == Provider::Outlook
    }

    /// Where to make an app password.
    pub fn password_help(self) -> &'static str {
        match self {
            Provider::Gmail => "Make an app password at myaccount.google.com/apppasswords (needs 2-Step Verification).",
            Provider::ICloud => {
                "Make an app password at account.apple.com › Sign-In and Security › App-Specific Passwords."
            }
            Provider::Outlook => "No password: you sign in with your Microsoft account, in the browser.",
            Provider::Imap => "The password your provider gives mail apps (an app password).",
        }
    }
}

/// One `[[account]]` table in config.toml.
#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default)]
pub struct AccountConfig {
    pub name: Option<String>,
    pub address: String,
    /// Your name, as it shows in the From line of what you send.
    pub from_name: Option<String>,
    /// Other addresses its mail comes to, to send from as well: "a@b.c",
    /// or "Name <a@b.c>" to go by another name.
    pub aliases: Vec<String>,
    /// Folders and labels whose unread mail isn't counted, as the server
    /// names them.
    pub muted: Vec<String>,
    pub provider: Option<String>,
    /// "host" or "host:port" for provider = "imap". Port 993 is TLS from the
    /// start; 143 upgrades with STARTTLS. Plain text is never used.
    pub imap: Option<String>,
    /// "host" or "host:port" for sending. Port 465 (the default) is TLS
    /// from the start; any other port upgrades with STARTTLS.
    pub smtp: Option<String>,
    /// "tls" (from the first byte) or "starttls", for a server on a port
    /// that doesn't say which.
    pub smtp_security: Option<String>,
    pub username: Option<String>,
    /// A command that prints the password, instead of the keychain.
    pub password_command: Option<String>,
    pub signature: Option<String>,
    /// Trust this certificate authority (a PEM file) instead of the
    /// system's, for a server with its own certificates.
    pub ca_file: Option<String>,
    /// Outlook.com: your own app registration, instead of Thunderbird's.
    /// Give it a "Mobile and desktop" redirect of http://localhost and
    /// tuimail catches the sign-in itself.
    pub client_id: Option<String>,
}

/// How to sign in to a server, for one connection.
#[derive(Clone)]
pub enum Login {
    Password(String),
    /// An OAuth access token, sent with XOAUTH2.
    Bearer(String),
}

/// An account's other addresses, each once and without its own.
pub fn parse_aliases<'a>(list: impl Iterator<Item = &'a str>, address: &str) -> Result<Vec<Addr>, String> {
    let mut out: Vec<Addr> = Vec::new();
    for a in list.filter_map(Addr::parse) {
        if !a.looks_valid() {
            return Err(format!("“{}” isn't an email address, so it can't be an alias of {address}", a.full()));
        }
        let same = |x: &str| x.eq_ignore_ascii_case(&a.addr);
        if !same(address) && !out.iter().any(|x| same(&x.addr)) {
            out.push(a);
        }
    }
    Ok(out)
}

/// An account ready to connect.
#[derive(Clone, Debug)]
pub struct Account {
    pub name: String,
    pub address: String,
    pub from_name: String,
    pub aliases: Vec<Addr>,
    pub muted: Vec<String>,
    pub provider: Provider,
    pub host: String,
    pub port: u16,
    pub smtp_host: String,
    pub smtp_port: u16,
    /// TLS from the first byte, rather than STARTTLS.
    pub smtp_tls: bool,
    pub username: String,
    pub password_command: Option<String>,
    pub ca_file: Option<std::path::PathBuf>,
    /// Outlook.com's app registration, when it isn't Thunderbird's.
    pub client_id: Option<String>,
}

impl Account {
    pub fn from_config(c: &AccountConfig) -> Result<Account, String> {
        let address = c.address.trim().to_string();
        if !address.contains('@') {
            return Err(format!("account “{address}” needs an email address"));
        }
        let provider = match &c.provider {
            Some(p) => Provider::parse(p).ok_or_else(|| format!("unknown provider “{p}” for {address}"))?,
            None => Provider::detect(&address),
        };
        let (host, port) = match (&c.imap, provider.server()) {
            (Some(s), _) => parse_server(s, 993)?,
            (None, Some((h, p))) => (h.to_string(), p),
            (None, None) => return Err(format!("{address}: say which server, e.g. imap = \"imap.example.com\"")),
        };
        let (smtp_host, smtp_port) = match (&c.smtp, provider.smtp_server()) {
            (Some(s), _) => parse_server(s, 465)?,
            (None, Some((h, p))) => (h.to_string(), p),
            (None, None) => (guess_smtp(&host), 465),
        };
        let smtp_tls = match c.smtp_security.as_deref().map(str::to_ascii_lowercase).as_deref() {
            None => smtp_port == 465,
            Some("tls" | "ssl" | "implicit") => true,
            Some("starttls") => false,
            Some(other) => return Err(format!("{address}: smtp_security is “tls” or “starttls”, not “{other}”")),
        };
        Ok(Account {
            name: c.name.clone().unwrap_or_else(|| provider_default_name(provider, &address)),
            username: c.username.clone().unwrap_or_else(|| address.clone()),
            from_name: c.from_name.clone().unwrap_or_default().trim().to_string(),
            aliases: parse_aliases(c.aliases.iter().map(String::as_str), &address)?,
            muted: c.muted.clone(),
            address,
            provider,
            host,
            port,
            smtp_host,
            smtp_port,
            smtp_tls,
            password_command: c.password_command.clone(),
            ca_file: c.ca_file.as_deref().map(expand_home),
            client_id: c.client_id.as_deref().map(str::trim).filter(|s| !s.is_empty()).map(str::to_string),
        })
    }

    /// The app registration Outlook.com signs in with.
    pub fn client_id(&self) -> &str {
        self.client_id.as_deref().unwrap_or(crate::oauth::THUNDERBIRD)
    }

    /// Port 143 starts in plain text and upgrades with STARTTLS; anything
    /// else is TLS from the first byte.
    pub fn starttls(&self) -> bool {
        self.port == 143
    }

    /// STARTTLS (and tuimail won't go on without it), rather than TLS from
    /// the first byte: port 465 unless `smtp_security` says otherwise.
    pub fn smtp_starttls(&self) -> bool {
        !self.smtp_tls
    }

    /// The password, from `password_command` or the keychain.
    pub fn password(&self) -> Result<String, String> {
        if let Some(cmd) = &self.password_command {
            let out = std::process::Command::new("/bin/sh")
                .arg("-c")
                .arg(cmd)
                .stdin(std::process::Stdio::null())
                .output()
                .map_err(|e| format!("couldn't run password_command: {e}"))?;
            if !out.status.success() {
                return Err(format!("password_command for {} failed", self.address));
            }
            let s = String::from_utf8_lossy(&out.stdout);
            return Ok(s.lines().next().unwrap_or("").to_string());
        }
        keychain::get(&self.address)
    }
}

fn provider_default_name(p: Provider, address: &str) -> String {
    match p {
        Provider::Imap => {
            let domain = address.rsplit('@').next().unwrap_or(address);
            let base = domain.split('.').next().unwrap_or(domain);
            let mut c = base.chars();
            match c.next() {
                Some(f) => f.to_uppercase().collect::<String>() + c.as_str(),
                None => domain.to_string(),
            }
        }
        _ => p.name().to_string(),
    }
}

fn expand_home(p: &str) -> std::path::PathBuf {
    match (p.strip_prefix("~/"), std::env::var_os("HOME")) {
        (Some(rest), Some(h)) => std::path::PathBuf::from(h).join(rest),
        _ => std::path::PathBuf::from(p),
    }
}

pub fn parse_server(s: &str, default_port: u16) -> Result<(String, u16), String> {
    let s = s.trim();
    match s.rsplit_once(':') {
        Some((h, p)) if !h.is_empty() => {
            let port = p.parse().map_err(|_| format!("bad port in “{s}”"))?;
            Ok((h.to_string(), port))
        }
        _ if !s.is_empty() => Ok((s.to_string(), default_port)),
        _ => Err("empty server name".into()),
    }
}

/// The usual name of the sending server next to an IMAP server:
/// imap.example.com → smtp.example.com.
pub fn guess_smtp(imap_host: &str) -> String {
    match imap_host.split_once('.') {
        Some(("imap" | "imaps" | "mail" | "imap-mail", rest)) if rest.contains('.') => format!("smtp.{rest}"),
        _ => imap_host.to_string(),
    }
}

/// Passwords in the system keychain: macOS Keychain, or the Secret Service
/// (GNOME Keyring, KWallet) on Linux. Call from a plain thread, not from
/// inside the async runtime.
pub mod keychain {
    const SERVICE: &str = "tuimail";

    pub fn get(address: &str) -> Result<String, String> {
        let entry = keyring::Entry::new(SERVICE, address).map_err(|e| e.to_string())?;
        entry.get_password().map_err(|e| match e {
            keyring::Error::NoEntry => format!("no password saved for {address}"),
            other => format!("keychain: {other}"),
        })
    }

    pub fn set(address: &str, password: &str) -> Result<(), String> {
        let entry = keyring::Entry::new(SERVICE, address).map_err(|e| e.to_string())?;
        entry.set_password(password).map_err(|e| format!("keychain: {e}"))
    }

    /// Take an entry out; one that isn't there is fine.
    pub fn delete(address: &str) -> Result<(), String> {
        let entry = keyring::Entry::new(SERVICE, address).map_err(|e| e.to_string())?;
        match entry.delete_credential() {
            Ok(()) | Err(keyring::Error::NoEntry) => Ok(()),
            Err(e) => Err(format!("keychain: {e}")),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detects_and_fills_in() {
        assert_eq!(Provider::detect("a@gmail.com"), Provider::Gmail);
        assert_eq!(Provider::detect("a@me.com"), Provider::ICloud);
        assert_eq!(Provider::detect("a@hotmail.com"), Provider::Outlook);
        let a = Account::from_config(&AccountConfig { address: "me@icloud.com".into(), ..Default::default() }).unwrap();
        assert_eq!((a.host.as_str(), a.port, a.name.as_str()), ("imap.mail.me.com", 993, "iCloud"));
        let c = AccountConfig {
            address: "me@fastmail.example".into(),
            imap: Some("imap.fastmail.example:143".into()),
            ..Default::default()
        };
        let a = Account::from_config(&c).unwrap();
        assert_eq!((a.port, a.name.as_str(), a.provider), (143, "Fastmail", Provider::Imap));
        assert_eq!((a.smtp_host.as_str(), a.smtp_port), ("smtp.fastmail.example", 465), "guessed from IMAP");
        let c = AccountConfig { address: "me@nowhere.example".into(), ..Default::default() };
        assert!(Account::from_config(&c).is_err());
        let a = Account::from_config(&AccountConfig { address: "me@icloud.com".into(), ..Default::default() }).unwrap();
        assert_eq!((a.smtp_host.as_str(), a.smtp_port, a.smtp_starttls()), ("smtp.mail.me.com", 587, true));
        let c = AccountConfig {
            address: "me@home.example".into(),
            imap: Some("home.example".into()),
            smtp: Some("relay.home.example:2525".into()),
            from_name: Some(" Sam Rivera ".into()),
            ..Default::default()
        };
        let a = Account::from_config(&c).unwrap();
        assert_eq!(
            (a.smtp_host.as_str(), a.smtp_port, a.from_name.as_str()),
            ("relay.home.example", 2525, "Sam Rivera")
        );
        assert!(a.smtp_starttls(), "2525 says nothing, so STARTTLS");
        let c = AccountConfig { smtp_security: Some("tls".into()), ..c };
        assert!(!Account::from_config(&c).unwrap().smtp_starttls());
        let c = AccountConfig { smtp_security: Some("plain".into()), ..c };
        assert!(Account::from_config(&c).is_err(), "no plain text");
        assert_eq!(guess_smtp("home.example"), "home.example");
        assert_eq!(guess_smtp("mail.home.example"), "smtp.home.example");
    }
}

/// The Linux pieces for real: Secret Service on the session bus, and
/// xdg-open. Only in a throwaway container (TUIMAIL_LINUX_CONTAINER=1),
/// never against a desktop's own keyring.
#[cfg(all(test, target_os = "linux"))]
mod linux {
    #[test]
    #[ignore]
    fn the_keyring_and_the_opener() {
        if std::env::var("TUIMAIL_LINUX_CONTAINER").as_deref() != Ok("1") {
            return;
        }
        let name = format!("tuimail-test-{}@localhost", std::process::id());
        // As the app does it: off any async runtime, on a thread of its own.
        let n = name.clone();
        let r = std::thread::spawn(move || {
            super::keychain::set(&n, "pässwörd")?;
            let got = super::keychain::get(&n)?;
            super::keychain::delete(&n)?;
            let gone = super::keychain::get(&n).is_err();
            super::keychain::delete(&n)?; // twice is fine
            Ok::<_, String>((got, gone))
        })
        .join()
        .unwrap();
        assert_eq!(r, Ok(("pässwörd".to_string(), true)));

        // xdg-open gets the file and tuimail doesn't wait for it.
        let log = std::env::temp_dir().join("xdg-open.log");
        let _ = std::fs::remove_file(&log);
        let t = std::time::Instant::now();
        assert!(crate::app::spawn_opener("/tmp/some file.txt"));
        assert!(t.elapsed() < std::time::Duration::from_secs(1), "it doesn't wait");
        for _ in 0..50 {
            if log.exists() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
        assert_eq!(std::fs::read_to_string(&log).unwrap().trim(), "/tmp/some file.txt");
    }
}
