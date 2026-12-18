//! Between the connection and the IMAP library. Servers don't always follow
//! the standard when they describe a message (a missing encoding, a stray
//! quote in a file name), and the library gives up on the whole connection
//! over one such answer, every time it's asked. Here each answer about a
//! message is checked first: one that reads goes through as it came, and
//! one that doesn't is put into standard form, at worst losing a detail of
//! that message.

use std::pin::Pin;
use std::task::{Context, Poll, ready};

use imap_proto::Response;
use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};

/// More than this for one answer isn't mail.
const MOST: usize = 512 * 1024 * 1024;
/// Lists nested deeper than this are nobody's real mail.
const DEEPEST: usize = 64;
/// Stands in for a part the server described as nothing at all, so the
/// parts after it keep their numbers.
pub const EMPTY_PART: &str = "application/x-empty";

pub struct Mended<S> {
    inner: S,
    /// From the server, not looked at yet.
    raw: Vec<u8>,
    /// How much there has to be in `raw` before looking again helps.
    need: usize,
    /// Checked, on its way to the library from `at`.
    out: Vec<u8>,
    at: usize,
    ended: bool,
}

impl<S> Mended<S> {
    pub fn new(inner: S) -> Self {
        Mended { inner, raw: Vec::new(), need: 0, out: Vec::new(), at: 0, ended: false }
    }

    /// Move every whole answer from `raw` to `out`.
    fn look(&mut self) {
        let mut from = 0;
        while self.raw.len() - from >= self.need {
            match piece(&self.raw[from..]) {
                Ok(len) => {
                    pass(&self.raw[from..from + len], &mut self.out);
                    from += len;
                    self.need = 1;
                }
                Err(need) => self.need = need.max(self.raw.len() - from + 1),
            }
        }
        self.raw.drain(..from);
    }
}

/// Never what's in the buffers: that's mail.
impl<S> std::fmt::Debug for Mended<S> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Mended").field("waiting", &self.raw.len()).finish_non_exhaustive()
    }
}

impl<S: AsyncRead + Unpin> AsyncRead for Mended<S> {
    fn poll_read(mut self: Pin<&mut Self>, cx: &mut Context<'_>, buf: &mut ReadBuf<'_>) -> Poll<std::io::Result<()>> {
        let this = &mut *self;
        loop {
            if this.at < this.out.len() {
                let n = buf.remaining().min(this.out.len() - this.at);
                buf.put_slice(&this.out[this.at..this.at + n]);
                this.at += n;
                if this.at == this.out.len() {
                    this.out.clear();
                    this.at = 0;
                }
                return Poll::Ready(Ok(()));
            }
            if this.ended {
                if this.raw.is_empty() {
                    return Poll::Ready(Ok(()));
                }
                // Cut off halfway: the library says so.
                this.out = std::mem::take(&mut this.raw);
                continue;
            }
            let mut chunk = [0u8; 16 * 1024];
            let mut into = ReadBuf::new(&mut chunk);
            ready!(Pin::new(&mut this.inner).poll_read(cx, &mut into))?;
            if into.filled().is_empty() {
                this.ended = true;
                continue;
            }
            this.raw.extend_from_slice(into.filled());
            if this.raw.len() > MOST {
                return Poll::Ready(Err(std::io::Error::other("the server sent too much at once")));
            }
            this.look();
        }
    }
}

impl<S: AsyncWrite + Unpin> AsyncWrite for Mended<S> {
    fn poll_write(mut self: Pin<&mut Self>, cx: &mut Context<'_>, buf: &[u8]) -> Poll<std::io::Result<usize>> {
        Pin::new(&mut self.inner).poll_write(cx, buf)
    }
    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<std::io::Result<()>> {
        Pin::new(&mut self.inner).poll_flush(cx)
    }
    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<std::io::Result<()>> {
        Pin::new(&mut self.inner).poll_shutdown(cx)
    }
}

// ── where answers end ────────────────────────────────────────────────────

fn find(hay: &[u8], needle: &[u8]) -> Option<usize> {
    hay.windows(needle.len()).position(|w| w == needle)
}

/// "* 12 FETCH (": how long that is, if this line is one.
fn fetch_head(line: &[u8]) -> Option<usize> {
    let rest = line.strip_prefix(b"* ")?;
    let digits = rest.iter().take_while(|b| b.is_ascii_digit()).count();
    let word = rest.get(digits..digits + 8)?;
    (digits > 0 && word.eq_ignore_ascii_case(b" FETCH (")).then_some(2 + digits + 8)
}

