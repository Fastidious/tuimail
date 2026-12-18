//! Pictures in messages. They are decoded and scaled on a thread of their
//! own, then drawn with what the terminal supports: Kitty graphics (Ghostty,
//! Kitty, WezTerm), iTerm2's protocol, Sixel, or coloured half-blocks on
//! anything else. Pictures from the web are only fetched when you ask.

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::sync::{Arc, mpsc};

use image::{DynamicImage, Rgb, RgbImage};
use ratatui::layout::Size;
use ratatui_image::picker::{Picker, ProtocolType};
use ratatui_image::sliced::SlicedProtocol;

use crate::app::App;
use crate::data::Message;
use crate::html::{Picture, Src};

/// The tallest a picture gets, in rows.
pub const MAX_ROWS: u16 = 26;
/// Bigger files aren't shown in place.
const MAX_BYTES: usize = 25_000_000;
/// Pictures from the web: at most this many per message, this big each.
const WEB_MAX: usize = 40;
const WEB_BYTES: usize = 8_000_000;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Mode {
    Auto,
    Kitty,
    Iterm,
    Sixel,
    Blocks,
    Off,
}

impl Mode {
    pub fn parse(s: &str) -> Option<Mode> {
        Some(match s {
            "auto" => Mode::Auto,
            "kitty" => Mode::Kitty,
            "iterm" | "iterm2" => Mode::Iterm,
            "sixel" => Mode::Sixel,
            "blocks" | "halfblocks" => Mode::Blocks,
            "off" | "none" => Mode::Off,
            _ => return None,
        })
    }

    /// Ask the terminal what it can do. Call with the terminal in raw
    /// mode, before anything else reads input.
    pub fn picker(self) -> Option<Picker> {
        if self == Mode::Off {
            return None;
        }
        let mut p = Picker::from_query_stdio().unwrap_or_else(|_| Picker::halfblocks());
        match self {
            Mode::Kitty => p.set_protocol_type(ProtocolType::Kitty),
            Mode::Iterm => p.set_protocol_type(ProtocolType::Iterm2),
            Mode::Sixel => p.set_protocol_type(ProtocolType::Sixel),
            Mode::Blocks => p.set_protocol_type(ProtocolType::Halfblocks),
            _ => {}
        }
        Some(p)
    }
}

/// Where a picture's bytes come from.
#[derive(Clone, Debug, PartialEq)]
pub enum Source {
    /// A part of a synced message.
    Part { account: usize, key: i64, section: String, name: String },
    /// Drawn here, for the demo mailbox.
    Demo(String),
    /// A data: URL in the HTML.
    Data(String),
    /// On the web, for a message you asked to load them for.
    Web(String),
}

impl Source {
    pub fn key(&self) -> String {
        match self {
            Source::Part { key, section, .. } => format!("part:{key}:{section}"),
            Source::Demo(n) => format!("demo:{n}"),
            Source::Data(url) => {
                use std::hash::{Hash, Hasher};
                let mut h = std::collections::hash_map::DefaultHasher::new();
                url.hash(&mut h);
                format!("data:{:x}", h.finish())
            }
            Source::Web(url) => format!("web:{url}"),
        }
    }
}

/// How a picture stands, for the reader.
pub enum View {
    /// Pictures are off.
    Off,
    Loading,
    Drawn {
        cols: u16,
        rows: u16,
        key: String,
    },
    Broken,
}

enum State {
    Waiting,
    Working,
    Ready { proto: SlicedProtocol, cols: u16, rows: u16 },
    Failed,
}

struct Item {
    source: Source,
    bytes: Option<Arc<Vec<u8>>>,
    state: State,
    /// The room the reader last offered, and the room the drawing was made for.
    room: u16,
    made_for: u16,
    busy: bool,
}

/// A picture from the web: its key, and its bytes or why not.
type Fetched = (String, Result<Vec<u8>, String>);

struct Job {
    key: String,
    demo: Option<String>,
    bytes: Arc<Vec<u8>>,
    room: u16,
}

struct Done {
    key: String,
    room: u16,
    result: Result<(SlicedProtocol, u16, u16), String>,
}

