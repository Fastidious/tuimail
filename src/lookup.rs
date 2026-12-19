//! Finding an address's mail servers from its domain: who takes its mail
//! (MX), then the servers it publishes (SRV, RFC 6186 and 8314), then its
//! own autoconfig file, over HTTPS. Only the domain is asked about, never
//! the address, and nothing found is connected to until you say so: names
//! from DNS are only as good as the network they came over.

use std::net::{IpAddr, SocketAddr};
use std::time::Duration;

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpStream, UdpSocket};
use tokio::time::timeout;

use crate::account::Provider;

/// Servers as the Add account window takes them: "host:port".
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Servers {
    pub imap: String,
    /// Empty if only the one for reading was found.
    pub smtp: String,
    /// You sign in with the part before the @, not the whole address.
    pub short_login: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Found {
    /// A service we know hosts it.
    Service(Provider),
    Servers(Servers),
    Nothing,
}

/// Look a domain up. Takes a few seconds at worst; call it from a thread.
pub fn find(domain: &str) -> Found {
    let Ok(rt) = tokio::runtime::Builder::new_current_thread().enable_all().build() else { return Found::Nothing };
    let servers = std::fs::read_to_string("/etc/resolv.conf").map(|t| resolvers(&t)).unwrap_or_default();
    rt.block_on(async {
        timeout(Duration::from_secs(20), find_with(domain, &servers, true)).await.unwrap_or(Found::Nothing)
    })
}

async fn find_with(domain: &str, dns: &[SocketAddr], web: bool) -> Found {
    let domain = domain.trim_end_matches('.').to_ascii_lowercase();
    if !host_like(&domain) {
        return Found::Nothing;
    }
    let srv = |service: &'static str| {
        let name = format!("_{service}._tcp.{domain}");
        async move { best(ask(dns, &name, SRV).await.unwrap_or_default()) }
    };
    let (mx, imaps, imap, submissions, submission) =
        tokio::join!(ask(dns, &domain, MX), srv("imaps"), srv("imap"), srv("submissions"), srv("submission"));
    if let Some(p) = host_of_mail(mx.unwrap_or_default()) {
        return Found::Service(p);
    }
    // Only what tuimail connects to safely: TLS from the start, or the
    // ports where it upgrades and won't go on without.
    let reads = imaps.filter(|(_, port)| *port != 143).or(imap.filter(|(_, port)| *port == 143));
    let sends = submissions.filter(|(_, port)| *port == 465).or(submission.filter(|(_, port)| *port != 465));
    if let Some((host, port)) = reads {
        let smtp = sends.map(|(h, p)| format!("{h}:{p}")).unwrap_or_default();
        return Found::Servers(Servers { imap: format!("{host}:{port}"), smtp, short_login: false });
    }
    if web {
        for url in [
            format!("https://autoconfig.{domain}/mail/config-v1.1.xml"),
            format!("https://{domain}/.well-known/autoconfig/mail/config-v1.1.xml"),
        ] {
            let get = crate::http::Request::get(&url, 1 << 16);
            let got = timeout(Duration::from_secs(6), crate::http::send(&get)).await;
            if let Ok(Ok(r)) = got
                && r.status == 200
                && let Some(s) = autoconfig(&String::from_utf8_lossy(&r.body), &domain)
            {
                return Found::Servers(s);
            }
        }
    }
    Found::Nothing
}

/// A name that can be a server's: letters, digits and hyphens, with dots.
fn host_like(s: &str) -> bool {
    let label = |l: &str| {
        (1..=63).contains(&l.len())
            && l.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
            && !l.starts_with('-')
            && !l.ends_with('-')
    };
    s.len() <= 253 && s.contains('.') && s.split('.').all(label)
}

/// The service that takes a domain's mail, if it's one we know.
fn host_of_mail(mx: Vec<Answer>) -> Option<Provider> {
    let first =
        mx.into_iter().filter_map(|a| if let Answer::Mx(pref, h) = a { Some((pref, h)) } else { None }).min()?;
    let host = first.1;
    let of = |site: &str| host == site || host.ends_with(&format!(".{site}"));
    if of("icloud.com") {
        Some(Provider::ICloud)
    } else if of("google.com") || of("googlemail.com") {
        Some(Provider::Gmail)
    } else if of("protection.outlook.com") || of("mx.microsoft") {
        Some(Provider::Outlook)
    } else {
        None
    }
}

