//! Every header a message came with, as it was sent, in a window to scroll
//! through. Only a few headers are kept with the mail here, so the server
//! is asked for the rest when the window opens.

use ratatui::crossterm::event::{KeyCode, KeyEvent};

use crate::app::{App, Overlay};
use crate::data::Message;
use crate::mime;
use crate::sync::{Op, State};
use crate::ui::fmt;

/// What a header's lines after its first are set in by.
const INDENT: &str = "    ";

/// One line on screen: how many bytes at its start name the header (its
/// colon included), and the text.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Line {
    pub name: usize,
    pub text: String,
}

/// The window.
pub struct Headers {
    pub id: usize,
    pub subject: String,
    /// The headers as they came, or why they didn't; None while the server
    /// is asked.
    pub got: Option<Result<String, String>>,
    pub scroll: usize,
    /// Set as it's drawn: how far it scrolls, and how many lines show.
    pub max: usize,
    pub page: usize,
    /// The lines for a width, kept so they aren't worked out every frame.
    laid: Option<(usize, Vec<Line>)>,
}

impl Headers {
    fn new(id: usize, subject: String, got: Option<Result<String, String>>) -> Headers {
        Headers { id, subject, got, scroll: 0, max: 0, page: 1, laid: None }
    }

    /// The headers in `width` columns; nothing while there are none.
    pub fn lines(&mut self, width: usize) -> &[Line] {
        if self.laid.as_ref().is_none_or(|(w, _)| *w != width) {
            let Some(Ok(raw)) = &self.got else { return &[] };
            self.laid = Some((width, lay_out(raw, width)));
        }
        self.laid.as_ref().map_or(&[], |(_, l)| l)
    }

    fn scroll_by(&mut self, delta: isize) {
        self.scroll = self.scroll.saturating_add_signed(delta).min(self.max);
    }
}

/// The header block of a message (all of it, or only that) as lines at most
/// `width` columns wide. Each header keeps the breaks it was sent with, as
/// they're often there to be read by (Received, Authentication-Results);
/// what's too long is broken again.
pub fn lay_out(raw: &str, width: usize) -> Vec<Line> {
    let mut out = Vec::new();
    for line in raw.lines() {
        if line.is_empty() {
            break;
        }
        // The terminal gets no control characters, whatever was sent.
        let folded = line.starts_with([' ', '\t']);
        let line: String = line.trim().chars().map(|c| if c.is_control() { ' ' } else { c }).collect();
        if line.is_empty() {
            continue;
        }
        let name = match line.find(':') {
            Some(i) if !folded && !line[..i].trim_end().contains(' ') => i + 1,
            _ => 0,
        };
        // Wrapped as if set in, so that what's broken off is.
        for (i, text) in fmt::wrap(&format!("{INDENT}{line}"), width).into_iter().enumerate() {
            let first = i == 0 && !folded;
            let text = if first { text.strip_prefix(INDENT).unwrap_or(&text).to_string() } else { text };
            let name = if first && name <= text.len() { name } else { 0 };
            out.push(Line { name, text });
        }
    }
    out
}

/// The header block at the start of a message.
fn head_of(raw: &[u8]) -> String {
    let end = raw.windows(4).position(|w| w == b"\r\n\r\n").unwrap_or(raw.len());
    String::from_utf8_lossy(&raw[..end]).into_owned()
}

/// What a message that's only here goes out with, or would.
fn own_head(m: &Message) -> String {
    head_of(&mime::build(&mime::Outgoing {
        from: &m.from,
        to: &m.to,
        cc: &m.cc,
        bcc: &m.bcc,
        subject: &m.subject,
        body: &m.body,
        html: m.html_body.as_deref(),
        message_id: &m.message_id,
        in_reply_to: &m.in_reply_to,
        references: &m.references,
        date: m.date,
        attachments: Vec::new(),
    }))
}

