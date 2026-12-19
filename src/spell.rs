//! Spelling, checked here: British and American English are built in, and
//! any other Hunspell dictionary can be added as files. Nothing you write
//! leaves tuimail to be checked.

use std::collections::HashSet;
use std::io::Read;
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock};

use spellbook::Dictionary;

/// Suggestions offered for one word.
const SUGGESTIONS: usize = 5;
/// Longer than this isn't a word anyone would look up.
const LONGEST: usize = 64;

/// Name, rules, and words (gzipped). See assets/dictionaries/README.md.
static BUILT_IN: [(&str, &str, &[u8]); 2] = [
    ("en_GB", include_str!("../assets/dictionaries/en_GB.aff"), include_bytes!("../assets/dictionaries/en_GB.dic.gz")),
    ("en_US", include_str!("../assets/dictionaries/en_US.aff"), include_bytes!("../assets/dictionaries/en_US.dic.gz")),
];

fn built_in(i: usize) -> Arc<Dictionary> {
    static READ: [OnceLock<Arc<Dictionary>>; 2] = [const { OnceLock::new() }; 2];
    READ[i]
        .get_or_init(|| {
            let (_, aff, dic) = BUILT_IN[i];
            let mut words = String::new();
            flate2::read::GzDecoder::new(dic).read_to_string(&mut words).expect("a built-in dictionary unpacks");
            Arc::new(Dictionary::new(aff, &words).expect("a built-in dictionary reads"))
        })
        .clone()
}

/// Where dictionaries are looked for, besides the ones built in.
#[derive(Default)]
pub struct Places {
    /// The folder next to the config file; what's here comes first.
    pub yours: Option<PathBuf>,
    /// The system's, which come last.
    pub system: Vec<PathBuf>,
}

enum Source {
    BuiltIn(usize),
    Files { name: String, aff: PathBuf, dic: PathBuf },
}

impl Places {
    fn find(&self, name: &str) -> Option<Source> {
        // Names become file names, so only these characters.
        if name.is_empty() || !name.chars().all(|c| c.is_ascii_alphanumeric() || "_-@".contains(c)) {
            return None;
        }
        let spellings = [name.to_string(), name.replace('-', "_"), name.replace('_', "-")];
        let files = |dir: &Path| {
            spellings.iter().find_map(|n| {
                let (aff, dic) = (dir.join(format!("{n}.aff")), dir.join(format!("{n}.dic")));
                (aff.is_file() && dic.is_file()).then(|| Source::Files { name: n.clone(), aff, dic })
            })
        };
        self.yours
            .as_deref()
            .and_then(files)
            .or_else(|| BUILT_IN.iter().position(|b| b.0.eq_ignore_ascii_case(&spellings[1])).map(Source::BuiltIn))
            .or_else(|| self.system.iter().find_map(|d| files(d)))
    }
}

struct Loaded {
    dict: Arc<Dictionary>,
    /// Holds words in other letters than Latin ones.
    beyond_latin: bool,
}

/// What words are checked against. Empty, it finds nothing wrong.
#[derive(Default)]
pub struct Spelling {
    sources: Vec<Source>,
    /// Read when first wanted.
    dicts: Option<Vec<Loaded>>,
    /// Words you've added, and where they're kept.
    own: HashSet<String>,
    words_file: Option<PathBuf>,
    /// Names of the people you write to.
    names: HashSet<String>,
    /// The locale's language, when there's no dictionary for it.
    missing: String,
}

impl Spelling {
    /// The dictionaries named in the config, and what's wrong with the names.
    pub fn named(languages: &[String], places: &Places) -> (Spelling, Vec<String>) {
        let mut s = Spelling::default();
        let mut problems = Vec::new();
        for name in languages {
            match places.find(name.trim()) {
                Some(source) => s.sources.push(source),
                None => {
                    let dir = places.yours.as_deref().map(crate::config::shown).unwrap_or_default();
                    problems.push(format!("no dictionary “{name}” (en_GB and en_US are built in; others go in {dir})"));
                    s.missing = name.clone();
                }
            }
        }
        (s, problems)
    }

