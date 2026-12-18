//! `read_changes`: turning history rows, comments and time entries into dated events,
//! and laying them out as compact text, grouped, paged and inside a byte budget.

use chrono::{DateTime, Days, FixedOffset, Local, NaiveDate, NaiveDateTime, NaiveTime, TimeZone};
use serde_json::Value;

/// The card an event is about.
#[derive(Debug, Clone, PartialEq)]
pub struct CardRef {
    pub id: i64,
    pub kind: String,
    pub name: String,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Event {
    pub at: DateTime<FixedOffset>,
    pub who: String,
    pub card: Option<CardRef>,
    pub text: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Group {
    Person,
    Card,
}

const ACCEPTED: &str =
    "a date (2025-03-01) or a date and time (2025-03-01T09:00, local time unless it has an offset)";

/// An instant from `YYYY-MM-DD` (start of that day, or its end for `end_of_day`),
/// `YYYY-MM-DD[T ]HH:MM[:SS]` in the machine's local time zone, or RFC 3339 with an offset.
pub fn parse_moment(input: &str, end_of_day: bool) -> Result<DateTime<FixedOffset>, String> {
    let text = input.trim();
    let bad = || format!("\"{input}\" is not {ACCEPTED}");
    if let Ok(at) = DateTime::parse_from_rfc3339(text) {
        return Ok(at);
    }
    let naive = if let Ok(day) = NaiveDate::parse_from_str(text, "%Y-%m-%d") {
        let time = if end_of_day {
            NaiveTime::from_hms_opt(23, 59, 59)
        } else {
            NaiveTime::from_hms_opt(0, 0, 0)
        };
        day.and_time(time.ok_or_else(bad)?)
    } else {
        let flat = text.replacen('T', " ", 1);
        NaiveDateTime::parse_from_str(&flat, "%Y-%m-%d %H:%M:%S")
            .or_else(|_| NaiveDateTime::parse_from_str(&flat, "%Y-%m-%d %H:%M"))
            .map_err(|_| bad())?
    };
    Local
        .from_local_datetime(&naive)
        .earliest()
        .map(|d| d.fixed_offset())
        .ok_or_else(bad)
}

/// The date a server-side `where` can use for a bound: a day wider than asked, since the
/// server's day and the caller's may differ; the exact bound is applied to the rows.
pub fn server_day(at: DateTime<FixedOffset>, later: bool) -> String {
    let day = at.date_naive();
    let day = if later {
        day.checked_add_days(Days::new(1))
    } else {
        day.checked_sub_days(Days::new(1))
    };
    day.unwrap_or(at.date_naive())
        .format("%Y-%m-%d")
        .to_string()
}

fn when(value: &Value) -> Option<DateTime<FixedOffset>> {
    let text = value.as_str()?;
    DateTime::parse_from_rfc3339(text).ok().or_else(|| {
        // A date without an offset is local time.
        let naive = NaiveDateTime::parse_from_str(text, "%Y-%m-%dT%H:%M:%S")
            .or_else(|_| NaiveDateTime::parse_from_str(text, "%Y-%m-%dT%H:%M:%S%.f"))
            .ok()?;
        Local
            .from_local_datetime(&naive)
            .earliest()
            .map(|d| d.fixed_offset())
    })
}

fn one_line(text: &str, max: usize) -> String {
    let flat = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if flat.chars().count() <= max {
        flat
    } else {
        let cut: String = flat.chars().take(max).collect();
        format!("{}…", cut.trim_end())
    }
}

/// Fields Targetprocess flags on nearly every change; not worth a line.
const NOISE: [&str; 8] = [
    "EntityState",
    "LastEditor",
    "LastCommentDate",
    "LastCommentedUser",
    "ModifyDate",
    "CreateDate",
    "CreateDateOffset",
    "EntityType",
];

fn shown_value(value: &Value) -> Option<String> {
    match value {
        Value::String(s) if !s.is_empty() => Some(one_line(s, 40)),
        Value::Number(n) => Some(n.to_string()),
        Value::Bool(b) => Some(b.to_string()),
        _ => None,
    }
}

/// An event from a `history_entry`-shaped row (`{date, modification, by, changed, values}`);
/// `None` when nothing worth reporting changed. `card` is the row's source card.
pub fn history_event(entry: &Value, card: CardRef) -> Option<Event> {
    let at = when(&entry["date"])?;
    let who = entry["by"]["name"]
        .as_str()
        .unwrap_or("someone")
        .to_string();
    let state = entry["values"]["EntityState"].as_str();
    let mut parts: Vec<String> = Vec::new();
    if entry["modification"] == "Add" {
        parts.push(match state {
            Some(s) => format!("created, state {s}"),
            None => "created".to_string(),
        });
    } else {
        let changed: Vec<&str> = entry["changed"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .collect();
        if changed.contains(&"EntityState") {
            parts.push(match state {
                Some(s) => format!("state → {s}"),
                None => "state changed".to_string(),
            });
        }
        let others: Vec<String> = changed
            .iter()
            .filter(|c| !NOISE.contains(c))
            .map(|c| match entry["values"].get(*c).and_then(shown_value) {
                Some(v) => format!("{c} → {v}"),
                None => (*c).to_string(),
            })
            .collect();
        if !others.is_empty() {
            let more = others.len().saturating_sub(5);
            let mut line = others[..others.len() - more].join(", ");
            if more > 0 {
                line.push_str(&format!(", +{more} more"));
            }
            parts.push(line);
        }
    }
    if parts.is_empty() {
        return None;
    }
    Some(Event {
        at,
        who,
        card: Some(card),
        text: parts.join("; "),
    })
}

fn card_of(general: &Value) -> Option<CardRef> {
    Some(CardRef {
        id: general["Id"].as_i64()?,
        kind: general["EntityType"]["Name"]
            .as_str()
            .unwrap_or("Card")
            .to_string(),
        name: general["Name"].as_str().unwrap_or_default().to_string(),
    })
}

/// A new comment: `plain` is its text without markup.
pub fn comment_event(raw: &Value, author: String, plain: &str) -> Option<Event> {
    Some(Event {
        at: when(&raw["CreateDate"])?,
        who: author,
        card: card_of(&raw["General"]),
        text: format!("commented: {}", one_line(plain, 120)),
    })
}

/// Time logged (`Time`, by the moment it was logged).
pub fn time_event(raw: &Value, who: String) -> Option<Event> {
    let at = when(&raw["CreateDate"]).or_else(|| when(&raw["Date"]))?;
    let hours = raw["Spent"].as_f64().unwrap_or(0.0);
    let mut text = format!("logged {}h", (hours * 100.0).round() / 100.0);
    if let Some(day) = raw["Date"].as_str().filter(|d| d.len() >= 10) {
        text.push_str(&format!(" for {}", &day[..10]));
    }
    if let Some(note) = raw["Description"].as_str().filter(|d| !d.trim().is_empty()) {
        text.push_str(&format!(": {}", one_line(note, 80)));
    }
    Some(Event {
        at,
        who,
        card: card_of(&raw["Assignable"]),
        text,
    })
}

/// Keeps what happened inside `[since, until]`.
pub fn within(
    events: &mut Vec<Event>,
    since: DateTime<FixedOffset>,
    until: Option<DateTime<FixedOffset>>,
) {
    events.retain(|e| e.at >= since && until.is_none_or(|u| e.at <= u));
}

fn stamp(at: &DateTime<FixedOffset>) -> String {
    at.format("%m-%d %H:%M").to_string()
}

fn card_label(card: &Option<CardRef>) -> String {
    match card {
        Some(c) if c.name.is_empty() => format!("{} #{}", c.kind, c.id),
        Some(c) => format!("{} #{} \"{}\"", c.kind, c.id, one_line(&c.name, 60)),
        None => "(no card)".to_string(),
    }
}

/// The page of events asked for, as text.
pub struct Page {
    pub text: String,
    /// Events in the whole answer.
    pub total: usize,
    /// Where the next call continues, when this page does not reach the end.
    pub next: Option<usize>,
}

/// Orders the events (groups by name, events oldest first), then writes `limit` of them from
/// `offset`, stopping early at `budget` bytes. Group headers carry the group's full count.
pub fn render(
    events: &mut [Event],
    group: Group,
    offset: usize,
    limit: usize,
    budget: usize,
) -> Page {
    let key = |e: &Event| match group {
        Group::Person => e.who.to_lowercase(),
        Group::Card => card_label(&e.card).to_lowercase(),
    };
    events.sort_by(|a, b| {
        key(a)
            .cmp(&key(b))
            .then(a.at.cmp(&b.at))
            .then(a.text.cmp(&b.text))
    });
    let total = events.len();
    let mut text = String::new();
    let mut shown = 0;
    let mut i = offset;
    let mut last_key: Option<String> = None;
    while i < total && shown < limit {
        let event = &events[i];
        let k = key(event);
        let mut chunk = String::new();
        if last_key.as_deref() != Some(&k) {
            let count = events.iter().filter(|e| key(e) == k).count();
            let title = match group {
                Group::Person => event.who.clone(),
                Group::Card => card_label(&event.card),
            };
            let continued = i > 0 && key(&events[i - 1]) == k;
            chunk.push_str(&format!(
                "== {title} ({count}{})\n",
                if continued { ", continued" } else { "" }
            ));
        }
        chunk.push_str(&match group {
            Group::Person => format!(
                "{} {}: {}\n",
                stamp(&event.at),
                card_label(&event.card),
                event.text
            ),
            Group::Card => format!("{} {}: {}\n", stamp(&event.at), event.who, event.text),
        });
        if shown > 0 && text.len() + chunk.len() > budget {
            break;
        }
        text.push_str(&chunk);
        last_key = Some(k);
        shown += 1;
        i += 1;
    }
    Page {
        text,
        total,
        next: (i < total).then_some(i),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn at(text: &str) -> DateTime<FixedOffset> {
        DateTime::parse_from_rfc3339(text).unwrap()
    }

    fn task() -> CardRef {
        CardRef {
            id: 7,
            kind: "Task".into(),
            name: "Write it".into(),
        }
    }

    #[test]
    fn moments_take_dates_date_times_and_offsets() {
        assert_eq!(
            parse_moment("2025-03-01T09:00:00+01:00", false).unwrap(),
            at("2025-03-01T09:00:00+01:00")
        );
        let day = parse_moment("2025-03-01", false).unwrap();
        assert_eq!(
            day.format("%Y-%m-%d %H:%M:%S").to_string(),
            "2025-03-01 00:00:00"
        );
        let end = parse_moment("2025-03-01", true).unwrap();
        assert_eq!(end.format("%H:%M:%S").to_string(), "23:59:59");
        let local = parse_moment("2025-03-01 09:30", false).unwrap();
        assert_eq!(local.format("%H:%M").to_string(), "09:30");
        let err = parse_moment("last week", false).unwrap_err();
        assert!(err.contains("not a date"), "{err}");
    }

    #[test]
    fn the_server_day_is_one_day_wider_than_the_bound() {
        assert_eq!(
            server_day(at("2025-03-01T09:00:00+01:00"), false),
            "2025-02-28"
        );
        assert_eq!(
            server_day(at("2025-03-01T09:00:00+01:00"), true),
            "2025-03-02"
        );
    }

    #[test]
    fn a_state_move_and_other_changes_become_one_line() {
        let entry = json!({
            "date": "2025-03-01T10:15:00+01:00",
            "by": { "id": 1, "name": "Ann Lee" },
            "changed": ["EntityState", "Iteration", "ModifyDate", "Effort"],
            "values": { "EntityState": "Coded", "Iteration": "Sprint 4", "Effort": 8 }
        });
        let e = history_event(&entry, task()).unwrap();
        assert_eq!(e.who, "Ann Lee");
        assert_eq!(e.text, "state → Coded; Iteration → Sprint 4, Effort → 8");
    }

    #[test]
    fn creation_is_reported_and_bookkeeping_only_changes_are_not() {
        let added = json!({ "date": "2025-03-01T10:15:00+01:00", "modification": "Add",
            "by": { "name": "Ann" }, "changed": ["Name"], "values": { "EntityState": "Open" } });
        assert_eq!(
            history_event(&added, task()).unwrap().text,
            "created, state Open"
        );
        let noise = json!({ "date": "2025-03-01T10:15:00+01:00", "by": { "name": "Ann" },
            "changed": ["LastCommentDate", "ModifyDate"] });
        assert!(history_event(&noise, task()).is_none());
    }

    #[test]
    fn comments_and_time_become_events() {
        let comment = json!({ "CreateDate": "2025-03-01T11:00:00+01:00",
            "General": { "Id": 7, "Name": "Write it", "EntityType": { "Name": "Task" } } });
        let e = comment_event(&comment, "Bo".into(), "looks  good\nto me").unwrap();
        assert_eq!(e.text, "commented: looks good to me");
        assert_eq!(e.card, Some(task()));
        let time = json!({ "CreateDate": "2025-03-01T12:00:00+01:00", "Date": "2025-03-01T00:00:00+01:00",
            "Spent": 1.5, "Description": "pairing", "Assignable": { "Id": 7, "Name": "Write it", "EntityType": { "Name": "Task" } } });
        let e = time_event(&time, "Bo".into()).unwrap();
        assert_eq!(e.text, "logged 1.5h for 2025-03-01: pairing");
    }

    #[test]
    fn rows_outside_the_window_are_dropped() {
        let ev = |t: &str| Event {
            at: at(t),
            who: "A".into(),
            card: None,
            text: "x".into(),
        };
        let mut events = vec![
            ev("2025-02-28T23:00:00+01:00"),
            ev("2025-03-01T08:00:00+01:00"),
            ev("2025-03-03T08:00:00+01:00"),
        ];
        within(
            &mut events,
            at("2025-03-01T00:00:00+01:00"),
            Some(at("2025-03-02T00:00:00+01:00")),
        );
        assert_eq!(events.len(), 1);
    }

    fn many() -> Vec<Event> {
        let ev = |who: &str, id: i64, t: &str, text: &str| Event {
            at: at(t),
            who: who.into(),
            card: Some(CardRef {
                id,
                kind: "Task".into(),
                name: format!("T{id}"),
            }),
            text: text.into(),
        };
        vec![
            ev("Bo", 2, "2025-03-02T10:00:00+01:00", "state → Done"),
            ev("Ann", 1, "2025-03-01T10:00:00+01:00", "created"),
            ev("Ann", 1, "2025-03-01T09:00:00+01:00", "commented: hi"),
            ev("Ann", 2, "2025-03-03T09:00:00+01:00", "logged 2h"),
        ]
    }

    #[test]
    fn events_are_grouped_by_person_oldest_first() {
        let page = render(&mut many(), Group::Person, 0, 100, 10_000);
        let lines: Vec<&str> = page.text.lines().collect();
        assert_eq!(lines[0], "== Ann (3)");
        assert!(lines[1].starts_with("03-01 09:00 Task #1 \"T1\": commented"));
        assert_eq!(lines[4], "== Bo (1)");
        assert_eq!(page.total, 4);
        assert_eq!(page.next, None);
    }

    #[test]
    fn events_can_be_grouped_by_card() {
        let page = render(&mut many(), Group::Card, 0, 100, 10_000);
        assert!(
            page.text
                .starts_with("== Task #1 \"T1\" (2)\n03-01 09:00 Ann: commented: hi")
        );
        assert!(page.text.contains("== Task #2 \"T2\" (2)"));
    }

    #[test]
    fn a_page_continues_where_the_last_stopped() {
        let mut events = many();
        let first = render(&mut events, Group::Person, 0, 2, 10_000);
        assert_eq!(first.next, Some(2));
        let second = render(&mut events, Group::Person, 2, 2, 10_000);
        assert!(
            second.text.starts_with("== Ann (3, continued)\n"),
            "{}",
            second.text
        );
        assert!(second.text.contains("== Bo (1)"));
        assert_eq!(second.next, None);
    }

    #[test]
    fn the_byte_budget_ends_a_page_early_with_a_next_offset() {
        let page = render(&mut many(), Group::Person, 0, 100, 90);
        assert!(page.text.len() <= 90 + 60, "{}", page.text.len());
        assert!(page.next.is_some_and(|n| (1..4).contains(&n)));
    }
}
