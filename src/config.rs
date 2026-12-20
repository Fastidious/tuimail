//! ~/.config/tuimail/config.toml (or $XDG_CONFIG_HOME/tuimail/config.toml).

use std::collections::HashMap;
use std::path::PathBuf;

use serde::Deserialize;

use crate::account::AccountConfig;
use crate::keys::KeyList;

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
pub struct Config {
    pub theme: Option<String>,
    pub icons: Option<String>,
    pub color: Option<String>,
    pub threaded: Option<bool>,
    /// The reader's full header, rather than the short one.
    pub full_header: Option<bool>,
    /// Open with the message, or the compose window, maximised.
    pub maximise_reading: Option<bool>,
    pub maximise_writing: Option<bool>,
    /// Show the folders panel (default true).
    pub folders: Option<bool>,
    /// Width of the folders panel, in columns.
    pub folders_width: Option<u16>,
    /// How much of the right side the message list takes, in percent.
    pub list_height: Option<u16>,
    /// "top" (default) or "bottom": where your reply goes relative to the quote.
    pub reply: Option<String>,
    /// Seconds a sent message waits so undo can take it back (0 to 60).
    pub send_delay: Option<u64>,
    /// Show the HTML of messages that also have plain text.
    pub prefer_html: Option<bool>,
    /// Send an HTML part made from your Markdown along with the text
    /// (default true), or plain text only.
    pub send_html: Option<bool>,
    /// Send your public PGP key in an Autocrypt header (default true).
    pub autocrypt: Option<bool>,
    /// New mail on the desktop: "on" (who and what), "private" or "off".
    pub notifications: Option<String>,
    /// How pictures are drawn: auto, kitty, iterm, sixel, blocks or off.
    pub images: Option<String>,
    /// "ask" (default): pictures from the web load when you ask; "never".
    pub remote_images: Option<String>,
    /// Mark misspelt words as you write (default true).
    pub spelling: Option<bool>,
    /// The dictionaries to check against: en_GB, en_US, or ones you add.
    /// Left out, the system's language decides.
    pub languages: Option<KeyList>,
    /// Signature per sending address.
    pub signatures: HashMap<String, String>,
    pub keys: HashMap<String, KeyList>,
    /// `[[account]]` tables, in the order they appear.
    pub account: Vec<AccountConfig>,
}

pub fn path() -> Option<PathBuf> {
    let base = std::env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".config")))?;
    Some(base.join("tuimail").join("config.toml"))
}

/// A path with the home directory shown as ~.
pub fn shown(p: &std::path::Path) -> String {
    let s = p.to_string_lossy().into_owned();
    match std::env::var("HOME") {
        Ok(h) if !h.is_empty() && s.starts_with(&h) => format!("~{}", &s[h.len()..]),
        _ => s,
    }
}

/// Add an `[[account]]` table to the config file, keeping everything else
/// in it as it was.
pub fn append_account(a: &AccountConfig) -> Result<PathBuf, String> {
    let path = path().ok_or("no home directory")?;
    append_account_to(&path, a)?;
    Ok(path)
}

fn append_account_to(path: &std::path::Path, a: &AccountConfig) -> Result<(), String> {
    use toml_edit::{ArrayOfTables, DocumentMut, Item, Table, value};
    let path = path.to_path_buf();
    let text = match std::fs::read_to_string(&path) {
        Ok(t) => t,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => String::new(),
        Err(e) => return Err(e.to_string()),
    };
    let mut doc: DocumentMut = text.parse().map_err(|e| format!("{}: {e}", shown(&path)))?;
    let list = doc
        .entry("account")
        .or_insert(Item::ArrayOfTables(ArrayOfTables::new()))
        .as_array_of_tables_mut()
        .ok_or("“account” in the config isn't a list of [[account]] tables")?;
    let mut t = Table::new();
    if let Some(n) = &a.from_name {
        t["from_name"] = value(n.as_str());
    }
    t["address"] = value(a.address.as_str());
    if let Some(p) = &a.provider {
        t["provider"] = value(p.as_str());
    }
    if let Some(s) = &a.imap {
        t["imap"] = value(s.as_str());
    }
    if let Some(s) = &a.smtp {
        t["smtp"] = value(s.as_str());
    }
    if let Some(u) = &a.username {
        t["username"] = value(u.as_str());
    }
    list.push(t);
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    }
    std::fs::write(&path, doc.to_string()).map_err(|e| e.to_string())?;
    Ok(())
}

