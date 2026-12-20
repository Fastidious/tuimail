//! The system's clipboard, for text copied here to be pasted anywhere.
//!
//! The system's own tool is asked first: pbcopy on a Mac, wl-copy, xclip or
//! xsel on Linux. Over SSH those would fill the clipboard of the wrong
//! computer, so the terminal is asked instead (OSC 52), by way of tmux where
//! that's in between. A terminal never says whether it did.

use std::io::Write;
use std::process::{Command, Stdio};
use std::sync::atomic::Ordering;
use std::time::Duration;

/// Where copied text went.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Went {
    /// Into the clipboard.
    There,
    /// To the terminal, which may or may not take it.
    Asked,
    Nowhere,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Way {
    /// A program that reads the text.
    Tool(&'static str, &'static [&'static str]),
    Tmux,
    Osc52,
}

/// What the environment says about where this runs.
#[derive(Default)]
struct Around {
    mac: bool,
    ssh: bool,
    tmux: bool,
    wayland: bool,
    x11: bool,
    term: String,
    program: String,
}

impl Around {
    fn here() -> Around {
        let var = |k: &str| std::env::var(k).unwrap_or_default();
        let set = |k: &str| std::env::var_os(k).is_some_and(|v| !v.is_empty());
        let tmux = set("TMUX");
        // Not SSH_TTY: in a tmux that was started over SSH it stays set
        // when you're back at the computer itself.
        let told = if tmux { ask("tmux", &["show-environment", "SSH_CONNECTION"]) } else { None };
        Around {
            mac: cfg!(target_os = "macos"),
            ssh: over_ssh(told.as_deref(), set("SSH_CONNECTION")),
            tmux,
            wayland: set("WAYLAND_DISPLAY"),
            x11: set("DISPLAY"),
            term: var("TERM").to_ascii_lowercase(),
            program: var("TERM_PROGRAM").to_ascii_lowercase(),
        }
    }

    /// The ways to try, best first.
    fn ways(&self) -> Vec<Way> {
        let mut out = Vec::new();
        if !self.ssh && self.mac {
            out.push(Way::Tool("pbcopy", &[]));
        }
        if !self.ssh && !self.mac {
            if self.wayland {
                // Left to itself it guesses at what kind of text it is.
                out.push(Way::Tool("wl-copy", &["--type", "text/plain"]));
            }
            if self.x11 {
                out.push(Way::Tool("xclip", &["-selection", "clipboard"]));
                out.push(Way::Tool("xsel", &["--clipboard", "--input"]));
            }
        }
        if self.tmux {
            out.push(Way::Tmux);
        }
        // The Linux console prints what it doesn't know, and Apple's
        // Terminal is known not to have this.
        let deaf = self.term.is_empty() || self.term == "linux" || self.term == "dumb";
        if !deaf && self.program != "apple_terminal" {
            out.push(Way::Osc52);
        }
        out
    }
}

/// Whether you're at another computer. tmux knows where it was last attached
/// from ("-NAME" when that had no such variable), which may have changed
/// since this started.
fn over_ssh(tmux: Option<&str>, set: bool) -> bool {
    match tmux {
        Some(t) if t.starts_with("SSH_CONNECTION=") => true,
        Some(t) if t.starts_with("-SSH_CONNECTION") => false,
        _ => set,
    }
}

/// Put text in the clipboard. What has to be written to the terminal for
/// that goes in `say`, for between two frames.
pub fn put(text: &str, say: &mut Vec<String>) -> Went {
    // Tests and pictures of a frame leave your clipboard alone.
    if crate::app::STAY_INSIDE.load(Ordering::Relaxed) {
        return Went::There;
    }
    for way in Around::here().ways() {
        match way {
            Way::Tool(cmd, args) if feed(cmd, args, text) => return Went::There,
            // -w hands it on to the terminal tmux itself is in.
            Way::Tmux if feed("tmux", &["load-buffer", "-w", "-"], text) => return Went::Asked,
            Way::Osc52 => {
                say.push(osc52(text));
                return Went::Asked;
            }
            _ => {}
        }
    }
    Went::Nowhere
}

fn osc52(text: &str) -> String {
    format!("\x1b]52;c;{}\x07", crate::mime::base64_encode(text.as_bytes()))
}

/// How long a tool may take. The screen waits for it.
const PATIENCE: Duration = Duration::from_secs(1);

/// Do something on a thread of its own, for as long as there's patience.
fn in_time<T: Send + 'static>(f: impl FnOnce() -> Option<T> + Send + 'static) -> Option<T> {
    let (tx, rx) = std::sync::mpsc::channel();
    let run = move || {
        let _ = tx.send(f());
    };
    std::thread::Builder::new().name("clipboard".into()).spawn(run).ok()?;
    rx.recv_timeout(PATIENCE).ok().flatten()
}

/// Run a program with the text as its input: whether it took it.
fn feed(cmd: &'static str, args: &'static [&'static str], text: &str) -> bool {
    let text = text.to_string();
    in_time(move || give(cmd, args, &text).ok()) == Some(true)
}

/// What a program prints, if it's happy.
fn ask(cmd: &'static str, args: &'static [&'static str]) -> Option<String> {
    in_time(move || {
        let out = Command::new(cmd).args(args).stdin(Stdio::null()).stderr(Stdio::null()).output().ok()?;
        out.status.success().then(|| String::from_utf8_lossy(&out.stdout).into_owned())
    })
}

fn give(cmd: &str, args: &[&str], text: &str) -> std::io::Result<bool> {
    use std::os::unix::process::CommandExt;
    let mut tool = Command::new(cmd);
    if cfg!(target_os = "macos") {
        // pbcopy takes the text for Mac Roman unless the locale is UTF-8.
        tool.env("LC_ALL", "en_US.UTF-8");
    }
    let mut child = tool
        .args(args)
        // The Linux ones stay to hand the text out: not to go when the
        // terminal does, and not to hold on to its output.
        .process_group(0)
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()?;
    let written = child.stdin.take().map(|mut to| to.write_all(text.as_bytes()));
    Ok(child.wait()?.success() && matches!(written, Some(Ok(()))))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_right_computers_clipboard() {
        let xterm = || Around { term: "xterm-256color".into(), ..Default::default() };
        let names = |a: Around| -> Vec<&str> {
            let name = |w: &Way| match w {
                Way::Tool(cmd, _) => cmd,
                Way::Tmux => "tmux",
                Way::Osc52 => "osc52",
            };
            a.ways().iter().map(name).collect()
        };
        assert_eq!(names(Around { mac: true, ..xterm() }), ["pbcopy", "osc52"]);
        let apple = || Around { mac: true, program: "apple_terminal".into(), ..xterm() };
        assert_eq!(names(apple()), ["pbcopy"]);
        assert_eq!(names(Around { wayland: true, x11: true, ..xterm() }), ["wl-copy", "xclip", "xsel", "osc52"]);
        assert_eq!(names(Around { x11: true, tmux: true, ..xterm() }), ["xclip", "xsel", "tmux", "osc52"]);
        // Over SSH, never the far computer's own.
        assert_eq!(names(Around { mac: true, ssh: true, ..xterm() }), ["osc52"]);
        assert_eq!(names(Around { x11: true, ssh: true, tmux: true, ..xterm() }), ["tmux", "osc52"]);
        // Where it would be printed, or there's nothing at all.
        assert!(names(Around { term: "linux".into(), ..Default::default() }).is_empty());
        assert!(names(Around::default()).is_empty());
    }

    #[test]
    fn tmux_knows_where_you_are_now() {
        assert!(over_ssh(None, true) && !over_ssh(None, false));
        // Back at the computer, in a tmux started over SSH, and the other
        // way round.
        assert!(!over_ssh(Some("-SSH_CONNECTION\n"), true));
        assert!(over_ssh(Some("SSH_CONNECTION=192.0.2.1 5000 192.0.2.2 22\n"), false));
        assert!(over_ssh(Some(""), true), "nothing said");
        assert_eq!(ask("echo", &["hi"]).as_deref(), Some("hi\n"));
        assert_eq!((ask("false", &[]), ask("tuimail-has-no-such-tool", &[])), (None, None));
    }

    #[test]
    fn what_the_terminal_is_told() {
        assert_eq!(osc52("hi"), "\x1b]52;c;aGk=\x07");
        // Whatever is in the text, it can't end the sequence early.
        let s = osc52("a\x07\x1b\\b");
        assert_eq!(s.matches('\x07').count() + s.matches('\x1b').count(), 2);
    }

    #[test]
    fn a_tool_that_fails_or_is_missing() {
        assert!(feed("cat", &[], "héllo"));
        assert!(feed("cat", &[], &"long ".repeat(100_000)));
        assert!(!feed("false", &[], ""));
        assert!(!feed("tuimail-has-no-such-tool", &[], "x"));
        let t = std::time::Instant::now();
        assert!(!feed("sleep", &["3"], "x"), "one that hangs isn't waited for");
        assert!(t.elapsed() < Duration::from_secs(2));
    }

    /// The real thing, on a pasteboard nobody misses (the one fonts are
    /// copied on), so what you have in the clipboard stays:
    /// cargo test clipboard::tests::pbcopy_keeps_every_character -- --ignored
    #[test]
    #[ignore]
    #[cfg(target_os = "macos")]
    fn pbcopy_keeps_every_character() {
        let text = "Ünïcode — 漢字 👩‍👩‍👧 “quotes”\nsecond line";
        assert!(feed("pbcopy", &["-pboard", "font"], text));
        let mut paste = Command::new("pbpaste");
        let got = paste.args(["-pboard", "font"]).env("LC_ALL", "en_US.UTF-8").output().unwrap().stdout;
        assert_eq!(String::from_utf8(got).unwrap(), text);
    }
}