    /// The dictionary for the system's language: for English always, for
    /// another if there are files for it. Marking every word of someone
    /// writing German would help nobody.
    pub fn for_locale(locale: &str, places: &Places) -> Spelling {
        let name = locale.split(['.', '@']).next().unwrap_or_default();
        let (lang, region) = name.split_once(['_', '-']).unwrap_or((name, ""));
        let source = if matches!(name, "" | "C" | "POSIX") {
            places.find("en_US")
        } else if let Some(exact) = places.find(name) {
            Some(exact)
        } else if lang == "en" {
            // Elsewhere English is closer to British.
            places.find(if matches!(region, "" | "US" | "PH" | "PR") { "en_US" } else { "en_GB" })
        } else {
            places.find(lang)
        };
        let missing = if source.is_none() { name.to_string() } else { String::new() };
        Spelling { sources: source.into_iter().collect(), missing, ..Default::default() }
    }

    /// Where the words you add are kept.
    pub fn keep_words_in(&mut self, file: PathBuf) {
        self.words_file = Some(file);
    }

    /// Read the dictionaries and your own words, the first time they're
    /// wanted. Returns what couldn't be read.
    pub fn load(&mut self) -> Vec<String> {
        if self.dicts.is_some() {
            return Vec::new();
        }
        let mut problems = Vec::new();
        let mut dicts = Vec::new();
        for s in &self.sources {
            match s {
                Source::BuiltIn(i) => dicts.push(Loaded { dict: built_in(*i), beyond_latin: false }),
                Source::Files { name, aff, dic } => match read_files(aff, dic) {
                    Ok(l) => dicts.push(l),
                    Err(e) => {
                        problems.push(format!("the {name} dictionary can't be used: {e}"));
                        self.missing = name.clone();
                    }
                },
            }
        }
        self.dicts = Some(dicts);
        if let Some(path) = &self.words_file {
            match std::fs::read_to_string(path) {
                Ok(t) => self.own.extend(t.lines().map(str::trim).filter(|l| !l.is_empty()).map(plain)),
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                Err(e) => problems.push(format!("your added words couldn't be read: {e}")),
            }
        }
        problems
    }

    fn dicts(&self) -> &[Loaded] {
        self.dicts.as_deref().unwrap_or_default()
    }

    /// Whether there's a dictionary to check against.
    pub fn ready(&self) -> bool {
        !self.dicts().is_empty()
    }

    /// Why there's nothing to check against.
    pub fn why_not(&self) -> String {
        let name = if self.missing.is_empty() { "your language" } else { &self.missing };
        format!("No dictionary for {name}: see “languages” in the config")
    }

