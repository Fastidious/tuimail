//! Reading mail that came from a server: header fields, the text parts
//! picked out of a BODYSTRUCTURE, attachment names, and mailbox names in
//! IMAP's modified UTF-7.

use chrono::{DateTime, Local, TimeZone};
use imap_proto::{BodyParams, BodyStructure, ContentEncoding};
use mail_parser::MessageParser;

use crate::data::Addr;
use crate::flowed::{self, Flow};

/// The header fields we keep.
#[derive(Clone, Debug, Default)]
pub struct Header {
    pub from: Option<Addr>,
    pub to: Vec<Addr>,
    pub cc: Vec<Addr>,
    pub bcc: Vec<Addr>,
    pub subject: String,
    /// Where replies are asked to go, if it says.
    pub reply_to: Vec<Addr>,
    pub date: Option<DateTime<Local>>,
    pub message_id: String,
    pub in_reply_to: String,
    pub references: Vec<String>,
}

fn addrs(list: Option<mail_parser::AddressList<'_>>) -> Vec<Addr> {
    let Some(list) = list else { return Vec::new() };
    list.mailboxes().filter_map(|m| Some(Addr::written(m.name().unwrap_or(""), m.address()?))).collect()
}

fn angle(id: &str) -> String {
    let id = id.trim();
    if id.is_empty() || id.starts_with('<') { id.to_string() } else { format!("<{id}>") }
}

pub fn parse_header(raw: &[u8]) -> Header {
    let Some(msg) = MessageParser::new().parse_headers(raw) else { return Header::default() };
    let date = msg.date().and_then(|d| Local.timestamp_opt(d.to_timestamp(), 0).single());
    Header {
        from: addrs(msg.from()).into_iter().next(),
        to: addrs(msg.to()),
        cc: addrs(msg.cc()),
        reply_to: addrs(msg.reply_to()),
        bcc: addrs(msg.bcc()),
        subject: msg.subject().unwrap_or("").trim().to_string(),
        date,
        message_id: msg.message_id().map(angle).unwrap_or_default(),
        in_reply_to: msg.in_reply_to().and_then(|l| l.first().map(angle)).unwrap_or_default(),
        references: msg.references().map(|l| l.iter().map(angle).collect()).unwrap_or_default(),
    }
}

/// One header field's value as it was written, unfolded; None if absent.
pub fn raw_header(raw: &[u8], name: &str) -> Option<String> {
    let text = String::from_utf8_lossy(raw);
    let mut out: Option<String> = None;
    for line in text.split('\n') {
        let line = line.trim_end_matches('\r');
        match out.as_mut() {
            Some(v) if line.starts_with([' ', '\t']) => {
                v.push(' ');
                v.push_str(line.trim());
                continue;
            }
            Some(_) => break,
            None => {}
        }
        // Bytes, not characters: a line may start with anything.
        if line.as_bytes().get(..name.len()).is_some_and(|h| h.eq_ignore_ascii_case(name.as_bytes()))
            && line.as_bytes().get(name.len()) == Some(&b':')
        {
            out = Some(line[name.len() + 1..].trim().to_string());
        }
        // The header ends at the first empty line.
        if line.is_empty() {
            break;
        }
    }
    out
}

/// Decode an RFC 2047 encoded-word string ("=?UTF-8?B?…?=").
pub fn decode_words(s: &str) -> String {
    if !s.contains("=?") {
        return s.to_string();
    }
    let raw = format!("Subject: {s}\r\n\r\n");
    MessageParser::new()
        .parse_headers(raw.as_bytes())
        .and_then(|m| m.subject().map(str::to_string))
        .unwrap_or_else(|| s.to_string())
}

/// Decode an RFC 2231 extended value ("utf-8''na%C3%AFve.pdf").
fn decode_2231(s: &str) -> String {
    let (charset, rest) = match s.splitn(3, '\'').collect::<Vec<_>>()[..] {
        [cs, _lang, rest] => (cs, rest),
        _ => ("utf-8", s),
    };
    let mut bytes = Vec::new();
    let b = rest.as_bytes();
    let mut i = 0;
    while i < b.len() {
        let hex = (b[i] == b'%').then(|| b.get(i + 1..i + 3)).flatten().and_then(|h| std::str::from_utf8(h).ok());
        if let Some(v) = hex.and_then(|h| u8::from_str_radix(h, 16).ok()) {
            bytes.push(v);
            i += 3;
            continue;
        }
        bytes.push(b[i]);
        i += 1;
    }
    decode_bytes(&bytes, Some(charset))
}