#[derive(Default)]
struct Inner {
    items: HashMap<String, Item>,
    wants: Vec<String>,
}

pub struct Pictures {
    picker: Option<Picker>,
    jobs: Option<mpsc::Sender<Job>>,
    done: Option<mpsc::Receiver<Done>>,
    fetched: (mpsc::Sender<Fetched>, mpsc::Receiver<Fetched>),
    inner: RefCell<Inner>,
}

impl Default for Pictures {
    fn default() -> Self {
        Pictures::new(None)
    }
}

impl Pictures {
    pub fn new(picker: Option<Picker>) -> Pictures {
        let (jobs, done) = match &picker {
            Some(p) => {
                let (job_tx, job_rx) = mpsc::channel::<Job>();
                let (done_tx, done_rx) = mpsc::channel::<Done>();
                let picker = p.clone();
                let _ = std::thread::Builder::new().name("pictures".into()).spawn(move || {
                    for job in job_rx {
                        let result = make(&picker, &job);
                        if done_tx.send(Done { key: job.key, room: job.room, result }).is_err() {
                            break;
                        }
                    }
                });
                (Some(job_tx), Some(done_rx))
            }
            None => (None, None),
        };
        Pictures { picker, jobs, done, fetched: mpsc::channel(), inner: RefCell::default() }
    }

    /// Kitty, iTerm2 or Sixel: real pixels, which a window on top or a
    /// change of colours would spoil, so they wait while those are up.
    pub fn graphics(&self) -> bool {
        self.picker.as_ref().is_some_and(|p| p.protocol_type() != ProtocolType::Halfblocks)
    }

    pub fn on(&self) -> bool {
        self.picker.is_some()
    }

    /// The picture's state, asking for it if it's new. `room` is the
    /// columns the reader has for it.
    pub fn view(&self, source: Source, room: u16) -> View {
        if self.picker.is_none() {
            return View::Off;
        }
        let key = source.key();
        let mut inner = self.inner.borrow_mut();
        if !inner.items.contains_key(&key) {
            if inner.items.len() > 300 {
                inner.items.retain(|_, i| !matches!(i.state, State::Ready { .. }));
            }
            inner.items.insert(
                key.clone(),
                Item { source, bytes: None, state: State::Waiting, room, made_for: 0, busy: false },
            );
            inner.wants.push(key.clone());
            return View::Loading;
        }
        let item = inner.items.get_mut(&key).expect("just checked");
        item.room = room;
        match &item.state {
            State::Waiting | State::Working => View::Loading,
            State::Failed => View::Broken,
            State::Ready { cols, rows, .. } => {
                let (cols, rows) = (*cols, *rows);
                if item.made_for != room && !item.busy && item.bytes.is_some() {
                    // The reader changed width: draw it again to fit.
                    item.busy = true;
                    self.send(&key, item);
                }
                View::Drawn { cols, rows, key }
            }
        }
    }

    fn send(&self, key: &str, item: &Item) {
        let (Some(tx), Some(bytes)) = (&self.jobs, &item.bytes) else { return };
        let demo = match &item.source {
            Source::Demo(n) => Some(n.clone()),
            _ => None,
        };
        let _ = tx.send(Job { key: key.to_string(), demo, bytes: bytes.clone(), room: item.room });
    }

    pub fn take_wants(&self) -> Vec<(String, Source)> {
        let mut inner = self.inner.borrow_mut();
        let wants = std::mem::take(&mut inner.wants);
        wants.into_iter().filter_map(|k| inner.items.get(&k).map(|i| (k.clone(), i.source.clone()))).collect()
    }

    /// The bytes for a picture arrived.
    pub fn supply(&self, key: &str, bytes: Vec<u8>) {
        let mut inner = self.inner.borrow_mut();
        let Some(item) = inner.items.get_mut(key) else { return };
        if bytes.len() > MAX_BYTES {
            item.state = State::Failed;
            return;
        }
        item.bytes = Some(Arc::new(bytes));
        item.state = State::Working;
        item.busy = true;
        self.send(key, item);
    }

    pub fn fail(&self, key: &str) {
        if let Some(item) = self.inner.borrow_mut().items.get_mut(key) {
            item.state = State::Failed;
        }
    }