    /// The names of people, which are spelt right however they're spelt.
    pub fn know_names<'a>(&mut self, names: impl Iterator<Item = &'a str>) {
        self.names = names
            .flat_map(|n| n.split(|c: char| !(c.is_alphabetic() || is_apostrophe(c))))
            .filter(|w| w.chars().next().is_some_and(char::is_uppercase))
            .map(plain)
            .collect();
    }

    fn knows(&self, word: &str) -> bool {
        let p = plain(word);
        listed(&self.own, &p)
            || listed(&self.names, &p)
            || self.dicts().iter().any(|l| l.dict.check(&p) || (p != word && l.dict.check(word)))
    }

    fn wrong(&self, word: &str) -> bool {
        // An English dictionary has nothing to say about Привет.
        let judged = word.chars().all(is_latin) || self.dicts().iter().any(|l| l.beyond_latin);
        self.ready() && judged && !self.knows(word)
    }

    /// Where the misspelt words of a line are, leaving out `ignored`.
    pub fn misspelt(&self, line: &[char], ignored: &HashSet<String>) -> Vec<Range<usize>> {
        let text = |r: &Range<usize>| line[r.clone()].iter().collect::<String>();
        words(line)
            .into_iter()
            .filter(|w| {
                let word = text(&w.at);
                self.wrong(&word)
                    && !listed(ignored, &plain(&word))
                    && (w.at == w.whole || !self.knows(&text(&w.whole)))
            })
            .map(|w| w.at)
            .collect()
    }

    /// What might have been meant, best first.
    pub fn suggest(&self, word: &str) -> Vec<String> {
        let mut each: Vec<std::vec::IntoIter<String>> = self
            .dicts()
            .iter()
            .map(|l| {
                let mut v = Vec::new();
                l.dict.suggest(&plain(word), &mut v);
                v.into_iter()
            })
            .collect();
        // Each dictionary's best, then each one's next.
        let mut out: Vec<String> = Vec::new();
        loop {
            let round: Vec<String> = each.iter_mut().filter_map(Iterator::next).collect();
            if round.is_empty() || out.len() >= SUGGESTIONS {
                break;
            }
            for s in round {
                // “a lot” is enough; “a-lot” as well is one too many.
                let twice = out.contains(&s) || (s.contains('-') && out.contains(&s.replace('-', " ")));
                if !twice && !s.chars().any(char::is_control) {
                    out.push(s);
                }
            }
        }
        out.truncate(SUGGESTIONS);
        if word.contains('’') {
            out.iter_mut().for_each(|s| *s = s.replace('\'', "’"));
        }
        out
    }

    /// Add a word to your own, for good. It counts from now on even if it
    /// couldn't be written down.
    pub fn add(&mut self, word: &str) -> Result<(), String> {
        let word = plain(word);
        let new = self.own.insert(word.clone());
        match &self.words_file {
            Some(path) if new && !crate::app::STAY_INSIDE.load(std::sync::atomic::Ordering::Relaxed) => {
                append_word(path, &word)
            }
            _ => Ok(()),
        }
    }
}

/// One more line in your file of words, which may have been edited by hand.
fn append_word(path: &Path, word: &str) -> Result<(), String> {
    use std::io::Write;
    let fail = |e: std::io::Error| format!("{}: {e}", crate::config::shown(path));
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).map_err(fail)?;
    }
    let ends = std::fs::read(path).map(|b| b.is_empty() || b.ends_with(b"\n")).unwrap_or(true);
    let mut opts = std::fs::OpenOptions::new();
    opts.append(true).create(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    let line = format!("{}{word}\n", if ends { "" } else { "\n" });
    opts.open(path).and_then(|mut f| f.write_all(line.as_bytes())).map_err(fail)
}

/// A dictionary from its two files, in whatever encoding they say.
fn read_files(aff: &Path, dic: &Path) -> Result<Loaded, String> {
    let read = |p: &Path| std::fs::read(p).map_err(|e| e.to_string());
    let (aff, dic) = (read(aff)?, read(dic)?);
    let set = aff.split(|&b| b == b'\n').find_map(|l| {
        let l = String::from_utf8_lossy(l);
        l.trim_start_matches('\u{feff}').strip_prefix("SET").map(|e| e.trim().to_ascii_lowercase())
    });
    let encoding = match set.as_deref() {
        Some(name) => encoding_rs::Encoding::for_label(name.trim_start_matches("microsoft-").as_bytes())
            .ok_or_else(|| format!("it's in an encoding tuimail doesn't know ({name})"))?,
        None if std::str::from_utf8(&aff).is_ok() && std::str::from_utf8(&dic).is_ok() => encoding_rs::UTF_8,
        // What Hunspell takes it for when nothing is said.
        None => encoding_rs::WINDOWS_1252,
    };
    let (aff, dic) = (encoding.decode(&aff).0, encoding.decode(&dic).0);
    let dict = Dictionary::new(&aff, &dic).map_err(|e| e.to_string())?;
    Ok(Loaded { dict: Arc::new(dict), beyond_latin: dic.chars().any(|c| c.is_alphabetic() && !is_latin(c)) })
}

// ── words ────────────────────────────────────────────────────────────────

fn is_latin(c: char) -> bool {
    !c.is_alphabetic() || c < '\u{250}' || ('\u{1e00}'..='\u{1eff}').contains(&c)
}

fn is_apostrophe(c: char) -> bool {
    matches!(c, '\'' | '’' | 'ʼ')
}