/// How long the next answer is. Err: how many bytes it takes to tell.
fn piece(buf: &[u8]) -> Result<usize, usize> {
    let line = find(buf, b"\r\n").ok_or(buf.len() + 1)?;
    let Some(head) = fetch_head(&buf[..line]) else { return Ok(line + 2) };
    let mut i = head;
    let mut depth = 1usize;
    while i < buf.len() {
        match buf[i] {
            b'"' => {
                i = quoted(buf, i, depth > 1).map(|(_, end)| end).ok_or(buf.len() + 1)?;
                continue;
            }
            b'{' => {
                if let Some((start, len)) = literal(buf, i)? {
                    i = start + len;
                    if i > buf.len() {
                        return Err(i);
                    }
                    continue;
                }
            }
            b'(' => depth += 1,
            b')' => depth = depth.saturating_sub(1),
            b'\r' if buf.get(i + 1).is_none_or(|b| *b == b'\n') => {
                if i + 1 == buf.len() {
                    return Err(i + 2);
                }
                // A line that ends inside a list goes on, unless what
                // follows is plainly the next answer.
                if depth == 0 || next_answer(&buf[i + 2..]).ok_or(buf.len() + 1)? {
                    return Ok(i + 2);
                }
                i += 1;
            }
            _ => {}
        }
        i += 1;
    }
    Err(buf.len() + 1)
}

/// Whether a line starts a new answer: "* …", "+ …" or one of our tags
/// ("A0001 …"). None: too short to tell.
fn next_answer(s: &[u8]) -> Option<bool> {
    match s {
        [] => None,
        [b'*' | b'+'] => None,
        [b'*' | b'+', b, ..] => Some(*b == b' '),
        [b'A', rest @ ..] => {
            let digits = rest.iter().take_while(|b| b.is_ascii_digit()).count();
            rest.get(digits).map(|b| digits >= 4 && *b == b' ')
        }
        _ => Some(false),
    }
}

/// A quoted string from its opening quote: the text, and where it ends. A
/// quote mark that what follows couldn't come after is part of the text,
/// as is a backslash that escapes nothing. None if it doesn't end here,
/// which takes a few more bytes to know.
fn quoted(buf: &[u8], at: usize, in_list: bool) -> Option<(Vec<u8>, usize)> {
    let mut text = Vec::new();
    let mut i = at + 1;
    loop {
        match *buf.get(i)? {
            b'\\' => match *buf.get(i + 1)? {
                c @ (b'"' | b'\\') => {
                    text.push(c);
                    i += 1;
                }
                _ => text.push(b'\\'),
            },
            b'"' => {
                let ends = match *buf.get(i + 1)? {
                    b')' | b'(' | b'\r' => true,
                    // In a list, what comes next is a value; an attribute's
                    // name can only follow outside one.
                    b' ' if in_list => match *buf.get(i + 2)? {
                        b'"' | b'(' | b')' | b'{' | b' ' | b'0'..=b'9' => true,
                        b'N' | b'n' => buf.get(i + 2..i + 5)?.eq_ignore_ascii_case(b"NIL"),
                        _ => false,
                    },
                    next => next == b' ',
                };
                if ends {
                    return Some((text, i + 1));
                }
                text.push(b'"');
            }
            // The next answer began: this one never closed its quote.
            b'\r' if buf.get(i + 1) == Some(&b'\n') && next_answer(buf.get(i + 2..)?)? => {
                return Some((text, i));
            }
            c => text.push(c),
        }
        i += 1;
    }
}

/// "{12}\r\n" at `at`: where its bytes start and how many there are.
/// Ok(None) if it's only a brace; Err: how many bytes it takes to tell.
fn literal(buf: &[u8], at: usize) -> Result<Option<(usize, usize)>, usize> {
    let digits = buf[at + 1..].iter().take_while(|b| b.is_ascii_digit()).count();
    let end = at + 1 + digits;
    let Some(tail) = buf.get(end..end + 3) else {
        let so_far = &buf[end..];
        return if b"}\r\n".starts_with(so_far) { Err(end + 3) } else { Ok(None) };
    };
    if digits == 0 || tail != b"}\r\n" {
        return Ok(None);
    }
    let n = std::str::from_utf8(&buf[at + 1..end]).ok().and_then(|s| s.parse::<u32>().ok());
    Ok(n.map(|n| (end + 3, n as usize)))
}

