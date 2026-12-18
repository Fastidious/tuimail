//! Calendar invitations (iCalendar, RFC 5545): the first event in an .ics,
//! read well enough to say what, when, where and who.

use chrono::{DateTime, Datelike, Local, NaiveDate, NaiveDateTime, TimeZone, Utc, Weekday};

use crate::data::Addr;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum When {
    Day(NaiveDate),
    At(DateTime<Local>),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    /// You're invited (or it's been updated).
    Invitation,
    /// Called off.
    Cancelled,
    /// Someone's answer to an invitation of yours.
    Answer,
    /// Just an event, to keep.
    Event,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Invite {
    pub kind: Kind,
    pub summary: String,
    pub start: When,
    pub end: Option<When>,
    pub location: String,
    pub organizer: Option<Addr>,
    pub attendees: usize,
    /// "every week", "every 2 months"…
    pub repeats: Option<String>,
    /// For an answer: who, and what they said.
    pub answer: Option<(String, String)>,
    /// Given in another time zone than yours.
    pub elsewhere: bool,
}

/// One content line: NAME;PARAM=V:value.
struct Prop {
    name: String,
    params: Vec<(String, String)>,
    value: String,
}

impl Prop {
    fn param(&self, name: &str) -> Option<&str> {
        self.params.iter().find(|(k, _)| k.eq_ignore_ascii_case(name)).map(|(_, v)| v.as_str())
    }
}

/// Lines, unfolded (a line starting with a space or tab goes on the last).
fn lines(text: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for raw in text.split('\n') {
        let raw = raw.strip_suffix('\r').unwrap_or(raw);
        if let Some(rest) = raw.strip_prefix([' ', '\t'])
            && let Some(last) = out.last_mut()
        {
            last.push_str(rest);
        } else if !raw.is_empty() {
            out.push(raw.to_string());
        }
    }
    out
}

fn prop(line: &str) -> Option<Prop> {
    // The name and parameters end at the first ':' outside quotes.
    let mut quoted = false;
    let colon = line.char_indices().find(|&(_, c)| {
        if c == '"' {
            quoted = !quoted;
        }
        c == ':' && !quoted
    })?;
    let (head, value) = (&line[..colon.0], &line[colon.0 + 1..]);
    let mut parts = head.split(';');
    let name = parts.next()?.trim().to_ascii_uppercase();
    let params = parts
        .filter_map(|p| p.split_once('='))
        .map(|(k, v)| (k.trim().to_ascii_uppercase(), v.trim().trim_matches('"').to_string()))
        .collect();
    Some(Prop { name, params, value: value.to_string() })
}

/// TEXT values: \n, \, \; and \\ written out.
fn unescape(s: &str) -> String {
    let mut out = String::new();
    let mut chars = s.chars();
    while let Some(c) = chars.next() {
        if c != '\\' {
            out.push(c);
            continue;
        }
        match chars.next() {
            Some('n' | 'N') => out.push('\n'),
            Some(o) => out.push(o),
            None => {}
        }
    }
    out
}

/// A time zone the invitation describes itself (as Outlook's do).
#[derive(Default, Clone)]
struct Zone {
    id: String,
    /// (is daylight, local start, offset from, offset to, rule)
    parts: Vec<(bool, NaiveDateTime, i32, i32, Option<String>)>,
}

fn offset(s: &str) -> Option<i32> {
    let s = s.trim();
    let (sign, rest) = match s.as_bytes().first()? {
        b'+' => (1, &s[1..]),
        b'-' => (-1, &s[1..]),
        _ => (1, s),
    };
    let h: i32 = rest.get(0..2)?.parse().ok()?;
    let m: i32 = rest.get(2..4).unwrap_or("00").parse().ok()?;
    let sec: i32 = rest.get(4..6).unwrap_or("00").parse().ok()?;
    Some(sign * (h * 3600 + m * 60 + sec))
}

fn naive(value: &str) -> Option<NaiveDateTime> {
    let v = value.trim().trim_end_matches('Z');
    NaiveDateTime::parse_from_str(v, "%Y%m%dT%H%M%S").ok()
}

/// The day a yearly rule like BYMONTH=3;BYDAY=-1SU picks in a year.
fn rule_day(rule: &str, year: i32) -> Option<NaiveDate> {
    let mut month = None;
    let mut day = None;
    for kv in rule.split(';') {
        match kv.split_once('=') {
            Some(("BYMONTH", m)) => month = m.split(',').next()?.parse::<u32>().ok(),
            Some(("BYDAY", d)) => day = Some(d.split(',').next()?.to_string()),
            _ => {}
        }
    }
    let month = month?;
    let day = day?;
    // Like -1SU: a count and a weekday, all ASCII.
    if !day.is_ascii() {
        return None;
    }
    let (n, wd) = day.split_at(day.len().checked_sub(2)?);
    let n: i32 = if n.is_empty() { 1 } else { n.parse().ok()? };
    let wd = match wd {
        "MO" => Weekday::Mon,
        "TU" => Weekday::Tue,
        "WE" => Weekday::Wed,
        "TH" => Weekday::Thu,
        "FR" => Weekday::Fri,
        "SA" => Weekday::Sat,
        "SU" => Weekday::Sun,
        _ => return None,
    };
    if !(-5..=5).contains(&n) || n == 0 {
        return None;
    }
    if n > 0 {
        NaiveDate::from_weekday_of_month_opt(year, month, wd, n as u8)
    } else {
        // Counting back from the end of the month.
        let next = if month == 12 {
            NaiveDate::from_ymd_opt(year + 1, 1, 1)?
        } else {
            NaiveDate::from_ymd_opt(year, month + 1, 1)?
        };
        let mut d = next.pred_opt()?;
        while d.weekday() != wd {
            d = d.pred_opt()?;
        }
        d.checked_sub_days(chrono::Days::new(7 * (n.unsigned_abs() as u64 - 1)))
    }
}

impl Zone {
    /// The offset in force at a local time.
    fn offset_at(&self, at: NaiveDateTime) -> Option<i32> {
        let mut best: Option<(NaiveDateTime, i32)> = None;
        for (_, start, _, to, rule) in &self.parts {
            let mut times = Vec::new();
            match rule {
                Some(r) => {
                    for year in [at.year() - 1, at.year()] {
                        if let Some(d) = rule_day(r, year) {
                            times.push(d.and_time(start.time()));
                        }
                    }
                }
                None => times.push(*start),
            }
            for t in times.into_iter().filter(|t| *t <= at && *t >= *start) {
                if best.is_none_or(|(b, _)| t > b) {
                    best = Some((t, *to));
                }
            }
        }
        best.map(|(_, o)| o).or_else(|| self.parts.iter().find(|p| !p.0).map(|p| p.3))
    }
}

/// A DATE-TIME or DATE value in your time, and whether it was given in
/// another zone.
fn when(p: &Prop, zones: &[Zone]) -> Option<(When, bool)> {
    let v = p.value.trim();
    if p.param("VALUE").is_some_and(|x| x.eq_ignore_ascii_case("DATE")) || v.len() == 8 {
        return NaiveDate::parse_from_str(v, "%Y%m%d").ok().map(|d| (When::Day(d), false));
    }
    let t = naive(v)?;
    let mine = |utc: DateTime<Utc>| utc.with_timezone(&Local);
    if v.ends_with('Z') {
        let local = mine(Utc.from_utc_datetime(&t));
        let elsewhere = local.offset().local_minus_utc() != 0;
        return Some((When::At(local), elsewhere));
    }
    let Some(tzid) = p.param("TZID") else {
        // Floating: the same wall-clock time wherever you are.
        return Local.from_local_datetime(&t).earliest().map(|d| (When::At(d), false));
    };
    let utc = if let Ok(tz) = tzid.trim_start_matches('/').parse::<chrono_tz::Tz>() {
        tz.from_local_datetime(&t).earliest().map(|d| d.with_timezone(&Utc))
    } else {
        let off = zones.iter().find(|z| z.id == tzid).and_then(|z| z.offset_at(t))?;
        Some(Utc.from_utc_datetime(&(t - chrono::Duration::seconds(off as i64))))
    }?;
    let local = mine(utc);
    let elsewhere = local.naive_local() != t;
    Some((When::At(local), elsewhere))
}

/// "every week", from FREQ and INTERVAL.
fn repeats(rule: &str) -> Option<String> {
    let mut freq = None;
    let mut interval = 1u32;
    for kv in rule.split(';') {
        match kv.split_once('=') {
            Some(("FREQ", f)) => freq = Some(f.to_ascii_uppercase()),
            Some(("INTERVAL", n)) => interval = n.parse().unwrap_or(1),
            _ => {}
        }
    }
    let unit = match freq?.as_str() {
        "DAILY" => "day",
        "WEEKLY" => "week",
        "MONTHLY" => "month",
        "YEARLY" => "year",
        _ => return Some("repeats".into()),
    };
    Some(if interval <= 1 { format!("every {unit}") } else { format!("every {interval} {unit}s") })
}

fn person(p: &Prop) -> Addr {
    let addr = p.value.trim();
    let addr = addr.get(..7).filter(|s| s.eq_ignore_ascii_case("mailto:")).map(|_| &addr[7..]).unwrap_or(addr);
    Addr { name: p.param("CN").unwrap_or_default().to_string(), addr: addr.to_string() }
}

/// A STANDARD or DAYLIGHT part as it's read: daylight, start, offsets
/// from and to, and its rule.
type ZonePart = (bool, Option<NaiveDateTime>, i32, i32, Option<String>);

/// Read the first event of a calendar.
pub fn read(text: &str) -> Option<Invite> {
    let props: Vec<Prop> = lines(text).iter().filter_map(|l| prop(l)).collect();
    let mut method = String::new();
    let mut zones: Vec<Zone> = Vec::new();
    // First, the zones it describes.
    let mut zone: Option<Zone> = None;
    let mut part: Option<ZonePart> = None;
    for p in &props {
        match (p.name.as_str(), p.value.trim()) {
            ("METHOD", v) => method = v.to_ascii_uppercase(),
            ("BEGIN", "VTIMEZONE") => zone = Some(Zone::default()),
            ("END", "VTIMEZONE") => zones.extend(zone.take()),
            ("TZID", v) if part.is_none() => {
                if let Some(z) = zone.as_mut() {
                    z.id = v.to_string();
                }
            }
            ("BEGIN", c @ ("STANDARD" | "DAYLIGHT")) if zone.is_some() => {
                part = Some((c == "DAYLIGHT", None, 0, 0, None))
            }
            ("DTSTART", v) if part.is_some() => part.as_mut().unwrap().1 = naive(v),
            ("TZOFFSETFROM", v) if part.is_some() => part.as_mut().unwrap().2 = offset(v).unwrap_or(0),
            ("TZOFFSETTO", v) if part.is_some() => part.as_mut().unwrap().3 = offset(v).unwrap_or(0),
            ("RRULE", v) if part.is_some() => part.as_mut().unwrap().4 = Some(v.to_ascii_uppercase()),
            ("END", "STANDARD" | "DAYLIGHT") => {
                if let (Some((d, Some(start), from, to, rule)), Some(z)) = (part.take(), zone.as_mut()) {
                    z.parts.push((d, start, from, to, rule));
                }
            }
            _ => {}
        }
    }
    // Then the event.
    let start = props.iter().position(|p| p.name == "BEGIN" && p.value.trim().eq_ignore_ascii_case("VEVENT"))?;
    let end = props[start..].iter().position(|p| p.name == "END" && p.value.trim().eq_ignore_ascii_case("VEVENT"))?;
    let event = &props[start + 1..start + end];
    let get = |name: &str| event.iter().find(|p| p.name == name);
    let (start, elsewhere) = get("DTSTART").and_then(|p| when(p, &zones))?;
    let end = get("DTEND").and_then(|p| when(p, &zones)).map(|(w, _)| w);
    let cancelled =
        method == "CANCEL" || get("STATUS").is_some_and(|p| p.value.trim().eq_ignore_ascii_case("CANCELLED"));
    let kind = match method.as_str() {
        _ if cancelled => Kind::Cancelled,
        "REQUEST" => Kind::Invitation,
        "REPLY" => Kind::Answer,
        _ => Kind::Event,
    };
    let attendees: Vec<&Prop> = event.iter().filter(|p| p.name == "ATTENDEE").collect();
    let answer = (kind == Kind::Answer).then(|| attendees.first()).flatten().map(|a| {
        let who = person(a);
        let name = if who.name.is_empty() { who.addr } else { who.name };
        let said = match a.param("PARTSTAT").unwrap_or_default().to_ascii_uppercase().as_str() {
            "ACCEPTED" => "accepted",
            "DECLINED" => "declined",
            "TENTATIVE" => "said maybe",
            _ => "answered",
        };
        (name, said.to_string())
    });
    Some(Invite {
        kind,
        summary: get("SUMMARY").map(|p| unescape(&p.value).trim().to_string()).unwrap_or_default(),
        start,
        end,
        location: get("LOCATION").map(|p| unescape(&p.value).trim().to_string()).unwrap_or_default(),
        organizer: get("ORGANIZER").map(person),
        attendees: attendees.len(),
        repeats: get("RRULE").and_then(|p| repeats(&p.value)),
        answer,
        elsewhere,
    })
}

impl Invite {
    /// When it is, in words: "Thursday 7 January 2027 · 10:00–11:00".
    pub fn when_text(&self) -> String {
        match (&self.start, &self.end) {
            (When::Day(d), end) => {
                // DTEND of a day event is the day after its last.
                let last = match end {
                    Some(When::Day(e)) => e.pred_opt().filter(|l| l > d),
                    _ => None,
                };
                match last {
                    Some(l) if l.month() == d.month() && l.year() == d.year() => {
                        format!("{}–{} {} · all day", d.format("%-d"), l.format("%-d"), d.format("%B %Y"))
                    }
                    Some(l) => format!("{} – {} · all day", d.format("%-d %B"), l.format("%-d %B %Y")),
                    None => format!("{} · all day", d.format("%A %-d %B %Y")),
                }
            }
            (When::At(s), end) => {
                let day = s.format("%A %-d %B %Y");
                let from = s.format("%H:%M");
                let mut text = match end {
                    Some(When::At(e)) if e.date_naive() == s.date_naive() => {
                        format!("{day} · {from}–{}", e.format("%H:%M"))
                    }
                    Some(When::At(e)) => format!("{day} {from} – {}", e.format("%A %-d %B %H:%M")),
                    _ => format!("{day} · {from}"),
                };
                if self.elsewhere {
                    text.push_str(" your time");
                }
                text
            }
        }
    }

    /// The heading the reader gives it.
    pub fn heading(&self) -> String {
        match (self.kind, &self.answer) {
            (Kind::Cancelled, _) => "Cancelled".into(),
            (Kind::Answer, Some((who, said))) => format!("{who} {said}"),
            (Kind::Answer, None) => "An answer".into(),
            (Kind::Invitation, _) => "Invitation".into(),
            (Kind::Event, _) => "Event".into(),
        }
    }
}

/// The demo mailbox's invitation: a week from now, at ten.
pub fn demo_text(now: DateTime<Local>) -> String {
    let day = (now + chrono::Duration::days(7)).format("%Y%m%d");
    format!(
        "BEGIN:VCALENDAR\r\nMETHOD:REQUEST\r\nBEGIN:VEVENT\r\nDTSTART:{day}T100000\r\nDTEND:{day}T110000\r\n\
         SUMMARY:Q1 plan review\r\nLOCATION:Room 4.12 · Harbourworks\r\n\
         ORGANIZER;CN=Priya Raman:mailto:priya@harbourworks.example\r\n\
         ATTENDEE;CN=Jonas Weber:mailto:jonas@harbourworks.example\r\nATTENDEE;CN=You:mailto:you@outlook.example\r\n\
         RRULE:FREQ=WEEKLY;INTERVAL=2;COUNT=4\r\nEND:VEVENT\r\nEND:VCALENDAR\r\n"
    )
}

/// Where an invitation is, for the message being read.
pub enum State {
    Fetching,
    /// The invitation, and which attachment it came in.
    Ready(Box<Invite>, usize),
    Failed,
}

impl crate::app::App {
    /// The invitation in a message, if it has one: its attachment's index.
    fn calendar_part(&self, id: usize) -> Option<usize> {
        let m = &self.store.messages[id];
        m.attachments.iter().position(|a| is_calendar(&a.name, &a.mime))
    }

    /// Each tick: read the invitation in the message being read.
    pub fn service_invites(&mut self) {
        let Some(id) = self.sel else { return };
        if self.invites.contains_key(&id) {
            return;
        }
        let Some(i) = self.calendar_part(id) else { return };
        let m = &self.store.messages[id];
        if m.key == 0 {
            let state = match read(&demo_text(self.store.now)) {
                Some(inv) => State::Ready(Box::new(inv), i),
                None => State::Failed,
            };
            self.invites.insert(id, state);
            return;
        }
        let (Some(live), Some(dir), Some(section)) =
            (self.live.as_ref(), crate::cache::dir(), m.attachments[i].section.clone())
        else {
            return;
        };
        let dest = dir.join("attachments").join(m.key.to_string()).join(format!("{section}-invite.ics"));
        // Fetched before: read it again from there.
        if let Ok(text) = std::fs::read_to_string(&dest) {
            let state = read(&text).map(|inv| State::Ready(Box::new(inv), i)).unwrap_or(State::Failed);
            self.invites.insert(id, state);
            return;
        }
        live.send(
            m.account,
            crate::sync::Op::Attachment { key: m.key, section, dest, purpose: crate::sync::Purpose::Invite },
        );
        self.invites.insert(id, State::Fetching);
    }

    pub fn on_invite(&mut self, key: i64, result: Result<std::path::PathBuf, String>) {
        let Some(&id) = self.live.as_ref().and_then(|l| l.index.get(&key)) else { return };
        let Some(i) = self.calendar_part(id) else { return };
        let state = result
            .ok()
            .and_then(|p| std::fs::read(p).ok())
            .and_then(|b| read(&String::from_utf8_lossy(&b)))
            .map(|inv| State::Ready(Box::new(inv), i))
            .unwrap_or(State::Failed);
        self.invites.insert(id, state);
    }
}

/// Whether an attachment is a calendar.
pub fn is_calendar(name: &str, mime: &str) -> bool {
    let m = mime.to_ascii_lowercase();
    m == "text/calendar" || m == "application/ics" || name.to_ascii_lowercase().ends_with(".ics")
}

#[cfg(test)]
mod tests {
    use super::*;

    const OUTLOOK: &str = "BEGIN:VCALENDAR\r\nMETHOD:REQUEST\r\nPRODID:Microsoft Exchange Server 2010\r\nVERSION:2.0\r\n\
BEGIN:VTIMEZONE\r\nTZID:W. Europe Standard Time\r\nBEGIN:STANDARD\r\nDTSTART:16010101T030000\r\nTZOFFSETFROM:+0200\r\n\
TZOFFSETTO:+0100\r\nRRULE:FREQ=YEARLY;INTERVAL=1;BYDAY=-1SU;BYMONTH=10\r\nEND:STANDARD\r\nBEGIN:DAYLIGHT\r\n\
DTSTART:16010101T020000\r\nTZOFFSETFROM:+0100\r\nTZOFFSETTO:+0200\r\nRRULE:FREQ=YEARLY;INTERVAL=1;BYDAY=-1SU;BYMONTH=3\r\n\
END:DAYLIGHT\r\nEND:VTIMEZONE\r\nBEGIN:VEVENT\r\nORGANIZER;CN=Priya Raman:mailto:priya@harbourworks.example\r\n\
ATTENDEE;ROLE=REQ-PARTICIPANT;PARTSTAT=NEEDS-ACTION;RSVP=TRUE;CN=Jonas Weber:mailto:jonas@harbourworks.example\r\n\
ATTENDEE;ROLE=REQ-PARTICIPANT;PARTSTAT=NEEDS-ACTION;RSVP=TRUE;CN=You:mailto:you@outlook.example\r\n\
SUMMARY;LANGUAGE=en-GB:Q1 plan review\\, with the freeze window\r\nDTSTART;TZID=W. Europe Standard Time:20270107T100000\r\n\
DTEND;TZID=W. Europe Standard Time:20270107T110000\r\nLOCATION;LANGUAGE=en-GB:Room 4.12 / Teams\r\n\
RRULE:FREQ=WEEKLY;COUNT=4;INTERVAL=2;BYDAY=TH\r\nUID:abc\r\nEND:VEVENT\r\nEND:VCALENDAR\r\n";

    #[test]
    fn outlook_invitations_with_their_own_time_zone() {
        let i = read(OUTLOOK).unwrap();
        assert_eq!(i.kind, Kind::Invitation);
        assert_eq!(i.summary, "Q1 plan review, with the freeze window");
        assert_eq!(i.location, "Room 4.12 / Teams");
        assert_eq!(i.organizer.as_ref().unwrap().name, "Priya Raman");
        assert_eq!(i.attendees, 2);
        assert_eq!(i.repeats.as_deref(), Some("every 2 weeks"));
        // 10:00 in Central Europe in January is 09:00 UTC.
        let When::At(s) = i.start else { panic!() };
        assert_eq!(s.with_timezone(&Utc).format("%Y-%m-%d %H:%M").to_string(), "2027-01-07 09:00");
        // And in July, summer time: 08:00 UTC.
        let summer =
            OUTLOOK.replace("20270107T100000", "20270708T100000").replace("20270107T110000", "20270708T110000");
        let When::At(s) = read(&summer).unwrap().start else { panic!() };
        assert_eq!(s.with_timezone(&Utc).format("%H:%M").to_string(), "08:00");
    }

    #[test]
    fn google_zones_days_answers_and_cancellations() {
        let g = "BEGIN:VCALENDAR\nMETHOD:REQUEST\nBEGIN:VEVENT\nDTSTART;TZID=America/New_York:20270310T090000\n\
DTEND;TZID=America/New_York:20270310T093000\nSUMMARY:Standup\nORGANIZER;CN=\"Ada, L\":mailto:ada@example.com\nEND:VEVENT\nEND:VCALENDAR\n";
        let i = read(g).unwrap();
        let When::At(s) = i.start else { panic!() };
        assert_eq!(s.with_timezone(&Utc).format("%H:%M").to_string(), "14:00");
        assert_eq!(i.organizer.unwrap().name, "Ada, L");

        let day = "BEGIN:VCALENDAR\nBEGIN:VEVENT\nDTSTART;VALUE=DATE:20270412\nDTEND;VALUE=DATE:20270415\nSUMMARY:Off\n \
sick\nEND:VEVENT\nEND:VCALENDAR";
        let i = read(day).unwrap();
        assert_eq!(i.kind, Kind::Event);
        assert_eq!(i.summary, "Offsick", "folded lines join");
        assert_eq!(i.when_text(), "12–14 April 2027 · all day");

        let reply = "BEGIN:VCALENDAR\nMETHOD:REPLY\nBEGIN:VEVENT\nDTSTART:20270107T090000Z\n\
ATTENDEE;PARTSTAT=ACCEPTED;CN=Jonas:mailto:j@x.example\nSUMMARY:Q1\nEND:VEVENT\nEND:VCALENDAR";
        let i = read(reply).unwrap();
        assert_eq!(i.heading(), "Jonas accepted");

        let cancel = reply.replace("REPLY", "CANCEL");
        assert_eq!(read(&cancel).unwrap().heading(), "Cancelled");
        assert!(read("not a calendar").is_none());
        assert!(read("BEGIN:VEVENT\nSUMMARY:no start\nEND:VEVENT").is_none());
    }

    #[test]
    fn rules_pick_their_days() {
        assert_eq!(rule_day("FREQ=YEARLY;BYDAY=-1SU;BYMONTH=10", 2026), NaiveDate::from_ymd_opt(2026, 10, 25));
        assert_eq!(rule_day("FREQ=YEARLY;BYDAY=2SU;BYMONTH=3", 2027), NaiveDate::from_ymd_opt(2027, 3, 14));
        assert_eq!(offset("-0500"), Some(-5 * 3600));
        assert_eq!(offset("+0530"), Some(5 * 3600 + 30 * 60));
    }
}