/// A letter written as two characters: e and then an accent.
fn is_mark(c: char) -> bool {
    ('\u{300}'..='\u{36f}').contains(&c)
}

/// As dictionaries write it, with a straight apostrophe.
fn plain(word: &str) -> String {
    word.replace(['’', 'ʼ'], "'")
}

/// Whether a list has the word, or has it without the capital a sentence
/// starts with, or the 's of belonging.
fn listed(list: &HashSet<String>, word: &str) -> bool {
    if list.is_empty() {
        return false;
    }
    [word, word.strip_suffix("'s").unwrap_or(word)].iter().any(|w| {
        let mut rest = w.chars();
        let small = rest.next().filter(|c| c.is_uppercase()).map(|c| c.to_lowercase().chain(rest).collect::<String>());
        list.contains(*w) || small.is_some_and(|s| list.contains(&s))
    })
}

struct Word {
    at: Range<usize>,
    /// With what it's hyphenated to: "co-operate" is a word, "operate" too.
    whole: Range<usize>,
}

/// The words of a line worth looking up: not links, addresses, file names,
/// code, numbers, ALL CAPS or camelCase.
fn words(line: &[char]) -> Vec<Word> {
    let mut line = line.to_vec();
    for r in code_spans(&line) {
        line[r].fill(' ');
    }
    let line = &line[..];
    let apart = |c: char| c.is_whitespace() || "()[]<>{}\"“”„«»|*~".contains(c);
    let has = |r: &[char], s: &str| r.windows(s.len()).any(|w| w.iter().copied().eq(s.chars()));
    let mut out = Vec::new();
    let mut i = 0;
    while i < line.len() {
        if apart(line[i]) {
            i += 1;
            continue;
        }
        let run = |from: usize, stop: &dyn Fn(char) -> bool| {
            line[from..].iter().position(|&c| stop(c)).map_or(line.len(), |n| from + n)
        };
        let mut end = run(i, &apart);
        let piece = &line[i..end];
        if piece.contains(&'@') || has(piece, "://") || has(piece, "www.") || has(piece, "mailto:") {
            // A link may have more in it than words do.
            end = run(end, &|c| c.is_whitespace() || "<>\")]”".contains(c));
        } else {
            let tag = piece[0] == '#' && piece.get(1).is_some_and(|c| c.is_alphabetic());
            let slashes = piece.iter().filter(|&&c| c == '/').count();
            let path = piece.contains(&'\\') || slashes > 1 || (slashes == 1 && matches!(piece[0], '/' | '.'));
            if !tag && !path {
                words_of(line, i..end, &mut out);
            }
        }
        i = end;
    }
    out
}

/// The words in a piece of a line with no spaces in it.
fn words_of(line: &[char], piece: Range<usize>, out: &mut Vec<Word>) {
    let inside = |c: char| c.is_alphanumeric() || is_mark(c) || is_apostrophe(c) || matches!(c, '-' | '‑' | '.' | '_');
    for run in split(line, piece, |c| !inside(c)) {
        let joined = |c: char| {
            (run.start + 1..run.end.saturating_sub(1))
                .any(|i| line[i] == c && line[i - 1].is_alphanumeric() && line[i + 1].is_alphanumeric())
        };
        // example.com, notes.txt, e.g., snake_case.
        if joined('.') || joined('_') {
            continue;
        }
        for whole in split(line, run, |c| matches!(c, '.' | '_')) {
            for part in split(line, whole.clone(), |c| matches!(c, '-' | '‑')) {
                let at = trim(line, part, is_apostrophe);
                if worth_checking(&line[at.clone()]) {
                    out.push(Word { at, whole: trim(line, whole.clone(), |c| !c.is_alphanumeric()) });
                }
            }
        }
    }
}

fn split(line: &[char], r: Range<usize>, at: impl Fn(char) -> bool) -> Vec<Range<usize>> {
    let mut out = Vec::new();
    let mut start = r.start;
    for i in r.clone() {
        if at(line[i]) {
            out.push(start..i);
            start = i + 1;
        }
    }
    out.push(start..r.end);
    out.retain(|r| !r.is_empty());
    out
}

