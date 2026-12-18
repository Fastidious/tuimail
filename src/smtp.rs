//! Sending over SMTP submission: TLS from the first byte on port 465,
//! STARTTLS anywhere else, and never a password in the clear. One
//! connection per message: sending is rare, and a fresh connection never
//! trips over one the server quietly dropped.

use std::time::Duration;

use tokio::io::{AsyncBufReadExt, AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, BufReader};

use crate::account::{Account, Login};
use crate::data::human_size;
use crate::mime::base64_encode;

/// How long to wait for an answer to a command.
const WAIT: Duration = Duration::from_secs(60);
/// After the whole message: servers scan it before they answer.
const WAIT_DATA: Duration = Duration::from_secs(300);
const MAX_LINE: u64 = 4096;

/// Why a message didn't go.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SendError {
    /// Worth trying again later: the network, or a server's "not now" (4xx).
    Later(String),
    /// The server won't take it as it is (5xx); something has to change.
    Refused(String),
    /// The password was turned down.
    Auth(String),
}

impl SendError {
    pub fn text(&self) -> &str {
        match self {
            SendError::Later(s) | SendError::Refused(s) | SendError::Auth(s) => s,
        }
    }
}

/// Who it's from and to, as the server is told: Bcc is only here, never
/// in the headers.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Envelope {
    pub from: String,
    pub to: Vec<String>,
}

#[derive(Clone, Debug)]
struct Reply {
    code: u16,
    lines: Vec<String>,
}

fn is_enhanced(s: &str) -> bool {
    let p: Vec<&str> = s.split('.').collect();
    p.len() == 3
        && matches!(p[0], "2" | "4" | "5")
        && p.iter().all(|x| !x.is_empty() && x.bytes().all(|b| b.is_ascii_digit()))
}

/// Server words fit to show: no control characters, one line, not endless.
fn clean(s: &str) -> String {
    let one: String = s.chars().map(|c| if c.is_control() { ' ' } else { c }).collect();
    let mut out = one.split_whitespace().collect::<Vec<_>>().join(" ");
    if out.chars().count() > 300 {
        out = out.chars().take(299).collect::<String>() + "…";
    }
    out
}

impl Reply {
    fn ok(&self) -> bool {
        (200..400).contains(&self.code)
    }

    /// What the server said, in words: "No such user (550 5.1.1)".
    fn text(&self) -> String {
        let mut status = self.code.to_string();
        let mut words = Vec::new();
        for l in &self.lines {
            let l = l.trim();
            let (first, rest) = l.split_once(' ').unwrap_or((l, ""));
            if is_enhanced(first) {
                if status.len() == 3 {
                    status = format!("{} {first}", self.code);
                }
                words.push(rest);
            } else {
                words.push(l);
            }
        }
        let words = clean(&words.join(" "));
        if words.is_empty() { format!("the server said {status}") } else { format!("{words} ({status})") }
    }

    fn fail(&self, what: &str) -> SendError {
        let t = format!("{what}: {}", self.text());
        if self.code >= 500 { SendError::Refused(t) } else { SendError::Later(t) }
    }
}

fn lost(e: impl std::fmt::Display) -> SendError {
    SendError::Later(format!("the connection broke ({e})"))
}

struct Conn<S> {
    io: BufReader<S>,
}

impl<S: AsyncRead + AsyncWrite + Unpin> Conn<S> {
    fn new(s: S) -> Self {
        Conn { io: BufReader::new(s) }
    }

    async fn line(&mut self, wait: Duration) -> Result<String, SendError> {
        let mut buf = Vec::new();
        let mut limited = (&mut self.io).take(MAX_LINE);
        let n = tokio::time::timeout(wait, limited.read_until(b'\n', &mut buf))
            .await
            .map_err(|_| SendError::Later("the server stopped answering".into()))?
            .map_err(lost)?;
        if n == 0 {
            return Err(SendError::Later("the server closed the connection".into()));
        }
        if !buf.ends_with(b"\n") {
            return Err(SendError::Later("the server sent a line that never ended".into()));
        }
        Ok(String::from_utf8_lossy(&buf).trim_end_matches(['\r', '\n']).to_string())
    }