fn decode_bytes(bytes: &[u8], charset: Option<&str>) -> String {
    let raw = [
        format!("Content-Type: text/plain; charset=\"{}\"\r\n\r\n", charset.unwrap_or("utf-8")).into_bytes(),
        bytes.to_vec(),
    ]
    .concat();
    MessageParser::new()
        .parse(&raw)
        .and_then(|m| m.body_text(0).map(|t| t.into_owned()))
        .unwrap_or_else(|| String::from_utf8_lossy(bytes).into_owned())
}

/// A text part worth reading, or an attachment, found in a BODYSTRUCTURE.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Part {
    /// 'p' plain text, 'h' HTML, 'a' attachment.
    pub kind: char,
    /// "1", "1.2", …
    pub section: String,
    /// "text/plain", "application/pdf", …
    pub mime: String,
    pub charset: Option<String>,
    /// "base64", "quoted-printable", or "" for none.
    pub encoding: String,
    pub size: u32,
    pub name: String,
    /// Content-ID, without the angle brackets: what HTML's cid: points at.
    pub cid: String,
    /// For plain text: whether its lines flow (format=flowed).
    pub flow: Flow,
}

#[derive(Clone, Debug, Default)]
pub struct Layout {
    pub plain: Option<Part>,
    pub html: Option<Part>,
    pub attachments: Vec<Part>,
}

impl Layout {
    pub fn parts(&self) -> Vec<Part> {
        self.plain.iter().chain(&self.html).chain(&self.attachments).cloned().collect()
    }

    pub fn from_parts(parts: &[Part]) -> Layout {
        Layout {
            plain: parts.iter().find(|p| p.kind == 'p').cloned(),
            html: parts.iter().find(|p| p.kind == 'h').cloned(),
            attachments: parts.iter().filter(|p| p.kind == 'a').cloned().collect(),
        }
    }
}

fn encoding_name(e: &ContentEncoding<'_>) -> String {
    match e {
        ContentEncoding::Base64 => "base64".into(),
        ContentEncoding::QuotedPrintable => "quoted-printable".into(),
        ContentEncoding::Other(o) => o.to_ascii_lowercase(),
        _ => String::new(),
    }
}

fn param(params: &BodyParams<'_>, key: &str) -> Option<String> {
    let list = params.as_ref()?;
    if let Some((_, v)) = list.iter().find(|(k, _)| k.eq_ignore_ascii_case(&format!("{key}*"))) {
        return Some(decode_2231(v));
    }
    // filename*0, filename*1, … continuations
    let mut parts: Vec<(usize, String, bool)> = list
        .iter()
        .filter_map(|(k, v)| {
            let k = k.to_ascii_lowercase();
            let rest = k.strip_prefix(&format!("{key}*"))?;
            let (n, ext) = match rest.strip_suffix('*') {
                Some(n) => (n, true),
                None => (rest, false),
            };
            Some((n.parse().ok()?, v.to_string(), ext))
        })
        .collect();
    if !parts.is_empty() {
        parts.sort_by_key(|p| p.0);
        let joined: String = parts.iter().map(|p| p.1.as_str()).collect();
        return Some(if parts[0].2 { decode_2231(&joined) } else { decode_words(&joined) });
    }
    list.iter().find(|(k, _)| k.eq_ignore_ascii_case(key)).map(|(_, v)| decode_words(v))
}

pub fn layout(bs: &BodyStructure<'_>) -> Layout {
    let mut out = Layout::default();
    walk(bs, "", 0, &mut out);
    // An invitation often comes twice: in the text, and attached. One will do.
    let cal = |p: &Part| crate::invite::is_calendar(&p.name, &p.mime);
    if out.attachments.iter().filter(|p| cal(p)).count() > 1 {
        let keep = out
            .attachments
            .iter()
            .position(|p| cal(p) && p.name != "invite.ics")
            .or_else(|| out.attachments.iter().position(cal));
        let mut i = 0;
        out.attachments.retain(|p| {
            let k = !cal(p) || Some(i) == keep;
            i += 1;
            k
        });
    }
    out
}

/// Parts nested deeper than this are nobody's real mail.
const DEEPEST: usize = 48;

