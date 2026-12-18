//! PGP/MIME (RFC 3156): mail signed or encrypted as a whole, attachments
//! included, with the subject moved inside the encryption ("protected
//! headers", as Thunderbird does it). And the other way round: finding
//! those pieces in mail that arrives, and reading what was inside.

use ::pgp::composed::{SignedPublicKey, SignedSecretKey};
use mail_parser::{MessageParser, PartKind};

use crate::mime::{self, Outgoing};
use crate::openpgp as pgp;

/// How a message goes out.
pub enum How<'a> {
    Plain,
    Sign(&'a SignedSecretKey),
    /// Encrypted to everyone and to you, and signed.
    Encrypt {
        to: Vec<&'a SignedPublicKey>,
        hidden: Vec<&'a SignedPublicKey>,
        signer: &'a SignedSecretKey,
    },
}

/// The subject everyone sees on encrypted mail; the real one is inside.
pub const HIDDEN_SUBJECT: &str = "...";

/// Write a message out, signed or encrypted as asked, with an Autocrypt
/// header when there is one.
pub fn build(o: &Outgoing<'_>, how: How<'_>, autocrypt: Option<&str>) -> Result<Vec<u8>, String> {
    let (mut head, entity) = mime::build_parts(o);
    if let Some(a) = autocrypt {
        head.push_str(&format!("Autocrypt: {a}\r\n"));
    }
    let entity = match how {
        How::Plain => entity,
        How::Sign(key) => {
            let sig = pgp::sign_detached(entity.as_bytes(), key)?;
            signed(&entity, &sig)
        }
        How::Encrypt { to, hidden, signer } => {
            let inner = protected(o, &entity);
            let armored = pgp::encrypt(inner.into_bytes(), &to, &hidden, Some(signer))?;
            head = replace_header(&head, "Subject", HIDDEN_SUBJECT);
            encrypted(&armored)
        }
    };
    Ok(mime::join(&head, &entity))
}

fn crlf(s: &str) -> String {
    s.replace("\r\n", "\n").replace('\n', "\r\n")
}

fn signed(entity: &str, sig: &str) -> String {
    let b = format!("sig-{}", mime::token());
    format!(
        "Content-Type: multipart/signed; micalg=pgp-sha256;\r\n protocol=\"application/pgp-signature\"; boundary=\"{b}\"\r\n\r\n\
         This is an OpenPGP/MIME signed message (RFC 4880 and 3156)\r\n\
         --{b}\r\n{entity}\r\n--{b}\r\n\
         Content-Type: application/pgp-signature; name=\"OpenPGP_signature.asc\"\r\n\
         Content-Description: OpenPGP digital signature\r\n\
         Content-Disposition: attachment; filename=\"OpenPGP_signature.asc\"\r\n\r\n\
         {}\r\n--{b}--",
        crlf(sig.trim_end())
    )
}

fn encrypted(armored: &str) -> String {
    let b = format!("enc-{}", mime::token());
    format!(
        "Content-Type: multipart/encrypted;\r\n protocol=\"application/pgp-encrypted\"; boundary=\"{b}\"\r\n\r\n\
         This is an OpenPGP/MIME encrypted message (RFC 4880 and 3156)\r\n\
         --{b}\r\n\
         Content-Type: application/pgp-encrypted\r\n\
         Content-Description: PGP/MIME version identification\r\n\r\n\
         Version: 1\r\n\r\n\
         --{b}\r\n\
         Content-Type: application/octet-stream; name=\"encrypted.asc\"\r\n\
         Content-Description: OpenPGP encrypted message\r\n\
         Content-Disposition: inline; filename=\"encrypted.asc\"\r\n\r\n\
         {}\r\n--{b}--",
        crlf(armored.trim_end())
    )
}

