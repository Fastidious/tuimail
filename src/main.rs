//! tuimail: a calm, beautiful terminal email client.
//!
//! With accounts in the config it syncs them over IMAP into a local cache;
//! without any it opens a built-in demo mailbox.

mod account;
mod accounts;
mod addaccount;
mod app;
mod cache;
mod clipboard;
mod color;
mod compose;
mod config;
mod crash;
mod crypt;
mod data;
mod editor;
mod flowed;
mod folders;
#[cfg(test)]
mod fuzz;
mod fuzzy;
mod glyphs;
mod headers;
mod html;
mod http;
mod invite;
mod keys;
mod lists;
mod live;
mod log;
mod lookup;
mod markdown;
mod mend;
mod mime;
mod net;
mod notify;
mod oauth;
mod openpgp;
mod outbox;
mod pictures;
mod reading;
mod screen;
mod seal;
mod search;
mod sending;
mod serversearch;
mod smtp;
mod spell;
mod sync;
mod theme;
mod ui;
mod waiting;

use std::io::{self, Write};
use std::time::Duration;

use ratatui::crossterm::{
    cursor::SetCursorStyle,
    event::{
        self, DisableBracketedPaste, DisableFocusChange, DisableMouseCapture, EnableBracketedPaste, EnableFocusChange,
        EnableMouseCapture, Event, KeyEventKind, KeyboardEnhancementFlags, PopKeyboardEnhancementFlags,
        PushKeyboardEnhancementFlags,
    },
    execute,
    terminal::{Clear, ClearType, DisableLineWrap, EnableLineWrap, supports_keyboard_enhancement},
};

use app::{App, Options, Settings};
use color::Depth;
use glyphs::IconSet;
use keys::Keymap;

const USAGE: &str = "tuimail — a calm terminal email client

usage: tuimail [--theme NAME] [--icons nerd|unicode|ascii]
               [--color truecolor|256|16] [--threaded] [--demo] [--no-config]
               [--log FILE]

With no [[account]] in the config (or with --demo) it opens a demo mailbox;
Ctrl+K › Add account… connects a real one.

--log FILE writes what tuimail does (connections, syncs, errors) to FILE, for
a bug report. It never holds mail, names, addresses or passwords.

Themes: lantern, paper, mono, catppuccin-mocha, catppuccin-latte, tokyo-night.
Settings live in ~/.config/tuimail/config.toml; flags win over the file.

In the app: Ctrl+K commands · F1 keys · F2 next theme · Ctrl+Q quit";

/// The version, with the commit it was built from when the build says
/// (scripts/install.sh and scripts/release.sh do): "0.2.2 (abc1234)".
fn version() -> String {
    let v = env!("CARGO_PKG_VERSION");
    match option_env!("TUIMAIL_COMMIT") {
        Some(c) if !c.is_empty() => format!("{v} ({c})"),
        _ => v.to_string(),
    }
}

fn main() {
    if let Err(e) = start() {
        eprintln!("tuimail: {e}");
        std::process::exit(1);
    }
}

/// The language the system is set to, such as en_GB.UTF-8.
fn locale() -> String {
    ["LC_ALL", "LC_MESSAGES", "LANG"]
        .iter()
        .find_map(|v| std::env::var(v).ok().filter(|s| !s.is_empty()))
        .unwrap_or_default()
}