fn walk(bs: &BodyStructure<'_>, prefix: &str, depth: usize, out: &mut Layout) {
    if depth > DEEPEST {
        return;
    }
    let section = |i: usize| if prefix.is_empty() { (i + 1).to_string() } else { format!("{prefix}.{}", i + 1) };
    match bs {
        BodyStructure::Multipart { bodies, .. } => {
            for (i, b) in bodies.iter().enumerate() {
                walk(b, &section(i), depth + 1, out);
            }
        }
        BodyStructure::Text { common, other, .. }
        | BodyStructure::Basic { common, other, .. }
        | BodyStructure::Message { common, other, .. } => {
            let sec = if prefix.is_empty() { "1".to_string() } else { prefix.to_string() };
            let mime = format!("{}/{}", common.ty.ty, common.ty.subtype).to_ascii_lowercase();
            let disposition = common.disposition.as_ref();
            let attached = disposition.is_some_and(|d| d.ty.eq_ignore_ascii_case("attachment"));
            if mime == crate::mend::EMPTY_PART {
                return;
            }
            let name = disposition
                .and_then(|d| param(&d.params, "filename"))
                .or_else(|| param(&common.ty.params, "name"))
                .unwrap_or_default();
            let cid = other.id.as_deref().map(|s| s.trim().trim_start_matches('<').trim_end_matches('>').to_string());
            let flow = if mime == "text/plain" {
                Flow::of(param(&common.ty.params, "format").as_deref(), param(&common.ty.params, "delsp").as_deref())
            } else {
                Flow::Fixed
            };
            let part = Part {
                flow,
                cid: cid.unwrap_or_default(),
                kind: 'a',
                section: sec,
                charset: param(&common.ty.params, "charset"),
                encoding: encoding_name(&other.transfer_encoding),
                size: other.octets,
                name,
                mime: mime.clone(),
            };
            // By its type: text whose line count is missing isn't a Text here.
            let is_text = common.ty.ty.eq_ignore_ascii_case("text");
            if is_text && !attached && mime == "text/plain" && out.plain.is_none() {
                out.plain = Some(Part { kind: 'p', ..part });
            } else if is_text && !attached && mime == "text/html" && out.html.is_none() {
                out.html = Some(Part { kind: 'h', ..part });
            } else if is_text && !attached && part.name.is_empty() && mime == "text/calendar" {
                // An invitation in the text: kept, to show and to add.
                out.attachments.push(Part { name: "invite.ics".into(), ..part });
            } else if !(is_text && !attached && part.name.is_empty()) {
                let mut part = part;
                if part.name.is_empty() {
                    part.name = match mime.as_str() {
                        "message/rfc822" => "message.eml".into(),
                        m => format!("part-{}.{}", part.section, m.rsplit('/').next().unwrap_or("bin")),
                    };
                }
                out.attachments.push(part);
            }
        }
    }
}

/// Turn a part's bytes, as fetched, into text.
pub fn decode_text(bytes: &[u8], part: &Part) -> String {
    let raw = [
        format!(
            "Content-Type: {}; charset=\"{}\"\r\nContent-Transfer-Encoding: {}\r\n\r\n",
            part.mime,
            part.charset.as_deref().unwrap_or("utf-8"),
            if part.encoding.is_empty() { "8bit" } else { &part.encoding }
        )
        .into_bytes(),
        bytes.to_vec(),
    ]
    .concat();
    let Some(msg) = MessageParser::new().parse(&raw) else { return String::from_utf8_lossy(bytes).into_owned() };
    if part.mime == "text/html" {
        msg.body_html(0).map(|t| t.into_owned()).unwrap_or_default()
    } else {
        part.flow.apply(msg.body_text(0).map(|t| t.into_owned()).unwrap_or_default())
    }
}

/// How a parsed message's main text flows: its first text part's
/// format=flowed, if that part is plain text.
pub fn flow_of(msg: &mail_parser::Message<'_>) -> Flow {
    msg.text_body()
        .next()
        .filter(|p| matches!(p.kind(), mail_parser::PartKind::Text))
        .map(|p| part_flow(&p))
        .unwrap_or_default()
}

/// A parsed part's format=flowed.
pub fn part_flow(p: &mail_parser::MessagePart<'_>) -> Flow {
    p.content_type().map(|c| Flow::of(c.attribute("format"), c.attribute("delsp"))).unwrap_or_default()
}

/// Turn an attachment's bytes, as fetched, into the file's bytes.
pub fn decode_binary(bytes: &[u8], encoding: &str) -> Vec<u8> {
    match encoding {
        "base64" => base64(bytes),
        "quoted-printable" => quoted_printable(bytes),
        _ => bytes.to_vec(),
    }
}

fn base64(input: &[u8]) -> Vec<u8> {
    let val = |c: u8| -> Option<u32> {
        Some(match c {
            b'A'..=b'Z' => c - b'A',
            b'a'..=b'z' => c - b'a' + 26,
            b'0'..=b'9' => c - b'0' + 52,
            b'+' => 62,
            b'/' => 63,
            _ => return None,
        } as u32)
    };
    let mut out = Vec::with_capacity(input.len() * 3 / 4);
    let (mut acc, mut bits) = (0u32, 0);
    for &c in input {
        if c == b'=' {
            break;
        }
        let Some(v) = val(c) else { continue };
        acc = (acc << 6) | v;
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push((acc >> bits) as u8);
            acc &= (1 << bits) - 1;
        }
    }
    out
}