fn trim(line: &[char], mut r: Range<usize>, off: impl Fn(char) -> bool) -> Range<usize> {
    while !r.is_empty() && off(line[r.start]) {
        r.start += 1;
    }
    while !r.is_empty() && off(line[r.end - 1]) {
        r.end -= 1;
    }
    r
}

fn worth_checking(w: &[char]) -> bool {
    if w.len() < 2 || w.len() > LONGEST || w.iter().any(|&c| c.is_numeric() || is_mark(c)) {
        return false;
    }
    // PDF, PDFs and PDF's.
    let stem = match w {
        [s @ .., a, 's'] if is_apostrophe(*a) => s,
        [s @ .., 's'] if s.len() > 1 => s,
        _ => w,
    };
    let caps = stem.iter().all(|c| c.is_uppercase() || is_apostrophe(*c));
    let camel = w.windows(2).any(|p| p[0].is_lowercase() && p[1].is_uppercase());
    !caps && !camel
}

/// `code` in a line of Markdown, its backticks included.
fn code_spans(line: &[char]) -> Vec<Range<usize>> {
    let ticks = |i: usize| line[i..].iter().take_while(|&&c| c == '`').count();
    let mut out = Vec::new();
    let mut i = 0;
    while i < line.len() {
        let n = ticks(i);
        if n == 0 {
            i += 1;
            continue;
        }
        // It ends at as many backticks as it began with, or isn't code.
        let mut j = i + n;
        let mut close = None;
        while j < line.len() {
            match ticks(j) {
                0 => j += 1,
                m if m == n => {
                    close = Some(j + m);
                    break;
                }
                m => j += m,
            }
        }
        if let Some(end) = close {
            out.push(i..end);
        }
        i = close.unwrap_or(i + n);
    }
    out
}

/// Which lines of a message being written are your own words, rather than
/// quotes, a forwarded message, a signature or blocks of code.
pub fn own_lines(lines: &[Vec<char>]) -> Vec<bool> {
    let starts = |l: &[char], s: &str| l.len() >= s.len() && s.chars().zip(l).all(|(a, b)| a == *b);
    let ends = |l: &[char], s: &str| l.len() >= s.len() && s.chars().rev().zip(l.iter().rev()).all(|(a, b)| a == *b);
    let mut own = vec![false; lines.len()];
    let (mut in_signature, mut had_signature) = (false, false);
    let mut fence: Option<(char, usize)> = None;
    // For code by its indent: after an empty line, and not in a list.
    let (mut after_gap, mut in_list) = (true, false);
    for (l, own) in lines.iter().zip(own.iter_mut()) {
        if starts(l, "---------- Forwarded message") {
            break;
        }
        if !had_signature && l.len() == 3 && starts(l, "-- ") {
            (in_signature, had_signature, fence) = (true, true, None);
            continue;
        }
        if starts(l, ">") || (starts(l, "On ") && ends(l, "wrote:")) {
            // Below your signature, a quote may have your answers in it.
            (in_signature, after_gap, in_list) = (false, true, false);
            continue;
        }
        if in_signature {
            continue;
        }
        let indent = l.iter().take_while(|&&c| c == ' ').count();
        let text = &l[indent..];
        let run = |c: char| text.iter().take_while(|&&x| x == c).count();
        if let Some((c, n)) = fence {
            if run(c) >= n && text[run(c)..].iter().all(|c| c.is_whitespace()) {
                fence = None;
            }
            continue;
        }
        if let Some(c) = ['`', '~'].into_iter().find(|&c| run(c) >= 3)
            && !(c == '`' && text[run(c)..].contains(&'`'))
        {
            fence = Some((c, run(c)));
            continue;
        }
        if text.is_empty() {
            after_gap = true;
            continue;
        }
        if indent >= 4 && after_gap && !in_list {
            continue; // and so is the next line, if it's indented as well
        }
        if indent < 2 {
            let number = text.iter().take_while(|c| c.is_ascii_digit()).count();
            in_list = matches!(text, ['-' | '*' | '+', ' ', ..])
                || (number > 0 && matches!(text[number..], ['.' | ')', ' ', ..]));
        }
        after_gap = false;
        *own = true;
    }
    own
}