/// The entity to encrypt: the real subject and addresses inside, with the
/// body as it was.
fn protected(o: &Outgoing<'_>, entity: &str) -> String {
    let b = format!("ph-{}", mime::token());
    let list = |l: &[crate::data::Addr]| l.iter().map(mime::format_addr).collect::<Vec<_>>().join(",\r\n ");
    let mut h = format!("Content-Type: multipart/mixed; boundary=\"{b}\"; protected-headers=\"v1\"\r\n");
    let mut field = |k: &str, v: String| {
        if !v.is_empty() {
            h.push_str(&format!("{k}: {v}\r\n"));
        }
    };
    field("Subject", mime::encode_header(o.subject));
    field("From", mime::format_addr(o.from));
    field("To", list(o.to));
    field("Cc", list(o.cc));
    field("Date", o.date.to_rfc2822());
    field("Message-ID", o.message_id.to_string());
    format!("{h}\r\n--{b}\r\n{entity}\r\n--{b}--\r\n")
}

/// Swap one header field's value (folded lines and all).
pub fn replace_header(head: &str, name: &str, value: &str) -> String {
    let mut out = String::with_capacity(head.len());
    let mut skipping = false;
    for line in head.split_inclusive("\r\n") {
        let folded = line.starts_with([' ', '\t']);
        if folded && skipping {
            continue;
        }
        skipping = false;
        if !folded
            && line.len() > name.len()
            && line[..name.len()].eq_ignore_ascii_case(name)
            && line[name.len()..].starts_with(':')
        {
            out.push_str(&format!("{name}: {value}\r\n"));
            skipping = true;
            continue;
        }
        out.push_str(line);
    }
    out
}

// ── reading ─────────────────────────────────────────────────────────────

/// What PGP/MIME a message is made of.
#[derive(Debug, PartialEq)]
pub enum Found {
    /// The armoured message from a multipart/encrypted.
    Encrypted(Vec<u8>),
    /// A multipart/signed: the exact bytes signed (in CRLF form) and the
    /// signature.
    Signed {
        data: Vec<u8>,
        signature: Vec<u8>,
    },
    Neither,
}

/// Where the header block ends and the body starts.
fn split(raw: &[u8]) -> (&[u8], &[u8]) {
    let crlf = raw.windows(4).position(|w| w == b"\r\n\r\n").map(|i| (i, i + 4));
    let lf = raw.windows(2).position(|w| w == b"\n\n").map(|i| (i, i + 2));
    let (h, b) = match (crlf, lf) {
        (Some(c), Some(l)) => {
            if c.0 <= l.0 {
                c
            } else {
                l
            }
        }
        (Some(c), None) => c,
        (None, Some(l)) => l,
        (None, None) => (raw.len(), raw.len()),
    };
    (&raw[..h], &raw[b..])
}

pub fn find(raw: &[u8]) -> Found {
    let Some(msg) = MessageParser::new().parse(raw) else { return Found::Neither };
    let Some(ct) = msg.content_type() else { return Found::Neither };
    if !ct.ctype().eq_ignore_ascii_case("multipart") {
        return Found::Neither;
    }
    match ct.subtype().unwrap_or("").to_ascii_lowercase().as_str() {
        "encrypted" => msg
            .parts()
            .find(|p| p.is_content_type("application", "octet-stream"))
            .map(|p| Found::Encrypted(p.decoded().to_vec()))
            .unwrap_or(Found::Neither),
        "signed" => {
            let Some(boundary) = ct.attribute("boundary") else { return Found::Neither };
            let (_, body) = split(raw);
            match signed_parts(body, boundary.as_bytes()) {
                Some((data, sig)) => Found::Signed { data: to_crlf(data), signature: sig.to_vec() },
                None => Found::Neither,
            }
        }
        _ => Found::Neither,
    }
}