fn quoted_printable(input: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(input.len());
    let mut i = 0;
    while i < input.len() {
        if input[i] == b'=' {
            if input.get(i + 1) == Some(&b'\r') && input.get(i + 2) == Some(&b'\n') {
                i += 3;
                continue;
            }
            if input.get(i + 1) == Some(&b'\n') {
                i += 2;
                continue;
            }
            let hex = input.get(i + 1..i + 3).and_then(|h| std::str::from_utf8(h).ok());
            if let Some(v) = hex.and_then(|h| u8::from_str_radix(h, 16).ok()) {
                out.push(v);
                i += 3;
                continue;
            }
        }
        out.push(input[i]);
        i += 1;
    }
    out
}

/// A plain-text version of HTML: for search, previews and quoting. The
/// same reading of the HTML as the reader's, so all three agree.
pub fn html_to_text(html: &str) -> String {
    crate::html::to_text(html)
}

/// Mailbox names are in IMAP's modified UTF-7 ("Entw&APw-rfe" is "Entwürfe").
pub fn utf7_decode(s: &str) -> String {
    let mut out = String::new();
    let mut rest = s;
    while let Some(i) = rest.find('&') {
        out.push_str(&rest[..i]);
        let after = &rest[i + 1..];
        let Some(end) = after.find('-') else {
            out.push_str(&rest[i..]);
            return out;
        };
        let chunk = &after[..end];
        if chunk.is_empty() {
            out.push('&');
        } else {
            let bytes = base64(chunk.replace(',', "/").as_bytes());
            let units: Vec<u16> =
                bytes.chunks(2).filter(|c| c.len() == 2).map(|c| u16::from_be_bytes([c[0], c[1]])).collect();
            out.push_str(&String::from_utf16_lossy(&units));
        }
        rest = &after[end + 1..];
    }
    out.push_str(rest);
    out
}

/// A mailbox name in IMAP's modified UTF-7.
pub fn utf7_encode(s: &str) -> String {
    let mut out = String::new();
    let mut other = String::new();
    let flush = |other: &mut String, out: &mut String| {
        if !other.is_empty() {
            let bytes: Vec<u8> = other.encode_utf16().flat_map(u16::to_be_bytes).collect();
            let text = base64_encode(&bytes);
            out.push_str(&format!("&{}-", text.trim_end_matches('=').replace('/', ",")));
            other.clear();
        }
    };
    for c in s.chars() {
        if !matches!(c, ' '..='~') {
            other.push(c);
            continue;
        }
        flush(&mut other, &mut out);
        out.push(c);
        if c == '&' {
            out.push('-');
        }
    }
    flush(&mut other, &mut out);
    out
}

// ── writing ─────────────────────────────────────────────────────────────

/// A message to write out: a draft for the server's Drafts folder, or (in
/// the next milestone) mail to send.
pub struct Outgoing<'a> {
    pub from: &'a Addr,
    pub to: &'a [Addr],
    pub cc: &'a [Addr],
    pub bcc: &'a [Addr],
    pub subject: &'a str,
    pub body: &'a str,
    pub html: Option<&'a str>,
    pub message_id: &'a str,
    pub in_reply_to: &'a str,
    pub references: &'a [String],
    pub date: DateTime<Local>,
    /// (file name, bytes)
    pub attachments: Vec<(String, Vec<u8>)>,
}

/// A random token for Message-IDs and MIME boundaries.
pub fn token() -> String {
    use std::hash::{BuildHasher, Hasher};
    let mut h = std::collections::hash_map::RandomState::new().build_hasher();
    h.write_u128(std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0));
    h.write_u32(std::process::id());
    let a = h.finish();
    h.write_u64(a);
    format!("{a:016x}{:08x}", h.finish() as u32)
}

pub fn new_message_id(address: &str) -> String {
    let domain = address.rsplit_once('@').map(|(_, d)| d).filter(|d| !d.is_empty()).unwrap_or("tuimail.invalid");
    format!("<{}@{}>", token(), domain)
}

