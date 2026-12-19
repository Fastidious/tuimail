//! Leaving mailing lists (List-Unsubscribe, RFC 2369 and 8058), and the
//! small window that asks before anything is done for good.

use std::sync::mpsc::{Receiver, channel};

use crate::app::{App, Overlay};
use crate::compose::Compose;
use crate::data::Unsubscribe;

/// Something to do once you've said yes.
pub enum Confirmed {
    Unsubscribe(usize),
    RemoveAccount(usize),
    /// Which address's, and its fingerprint.
    DeleteOwnKey(String, String),
    /// Nothing yet: the server is counting what's in this folder, to delete
    /// it or (`empty`) only what's in it.
    Counting {
        account: usize,
        path: String,
        empty: bool,
    },
    DeleteFolder {
        account: usize,
        path: String,
    },
    Empty {
        account: usize,
        path: String,
        counted: crate::folders::Counted,
    },
}

/// "Are you sure?": what will happen, and the key that does it.
pub struct Confirm {
    pub title: String,
    pub lines: Vec<String>,
    /// What Enter does, as the footer says it.
    pub yes: String,
    pub then: Confirmed,
}

/// One-click requests on their way: (who, what came back).
pub type Pending = Receiver<(String, Result<u16, String>)>;

/// Who a list is from, to name it.
fn list_name(app: &App, id: usize) -> String {
    let m = &app.store.messages[id];
    if m.from.name.trim().is_empty() { m.from.addr.clone() } else { m.from.name.clone() }
}

impl App {
    pub fn ask_unsubscribe(&mut self) {
        let Some(id) = self.sel else { return };
        let Some(u) = self.store.messages[id].unsubscribe() else {
            return self.toast("This message doesn't come from a mailing list");
        };
        let who = list_name(self, id);
        let how = if u.one_click {
            format!("tuimail asks {} to take you off the list. Nothing else is sent.", host(u.web.as_deref()))
        } else if let Some(web) = &u.web {
            format!("Their unsubscribe page opens in your browser ({}).", host(Some(web)))
        } else {
            "An unsubscribe email is written for you to send; nothing goes until you do.".to_string()
        };
        self.overlay = Some(Overlay::Confirm(Box::new(Confirm {
            title: "Unsubscribe".into(),
            lines: vec![format!("Stop getting mail from {who}?"), how],
            yes: "Enter unsubscribe".into(),
            then: Confirmed::Unsubscribe(id),
        })));
    }

    pub fn key_confirm(&mut self, ev: &ratatui::crossterm::event::KeyEvent) {
        use ratatui::crossterm::event::KeyCode;
        match ev.code {
            KeyCode::Esc => self.overlay = None,
            KeyCode::Enter => {
                if matches!(&self.overlay, Some(Overlay::Confirm(c)) if matches!(c.then, Confirmed::Counting { .. })) {
                    return;
                }
                let Some(Overlay::Confirm(c)) = self.overlay.take() else { return };
                match c.then {
                    Confirmed::Unsubscribe(id) => self.unsubscribe(id),
                    Confirmed::RemoveAccount(a) => self.remove_account(a),
                    Confirmed::DeleteOwnKey(a, fpr) => self.delete_own_key(&a, &fpr),
                    Confirmed::Counting { .. } => {}
                    Confirmed::DeleteFolder { account, path } => self.delete_folder(account, path),
                    Confirmed::Empty { account, path, counted } => self.empty_folder(account, path, counted),
                }
            }
            _ => {}
        }
    }

    fn unsubscribe(&mut self, id: usize) {
        let Some(u) = self.store.messages[id].unsubscribe() else { return };
        let who = list_name(self, id);
        let real = self.live.is_some() && !crate::app::STAY_INSIDE.load(std::sync::atomic::Ordering::Relaxed);
        match (&u, real) {
            (Unsubscribe { one_click: true, web: Some(url), .. }, true) => {
                let (tx, rx) = channel();
                let url = url.clone();
                let name = who.clone();
                std::thread::spawn(move || {
                    let Ok(rt) = tokio::runtime::Builder::new_current_thread().enable_all().build() else { return };
                    let r = rt.block_on(one_click(&url));
                    let _ = tx.send((name, r));
                });
                self.unsubscribing.push(rx);
                self.toast(format!("Unsubscribing from {who}…"));
            }
            (Unsubscribe { web: Some(url), .. }, _) if !u.one_click || !real => {
                if !real {
                    return self.toast(format!("The demo mailbox doesn't unsubscribe · {who} would be asked"));
                }
                self.launch(url);
                self.toast(format!("Opened {who}'s unsubscribe page"));
            }
            (Unsubscribe { mailto: Some(to), .. }, _) => {
                let c = self.unsubscribe_mail(id, to);
                self.open_compose(c);
                self.toast("Send this to unsubscribe · Esc keeps it as a draft");
            }
            _ => self.toast("The demo mailbox doesn't unsubscribe"),
        }
    }