/// The server to try first: the lowest priority, then the most weight.
fn best(answers: Vec<Answer>) -> Option<(String, u16)> {
    let servers = answers.into_iter().filter_map(|a| match a {
        // "." says the service isn't offered.
        Answer::Srv { priority, weight, port, host } if host_like(&host) && port != 0 => {
            Some(((priority, std::cmp::Reverse(weight)), host, port))
        }
        _ => None,
    });
    servers.min().map(|(_, host, port)| (host, port))
}

/// What an autoconfig file (Thunderbird's format) says, if it has servers
/// we can use with a password.
fn autoconfig(xml: &str, domain: &str) -> Option<Servers> {
    use scraper::{ElementRef, Html, Selector};
    let doc = Html::parse_document(xml);
    let pick = |css: &str| Selector::parse(css).ok();
    let text = |e: &ElementRef<'_>, tag: &str| -> Vec<String> {
        let Some(sel) = pick(tag) else { return Vec::new() };
        e.select(&sel).map(|x| x.text().collect::<String>().trim().to_string()).collect()
    };
    let one = |e: &ElementRef<'_>, tag: &str| text(e, tag).into_iter().next().unwrap_or_default();
    // Host, port, whether it's TLS from the start, and the login.
    let read = |e: ElementRef<'_>| {
        let host = one(&e, "hostname").replace("%EMAILDOMAIN%", domain).to_ascii_lowercase();
        let port: u16 = one(&e, "port").parse().ok()?;
        let tls = match one(&e, "sockettype").to_ascii_uppercase().as_str() {
            "SSL" | "TLS" => true,
            "STARTTLS" => false,
            _ => return None,
        };
        let ways = text(&e, "authentication");
        let password = ways.is_empty() || ways.iter().any(|w| matches!(w.as_str(), "password-cleartext" | "plain"));
        (password && host_like(&host)).then(|| (host, port, tls, one(&e, "username")))
    };
    let (host, port, _, login) = doc
        .select(&pick("incomingserver[type=imap]")?)
        .filter_map(read)
        .find(|(_, port, tls, _)| if *tls { *port != 143 } else { *port == 143 })?;
    let smtp = doc
        .select(&pick("outgoingserver[type=smtp]")?)
        .filter_map(read)
        .find(|(_, port, tls, _)| *tls == (*port == 465))
        .map(|(h, p, ..)| format!("{h}:{p}"))
        .unwrap_or_default();
    Some(Servers { imap: format!("{host}:{port}"), smtp, short_login: login == "%EMAILLOCALPART%" })
}

// ── DNS ─────────────────────────────────────────────────────────────────
// Just the two questions asked above, put to the system's own resolvers.

const MX: u16 = 15;
const SRV: u16 = 33;

#[derive(Clone, Debug, PartialEq, Eq)]
enum Answer {
    Mx(u16, String),
    Srv { priority: u16, weight: u16, port: u16, host: String },
}

/// The name servers in a resolv.conf.
fn resolvers(conf: &str) -> Vec<SocketAddr> {
    conf.lines()
        .filter_map(|l| {
            let mut words = l.split_whitespace();
            (words.next() == Some("nameserver")).then(|| words.next())?
        })
        .filter_map(|a| a.parse::<IpAddr>().ok())
        .map(|ip| SocketAddr::new(ip, 53))
        .take(3)
        .collect()
}

async fn ask(servers: &[SocketAddr], name: &str, kind: u16) -> Result<Vec<Answer>, String> {
    let mut why = "no name server".to_string();
    // Twice round: a packet can go missing.
    for server in servers.iter().chain(servers) {
        let query = question(rand::random(), name, kind);
        let got = timeout(Duration::from_millis(2500), exchange(*server, &query)).await;
        match got {
            Ok(Ok(reply)) => match answers(&reply, kind) {
                Some(a) => return Ok(a),
                None => why = format!("{server} gave no proper answer"),
            },
            Ok(Err(e)) => why = format!("{server}: {e}"),
            Err(_) => why = format!("{server} didn't answer"),
        }
    }
    Err(why)
}

