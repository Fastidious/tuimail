//! Broken mail, on purpose: seed messages bent at random and pushed through
//! every parser tuimail has, then drawn. Nothing may panic, and nothing a
//! sender wrote may reach the terminal as a control character.
//!
//! `cargo test fuzz` runs a few thousand rounds; for a long run,
//! TUIMAIL_FUZZ_ROUNDS=200000 cargo test --release fuzz -- --ignored

use rand::rngs::StdRng;
use rand::{Rng, SeedableRng};

const SEEDS: &[&[u8]] = &[
    b"From: =?UTF-8?B?QWRhIEzDpGtl?= <ada@example.org>\r\nTo: you@example.org, \"Last, First\" <f@x.example>\r\n\
Subject: =?ISO-8859-1?Q?Caf=E9_=E0_9h?= and =?UTF-8?Q?=F0=9F=8C=B1?=\r\nDate: Thu, 7 Jan 2027 10:00:00 +0100\r\n\
List-Unsubscribe: <mailto:leave@lists.example?subject=bye>, <https://lists.example/u/1>\r\n\
List-Unsubscribe-Post: List-Unsubscribe=One-Click\r\nMIME-Version: 1.0\r\n\
Content-Type: multipart/alternative; boundary=\"b1\"\r\n\r\n--b1\r\nContent-Type: text/plain; charset=utf-8\r\n\
Content-Transfer-Encoding: quoted-printable\r\n\r\nHello =C3=A9t=C3=A9,\r\n\r\n> quoted\r\n>> deeper\r\nsoft=\r\nbreak\r\n\
--b1\r\nContent-Type: text/html; charset=utf-8\r\n\r\n<html><body><table><tr><td>A</td><td colspan=3>B</td></tr></table>\
<p>Hi <b>there</b> <a href=\"https://example.org/?a=1&amp;b=2\">link</a><img src=\"cid:pic1\" alt=\"pic\"></p>\
<blockquote><blockquote>deep</blockquote></blockquote><ul><li>one<li>two</ul><pre>  code\n  more</pre></body></html>\r\n--b1--\r\n",
    b"From: x@y.example\r\nSubject: invite\r\nContent-Type: multipart/mixed; boundary=zz\r\n\r\n--zz\r\n\
Content-Type: text/calendar; method=REQUEST; charset=utf-8\r\n\r\nBEGIN:VCALENDAR\r\nMETHOD:REQUEST\r\nBEGIN:VTIMEZONE\r\n\
TZID:X\r\nBEGIN:STANDARD\r\nDTSTART:16010101T030000\r\nTZOFFSETFROM:+0200\r\nTZOFFSETTO:+0100\r\n\
RRULE:FREQ=YEARLY;BYDAY=-1SU;BYMONTH=10\r\nEND:STANDARD\r\nEND:VTIMEZONE\r\nBEGIN:VEVENT\r\nDTSTART;TZID=X:20270107T100000\r\n\
DTEND;TZID=Europe/Paris:20270107T110000\r\nSUMMARY:Plan\\, review\r\n LONG\r\nORGANIZER;CN=\"A, B\":mailto:a@b.example\r\n\
ATTENDEE;PARTSTAT=ACCEPTED:mailto:c@d.example\r\nRRULE:FREQ=WEEKLY;INTERVAL=2\r\nEND:VEVENT\r\nEND:VCALENDAR\r\n--zz\r\n\
Content-Type: application/pdf; name=\"r\xc3\xa9sum\xc3\xa9.pdf\"\r\nContent-Transfer-Encoding: base64\r\n\r\nJVBERi0xLjQK\r\n--zz--\r\n",
    b"From: s@x.example\r\nAutocrypt: addr=s@x.example; prefer-encrypt=mutual; keydata=mQENBF9\r\n AAAA\r\n\
Content-Type: multipart/encrypted; protocol=\"application/pgp-encrypted\"; boundary=e\r\n\r\n--e\r\n\
Content-Type: application/pgp-encrypted\r\n\r\nVersion: 1\r\n--e\r\nContent-Type: application/octet-stream\r\n\r\n\
-----BEGIN PGP MESSAGE-----\r\n\r\nhF4DAAAAAAAAAAASAQdAx\r\n=abcd\r\n-----END PGP MESSAGE-----\r\n--e--\r\n",
    b"Subject: inline\r\n\r\n-----BEGIN PGP SIGNED MESSAGE-----\r\nHash: SHA256\r\n\r\n- -- dashed\r\nbody\r\n\
-----BEGIN PGP SIGNATURE-----\r\n\r\niHUEARYKAB0WIQ\r\n-----END PGP SIGNATURE-----\r\n",
    "Subject: wide 漢字 and \u{202e}RTL\u{202c} e\u{301}\u{301}\u{301} 👩‍👩‍👧‍👦\r\nFrom: \"\u{1b}]52;c;aGk=\u{7}\" <e@x.example>\r\n\r\n\
\u{1b}[31mred\u{1b}[0m\ttab\u{0}nul\u{85}next\u{2028}line \u{200b}zw \u{feff}bom\r\n\u{1b}]8;;https://evil.example\u{1b}\\x"
        .as_bytes(),
    b"Content-Type: text/html; charset=windows-1252\r\nContent-Transfer-Encoding: base64\r\n\r\nPGgxPkNhZmWQPC9oMT4=\r\n\
<style>p{color:red}</style><script>alert(1)</script><svg><foreignObject><p>x</svg>&#0;&#x110000;&#xD800;&lt;&amp\r\n",
];