pub fn base64_encode(data: &[u8]) -> String {
    const T: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(data.len().div_ceil(3) * 4);
    for c in data.chunks(3) {
        let n = (c[0] as u32) << 16 | (*c.get(1).unwrap_or(&0) as u32) << 8 | *c.get(2).unwrap_or(&0) as u32;
        out.push(T[(n >> 18) as usize & 63] as char);
        out.push(T[(n >> 12) as usize & 63] as char);
        out.push(if c.len() > 1 { T[(n >> 6) as usize & 63] as char } else { '=' });
        out.push(if c.len() > 2 { T[n as usize & 63] as char } else { '=' });
    }
    out
}

fn base64_lines(data: &[u8]) -> String {
    let enc = base64_encode(data);
    let mut out = String::with_capacity(enc.len() + enc.len() / 38);
    for (i, ch) in enc.as_bytes().chunks(76).enumerate() {
        if i > 0 {
            out.push_str("\r\n");
        }
        out.push_str(std::str::from_utf8(ch).unwrap_or(""));
    }
    out
}

pub fn quoted_printable_encode(text: &str) -> String {
    let mut out = String::with_capacity(text.len() + text.len() / 8);
    for (n, line) in text.split('\n').enumerate() {
        if n > 0 {
            out.push_str("\r\n");
        }
        let line = line.strip_suffix('\r').unwrap_or(line);
        let bytes = line.as_bytes();
        let mut col = 0;
        for (i, &b) in bytes.iter().enumerate() {
            let last = i + 1 == bytes.len();
            let piece = if b == b'=' || b > 126 || (b < 32 && b != b'\t') || (last && (b == b' ' || b == b'\t')) {
                format!("={b:02X}")
            } else {
                (b as char).to_string()
            };
            if col + piece.len() > 75 {
                out.push_str("=\r\n");
                col = 0;
            }
            col += piece.len();
            out.push_str(&piece);
        }
    }
    out
}

/// A header value, as RFC 2047 encoded words when it isn't plain ASCII.
pub fn encode_header(s: &str) -> String {
    if s.bytes().all(|b| (32..127).contains(&b)) {
        return s.to_string();
    }
    let mut words = Vec::new();
    let mut chunk = String::new();
    for ch in s.chars() {
        if chunk.len() + ch.len_utf8() > 45 {
            words.push(format!("=?UTF-8?B?{}?=", base64_encode(chunk.as_bytes())));
            chunk.clear();
        }
        chunk.push(ch);
    }
    if !chunk.is_empty() {
        words.push(format!("=?UTF-8?B?{}?=", base64_encode(chunk.as_bytes())));
    }
    words.join("\r\n ")
}

pub fn format_addr(a: &Addr) -> String {
    if a.name.is_empty() {
        return a.addr.clone();
    }
    let name = if !a.name.is_ascii() {
        encode_header(&a.name)
    } else if a.name.chars().any(|c| "()<>[]:;@\\,.\"".contains(c)) {
        format!("\"{}\"", a.name.replace('\\', "\\\\").replace('"', "\\\""))
    } else {
        a.name.clone()
    };
    format!("{name} <{}>", a.addr)
}

fn mime_type(name: &str) -> &'static str {
    let ext = name.rsplit_once('.').map(|(_, e)| e.to_ascii_lowercase()).unwrap_or_default();
    match ext.as_str() {
        "pdf" => "application/pdf",
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "gif" => "image/gif",
        "webp" => "image/webp",
        "svg" => "image/svg+xml",
        "txt" | "md" => "text/plain",
        "html" | "htm" => "text/html",
        "csv" => "text/csv",
        "ics" => "text/calendar",
        "json" => "application/json",
        "zip" => "application/zip",
        "gz" => "application/gzip",
        "doc" => "application/msword",
        "docx" => "application/vnd.openxmlformats-officedocument.wordprocessingml.document",
        "xls" => "application/vnd.ms-excel",
        "xlsx" => "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet",
        "ppt" => "application/vnd.ms-powerpoint",
        "pptx" => "application/vnd.openxmlformats-officedocument.presentationml.presentation",
        "mp3" => "audio/mpeg",
        "mp4" => "video/mp4",
        "mov" => "video/quicktime",
        _ => "application/octet-stream",
    }
}

fn filename_param(name: &str) -> String {
    if name.is_ascii() && !name.contains('"') {
        format!("filename=\"{name}\"")
    } else {
        let enc: String = name
            .bytes()
            .map(|b| {
                if b.is_ascii_alphanumeric() || b"-._~".contains(&b) {
                    (b as char).to_string()
                } else {
                    format!("%{b:02X}")
                }
            })
            .collect();
        format!("filename*=utf-8''{enc}")
    }
}

/// Write a message out as RFC 5322 bytes with CRLF line endings.
pub fn build(o: &Outgoing<'_>) -> Vec<u8> {
    let (head, entity) = build_parts(o);
    join(&head, &entity)
}

