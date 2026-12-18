//! Outlook.com sign-in: your Microsoft account, in the browser, through
//! OAuth 2 with PKCE, the way Thunderbird does it; then XOAUTH2 for IMAP
//! and SMTP.
//!
//! With Thunderbird's client ID (the default) Microsoft sends the browser
//! back to https://localhost, where nothing answers, so you paste the
//! address it ended on. With an app registration of your own (`client_id`
//! in the account, with a "Mobile and desktop" redirect of
//! http://localhost), tuimail listens on this machine and catches the
//! answer itself.
//!
//! Microsoft replaces the refresh token each time it's used; the new one is
//! saved at once, before the old one is forgotten.

use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, channel};
use std::time::{Duration, Instant};

use crate::http;

/// Thunderbird's registration, which Microsoft allows for Outlook.com mail.
pub const THUNDERBIRD: &str = "9e5f94bc-e8a4-4e73-b8be-63364c29d753";
const AUTHORIZE: &str = "https://login.microsoftonline.com/common/oauth2/v2.0/authorize";
pub const TOKEN: &str = "https://login.microsoftonline.com/common/oauth2/v2.0/token";
const SCOPES: &str =
    "https://outlook.office.com/IMAP.AccessAsUser.All https://outlook.office.com/SMTP.Send offline_access";
const PASTE_REDIRECT: &str = "https://localhost";

/// The keychain entry holding an account's refresh token.
pub fn keychain_name(address: &str) -> String {
    format!("{address} (Microsoft)")
}

/// The SASL XOAUTH2 string, before base64.
pub fn xoauth2(user: &str, token: &str) -> String {
    format!("user={user}\x01auth=Bearer {token}\x01\x01")
}

/// What went wrong talking to Microsoft.
#[derive(Debug, Clone, PartialEq)]
pub enum Trouble {
    /// The sign-in is over (revoked, expired, a password change): sign in
    /// again.
    Revoked(String),
    /// The network, or Microsoft having a moment: try later.
    Net(String),
}

impl Trouble {
    pub fn text(&self) -> &str {
        match self {
            Trouble::Revoked(s) | Trouble::Net(s) => s,
        }
    }
}

#[derive(Clone, Debug)]
pub struct Tokens {
    pub access: String,
    pub refresh: String,
    pub expires: Instant,
}

/// A sign-in under way in the browser.
pub struct Pending {
    pub client_id: String,
    /// The page to open.
    pub url: String,
    redirect: String,
    verifier: String,
    state: String,
    /// The code, when tuimail is listening for the browser itself; `None`
    /// means you paste the address instead.
    pub back: Option<Receiver<Result<String, String>>>,
    stop: Arc<AtomicBool>,
}

impl Drop for Pending {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
    }
}

/// What it takes to swap a code for tokens; sent to a thread that does it.
#[derive(Clone)]
pub struct Grant {
    pub client_id: String,
    redirect: String,
    verifier: String,
    code: String,
}

impl Pending {
    pub fn begin(client_id: &str) -> Result<Pending, String> {
        let stop = Arc::new(AtomicBool::new(false));
        let state = b64url(&random::<16>()?);
        let verifier = b64url(&random::<32>()?);
        let (redirect, back) = if client_id == THUNDERBIRD {
            (PASTE_REDIRECT.to_string(), None)
        } else {
            let (port, rx) = listen(state.clone(), stop.clone())?;
            (format!("http://localhost:{port}"), Some(rx))
        };
        let challenge = b64url(ring::digest::digest(&ring::digest::SHA256, verifier.as_bytes()).as_ref());
        let url = format!(
            "{AUTHORIZE}?{}",
            http::form(&[
                ("client_id", client_id),
                ("response_type", "code"),
                ("redirect_uri", &redirect),
                ("response_mode", "query"),
                ("scope", SCOPES),
                ("state", &state),
                ("code_challenge", &challenge),
                ("code_challenge_method", "S256"),
                ("prompt", "select_account"),
            ])
        );
        Ok(Pending { client_id: client_id.to_string(), url, redirect, verifier, state, back, stop })
    }