// ── checking and mending ─────────────────────────────────────────────────

/// Whether the library reads this, all of it.
fn reads(answer: &[u8]) -> bool {
    // It takes every message to have a date, and panics at one without.
    let top = &answer[..answer.len().min(4096)];
    find(top, b"INTERNALDATE NIL").is_none() && matches!(Response::parse(answer), Ok((rest, _)) if rest.is_empty())
}

fn pass(answer: &[u8], out: &mut Vec<u8>) {
    let Some(head) = fetch_head(answer) else {
        // Something about the mailbox that no one can read is no loss. (One
        // that isn't whole yet, with a literal to come, isn't judged.)
        let unread = answer.starts_with(b"* ")
            && matches!(Response::parse(answer), Err(nom_error) if !nom_error.is_incomplete());
        if unread {
            crate::note!("skipped an answer that doesn't read ({} bytes)", answer.len());
        } else {
            out.extend_from_slice(answer);
        }
        return;
    };
    if reads(answer) {
        return out.extend_from_slice(answer);
    }
    crate::note!("mended an answer about a message: {}", shape(answer, head));
    out.extend(mend(answer, head));
}

/// A value in an answer.
#[derive(Debug)]
enum Val {
    Nil,
    /// Bare: a number, a flag, or the remains of something broken.
    Word(Vec<u8>),
    Text(Vec<u8>),
    List(Vec<Val>),
}

impl Val {
    fn text(&self) -> Option<&[u8]> {
        match self {
            Val::Word(t) | Val::Text(t) => Some(t),
            _ => None,
        }
    }

    fn number(&self) -> Option<u32> {
        let Val::Word(w) = self else { return None };
        let n: u64 = std::str::from_utf8(w).ok()?.parse().ok()?;
        Some(n.min(u32::MAX as u64) as u32)
    }

    fn list(&self) -> Option<&[Val]> {
        match self {
            Val::List(l) => Some(l),
            _ => None,
        }
    }
}

fn skip_space(buf: &[u8], mut i: usize) -> usize {
    while buf.get(i).is_some_and(|b| matches!(b, b' ' | b'\r' | b'\n' | b'\t')) {
        i += 1;
    }
    i
}

/// The value at `at`, and where it ends.
fn value(buf: &[u8], at: usize, depth: usize) -> Option<(Val, usize)> {
    match *buf.get(at)? {
        b'(' if depth < DEEPEST => {
            let mut list = Vec::new();
            let mut i = skip_space(buf, at + 1);
            while *buf.get(i)? != b')' {
                let (v, end) = value(buf, i, depth + 1)?;
                list.push(v);
                i = skip_space(buf, end);
            }
            Some((Val::List(list), i + 1))
        }
        b'(' | b')' => None,
        b'"' => quoted(buf, at, depth > 0).map(|(t, end)| (Val::Text(t), end)),
        c => {
            if c == b'{'
                && let Ok(Some((start, len))) = literal(buf, at)
            {
                return Some((Val::Text(buf.get(start..start + len)?.to_vec()), start + len));
            }
            let len = buf[at..].iter().take_while(|b| !matches!(b, b' ' | b'(' | b')' | b'\r' | b'\n')).count();
            let word = &buf[at..at + len];
            let v = if word.eq_ignore_ascii_case(b"NIL") { Val::Nil } else { Val::Word(word.to_vec()) };
            Some((v, at + len))
        }
    }
}

/// An attribute's name, "BODY[HEADER.FIELDS (FROM)]" being all one.
fn name(buf: &[u8], at: usize) -> Option<(&[u8], usize)> {
    let mut i = at;
    let mut inside = false;
    loop {
        match *buf.get(i)? {
            b'[' => inside = true,
            b']' => inside = false,
            b' ' if !inside => break,
            b'\r' | b'\n' => return None,
            b'(' | b')' if !inside => return None,
            _ => {}
        }
        i += 1;
    }
    (i > at).then(|| (&buf[at..i], i))
}

