//! The troubleshooting log, `--log FILE`: what tuimail did and when, for a
//! bug report. Never what anyone wrote: no subjects, bodies, names or
//! addresses, and no passwords or tokens. Accounts appear by number and
//! server; folders by their role.

use std::fmt;
use std::io::Write;
use std::sync::{Mutex, OnceLock};

static LOG: OnceLock<Mutex<std::fs::File>> = OnceLock::new();

/// Start writing to `path`, after what's there. Only you can read it.
pub fn open(path: &std::path::Path) -> std::io::Result<()> {
    let mut opts = std::fs::OpenOptions::new();
    opts.create(true).append(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    let file = opts.open(path)?;
    let _ = LOG.set(Mutex::new(file));
    note(format_args!(
        "tuimail {} on {} {} · TERM={} TERM_PROGRAM={}",
        env!("CARGO_PKG_VERSION"),
        std::env::consts::OS,
        std::env::consts::ARCH,
        std::env::var("TERM").unwrap_or_default(),
        std::env::var("TERM_PROGRAM").unwrap_or_default(),
    ));
    Ok(())
}

pub fn on() -> bool {
    LOG.get().is_some()
}

pub fn note(what: fmt::Arguments) {
    let Some(file) = LOG.get() else { return };
    let line = format!("{} {}\n", chrono::Local::now().format("%Y-%m-%d %H:%M:%S%.3f"), what);
    if let Ok(mut f) = file.lock() {
        let _ = f.write_all(line.as_bytes());
    }
}

/// `note!("connected to {host}")`, costing nothing when there's no log.
#[macro_export]
macro_rules! note {
    ($($t:tt)*) => {
        if $crate::log::on() {
            $crate::log::note(format_args!($($t)*));
        }
    };
}

/// An error from a server or the network, with any address in it hidden:
/// servers like to repeat them back ("550 <you@example.org> unknown").
pub fn scrub(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for (i, word) in text.split(' ').enumerate() {
        if i > 0 {
            out.push(' ');
        }
        if word.contains('@') {
            let keep: String =
                word.chars().filter(|c| matches!(c, '<' | '>' | '(' | ')' | '"' | ',' | '.' | ':')).collect();
            let (open, close): (String, String) = (
                keep.chars().take_while(|c| matches!(c, '<' | '(' | '"')).collect(),
                word.chars()
                    .rev()
                    .take_while(|c| matches!(c, '>' | ')' | '"' | ',' | '.' | ':'))
                    .collect::<String>()
                    .chars()
                    .rev()
                    .collect(),
            );
            out.push_str(&open);
            out.push_str("…@…");
            out.push_str(&close);
        } else {
            out.push_str(word);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn addresses_are_hidden() {
        assert_eq!(scrub("550 5.1.1 <ada@example.org>: unknown"), "550 5.1.1 <…@…>: unknown");
        assert_eq!(scrub("login as me@x.example, refused."), "login as …@…, refused.");
        assert_eq!(scrub("connection reset by peer"), "connection reset by peer");
    }
}