fn start() -> io::Result<()> {
    let mut args: Vec<String> = std::env::args().skip(1).collect();
    let use_config = !args.iter().any(|a| a == "--no-config");
    args.retain(|a| a != "--no-config");
    let (cfg, mut problems) = if use_config { config::load() } else { (config::Config::default(), Vec::new()) };

    let mut opts = Options {
        theme: theme::index_of("lantern").unwrap_or(0),
        // The Linux console's font has few symbols beyond box drawing.
        icons: if std::env::var("TERM").is_ok_and(|t| t == "linux") { IconSet::Ascii } else { IconSet::Unicode },
        depth: None,
        threaded: cfg.threaded.unwrap_or(false),
    };
    if let Some(t) = &cfg.theme {
        match theme::index_of(t) {
            Some(i) => opts.theme = i,
            None => problems.push(format!("unknown theme “{t}”")),
        }
    }
    if let Some(v) = &cfg.icons {
        match IconSet::parse(v) {
            Some(i) => opts.icons = i,
            None => problems.push(format!("unknown icon set “{v}”")),
        }
    }
    if let Some(i) = std::env::var("TUIMAIL_ICONS").ok().and_then(|s| IconSet::parse(&s)) {
        opts.icons = i;
    }
    if let Some(v) = &cfg.color {
        match Depth::parse(v) {
            Some(d) => opts.depth = Some(d),
            None => problems.push(format!("unknown colour depth “{v}”")),
        }
    }
    let reply_top = match cfg.reply.as_deref() {
        None | Some("top") => true,
        Some("bottom") => false,
        Some(other) => {
            problems.push(format!("reply should be “top” or “bottom”, not “{other}”"));
            true
        }
    };
    let mut keymap = Keymap::defaults();
    problems.extend(keymap.apply(&cfg.keys));
    let send_delay = match cfg.send_delay {
        Some(n) if n > 60 => {
            problems.push(format!("send_delay is at most 60 seconds, not {n}"));
            60
        }
        Some(n) => n,
        None => 10,
    };
    let remote_images = match cfg.remote_images.as_deref() {
        None | Some("ask") => true,
        Some("never") => false,
        Some(other) => {
            problems.push(format!("remote_images should be “ask” or “never”, not “{other}”"));
            true
        }
    };
    let notifications = match cfg.notifications.as_deref() {
        None => notify::Mode::On,
        Some(s) => notify::Mode::parse(s).unwrap_or_else(|| {
            problems.push(format!("notifications should be “on”, “private” or “off”, not “{s}”"));
            notify::Mode::On
        }),
    };
    let images = match cfg.images.as_deref() {
        None => pictures::Mode::Auto,
        Some(s) => pictures::Mode::parse(s).unwrap_or_else(|| {
            problems.push(format!("images should be auto, kitty, iterm, sixel, blocks or off, not “{s}”"));
            pictures::Mode::Auto
        }),
    };
    let settings = Settings {
        reply_top,
        signatures: cfg.signatures.clone(),
        send_delay: Duration::from_secs(send_delay),
        prefer_html: cfg.prefer_html.unwrap_or(false),
        send_html: cfg.send_html.unwrap_or(true),
        remote_images,
        autocrypt: cfg.autocrypt.unwrap_or(true),
        notifications,
        spelling: cfg.spelling.unwrap_or(true),
    };
    let places = spell::Places {
        yours: config::path().filter(|_| use_config).map(|p| p.with_file_name("dictionaries")),
        system: if cfg!(target_os = "linux") { vec!["/usr/share/hunspell".into()] } else { Vec::new() },
    };
    let spelling = match &cfg.languages {
        Some(names) => {
            let (s, wrong) = spell::Spelling::named(&names.list(), &places);
            problems.extend(wrong);
            s
        }
        None => spell::Spelling::for_locale(&locale(), &places),
    };

    let mut demo = false;
    let mut dump: Option<(u16, u16)> = None;
    let mut html = false;
    let mut script: Vec<String> = Vec::new();
    let mut args = args.into_iter();
    while let Some(a) = args.next() {
        let mut value = |name: &str| args.next().ok_or_else(|| bad(format!("{name} needs a value")));
        match a.as_str() {
            "-h" | "--help" => {
                println!("{USAGE}");
                return Ok(());
            }
            "-V" | "--version" => {
                println!("tuimail {}", env!("CARGO_PKG_VERSION"));
                return Ok(());
            }
            "--theme" | "--look" => {
                let v = value("--theme")?;
                opts.theme = theme::index_of(&v).ok_or_else(|| bad(format!("unknown theme: {v}")))?;
            }
            "--icons" => {
                let v = value("--icons")?;
                opts.icons = IconSet::parse(&v).ok_or_else(|| bad(format!("unknown icon set: {v}")))?;
            }
            "--color" | "--colour" => {
                let v = value("--color")?;
                opts.depth = Some(Depth::parse(&v).ok_or_else(|| bad(format!("unknown colour depth: {v}")))?);
            }
            "--threaded" => opts.threaded = true,
            "--demo" => demo = true,
            // Developer aids: print one frame and exit, optionally after
            // pressing some keys ("ctrl+n,a,d,a,enter").
            "--dump" => {
                let v = value("--dump")?;
                let (w, h) = v.split_once('x').ok_or_else(|| bad("--dump takes WIDTHxHEIGHT".into()))?;
                dump = Some((
                    w.parse().map_err(|_| bad("bad width".into()))?,
                    h.parse().map_err(|_| bad("bad height".into()))?,
                ));
            }
            "--html" => html = true,
            "--log" => {
                let v = value("--log")?;
                log::open(std::path::Path::new(&v)).map_err(|e| bad(format!("--log {v}: {e}")))?;
            }
            "--keys" => script = value("--keys")?.split(',').map(str::to_string).collect(),
            other => return Err(bad(format!("unknown argument: {other}\n\n{USAGE}"))),
        }
    }

    let (accounts, account_problems) = live::accounts(&cfg.account);
    problems.extend(account_problems);
    let real = !demo && !accounts.is_empty();
    let mut app = if real {
        match live::Live::open(accounts, &settings.signatures) {
            Ok((store, live)) => App::with_store(store, Some(live), opts, keymap, settings),
            Err(e) => {
                problems.push(e);
                App::new(opts, keymap, settings)
            }
        }
    } else {
        App::new(opts, keymap, settings)
    };
    // How it was left last time.
    app.full_header = cfg.full_header.unwrap_or(false);
    app.big_reader = cfg.maximise_reading.unwrap_or(false);
    app.big_compose = cfg.maximise_writing.unwrap_or(false);
    app.sidebar_visible = cfg.folders.unwrap_or(true);
    if let Some(w) = cfg.folders_width {
        app.sidebar_w = w.clamp(18, 44);
    }
    if let Some(h) = cfg.list_height {
        app.list_pct = h.clamp(20, 80);
    }
    app.remember = use_config && dump.is_none();
    app.spell = spelling;
    if !problems.is_empty() {
        let path = config::path().map(|p| config::shown(&p)).unwrap_or_default();
        app.warn(format!("{path}: {}", problems.join("; ")));
    }
    // PGP keys: the demo mailbox makes its own; real accounts keep theirs
    // in the data folder, with the secret halves in the keychain.
    if app.live.is_some() {
        if let Some(dir) = outbox::data_dir() {
            app.spell.keep_words_in(dir.join("words.txt"));
            app.stopped = waiting::Stopped::open(dir.join("waiting.txt"));
            app.rebuild();
            app.crypt = crypt::Crypt::open(dir);
        }
    } else {
        crypt::demo(&mut app);
    }
    if let Some((w, h)) = dump {
        // A frame of what the cache holds; nothing connects or opens.
        app::STAY_INSIDE.store(true, std::sync::atomic::Ordering::Relaxed);
        if let Some(live) = app.live.as_mut() {
            live.states.iter_mut().for_each(|s| *s = sync::State::Idle);
            // A frame is only a picture: nothing sent in it may stay queued.
            let scratch = std::env::temp_dir().join(format!("tuimail-dump-{}", std::process::id()));
            live.outbox = outbox::Outbox::open(scratch).ok();
        }
        // Pictures as half-blocks, at about the size of the preview's cells.
        if images != pictures::Mode::Off {
            #[allow(deprecated)]
            let mut picker = ratatui_image::picker::Picker::from_fontsize(ratatui_image::FontSize::new(9, 18));
            picker.set_protocol_type(ratatui_image::picker::ProtocolType::Halfblocks);
            app.pictures = pictures::Pictures::new(Some(picker));
        }
        return dump_frame(app, w, h, html, &script);
    }
    // Read passwords now, before the terminal is taken over: a keychain
    // may want to ask.
    if let Some(live) = app.live.as_mut() {
        let mut trouble = live.start();
        trouble.extend(app.crypt.unlock());
        if !trouble.is_empty() {
            app.warn(trouble.join("; "));
        }
    }

    // Ask what the terminal can draw before anything else reads its input,
    // but on the alternate screen: some terminals (macOS Terminal) print the
    // question as text, which would otherwise be there after quitting. With
    // fewer than true colours, pictures are half-blocks.
    drop(ratatui::init());
    let mut terminal = ratatui::Terminal::new(screen::Screen::new(io::stdout())).inspect_err(|_| ratatui::restore())?;
    let mut picker = images.picker();
    if app.depth != color::Depth::True
        && let Some(p) = picker.as_mut()
    {
        p.set_protocol_type(ratatui_image::picker::ProtocolType::Halfblocks);
    }
    app.pictures = pictures::Pictures::new(picker);
    app.osc =
        notify::osc_for(&std::env::var("TERM").unwrap_or_default(), &std::env::var("TERM_PROGRAM").unwrap_or_default());
    app.in_tmux = std::env::var_os("TMUX").is_some();
    let enhanced = supports_keyboard_enhancement().unwrap_or(false);
    let mut out = io::stdout();
    // Wipe whatever the questions left. Not terminal.clear(), which asks the
    // terminal where its cursor is and fails if there's no answer.
    execute!(out, Clear(ClearType::All))?;
    // Nothing here runs past the end of a row on purpose.
    execute!(out, DisableLineWrap)?;
    execute!(out, EnableMouseCapture, EnableBracketedPaste, EnableFocusChange, SetCursorStyle::SteadyBar)?;
    if enhanced {
        execute!(out, PushKeyboardEnhancementFlags(KeyboardEnhancementFlags::DISAMBIGUATE_ESCAPE_CODES))?;
    }
    // If tuimail ever breaks: the terminal back as it was, and a report.
    crash::install(move || {
        restore_input(enhanced);
        ratatui::restore();
    });

    let result = run(&mut terminal, &mut app);
    restore_input(enhanced);
    ratatui::restore();
    if let Err(e) = app.save_choices() {
        eprintln!("tuimail: couldn't remember the look for next time: {e}");
    }
    let going = app.sending_at_quit();
    if going > 0 {
        eprintln!("tuimail: sending {}…", if going == 1 { "1 message".into() } else { format!("{going} messages") });
    }
    let left = app.finish_sending(Duration::from_secs(20));
    if left > 0 {
        let n = if left == 1 { "1 message waits".to_string() } else { format!("{left} messages wait") };
        eprintln!("tuimail: {n} in the Outbox, and will go when you next open tuimail.");
    }
    if let Some(live) = app.live.as_mut() {
        // Let workers finish a draft upload and log out.
        live.shutdown(Duration::from_secs(3));
    }
    result
}