/// Change the config file with toml_edit, keeping everything else in it
/// as it was.
fn edit_config(
    path: &std::path::Path,
    f: impl FnOnce(&mut toml_edit::DocumentMut) -> Result<(), String>,
) -> Result<(), String> {
    let text = match std::fs::read_to_string(path) {
        Ok(t) => t,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => String::new(),
        Err(e) => return Err(e.to_string()),
    };
    let mut doc: toml_edit::DocumentMut = text.parse().map_err(|e| format!("{}: {e}", shown(path)))?;
    f(&mut doc)?;
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    }
    // Written beside it, then moved over it: never half a file.
    let tmp = path.with_extension("toml.new");
    std::fs::write(&tmp, doc.to_string()).map_err(|e| e.to_string())?;
    std::fs::rename(&tmp, path).map_err(|e| e.to_string())
}

/// A value to write back to the config file.
pub enum Setting {
    Text(String),
    Flag(bool),
    Number(i64),
}

/// Write settings chosen in the app into the config file, so it opens
/// the same way next time. Each keeps its place and comments if it's
/// already there; anything else in the file stays as it was.
pub fn remember(settings: &[(&str, Setting)]) -> Result<(), String> {
    remember_in(&path().ok_or("no home directory")?, settings)
}

fn remember_in(path: &std::path::Path, settings: &[(&str, Setting)]) -> Result<(), String> {
    edit_config(path, |doc| {
        for (key, v) in settings {
            let new: toml_edit::Value = match v {
                Setting::Text(s) => s.as_str().into(),
                Setting::Flag(b) => (*b).into(),
                Setting::Number(n) => (*n).into(),
            };
            match doc.get_mut(key).and_then(|i| i.as_value_mut()) {
                Some(old) => {
                    let decor = old.decor().clone();
                    *old = new;
                    *old.decor_mut() = decor;
                }
                None => {
                    doc.insert(key, toml_edit::Item::Value(new));
                }
            }
        }
        Ok(())
    })
}

/// Write each account's muted folders into its table.
pub fn remember_muted(accounts: &[(&str, &[String])]) -> Result<(), String> {
    remember_muted_in(&path().ok_or("no home directory")?, accounts)
}

fn remember_muted_in(path: &std::path::Path, accounts: &[(&str, &[String])]) -> Result<(), String> {
    edit_config(path, |doc| {
        for (address, muted) in accounts {
            let Some(t) = account_table(doc, address) else {
                if muted.is_empty() {
                    continue;
                }
                return Err(format!("{address} isn't in the config"));
            };
            let was = t.get("muted").and_then(|i| i.as_array());
            if was.is_some_and(|a| a.iter().map(|v| v.as_str()).eq(muted.iter().map(|m| Some(m.as_str())))) {
                continue;
            }
            if muted.is_empty() {
                t.remove("muted");
            } else {
                t["muted"] = toml_edit::value(muted.iter().map(String::as_str).collect::<toml_edit::Array>());
            }
        }
        Ok(())
    })
}

/// The [[account]] table for an address.
fn account_table<'a>(doc: &'a mut toml_edit::DocumentMut, address: &str) -> Option<&'a mut toml_edit::Table> {
    doc.get_mut("account")?
        .as_array_of_tables_mut()?
        .iter_mut()
        .find(|t| t.get("address").and_then(|v| v.as_str()).is_some_and(|a| a.eq_ignore_ascii_case(address)))
}

/// Take an account out of the config file.
pub fn remove_account(address: &str) -> Result<(), String> {
    remove_account_from(&path().ok_or("no home directory")?, address)
}

fn remove_account_from(path: &std::path::Path, address: &str) -> Result<(), String> {
    edit_config(path, |doc| {
        let list =
            doc.get_mut("account").and_then(|i| i.as_array_of_tables_mut()).ok_or("no accounts in the config")?;
        let before = list.len();
        list.retain(|t| !t.get("address").and_then(|v| v.as_str()).is_some_and(|a| a.eq_ignore_ascii_case(address)));
        if list.len() == before {
            return Err(format!("{address} isn't in the config"));
        }
        if list.is_empty() {
            doc.remove("account");
        }
        Ok(())
    })
}

/// An account's name, how you appear in From and its signature, and its
/// aliases with theirs.
pub fn set_account_details(
    address: &str,
    name: &str,
    from_name: &str,
    aliases: &[crate::data::Alias],
    signature: &str,
) -> Result<(), String> {
    set_account_details_in(&path().ok_or("no home directory")?, address, name, from_name, aliases, signature)
}