const BODYSTRUCTURES: &[&str] = &[
    "* 1 FETCH (UID 5 BODYSTRUCTURE ((\"TEXT\" \"PLAIN\" (\"CHARSET\" \"utf-8\") NIL NIL \"QUOTED-PRINTABLE\" 120 4 NIL NIL NIL)\
(\"TEXT\" \"HTML\" (\"CHARSET\" \"utf-8\") NIL NIL \"7BIT\" 300 9 NIL NIL NIL) \"ALTERNATIVE\" (\"BOUNDARY\" \"b1\") NIL NIL))\r\n",
    "* 2 FETCH (UID 6 BODYSTRUCTURE ((\"TEXT\" \"CALENDAR\" (\"CHARSET\" \"utf-8\" \"METHOD\" \"REQUEST\") NIL NIL \"7BIT\" 900 30 NIL NIL NIL)\
(\"APPLICATION\" \"PDF\" (\"NAME\" \"r.pdf\") \"<c1@x>\" NIL \"BASE64\" 12 NIL (\"ATTACHMENT\" (\"FILENAME\" \"r.pdf\")) NIL) \"MIXED\" (\"BOUNDARY\" \"zz\") NIL NIL))\r\n",
    "* 3 FETCH (UID 7 BODYSTRUCTURE (\"MESSAGE\" \"RFC822\" NIL NIL NIL \"7BIT\" 500 (NIL \"inner\" NIL NIL NIL NIL NIL NIL NIL NIL) \
(\"TEXT\" \"PLAIN\" NIL NIL NIL \"7BIT\" 10 1 NIL NIL NIL) 20 NIL NIL NIL))\r\n",
];

/// Bytes that matter to the parsers.
const SHARP: &[u8] = b"\r\n=?<>\";:\\\t -_.@/&#%+*[](){}`'~|\x00\x1b\x7f\x80\xc3\xa9\xe2\x80\xae\xf0\x9f\xff";

fn bend(rng: &mut StdRng, seed: &[u8], other: &[u8]) -> Vec<u8> {
    let mut v = seed.to_vec();
    for _ in 0..rng.gen_range(1..8) {
        let len = v.len().max(1);
        match rng.gen_range(0..9) {
            0 => {
                let i = rng.gen_range(0..len);
                if i < v.len() {
                    v[i] = rng.r#gen();
                }
            }
            1 | 2 => {
                let i = rng.gen_range(0..=v.len());
                let b = SHARP[rng.gen_range(0..SHARP.len())];
                v.insert(i, b);
            }
            3 => {
                let a = rng.gen_range(0..=v.len());
                let b = (a + rng.gen_range(0..64)).min(v.len());
                v.drain(a..b);
            }
            4 => {
                // Repeat a piece: deep nesting, long lines.
                let a = rng.gen_range(0..=v.len());
                let b = (a + rng.gen_range(0..32)).min(v.len());
                let piece = v[a..b].to_vec();
                for _ in 0..rng.gen_range(1..40) {
                    v.splice(a..a, piece.iter().copied());
                }
            }
            5 => v.truncate(rng.gen_range(0..=v.len())),
            6 => {
                // Half of something else.
                let a = rng.gen_range(0..=other.len());
                let at = rng.gen_range(0..=v.len());
                v.splice(at..at, other[a..].iter().copied());
            }
            7 => {
                let at = rng.gen_range(0..=v.len());
                let n = rng.gen_range(0..2000);
                v.splice(at..at, std::iter::repeat_n(SHARP[rng.gen_range(0..SHARP.len())], n));
            }
            _ => {
                let i = rng.gen_range(0..len);
                if i < v.len() {
                    v[i] ^= 1 << rng.gen_range(0..8);
                }
            }
        }
    }
    v
}