/// The first part of a multipart/signed exactly as it was, and the
/// second part's content.
fn signed_parts<'a>(body: &'a [u8], boundary: &[u8]) -> Option<(&'a [u8], &'a [u8])> {
    let mut delim = b"--".to_vec();
    delim.extend_from_slice(boundary);
    // Each delimiter starts a line: its offset and where the next line
    // starts.
    let mut marks = Vec::new();
    let mut at = 0;
    while let Some(i) = find_bytes(&body[at..], &delim).map(|i| i + at) {
        let line_start = i == 0 || body[i - 1] == b'\n';
        let next = body[i..].iter().position(|&b| b == b'\n').map(|n| i + n + 1).unwrap_or(body.len());
        if line_start {
            marks.push((i, next));
        }
        at = i + delim.len();
    }
    let (_, first) = *marks.first()?;
    let (second_at, second) = *marks.get(1)?;
    let (third_at, _) = *marks.get(2)?;
    // The line break before a delimiter belongs to the delimiter.
    let trim = |end: usize| if end >= 2 && &body[end - 2..end] == b"\r\n" { end - 2 } else { end.saturating_sub(1) };
    let data = &body[first..trim(second_at).max(first)];
    let part = &body[second..trim(third_at).max(second)];
    let (_, sig) = split(part);
    Some((data, sig))
}

fn find_bytes(hay: &[u8], needle: &[u8]) -> Option<usize> {
    hay.windows(needle.len()).position(|w| w == needle)
}

/// Lone LFs as CRLF: the form signatures are made over.
fn to_crlf(data: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(data.len() + data.len() / 40);
    let mut prev = 0u8;
    for &b in data {
        if b == b'\n' && prev != b'\r' {
            out.push(b'\r');
        }
        out.push(b);
        prev = b;
    }
    out
}

/// What was inside: the real subject, the text, any HTML, and the files.
#[derive(Debug, Default, Clone)]
pub struct Inner {
    pub subject: Option<String>,
    pub text: String,
    pub html: Option<String>,
    /// (name, type, bytes)
    pub attachments: Vec<(String, String, Vec<u8>)>,
}