/// Each attribute of an answer, with its value (None: it makes no sense).
fn attributes(answer: &[u8], head: usize) -> Vec<(&[u8], Option<Val>)> {
    let mut list = Vec::new();
    let mut i = skip_space(answer, head);
    while let Some((n, end)) = name(answer, i) {
        match value(answer, skip_space(answer, end), 0) {
            Some((v, end)) => {
                list.push((n, Some(v)));
                i = skip_space(answer, end);
            }
            None => {
                // Lost: what comes back as text can still be found.
                list.push((n, None));
                match find(&answer[end..], b" BODY[") {
                    Some(at) => i = end + at + 1,
                    None => break,
                }
            }
        }
    }
    list
}

fn mend(answer: &[u8], head: usize) -> Vec<u8> {
    let start = &answer[..head];
    let mut kept: Vec<Vec<u8>> = Vec::new();
    for (n, v) in attributes(answer, head) {
        let mut tries = Vec::new();
        let upper = n.to_ascii_uppercase();
        let mut a = [n, b" "].concat();
        match (upper.as_slice(), &v) {
            (b"BODYSTRUCTURE" | b"BODY", v) => {
                let mut whole = a.clone();
                if let Some(v) = v {
                    structure(v, &mut whole, 0);
                    tries.push(whole);
                }
                // Not a word of it made sense: take it for plain text.
                a.extend_from_slice(b"(\"TEXT\" \"PLAIN\" NIL NIL NIL \"7BIT\" 0 0)");
                tries.push(a);
            }
            (b"FLAGS", Some(Val::List(flags))) => {
                let ok = |f: &&[u8]| {
                    let name = f.strip_prefix(b"\\").unwrap_or(f);
                    !name.is_empty()
                        && name.iter().all(|b| {
                            b.is_ascii_graphic() && !matches!(b, b'(' | b')' | b'{' | b'"' | b'\\' | b'%' | b'*')
                        })
                };
                let flags: Vec<&[u8]> = flags.iter().filter_map(Val::text).filter(ok).collect();
                a.push(b'(');
                a.extend(flags.join(&b' '));
                a.push(b')');
                tries.push(a);
            }
            (b"INTERNALDATE", Some(Val::Text(t))) => {
                string(t, &mut a);
                tries.push(a);
            }
            (b"UID" | b"RFC822.SIZE", Some(v)) => {
                if let Some(n) = v.number() {
                    a.extend(n.to_string().bytes());
                    tries.push(a);
                }
            }
            (_, Some(v)) if upper.starts_with(b"BODY[") => {
                let mut text = Vec::new();
                match v {
                    Val::Nil => text.extend_from_slice(b"NIL"),
                    v => {
                        let t = v.text().unwrap_or_default();
                        text.extend(format!("{{{}}}\r\n", t.len()).bytes());
                        text.extend_from_slice(t);
                    }
                }
                a.extend_from_slice(&text);
                tries.push(a);
                if upper.starts_with(b"BODY[HEADER") {
                    tries.push([b"BODY[HEADER] ".as_slice(), &text].concat());
                }
            }
            // Nothing else is used here.
            _ => {}
        }
        // Each has to read by itself, so that together they do.
        kept.extend(tries.into_iter().find(|t| reads(&[start, t.as_slice(), b")\r\n"].concat())));
    }
    if kept.is_empty() {
        return b"* OK nothing readable\r\n".to_vec();
    }
    [start, &kept.join(&b' '), b")\r\n"].concat()
}

/// A string any reader takes: quoted if it's plain, else by length.
fn string(t: &[u8], out: &mut Vec<u8>) {
    if t.iter().all(|b| matches!(b, b' '..=b'~') && !matches!(b, b'"' | b'\\')) {
        out.push(b'"');
        out.extend_from_slice(t);
        out.push(b'"');
    } else {
        out.extend(format!("{{{}}}\r\n", t.len()).bytes());
        out.extend(t.iter().map(|b| if b.is_ascii_control() { b' ' } else { *b }));
    }
}

fn nstring(v: Option<&Val>, out: &mut Vec<u8>) {
    match v {
        Some(Val::Text(t)) => string(t, out),
        _ => out.extend_from_slice(b"NIL"),
    }
}