#[cfg(test)]
mod tests {
    use super::*;

    fn speller(name: &str) -> Spelling {
        let (mut s, problems) = Spelling::named(&[name.to_string()], &Places::default());
        assert!(problems.is_empty() && s.load().is_empty());
        s
    }

    fn chars(s: &str) -> Vec<char> {
        s.chars().collect()
    }

    /// The misspelt words of a line.
    fn wrong(s: &Spelling, line: &str) -> Vec<String> {
        let l = chars(line);
        s.misspelt(&l, &HashSet::new()).into_iter().map(|r| l[r].iter().collect()).collect()
    }

    fn scratch(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("tuimail-spell-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn british_and_american_keep_to_their_own() {
        let (gb, us) = (speller("en_GB"), speller("en_US"));
        for (b, a) in [("colour", "color"), ("organise", "organize"), ("centre", "center")] {
            assert!(wrong(&gb, b).is_empty() && wrong(&us, a).is_empty());
            assert_eq!((wrong(&gb, a), wrong(&us, b)), (vec![a.to_string()], vec![b.to_string()]));
        }
        assert_eq!(gb.suggest("color")[0], "colour");
        assert_eq!(us.suggest("recieve")[0], "receive");
        assert_eq!(gb.suggest("Definately")[0], "Definitely");
        assert!(gb.suggest("teh").len() <= SUGGESTIONS);
        // Either will do when both are asked for; a hyphen or - is the same name.
        let (mut both, p) = Spelling::named(&["en-GB".into(), "en_US".into()], &Places::default());
        both.load();
        assert!(p.is_empty() && wrong(&both, "colour color").is_empty());
    }

    #[test]
    fn finds_mistakes_in_everyday_writing() {
        let s = speller("en_GB");
        for fine in [
            "Hi Ada, thanks for the email — I don't think we'll need it.",
            "It’s Monday's meeting; they’re well-known, co-operative and up-to-date!",
            "'Quoted' words, (bracketed) ones, **bold** and _slanted_ and ~~struck~~.",
            "Wait...what? One/two, and/or three.",
        ] {
            assert!(wrong(&s, fine).is_empty(), "{fine}: {:?}", wrong(&s, fine));
        }
        assert_eq!(wrong(&s, "I recieve teh, post. **Definately**"), ["recieve", "teh", "Definately"]);
        assert_eq!(wrong(&s, "a wel-known 'mistaek' and THe _eror_"), ["wel", "mistaek", "THe", "eror"]);
        assert_eq!(wrong(&s, "Wait...waht? yes/noo [teh link](https://example.com/recieve)"), ["waht", "noo", "teh"]);
    }

    #[test]
    fn leaves_alone_what_isnt_prose() {
        let s = speller("en_GB");
        for fine in [
            "https://exmaple.com/recieve?q=teh,mor*stuf~x and www.exmaple.com",
            "write to teh@exmaple.com or <mailto:teh@exmaple.com>",
            "see notez.txt, exmaple.com, e.g. and i.e. ~/Documnts/fil and /usr/locl/bni C:\\Usres",
            "`recieve` and ``teh ` qwzx`` too",
            "v2 3rd H2O 10kg qwzx9 NATOO PDFs PDF's URLs iPhoen getValeu snake_caes #hashtga",
            "Привет 漢字 مرحبا",
            // e and a combining accent: typed that way by nobody, pasted so by macOS.
            "cafe\u{301}",
        ] {
            assert!(wrong(&s, fine).is_empty(), "{fine}: {:?}", wrong(&s, fine));
        }
        // A backtick on its own hides nothing.
        assert_eq!(wrong(&s, "a ` and teh"), ["teh"]);
        assert!(Spelling::default().misspelt(&chars("teh"), &HashSet::new()).is_empty());
    }

    #[test]
    fn only_your_own_lines() {
        let own = |t: &str| {
            let lines: Vec<Vec<char>> = t.split('\n').map(chars).collect();
            let own = own_lines(&lines);
            t.split('\n').zip(own).filter(|(_, o)| *o).map(|(l, _)| l.to_string()).collect::<Vec<_>>()
        };
        assert_eq!(own("mine\n\n-- \nSam\nStudio"), ["mine"]);
        assert_eq!(own("mine\n\n-- \nSam\n\nOn Thu, Ada wrote:\n> theirs\nan answer\n> more"), ["mine", "an answer"]);
        assert_eq!(own("On Thu, Ada wrote:\n> theirs\n\nmine\n\n-- \nSam"), ["mine"]);
        assert_eq!(own("fyi\n\n-- \nSam\n\n---------- Forwarded message ----------\nFrom: x\n\ntheirs"), ["fyi"]);
        assert_eq!(own("see:\n```sh\nmkae tset\n```\nthen\n~~~\nx"), ["see:", "then"]);
        assert_eq!(own("see:\n\n    mkae tset\n    mroe\n\nthen"), ["see:", "then"]);
        // Further in, but not code: the rest of a paragraph, or of a list.
        assert_eq!(own("one\n    two").len(), 2);
        assert_eq!(own("- one\n\n    two\n\n1. three\n\n    four").len(), 4);
        assert_eq!(own("inline ``` ticks ```").len(), 1);
    }

    #[test]
    fn your_words_names_and_what_you_ignore() {
        let mut s = speller("en_GB");
        assert_eq!(wrong(&s, "Tuimail asks Xiomara Quibblez"), ["Tuimail", "Xiomara", "Quibblez"]);
        s.know_names(["Xiomara O’Quibblez-Brandtt", "teh shop"].into_iter());
        assert!(wrong(&s, "Xiomara's and O'Quibblez and Brandtt’s").is_empty());
        assert_eq!(wrong(&s, "xiomara teh"), ["xiomara", "teh"], "a name has its capital");
        s.add("tuimail").unwrap();
        assert!(wrong(&s, "Tuimail, tuimail’s").is_empty());
        let ignored = HashSet::from(["qwzx".to_string()]);
        assert!(s.misspelt(&chars("Qwzx and qwzx"), &ignored).is_empty());
        // Curly stays curly.
        assert!(s.suggest("does’nt").iter().any(|w| w == "doesn’t"), "{:?}", s.suggest("does’nt"));
    }

    #[test]
    fn added_words_are_kept_in_a_file() {
        let dir = scratch("words");
        let path = dir.join("new").join("words.txt");
        append_word(&path, "tuimail").unwrap();
        std::fs::write(&path, "tuimail\n\n  Lindqvist").unwrap(); // by hand, with no last newline
        append_word(&path, "ratatui").unwrap();
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "tuimail\n\n  Lindqvist\nratatui\n");
        let (mut s, _) = Spelling::named(&["en_GB".into()], &Places::default());
        s.keep_words_in(path);
        assert!(s.load().is_empty());
        assert!(wrong(&s, "tuimail Lindqvist ratatui").is_empty());
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn dictionaries_can_be_added() {
        let dir = scratch("dicts");
        let write = |name: &str, aff: &[u8], dic: &[u8]| {
            std::fs::write(dir.join(format!("{name}.aff")), aff).unwrap();
            std::fs::write(dir.join(format!("{name}.dic")), dic).unwrap();
        };
        write("es_ES", b"SET ISO8859-1\nTRY aeiou\n", b"2\nma\xf1ana\nni\xf1o\n");
        write("ru_RU", b"SET KOI8-R\n", b"1\n\xd0\xd2\xc9\xd7\xc5\xd4\n");
        write("xx", b"SET NO-SUCH-THING\n", b"1\nx\n");
        write("bad", b"SFX A Y lots\n", b"nonsense");
        let places = Places { yours: Some(dir.clone()), system: Vec::new() };
        let load = |names: &[&str]| {
            let (mut s, mut p) = Spelling::named(&names.iter().map(|n| n.to_string()).collect::<Vec<_>>(), &places);
            p.extend(s.load());
            (s, p)
        };
        let (s, p) = load(&["en_GB", "es-ES"]);
        assert!(p.is_empty(), "{p:?}");
        assert_eq!(wrong(&s, "mañana, niño, colour, mañaan, привет"), ["mañaan"]);
        assert!(s.suggest("mañaan").contains(&"mañana".to_string()));
        let (s, p) = load(&["en_GB", "ru_RU"]);
        assert!(p.is_empty(), "{p:?}");
        assert_eq!(wrong(&s, "привет приветт"), ["приветт"]);
        // What's wrong is said, and the rest still works.
        let (s, p) = load(&["en_GB", "xx", "bad", "nowhere", "../es_ES"]);
        assert_eq!(p.len(), 4, "{p:?}");
        assert_eq!(wrong(&s, "colour teh"), ["teh"]);
        let (s, _) = load(&["nowhere"]);
        assert!(!s.ready() && s.why_not().contains("nowhere"));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn the_locale_picks_the_dictionary() {
        let dir = scratch("locale");
        for n in ["de_DE", "pt", "en_GB", "en_CA"] {
            std::fs::write(dir.join(format!("{n}.aff")), "SET UTF-8\n").unwrap();
            std::fs::write(dir.join(format!("{n}.dic")), "1\nwort\n").unwrap();
        }
        let name = |locale: &str, places: &Places| {
            Spelling::for_locale(locale, places).sources.first().map(|s| match s {
                Source::BuiltIn(i) => format!("built-in {}", BUILT_IN[*i].0),
                Source::Files { name, .. } => name.clone(),
            })
        };
        let none = Places::default();
        for (locale, want) in [
            ("en_GB.UTF-8", "built-in en_GB"),
            ("en_AU.UTF-8", "built-in en_GB"),
            ("en_US.UTF-8", "built-in en_US"),
            ("C.UTF-8", "built-in en_US"),
            ("", "built-in en_US"),
        ] {
            assert_eq!(name(locale, &none).as_deref(), Some(want), "{locale}");
        }
        assert_eq!(name("de_DE.UTF-8", &none), None, "not every word of German marked as bad English");
        let system = Places { yours: None, system: vec![dir.clone()] };
        assert_eq!(name("de_DE@euro", &system).as_deref(), Some("de_DE"));
        assert_eq!(name("pt_BR.UTF-8", &system).as_deref(), Some("pt"));
        assert_eq!(name("en_CA.UTF-8", &system).as_deref(), Some("en_CA"));
        assert_eq!(name("en_GB.UTF-8", &system).as_deref(), Some("built-in en_GB"), "ours before the system's");
        let yours = Places { yours: Some(dir.clone()), system: Vec::new() };
        assert_eq!(name("en_GB.UTF-8", &yours).as_deref(), Some("en_GB"), "yours before ours");
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn nothing_typed_or_pasted_breaks_it() {
        use rand::{Rng, SeedableRng};
        let s = speller("en_GB");
        let mut rng = rand::rngs::StdRng::seed_from_u64(7);
        let bits: Vec<char> =
            "aeInsßİıſΣ'’-‑._/\\@#`~*>[]()<>\" \t019éñ漢Ж\u{301}\u{200d}👩‍👧\u{202e}:%,;wwwhttp://".chars().collect();
        let rounds = std::env::var("TUIMAIL_FUZZ_ROUNDS").ok().and_then(|n| n.parse().ok()).unwrap_or(3000);
        for round in 0..rounds {
            let n = rng.gen_range(0..60);
            let line: Vec<char> = (0..n).map(|_| bits[rng.gen_range(0..bits.len())]).collect();
            for r in s.misspelt(&line, &HashSet::new()) {
                assert!(r.start < r.end && r.end <= line.len());
                if round % 50 == 0 {
                    s.suggest(&line[r].iter().collect::<String>());
                }
            }
            own_lines(&[line.clone(), line]);
        }
    }
}