fn run(terminal: &mut ratatui::Terminal<screen::Screen<io::Stdout>>, app: &mut App) -> io::Result<()> {
    // Debug builds can break on purpose, to try the crash handling:
    // TUIMAIL_CRASH_TEST=screen or =sync.
    #[cfg(debug_assertions)]
    let crash_test = std::env::var("TUIMAIL_CRASH_TEST").ok();
    #[cfg(debug_assertions)]
    if crash_test.as_deref() == Some("sync") {
        let _ = std::thread::Builder::new().name("sync-test".into()).spawn(|| panic!("a test break in `secret text`"));
    }
    while !app.quit {
        terminal.draw(|f| ui::draw(f, app))?;
        let notices = app.take_notices();
        if !notices.is_empty() {
            let mut out = io::stdout();
            for n in notices {
                out.write_all(n.as_bytes())?;
            }
            out.flush()?;
        }
        #[cfg(debug_assertions)]
        if crash_test.as_deref() == Some("screen") {
            panic!("a test break of the screen, quoting `Dear Ada`");
        }
        if event::poll(Duration::from_millis(150))? {
            // Handle everything that is already waiting before drawing again.
            loop {
                match event::read()? {
                    Event::Key(k) if k.kind != KeyEventKind::Release => app.on_key(k),
                    Event::Mouse(m) => app.on_mouse(m),
                    Event::Paste(text) => app.on_paste(&text),
                    Event::FocusGained => app.on_focus(true),
                    Event::FocusLost => app.on_focus(false),
                    _ => {}
                }
                if app.quit || !event::poll(Duration::ZERO)? {
                    break;
                }
            }
        }
        app.tick();
    }
    Ok(())
}