    pub fn pastes(&self) -> bool {
        self.back.is_none()
    }

    /// The code in what was pasted: the whole address the browser ended
    /// on, or only the code from it.
    pub fn code_from(&self, pasted: &str) -> Result<String, String> {
        let p = pasted.trim();
        if p.is_empty() {
            return Err("Paste the address your browser ended on".into());
        }
        let params = match p.find(['?', '#']) {
            Some(i) => p[i + 1..].replace('#', "&"),
            None if p.contains("code=") => p.to_string(),
            None if p.len() >= 20 && !p.contains(['/', ' ', ':', '=']) => return Ok(p.to_string()),
            None => {
                return Err("That isn't the address the browser ended on (it starts https://localhost/?code=)".into());
            }
        };
        code_in(&params, &self.state).unwrap_or_else(|| {
            Err("There's no sign-in code in that address; copy all of it from the address bar".into())
        })
    }

    pub fn grant(&self, code: String) -> Grant {
        Grant {
            client_id: self.client_id.clone(),
            redirect: self.redirect.clone(),
            verifier: self.verifier.clone(),
            code,
        }
    }
}

impl Grant {
    /// Swap the code for tokens.
    pub async fn redeem(&self, token_url: &str) -> Result<Tokens, Trouble> {
        post(
            token_url,
            &[
                ("client_id", &self.client_id),
                ("grant_type", "authorization_code"),
                ("code", &self.code),
                ("redirect_uri", &self.redirect),
                ("code_verifier", &self.verifier),
                ("scope", SCOPES),
            ],
            None,
        )
        .await
    }
}

/// A fresh access token for a refresh token; Microsoft usually sends a new
/// refresh token with it.
pub async fn refresh(client_id: &str, refresh: &str, token_url: &str) -> Result<Tokens, Trouble> {
    post(
        token_url,
        &[("client_id", client_id), ("grant_type", "refresh_token"), ("refresh_token", refresh), ("scope", SCOPES)],
        Some(refresh),
    )
    .await
}

async fn post(url: &str, pairs: &[(&str, &str)], old_refresh: Option<&str>) -> Result<Tokens, Trouble> {
    let body = http::form(pairs);
    let req = http::Request {
        method: "POST",
        url,
        headers: &[("Content-Type", "application/x-www-form-urlencoded"), ("Accept", "application/json")],
        body: body.as_bytes(),
        limit: 1 << 20,
        ca_file: None,
    };
    let mut last = String::new();
    for attempt in 0..3 {
        match http::send(&req).await {
            Ok(r) => return read_tokens(r.status, &r.body, old_refresh),
            Err(e) => last = e,
        }
        tokio::time::sleep(Duration::from_millis(400 << attempt)).await;
    }
    Err(Trouble::Net(format!("couldn't reach Microsoft: {last}")))
}

fn read_tokens(status: u16, body: &[u8], old_refresh: Option<&str>) -> Result<Tokens, Trouble> {
    let v: serde_json::Value = serde_json::from_slice(body)
        .map_err(|_| Trouble::Net(format!("Microsoft answered {status} with something unexpected")))?;
    if status == 200 {
        let access = v["access_token"].as_str().filter(|s| !s.is_empty());
        let refresh = v["refresh_token"].as_str().filter(|s| !s.is_empty()).or(old_refresh);
        let (Some(access), Some(refresh)) = (access, refresh) else {
            return Err(Trouble::Revoked("Microsoft didn't send what tuimail needs to stay signed in".into()));
        };
        let secs =
            v["expires_in"].as_u64().or_else(|| v["expires_in"].as_str().and_then(|s| s.parse().ok())).unwrap_or(3600);
        return Ok(Tokens {
            access: access.to_string(),
            refresh: refresh.to_string(),
            expires: Instant::now() + Duration::from_secs(secs),
        });
    }
    let error = v["error"].as_str().unwrap_or("");
    let desc = v["error_description"].as_str().unwrap_or("");
    let said = first_sentence(if desc.is_empty() { error } else { desc });
    if status >= 500 || status == 429 || error == "temporarily_unavailable" {
        return Err(Trouble::Net(format!("Microsoft is busy: {said}")));
    }
    // Everything else (invalid_grant, interaction_required, AADSTS70008
    // expired, AADSTS700082 too old, AADSTS50173 password changed...) means
    // a new sign-in.
    Err(Trouble::Revoked(said))
}