/// ("NAME" "value" …), from whatever pairs there are; NIL for none.
fn params(v: Option<&Val>, out: &mut Vec<u8>) {
    fn flat<'a>(l: &'a [Val], into: &mut Vec<&'a Val>) {
        for v in l {
            match v {
                Val::List(l) => flat(l, into),
                v => into.push(v),
            }
        }
    }
    let mut all = Vec::new();
    flat(v.and_then(Val::list).unwrap_or_default(), &mut all);
    let pairs: Vec<(&[u8], &[u8])> = all
        .chunks(2)
        .filter_map(|c| Some((c[0].text()?, c.get(1).and_then(|v| v.text()).unwrap_or_default())))
        .filter(|(k, _)| !k.is_empty())
        .collect();
    if pairs.is_empty() {
        return out.extend_from_slice(b"NIL");
    }
    for (i, (k, v)) in pairs.into_iter().enumerate() {
        out.push(if i == 0 { b'(' } else { b' ' });
        string(k, out);
        out.push(b' ');
        string(v, out);
    }
    out.push(b')');
}

fn nothing(out: &mut Vec<u8>) {
    let (ty, sub) = EMPTY_PART.split_once('/').unwrap_or_default();
    out.extend(format!("(\"{ty}\" \"{sub}\" NIL NIL NIL \"7BIT\" 0)").to_ascii_uppercase().bytes());
}

/// A message's structure in standard form, with every part in its place.
fn structure(v: &Val, out: &mut Vec<u8>, depth: usize) {
    let Some(l) = v.list().filter(|l| !l.is_empty() && depth < DEEPEST) else { return nothing(out) };
    let get = |i: usize| l.get(i).filter(|v| !matches!(v, Val::Nil));
    let upper = |v: Option<&Val>, or: &str| match v.and_then(Val::text) {
        Some(t) if !t.is_empty() => t.to_ascii_uppercase(),
        _ => or.as_bytes().to_vec(),
    };

    // Parts, then the kind of multipart. Parts left out (NIL) count too.
    let many = l.iter().take_while(|v| v.list().is_some()).count();
    if many > 0 {
        out.push(b'(');
        for part in &l[..many] {
            structure(part, out, depth + 1);
        }
        out.push(b' ');
        string(&upper(get(many), "MIXED"), out);
        out.push(b' ');
        params(get(many + 1), out);
        out.push(b')');
        return;
    }
    // A multipart with no parts in it: only its kind and its boundary.
    let kind = upper(get(1), "");
    let bare = get(0).is_some() && get(1).and_then(Val::text).is_none();
    let no_type =
        get(0).is_none() && matches!(kind.as_slice(), b"MIXED" | b"ALTERNATIVE" | b"RELATED" | b"REPORT" | b"SIGNED");
    if bare || no_type {
        return nothing(out);
    }

    let (ty, sub) = match get(0) {
        None => (b"TEXT".to_vec(), upper(get(1), "PLAIN")),
        some => (upper(some, "APPLICATION"), kind),
    };
    out.push(b'(');
    string(&ty, out);
    out.push(b' ');
    string(&sub, out);
    out.push(b' ');
    params(get(2), out);
    out.push(b' ');
    nstring(get(3), out);
    out.push(b' ');
    nstring(get(4), out);
    out.push(b' ');
    string(&upper(get(5), "7BIT"), out);
    out.extend(format!(" {}", get(6).and_then(Val::number).unwrap_or(0)).bytes());
    let mut rest = 7;
    let mut lines = || {
        let n = l.get(rest).and_then(Val::number);
        rest += usize::from(n.is_some());
        format!(" {}", n.unwrap_or(0))
    };
    if ty == b"TEXT" {
        out.extend(lines().bytes());
    } else if ty == b"MESSAGE" && sub == b"RFC822" {
        // Opened as a file, so what's in it doesn't matter here.
        out.extend_from_slice(b" (NIL NIL NIL NIL NIL NIL NIL NIL NIL NIL) ");
        nothing(out);
        out.extend_from_slice(b" 0");
        if l.get(8).and_then(Val::list).is_some() {
            rest = 10;
        }
    }
    // The checksum (unused), then whether it's an attachment.
    let disposition = l.iter().skip(rest).find_map(|v| match v {
        Val::List(d) => d.first().and_then(Val::text).filter(|t| !t.is_empty()).map(|t| (t, d.get(1))),
        _ => None,
    });
    out.extend_from_slice(b" NIL ");
    match disposition {
        Some((t, p)) => {
            out.push(b'(');
            string(t, out);
            out.push(b' ');
            params(p, out);
            out.push(b')');
        }
        None => out.extend_from_slice(b"NIL"),
    }
    out.push(b')');
}