/// Every parser that reads what other people send.
fn parse_all(raw: &[u8]) {
    let text = String::from_utf8_lossy(raw);
    let _ = crate::mime::parse_header(raw);
    for name in ["Subject", "List-Unsubscribe", "Autocrypt", "From"] {
        let _ = crate::mime::raw_header(raw, name);
    }
    let _ = crate::mime::decode_words(&text);
    for enc in ["base64", "quoted-printable", "7bit", "x-uuencode"] {
        let _ = crate::mime::decode_binary(raw, enc);
        for cs in [Some("utf-8"), Some("iso-8859-1"), Some("windows-1252"), Some("shift_jis"), Some("x-nonsense"), None]
        {
            let part = crate::mime::Part {
                kind: 'p',
                section: "1".into(),
                mime: "text/plain".into(),
                charset: cs.map(str::to_string),
                encoding: enc.into(),
                size: raw.len() as u32,
                name: String::new(),
                cid: String::new(),
                flow: crate::flowed::Flow::Fixed,
            };
            let _ = crate::mime::decode_text(raw, &part);
        }
    }
    let _ = crate::flowed::decode(&text, false);
    let _ = crate::flowed::decode(&text, true);
    let _ = crate::flowed::encode(&text);
    let _ = crate::mime::utf7_decode(&text);
    let _ = crate::mime::without_bcc(raw);
    let _ = crate::mime::parse_own(raw);
    let doc = crate::html::parse(&text);
    let _ = crate::html::text_of(&doc);
    let _ = crate::html::for_browser(&text);
    let _ = crate::html::url_decode(&text);
    let _ = crate::html::safe_link(&text);
    let _ = crate::html::host_of(&text);
    let _ = crate::markdown::to_html(&text);
    let _ = crate::markdown::parts(&text);
    let _ = crate::markdown::preview(&text, &crate::theme::THEMES[0].p, 40);
    let _ = crate::invite::read(&text);
    let _ = crate::seal::find(raw);
    let _ = crate::seal::read_inner(raw);
    let _ = crate::openpgp::armored_block(&text);
    let _ = crate::openpgp::read_public(raw);
    let _ = crate::openpgp::parse_autocrypt(&text);
    let _ = crate::openpgp::verify_cleartext(&text, &crate::openpgp::Keyring::memory());
    let _ = crate::pictures::data_url(&text);
    let _ = crate::data::Unsubscribe::read(&text);
    let kept = crate::data::Unsubscribe::keep(&text, Some("List-Unsubscribe=One-Click"));
    let _ = crate::data::Unsubscribe::read(&kept);
    let _ = crate::sync::list_of(raw);
    for width in [1, 34, 94] {
        for l in crate::headers::lay_out(&text, width) {
            assert!(l.text.is_char_boundary(l.name));
        }
    }
}

fn structure(raw: &[u8]) {
    if let Ok((_, imap_proto::Response::Fetch(_, attrs))) = imap_proto::Response::parse(raw) {
        for a in attrs {
            if let imap_proto::AttributeValue::BodyStructure(bs) = a {
                let _ = crate::mime::layout(&bs);
            }
        }
    }
}