/// Send a query and take the reply to it, over TCP if it's too long for a
/// packet.
async fn exchange(server: SocketAddr, query: &[u8]) -> std::io::Result<Vec<u8>> {
    let any: SocketAddr = if server.is_ipv4() { ([0, 0, 0, 0], 0).into() } else { ([0u16; 8], 0).into() };
    let socket = UdpSocket::bind(any).await?;
    socket.connect(server).await?;
    socket.send(query).await?;
    let mut buf = vec![0; 4096];
    let reply = loop {
        let n = socket.recv(&mut buf).await?;
        // Its number and its question have to be ours.
        if n >= query.len() && buf[..2] == query[..2] && buf[12..query.len()].eq_ignore_ascii_case(&query[12..]) {
            break &buf[..n];
        }
    };
    let cut_short = reply[2] & 0x02 != 0;
    if !cut_short {
        return Ok(reply.to_vec());
    }
    let mut tcp = TcpStream::connect(server).await?;
    tcp.write_all(&(query.len() as u16).to_be_bytes()).await?;
    tcp.write_all(query).await?;
    let len = tcp.read_u16().await? as usize;
    let mut reply = vec![0; len];
    tcp.read_exact(&mut reply).await?;
    if len < 12 || reply[..2] != query[..2] {
        return Err(std::io::ErrorKind::InvalidData.into());
    }
    Ok(reply)
}

fn question(id: u16, name: &str, kind: u16) -> Vec<u8> {
    let mut q = id.to_be_bytes().to_vec();
    // Recursion, please; one question.
    q.extend([1, 0, 0, 1, 0, 0, 0, 0, 0, 0]);
    for label in name.split('.') {
        q.push(label.len() as u8);
        q.extend(label.bytes());
    }
    q.push(0);
    q.extend(kind.to_be_bytes());
    q.extend([0, 1]);
    q
}

fn number(b: &[u8], at: usize) -> Option<u16> {
    Some(u16::from_be_bytes([*b.get(at)?, *b.get(at + 1)?]))
}

/// The name at `at`, and where what follows it starts.
fn name(b: &[u8], mut at: usize) -> Option<(String, usize)> {
    let mut out = String::new();
    let mut after = None;
    // A name has at most 127 labels; more is a loop.
    for _ in 0..128 {
        let len = *b.get(at)? as usize;
        match len {
            0 => return Some((out, after.unwrap_or(at + 1))),
            // The rest of it is somewhere earlier.
            0xC0.. => {
                after.get_or_insert(at + 2);
                at = (number(b, at)? & 0x3FFF) as usize;
            }
            1..=63 => {
                let label = std::str::from_utf8(b.get(at + 1..at + 1 + len)?).ok()?;
                if !out.is_empty() {
                    out.push('.');
                }
                out.push_str(&label.to_ascii_lowercase());
                at += 1 + len;
            }
            _ => return None,
        }
    }
    None
}