// ── for the log ──────────────────────────────────────────────────────────

/// What an answer looked like, for a bug report: its lists, numbers and the
/// standard's own words. Anything else is only counted: "…12".
fn shape(answer: &[u8], head: usize) -> String {
    const WORDS: &[&str] = &[
        "TEXT",
        "PLAIN",
        "HTML",
        "CALENDAR",
        "MULTIPART",
        "MIXED",
        "ALTERNATIVE",
        "RELATED",
        "REPORT",
        "SIGNED",
        "MESSAGE",
        "RFC822",
        "DELIVERY-STATUS",
        "APPLICATION",
        "OCTET-STREAM",
        "PDF",
        "IMAGE",
        "JPEG",
        "PNG",
        "GIF",
        "7BIT",
        "8BIT",
        "BINARY",
        "BASE64",
        "QUOTED-PRINTABLE",
        "CHARSET",
        "UTF-8",
        "US-ASCII",
        "ISO-8859-1",
        "WINDOWS-1252",
        "NAME",
        "FILENAME",
        "BOUNDARY",
        "FORMAT",
        "FLOWED",
        "DELSP",
        "TYPE",
        "ATTACHMENT",
        "INLINE",
    ];
    fn draw(v: &Val, out: &mut String) {
        let known = |t: &[u8]| WORDS.iter().find(|w| t.eq_ignore_ascii_case(w.as_bytes()));
        match v {
            Val::Nil => out.push_str("NIL"),
            Val::Text(t) => match known(t) {
                Some(w) => out.push_str(&format!("\"{w}\"")),
                None => out.push_str(&format!("\"…{}\"", t.len())),
            },
            Val::Word(w) if w.iter().all(u8::is_ascii_digit) => out.push_str(&String::from_utf8_lossy(w)),
            Val::Word(w) => out.push_str(&format!("…{}", w.len())),
            Val::List(l) => {
                out.push('(');
                for (i, v) in l.iter().enumerate() {
                    if i > 0 {
                        out.push(' ');
                    }
                    draw(v, out);
                }
                out.push(')');
            }
        }
    }
    let mut out = String::new();
    for (n, v) in attributes(answer, head) {
        let n = n.to_ascii_uppercase();
        let n = match n.as_slice() {
            b"UID" | b"FLAGS" | b"INTERNALDATE" | b"RFC822.SIZE" | b"BODYSTRUCTURE" | b"MODSEQ" => {
                String::from_utf8_lossy(&n).into_owned()
            }
            n if n.starts_with(b"BODY[") => "BODY[]".into(),
            n => format!("…{}", n.len()),
        };
        out.push_str(&format!(" {n} "));
        match v {
            Some(v) => draw(&v, &mut out),
            None => out.push_str("(doesn't close)"),
        }
    }
    let out = out.trim_start();
    out.chars().take(4000).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mime;
    use rand::{Rng, SeedableRng};

    const GOOD: &str = "* 1 FETCH (UID 5 FLAGS (\\Seen) INTERNALDATE \"17-Dec-2026 10:00:00 +0000\" RFC822.SIZE 900 BODYSTRUCTURE \
        ((\"TEXT\" \"PLAIN\" (\"CHARSET\" \"utf-8\") NIL NIL \"7BIT\" 120 4 NIL NIL NIL NIL)\
        (\"APPLICATION\" \"PDF\" (\"NAME\" \"plan.pdf\") NIL NIL \"BASE64\" 4000 NIL (\"ATTACHMENT\" (\"FILENAME\" \"plan.pdf\")) NIL NIL) \
        \"MIXED\" (\"BOUNDARY\" \"b1\") NIL NIL NIL) BODY[HEADER.FIELDS (FROM SUBJECT)] {16}\r\nSubject: Hello\r\n)\r\n";

    /// What comes out, in pieces of `step` bytes.
    fn through(raw: &[u8], step: usize) -> Vec<u8> {
        let mut m = Mended::new(());
        for c in raw.chunks(step) {
            m.raw.extend_from_slice(c);
            m.look();
        }
        assert!(m.raw.is_empty(), "still waiting: {:?}", String::from_utf8_lossy(&m.raw));
        m.out
    }

    /// The parts of the one message in `out`, as tuimail sees them.
    fn layout(out: &[u8]) -> mime::Layout {
        let Ok((rest, Response::Fetch(_, attrs))) = Response::parse(out) else {
            panic!("reads: {}", String::from_utf8_lossy(out))
        };
        assert!(rest.is_empty());
        assert!(attrs.iter().any(|a| matches!(a, imap_proto::AttributeValue::Uid(5))), "still message 5");
        attrs
            .iter()
            .find_map(|a| match a {
                imap_proto::AttributeValue::BodyStructure(b) => Some(mime::layout(b)),
                _ => None,
            })
            .expect("has a structure")
    }

    #[test]
    fn what_reads_goes_through_untouched() {
        let all = format!(
            "* OK ready\r\n* LIST () \"/\" {{5}}\r\nInbox\r\n{GOOD}* 2 FETCH (UID 6 BODY[1] {{12}}\r\n) \"odd\r\n* 1 )\r\nA0001 OK done\r\n+ idling\r\n"
        );
        for step in [1, 2, 7, 64, all.len()] {
            assert_eq!(String::from_utf8_lossy(&through(all.as_bytes(), step)), all, "in steps of {step}");
        }
    }

    #[test]
    fn odd_structures_are_mended() {
        // The library takes a few of these by itself; the rest need this.
        let mended = std::cell::Cell::new(0);
        let fix = |from: &str, to: &str| {
            assert_eq!(GOOD.matches(from).count(), 1, "{from}");
            let bad = GOOD.replace(from, to);
            mended.set(mended.get() + usize::from(!reads(bad.as_bytes())));
            // The server always has more to say, if only that it's done.
            let mut out = through(format!("{bad}A0002 OK done\r\n").as_bytes(), 5);
            assert!(find(&out, b"Subject: Hello").is_some(), "the headers are kept");
            assert!(out.ends_with(b"A0002 OK done\r\n"), "and what comes next");
            out.truncate(out.len() - 15);
            layout(&out)
        };
        let plain = |l: &mime::Layout| l.plain.as_ref().map(|p| (p.section.clone(), p.encoding.clone()));
        let file = |l: &mime::Layout| l.attachments.iter().map(|a| a.name.clone()).collect::<Vec<_>>();
        let text = Some(("1".to_string(), String::new()));

        // Names with quotes and backslashes nobody escaped, or a line break.
        let l = fix("(\"FILENAME\" \"plan.pdf\")", "(\"FILENAME\" \"the \"big\" plan.pdf\")");
        assert_eq!((plain(&l), file(&l)), (text.clone(), vec!["the \"big\" plan.pdf".to_string()]));
        let l = fix("(\"FILENAME\" \"plan.pdf\")", "(\"FILENAME\" \"C:\\plan.pdf\")");
        assert_eq!(file(&l), ["C:\\plan.pdf"]);
        let l = fix("(\"FILENAME\" \"plan.pdf\")", "(\"FILENAME\" \"a\r\n plan.pdf\")");
        assert_eq!((plain(&l), l.attachments.len()), (text.clone(), 1));
        // Empty lists, missing values and odd numbers.
        assert_eq!(plain(&fix("(\"CHARSET\" \"utf-8\")", "()")), text);
        assert_eq!(plain(&fix("(\"CHARSET\" \"utf-8\")", "(\"CHARSET\" NIL)")), text);
        let l = layout(&through(GOOD.replace(" 120 4 ", " 120 NIL ").as_bytes(), 5));
        assert_eq!((plain(&l), file(&l)), (text.clone(), vec!["plan.pdf".to_string()]), "text, not a file");
        assert_eq!(plain(&fix(" 120 4 ", " NIL 4 ")), text);
        assert_eq!(file(&fix(" 4000 ", " 99999999999 ")), ["plan.pdf"]);
        assert_eq!(file(&fix("\"MIXED\" (\"BOUNDARY\" \"b1\")", "NIL (\"BOUNDARY\" \"b1\")")), ["plan.pdf"]);
        assert_eq!(file(&fix("(\"ATTACHMENT\" (\"FILENAME\" \"plan.pdf\"))", "(\"ATTACHMENT\")")), ["plan.pdf"]);
        // No type at all is plain text.
        assert_eq!(plain(&fix("\"TEXT\" \"PLAIN\" (\"CHARSET\" \"utf-8\")", "NIL NIL NIL")), text);
        // A multipart with nothing in it: the file keeps its number.
        let l = fix(
            "(\"TEXT\" \"PLAIN\" (\"CHARSET\" \"utf-8\") NIL NIL \"7BIT\" 120 4 NIL NIL NIL NIL)",
            "(\"ALTERNATIVE\" (\"BOUNDARY\" \"b2\") NIL NIL)",
        );
        assert_eq!((plain(&l), file(&l)), (None, vec!["plan.pdf".to_string()]));
        assert_eq!(l.attachments[0].section, "2");
        // A forwarded message without its envelope.
        let l = fix("\"APPLICATION\" \"PDF\" (\"NAME\" \"plan.pdf\")", "\"MESSAGE\" \"RFC822\" (\"NAME\" \"old.eml\")");
        assert_eq!((l.attachments[0].mime.as_str(), file(&l)), ("message/rfc822", vec!["plan.pdf".to_string()]));
        assert!(mended.get() >= 9, "only {} needed mending", mended.get());
    }

    #[test]
    fn the_rest_of_an_answer_is_mended_too() {
        // No date: the library would panic.
        let out = through(GOOD.replace("\"17-Dec-2026 10:00:00 +0000\"", "NIL").as_bytes(), 9);
        assert_eq!(layout(&out).attachments.len(), 1);
        // A structure that never closes, and then the next answer.
        let cut = GOOD.replace(" \"MIXED\" (\"BOUNDARY\" \"b1\") NIL NIL NIL)", "");
        let out = through(format!("{cut}* 2 FETCH (UID 6)\r\nA0007 OK done\r\n").as_bytes(), 3);
        let tail = b"* 2 FETCH (UID 6)\r\nA0007 OK done\r\n";
        assert!(out.ends_with(tail), "{}", String::from_utf8_lossy(&out));
        layout(&out[..out.len() - tail.len()]);
        // Not a word of sense, or a line about nothing known.
        assert!(through(b"* 3 FETCH (((\r\nA0008 OK done\r\n", 4).ends_with(b"A0008 OK done\r\n"));
    }

    #[test]
    fn the_log_gets_the_shape_and_no_words() {
        let bad = GOOD
            .replace("\"plan.pdf\"", "\"Divorce \"final\" plan.pdf\"")
            .replace("(\\Seen)", "(\\Seen $Secret)")
            .replace("Subject: Hello", "Subject: Aloha");
        let s = shape(bad.as_bytes(), fetch_head(bad.as_bytes()).unwrap());
        assert!(s.contains("(\"TEXT\" \"PLAIN\" (\"CHARSET\" \"UTF-8\") NIL NIL \"7BIT\" 120 4"), "{s}");
        for word in ["Divorce", "final", "plan", "Secret", "Aloha", "Subject"] {
            assert!(!s.contains(word), "{word} in {s}");
        }
        assert!(!format!("{:?}", Mended { raw: b"secret".to_vec(), ..Mended::new(()) }).contains("secret"));
    }

    #[test]
    fn bent_answers_never_stop_the_next_one() {
        let mut rng = rand::rngs::StdRng::seed_from_u64(11);
        let sharp = b"\"\\(){}\r\n NIL*+A0[]%\x00\xe9";
        for round in 0..4000 {
            let mut bad = GOOD.as_bytes().to_vec();
            for _ in 0..rng.gen_range(1..6) {
                // Past "* 1 FETCH (" and short of the headers' text.
                let i = rng.gen_range(11..bad.len() - 30);
                match rng.gen_range(0..3) {
                    0 => bad[i] = sharp[rng.gen_range(0..sharp.len())],
                    1 => bad.insert(i, sharp[rng.gen_range(0..sharp.len())]),
                    _ => {
                        bad.remove(i);
                    }
                }
            }
            let mut m = Mended::new(());
            m.raw = [&bad[..], b"* 2 FETCH (UID 6)\r\nA0009 OK done\r\n"].concat();
            m.look();
            // Whatever came out reads, answer by answer.
            let mut left = &m.out[..];
            while !left.is_empty() {
                match Response::parse(left) {
                    Ok((rest, _)) => left = rest,
                    Err(e) if e.is_incomplete() => {
                        panic!("round {round}: unfinished {:?}", String::from_utf8_lossy(&m.out))
                    }
                    Err(_) => panic!("{:?} → {:?}", String::from_utf8_lossy(&bad), String::from_utf8_lossy(&m.out)),
                }
            }
        }
    }
}