pub fn read_inner(entity: &[u8]) -> Inner {
    let Some(msg) = MessageParser::new().parse(entity) else {
        return Inner { text: String::from_utf8_lossy(entity).into_owned(), ..Default::default() };
    };
    let protected = msg.content_type().and_then(|c| c.attribute("protected-headers")).is_some();
    let subject = if protected { msg.subject().map(str::to_string) } else { None };
    // The "legacy display" part some apps add repeats the headers: skip it.
    let text = msg
        .text_body()
        .filter(|p| p.parent().is_none() || p.content_type().and_then(|c| c.attribute("protected-headers")).is_none())
        .find_map(|p| match p.kind() {
            PartKind::Html => p.text().map(|h| crate::html::to_text(&h)),
            _ => p.text().map(|t| crate::mime::part_flow(&p).apply(t.replace("\r\n", "\n"))),
        })
        .unwrap_or_default();
    let html =
        msg.html_body().find(|p| matches!(p.kind(), PartKind::Html)).and_then(|p| p.text()).map(|h| h.into_owned());
    let attachments = msg
        .attachments()
        .map(|a| {
            let name = a.attachment_name().unwrap_or("attachment").to_string();
            let t = a
                .content_type()
                .map(|c| format!("{}/{}", c.ctype(), c.subtype().unwrap_or("octet-stream")).to_ascii_lowercase())
                .unwrap_or_default();
            (name, t, a.decoded().to_vec())
        })
        .collect();
    Inner { subject, text, html, attachments }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::data::Addr;
    use crate::openpgp::{Verdict, generate, tests::Keys};

    fn outgoing<'a>(from: &'a Addr, to: &'a [Addr], files: Vec<(String, Vec<u8>)>) -> Outgoing<'a> {
        Outgoing {
            from,
            to,
            cc: &[],
            bcc: &[],
            subject: "Gate code: 4471",
            body: "The new code is 4471.\nSee you at ten.\n",
            html: None,
            message_id: "<x@example.com>",
            in_reply_to: "",
            references: &[],
            date: chrono::Local::now(),
            attachments: files,
        }
    }

    #[test]
    fn signed_mail_checks_out_and_changes_show() {
        let ada = generate("Ada", "ada@example.com").unwrap();
        let from = Addr { name: "Ada".into(), addr: "ada@example.com".into() };
        let to = [Addr { name: String::new(), addr: "jonas@example.org".into() }];
        let raw =
            build(&outgoing(&from, &to, vec![("plan.txt".into(), b"beds".to_vec())]), How::Sign(&ada), None).unwrap();
        let text = String::from_utf8_lossy(&raw);
        assert!(text.contains("Subject: Gate code: 4471\r\n"));
        let keys = Keys(vec![ada.to_public_key()]);
        let Found::Signed { data, signature } = find(&raw) else { panic!("{text}") };
        assert!(matches!(pgp::verify_detached(&data, &signature, &keys), Verdict::Good { .. }));
        // The same message stored with bare LFs still checks out.
        let lf = String::from_utf8(raw.clone()).unwrap().replace("\r\n", "\n");
        let Found::Signed { data, signature } = find(lf.as_bytes()) else { panic!() };
        assert!(matches!(pgp::verify_detached(&data, &signature, &keys), Verdict::Good { .. }));
        // One changed letter, and it doesn't.
        let changed = text.replace("See you at ten", "See you at six");
        let Found::Signed { data, signature } = find(changed.as_bytes()) else { panic!() };
        assert_eq!(pgp::verify_detached(&data, &signature, &keys), Verdict::Bad);
        // What's inside reads as usual.
        let inner = read_inner(&data);
        assert!(inner.text.contains("4471"));
        assert_eq!(inner.attachments[0].0, "plan.txt");
    }

    #[test]
    fn encrypted_mail_hides_its_subject() {
        let ada = generate("Ada", "ada@example.com").unwrap();
        let jonas = generate("Jonas", "jonas@example.org").unwrap();
        let from = Addr { name: "Ada".into(), addr: "ada@example.com".into() };
        let to = [Addr { name: "Jonas".into(), addr: "jonas@example.org".into() }];
        let jp = jonas.to_public_key();
        let ap = ada.to_public_key();
        let autocrypt = pgp::autocrypt("ada@example.com", &ap);
        let raw = build(
            &outgoing(&from, &to, vec![("map.png".into(), vec![1, 2, 3])]),
            How::Encrypt { to: vec![&jp, &ap], hidden: vec![], signer: &ada },
            Some(&autocrypt),
        )
        .unwrap();
        let text = String::from_utf8_lossy(&raw).into_owned();
        assert!(text.contains("Subject: ...\r\n") && !text.contains("4471"), "{text}");
        assert!(text.contains("Autocrypt: addr=ada@example.com; keydata=\r\n "));
        assert!(text.lines().all(|l| l.len() <= 998));
        let Found::Encrypted(armored) = find(&raw) else { panic!("{text}") };
        let keys = Keys(vec![ap.clone(), jp.clone()]);
        let opened = pgp::decrypt(&armored, &[&jonas], &keys).unwrap();
        assert!(matches!(opened.verdict, Verdict::Good { .. }));
        let inner = read_inner(&opened.data);
        assert_eq!(inner.subject.as_deref(), Some("Gate code: 4471"));
        assert!(inner.text.starts_with("The new code is 4471."), "{inner:?}");
        assert_eq!(inner.attachments, vec![("map.png".into(), "image/png".into(), vec![1, 2, 3])]);
        // Ada's own copy (Sent) opens too.
        assert!(pgp::decrypt(&armored, &[&ada], &keys).is_ok());
        assert_eq!(find(b"Subject: hi\r\n\r\nplain\r\n"), Found::Neither);
    }

    #[test]
    fn header_fields_swap_whole() {
        let head = "From: a@b\r\nSubject: =?utf-8?q?long?=\r\n =?utf-8?q?folded?=\r\nTo: c@d\r\n";
        assert_eq!(replace_header(head, "subject", "..."), "From: a@b\r\nsubject: ...\r\nTo: c@d\r\n");
    }
}