    /// Take in finished drawings and fetches. True when something changed.
    pub fn poll(&self) -> bool {
        let mut changed = false;
        while let Ok((key, result)) = self.fetched.1.try_recv() {
            match result {
                Ok(bytes) => self.supply(&key, bytes),
                Err(_) => self.fail(&key),
            }
            changed = true;
        }
        let Some(done) = &self.done else { return changed };
        while let Ok(d) = done.try_recv() {
            changed = true;
            let mut inner = self.inner.borrow_mut();
            let Some(item) = inner.items.get_mut(&d.key) else { continue };
            item.busy = false;
            match d.result {
                Ok((proto, cols, rows)) => {
                    item.state = State::Ready { proto, cols, rows };
                    item.made_for = d.room;
                }
                Err(_) => item.state = State::Failed,
            }
            if item.room != d.room && item.bytes.is_some() && matches!(item.state, State::Ready { .. }) {
                item.busy = true;
                let key = d.key.clone();
                let item = inner.items.get(&key).expect("still there");
                self.send(&key, item);
            }
        }
        changed
    }

    pub fn with<R>(&self, key: &str, f: impl FnOnce(&SlicedProtocol) -> R) -> Option<R> {
        let inner = self.inner.borrow();
        match &inner.items.get(key)?.state {
            State::Ready { proto, .. } => Some(f(proto)),
            _ => None,
        }
    }

    /// Fetch pictures from the web, a few at a time, on a thread of their own.
    pub fn fetch_web(&self, list: Vec<(String, String)>) {
        if list.is_empty() {
            return;
        }
        let tx = self.fetched.0.clone();
        let _ = std::thread::Builder::new().name("web pictures".into()).spawn(move || {
            let Ok(rt) = tokio::runtime::Builder::new_current_thread().enable_all().build() else { return };
            rt.block_on(async move {
                use futures::StreamExt;
                futures::stream::iter(list)
                    .for_each_concurrent(6, |(key, url)| {
                        let tx = tx.clone();
                        async move {
                            let got = crate::http::send(&crate::http::Request::get(&url, WEB_BYTES)).await;
                            let result = match got {
                                Ok(r) if r.status == 200 => Ok(r.body),
                                Ok(r) => Err(format!("{}", r.status)),
                                Err(e) => Err(e),
                            };
                            let _ = tx.send((key, result));
                        }
                    })
                    .await;
            });
        });
    }
}

/// Decode, scale to the room, and turn into the terminal's kind of picture.
fn make(picker: &Picker, job: &Job) -> Result<(SlicedProtocol, u16, u16), String> {
    let img = match &job.demo {
        Some(name) => demo_art(name),
        None => decode(&job.bytes)?,
    };
    let fs = picker.font_size();
    let (fw, fh) = (fs.width.max(1) as f32, fs.height.max(1) as f32);
    let (w, h) = (img.width().max(1) as f32, img.height().max(1) as f32);
    let natural = (w / fw).ceil().max(1.0) as u16;
    let mut cols = natural.min(job.room.max(1));
    let mut rows = (cols as f32 * fw * h / w / fh).ceil().max(1.0) as u16;
    if rows > MAX_ROWS {
        rows = MAX_ROWS;
        cols = (rows as f32 * fh * w / h / fw).floor().max(1.0) as u16;
    }
    let img = img.thumbnail(cols as u32 * fs.width as u32, rows as u32 * fs.height as u32);
    let proto = SlicedProtocol::new(picker, img, Some(Size::new(cols, rows))).map_err(|e| e.to_string())?;
    let size = proto.size();
    Ok((proto, size.width, size.height))
}

fn decode(bytes: &[u8]) -> Result<DynamicImage, String> {
    let mut r =
        image::ImageReader::new(std::io::Cursor::new(bytes)).with_guessed_format().map_err(|e| e.to_string())?;
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(12_000);
    limits.max_image_height = Some(12_000);
    limits.max_alloc = Some(400 << 20);
    r.limits(limits);
    r.decode().map_err(|e| e.to_string())
}