/// Header block and body entity back together as one message.
pub fn join(head: &str, entity: &str) -> Vec<u8> {
    let mut raw = head.as_bytes().to_vec();
    raw.extend_from_slice(entity.as_bytes());
    raw.extend_from_slice(b"\r\n");
    raw
}

/// The message's own header fields (each ending in CRLF), and its body as a
/// MIME entity: its Content-Type header, a blank line and the content. Kept
/// apart so the entity can be signed or encrypted as it is.
pub fn build_parts(o: &Outgoing<'_>) -> (String, String) {
    let mut h = String::new();
    let mut header = |k: &str, v: &str| {
        if !v.is_empty() {
            h.push_str(k);
            h.push_str(": ");
            h.push_str(v);
            h.push_str("\r\n");
        }
    };
    let list = |l: &[Addr]| l.iter().map(format_addr).collect::<Vec<_>>().join(",\r\n ");
    header("Date", &o.date.to_rfc2822());
    header("From", &format_addr(o.from));
    header("To", &list(o.to));
    header("Cc", &list(o.cc));
    header("Bcc", &list(o.bcc));
    header("Subject", &encode_header(o.subject));
    header("Message-ID", o.message_id);
    header("In-Reply-To", o.in_reply_to);
    header("References", &o.references.join("\r\n "));
    header("MIME-Version", "1.0");
    header("User-Agent", "tuimail");

    // Plain text goes flowed: lines broken near 72 columns for readers
    // that show them as they come, joined up again by those that know how.
    let text_part = |body: &str, sub: &str| {
        let (flowed, format) =
            if sub == "plain" { (flowed::encode(body), "; format=flowed") } else { (body.to_string(), "") };
        format!(
            "Content-Type: text/{sub}; charset=utf-8{format}\r\nContent-Transfer-Encoding: quoted-printable\r\n\r\n{}",
            quoted_printable_encode(&flowed)
        )
    };
    let alt = match o.html {
        Some(html) => {
            let b = format!("alt-{}", token());
            format!(
                "Content-Type: multipart/alternative; boundary=\"{b}\"\r\n\r\n--{b}\r\n{}\r\n--{b}\r\n{}\r\n--{b}--",
                text_part(o.body, "plain"),
                text_part(html, "html")
            )
        }
        None => text_part(o.body, "plain"),
    };
    let body = if o.attachments.is_empty() {
        alt
    } else {
        let b = format!("mix-{}", token());
        let mut out = format!("Content-Type: multipart/mixed; boundary=\"{b}\"\r\n\r\n--{b}\r\n{alt}\r\n");
        for (name, data) in &o.attachments {
            let param = filename_param(name);
            out.push_str(&format!(
                "--{b}\r\nContent-Type: {}; name=\"{}\"\r\nContent-Disposition: attachment; {param}\r\nContent-Transfer-Encoding: base64\r\n\r\n{}\r\n",
                mime_type(name),
                encode_header(name).replace('"', ""),
                base64_lines(data)
            ));
        }
        out.push_str(&format!("--{b}--"));
        out
    };
    (h, body)
}

/// The message as recipients get it: the same, less its Bcc header.
pub fn without_bcc(raw: &[u8]) -> Vec<u8> {
    let end = raw.windows(4).position(|w| w == b"\r\n\r\n").map(|i| i + 2).unwrap_or(raw.len());
    let mut out = Vec::with_capacity(raw.len());
    let mut skipping = false;
    for line in raw[..end].split_inclusive(|&b| b == b'\n') {
        let folded = line.first().is_some_and(|b| *b == b' ' || *b == b'\t');
        if !folded {
            skipping = line.len() >= 4 && line[..4].eq_ignore_ascii_case(b"bcc:");
        }
        if !skipping {
            out.extend_from_slice(line);
        }
    }
    out.extend_from_slice(&raw[end..]);
    out
}

/// A message we wrote ourselves, read back: what the outbox shows after
/// a restart.
pub struct Own {
    pub header: Header,
    pub text: String,
    pub html: Option<String>,
    /// (name, size in bytes)
    pub attachments: Vec<(String, usize)>,
}