/// The answers of one kind in a reply; None if it can't be read, or says
/// the server failed.
fn answers(b: &[u8], kind: u16) -> Option<Vec<Answer>> {
    let flags = number(b, 2)?;
    match (flags & 0x8000, flags & 0xF) {
        (0x8000, 0) => {}
        // There's no such name.
        (0x8000, 3) => return Some(Vec::new()),
        _ => return None,
    }
    let mut at = 12;
    for _ in 0..number(b, 4)? {
        at = name(b, at)?.1 + 4;
    }
    let mut out = Vec::new();
    for _ in 0..number(b, 6)? {
        let start = name(b, at)?.1;
        let (this, len) = (number(b, start)?, number(b, start + 8)? as usize);
        let data = start + 10;
        b.get(data..data + len)?;
        match this {
            MX if kind == MX => out.push(Answer::Mx(number(b, data)?, name(b, data + 2)?.0)),
            SRV if kind == SRV => out.push(Answer::Srv {
                priority: number(b, data)?,
                weight: number(b, data + 2)?,
                port: number(b, data + 4)?,
                host: name(b, data + 6)?.0,
            }),
            _ => {}
        }
        at = data + len;
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A record's kind and data.
    type Record = (u16, Vec<u8>);

    fn reply(query: &[u8], records: &[Record]) -> Vec<u8> {
        let mut r = query.to_vec();
        r[2] = 0x81;
        r[3] = 0x80;
        r[7] = records.len() as u8;
        for (kind, data) in records {
            r.extend([0xC0, 12]); // the name asked about
            r.extend(kind.to_be_bytes());
            r.extend([0, 1, 0, 0, 0, 60]);
            r.extend((data.len() as u16).to_be_bytes());
            r.extend(data);
        }
        r
    }

    fn wire(host: &str) -> Vec<u8> {
        let q = question(0, host, 0);
        q[12..q.len() - 4].to_vec()
    }

    fn mx(pref: u16, host: &str) -> Record {
        (MX, [pref.to_be_bytes().to_vec(), wire(host)].concat())
    }

    fn srv(priority: u16, weight: u16, port: u16, host: &str) -> Record {
        let numbers = [priority, weight, port].map(u16::to_be_bytes).concat();
        (SRV, [numbers, if host == "." { vec![0] } else { wire(host) }].concat())
    }

    /// What's found for example.org from a name server with these records.
    fn found(zone: Vec<(&'static str, Vec<Record>)>) -> Found {
        let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
        rt.block_on(async {
            let socket = UdpSocket::bind("127.0.0.1:0").await.unwrap();
            let dns = [socket.local_addr().unwrap()];
            let server = async {
                let mut buf = [0; 512];
                loop {
                    let (n, from) = socket.recv_from(&mut buf).await.unwrap();
                    let asked = name(&buf[..n], 12).unwrap().0;
                    let records = zone.iter().find(|(z, _)| *z == asked).map(|(_, r)| r.as_slice()).unwrap_or(&[]);
                    // Somebody else's answer first: it isn't taken.
                    let mut wrong = reply(&buf[..n], &[mx(0, "evil.example")]);
                    wrong[0] ^= 1;
                    socket.send_to(&wrong, from).await.unwrap();
                    socket.send_to(&reply(&buf[..n], records), from).await.unwrap();
                }
            };
            tokio::select! {
                f = find_with("Example.ORG", &dns, false) => f,
                () = server => unreachable!(),
            }
        })
    }

    #[test]
    fn the_domain_says_who_has_its_mail() {
        let by = |host| found(vec![("example.org", vec![mx(20, "backup.example.net"), mx(5, host)])]);
        assert_eq!(by("mx01.mail.icloud.com"), Found::Service(Provider::ICloud));
        assert_eq!(by("ASPMX.L.google.com"), Found::Service(Provider::Gmail));
        assert_eq!(by("example-org.mail.protection.outlook.com"), Found::Service(Provider::Outlook));
        assert_eq!(by("mx.notgoogle.com"), Found::Nothing);
        assert_eq!(found(vec![]), Found::Nothing);
    }

    #[test]
    fn published_servers_are_used_if_they_are_safe() {
        let imaps =
            ("_imaps._tcp.example.org", vec![srv(10, 5, 993, "b.example.org"), srv(1, 1, 993, "a.example.org")]);
        let sends = ("_submission._tcp.example.org", vec![srv(0, 1, 587, "out.example.org")]);
        let servers = |imap: &str, smtp: &str| {
            Found::Servers(Servers { imap: imap.into(), smtp: smtp.into(), short_login: false })
        };
        assert_eq!(found(vec![imaps.clone(), sends]), servers("a.example.org:993", "out.example.org:587"));
        // TLS from the start for sending comes first, where it's offered.
        let tls = ("_submissions._tcp.example.org", vec![srv(0, 1, 465, "tls.example.org")]);
        assert_eq!(found(vec![imaps, tls]), servers("a.example.org:993", "tls.example.org:465"));
        // "." is no; and a port tuimail wouldn't encrypt on isn't used.
        let no = ("_imaps._tcp.example.org", vec![srv(0, 0, 0, ".")]);
        assert_eq!(found(vec![no, ("_imap._tcp.example.org", vec![srv(0, 1, 1143, "a.example.org")])]), Found::Nothing);
        let starttls = ("_imap._tcp.example.org", vec![srv(0, 1, 143, "a.example.org")]);
        assert_eq!(found(vec![starttls]), servers("a.example.org:143", ""));
    }

    /// Asks the real DNS, and real web servers, about well-known domains.
    #[test]
    #[ignore = "goes online"]
    fn real_domains() {
        for (domain, want) in [
            ("mozilla.com", Some(Found::Service(Provider::Gmail))),
            ("microsoft.com", Some(Found::Service(Provider::Outlook))),
            ("fastmail.com", None),
            ("posteo.de", None),
            ("mailbox.org", None),
            ("example.com", Some(Found::Nothing)),
        ] {
            let t = std::time::Instant::now();
            let got = find(domain);
            println!("{domain}: {got:?} in {} ms", t.elapsed().as_millis());
            assert!(want.is_none_or(|w| w == got), "{domain}");
        }
    }

    #[test]
    fn broken_replies_are_turned_down() {
        let q = question(7, "example.org", MX);
        let good = reply(&q, &[mx(5, "mx.example.org")]);
        assert_eq!(answers(&good, MX), Some(vec![Answer::Mx(5, "mx.example.org".into())]));
        for n in 0..good.len() {
            assert_eq!(answers(&good[..n], MX), None, "cut at {n}");
        }
        // A name that points at itself.
        let mut round = q.clone();
        round[2] = 0x81;
        round[7] = 1;
        let at = round.len() as u8;
        round.extend([0xC0, at]);
        assert_eq!(answers(&round, MX), None);
        // Failed isn't the same as there being none.
        let mut failed = reply(&q, &[]);
        failed[3] = 0x82;
        assert_eq!(answers(&failed, MX), None);
        failed[3] = 0x83;
        assert_eq!(answers(&failed, MX), Some(vec![]));
        for bad in ["nodots", "a..b", "-a.org", "ex ample.org", "münchen.de", "a.org/x"] {
            assert!(!host_like(bad), "{bad}");
        }
        let conf = "# mine\nsearch lan\nnameserver 192.0.2.1\nnameserver fe80::1%en0\nnameserver 2001:db8::1\n";
        assert_eq!(resolvers(conf), ["192.0.2.1:53".parse().unwrap(), "[2001:db8::1]:53".parse().unwrap()]);
    }

    #[test]
    fn autoconfig_files_are_read() {
        let server = |kind: &str, host: &str, port: u16, socket: &str, auth: &str, user: &str| {
            let tag = if kind == "smtp" { "outgoingServer" } else { "incomingServer" };
            format!(
                "<{tag} type=\"{kind}\"><hostname>{host}</hostname><port>{port}</port><socketType>{socket}</socketType>\
                 <username>{user}</username><authentication>{auth}</authentication></{tag}>\n"
            )
        };
        let file = |servers: &[String]| {
            format!(
                "<?xml version=\"1.0\"?>\n<clientConfig version=\"1.1\"><emailProvider id=\"example.org\">\n\
                 <domain>example.org</domain>{}</emailProvider></clientConfig>",
                servers.concat()
            )
        };
        let pw = "password-cleartext";
        let email = "%EMAILADDRESS%";
        let all = file(&[
            server("pop3", "pop.example.org", 995, "SSL", pw, email),
            server("imap", "plain.example.org", 143, "plain", pw, email),
            server("imap", "oauth.example.org", 993, "SSL", "OAuth2", email),
            server("imap", "Mail.%EMAILDOMAIN%", 993, "SSL", pw, "%EMAILLOCALPART%"),
            server("smtp", "mail.example.org", 25, "plain", pw, email),
            server("smtp", "mail.example.org", 587, "STARTTLS", pw, email),
        ]);
        let want =
            Servers { imap: "mail.example.org:993".into(), smtp: "mail.example.org:587".into(), short_login: true };
        assert_eq!(autoconfig(&all, "example.org"), Some(want));
        assert_eq!(autoconfig(&file(&[server("imap", "a b", 993, "SSL", pw, email)]), "example.org"), None);
        assert_eq!(autoconfig("<html><body>Not found</body></html>", "example.org"), None);
    }
}