/// Decode a data: URL's picture.
pub fn data_url(url: &str) -> Option<Vec<u8>> {
    let (head, body) = url.split_once(',')?;
    if head.to_ascii_lowercase().ends_with(";base64") {
        Some(crate::mime::decode_binary(body.as_bytes(), "base64"))
    } else {
        Some(crate::html::url_decode(body).into_bytes())
    }
}

/// Pictures for the demo mailbox, drawn rather than shipped.
fn demo_art(name: &str) -> DynamicImage {
    let (w, h) = (640u32, 400u32);
    let mix = |a: [f32; 3], b: [f32; 3], t: f32| -> [f32; 3] {
        let t = t.clamp(0.0, 1.0);
        [a[0] + (b[0] - a[0]) * t, a[1] + (b[1] - a[1]) * t, a[2] + (b[2] - a[2]) * t]
    };
    let px = |c: [f32; 3]| Rgb([c[0] as u8, c[1] as u8, c[2] as u8]);
    let mut img = RgbImage::new(w, h);
    let horizon = h as f32 * 0.58;
    let (sky_top, sky_low, sun, sea_top, sea_low) = match name {
        n if n.contains("02") => {
            ([18., 32., 78.], [92., 110., 170.], [235., 228., 210.], [34., 50., 92.], [12., 20., 44.])
        }
        n if n.contains("pao") => {
            ([92., 58., 40.], [212., 160., 102.], [250., 222., 160.], [120., 78., 50.], [70., 44., 30.])
        }
        n if n.contains("commonplace") => {
            ([238., 230., 212.], [222., 210., 186.], [255., 246., 222.], [196., 176., 142.], [150., 124., 92.])
        }
        _ => ([40., 60., 120.], [244., 160., 92.], [255., 222., 140.], [44., 74., 110.], [16., 30., 52.]),
    };
    let (sx, sy, sr) = (w as f32 * 0.66, horizon - 28.0, 46.0f32);
    for y in 0..h {
        for x in 0..w {
            let (fx, fy) = (x as f32, y as f32);
            let mut c = if fy < horizon {
                let t = fy / horizon;
                mix(sky_top, sky_low, t * t)
            } else {
                let t = (fy - horizon) / (h as f32 - horizon);
                let mut c = mix(sea_top, sea_low, t);
                // Light on the water below the sun.
                let wave = ((fy * 0.9).sin() * 0.5 + 0.5) * (1.0 - t);
                let near = (1.0 - ((fx - sx).abs() / (60.0 + 160.0 * t))).max(0.0);
                c = mix(c, sun, near * wave * 0.75);
                c
            };
            let d = ((fx - sx).powi(2) + (fy - sy).powi(2)).sqrt();
            if fy < horizon {
                if d < sr {
                    c = sun;
                } else if d < sr * 3.0 {
                    c = mix(c, sun, (1.0 - (d - sr) / (sr * 2.0)) * 0.35);
                }
            }
            if name.contains("commonplace") {
                // An open notebook: two pages, ruled, and a gutter.
                let (l, r, t, b) = (90.0, 550.0, 70.0, 350.0);
                if fx > l && fx < r && fy > t && fy < b {
                    let page = [250., 244., 230.];
                    c = if (fx - 320.0).abs() < 3.0 { [200., 186., 160.] } else { page };
                    if ((fy - t) as u32).is_multiple_of(22) && (fx - 320.0).abs() > 16.0 {
                        c = [176., 196., 214.];
                    }
                    if fy > 150.0 && fy < 154.0 && fx > 360.0 && fx < 500.0 {
                        c = [70., 60., 54.];
                    }
                }
            }
            img.put_pixel(x, y, px(c));
        }
    }
    DynamicImage::ImageRgb8(img)
}

pub fn is_picture_name(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    [".jpg", ".jpeg", ".png", ".gif", ".webp", ".bmp"].iter().any(|e| lower.ends_with(e))
}

// ── the app's side ───────────────────────────────────────────────────────