fn restore_input(enhanced: bool) {
    let mut out = io::stdout();
    if enhanced {
        let _ = execute!(out, PopKeyboardEnhancementFlags);
    }
    let _ = execute!(
        out,
        EnableLineWrap,
        DisableMouseCapture,
        DisableBracketedPaste,
        DisableFocusChange,
        SetCursorStyle::DefaultUserShape
    );
    let _ = out.flush();
}

fn dump_frame(mut app: App, w: u16, h: u16, html: bool, script: &[String]) -> io::Result<()> {
    use ratatui::crossterm::event::KeyEvent;
    use ratatui::{Terminal, backend::TestBackend};
    let mut t = Terminal::new(TestBackend::new(w, h)).expect("in-memory terminal");
    // Draw once first so mouse targets and page sizes exist.
    app.pump();
    t.draw(|f| ui::draw(f, &mut app)).expect("in-memory draw");
    for k in script {
        settle(&mut app, &mut t);
        if let Some(text) = k.strip_prefix("type:") {
            for c in text.chars() {
                app.on_key(KeyEvent::new(event::KeyCode::Char(c), event::KeyModifiers::empty()));
            }
        } else {
            let key = keys::Key::parse(k).map_err(bad)?;
            app.on_key(KeyEvent::new(key.code, key.mods));
        }
        app.pump();
        t.draw(|f| ui::draw(f, &mut app)).expect("in-memory draw");
    }
    settle(&mut app, &mut t);
    let buf = t.backend().buffer();
    let mut out = io::stdout().lock();
    if html {
        return dump_html(&mut out, buf, w, h);
    }
    for y in 0..h {
        let line: String = (0..w).map(|x| buf[(x, y)].symbol().to_string()).collect();
        writeln!(out, "{}", line.trim_end())?;
    }
    Ok(())
}