/// The demo's mail never travelled: the headers it would have picked up on
/// the way, above its own.
fn demo_head(m: &Message, to: &str) -> String {
    let host = |addr: &str| addr.rsplit_once('@').map_or("example.org", |(_, h)| h).to_string();
    let (from, here) = (host(&m.from.addr), host(to));
    let date = m.date.to_rfc2822();
    let own = own_head(m).replace("User-Agent: tuimail\r\n", "");
    format!(
        "Return-Path: <{sender}>\r\n\
         Delivered-To: {to}\r\n\
         Received: from mx.{here} (mx.{here} [203.0.113.7])\r\n\
         \tby store.{here} with LMTP id {n:08x}\r\n\
         \tfor <{to}>; {date}\r\n\
         Received: from mail.{from} (mail.{from} [198.51.100.24])\r\n\
         \tby mx.{here} (Postfix) with ESMTPS id {n:07X}D3\r\n\
         \t(using TLSv1.3 with cipher TLS_AES_256_GCM_SHA384 (256/256 bits))\r\n\
         \tfor <{to}>; {date}\r\n\
         Authentication-Results: mx.{here};\r\n\
         \tdkim=pass header.d={from} header.s=mail;\r\n\
         \tspf=pass smtp.mailfrom={sender};\r\n\
         \tdmarc=pass (p=quarantine) header.from={from}\r\n\
         DKIM-Signature: v=1; a=rsa-sha256; c=relaxed/relaxed; d={from}; s=mail;\r\n\
         \th=date:from:to:subject:message-id:mime-version:content-type;\r\n\
         \tbh=ZGVtbyBtYWlsLCBub3RoaW5nIHdhcyBzaWduZWQhISE=;\r\n\
         \tb=VGhpcyBpcyB0aGUgZGVtbyBtYWlsYm94LCBzbyB0aGVyZSdzIG5vIHJlYWwgc2lnbmF0dXJl\r\n\
         \t IGhlcmUsIG9ubHkgd29yZHMu\r\n\
         {own}",
        sender = m.from.addr,
        n = 0x4b1d07 + m.id,
    )
}

impl App {
    /// Open the window on the message at hand, and ask for its headers.
    pub fn open_headers(&mut self) {
        let Some(id) = self.sel else { return self.warn("Select a message first") };
        let m = &self.store.messages[id];
        let subject = self.unsealed(id).map_or_else(|| m.subject.clone(), |u| u.subject);
        let remote = m.key != 0 && self.is_remote(m.account);
        let got = if let Some(raw) = self.queued_raw(id) {
            Some(raw.map(|r| head_of(&r)))
        } else if remote {
            None
        } else if let Some(raw) = self.crypt.demo_raw.get(&id) {
            Some(Ok(head_of(raw)))
        } else if self.live.is_some() || m.is_mine() {
            Some(Ok(own_head(m)))
        } else {
            Some(Ok(demo_head(m, &self.store.accounts[m.account].address)))
        };
        if let (None, Some(live)) = (&got, &self.live) {
            live.send(m.account, Op::Headers(m.key));
        }
        self.overlay = Some(Overlay::Headers(Box::new(Headers::new(id, subject, got))));
    }

    /// The headers came, or didn't. The window may have closed meanwhile.
    pub fn on_headers(&mut self, key: i64, result: Result<String, String>) {
        let Some(&id) = self.live.as_ref().and_then(|l| l.index.get(&key)) else { return };
        if let Some(Overlay::Headers(h)) = self.overlay.as_mut()
            && h.id == id
        {
            h.got = Some(result);
            h.laid = None;
        }
    }

    /// What the window says while it has no headers to show, and whether
    /// something's wrong.
    pub fn headers_note(&self, h: &Headers) -> Option<(String, bool)> {
        match &h.got {
            Some(Ok(_)) => None,
            Some(Err(e)) => Some((format!("Couldn't fetch the headers: {e}"), true)),
            None => {
                let account = self.store.messages[h.id].account;
                Some(match self.live.as_ref().and_then(|l| l.states.get(account)) {
                    Some(State::Offline(_) | State::Refused(_)) => {
                        let name = &self.store.accounts[account].name;
                        (format!("{name} is offline. The headers are on the server, and come once it's back."), false)
                    }
                    _ => ("Fetching the headers…".to_string(), false),
                })
            }
        }
    }