fn set_account_details_in(
    path: &std::path::Path,
    address: &str,
    name: &str,
    from_name: &str,
    aliases: &[crate::data::Alias],
    signature: &str,
) -> Result<(), String> {
    use toml_edit::{Item, Table, value};
    edit_config(path, |doc| {
        let t = account_table(doc, address).ok_or_else(|| format!("{address} isn't in the config"))?;
        for (key, v) in [("name", name), ("from_name", from_name)] {
            if v.trim().is_empty() {
                t.remove(key);
            } else {
                t[key] = value(v.trim());
            }
        }
        if aliases.is_empty() {
            t.remove("aliases");
        } else {
            t["aliases"] = value(aliases.iter().map(|a| a.addr.full()).collect::<toml_edit::Array>());
        }
        let sigs = doc.entry("signatures").or_insert(Item::Table(Table::new()));
        let sigs = sigs.as_table_mut().ok_or("“signatures” in the config isn't a table")?;
        let own = Some(signature.trim_end()).filter(|s| !s.is_empty());
        let all = std::iter::once((address, own));
        for (address, sig) in all.chain(aliases.iter().map(|a| (a.addr.addr.as_str(), a.signature.as_deref()))) {
            // However it was written, and left alone if it's the same.
            let key =
                sigs.iter().map(|(k, _)| k).find(|k| k.eq_ignore_ascii_case(address)).unwrap_or(address).to_string();
            match sig {
                None => {
                    sigs.remove(&key);
                }
                Some(s) if sigs.get(&key).and_then(Item::as_str) == Some(s) => {}
                Some(s) => sigs[&key] = value(s),
            }
        }
        Ok(())
    })
}

