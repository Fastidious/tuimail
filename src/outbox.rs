//! Messages on their way out, kept on disk until the server has them and a
//! copy is in Sent. They live with your data, not the cache, so clearing
//! the cache can't lose them, and a quit or crash only delays them.
//!
//! Each message is two files: `<id>.eml`, the message as it will be filed
//! in Sent (Bcc included), and `<id>.toml`, where it stands.

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Stage {
    /// To send when `due` comes.
    #[default]
    Waiting,
    /// The server refused it; it waits for you to change something.
    Stuck,
    /// Sent; a copy still has to go in Sent.
    Sent,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Item {
    #[serde(skip)]
    pub id: String,
    /// The sending account's address.
    pub account: String,
    /// The envelope: who it's from and every recipient, Bcc included.
    pub sender: String,
    pub rcpts: Vec<String>,
    pub message_id: String,
    /// Cache key of the message this answers, to mark it replied.
    pub reply_key: i64,
    /// Unix seconds: not before then.
    pub due: i64,
    pub attempts: u32,
    pub stage: Stage,
    /// What went wrong last time.
    pub error: String,
}

/// $XDG_DATA_HOME/tuimail, ~/Library/Application Support/tuimail on macOS,
/// or ~/.local/share/tuimail.
pub fn data_dir() -> Option<PathBuf> {
    if let Some(x) = std::env::var_os("XDG_DATA_HOME").map(PathBuf::from).filter(|p| p.is_absolute()) {
        return Some(x.join("tuimail"));
    }
    let home = PathBuf::from(std::env::var_os("HOME")?);
    if cfg!(target_os = "macos") {
        Some(home.join("Library/Application Support/tuimail"))
    } else {
        Some(home.join(".local/share/tuimail"))
    }
}

pub struct Outbox {
    dir: PathBuf,
}

fn private_dir(dir: &Path) -> Result<(), String> {
    std::fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700));
    }
    Ok(())
}

/// Write a file whole or not at all, readable only by you.
fn write_atomic(path: &Path, bytes: &[u8]) -> Result<(), String> {
    use std::io::Write;
    let tmp = path.with_extension("tmp");
    let mut opts = std::fs::OpenOptions::new();
    opts.write(true).create(true).truncate(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    let mut f = opts.open(&tmp).map_err(|e| format!("{}: {e}", tmp.display()))?;
    f.write_all(bytes).and_then(|_| f.sync_all()).map_err(|e| format!("{}: {e}", tmp.display()))?;
    std::fs::rename(&tmp, path).map_err(|e| format!("{}: {e}", path.display()))
}

/// Ids become file names, so only these characters.
fn safe_id(id: &str) -> bool {
    !id.is_empty() && id.len() <= 64 && id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
}

impl Outbox {
    pub fn open(dir: PathBuf) -> Result<Outbox, String> {
        private_dir(&dir)?;
        Ok(Outbox { dir })
    }

    pub fn open_default() -> Result<Outbox, String> {
        Outbox::open(data_dir().ok_or("no home directory")?.join("outbox"))
    }

    fn path(&self, id: &str, ext: &str) -> Result<PathBuf, String> {
        if !safe_id(id) {
            return Err(format!("bad outbox id {id:?}"));
        }
        Ok(self.dir.join(format!("{id}.{ext}")))
    }

    /// Keep a new message: its bytes first, so a meta file always has them.
    pub fn put(&self, item: &Item, raw: &[u8]) -> Result<(), String> {
        write_atomic(&self.path(&item.id, "eml")?, raw)?;
        self.save(item)
    }

    /// Record where a message stands.
    pub fn save(&self, item: &Item) -> Result<(), String> {
        let text = toml::to_string(item).map_err(|e| e.to_string())?;
        write_atomic(&self.path(&item.id, "toml")?, text.as_bytes())
    }

    pub fn raw(&self, id: &str) -> Result<Vec<u8>, String> {
        let p = self.path(id, "eml")?;
        std::fs::read(&p).map_err(|e| format!("{}: {e}", p.display()))
    }

    pub fn remove(&self, id: &str) {
        for ext in ["toml", "eml"] {
            if let Ok(p) = self.path(id, ext) {
                let _ = std::fs::remove_file(p);
            }
        }
    }

    /// Everything waiting, oldest first. A message whose bytes are missing
    /// can't be sent, so it isn't listed.
    pub fn list(&self) -> Vec<Item> {
        let Ok(entries) = std::fs::read_dir(&self.dir) else { return Vec::new() };
        let mut out: Vec<Item> = entries
            .flatten()
            .filter_map(|e| {
                let p = e.path();
                let id = p.file_stem()?.to_str()?.to_string();
                if p.extension()? != "toml" || !safe_id(&id) || !self.dir.join(format!("{id}.eml")).exists() {
                    return None;
                }
                let mut item: Item = toml::from_str(&std::fs::read_to_string(&p).ok()?).ok()?;
                item.id = id;
                Some(item)
            })
            .collect();
        out.sort_by(|a, b| a.due.cmp(&b.due).then_with(|| a.id.cmp(&b.id)));
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keeps_messages_until_removed() {
        let dir = std::env::temp_dir().join(format!("tuimail-outbox-{}", crate::mime::token()));
        let ob = Outbox::open(dir.clone()).unwrap();
        let mut item = Item {
            id: "a1b2".into(),
            account: "me@here.example".into(),
            sender: "me@here.example".into(),
            rcpts: vec!["ada@there.example".into(), "hidden@there.example".into()],
            message_id: "<x@here.example>".into(),
            due: 100,
            ..Default::default()
        };
        ob.put(&item, b"Subject: hi\r\n\r\nhello\r\n").unwrap();
        item.attempts = 2;
        item.error = "smtp.here.example didn't answer".into();
        ob.save(&item).unwrap();
        let other = Item { id: "c3".into(), due: 50, stage: Stage::Sent, ..Default::default() };
        ob.put(&other, b"x").unwrap();
        // Bytes without their meta file, and a file name that's no id.
        std::fs::write(dir.join("orphan.eml"), b"x").unwrap();
        std::fs::write(dir.join("..evil.toml"), b"account = 'x'").unwrap();
        let listed = Outbox::open(dir.clone()).unwrap().list();
        assert_eq!(listed, vec![other, item.clone()]);
        assert_eq!(ob.raw("a1b2").unwrap(), b"Subject: hi\r\n\r\nhello\r\n");
        assert!(ob.raw("../x").is_err());
        ob.remove("a1b2");
        assert_eq!(ob.list().len(), 1);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(dir.join("c3.eml")).unwrap().permissions().mode();
            assert_eq!(mode & 0o077, 0, "only you can read it");
        }
        let _ = std::fs::remove_dir_all(dir);
    }
}