/// "AADSTS70008: The refresh token has expired. Trace ID: ..." → its first
/// sentence, without the codes for support staff.
fn first_sentence(s: &str) -> String {
    let line = s.lines().next().unwrap_or("").trim();
    let line = match line.split_once(": ") {
        Some((code, rest)) if code.starts_with("AADSTS") => rest,
        _ => line,
    };
    match line.find(". ") {
        Some(i) => line[..=i].to_string(),
        None => line.to_string(),
    }
}

/// Read the parameters the sign-in came back with: the code, or what
/// went wrong. `None` if they aren't a sign-in's answer at all.
fn code_in(params: &str, state: &str) -> Option<Result<String, String>> {
    let (mut code, mut error, mut desc, mut got_state) = (None, None, None, None);
    for pair in params.split('&') {
        let (k, v) = pair.split_once('=').unwrap_or((pair, ""));
        let v = crate::html::url_decode(v);
        match k {
            "code" => code = Some(v),
            "error" => error = Some(v),
            "error_description" => desc = Some(v),
            "state" => got_state = Some(v),
            _ => {}
        }
    }
    if let Some(e) = error {
        return Some(Err(match e.as_str() {
            "access_denied" => "Sign-in was cancelled, or access wasn't allowed".to_string(),
            _ => format!("Microsoft said no: {}", first_sentence(desc.as_deref().unwrap_or(&e))),
        }));
    }
    let code = code.filter(|c| !c.is_empty())?;
    if got_state.is_some_and(|s| s != state) {
        return Some(Err("That address is from a different sign-in; start again".into()));
    }
    Some(Ok(code))
}

/// Listen on this machine for the browser coming back.
fn listen(state: String, stop: Arc<AtomicBool>) -> Result<(u16, Receiver<Result<String, String>>), String> {
    let v4 = TcpListener::bind("127.0.0.1:0").map_err(|e| format!("couldn't listen for the browser: {e}"))?;
    let port = v4.local_addr().map_err(|e| e.to_string())?.port();
    // "localhost" may be ::1 first; take it too when we can.
    let v6 = TcpListener::bind(("::1", port)).ok();
    let listeners: Vec<TcpListener> = std::iter::once(v4).chain(v6).collect();
    for l in &listeners {
        l.set_nonblocking(true).map_err(|e| e.to_string())?;
    }
    let (tx, rx) = channel();
    std::thread::spawn(move || {
        let deadline = Instant::now() + Duration::from_secs(15 * 60);
        while !stop.load(Ordering::Relaxed) && Instant::now() < deadline {
            for l in &listeners {
                if let Ok((s, _)) = l.accept()
                    && let Some(answer) = answer(s, &state)
                {
                    let _ = tx.send(answer);
                    return;
                }
            }
            std::thread::sleep(Duration::from_millis(100));
        }
    });
    Ok((port, rx))
}