/// Load the config. A missing file is fine; a broken one is reported and
/// ignored so the app still starts.
pub fn load() -> (Config, Vec<String>) {
    let Some(path) = path() else {
        return (Config::default(), Vec::new());
    };
    let text = match std::fs::read_to_string(&path) {
        Ok(t) => t,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return (Config::default(), Vec::new()),
        Err(e) => return (Config::default(), vec![format!("couldn't read {}: {e}", path.display())]),
    };
    match toml::from_str::<Config>(&text) {
        Ok(c) => (c, Vec::new()),
        Err(e) => {
            let first = e.to_string().lines().next().unwrap_or_default().to_string();
            (Config::default(), vec![format!("config.toml ignored: {first}")])
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn accounts_come_out_and_change_with_the_rest_kept() {
        let dir = std::env::temp_dir().join(format!("tuimail-cfg-edit-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("config.toml");
        std::fs::write(
            &path,
            "# my settings\ntheme = \"paper\"  # warm\n\n[[account]]\naddress = \"a@example.com\"\n\n[[account]]\nname = \"Work\"\naddress = \"B@example.com\"\n",
        )
        .unwrap();
        let alias = |name: &str, addr: &str, sig: Option<&str>| crate::data::Alias {
            addr: crate::data::Addr::new(name, addr),
            signature: sig.map(str::to_string),
        };
        let aliases = [alias("", "s@example.com", Some("The desk")), alias("Sam R", "sr@example.com", None)];
        set_account_details_in(&path, "b@example.com", "Studio", "Sam Rivera", &aliases, "Sam\nStudio — type").unwrap();
        let c: Config = toml::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!(c.account[1].name.as_deref(), Some("Studio"));
        assert_eq!(c.account[1].from_name.as_deref(), Some("Sam Rivera"));
        assert_eq!(c.account[1].aliases, ["s@example.com", "Sam R <sr@example.com>"]);
        assert_eq!(c.signatures.get("s@example.com").map(String::as_str), Some("The desk"));
        assert_eq!(c.signatures.len(), 2, "an alias without one has none written");
        let aliases = [alias("", "S@example.com", None)];
        set_account_details_in(&path, "b@example.com", "Studio", "Sam Rivera", &aliases, "Sam\nStudio — type").unwrap();
        let c: Config = toml::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!(c.signatures.keys().collect::<Vec<_>>(), ["b@example.com"]);
        assert_eq!(c.signatures.get("b@example.com").map(String::as_str), Some("Sam\nStudio — type"));
        remove_account_from(&path, "A@EXAMPLE.COM").unwrap();
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(text.contains("# my settings") && text.contains("# warm"), "comments kept: {text}");
        let c: Config = toml::from_str(&text).unwrap();
        assert_eq!(c.account.len(), 1);
        assert_eq!(c.account[0].address, "B@example.com");
        assert!(remove_account_from(&path, "a@example.com").is_err(), "gone already");
        remove_account_from(&path, "b@example.com").unwrap();
        let c: Config = toml::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        assert!(c.account.is_empty());
        assert_eq!(c.theme.as_deref(), Some("paper"));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn muted_folders_go_into_their_accounts_table() {
        let dir = std::env::temp_dir().join(format!("tuimail-cfg-muted-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("config.toml");
        let before = "# mine\n[[account]]\naddress = \"a@example.com\"  # home\n\n[[account]]\naddress = \"B@example.com\"\n\n[signatures]\n";
        std::fs::write(&path, before).unwrap();
        let muted = ["INBOX".to_string(), "Work/Entw&APw-rfe".to_string()];
        remember_muted_in(&path, &[("a@example.com", &[]), ("b@example.com", &muted)]).unwrap();
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(text.contains("# mine") && text.contains("# home"), "comments kept: {text}");
        let c: Config = toml::from_str(&text).unwrap();
        assert!(c.account[0].muted.is_empty());
        assert_eq!(c.account[1].muted, muted);
        // None left: the file is as it was.
        remember_muted_in(&path, &[("b@example.com", &[])]).unwrap();
        assert_eq!(std::fs::read_to_string(&path).unwrap(), before);
        // An account that's gone from the file matters only if there's something to write.
        assert!(remember_muted_in(&path, &[("c@example.com", &[])]).is_ok());
        assert!(remember_muted_in(&path, &[("c@example.com", &muted)]).is_err());
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn choices_go_into_the_file_and_the_rest_stays() {
        let dir = std::env::temp_dir().join(format!("tuimail-cfg-remember-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("config.toml");
        // A file that isn't there yet is made.
        remember_in(&path, &[("theme", Setting::Text("mono".into()))]).unwrap();
        let c: Config = toml::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!(c.theme.as_deref(), Some("mono"));
        std::fs::write(
            &path,
            "# my settings\ntheme = \"paper\"  # warm\nicons = \"unicode\"\n\n[keys]\narchive = [\"ctrl+e\"]\n\n[[account]]\naddress = \"a@example.com\"\n",
        )
        .unwrap();
        remember_in(
            &path,
            &[
                ("theme", Setting::Text("tokyo-night".into())),
                ("threaded", Setting::Flag(true)),
                ("full_header", Setting::Flag(true)),
                ("folders_width", Setting::Number(30)),
            ],
        )
        .unwrap();
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(text.contains("# my settings") && text.contains("# warm"), "comments kept: {text}");
        assert!(text.find("threaded").unwrap() < text.find("[keys]").unwrap(), "new ones go with the others: {text}");
        let c: Config = toml::from_str(&text).unwrap();
        assert_eq!(c.theme.as_deref(), Some("tokyo-night"));
        assert_eq!(c.icons.as_deref(), Some("unicode"));
        assert_eq!((c.threaded, c.full_header, c.folders_width), (Some(true), Some(true), Some(30)));
        assert_eq!(c.account.len(), 1);
        assert!(c.keys.contains_key("archive"));
        // A file that doesn't read as TOML is left alone.
        std::fs::write(&path, "theme = = broken").unwrap();
        assert!(remember_in(&path, &[("theme", Setting::Text("mono".into()))]).is_err());
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "theme = = broken");
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn parses_example() {
        let c: Config = toml::from_str(include_str!("../examples/config.toml")).unwrap();
        assert_eq!(c.theme.as_deref(), Some("lantern"));
        assert!(c.keys.contains_key("archive"));
        assert_eq!(c.spelling, Some(true));
        // One language needs no list.
        for (text, want) in [("\"en_GB\"", vec!["en_GB"]), ("[\"en_GB\", \"es_ES\"]", vec!["en_GB", "es_ES"])] {
            let c: Config = toml::from_str(&format!("languages = {text}")).unwrap();
            assert_eq!(c.languages.unwrap().list(), want);
        }
        // Every action that can have a key is named.
        let named = include_str!("../examples/config.toml");
        for a in crate::keys::Action::ALL {
            assert!(named.contains(a.name()), "{}", a.name());
        }
    }

    #[test]
    fn adds_an_account_and_keeps_the_rest() {
        let dir = std::env::temp_dir().join(format!("tuimail-cfg-{}", std::process::id()));
        let path = dir.join("config.toml");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(&path, "# my settings\ntheme = \"paper\"  # calm\n").unwrap();
        let a = AccountConfig {
            address: "me@fastmail.example".into(),
            provider: Some("imap".into()),
            imap: Some("imap.fastmail.example".into()),
            ..Default::default()
        };
        append_account_to(&path, &a).unwrap();
        append_account_to(
            &path,
            &AccountConfig { address: "me@gmail.com".into(), provider: Some("gmail".into()), ..Default::default() },
        )
        .unwrap();
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(text.starts_with("# my settings\ntheme = \"paper\"  # calm"), "{text}");
        let cfg: Config = toml::from_str(&text).unwrap();
        assert_eq!(cfg.account.len(), 2);
        assert_eq!(cfg.account[0].imap.as_deref(), Some("imap.fastmail.example"));
        assert_eq!(cfg.theme.as_deref(), Some("paper"));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
