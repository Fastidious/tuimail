//! Search across all mail: free words plus from:, to:, subject:, in:,
//! account:, has:attachment and is:unread / is:read / is:starred.

use std::collections::HashSet;

use crate::data::{Message, Role, Store};

#[derive(Clone, Debug)]
enum Term {
    Text(String),
    From(String),
    To(String),
    Subject(String),
    In(String),
    Account(String),
    HasAttachment,
    Unread,
    Read,
    Starred,
}

#[derive(Clone, Debug)]
pub struct Query {
    terms: Vec<Term>,
}

fn tokens(s: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut quoted = false;
    for c in s.chars() {
        match c {
            '"' => quoted = !quoted,
            c if c.is_whitespace() && !quoted => {
                if !cur.is_empty() {
                    out.push(std::mem::take(&mut cur));
                }
            }
            c => cur.push(c),
        }
    }
    if !cur.is_empty() {
        out.push(cur);
    }
    out
}

pub fn parse(s: &str) -> Query {
    let terms = tokens(s)
        .into_iter()
        .map(|t| {
            let lower = t.to_lowercase();
            match lower.split_once(':') {
                Some(("from", v)) if !v.is_empty() => Term::From(v.into()),
                Some(("to", v)) if !v.is_empty() => Term::To(v.into()),
                Some(("subject", v)) if !v.is_empty() => Term::Subject(v.into()),
                Some(("in", v)) if !v.is_empty() => Term::In(v.into()),
                Some(("account", v)) if !v.is_empty() => Term::Account(v.into()),
                Some(("has", "attachment" | "attachments" | "file" | "files")) => Term::HasAttachment,
                Some(("is", "unread")) => Term::Unread,
                Some(("is", "read")) => Term::Read,
                Some(("is", "starred" | "star" | "flagged")) => Term::Starred,
                _ => Term::Text(lower),
            }
        })
        .collect();
    Query { terms }
}

fn has(s: &str, needle: &str) -> bool {
    s.to_lowercase().contains(needle)
}

fn role_name(r: Role) -> &'static str {
    match r {
        Role::Inbox => "inbox",
        Role::Drafts => "drafts",
        Role::Sent => "sent",
        Role::Archive => "archive",
        Role::Spam => "spam",
        Role::Trash => "trash",
        _ => "",
    }
}

impl Query {
    /// The free words, for the full-text index.
    pub fn words(&self) -> Vec<String> {
        self.terms.iter().filter_map(|t| if let Term::Text(w) = t { Some(w.clone()) } else { None }).collect()
    }

    /// Whether it names a folder: only then are Trash and Spam looked in.
    pub fn says_where(&self) -> bool {
        self.terms.iter().any(|t| matches!(t, Term::In(_)))
    }

    /// Whether mail in the account of this name can match.
    pub fn in_account(&self, name: &str) -> bool {
        self.terms.iter().all(|t| if let Term::Account(w) = t { has(name, w) } else { true })
    }

    pub fn matches(&self, st: &Store, m: &Message) -> bool {
        self.matches_with(st, m, None)
    }

    /// `fts` holds cache keys whose text (bodies we haven't loaded
    /// included) has every free word.
    pub fn matches_with(&self, st: &Store, m: &Message, fts: Option<&HashSet<i64>>) -> bool {
        if m.deleted || self.terms.is_empty() {
            return false;
        }
        if !self.says_where() && matches!(m.folder, Role::Trash | Role::Spam) {
            return false;
        }
        let indexed = fts.is_some_and(|f| m.key != 0 && f.contains(&m.key));
        self.terms.iter().all(|t| match t {
            Term::Text(w) => {
                indexed
                    || has(&m.subject, w)
                    || has(&m.from.name, w)
                    || has(&m.from.addr, w)
                    || has(&m.body, w)
                    || has(&m.preview, w)
                    || m.to.iter().any(|a| has(&a.name, w) || has(&a.addr, w))
                    || m.attachments.iter().any(|a| has(&a.name, w))
            }
            Term::From(w) => has(&m.from.name, w) || has(&m.from.addr, w),
            Term::To(w) => m.to.iter().chain(&m.cc).any(|a| has(&a.name, w) || has(&a.addr, w)),
            Term::Subject(w) => has(&m.subject, w),
            Term::In(w) => {
                w == "all"
                    || role_name(m.folder).starts_with(w.as_str())
                    || (w == "allmail" || w == "all-mail") && m.folder == Role::Archive
                    || m.labels.iter().any(|l| l.to_lowercase() == *w)
            }
            Term::Account(w) => has(&st.accounts[m.account].name, w),
            Term::HasAttachment => !m.attachments.is_empty(),
            Term::Unread => m.unread,
            Term::Read => !m.unread,
            Term::Starred => m.flagged,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn operators() {
        let st = Store::demo();
        let count = |q: &str| st.messages.iter().filter(|m| parse(q).matches(&st, m)).count();
        assert!(count("from:priya") >= 2);
        assert_eq!(count("from:priya has:attachment"), 2, "the plan, and the invitation");
        assert!(count("porto") >= 3);
        assert_eq!(count("congratulations"), 0, "spam is out of scope by default");
        assert_eq!(count("congratulations in:spam"), 1);
        assert!(count("\"good bread\"") >= 1);
    }
}