    async fn reply(&mut self, wait: Duration) -> Result<Reply, SendError> {
        let mut lines = Vec::new();
        loop {
            let l = self.line(wait).await?;
            let code = l
                .get(..3)
                .and_then(|c| c.parse::<u16>().ok())
                .filter(|c| (200..600).contains(c))
                .ok_or_else(|| SendError::Later(format!("the server said something unexpected: {}", clean(&l))))?;
            let more = l.as_bytes().get(3) == Some(&b'-');
            lines.push(l.get(4..).unwrap_or("").to_string());
            if !more {
                return Ok(Reply { code, lines });
            }
            if lines.len() > 200 {
                return Err(SendError::Later("the server's answer went on and on".into()));
            }
        }
    }

    async fn write(&mut self, bytes: &[u8]) -> Result<(), SendError> {
        for chunk in bytes.chunks(64 * 1024) {
            tokio::time::timeout(WAIT, self.io.write_all(chunk))
                .await
                .map_err(|_| SendError::Later("the server stopped taking data".into()))?
                .map_err(lost)?;
        }
        tokio::time::timeout(WAIT, self.io.flush())
            .await
            .map_err(|_| SendError::Later("the server stopped taking data".into()))?
            .map_err(lost)
    }

    async fn command(&mut self, line: &str) -> Result<Reply, SendError> {
        self.write(format!("{line}\r\n").as_bytes()).await?;
        self.reply(WAIT).await
    }