/// Give pictures a moment to be drawn, so a frame shows them.
fn settle(app: &mut App, t: &mut ratatui::Terminal<ratatui::backend::TestBackend>) {
    let start = std::time::Instant::now();
    let mut quiet = 0;
    while start.elapsed() < Duration::from_secs(10) && quiet < 6 {
        t.draw(|f| ui::draw(f, app)).expect("in-memory draw");
        app.service_pgp();
        app.service_invites();
        if app.service_pictures() {
            quiet = 0
        } else {
            quiet += 1
        }
        std::thread::sleep(Duration::from_millis(30));
    }
    t.draw(|f| ui::draw(f, app)).expect("in-memory draw");
}

fn bad(msg: String) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, msg)
}

/// Developer aid: one frame as a coloured HTML page, for previews.
fn dump_html(out: &mut impl Write, buf: &ratatui::buffer::Buffer, w: u16, h: u16) -> io::Result<()> {
    use ratatui::style::{Color, Modifier};
    let hex = |c: Color, fallback: &str| match c {
        Color::Rgb(r, g, b) => format!("#{r:02x}{g:02x}{b:02x}"),
        _ => fallback.to_string(),
    };
    let css = |c: &ratatui::buffer::Cell| {
        let mut s = format!("color:{};background:{}", hex(c.fg, "#ccc"), hex(c.bg, "#000"));
        if c.modifier.contains(Modifier::BOLD) {
            s.push_str(";font-weight:700");
        }
        if c.modifier.contains(Modifier::ITALIC) {
            s.push_str(";font-style:italic");
        }
        if c.modifier.contains(Modifier::UNDERLINED) {
            s.push_str(";text-decoration:underline");
        }
        s
    };
    writeln!(out, "<!DOCTYPE html><html><head><meta charset=utf-8><style>")?;
    writeln!(
        out,
        "body{{margin:0;background:#000}}pre{{margin:0;font:14px/18px 'Hurmit Nerd Font Mono',Menlo,monospace;font-variant-ligatures:none}}"
    )?;
    writeln!(out, "</style></head><body><pre>")?;
    for y in 0..h {
        let mut x = 0;
        while x < w {
            let style = css(&buf[(x, y)]);
            let mut text = String::new();
            while x < w && css(&buf[(x, y)]) == style {
                let sym = buf[(x, y)].symbol();
                text.push_str(match sym {
                    "<" => "&lt;",
                    ">" => "&gt;",
                    "&" => "&amp;",
                    "" => "",
                    s => s,
                });
                x += 1;
            }
            write!(out, "<span style=\"{style}\">{text}</span>")?;
        }
        writeln!(out)?;
    }
    writeln!(out, "</pre></body></html>")
}
