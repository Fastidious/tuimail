//! When tuimail itself breaks: the terminal goes back as it was, and a
//! report is written that holds no mail, for a bug report.
//!
//! A break in an account's sync thread leaves the rest running: that
//! account stops, the screen says so, and Ctrl+R starts it again.

use std::path::PathBuf;
use std::sync::Mutex;

/// Reports from threads other than the screen's, for it to tell you about.
static REPORTS: Mutex<Vec<PathBuf>> = Mutex::new(Vec::new());

/// Text quoted in a panic (`…`) can be anything, mail included: dropped.
/// Addresses go too.
pub fn scrub(what: &str) -> String {
    let mut out = String::new();
    let mut quoted = false;
    for c in what.chars() {
        if c == '`' {
            if !quoted {
                out.push_str("`…`");
            }
            quoted = !quoted;
        } else if !quoted {
            out.push(c);
        }
    }
    crate::log::scrub(&out)
}

fn message(info: &std::panic::PanicHookInfo) -> String {
    let p = info.payload();
    p.downcast_ref::<&str>()
        .map(|s| s.to_string())
        .or_else(|| p.downcast_ref::<String>().cloned())
        .unwrap_or_else(|| "(no message)".into())
}

/// Where reports go: crashes/ in the data folder.
fn folder() -> Option<PathBuf> {
    crate::outbox::data_dir().map(|d| d.join("crashes"))
}

/// The report's text: what broke and where, and the program's state of
/// mind (its backtrace), never what it was showing.
pub fn report(ui: bool, what: &str, place: &str, backtrace: &str) -> String {
    format!(
        "tuimail {} crash report\n\
         when:     {}\n\
         system:   {} {}\n\
         terminal: TERM={} TERM_PROGRAM={}\n\
         in:       {}\n\
         at:       {place}\n\
         what:     {what}\n\
         \n\
         This report holds no mail, names or addresses. If you send it\n\
         with a bug report, say what you were doing when it happened.\n\
         \n\
         backtrace:\n{backtrace}\n",
        env!("CARGO_PKG_VERSION"),
        chrono::Local::now().format("%Y-%m-%d %H:%M:%S %:z"),
        std::env::consts::OS,
        std::env::consts::ARCH,
        std::env::var("TERM").unwrap_or_default(),
        std::env::var("TERM_PROGRAM").unwrap_or_default(),
        if ui { "the screen" } else { "an account's sync" },
    )
}

fn write(text: &str) -> Option<PathBuf> {
    let dir = folder()?;
    std::fs::create_dir_all(&dir).ok()?;
    let path = dir.join(format!("crash-{}.txt", chrono::Local::now().format("%Y%m%d-%H%M%S")));
    let mut opts = std::fs::OpenOptions::new();
    opts.create(true).write(true).truncate(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    use std::io::Write;
    opts.open(&path).ok()?.write_all(text.as_bytes()).ok()?;
    Some(path)
}

/// Take over from the default panic message. `restore` puts the terminal
/// back; it runs only for a break on the screen's own thread.
pub fn install(restore: impl Fn() + Send + Sync + 'static) {
    std::panic::set_hook(Box::new(move |info| {
        let ui = std::thread::current().name() == Some("main");
        let what = scrub(&message(info));
        let place = info.location().map(|l| format!("{}:{}", l.file(), l.line())).unwrap_or_default();
        let backtrace = std::backtrace::Backtrace::force_capture().to_string();
        let path = write(&report(ui, &what, &place, &backtrace));
        crate::note!("crash in {}: {what} at {place}", if ui { "the screen" } else { "sync" });
        if ui {
            restore();
            eprintln!("\ntuimail stopped because of a bug: {what}\n  at {place}");
            match &path {
                Some(p) => eprintln!("A report is in {} (it holds no mail).", p.display()),
                None => eprintln!("A report couldn't be written."),
            }
            eprintln!("Anything in the Outbox is safe and goes when you next open tuimail.");
        } else if let Some(p) = path
            && let Ok(mut r) = REPORTS.lock()
        {
            r.push(p);
        }
    }));
}

#[cfg(test)]
pub fn add(p: PathBuf) {
    REPORTS.lock().unwrap().push(p);
}

/// Reports written since last asked, from sync threads.
pub fn take() -> Vec<PathBuf> {
    REPORTS.lock().map(|mut r| std::mem::take(&mut *r)).unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reports_hold_no_mail() {
        let what = scrub(
            "byte index 7 is not a char boundary; it is inside 'é' (bytes 6..8) of `Dear Ada, the gate code is 4471`",
        );
        assert_eq!(what, "byte index 7 is not a char boundary; it is inside 'é' (bytes 6..8) of `…`");
        let r = report(false, &scrub("no route for <ada@example.org>"), "src/sync.rs:10", "  0: main");
        assert!(r.contains("in:       an account's sync"));
        assert!(r.contains("<…@…>") && !r.contains("ada@"));
    }
}