    /// The bare connection, to start TLS on. Anything the server sent
    /// past its "go ahead" would be read as if it came over TLS, so a
    /// tampered connection is refused here.
    fn into_inner(self) -> Result<S, SendError> {
        if !self.io.buffer().is_empty() {
            return Err(SendError::Refused(
                "the server sent more than it should before encryption started, so tuimail stopped".into(),
            ));
        }
        Ok(self.io.into_inner())
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct Ext {
    starttls: bool,
    auth: Vec<String>,
    size: Option<u64>,
    smtputf8: bool,
}

fn parse_ext(r: &Reply) -> Ext {
    let mut ext = Ext::default();
    // The first line is the server's name and greeting.
    for l in r.lines.iter().skip(1) {
        let mut words = l.split_whitespace();
        let kw = words.next().unwrap_or("").to_ascii_uppercase();
        match kw.as_str() {
            "STARTTLS" => ext.starttls = true,
            "SMTPUTF8" => ext.smtputf8 = true,
            "SIZE" => ext.size = words.next().and_then(|n| n.parse().ok()).filter(|n| *n > 0),
            "AUTH" => ext.auth.extend(words.map(str::to_ascii_uppercase)),
            k if k.starts_with("AUTH=") => {
                ext.auth.push(k["AUTH=".len()..].to_string());
                ext.auth.extend(words.map(str::to_ascii_uppercase));
            }
            _ => {}
        }
    }
    ext.auth.dedup();
    ext
}

/// Read the greeting and introduce ourselves.
async fn greet<S: AsyncRead + AsyncWrite + Unpin>(c: &mut Conn<S>, me: &str) -> Result<Ext, SendError> {
    let hello = c.reply(WAIT).await?;
    if hello.code != 220 {
        return Err(hello.fail("the server won't talk now"));
    }
    ehlo(c, me).await
}

async fn ehlo<S: AsyncRead + AsyncWrite + Unpin>(c: &mut Conn<S>, me: &str) -> Result<Ext, SendError> {
    let r = c.command(&format!("EHLO {me}")).await?;
    if !r.ok() {
        return Err(r.fail("the server didn't take our greeting"));
    }
    Ok(parse_ext(&r))
}

async fn login<S: AsyncRead + AsyncWrite + Unpin>(
    c: &mut Conn<S>,
    ext: &Ext,
    user: &str,
    login: &Login,
) -> Result<(), SendError> {
    let password = match login {
        Login::Password(p) => p.as_str(),
        Login::Bearer(token) => return bearer(c, user, token).await,
    };
    let has = |m: &str| ext.auth.iter().any(|a| a == m);
    let r = if has("PLAIN") {
        let token = base64_encode(format!("\0{user}\0{password}").as_bytes());
        c.command(&format!("AUTH PLAIN {token}")).await?
    } else if has("LOGIN") {
        let r = c.command("AUTH LOGIN").await?;
        if r.code != 334 {
            return Err(r.fail("sign-in"));
        }
        let r = c.command(&base64_encode(user.as_bytes())).await?;
        if r.code != 334 {
            return Err(r.fail("sign-in"));
        }
        c.command(&base64_encode(password.as_bytes())).await?
    } else if ext.auth.is_empty() {
        return Err(SendError::Refused(
            "the server doesn't ask for a password, and tuimail only sends through one you sign in to".into(),
        ));
    } else {
        return Err(SendError::Refused(format!(
            "the server signs in only in ways tuimail doesn't know ({})",
            ext.auth.join(", ")
        )));
    };
    match r.code {
        235 => Ok(()),
        c if c >= 500 => Err(SendError::Auth(format!("the server turned the password down: {}", r.text()))),
        _ => Err(r.fail("sign-in")),
    }
}

/// XOAUTH2. A refusal comes as a 334 with the details, answered with an
/// empty line before the final word.
async fn bearer<S: AsyncRead + AsyncWrite + Unpin>(c: &mut Conn<S>, user: &str, token: &str) -> Result<(), SendError> {
    let mut r =
        c.command(&format!("AUTH XOAUTH2 {}", base64_encode(crate::oauth::xoauth2(user, token).as_bytes()))).await?;
    if r.code == 334 {
        r = c.command("").await?;
    }
    match r.code {
        235 => Ok(()),
        c if c >= 500 => Err(SendError::Auth(format!("the server turned the Microsoft sign-in down: {}", r.text()))),
        _ => Err(r.fail("sign-in")),
    }
}

/// An address that can't break out of its command.
fn plain_address(a: &str) -> bool {
    a.contains('@') && !a.chars().any(|c| c.is_control() || c.is_whitespace() || matches!(c, '<' | '>'))
}

/// Lines starting with a dot get another; every line ends in CRLF; then
/// the lone dot that ends it.
fn stuff(data: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(data.len() + data.len() / 50 + 8);
    let mut start = true;
    let mut i = 0;
    while i < data.len() {
        let b = data[i];
        if start && b == b'.' {
            out.push(b'.');
        }
        match b {
            b'\r' if data.get(i + 1) == Some(&b'\n') => {
                out.extend_from_slice(b"\r\n");
                i += 1;
                start = true;
            }
            b'\r' | b'\n' => {
                out.extend_from_slice(b"\r\n");
                start = true;
            }
            _ => {
                out.push(b);
                start = false;
            }
        }
        i += 1;
    }
    if !out.ends_with(b"\r\n") {
        out.extend_from_slice(b"\r\n");
    }
    out.extend_from_slice(b".\r\n");
    out
}

async fn transmit<S: AsyncRead + AsyncWrite + Unpin>(
    c: &mut Conn<S>,
    ext: &Ext,
    env: &Envelope,
    data: &[u8],
) -> Result<(), SendError> {
    if let Some(bad) = std::iter::once(&env.from).chain(&env.to).find(|a| !plain_address(a)) {
        return Err(SendError::Refused(format!("“{}” isn't an address tuimail can send to", clean(bad))));
    }
    if env.to.is_empty() {
        return Err(SendError::Refused("there's nobody to send it to".into()));
    }
    let ascii = env.from.is_ascii() && env.to.iter().all(|a| a.is_ascii());
    if !ascii && !ext.smtputf8 {
        return Err(SendError::Refused("an address has letters this server can't send to".into()));
    }
    if let Some(max) = ext.size
        && data.len() as u64 > max
    {
        return Err(SendError::Refused(format!(
            "the message is {}, and the server takes at most {}",
            human_size(data.len() as u64),
            human_size(max)
        )));
    }
    let mut mail = format!("MAIL FROM:<{}>", env.from);
    if ext.size.is_some() {
        mail.push_str(&format!(" SIZE={}", data.len()));
    }
    if !ascii {
        mail.push_str(" SMTPUTF8");
    }
    let r = c.command(&mail).await?;
    if !r.ok() {
        return Err(r.fail(&format!("the server won't send from {}", env.from)));
    }
    for to in &env.to {
        let r = c.command(&format!("RCPT TO:<{to}>")).await?;
        if !r.ok() {
            // Nobody gets it unless everybody can.
            let _ = c.command("RSET").await;
            return Err(r.fail(to));
        }
    }
    let r = c.command("DATA").await?;
    if r.code != 354 {
        let _ = c.command("RSET").await;
        return Err(r.fail("the server won't take the message"));
    }
    c.write(&stuff(data)).await?;
    let r = c.reply(WAIT_DATA).await?;
    if !r.ok() {
        return Err(r.fail("the server refused the message"));
    }
    Ok(())
}

async fn session<S: AsyncRead + AsyncWrite + Unpin>(
    c: &mut Conn<S>,
    ext: &Ext,
    user: &str,
    how: &Login,
    job: Option<(&Envelope, &[u8])>,
) -> Result<(), SendError> {
    login(c, ext, user, how).await?;
    if let Some((env, data)) = job {
        transmit(c, ext, env, data).await?;
    }
    let _ = tokio::time::timeout(Duration::from_secs(5), c.command("QUIT")).await;
    Ok(())
}

/// How we name ourselves in EHLO: our address on this connection, which
/// the server sees anyway, rather than the computer's name.
fn helo_name(tcp: &tokio::net::TcpStream) -> String {
    match tcp.local_addr() {
        Ok(std::net::SocketAddr::V4(a)) => format!("[{}]", a.ip()),
        Ok(std::net::SocketAddr::V6(a)) => format!("[IPv6:{}]", a.ip()),
        Err(_) => "[127.0.0.1]".into(),
    }
}

type Tls = tokio_rustls::client::TlsStream<tokio::net::TcpStream>;

async fn open(account: &Account) -> Result<(Conn<Tls>, Ext), SendError> {
    let host = account.smtp_host.as_str();
    let ca = account.ca_file.as_deref();
    let tcp = crate::net::tcp(host, account.smtp_port).await.map_err(SendError::Later)?;
    let me = helo_name(&tcp);
    if account.smtp_starttls() {
        let mut plain = Conn::new(tcp);
        let ext = greet(&mut plain, &me).await?;
        if !ext.starttls {
            return Err(SendError::Refused(format!(
                "{host} doesn't offer encryption (STARTTLS), and tuimail won't send your password without it"
            )));
        }
        let r = plain.command("STARTTLS").await?;
        if r.code != 220 {
            return Err(r.fail("STARTTLS"));
        }
        let tls = crate::net::tls(plain.into_inner()?, host, ca).await.map_err(SendError::Later)?;
        let mut c = Conn::new(tls);
        // What the server offered before encryption doesn't count.
        let ext = ehlo(&mut c, &me).await?;
        Ok((c, ext))
    } else {
        let tls = crate::net::tls(tcp, host, ca).await.map_err(SendError::Later)?;
        let mut c = Conn::new(tls);
        let ext = greet(&mut c, &me).await?;
        Ok((c, ext))
    }
}

/// Send one message.
pub async fn send(account: &Account, how: &Login, env: &Envelope, data: &[u8]) -> Result<(), SendError> {
    let (mut c, ext) = open(account).await?;
    session(&mut c, &ext, &account.username, how, Some((env, data))).await
}

/// Sign in and out again, to see that sending will work.
pub async fn check(account: &Account, how: &Login) -> Result<(), SendError> {
    let (mut c, ext) = open(account).await?;
    session(&mut c, &ext, &account.username, how, None).await
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, DuplexStream};

    enum Step {
        /// Expect a command starting with this; answer with that.
        Cmd(&'static str, &'static str),
        /// Read the message up to the lone dot; answer.
        Data(&'static str),
    }

    /// A scripted server. Returns what it was sent, the message as one
    /// entry with its dot-stuffing intact.
    async fn fake(server: DuplexStream, greeting: &'static str, script: Vec<Step>) -> Vec<String> {
        let (r, mut w) = tokio::io::split(server);
        let mut r = tokio::io::BufReader::new(r);
        let mut got = Vec::new();
        w.write_all(greeting.as_bytes()).await.unwrap();
        for step in script {
            match step {
                Step::Cmd(want, answer) => {
                    let mut line = String::new();
                    if r.read_line(&mut line).await.unwrap() == 0 {
                        break;
                    }
                    let line = line.trim_end().to_string();
                    assert!(line.starts_with(want), "expected {want}, got {line}");
                    got.push(line);
                    w.write_all(format!("{answer}\r\n").as_bytes()).await.unwrap();
                }
                Step::Data(answer) => {
                    let mut data = Vec::new();
                    loop {
                        let mut l = Vec::new();
                        r.read_until(b'\n', &mut l).await.unwrap();
                        if l == b".\r\n" || l.is_empty() {
                            break;
                        }
                        data.extend(l);
                    }
                    got.push(String::from_utf8(data).unwrap());
                    w.write_all(format!("{answer}\r\n").as_bytes()).await.unwrap();
                }
            }
        }
        got
    }

    fn env(to: &[&str]) -> Envelope {
        Envelope { from: "me@here.example".into(), to: to.iter().map(|s| s.to_string()).collect() }
    }

    async fn run(script: Vec<Step>, job: Option<(&Envelope, &[u8])>) -> (Result<(), SendError>, Vec<String>) {
        run_as(script, job, &Login::Password("pw".into())).await
    }

    async fn run_as(
        script: Vec<Step>,
        job: Option<(&Envelope, &[u8])>,
        how: &Login,
    ) -> (Result<(), SendError>, Vec<String>) {
        let (client, server) = tokio::io::duplex(1 << 16);
        let srv = tokio::spawn(fake(server, "220 fake ESMTP ready\r\n", script));
        let mut c = Conn::new(client);
        let result = async {
            let ext = greet(&mut c, "[127.0.0.1]").await?;
            session(&mut c, &ext, "me@here.example", how, job).await
        }
        .await;
        drop(c);
        (result, srv.await.unwrap())
    }

    fn rt() -> tokio::runtime::Runtime {
        tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap()
    }

    const EHLO: &str = "250-fake.example greets you\r\n250-SIZE 5000\r\n250-8BITMIME\r\n250 AUTH LOGIN PLAIN";

    #[test]
    fn sends_with_dots_stuffed() {
        let data = b"Subject: hi\r\n\r\nline one\r\n.hidden line\r\n..two dots\r\nend";
        let e = env(&["ada@there.example", "bo@there.example"]);
        let (result, got) = rt().block_on(run(
            vec![
                Step::Cmd("EHLO [127.0.0.1]", EHLO),
                Step::Cmd("AUTH PLAIN ", "235 2.7.0 Accepted"),
                Step::Cmd("MAIL FROM:<me@here.example> SIZE=", "250 ok"),
                Step::Cmd("RCPT TO:<ada@there.example>", "250 ok"),
                Step::Cmd("RCPT TO:<bo@there.example>", "250 ok"),
                Step::Cmd("DATA", "354 go ahead"),
                Step::Data("250 2.0.0 queued as 1234"),
                Step::Cmd("QUIT", "221 bye"),
            ],
            Some((&e, data)),
        ));
        assert_eq!(result, Ok(()));
        let token = got[1].strip_prefix("AUTH PLAIN ").unwrap();
        assert_eq!(crate::mime::decode_binary(token.as_bytes(), "base64"), b"\0me@here.example\0pw");
        assert_eq!(got[6], "Subject: hi\r\n\r\nline one\r\n..hidden line\r\n...two dots\r\nend\r\n");
    }

    #[test]
    fn one_bad_recipient_stops_it() {
        let e = env(&["ada@there.example", "nobody@there.example"]);
        let (result, got) = rt().block_on(run(
            vec![
                Step::Cmd("EHLO", EHLO),
                Step::Cmd("AUTH PLAIN", "235 ok"),
                Step::Cmd("MAIL FROM", "250 ok"),
                Step::Cmd("RCPT TO:<ada@", "250 ok"),
                Step::Cmd(
                    "RCPT TO:<nobody@",
                    "550-5.1.1 The email account that you tried to reach does not exist.\r\n550 5.1.1 Please check it.",
                ),
                Step::Cmd("RSET", "250 ok"),
            ],
            Some((&e, b"x")),
        ));
        assert_eq!(
            result,
            Err(SendError::Refused(
                "nobody@there.example: The email account that you tried to reach does not exist. Please check it. (550 5.1.1)"
                    .into()
            ))
        );
        assert!(!got.iter().any(|l| l == "DATA"));
    }

    #[test]
    fn password_turned_down_and_busy_server() {
        let (result, _) = rt().block_on(run(
            vec![Step::Cmd("EHLO", EHLO), Step::Cmd("AUTH PLAIN", "535 5.7.8 Username and Password not accepted")],
            None,
        ));
        assert!(matches!(result, Err(SendError::Auth(ref m)) if m.contains("not accepted (535 5.7.8)")), "{result:?}");
        let e = env(&["ada@there.example"]);
        let (result, _) = rt().block_on(run(
            vec![
                Step::Cmd("EHLO", EHLO),
                Step::Cmd("AUTH PLAIN", "235 ok"),
                Step::Cmd("MAIL FROM", "451 4.3.0 Try again later"),
            ],
            Some((&e, b"x")),
        ));
        assert!(matches!(result, Err(SendError::Later(_))), "{result:?}");
    }

    #[test]
    fn login_when_plain_isnt_offered() {
        let (result, got) = rt().block_on(run(
            vec![
                Step::Cmd("EHLO", "250-fake\r\n250 AUTH=LOGIN"),
                Step::Cmd("AUTH LOGIN", "334 VXNlcm5hbWU6"),
                Step::Cmd("bWVAaGVyZS5leGFtcGxl", "334 UGFzc3dvcmQ6"),
                Step::Cmd("cHc=", "235 ok"),
                Step::Cmd("QUIT", "221 bye"),
            ],
            None,
        ));
        assert_eq!(result, Ok(()));
        assert_eq!(got.len(), 5);
    }

    #[test]
    fn microsoft_sign_in() {
        let token = Login::Bearer("T0K".into());
        let ehlo = "250-smtp.example\r\n250-AUTH LOGIN XOAUTH2\r\n250 8BITMIME";
        let (result, got) = rt().block_on(run_as(
            vec![Step::Cmd("EHLO", ehlo), Step::Cmd("AUTH XOAUTH2 ", "235 2.7.0 ok"), Step::Cmd("QUIT", "221 bye")],
            None,
            &token,
        ));
        assert_eq!(result, Ok(()));
        let sent = got[1].strip_prefix("AUTH XOAUTH2 ").unwrap();
        assert_eq!(
            String::from_utf8(crate::mime::decode_binary(sent.as_bytes(), "base64")).unwrap(),
            "user=me@here.example\x01auth=Bearer T0K\x01\x01"
        );
        // Turned down: the details come as a 334, answered with nothing.
        let (result, got) = rt().block_on(run_as(
            vec![
                Step::Cmd("EHLO", ehlo),
                Step::Cmd("AUTH XOAUTH2 ", "334 eyJzdGF0dXMiOiI0MDEifQ=="),
                Step::Cmd("", "535 5.7.3 Authentication unsuccessful"),
            ],
            None,
            &token,
        ));
        assert!(
            matches!(result, Err(SendError::Auth(ref m)) if m.contains("Authentication unsuccessful")),
            "{result:?}"
        );
        assert_eq!(got.last().map(String::as_str), Some(""));
    }

    #[test]
    fn refuses_before_talking() {
        // Too big for the server's SIZE.
        let big = vec![b'a'; 6000];
        let e = env(&["ada@there.example"]);
        let (result, got) =
            rt().block_on(run(vec![Step::Cmd("EHLO", EHLO), Step::Cmd("AUTH PLAIN", "235 ok")], Some((&e, &big))));
        assert!(matches!(result, Err(SendError::Refused(ref m)) if m.contains("at most 5 KB")), "{result:?}");
        assert_eq!(got.len(), 2, "no MAIL FROM");
        // An address that would smuggle in another command.
        let e = env(&["ada@there.example>\r\nRCPT TO:<eve@else.example"]);
        let (result, _) =
            rt().block_on(run(vec![Step::Cmd("EHLO", EHLO), Step::Cmd("AUTH PLAIN", "235 ok")], Some((&e, b"x"))));
        assert!(matches!(result, Err(SendError::Refused(ref m)) if m.contains("isn't an address")), "{result:?}");
        // No way to sign in.
        let (result, _) = rt().block_on(run(vec![Step::Cmd("EHLO", "250-fake\r\n250 SIZE 100")], None));
        assert!(matches!(result, Err(SendError::Refused(ref m)) if m.contains("doesn't ask for a password")));
    }

    #[test]
    fn nothing_extra_before_tls() {
        rt().block_on(async {
            let (client, mut server) = tokio::io::duplex(1024);
            server.write_all(b"220 go ahead\r\n250 injected\r\n").await.unwrap();
            let mut c = Conn::new(client);
            let r = c.reply(WAIT).await.unwrap();
            assert_eq!(r.code, 220);
            assert!(matches!(c.into_inner(), Err(SendError::Refused(_))));
        });
    }

    #[test]
    fn extensions_and_stuffing() {
        let r = Reply {
            code: 250,
            lines: vec!["smtp.example".into(), "STARTTLS".into(), "SIZE 35882577".into(), "AUTH PLAIN XOAUTH2".into()],
        };
        let ext = parse_ext(&r);
        assert!(ext.starttls);
        assert_eq!(ext.size, Some(35882577));
        assert_eq!(ext.auth, vec!["PLAIN", "XOAUTH2"]);
        assert_eq!(stuff(b".a\nb\r.c"), b"..a\r\nb\r\n..c\r\n.\r\n");
        assert_eq!(stuff(b"a\r\n"), b"a\r\n.\r\n");
        let r = Reply { code: 421, lines: vec!["4.7.0 Try \x1b[31magain".into()] };
        assert_eq!(r.text(), "Try [31magain (421 4.7.0)");
    }
}