/// Read one request from the browser and answer it with a small page.
fn answer(s: TcpStream, state: &str) -> Option<Result<String, String>> {
    s.set_nonblocking(false).ok()?;
    s.set_read_timeout(Some(Duration::from_secs(5))).ok()?;
    let mut reader = BufReader::new((&s).take(16 * 1024));
    let mut first = String::new();
    reader.read_line(&mut first).ok()?;
    // Read the rest of the head, so closing doesn't reset the connection.
    for _ in 0..100 {
        let mut line = String::new();
        if reader.read_line(&mut line).ok()? == 0 || line.trim().is_empty() {
            break;
        }
    }
    let target = first.split_whitespace().nth(1).unwrap_or("/");
    let got = target.split_once('?').and_then(|(_, q)| code_in(q, state));
    let (status, title, text) = match &got {
        Some(Ok(_)) => ("200 OK", "Signed in", "You can close this tab and go back to tuimail.".to_string()),
        Some(Err(e)) => ("200 OK", "Not signed in", format!("{e}. Go back to tuimail to try again.")),
        None => ("404 Not Found", "Nothing here", String::new()),
    };
    let esc = |t: &str| t.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;");
    let body = format!(
        "<!doctype html><meta charset=utf-8><title>tuimail</title>\
         <body style=\"font:16px/1.5 system-ui,sans-serif;max-width:32em;margin:5em auto;color:#333\">\
         <h1 style=\"font-weight:600\">{}</h1><p>{}</p>",
        esc(title),
        esc(&text)
    );
    let mut w = &s;
    let _ = write!(
        w,
        "HTTP/1.1 {status}\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\n\
         Cache-Control: no-store\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    let _ = w.flush();
    got
}

fn random<const N: usize>() -> Result<[u8; N], String> {
    use ring::rand::SecureRandom;
    let mut b = [0u8; N];
    ring::rand::SystemRandom::new().fill(&mut b).map_err(|_| "no randomness from the system".to_string())?;
    Ok(b)
}

fn b64url(data: &[u8]) -> String {
    crate::mime::base64_encode(data).trim_end_matches('=').replace('+', "-").replace('/', "_")
}

/// Saves a refresh token somewhere lasting.
pub type Save = Box<dyn Fn(&str) -> Result<(), String> + Send + Sync>;

/// An account's sign-in while tuimail runs: hands out access tokens,
/// refreshing them when they're about to run out, one refresh at a time.
pub struct Session {
    client_id: String,
    token_url: String,
    held: tokio::sync::Mutex<Held>,
    save: Save,
}

struct Held {
    refresh: String,
    access: Option<(String, Instant)>,
}

impl Session {
    pub fn new(
        client_id: &str,
        token_url: &str,
        refresh: String,
        access: Option<(String, Instant)>,
        save: Save,
    ) -> Arc<Session> {
        Arc::new(Session {
            client_id: client_id.to_string(),
            token_url: token_url.to_string(),
            held: tokio::sync::Mutex::new(Held { refresh, access }),
            save,
        })
    }

    pub async fn access(&self) -> Result<String, Trouble> {
        let mut h = self.held.lock().await;
        if let Some((token, until)) = &h.access
            && *until > Instant::now() + Duration::from_secs(120)
        {
            return Ok(token.clone());
        }
        let got = refresh(&self.client_id, &h.refresh, &self.token_url).await?;
        if got.refresh != h.refresh {
            // Kept for next time; if the keychain won't take it, this run
            // still works and the old one is tried next time.
            let _ = (self.save)(&got.refresh);
            h.refresh = got.refresh;
        }
        h.access = Some((got.access.clone(), got.expires));
        Ok(got.access)
    }

    /// The server turned the access token down: get a new one next time.
    pub async fn forget(&self) {
        self.held.lock().await.access = None;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    fn json(status: &str, body: &str) -> Vec<u8> {
        format!("HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}", body.len())
            .into_bytes()
    }

    #[test]
    fn the_sign_in_page_and_the_pasted_address() {
        let p = Pending::begin(THUNDERBIRD).unwrap();
        assert!(p.pastes());
        assert!(p.url.starts_with("https://login.microsoftonline.com/common/oauth2/v2.0/authorize?client_id=9e5f94bc"));
        for part in [
            "redirect_uri=https%3A%2F%2Flocalhost&",
            "code_challenge_method=S256",
            "prompt=select_account",
            "IMAP.AccessAsUser.All%20https%3A%2F%2Foutlook.office.com%2FSMTP.Send%20offline_access",
        ] {
            assert!(p.url.contains(part), "{part} in {}", p.url);
        }
        // The challenge is the verifier's SHA-256.
        let challenge = p.url.split("code_challenge=").nth(1).unwrap().split('&').next().unwrap();
        assert_eq!(challenge, b64url(ring::digest::digest(&ring::digest::SHA256, p.verifier.as_bytes()).as_ref()));
        assert_eq!(p.verifier.len(), 43);

        let state = p.state.clone();
        let pasted = format!("https://localhost/?code=M.C507_abc%2Fdef&state={state}&session_state=x");
        assert_eq!(p.code_from(&pasted), Ok("M.C507_abc/def".into()));
        assert_eq!(p.code_from(&format!("  https://localhost/#code=zz&state={state}\n")), Ok("zz".into()));
        assert_eq!(p.code_from("M.C507_0123456789abcdef"), Ok("M.C507_0123456789abcdef".into()));
        assert!(p.code_from("https://localhost/?code=zz&state=someone-else").unwrap_err().contains("different"));
        assert!(
            p.code_from("https://localhost/?error=access_denied&error_description=x")
                .unwrap_err()
                .contains("cancelled")
        );
        assert!(p.code_from("https://localhost/").is_err());
        assert!(p.code_from("hello there").is_err());
        assert!(p.code_from("").is_err());
    }

    #[test]
    fn microsofts_answers() {
        let ok = read_tokens(
            200,
            br#"{"token_type":"Bearer","expires_in":3599,"access_token":"AT","refresh_token":"RT2"}"#,
            Some("RT1"),
        )
        .unwrap();
        assert_eq!((ok.access.as_str(), ok.refresh.as_str()), ("AT", "RT2"));
        assert!(ok.expires > Instant::now() + Duration::from_secs(3500));
        // No new refresh token: keep the old one.
        assert_eq!(
            read_tokens(200, br#"{"access_token":"AT","expires_in":"60"}"#, Some("RT1")).unwrap().refresh,
            "RT1"
        );
        let gone = read_tokens(
            400,
            br#"{"error":"invalid_grant","error_description":"AADSTS70008: The provided authorization code or refresh token has expired due to inactivity. Send a new interactive authorization request.\r\nTrace ID: 1\r\nCorrelation ID: 2"}"#,
            Some("RT1"),
        );
        assert_eq!(
            gone.unwrap_err(),
            Trouble::Revoked("The provided authorization code or refresh token has expired due to inactivity.".into())
        );
        assert!(matches!(read_tokens(503, b"{}", None), Err(Trouble::Net(_))));
        assert!(matches!(read_tokens(502, b"<html>", None), Err(Trouble::Net(_))));
        assert_eq!(xoauth2("a@outlook.com", "T"), "user=a@outlook.com\x01auth=Bearer T\x01\x01");
    }

    #[test]
    fn exchange_and_refresh_against_a_fake_microsoft() {
        let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
        rt.block_on(async {
            let (port, mut seen) = crate::http::tests::serve(vec![
                json("200 OK", r#"{"access_token":"A1","refresh_token":"R1","expires_in":3600}"#),
                json("200 OK", r#"{"access_token":"A2","refresh_token":"R2","expires_in":3600}"#),
                json("400 Bad Request", r#"{"error":"invalid_grant","error_description":"AADSTS50173: The provided grant has expired due to it being revoked."}"#),
            ])
            .await;
            let url = format!("http://127.0.0.1:{port}/common/oauth2/v2.0/token");
            let p = Pending::begin(THUNDERBIRD).unwrap();
            let t = p.grant("C0DE".into()).redeem(&url).await.unwrap();
            assert_eq!((t.access.as_str(), t.refresh.as_str()), ("A1", "R1"));
            let sent = seen.recv().await.unwrap();
            assert!(sent.starts_with("POST /common/oauth2/v2.0/token HTTP/1.1"), "{sent}");
            assert!(sent.contains("grant_type=authorization_code&code=C0DE&redirect_uri=https%3A%2F%2Flocalhost&code_verifier="));

            // A session that's about to run out refreshes, and keeps the new
            // refresh token at once.
            let saved = Arc::new(Mutex::new(Vec::<String>::new()));
            let keep = saved.clone();
            let s = Session::new(
                THUNDERBIRD,
                &url,
                t.refresh,
                Some((t.access, Instant::now() + Duration::from_secs(30))),
                Box::new(move |r| {
                    keep.lock().unwrap().push(r.to_string());
                    Ok(())
                }),
            );
            assert_eq!(s.access().await, Ok("A2".into()));
            assert_eq!(*saved.lock().unwrap(), vec!["R2".to_string()]);
            let sent = seen.recv().await.unwrap();
            assert!(sent.contains("grant_type=refresh_token&refresh_token=R1&"), "{sent}");
            // Still good: no new request.
            assert_eq!(s.access().await, Ok("A2".into()));
            // Turned down by the server, then revoked by Microsoft.
            s.forget().await;
            assert_eq!(s.access().await, Err(Trouble::Revoked("The provided grant has expired due to it being revoked.".into())));
            assert!(seen.recv().await.unwrap().contains("refresh_token=R2"));
        });
    }

    /// Microsoft shows its sign-in page for these settings, rather than an
    /// error about the client, the scopes or the redirect. Nothing personal
    /// is sent: no address, no login hint.
    #[test]
    #[ignore = "talks to Microsoft"]
    fn microsoft_shows_its_sign_in_page() {
        let p = Pending::begin(THUNDERBIRD).unwrap();
        let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
        let r = rt.block_on(http::send(&http::Request::get(&p.url, 8 << 20))).unwrap();
        let body = String::from_utf8_lossy(&r.body);
        let codes: Vec<&str> = body
            .match_indices("AADSTS")
            .map(|(i, _)| &body[i..body[i..].find(|c: char| !c.is_ascii_alphanumeric()).map_or(body.len(), |e| i + e)])
            .collect();
        let title = body.split("<title>").nth(1).and_then(|t| t.split("</title>").next()).unwrap_or("");
        eprintln!("status {} · {} bytes · title {title:?} · codes {codes:?}", r.status, body.len());
        assert_eq!(r.status, 200);
        assert!(codes.is_empty(), "{codes:?}");
    }

    #[test]
    fn listening_for_the_browser() {
        let p = Pending::begin("00000000-1111-2222-3333-444444444444").unwrap();
        assert!(!p.pastes());
        let redirect = p.url.split("redirect_uri=").nth(1).unwrap().split('&').next().unwrap();
        let port: u16 = crate::html::url_decode(redirect).strip_prefix("http://localhost:").unwrap().parse().unwrap();
        let get = |target: &str| {
            let mut s = TcpStream::connect(("127.0.0.1", port)).unwrap();
            write!(s, "GET {target} HTTP/1.1\r\nHost: localhost:{port}\r\nAccept: text/html\r\n\r\n").unwrap();
            let mut page = String::new();
            s.read_to_string(&mut page).unwrap();
            page
        };
        // A browser asking for something else first gets nothing.
        assert!(get("/favicon.ico").starts_with("HTTP/1.1 404"));
        let page = get(&format!("/?code=abc&state={}", p.state));
        assert!(page.starts_with("HTTP/1.1 200 OK") && page.contains("Signed in"), "{page}");
        let code = p.back.as_ref().unwrap().recv_timeout(Duration::from_secs(5)).unwrap();
        assert_eq!(code, Ok("abc".into()));
    }
}