impl App {
    /// Where a picture in a message's HTML comes from, if it can be shown.
    pub fn picture_source(&self, m: &Message, pic: &Picture) -> Option<Source> {
        match &pic.src {
            Src::Cid(cid) => {
                let a = m.attachments.iter().find(|a| !a.cid.is_empty() && a.cid.eq_ignore_ascii_case(cid));
                match a {
                    Some(a) if m.key != 0 => Some(Source::Part {
                        account: m.account,
                        key: m.key,
                        section: a.section.clone()?,
                        name: a.name.clone(),
                    }),
                    _ if m.key == 0 => Some(Source::Demo(cid.clone())),
                    _ => None,
                }
            }
            Src::Data(url) => Some(Source::Data(url.clone())),
            Src::Web(url) => {
                (self.settings.remote_images && self.web_ok.contains(&m.id)).then(|| Source::Web(url.clone()))
            }
        }
    }

    /// Picture attachments, shown below the text (those the HTML shows in
    /// place are left out).
    pub fn picture_attachments(&self, m: &Message, shown: &HashSet<String>) -> Vec<(usize, String, Source)> {
        m.attachments
            .iter()
            .enumerate()
            .filter(|(_, a)| a.mime.starts_with("image/") || a.mime.is_empty() && is_picture_name(&a.name))
            .filter(|(_, a)| a.cid.is_empty() || !shown.contains(&a.cid.to_ascii_lowercase()))
            // Files from inside encrypted mail stay files.
            .filter(|(_, a)| !a.section.as_deref().is_some_and(|s| s.starts_with("pgp:")))
            .take(12)
            .filter_map(|(i, a)| {
                let source = if m.key == 0 {
                    Source::Demo(a.name.clone())
                } else {
                    Source::Part { account: m.account, key: m.key, section: a.section.clone()?, name: a.name.clone() }
                };
                Some((i, self.picture_caption(m, a), source))
            })
            .collect()
    }

    /// The Content-IDs of the pictures the message's HTML shows.
    pub fn embedded_cids(&self, m: &Message) -> HashSet<String> {
        let Some(d) = self.html_doc(m) else { return HashSet::new() };
        d.pictures()
            .filter_map(|p| match &p.src {
                crate::html::Src::Cid(c) => Some(c.to_ascii_lowercase()),
                _ => None,
            })
            .collect()
    }

    /// What to call a file without a name of its own.
    pub fn file_label(&self, m: &Message, a: &crate::data::Attachment) -> String {
        if !a.name.starts_with("part-") {
            return a.name.clone();
        }
        if a.mime.starts_with("image/") {
            return self.picture_caption(m, a);
        }
        let ext = a.name.rsplit('.').next().unwrap_or("");
        format!("Unnamed file{}", if ext.is_empty() { String::new() } else { format!(" (.{ext})") })
    }

    /// What to call a picture: its file name, or for a part with only a
    /// made-up name, what the HTML says it shows.
    fn picture_caption(&self, m: &Message, a: &crate::data::Attachment) -> String {
        let made_up = a.name.starts_with("part-");
        if !made_up {
            return a.name.clone();
        }
        let cid = a.cid.to_ascii_lowercase();
        let alt = (!cid.is_empty())
            .then(|| self.html_doc(m))
            .flatten()
            .and_then(|d| {
                d.pictures()
                    .find(|p| matches!(&p.src, crate::html::Src::Cid(c) if c.to_ascii_lowercase() == cid))
                    .map(|p| p.alt.trim().to_string())
            })
            .filter(|alt| !alt.is_empty());
        alt.unwrap_or_else(|| "Picture".into())
    }