    pub fn key_headers(&mut self, ev: &KeyEvent) {
        let Some(Overlay::Headers(h)) = self.overlay.as_mut() else { return };
        let page = h.page.saturating_sub(2).max(1) as isize;
        match ev.code {
            KeyCode::Esc => self.overlay = None,
            KeyCode::Up => h.scroll_by(-1),
            KeyCode::Down => h.scroll_by(1),
            KeyCode::PageUp => h.scroll_by(-page),
            KeyCode::PageDown | KeyCode::Char(' ') => h.scroll_by(page),
            KeyCode::Home => h.scroll = 0,
            KeyCode::End => h.scroll = h.max,
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::keys::Action;
    use crate::ui::tests::render_text;

    fn press(app: &mut App, spec: &str) {
        let k = crate::keys::Key::parse(spec).unwrap();
        app.on_key(KeyEvent::new(k.code, k.mods));
    }

    #[test]
    fn headers_keep_their_breaks_and_long_ones_get_more() {
        let raw = "Received: from a.example\r\n\tby b.example;\r\n Thu, 7 Jan 2027\r\nSubject:\tHi\x1b[31m\r\nX-Long: \
                   one two three four five six seven\r\n \r\nfolder of things\r\nX-Key: abcdefghijklmnopqrstuvwxyz0123456789\r\n\
                   \r\nNot-A-Header: body\r\n";
        let lines = lay_out(raw, 28);
        let shown: Vec<(&str, &str)> = lines.iter().map(|l| l.text.split_at(l.name)).collect();
        assert_eq!(
            shown,
            [
                ("Received:", " from a.example"),
                ("", "    by b.example;"),
                ("", "    Thu, 7 Jan 2027"),
                ("Subject:", " Hi [31m"),
                ("X-Long:", " one two three"),
                ("", "    four five six seven"),
                ("", "folder of things"),
                ("X-Key:", ""),
                ("", "    abcdefghijklmnopqrstuvwx"),
                ("", "    yz0123456789"),
            ]
        );
        // The same block by itself, and nothing at all.
        assert_eq!(lay_out("A: b\r\n", 40), [Line { name: 2, text: "A: b".into() }]);
        assert!(lay_out("", 40).is_empty() && lay_out("\r\nbody", 40).is_empty());
    }

    #[test]
    fn the_window_scrolls_and_closes() {
        let mut a = crate::app::tests::app();
        let id = a.msg_ids().into_iter().find(|&i| !a.store.messages[i].is_mine()).unwrap();
        a.sel = Some(id);
        press(&mut a, "ctrl+h");
        let top = render_text(&mut a, 100, 20);
        assert!(top.contains("Headers · ") && top.contains("Return-Path: <"), "{top}");
        assert!(top.contains("1–") && top.contains("Esc close"), "{top}");
        assert!(!top.contains("MIME-Version"), "it doesn't all fit: {top}");
        // Down to the end and no further, and back.
        press(&mut a, "end");
        press(&mut a, "down");
        let end = render_text(&mut a, 100, 20);
        assert!(end.contains("Content-Type:") && !end.contains("Return-Path"), "{end}");
        press(&mut a, "home");
        assert_eq!(render_text(&mut a, 100, 20), top);
        // A page at a time, every line comes by.
        let Some(Overlay::Headers(h)) = a.overlay.as_mut() else { panic!("open") };
        let all: Vec<String> = h.laid.as_ref().unwrap().1.iter().map(|l| l.text.trim().to_string()).collect();
        let mut seen = top;
        for _ in 0..all.len() {
            press(&mut a, "space");
            seen += &render_text(&mut a, 100, 20);
        }
        assert!(all.iter().all(|l| seen.contains(l.as_str())));
        // A bigger window has less to scroll: no gap is left at the end.
        let tall = render_text(&mut a, 100, 60);
        assert!(tall.contains("Return-Path") && tall.contains("Content-Type:"), "{tall}");
        assert!(!tall.contains("scroll") && tall.contains("Esc close"), "nothing to scroll: {tall}");
        // The wheel scrolls it; Esc, the same key and a click outside close it.
        render_text(&mut a, 100, 20);
        press(&mut a, "home");
        let mouse = |kind, column, row| ratatui::crossterm::event::MouseEvent {
            kind,
            column,
            row,
            modifiers: ratatui::crossterm::event::KeyModifiers::empty(),
        };
        use ratatui::crossterm::event::{MouseButton, MouseEventKind};
        a.on_mouse(mouse(MouseEventKind::ScrollDown, 50, 10));
        assert!(matches!(&a.overlay, Some(Overlay::Headers(h)) if h.scroll == 3));
        a.on_mouse(mouse(MouseEventKind::Down(MouseButton::Left), 50, 10));
        assert!(a.overlay.is_some(), "a click inside leaves it open");
        a.on_mouse(mouse(MouseEventKind::Down(MouseButton::Left), 0, 0));
        assert!(a.overlay.is_none());
        for key in ["esc", "ctrl+h"] {
            a.run(Action::AllHeaders);
            assert!(a.overlay.is_some());
            press(&mut a, key);
            assert!(a.overlay.is_none(), "{key}");
        }
        a.sel = None;
        a.run(Action::AllHeaders);
        assert!(a.overlay.is_none() && a.toast.as_ref().unwrap().2);
    }
}
