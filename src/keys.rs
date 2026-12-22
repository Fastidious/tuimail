//! Actions and the keys bound to them. Every binding can be changed in the
//! config file; the help overlay is generated from whatever is bound.

use std::collections::HashMap;

use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub enum Action {
    Quit,
    Help,
    About,
    Palette,
    NextTheme,
    NextIcons,
    NextDepth,
    ToggleSidebar,
    ToggleThreads,
    Undo,
    New,
    Reply,
    ReplyAll,
    Forward,
    Archive,
    Delete,
    Move,
    Labels,
    Star,
    ToggleRead,
    OpenHtml,
    ToggleHtml,
    FullHeader,
    AllHeaders,
    SearchServer,
    NewFolder,
    RenameFolder,
    DeleteFolder,
    ToggleMute,
    EmptyTrash,
    EmptySpam,
    PlainText,
    HtmlDefault,
    LoadPictures,
    Send,
    SaveDraft,
    Attach,
    Preview,
    Sync,
    AddAccount,
    SelectAll,
    MarkAllRead,
    Spam,
    NotSpam,
    Unsubscribe,
    StopWaiting,
    AccountSettings,
    RemoveAccount,
    PgpKeys,
    OpenText,
    SignIn,
    MakeKey,
    ExportKey,
    BackupKey,
    ImportKey,
    Encrypt,
    SignOnly,
    LookupKeys,
    FixSpelling,
    CheckSpelling,
    SelectText,
    CopyText,
    /// Put a quoted paragraph's broken lines together again.
    Rewrap,
    /// More room for the message, or for the compose window.
    Maximise,
    /// The palette again, from the compose window: the key it has outside
    /// edits text there.
    WritingPalette,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Scope {
    /// Works everywhere, compose window included.
    Global,
    /// The three panes.
    Main,
    /// The compose window.
    Compose,
    /// Wherever there's text: the message being read and the compose window.
    Text,
}

impl Action {
    pub const ALL: [Action; 65] = [
        Action::Quit,
        Action::Help,
        Action::About,
        Action::Palette,
        Action::NextTheme,
        Action::NextIcons,
        Action::NextDepth,
        Action::ToggleSidebar,
        Action::ToggleThreads,
        Action::Undo,
        Action::New,
        Action::Reply,
        Action::ReplyAll,
        Action::Forward,
        Action::Archive,
        Action::Delete,
        Action::Move,
        Action::Labels,
        Action::Star,
        Action::ToggleRead,
        Action::OpenHtml,
        Action::ToggleHtml,
        Action::FullHeader,
        Action::AllHeaders,
        Action::SearchServer,
        Action::NewFolder,
        Action::RenameFolder,
        Action::DeleteFolder,
        Action::ToggleMute,
        Action::EmptyTrash,
        Action::EmptySpam,
        Action::PlainText,
        Action::HtmlDefault,
        Action::LoadPictures,
        Action::Send,
        Action::SaveDraft,
        Action::Attach,
        Action::Preview,
        Action::Sync,
        Action::AddAccount,
        Action::SelectAll,
        Action::MarkAllRead,
        Action::Spam,
        Action::NotSpam,
        Action::Unsubscribe,
        Action::StopWaiting,
        Action::AccountSettings,
        Action::RemoveAccount,
        Action::PgpKeys,
        Action::OpenText,
        Action::SignIn,
        Action::MakeKey,
        Action::ExportKey,
        Action::BackupKey,
        Action::ImportKey,
        Action::Encrypt,
        Action::SignOnly,
        Action::LookupKeys,
        Action::FixSpelling,
        Action::CheckSpelling,
        Action::SelectText,
        Action::CopyText,
        Action::Rewrap,
        Action::Maximise,
        Action::WritingPalette,
    ];

    /// The name used in the config file.
    pub fn name(self) -> &'static str {
        match self {
            Action::Quit => "quit",
            Action::Help => "help",
            Action::About => "about",
            Action::Palette => "palette",
            Action::NextTheme => "next_theme",
            Action::NextIcons => "next_icons",
            Action::NextDepth => "next_color_depth",
            Action::ToggleSidebar => "toggle_folders",
            Action::ToggleThreads => "toggle_threads",
            Action::Undo => "undo",
            Action::New => "new",
            Action::Reply => "reply",
            Action::ReplyAll => "reply_all",
            Action::Forward => "forward",
            Action::Archive => "archive",
            Action::Delete => "delete",
            Action::Move => "move",
            Action::Labels => "labels",
            Action::Star => "star",
            Action::ToggleRead => "toggle_read",
            Action::OpenHtml => "open_html",
            Action::ToggleHtml => "toggle_html",
            Action::FullHeader => "full_header",
            Action::AllHeaders => "all_headers",
            Action::SearchServer => "search_server",
            Action::NewFolder => "new_folder",
            Action::RenameFolder => "rename_folder",
            Action::DeleteFolder => "delete_folder",
            Action::ToggleMute => "toggle_mute",
            Action::EmptyTrash => "empty_trash",
            Action::EmptySpam => "empty_spam",
            Action::PlainText => "plain_text",
            Action::HtmlDefault => "html_default",
            Action::LoadPictures => "load_pictures",
            Action::Send => "send",
            Action::SaveDraft => "save_draft",
            Action::Attach => "attach",
            Action::Preview => "preview",
            Action::Sync => "check_mail",
            Action::AddAccount => "add_account",
            Action::SignIn => "sign_in",
            Action::SelectAll => "select_all",
            Action::MarkAllRead => "mark_all_read",
            Action::Spam => "spam",
            Action::NotSpam => "not_spam",
            Action::Unsubscribe => "unsubscribe",
            Action::StopWaiting => "stop_waiting",
            Action::AccountSettings => "account_settings",
            Action::RemoveAccount => "remove_account",
            Action::PgpKeys => "pgp_keys",
            Action::OpenText => "open_text",
            Action::MakeKey => "make_pgp_key",
            Action::ExportKey => "export_pgp_key",
            Action::BackupKey => "back_up_pgp_key",
            Action::ImportKey => "import_pgp_key",
            Action::Encrypt => "encrypt",
            Action::SignOnly => "sign",
            Action::LookupKeys => "look_up_keys",
            Action::FixSpelling => "fix_spelling",
            Action::CheckSpelling => "check_spelling",
            Action::SelectText => "select_text",
            Action::CopyText => "copy_text",
            Action::Rewrap => "rewrap",
            Action::Maximise => "maximise",
            Action::WritingPalette => "palette_writing",
        }
    }

    /// What people see in the palette and help.
    pub fn label(self) -> &'static str {
        match self {
            Action::Quit => "Quit",
            Action::Help => "Show keys",
            Action::About => "About",
            Action::Palette | Action::WritingPalette => "Command palette",
            Action::NextTheme => "Next theme",
            Action::NextIcons => "Next icon set",
            Action::NextDepth => "Next colour depth",
            Action::ToggleSidebar => "Show or hide folders",
            Action::ToggleThreads => "Flat or threaded",
            Action::Undo => "Undo",
            Action::New => "New message",
            Action::Reply => "Reply",
            Action::ReplyAll => "Reply all",
            Action::Forward => "Forward",
            Action::Archive => "Archive",
            Action::Delete => "Delete",
            Action::Move => "Move to folder…",
            Action::Labels => "Labels…",
            Action::Star => "Star",
            Action::ToggleRead => "Read or unread",
            Action::OpenHtml => "Open HTML in browser",
            Action::ToggleHtml => "Show mail as text or HTML",
            Action::FullHeader => "Full header or short",
            Action::AllHeaders => "All headers, as sent…",
            Action::SearchServer => "Search the server too",
            Action::NewFolder => "New folder…",
            Action::RenameFolder => "Rename this folder…",
            Action::DeleteFolder => "Delete this folder…",
            Action::ToggleMute => "Mute or unmute this folder",
            Action::EmptyTrash => "Empty Trash…",
            Action::EmptySpam => "Empty Spam…",
            Action::PlainText => "Plain text only, or with HTML",
            Action::HtmlDefault => "New mail: plain text only, or with HTML",
            Action::LoadPictures => "Load pictures from the web",
            Action::Send => "Send",
            Action::SaveDraft => "Save draft",
            Action::Attach => "Attach a file…",
            Action::Preview => "Preview Markdown",
            Action::Sync => "Check for new mail",
            Action::AddAccount => "Add account…",
            Action::SignIn => "Sign in again…",
            Action::SelectAll => "Select all here",
            Action::MarkAllRead => "Mark all as read here",
            Action::Spam => "Move to Spam",
            Action::NotSpam => "Not spam: back to the Inbox",
            Action::Unsubscribe => "Unsubscribe from this list…",
            Action::StopWaiting => "Stop waiting for an answer",
            Action::AccountSettings => "Account settings…",
            Action::RemoveAccount => "Remove this account…",
            Action::PgpKeys => "PGP keys…",
            Action::OpenText => "Open the text in another app",
            Action::MakeKey => "Make a PGP key",
            Action::ExportKey => "Export my PGP key",
            Action::BackupKey => "Back up my PGP key…",
            Action::ImportKey => "Import a PGP key…",
            Action::Encrypt => "Encrypt",
            Action::SignOnly => "Sign this message",
            Action::LookupKeys => "Look up keys",
            Action::FixSpelling => "Fix spelling…",
            Action::CheckSpelling => "Check spelling as you write",
            Action::SelectText => "Select text",
            Action::CopyText => "Copy what's selected",
            Action::Rewrap => "Re-wrap the paragraph",
            Action::Maximise => "Maximise or restore",
        }
    }

    pub fn scope(self) -> Scope {
        match self {
            Action::Quit
            | Action::Help
            | Action::About
            | Action::NextTheme
            | Action::NextIcons
            | Action::NextDepth
            | Action::CheckSpelling => Scope::Global,
            Action::Send
            | Action::SaveDraft
            | Action::Attach
            | Action::Preview
            | Action::Encrypt
            | Action::PlainText
            | Action::SignOnly
            | Action::LookupKeys
            | Action::FixSpelling
            | Action::Rewrap
            | Action::WritingPalette => Scope::Compose,
            Action::SelectText | Action::CopyText | Action::Maximise => Scope::Text,
            _ => Scope::Main,
        }
    }

    pub fn from_name(s: &str) -> Option<Action> {
        Action::ALL.into_iter().find(|a| a.name() == s)
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Key {
    pub code: KeyCode,
    pub mods: KeyModifiers,
}

impl Key {
    pub fn new(code: KeyCode, mods: KeyModifiers) -> Self {
        Key { code, mods }.normalized()
    }

    pub fn from_event(e: &KeyEvent) -> Self {
        Key::new(e.code, e.modifiers)
    }

    /// One spelling per key: letters lowercase with SHIFT as a modifier,
    /// BackTab as Shift+Tab, and no keypad/meta noise.
    fn normalized(mut self) -> Self {
        self.mods &= KeyModifiers::CONTROL | KeyModifiers::ALT | KeyModifiers::SHIFT;
        match self.code {
            KeyCode::Char(c) if c.is_ascii_uppercase() => {
                self.code = KeyCode::Char(c.to_ascii_lowercase());
                self.mods |= KeyModifiers::SHIFT;
            }
            KeyCode::BackTab => {
                self.code = KeyCode::Tab;
                self.mods |= KeyModifiers::SHIFT;
            }
            _ => {}
        }
        self
    }

    pub fn parse(s: &str) -> Result<Key, String> {
        let mut mods = KeyModifiers::empty();
        let parts: Vec<&str> = s.split('+').map(str::trim).collect();
        let (last, rest) = parts.split_last().ok_or_else(|| format!("empty key “{s}”"))?;
        for m in rest {
            match m.to_ascii_lowercase().as_str() {
                "ctrl" | "control" | "c" => mods |= KeyModifiers::CONTROL,
                "alt" | "opt" | "option" | "meta" | "m" => mods |= KeyModifiers::ALT,
                "shift" | "s" => mods |= KeyModifiers::SHIFT,
                other => return Err(format!("unknown modifier “{other}” in “{s}”")),
            }
        }
        let lower = last.to_ascii_lowercase();
        let code = match lower.as_str() {
            "enter" | "return" => KeyCode::Enter,
            "esc" | "escape" => KeyCode::Esc,
            "tab" => KeyCode::Tab,
            "space" => KeyCode::Char(' '),
            "backspace" => KeyCode::Backspace,
            "delete" | "del" => KeyCode::Delete,
            "insert" => KeyCode::Insert,
            "up" => KeyCode::Up,
            "down" => KeyCode::Down,
            "left" => KeyCode::Left,
            "right" => KeyCode::Right,
            "home" => KeyCode::Home,
            "end" => KeyCode::End,
            "pageup" | "pgup" => KeyCode::PageUp,
            "pagedown" | "pgdn" => KeyCode::PageDown,
            f if f.len() > 1 && f.starts_with('f') && f[1..].parse::<u8>().is_ok() => {
                KeyCode::F(f[1..].parse().unwrap_or(1))
            }
            _ => {
                let mut chars = last.chars();
                match (chars.next(), chars.next()) {
                    // "Ctrl+R" in a config file means ctrl+r; say shift+r for Shift.
                    (Some(c), None) => KeyCode::Char(c.to_ascii_lowercase()),
                    _ => return Err(format!("unknown key “{last}” in “{s}”")),
                }
            }
        };
        Ok(Key::new(code, mods))
    }

    pub fn display(&self) -> String {
        let mut out = String::new();
        if self.mods.contains(KeyModifiers::CONTROL) {
            out.push_str("Ctrl+");
        }
        if self.mods.contains(KeyModifiers::ALT) {
            out.push_str("Alt+");
        }
        if self.mods.contains(KeyModifiers::SHIFT) {
            out.push_str("Shift+");
        }
        let key = match self.code {
            KeyCode::Char(' ') => "Space".to_string(),
            KeyCode::Char(c) => c.to_ascii_uppercase().to_string(),
            KeyCode::Enter => "Enter".into(),
            KeyCode::Esc => "Esc".into(),
            KeyCode::Tab => "Tab".into(),
            KeyCode::Backspace => "Backspace".into(),
            KeyCode::Delete => "Delete".into(),
            KeyCode::F(n) => format!("F{n}"),
            KeyCode::Up => "↑".into(),
            KeyCode::Down => "↓".into(),
            KeyCode::Left => "←".into(),
            KeyCode::Right => "→".into(),
            KeyCode::Home => "Home".into(),
            KeyCode::End => "End".into(),
            KeyCode::PageUp => "PgUp".into(),
            KeyCode::PageDown => "PgDn".into(),
            other => format!("{other:?}"),
        };
        out.push_str(&key);
        out
    }
}

pub struct Keymap {
    binds: Vec<(Key, Action)>,
}

const DEFAULTS: &[(&str, Action)] = &[
    ("ctrl+q", Action::Quit),
    ("ctrl+c", Action::Quit),
    ("f1", Action::Help),
    ("ctrl+k", Action::Palette),
    ("f2", Action::NextTheme),
    ("f3", Action::NextIcons),
    ("f4", Action::NextDepth),
    ("ctrl+o", Action::ToggleSidebar),
    ("ctrl+t", Action::ToggleThreads),
    ("ctrl+z", Action::Undo),
    ("ctrl+n", Action::New),
    ("ctrl+r", Action::Reply),
    ("ctrl+shift+r", Action::ReplyAll),
    ("alt+r", Action::ReplyAll),
    ("ctrl+f", Action::Forward),
    ("ctrl+e", Action::Archive),
    ("ctrl+d", Action::Delete),
    ("delete", Action::Delete),
    ("ctrl+g", Action::Move),
    ("ctrl+l", Action::Labels),
    ("ctrl+s", Action::Star),
    ("ctrl+u", Action::ToggleRead),
    ("ctrl+a", Action::SelectAll),
    ("ctrl+w", Action::OpenHtml),
    ("ctrl+v", Action::ToggleHtml),
    ("ctrl+b", Action::FullHeader),
    ("ctrl+h", Action::AllHeaders),
    ("ctrl+t", Action::PlainText),
    // Some terminals keep Ctrl+Enter for themselves, or pass it on as Ctrl+J;
    // Ctrl+Y reaches every app. The first is the one the hints show.
    ("ctrl+y", Action::Send),
    ("ctrl+enter", Action::Send),
    // As in nano.
    ("ctrl+j", Action::Rewrap),
    ("ctrl+s", Action::SaveDraft),
    ("ctrl+o", Action::Attach),
    ("ctrl+p", Action::Preview),
    ("ctrl+l", Action::Encrypt),
    ("ctrl+g", Action::SignOnly),
    // Ctrl+K deletes to the end of the line there.
    ("ctrl+x", Action::WritingPalette),
    // As in nano. While writing, Ctrl+K cuts and Ctrl+U pastes: the
    // editor's own keys.
    ("alt+a", Action::SelectText),
    ("alt+6", Action::CopyText),
    ("f5", Action::Sync),
    // Alt types letters in some terminals; F6 reaches every app.
    ("f6", Action::Maximise),
    ("alt+m", Action::Maximise),
    ("f7", Action::FixSpelling),
];

#[derive(Clone, Debug, serde::Deserialize)]
#[serde(untagged)]
pub enum KeyList {
    One(String),
    Many(Vec<String>),
}

impl KeyList {
    /// One or many, as a list.
    pub fn list(&self) -> Vec<String> {
        match self {
            KeyList::One(s) => vec![s.clone()],
            KeyList::Many(v) => v.clone(),
        }
    }
}

impl Keymap {
    pub fn defaults() -> Self {
        let binds = DEFAULTS.iter().map(|(k, a)| (Key::parse(k).expect("default keys parse"), *a)).collect();
        Keymap { binds }
    }

    /// Apply `[keys]` from the config. Returns problems worth telling about.
    pub fn apply(&mut self, overrides: &HashMap<String, KeyList>) -> Vec<String> {
        let mut problems = Vec::new();
        let mut names: Vec<&String> = overrides.keys().collect();
        names.sort();
        for name in names {
            let Some(action) = Action::from_name(name) else {
                problems.push(format!("unknown action “{name}” in [keys]"));
                continue;
            };
            let specs: Vec<&str> = match &overrides[name] {
                KeyList::One(s) => vec![s.as_str()],
                KeyList::Many(v) => v.iter().map(String::as_str).collect(),
            };
            let mut keys = Vec::new();
            for s in specs {
                match Key::parse(s) {
                    Ok(k) => keys.push(k),
                    Err(e) => problems.push(e),
                }
            }
            self.binds.retain(|(_, a)| *a != action);
            for k in keys.into_iter().rev() {
                // An override wins over any default on the same key and scope.
                self.binds.retain(|(bk, ba)| !(*bk == k && overlaps(ba.scope(), action.scope())));
                self.binds.insert(0, (k, action));
            }
        }
        problems
    }

    pub fn lookup(&self, key: Key, in_compose: bool) -> Option<Action> {
        self.binds.iter().find_map(|(k, a)| {
            let ok = match a.scope() {
                Scope::Global | Scope::Text => true,
                Scope::Main => !in_compose,
                Scope::Compose => in_compose,
            };
            (ok && *k == key).then_some(*a)
        })
    }

    pub fn keys_for(&self, action: Action) -> Vec<Key> {
        self.binds.iter().filter(|(_, a)| *a == action).map(|(k, _)| *k).collect()
    }

    /// The first key for an action, ready to show, or "" if unbound.
    pub fn hint(&self, action: Action) -> String {
        self.keys_for(action).first().map(Key::display).unwrap_or_default()
    }
}

fn overlaps(a: Scope, b: Scope) -> bool {
    let everywhere = |s| matches!(s, Scope::Global | Scope::Text);
    a == b || everywhere(a) || everywhere(b)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_and_display() {
        let k = Key::parse("ctrl+shift+r").unwrap();
        assert_eq!(k.display(), "Ctrl+Shift+R");
        assert_eq!(Key::parse("Ctrl+R").unwrap(), Key::parse("ctrl+r").unwrap());
        assert_eq!(Key::parse("f2").unwrap().code, KeyCode::F(2));
        assert!(Key::parse("hyper+x").is_err());
    }

    #[test]
    fn uppercase_events_mean_shift() {
        let e = KeyEvent::new(KeyCode::Char('R'), KeyModifiers::CONTROL);
        assert_eq!(Key::from_event(&e), Key::parse("ctrl+shift+r").unwrap());
    }

    #[test]
    fn scopes_share_keys() {
        let km = Keymap::defaults();
        let ctrl_s = Key::parse("ctrl+s").unwrap();
        assert_eq!(km.lookup(ctrl_s, false), Some(Action::Star));
        assert_eq!(km.lookup(ctrl_s, true), Some(Action::SaveDraft));
    }

    #[test]
    fn overrides_replace() {
        let mut km = Keymap::defaults();
        let mut o = HashMap::new();
        o.insert("archive".to_string(), KeyList::Many(vec!["alt+e".into(), "ctrl+y".into()]));
        o.insert("nonsense".to_string(), KeyList::One("ctrl+x".into()));
        let problems = km.apply(&o);
        assert_eq!(problems.len(), 1);
        assert_eq!(km.lookup(Key::parse("ctrl+e").unwrap(), false), None);
        assert_eq!(km.lookup(Key::parse("ctrl+y").unwrap(), false), Some(Action::Archive));
        // Taking a key in the main window leaves it alone while writing.
        assert_eq!(km.lookup(Key::parse("ctrl+y").unwrap(), true), Some(Action::Send));
    }

    #[test]
    fn mail_sends_with_a_key_every_terminal_passes() {
        let km = Keymap::defaults();
        assert_eq!(km.hint(Action::Send), "Ctrl+Y");
        for k in ["ctrl+y", "ctrl+enter"] {
            assert_eq!(km.lookup(Key::parse(k).unwrap(), true), Some(Action::Send), "{k}");
        }
        assert_eq!(km.lookup(Key::parse("ctrl+j").unwrap(), true), Some(Action::Rewrap));
        // Ctrl+E still ends the line while writing, and archives outside it.
        assert_eq!(km.lookup(Key::parse("ctrl+e").unwrap(), true), None);
        assert_eq!(km.lookup(Key::parse("ctrl+e").unwrap(), false), Some(Action::Archive));
    }
}
