//! Search across all mail: free words plus from:, to:, subject:, in:,
//! account:, before:, after:, on:, has:attachment and is:unread / is:read /
//! is:starred.

use std::collections::HashSet;

use chrono::{Months, NaiveDate};

use crate::data::{Message, Role, Store};

#[derive(Clone, Debug)]
enum Term {
    Text(String),
    From(String),
    To(String),
    Subject(String),
    In(String),
    Account(String),
    /// From the first day up to the second, which isn't in it.
    Dated(NaiveDate, NaiveDate),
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

/// A year, a month or a day (2014, 2014-10, 2014-10-05, or with slashes):
/// its first day, and the first one after it.
fn period(s: &str) -> Option<(NaiveDate, NaiveDate)> {
    let parts: Vec<&str> = s.split(['-', '/']).collect();
    let number = |i: usize, len: std::ops::RangeInclusive<usize>| -> Option<u32> {
        let p = parts.get(i)?;
        (len.contains(&p.len()) && p.bytes().all(|b| b.is_ascii_digit())).then(|| p.parse().ok())?
    };
    let year = number(0, 4..=4)? as i32;
    let month = if parts.len() > 1 { number(1, 1..=2)? } else { 1 };
    let day = if parts.len() > 2 { number(2, 1..=2)? } else { 1 };
    let first = NaiveDate::from_ymd_opt(year, month, day)?;
    let next = match parts.len() {
        1 => first.checked_add_months(Months::new(12)),
        2 => first.checked_add_months(Months::new(1)),
        3 => first.succ_opt(),
        _ => None,
    };
    Some((first, next?))
}

/// What before:, after: and on: ask for. after: has the date itself in it,
/// as in Gmail, so that after:2014-10 before:2014-12 is two whole months.
fn dated(lower: &str) -> Option<Term> {
    let (op, when) = lower.split_once(':')?;
    let (first, next) = period(when)?;
    match op {
        "before" => Some(Term::Dated(NaiveDate::MIN, first)),
        "after" => Some(Term::Dated(first, NaiveDate::MAX)),
        "on" => Some(Term::Dated(first, next)),
        _ => None,
    }
}

pub fn parse(s: &str) -> Query {
    let terms = tokens(s)
        .into_iter()
        .map(|t| {
            let lower = t.to_lowercase();
            if let Some(d) = dated(&lower) {
                return d;
            }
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

    /// A date that can't be read, as in before:october; it's looked for as
    /// a word.
    pub fn odd_date(&self) -> bool {
        let odd = |w: &String| ["before:", "after:", "on:"].iter().any(|op| w.starts_with(op));
        self.terms.iter().any(|t| matches!(t, Term::Text(w) if odd(w)))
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
            Term::Dated(first, end) => (*first..*end).contains(&m.date.date_naive()),
            Term::HasAttachment => !m.attachments.is_empty(),
            Term::Unread => m.unread,
            Term::Read => !m.unread,
            Term::Starred => m.flagged,
        })
    }
}

#[cfg(test)]
mod tests {
    use chrono::{Local, TimeZone};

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

    #[test]
    fn dates() {
        let day = |y, m, d| NaiveDate::from_ymd_opt(y, m, d).unwrap();
        assert_eq!(period("2014"), Some((day(2014, 1, 1), day(2015, 1, 1))));
        assert_eq!(period("2014-12"), Some((day(2014, 12, 1), day(2015, 1, 1))));
        assert_eq!(period("2016/2/29"), Some((day(2016, 2, 29), day(2016, 3, 1))));
        for odd in ["", "14", "201", "20145", "2014-", "2014-13", "2015-02-29", "2014-10-05-1", "+201", "october"] {
            assert_eq!(period(odd), None, "{odd}");
        }

        let mut st = Store::demo();
        st.messages.truncate(5);
        let at = |d: NaiveDate, h, m, s| Local.from_local_datetime(&d.and_hms_opt(h, m, s).unwrap()).unwrap();
        let when = [
            at(day(2014, 9, 30), 23, 59, 59),
            at(day(2014, 10, 1), 0, 0, 0),
            at(day(2014, 10, 31), 23, 59, 59),
            at(day(2014, 11, 1), 0, 0, 0),
            at(day(2015, 1, 1), 12, 0, 0),
        ];
        for (m, d) in st.messages.iter_mut().zip(when) {
            (m.date, m.folder, m.deleted) = (d, Role::Inbox, false);
        }
        let found = |q: &str| -> Vec<usize> {
            let q = parse(q);
            (0..5).filter(|&i| q.matches(&st, &st.messages[i])).collect()
        };
        assert_eq!(found("on:2014-10"), [1, 2]);
        assert_eq!(found("On:2014/10/31"), [2]);
        assert_eq!(found("on:2014"), [0, 1, 2, 3]);
        assert_eq!(found("before:2014-10"), [0]);
        assert_eq!(found("after:2014-10-31"), [2, 3, 4], "the day itself is in it");
        assert_eq!(found("after:2014-10 before:2014-11"), [1, 2]);
        assert!(found("before:2014 after:2015").is_empty());

        // Only words are for the index and the server.
        let q = parse("on:2014-10 kiln");
        assert_eq!((q.words(), q.odd_date()), (vec!["kiln".to_string()], false));
        // What isn't a date is still a word.
        let q = parse("before:october");
        assert_eq!((q.words(), q.odd_date()), (vec!["before:october".to_string()], true));
    }
}