/// Draw the message as the reader shows it; no cell may hold a control
/// character (an escape sequence reaching the terminal).
fn draw(app: &mut crate::app::App, raw: &[u8], html: bool, w: u16, h: u16) {
    let text = String::from_utf8_lossy(raw).into_owned();
    let id = app.sel.expect("a message is open");
    let header = crate::mime::parse_header(raw);
    let m = &mut app.store.messages[id];
    m.subject = header.subject.clone();
    m.from.name = text.chars().take(60).collect();
    m.body = text.clone();
    m.html_body = html.then(|| text.clone());
    m.html = html;

    app.overlay = None;
    app.unfolded.clear();
    app.html_docs.borrow_mut().clear();
    let mut t = ratatui::Terminal::new(ratatui::backend::TestBackend::new(w, h)).unwrap();
    // The message, and then its headers over it.
    for headers in [false, true] {
        if headers {
            app.open_headers();
            if let Some(crate::app::Overlay::Headers(h)) = app.overlay.as_mut() {
                h.got = Some(Ok(text.clone()));
            }
        }
        t.draw(|f| crate::ui::draw(f, app)).unwrap();
        for cell in t.backend().buffer().content() {
            assert!(
                !cell.symbol().contains(char::is_control),
                "a control character reached the screen: {:?}",
                cell.symbol()
            );
        }
    }
    app.overlay = None;
}

fn rounds(normal: usize) -> usize {
    std::env::var("TUIMAIL_FUZZ_ROUNDS").ok().and_then(|n| n.parse().ok()).unwrap_or(normal)
}

/// Run on threads like tuimail's: the screen's 8 MiB, and BODYSTRUCTUREs
/// parsed where sync parses them.
fn run(rounds: usize, seed: u64) {
    let r = std::thread::Builder::new().stack_size(8 << 20).spawn(move || run_here(rounds, seed)).unwrap().join();
    if let Err(e) = r {
        std::panic::resume_unwind(e);
    }
}

fn structure_on_sync(input: Vec<u8>) -> std::thread::Result<()> {
    std::thread::Builder::new().stack_size(crate::sync::SYNC_STACK).spawn(move || structure(&input)).unwrap().join()
}

fn run_here(rounds: usize, seed: u64) {
    let mut rng = StdRng::seed_from_u64(seed);
    let mut app = crate::app::tests::app();
    app.sel = Some(app.store.messages.iter().position(|m| !m.deleted).unwrap());
    let all: Vec<&[u8]> = SEEDS.iter().copied().chain(BODYSTRUCTURES.iter().map(|s| s.as_bytes())).collect();
    for round in 0..rounds {
        let seed_input = all[rng.gen_range(0..all.len())];
        let other = all[rng.gen_range(0..all.len())];
        let input = bend(&mut rng, seed_input, other);
        let drawn = round % 8 == 0;
        let (w, h) = [(80, 30), (44, 16), (160, 50), (20, 8)][rng.gen_range(0..4)];
        let html = rng.gen_bool(0.5);
        // What a stack overflow can't leave behind: the input, before.
        if let Some(dir) = std::env::var_os("TUIMAIL_FUZZ_SAVE") {
            let _ = std::fs::write(std::path::Path::new(&dir).join("current.eml"), &input);
        }
        let ok = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            parse_all(&input);
            if input.starts_with(b"* ")
                && let Err(e) = structure_on_sync(input.clone())
            {
                std::panic::resume_unwind(e);
            }
            if drawn {
                draw(&mut app, &input, html, w, h);
            }
        }));
        if ok.is_err() {
            let dir = std::env::temp_dir().join("tuimail-fuzz");
            let _ = std::fs::create_dir_all(&dir);
            let path = dir.join(format!("case-{seed}-{round}.eml"));
            let _ = std::fs::write(&path, &input);
            panic!("round {round} broke something; the input is in {}", path.display());
        }
    }
}

#[test]
fn broken_mail_breaks_nothing() {
    // The seeds themselves, whole.
    let mut app = crate::app::tests::app();
    app.sel = Some(0);
    for s in SEEDS {
        parse_all(s);
        for html in [false, true] {
            draw(&mut app, s, html, 80, 30);
        }
    }
    for s in BODYSTRUCTURES {
        structure(s.as_bytes());
    }
    run(rounds(3000), 1);
}