    /// Turn what the reader asked for into bytes: from the cache, the
    /// server, the HTML itself or (when you asked) the web.
    pub fn service_pictures(&mut self) -> bool {
        let mut changed = self.pictures.poll();
        let wants = self.pictures.take_wants();
        let mut web = Vec::new();
        for (key, source) in wants {
            changed = true;
            match source {
                Source::Demo(_) => self.pictures.supply(&key, Vec::new()),
                Source::Data(url) => match data_url(&url) {
                    Some(b) => self.pictures.supply(&key, b),
                    None => self.pictures.fail(&key),
                },
                Source::Web(url) => web.push((key, url)),
                Source::Part { account, key: msg, section, name } => {
                    let Some(dir) = crate::cache::dir() else {
                        self.pictures.fail(&key);
                        continue;
                    };
                    let dest = dir
                        .join("attachments")
                        .join(msg.to_string())
                        .join(format!("{section}-{}", crate::live::safe_name(&name)));
                    if let Ok(bytes) = std::fs::read(&dest) {
                        self.pictures.supply(&key, bytes);
                    } else if let Some(live) = self.live.as_ref() {
                        live.send(
                            account,
                            crate::sync::Op::Attachment {
                                key: msg,
                                section,
                                dest,
                                purpose: crate::sync::Purpose::Show,
                            },
                        );
                    } else {
                        self.pictures.fail(&key);
                    }
                }
            }
        }
        if web.len() > WEB_MAX {
            for (k, _) in web.drain(WEB_MAX..) {
                self.pictures.fail(&k);
            }
        }
        self.pictures.fetch_web(web);
        changed
    }

    /// A picture fetched from the server arrived (or didn't).
    pub fn on_picture(&mut self, key: i64, section: &str, result: Result<std::path::PathBuf, String>) {
        let k = format!("part:{key}:{section}");
        match result.ok().and_then(|p| std::fs::read(p).ok()) {
            Some(bytes) => self.pictures.supply(&k, bytes),
            None => self.pictures.fail(&k),
        }
    }

    /// How many pictures from the web this message has, not loaded.
    pub fn web_pictures(&self, m: &Message) -> usize {
        if self.web_ok.contains(&m.id) || !self.shows_html(m) {
            return 0;
        }
        self.html_doc(m).map(|d| d.pictures().filter(|p| matches!(p.src, Src::Web(_))).count()).unwrap_or(0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pictures_are_made_to_fit() {
        #[allow(deprecated)]
        let picker = Picker::from_fontsize(ratatui_image::FontSize::new(10, 20));
        let p = Pictures::new(Some(picker));
        let src = Source::Demo("praia-01.jpg".into());
        assert!(matches!(p.view(src.clone(), 40), View::Loading));
        let wants = p.take_wants();
        assert_eq!(wants.len(), 1);
        p.supply(&wants[0].0, Vec::new());
        let start = std::time::Instant::now();
        while !p.poll() && start.elapsed().as_secs() < 20 {
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        // 640×400 at 10×20 pixels a cell, in 40 columns: 40 × 13.
        match p.view(src, 40) {
            View::Drawn { cols, rows, .. } => assert_eq!((cols, rows), (40, 13)),
            _ => panic!("not drawn"),
        }
        assert!(!p.graphics());

        // From the web (here, this machine), once asked for.
        let mut png = Vec::new();
        DynamicImage::ImageRgb8(RgbImage::from_pixel(20, 10, Rgb([200, 80, 40])))
            .write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png)
            .unwrap();
        let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
        let (port, _seen) = rt.block_on(crate::http::tests::serve(vec![
            [
                format!("HTTP/1.1 200 OK\r\nContent-Type: image/png\r\nContent-Length: {}\r\n\r\n", png.len())
                    .into_bytes(),
                png,
            ]
            .concat(),
        ]));
        let web = Source::Web(format!("http://127.0.0.1:{port}/p.png"));
        assert!(matches!(p.view(web.clone(), 40), View::Loading));
        let wants = p.take_wants();
        p.fetch_web(
            wants
                .into_iter()
                .map(|(k, s)| {
                    (
                        k,
                        match s {
                            Source::Web(u) => u,
                            _ => unreachable!(),
                        },
                    )
                })
                .collect(),
        );
        let start = std::time::Instant::now();
        let ready = loop {
            rt.block_on(async { tokio::time::sleep(std::time::Duration::from_millis(20)).await });
            p.poll();
            if let View::Drawn { cols, rows, .. } = p.view(web.clone(), 40) {
                break Some((cols, rows));
            }
            if start.elapsed().as_secs() > 20 {
                break None;
            }
        };
        assert_eq!(ready, Some((2, 1)));
        assert_eq!(data_url("data:image/png;base64,aGk="), Some(b"hi".to_vec()));
        assert!(decode(b"not a picture").is_err());
    }
}