    /// An unsubscribe email from the mailto: address, ready to send.
    fn unsubscribe_mail(&self, id: usize, mailto: &str) -> Compose {
        let rest = &mailto[7..];
        let (to, query) = rest.split_once('?').unwrap_or((rest, ""));
        let acct = self.store.messages[id].account;
        // No signature and no HTML: it's read by a machine.
        let mut c = Compose::new(acct, "");
        // From the address that's on the list.
        c.from = self.store.answers_as(id);
        c.html = false;
        c.to.set(&crate::html::url_decode(to).replace(',', ", "));
        let clean = |v: &str| -> String {
            crate::html::url_decode(v).chars().filter(|ch| !ch.is_control() || *ch == '\n').collect()
        };
        let mut subject = None;
        let mut body = None;
        for (k, v) in query.split('&').filter_map(|kv| kv.split_once('=')) {
            match k.to_ascii_lowercase().as_str() {
                "subject" => subject = Some(clean(v).replace('\n', " ")),
                "body" => body = Some(clean(v)),
                _ => {}
            }
        }
        c.subject.set(subject.as_deref().filter(|s| !s.trim().is_empty()).unwrap_or("Unsubscribe"));
        c.body = crate::editor::TextArea::new(body.as_deref().unwrap_or(""));
        c.dirty = true;
        c
    }

    /// Answers to one-click requests.
    pub fn poll_unsubscribing(&mut self) {
        let mut done = Vec::new();
        self.unsubscribing.retain(|rx| match rx.try_recv() {
            Ok(r) => {
                done.push(r);
                false
            }
            Err(std::sync::mpsc::TryRecvError::Empty) => true,
            Err(_) => false,
        });
        for (who, r) in done {
            match r {
                Ok(status) if (200..300).contains(&status) => {
                    self.toast(format!("Unsubscribed from {who} · it can take a few days to stop"))
                }
                Ok(status) => self.warn(format!("{who} didn't take the request (it answered {status})")),
                Err(e) => self.warn(format!("Couldn't reach {who} to unsubscribe: {e}")),
            }
        }
    }
}

/// The address's host, to say where a request goes.
fn host(url: Option<&str>) -> String {
    let Some(url) = url else { return "them".into() };
    url.split_once("://").map(|(_, r)| r).unwrap_or(url).split(['/', '?', '#']).next().unwrap_or(url).to_string()
}

/// RFC 8058: one POST, with a fixed body, and nothing else of yours.
async fn one_click(url: &str) -> Result<u16, String> {
    let req = crate::http::Request {
        method: "POST",
        url,
        headers: &[("Content-Type", "application/x-www-form-urlencoded")],
        body: b"List-Unsubscribe=One-Click",
        limit: 64 << 10,
        ca_file: None,
    };
    crate::http::send(&req).await.map(|r| r.status)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn list_headers_read_as_ways_out() {
        let kept = Unsubscribe::keep(
            "<mailto:leave@list.example?subject=unsubscribe>, <https://list.example/u/abc>",
            Some("List-Unsubscribe=One-Click"),
        );
        let u = Unsubscribe::read(&kept).unwrap();
        assert!(u.one_click);
        assert_eq!(u.web.as_deref(), Some("https://list.example/u/abc"));
        assert_eq!(u.mailto.as_deref(), Some("mailto:leave@list.example?subject=unsubscribe"));
        // No one-click without the header, nor over plain http.
        let u = Unsubscribe::read(&Unsubscribe::keep(
            "<http://list.example/u>, <mailto:x@list.example>",
            Some("List-Unsubscribe=One-Click"),
        ))
        .unwrap();
        assert!(!u.one_click && u.web.is_none());
        assert!(Unsubscribe::read(&Unsubscribe::keep("not a list header", None)).is_none());
        assert!(Unsubscribe::read("").is_none());
        assert_eq!(host(Some("https://list.example/u/abc?x=1")), "list.example");
    }

    #[test]
    fn unsubscribing_asks_then_writes_the_mail() {
        let mut app = crate::app::tests::app();
        let id = app.sel.unwrap();
        app.store.messages[id].list =
            Unsubscribe::keep("<mailto:leave@list.example?subject=remove%20me&body=bye>", None);
        app.run(crate::keys::Action::Unsubscribe);
        let Some(Overlay::Confirm(c)) = &app.overlay else { panic!("it asks first") };
        assert!(c.lines[1].contains("nothing goes until you do"));
        app.key_confirm(&ratatui::crossterm::event::KeyEvent::new(
            ratatui::crossterm::event::KeyCode::Enter,
            ratatui::crossterm::event::KeyModifiers::empty(),
        ));
        let c = app.compose.as_deref().expect("the mail is written");
        assert_eq!(c.to.text(), "leave@list.example");
        assert_eq!(c.subject.text(), "remove me");
        assert_eq!(c.body.text(), "bye");
        assert!(app.store.messages.iter().all(|m| m.folder != crate::data::Role::Outbox), "nothing was sent");
    }

    #[test]
    fn one_click_posts_only_the_fixed_body() {
        let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
        rt.block_on(async {
            let (port, mut seen) =
                crate::http::tests::serve(vec![b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\n\r\n".to_vec()]).await;
            let status = one_click(&format!("http://127.0.0.1:{port}/u/abc")).await.unwrap();
            assert_eq!(status, 200);
            let sent = seen.recv().await.unwrap();
            assert!(sent.starts_with("POST /u/abc HTTP/1.1"), "{sent}");
            assert!(sent.ends_with("\r\n\r\nList-Unsubscribe=One-Click"), "{sent}");
            assert!(!sent.to_ascii_lowercase().contains("cookie"));
        });
    }
}