#[test]
#[ignore]
fn broken_mail_breaks_nothing_long() {
    let seed = std::env::var("TUIMAIL_FUZZ_SEED").ok().and_then(|n| n.parse().ok()).unwrap_or(7);
    run(rounds(100_000), seed);
}

/// Replay one case: TUIMAIL_FUZZ_CASE=path cargo test fuzz::replay -- --ignored
#[test]
#[ignore]
fn replay() {
    let Ok(path) = std::env::var("TUIMAIL_FUZZ_CASE") else { return };
    let input = std::fs::read(path).unwrap();
    parse_all(&input);
    structure(&input);
    let mut app = crate::app::tests::app();
    app.sel = Some(0);
    for html in [false, true] {
        for (w, h) in [(80, 30), (44, 16), (160, 50), (20, 8)] {
            draw(&mut app, &input, html, w, h);
        }
    }
}

/// Very deep mail, on threads with the stacks tuimail really has: the
/// screen's (8 MiB, the usual main thread) and a sync thread's.
#[test]
fn deep_mail_fits_the_stacks() {
    let n = 4000;
    let bs = format!(
        "* 1 FETCH (UID 1 BODYSTRUCTURE {}(\"TEXT\" \"PLAIN\" NIL NIL NIL \"7BIT\" 1 1){})\r\n",
        "(".repeat(n),
        " \"MIXED\")".repeat(n)
    );
    std::thread::Builder::new()
        .stack_size(crate::sync::SYNC_STACK)
        .spawn(move || {
            let t = std::time::Instant::now();
            let r = imap_proto::Response::parse(bs.as_bytes());
            if std::env::var_os("TUIMAIL_FUZZ_TIME").is_some() {
                eprintln!("bodystructure: {:?}", t.elapsed());
            }
            assert!(r.is_ok(), "a deep BODYSTRUCTURE parses");
            structure(bs.as_bytes());
        })
        .unwrap()
        .join()
        .unwrap();

    // Debug builds are slow; a quarter is still far past every limit.
    let k = if cfg!(debug_assertions) { 4 } else { 1 };
    let deep: Vec<Vec<u8>> = vec![
        format!("<html><body>{}deep{}</body></html>", "<div>".repeat(50000 / k), "</div>".repeat(50000 / k))
            .into_bytes(),
        format!("{}deep", "<blockquote>".repeat(20000 / k)).into_bytes(),
        format!("{}x", "<table><tr><td>".repeat(5000 / k)).into_bytes(),
        format!("{}x", "<ul><li>".repeat(20000 / k)).into_bytes(),
        format!("{}x", "<b><i><a href=x>".repeat(20000 / k)).into_bytes(),
        format!("{} quoted\n", ">".repeat(50000 / k)).into_bytes(),
        (0..5_000 / k).map(|i| format!("{}- item\n", "  ".repeat(i % 100))).collect::<String>().into_bytes(),
        {
            let mut m = String::new();
            for i in 0..3000 / k {
                m.push_str(&format!("Content-Type: multipart/mixed; boundary=b{i}\r\n\r\n--b{i}\r\n"));
            }
            m.push_str("Content-Type: text/plain\r\n\r\nbottom\r\n");
            m.into_bytes()
        },
        format!("Subject: x\r\n{}\r\nbody", "X-H: y\r\n".repeat(100000 / k)).into_bytes(),
        format!("Subject: {}\r\n\r\n", "=?UTF-8?B?w6k=?= ".repeat(50000 / k)).into_bytes(),
    ];
    std::thread::Builder::new()
        .stack_size(8 << 20)
        .spawn(move || {
            let mut app = crate::app::tests::app();
            app.sel = Some(0);
            for (i, d) in deep.iter().enumerate() {
                let t = std::time::Instant::now();
                parse_all(d);
                let parsed = t.elapsed();
                for html in [false, true] {
                    let t = std::time::Instant::now();
                    draw(&mut app, d, html, 100, 30);
                    if std::env::var_os("TUIMAIL_FUZZ_TIME").is_some() {
                        eprintln!("deep {i}: parse {parsed:?} draw(html={html}) {:?}", t.elapsed());
                    }
                }
            }
        })
        .unwrap()
        .join()
        .unwrap();
}