pub fn parse_own(raw: &[u8]) -> Own {
    let header = parse_header(raw);
    let msg = MessageParser::new().parse(raw);
    let text = msg
        .as_ref()
        .and_then(|m| m.body_text(0).map(|t| flow_of(m).apply(t.replace("\r\n", "\n"))))
        .unwrap_or_default();
    let html = msg.as_ref().and_then(|m| m.body_html(0).map(|t| t.into_owned()));
    let attachments = msg
        .as_ref()
        .map(|m| {
            m.attachments()
                .map(|a| (a.attachment_name().unwrap_or("attachment").to_string(), a.decoded_len()))
                .collect()
        })
        .unwrap_or_default();
    Own { header, text: text.replace("\r\n", "\n"), html, attachments }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quotes_around_addresses_go() {
        // As Outlook writes them: in the name, or in the address as well.
        let raw = b"From: \"ann@example.org\" <Ann@example.org>\r\nTo: \"'bo@example.net'\" <'bo@example.net'>, \r\n \"'cy@example.net'\" <cy@example.net>, 'Di Example' <di@example.net>, \r\n \"ed@bank.example\" <ed@other.example>\r\n\r\n";
        let h = parse_header(raw);
        assert_eq!(h.from.unwrap().full(), "Ann@example.org", "a name that's only the address isn't one");
        let to: Vec<String> = h.to.iter().map(Addr::full).collect();
        // A name that's another address stays: it's there to be seen.
        let want =
            ["bo@example.net", "cy@example.net", "'Di Example' <di@example.net>", "ed@bank.example <ed@other.example>"];
        assert_eq!(to, want);
        // The same when it's typed or pasted. Quotes that belong there stay.
        for (typed, want) in [
            ("'bo@example.net' <'bo@example.net'>", "bo@example.net"),
            ("'bo@example.net'", "bo@example.net"),
            ("\"Bo\" <bo@example.net>", "Bo <bo@example.net>"),
            ("o'neil@example.net", "o'neil@example.net"),
            ("\"b o\"@example.net", "\"b o\"@example.net"),
            ("''", "''"),
            ("'", "'"),
        ] {
            assert_eq!(Addr::parse(typed).unwrap().full(), want, "{typed}");
        }
    }

    #[test]
    fn headers_decode() {
        let raw = b"From: =?UTF-8?Q?Ren=C3=A9e?= <renee@example.org>\r\nTo: a@b.example, \"Bo\" <bo@c.example>\r\nSubject: =?utf-8?B?Q2Fmw6k=?=\r\nMessage-ID: <x1@host>\r\nIn-Reply-To: <x0@host>\r\nReferences: <a@h> <x0@host>\r\nDate: Thu, 17 Dec 2026 10:00:00 +0000\r\n\r\n";
        let h = parse_header(raw);
        assert_eq!(h.from.as_ref().map(|a| a.name.as_str()), Some("Renée"));
        assert_eq!(h.subject, "Café");
        assert_eq!(h.to.len(), 2);
        assert_eq!(h.message_id, "<x1@host>");
        assert_eq!(h.in_reply_to, "<x0@host>");
        assert_eq!(h.references, vec!["<a@h>", "<x0@host>"]);
        assert!(h.date.is_some());
    }

    #[test]
    fn decoders() {
        assert_eq!(base64(b"aGVsbG8gd29y\r\nbGQ="), b"hello world");
        assert_eq!(quoted_printable(b"caf=C3=A9 =\r\nau lait"), "café au lait".as_bytes());
        assert_eq!(utf7_decode("Entw&APw-rfe"), "Entwürfe");
        assert_eq!(utf7_decode("A&-B"), "A&B");
        for name in ["Entwürfe", "A&B", "日本語/メール", "a 🏺 b", "ü&ü", "plain"] {
            let sent = utf7_encode(name);
            assert!(sent.is_ascii() && utf7_decode(&sent) == name, "{name}: {sent}");
        }
        assert_eq!(decode_2231("utf-8''na%C3%AFve.pdf"), "naïve.pdf");
        let p = Part {
            kind: 'p',
            section: "1".into(),
            mime: "text/plain".into(),
            charset: Some("iso-8859-1".into()),
            encoding: "quoted-printable".into(),
            size: 0,
            name: String::new(),
            cid: String::new(),
            flow: Flow::Fixed,
        };
        assert_eq!(decode_text(b"caf=E9", &p), "café");
        // Quoted-printable keeps a soft break's space as =20 (a bare one is
        // taken for transport padding); 8bit keeps it as it is.
        let flowed = Part { charset: Some("utf-8".into()), flow: Flow::Flowed, ..p };
        assert_eq!(decode_text(b"one=20\r\ntwo\r\n> three=20\r\n> four", &flowed), "one two\n> three four");
        let eight = Part { encoding: "8bit".into(), ..flowed };
        assert_eq!(decode_text("caf\u{e9} \r\nau lait".as_bytes(), &eight), "caf\u{e9} au lait");
    }

    #[test]
    fn writes_what_it_reads() {
        let from = Addr { name: "Renée Example".into(), addr: "renee@example.org".into() };
        let to = [Addr { name: String::new(), addr: "bo@example.net".into() }];
        let raw = build(&Outgoing {
            from: &from,
            to: &to,
            cc: &[],
            bcc: &[],
            subject: "Café at nine?",
            body: "Line one = fine\nSecond line with ünïcode and a long tail that keeps going past the seventy-six column limit for sure",
            html: None,
            message_id: "<t1@example.org>",
            in_reply_to: "",
            references: &[],
            date: Local::now(),
            attachments: vec![("notes.txt".into(), b"hello".to_vec())],
        });
        let msg = MessageParser::new().parse(&raw).expect("parses");
        assert_eq!(msg.subject(), Some("Café at nine?"));
        assert_eq!(msg.from().and_then(|f| f.first()).and_then(|m| m.name()), Some("Renée Example"));
        // The text goes flowed: broken near 72 columns on the wire, whole
        // again when read.
        let wire = msg.body_text(0).unwrap();
        assert!(wire.lines().all(|l| l.trim_end().chars().count() <= flowed::WIDTH), "{wire}");
        assert_eq!(flow_of(&msg), Flow::Flowed);
        let own = parse_own(&raw);
        assert_eq!(
            own.text,
            "Line one = fine\nSecond line with ünïcode and a long tail that keeps going past the seventy-six column limit for sure"
        );
        assert_eq!(msg.attachments().count(), 1);
        assert_eq!(base64(base64_encode(b"any carnal pleas").as_bytes()), b"any carnal pleas");
    }

    #[test]
    fn flowed_text_is_spotted_in_the_structure() {
        let flow_in = |params: &str| {
            let raw = format!(
                "* 1 FETCH (UID 5 BODYSTRUCTURE ((\"TEXT\" \"PLAIN\" ({params}) NIL NIL \"QUOTED-PRINTABLE\" 120 4 NIL NIL NIL)\
                 (\"TEXT\" \"HTML\" (\"CHARSET\" \"utf-8\") NIL NIL \"7BIT\" 300 9 NIL NIL NIL) \"ALTERNATIVE\" (\"BOUNDARY\" \"b1\") NIL NIL))\r\n"
            );
            let Ok((_, imap_proto::Response::Fetch(_, attrs))) = imap_proto::Response::parse(raw.as_bytes()) else {
                panic!("parses")
            };
            let l = attrs
                .iter()
                .find_map(|a| match a {
                    imap_proto::AttributeValue::BodyStructure(bs) => Some(layout(bs)),
                    _ => None,
                })
                .unwrap();
            assert_eq!(l.html.unwrap().flow, Flow::Fixed);
            l.plain.unwrap().flow
        };
        assert_eq!(flow_in("\"CHARSET\" \"utf-8\""), Flow::Fixed);
        assert_eq!(flow_in("\"CHARSET\" \"utf-8\" \"FORMAT\" \"flowed\""), Flow::Flowed);
        assert_eq!(flow_in("\"FORMAT\" \"Flowed\" \"DELSP\" \"yes\" \"CHARSET\" \"utf-8\""), Flow::FlowedDelSp);
    }

    #[test]
    fn bcc_stays_with_you() {
        let from = Addr::new("Me", "me@example.org");
        let to = [Addr::new("Bo", "bo@example.net")];
        let bcc = [Addr::new("Hidden One", "h1@example.net"), Addr::new("Hidden Two", "h2@example.net")];
        let raw = build(&Outgoing {
            from: &from,
            to: &to,
            cc: &[],
            bcc: &bcc,
            subject: "Plans",
            body: "Bcc: this line is the body, not a header",
            html: Some("<p>hi</p>"),
            message_id: "<p1@example.org>",
            in_reply_to: "",
            references: &[],
            date: Local::now(),
            attachments: vec![("plan.txt".into(), b"step one".to_vec())],
        });
        let own = parse_own(&raw);
        assert_eq!(own.header.bcc.len(), 2, "your copy keeps it");
        assert_eq!(own.attachments, vec![("plan.txt".to_string(), 8)]);
        assert!(own.text.starts_with("Bcc: this line is the body"));
        let out = without_bcc(&raw);
        let theirs = parse_own(&out);
        assert!(theirs.header.bcc.is_empty());
        assert_eq!(theirs.header.to, own.header.to);
        assert_eq!(theirs.text, own.text, "the body is untouched");
        let text = String::from_utf8_lossy(&out);
        assert!(!text.contains("h1@example.net") && !text.contains("Hidden Two"));
    }
}
