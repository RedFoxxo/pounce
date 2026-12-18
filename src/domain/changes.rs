//! `read_changes`: turning history rows, comments and time entries into dated events,
//! and laying them out as compact text, grouped, paged and inside a byte budget.

use chrono::{DateTime, Days, FixedOffset, Local, NaiveDate, NaiveDateTime, NaiveTime, TimeZone};
use serde_json::Value;

use crate::format::html::html_to_text;

/// The card an event is about.
#[derive(Debug, Clone, PartialEq)]
pub struct CardRef {
    pub id: i64,
    pub kind: String,
    pub name: String,
}

/// One thing that happened to a card.
#[derive(Debug, Clone, PartialEq)]
pub enum Part {
    /// The card was created, in this state when known.
    Created(Option<String>),
    State(String),
    /// A move in the team's own workflow.
    TeamState(String),
    /// A field edit, e.g. `Release → Sprint 4` or `description edited`.
    Edit(String),
    Comment(String),
    /// Hours logged, with where and why (`for 2025-03-01: pairing`), possibly empty.
    Logged(f64, String),
}

/// Everything one person did to one card (or, for a bulk change, to several) within moments.
#[derive(Debug, Clone, PartialEq)]
pub struct Event {
    pub at: DateTime<FixedOffset>,
    pub who: String,
    pub card: Option<CardRef>,
    /// Further cards that got the same change at the same time (see `collapse_bulk`).
    pub also: Vec<CardRef>,
    pub parts: Vec<Part>,
}

impl Event {
    fn new(at: DateTime<FixedOffset>, who: String, card: Option<CardRef>, part: Part) -> Event {
        Event {
            at,
            who,
            card,
            also: Vec::new(),
            parts: vec![part],
        }
    }

    /// The change as one line of text.
    pub fn text(&self) -> String {
        let created = self.parts.iter().find_map(|p| match p {
            Part::Created(state) => Some(state),
            _ => None,
        });
        let states: Vec<&str> = self
            .parts
            .iter()
            .filter_map(|p| match p {
                Part::State(s) => Some(s.as_str()),
                _ => None,
            })
            .collect();
        let mut out: Vec<String> = Vec::new();
        if let Some(initial) = created {
            // What follows a creation within moments is Targetprocess filling the card in.
            match states.last().copied().or(initial.as_deref()) {
                Some(s) => out.push(format!("created, state {s}")),
                None => out.push("created".to_string()),
            }
        } else if !states.is_empty() {
            out.push(format!("state → {}", states.join(" → ")));
        }
        for part in &self.parts {
            match part {
                Part::TeamState(s) if created.is_none() && !states.contains(&s.as_str()) => {
                    out.push(format!("team state → {s}"));
                }
                Part::Edit(e) if created.is_none() => out.push(e.clone()),
                _ => {}
            }
        }
        for part in &self.parts {
            match part {
                Part::Comment(c) => out.push(format!("commented: {c}")),
                Part::Logged(hours, detail) => {
                    let hours = (hours * 100.0).round() / 100.0;
                    out.push(match detail {
                        d if d.is_empty() => format!("logged {hours}h"),
                        d if d.starts_with(':') => format!("logged {hours}h{d}"),
                        d => format!("logged {hours}h {d}"),
                    });
                }
                _ => {}
            }
        }
        out.join("; ")
    }

    /// Whether the line shows a field edit or a team state move.
    fn has_edit(&self) -> bool {
        let created = self.parts.iter().any(|p| matches!(p, Part::Created(_)));
        let moved = |s: &String| {
            self.parts
                .iter()
                .any(|p| matches!(p, Part::State(state) if state == s))
        };
        !created
            && self.parts.iter().any(|p| match p {
                Part::Edit(_) => true,
                Part::TeamState(s) => !moved(s),
                _ => false,
            })
    }

    fn cards(&self) -> usize {
        usize::from(self.card.is_some()) + self.also.len()
    }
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

/// Fields that say nothing a reader wants: Targetprocess's own bookkeeping, and what it computes
/// from other changes (effort and time totals, the dates a state move sets, the priority rank).
/// `Parent` carries no value on these histories; it is flagged on nearly every change.
const NOISE: [&str; 26] = [
    "EntityState",
    "LastEditor",
    "LastCommentDate",
    "LastCommentedUser",
    "ModifyDate",
    "CreateDate",
    "CreateDateOffset",
    "EntityType",
    "Effort",
    "EffortCompleted",
    "EffortToDo",
    "TimeSpent",
    "TimeRemain",
    "StartDate",
    "EndDate",
    "LastStateChangeDate",
    "NumericPriority",
    "IsReplied",
    "Owner",
    "WorkflowTeam",
    "ExtendedState",
    "Build",
    "IterationGoal",
    "CurrentUserStory",
    "TeamState",
    "Parent",
];

/// A row that flags this many fields (or the card's type) is Targetprocess writing every field of
/// a new card, not a person editing.
const DUMP_FIELDS: usize = 20;

fn shown_value(value: &Value) -> Option<String> {
    match value {
        Value::String(s) if !s.is_empty() => {
            let day = s.get(..10).filter(|_| {
                s.len() > 10
                    && s.as_bytes()[4] == b'-'
                    && s.as_bytes()[10] == b'T'
                    && s[..4].bytes().all(|b| b.is_ascii_digit())
            });
            Some(day.map_or_else(|| one_line(s, 40), str::to_string))
        }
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
    let mut parts: Vec<Part> = Vec::new();
    if entry["modification"] == "Add" {
        parts.push(Part::Created(state.map(str::to_string)));
    } else {
        let changed: Vec<&str> = entry["changed"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .collect();
        if changed.contains(&"EntityType") || changed.len() >= DUMP_FIELDS {
            return None;
        }
        if changed.contains(&"EntityState") {
            parts.push(match state {
                Some(s) => Part::State(s.to_string()),
                None => Part::Edit("state changed".to_string()),
            });
        }
        if let Some(Value::String(team_state)) = entry["values"].get("TeamState") {
            parts.push(Part::TeamState(team_state.clone()));
        }
        for field in changed.iter().filter(|c| !NOISE.contains(c)) {
            let value = entry["values"].get(*field);
            parts.push(Part::Edit(match (*field, value) {
                ("Description", _) => "description edited".to_string(),
                (_, Some(v)) => match shown_value(v) {
                    Some(v) => format!("{field} → {v}"),
                    None if v.is_null() => format!("{field} cleared"),
                    None => (*field).to_string(),
                },
                (_, None) => (*field).to_string(),
            }));
        }
        if let Some(Value::String(parent)) = entry["values"].get("Parent") {
            parts.push(Part::Edit(format!("Parent → {}", one_line(parent, 40))));
        }
    }
    if parts.is_empty() {
        return None;
    }
    Some(Event {
        at,
        who,
        card: Some(card),
        also: Vec::new(),
        parts,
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
    Some(Event::new(
        when(&raw["CreateDate"])?,
        author,
        card_of(&raw["General"]),
        Part::Comment(one_line(plain, 60)),
    ))
}

fn logged_detail(day: Option<&str>, note: Option<&str>, at: DateTime<FixedOffset>) -> String {
    let mut detail = String::new();
    if let Some(day) = day
        .filter(|d| d.len() >= 10)
        .map(|d| &d[..10])
        .filter(|d| *d != at.format("%Y-%m-%d").to_string())
    {
        detail.push_str(&format!("for {day}"));
    }
    let note = html_to_text(note);
    if !note.trim().is_empty() {
        detail.push_str(&format!(": {}", one_line(&note, 40)));
    }
    detail
}

/// Time logged (`Time`, by the moment it was logged).
pub fn time_event(raw: &Value, who: String) -> Option<Event> {
    let at = when(&raw["CreateDate"]).or_else(|| when(&raw["Date"]))?;
    let detail = logged_detail(raw["Date"].as_str(), raw["Description"].as_str(), at);
    Some(Event::new(
        at,
        who,
        card_of(&raw["Assignable"]),
        Part::Logged(raw["Spent"].as_f64().unwrap_or(0.0), detail),
    ))
}

/// Time logged as the instance's custom `TimeRecord` type: `hours` and `date` name its custom
/// fields; `card_refs` are the card references it can carry, most specific first (the kind of
/// card is the reference's name).
pub fn time_record_event(
    raw: &Value,
    who: String,
    hours: &str,
    date: Option<&str>,
    card_refs: &[String],
) -> Option<Event> {
    let at = when(&raw["CreateDate"])?;
    let field = |name: &str| {
        raw["CustomFields"]
            .as_array()?
            .iter()
            .find(|f| f["Name"].as_str() == Some(name))
            .map(|f| f["Value"].clone())
    };
    let spent = match field(hours)? {
        Value::Number(n) => n.as_f64()?,
        Value::String(s) => s.trim().parse().ok()?,
        _ => return None,
    };
    let day = date.and_then(field);
    let card = card_refs.iter().find_map(|kind| {
        let r = &raw[kind.as_str()];
        Some(CardRef {
            id: r["Id"].as_i64()?,
            kind: kind.clone(),
            name: r["Name"].as_str().unwrap_or_default().to_string(),
        })
    });
    let detail = logged_detail(
        day.as_ref().and_then(Value::as_str),
        raw["Description"].as_str(),
        at,
    );
    Some(Event::new(at, who, card, Part::Logged(spent, detail)))
}

/// Seconds between two changes of one card by one person that still count as one event.
const MERGE_GAP_SECONDS: i64 = 120;

/// One event per person and card for changes made within moments of each other (Targetprocess
/// writes a change twice, a creation is followed by a dump of every field).
pub fn merge_close(events: Vec<Event>) -> Vec<Event> {
    let mut events = events;
    events.sort_by(|a, b| {
        a.who
            .cmp(&b.who)
            .then(
                a.card
                    .as_ref()
                    .map(|c| c.id)
                    .cmp(&b.card.as_ref().map(|c| c.id)),
            )
            .then(a.at.cmp(&b.at))
    });
    let mut out: Vec<Event> = Vec::new();
    let mut last_at = None;
    for event in events {
        let joins = out.last().is_some_and(|prev| {
            prev.who == event.who
                && prev.card.as_ref().map(|c| c.id) == event.card.as_ref().map(|c| c.id)
                && event.card.is_some()
                && last_at.is_some_and(|t: DateTime<FixedOffset>| {
                    (event.at - t).num_seconds() <= MERGE_GAP_SECONDS
                })
        });
        last_at = Some(event.at);
        if joins {
            let prev = out.last_mut().expect("checked");
            for part in event.parts {
                if !prev.parts.contains(&part) {
                    prev.parts.push(part);
                }
            }
        } else {
            out.push(event);
        }
    }
    out
}

type BulkKey = (String, Option<String>, String);

/// Folds the same change made by one person to several cards of one type within moments (a
/// release closed, a batch moved) into one event listing the cards.
pub fn collapse_bulk(events: Vec<Event>) -> Vec<Event> {
    let key = |e: &Event| {
        (
            e.who.clone(),
            e.card.as_ref().map(|c| c.kind.clone()),
            e.text(),
        )
    };
    let mut events = events;
    events.sort_by(|a, b| key(a).cmp(&key(b)).then(a.at.cmp(&b.at)));
    let mut out: Vec<Event> = Vec::new();
    let mut last: Option<(DateTime<FixedOffset>, BulkKey)> = None;
    for event in events {
        let k = key(&event);
        let joins = event.card.is_some()
            && last.as_ref().is_some_and(|(t, lk)| {
                *lk == k && (event.at - *t).num_seconds() <= MERGE_GAP_SECONDS
            });
        last = Some((event.at, k));
        if joins {
            let prev = out.last_mut().expect("checked");
            prev.also.extend(event.card);
        } else {
            out.push(event);
        }
    }
    out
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

fn card_label(event: &Event) -> String {
    let Some(c) = &event.card else {
        return "(no card)".to_string();
    };
    if !event.also.is_empty() {
        let ids: Vec<String> = std::iter::once(c)
            .chain(&event.also)
            .take(4)
            .map(|c| format!("#{}", c.id))
            .collect();
        let more = event.also.len() + 1 - ids.len();
        return format!(
            "{} ×{} ({}{})",
            c.kind,
            event.also.len() + 1,
            ids.join(", "),
            if more > 0 {
                format!(", +{more}")
            } else {
                String::new()
            }
        );
    }
    if c.name.is_empty() {
        format!("{} #{}", c.kind, c.id)
    } else {
        format!("{} #{} \"{}\"", c.kind, c.id, one_line(&c.name, 40))
    }
}

/// Counts for a header: what was done, to how many cards.
pub fn summarize(events: &[&Event]) -> String {
    let (mut created, mut moves, mut comments, mut edits, mut hours) = (0, 0, 0, 0, 0.0);
    let mut cards = std::collections::HashSet::new();
    for e in events {
        let weight = e.cards().max(1);
        cards.extend(e.card.iter().chain(&e.also).map(|c| c.id));
        for part in &e.parts {
            match part {
                Part::Created(_) => created += weight,
                Part::State(_) => moves += weight,
                Part::Comment(_) => comments += weight,
                Part::Logged(h, _) => hours += h * weight as f64,
                Part::Edit(_) | Part::TeamState(_) => {}
            }
        }
        if e.has_edit() {
            edits += weight;
        }
    }
    let mut out: Vec<String> = Vec::new();
    let plural =
        |n: usize, one: &str, many: &str| format!("{n} {}", if n == 1 { one } else { many });
    if created > 0 {
        out.push(format!("{created} created"));
    }
    if moves > 0 {
        out.push(plural(moves, "state move", "state moves"));
    }
    if comments > 0 {
        out.push(plural(comments, "comment", "comments"));
    }
    if edits > 0 {
        out.push(plural(edits, "edit", "edits"));
    }
    if hours > 0.0 {
        out.push(format!("{}h logged", (hours * 100.0_f64).round() / 100.0));
    }
    out.push(plural(cards.len(), "card", "cards"));
    out.join(", ")
}

/// People listed in the overview at the start of an answer.
const OVERVIEW_GROUPS: usize = 25;

/// The page of events asked for, as text.
pub struct Page {
    pub text: String,
    /// Events in the whole answer.
    pub total: usize,
    /// What the whole answer holds, for its heading.
    pub summary: String,
    /// One line per group with its counts, for the start of the answer.
    pub overview: String,
    /// Where the next call continues, when this page does not reach the end.
    pub next: Option<usize>,
}

/// Orders the events (groups by name, events oldest first), then writes `limit` of them from
/// `offset`, stopping early at `budget` bytes. Group headers carry the group's full count and a
/// summary of what it holds.
pub fn render(
    events: &mut [Event],
    group: Group,
    offset: usize,
    limit: usize,
    budget: usize,
) -> Page {
    let key = |e: &Event| match group {
        Group::Person => e.who.to_lowercase(),
        Group::Card => card_label(e).to_lowercase(),
    };
    events.sort_by(|a, b| {
        key(a)
            .cmp(&key(b))
            .then(a.at.cmp(&b.at))
            .then(a.text().cmp(&b.text()))
    });
    let total = events.len();
    let summary = summarize(&events.iter().collect::<Vec<_>>());
    // One line per person; per card the group headers already say it all.
    let mut overview = String::new();
    let mut start = 0;
    let mut groups = 0;
    while group == Group::Person && start < total {
        let k = key(&events[start]);
        let end = events[start..]
            .iter()
            .position(|e| key(e) != k)
            .map_or(total, |n| start + n);
        groups += 1;
        if groups <= OVERVIEW_GROUPS {
            let members: Vec<&Event> = events[start..end].iter().collect();
            overview.push_str(&format!(
                "{}: {} — {}\n",
                events[start].who,
                end - start,
                summarize(&members)
            ));
        }
        start = end;
    }
    if groups > OVERVIEW_GROUPS {
        overview.push_str(&format!("(+{} more people)\n", groups - OVERVIEW_GROUPS));
    }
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
                Group::Card => card_label(event),
            };
            let continued = i > 0 && key(&events[i - 1]) == k;
            chunk.push_str(&format!(
                "== {title} ({}{})\n",
                count,
                if continued { ", continued" } else { "" },
            ));
        }
        chunk.push_str(&match group {
            Group::Person => format!(
                "{} {}: {}\n",
                stamp(&event.at),
                card_label(event),
                event.text()
            ),
            Group::Card => format!("{} {}: {}\n", stamp(&event.at), event.who, event.text()),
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
        summary,
        overview,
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

    fn row(date: &str, by: &str, modification: &str, changed: &[&str], values: Value) -> Value {
        json!({ "date": date, "modification": modification, "by": { "name": by },
            "changed": changed, "values": values })
    }

    #[test]
    fn a_state_move_and_meaningful_edits_become_one_line() {
        let entry = row(
            "2025-03-01T10:15:00+01:00",
            "Ann Lee",
            "Update",
            &[
                "EntityState",
                "Iteration",
                "ModifyDate",
                "Priority",
                "Release",
            ],
            json!({ "EntityState": "Coded", "Iteration": "Sprint 4", "Priority": "Must Have", "Release": null }),
        );
        let e = history_event(&entry, task()).unwrap();
        assert_eq!(e.who, "Ann Lee");
        assert_eq!(
            e.text(),
            "state → Coded; Iteration → Sprint 4; Priority → Must Have; Release cleared"
        );
    }

    #[test]
    fn computed_fields_and_dates_set_by_a_state_move_are_left_out() {
        let entry = row(
            "2025-03-01T10:15:00+01:00",
            "Ann",
            "Update",
            &[
                "EntityState",
                "TeamState",
                "EndDate",
                "StartDate",
                "Effort",
                "EffortToDo",
                "TimeSpent",
                "TimeRemain",
                "NumericPriority",
                "LastStateChangeDate",
                "Parent",
                "IsReplied",
                "ModifyDate",
            ],
            json!({ "EntityState": "Done", "TeamState": "Done", "EndDate": "2025-03-01T10:15:00+01:00", "Effort": 0.0 }),
        );
        let e = history_event(&entry, task()).unwrap();
        assert_eq!(e.text(), "state → Done");
        let only_noise = row(
            "2025-03-01T10:15:00+01:00",
            "Ann",
            "Update",
            &[
                "Parent",
                "EffortToDo",
                "TimeRemain",
                "ModifyDate",
                "LastEditor",
            ],
            json!({}),
        );
        assert!(history_event(&only_noise, task()).is_none());
    }

    #[test]
    fn a_team_state_differing_from_the_state_is_kept_and_a_description_is_not_quoted() {
        let entry = row(
            "2025-03-01T10:15:00+01:00",
            "Ann",
            "Update",
            &["TeamState", "Description", "Name", "Parent"],
            json!({ "TeamState": "Review", "Description": "secret text", "Name": "New title", "Parent": "Other card" }),
        );
        let e = history_event(&entry, task()).unwrap();
        assert_eq!(
            e.text(),
            "team state → Review; description edited; Name → New title; Parent → Other card"
        );
    }

    #[test]
    fn dates_in_values_are_cut_to_the_day() {
        let entry = row(
            "2025-03-01T10:15:00+01:00",
            "Ann",
            "Update",
            &["PlannedEndDate"],
            json!({ "PlannedEndDate": "2025-03-09T00:00:00+01:00" }),
        );
        assert_eq!(
            history_event(&entry, task()).unwrap().text(),
            "PlannedEndDate → 2025-03-09"
        );
    }

    #[test]
    fn creation_is_reported_and_bookkeeping_only_changes_are_not() {
        let added = row(
            "2025-03-01T10:15:00+01:00",
            "Ann",
            "Add",
            &["Name"],
            json!({ "EntityState": "Open" }),
        );
        assert_eq!(
            history_event(&added, task()).unwrap().text(),
            "created, state Open"
        );
        let noise = row(
            "2025-03-01T10:15:00+01:00",
            "Ann",
            "Update",
            &["LastCommentDate", "ModifyDate"],
            json!({}),
        );
        assert!(history_event(&noise, task()).is_none());
    }

    #[test]
    fn the_field_dump_that_follows_a_creation_is_not_an_event() {
        let dump_fields = [
            "InitialEstimate",
            "Effort",
            "EffortCompleted",
            "EffortToDo",
            "TimeSpent",
            "TimeRemain",
            "Name",
            "Description",
            "Project",
            "Release",
            "Iteration",
            "Team",
            "Priority",
            "EntityState",
            "TeamState",
            "EntityType",
        ];
        let dump = row(
            "2025-03-01T10:15:00+01:00",
            "Ann",
            "Update",
            &dump_fields,
            json!({ "EntityState": "Open", "Name": "Card 7", "Priority": "Could Have" }),
        );
        assert!(history_event(&dump, task()).is_none());
    }

    fn event_at(at_text: &str, who: &str, id: i64, part: Part) -> Event {
        Event::new(
            at(at_text),
            who.into(),
            Some(CardRef {
                id,
                kind: "Task".into(),
                name: format!("T{id}"),
            }),
            part,
        )
    }

    #[test]
    fn one_change_recorded_twice_is_one_event() {
        let first = history_event(
            &row(
                "2025-03-01T10:15:00.100+01:00",
                "Ann",
                "Update",
                &["EntityState", "EndDate"],
                json!({ "EntityState": "Done" }),
            ),
            task(),
        )
        .unwrap();
        let second = history_event(
            &row(
                "2025-03-01T10:15:00.100+01:00",
                "Ann",
                "Update",
                &["EntityState", "TeamState", "EndDate"],
                json!({ "EntityState": "Done", "TeamState": "Done" }),
            ),
            task(),
        )
        .unwrap();
        let merged = merge_close(vec![first, second]);
        assert_eq!(merged.len(), 1);
        assert_eq!(merged[0].text(), "state → Done");
    }

    #[test]
    fn a_creation_absorbs_the_state_and_dump_that_follow_within_moments() {
        let created = event_at(
            "2025-03-01T09:56:00+01:00",
            "Ann",
            7,
            Part::Created(Some("Open".into())),
        );
        let moved = event_at(
            "2025-03-01T09:57:00+01:00",
            "Ann",
            7,
            Part::State("In Progress".into()),
        );
        let edit = event_at(
            "2025-03-01T09:58:30+01:00",
            "Ann",
            7,
            Part::Edit("description edited".into()),
        );
        let merged = merge_close(vec![edit, moved, created]);
        assert_eq!(merged.len(), 1);
        assert_eq!(merged[0].text(), "created, state In Progress");
    }

    #[test]
    fn events_of_other_people_cards_or_later_stay_apart() {
        let a = event_at(
            "2025-03-01T09:56:00+01:00",
            "Ann",
            7,
            Part::State("Done".into()),
        );
        let other_person = event_at(
            "2025-03-01T09:56:10+01:00",
            "Bo",
            7,
            Part::State("Done".into()),
        );
        let other_card = event_at(
            "2025-03-01T09:56:10+01:00",
            "Ann",
            8,
            Part::State("Done".into()),
        );
        let later = event_at(
            "2025-03-01T10:10:00+01:00",
            "Ann",
            7,
            Part::State("Closed".into()),
        );
        assert_eq!(
            merge_close(vec![a, other_person, other_card, later]).len(),
            4
        );
    }

    #[test]
    fn a_comment_and_time_with_a_state_move_share_a_line() {
        let a = event_at(
            "2025-03-01T11:35:00+01:00",
            "Ann",
            7,
            Part::State("Review".into()),
        );
        let b = event_at(
            "2025-03-01T11:35:40+01:00",
            "Ann",
            7,
            Part::Comment("done".into()),
        );
        let c = event_at(
            "2025-03-01T11:36:00+01:00",
            "Ann",
            7,
            Part::Logged(1.0, String::new()),
        );
        let merged = merge_close(vec![c, b, a]);
        assert_eq!(
            merged[0].text(),
            "state → Review; commented: done; logged 1h"
        );
    }

    #[test]
    fn the_same_change_to_many_cards_becomes_one_line() {
        let events: Vec<Event> = (1..=6)
            .map(|id| {
                event_at(
                    "2025-03-01T15:38:00+01:00",
                    "Ann",
                    id,
                    Part::State("Done".into()),
                )
            })
            .chain([event_at(
                "2025-03-01T15:38:00+01:00",
                "Ann",
                9,
                Part::State("Open".into()),
            )])
            .collect();
        let collapsed = collapse_bulk(events);
        assert_eq!(collapsed.len(), 2);
        let bulk = collapsed.iter().find(|e| !e.also.is_empty()).unwrap();
        let page = render(&mut [bulk.clone()], Group::Person, 0, 10, 10_000);
        assert!(
            page.text
                .contains("Task ×6 (#1, #2, #3, #4, +2): state → Done"),
            "{}",
            page.text
        );
        assert!(
            page.overview.contains("6 state moves, 6 cards"),
            "{}",
            page.overview
        );
    }

    #[test]
    fn comments_and_time_become_events() {
        let comment = json!({ "CreateDate": "2025-03-01T11:00:00+01:00",
            "General": { "Id": 7, "Name": "Write it", "EntityType": { "Name": "Task" } } });
        let e = comment_event(&comment, "Bo".into(), "looks  good\nto me").unwrap();
        assert_eq!(e.text(), "commented: looks good to me");
        assert_eq!(e.card, Some(task()));
        let time = json!({ "CreateDate": "2025-03-01T12:00:00+01:00", "Date": "2025-03-02T00:00:00+01:00",
            "Spent": 1.5, "Description": "pairing &amp; review", "Assignable": { "Id": 7, "Name": "Write it", "EntityType": { "Name": "Task" } } });
        let e = time_event(&time, "Bo".into()).unwrap();
        assert_eq!(e.text(), "logged 1.5h for 2025-03-02: pairing & review");
        let same_day = json!({ "CreateDate": "2025-03-01T12:00:00+01:00", "Date": "2025-03-01T00:00:00+01:00", "Spent": 2 });
        assert_eq!(
            time_event(&same_day, "Bo".into()).unwrap().text(),
            "logged 2h"
        );
    }

    #[test]
    fn a_time_record_becomes_logged_time_on_its_card() {
        let record = json!({
            "Id": 5, "CreateDate": "2025-03-01T12:00:00+01:00", "Description": "fix",
            "Task": null, "Bug": { "Id": 7, "Name": "Write it" },
            "CustomFields": [ { "Name": "Hours", "Value": 3.0 }, { "Name": "Date", "Value": "2025-03-01T00:00:00+01:00" } ]
        });
        let refs = vec!["Task".to_string(), "Bug".to_string()];
        let e = time_record_event(&record, "Bo".into(), "Hours", Some("Date"), &refs).unwrap();
        assert_eq!(e.text(), "logged 3h: fix");
        let card = e.card.unwrap();
        assert_eq!((card.id, card.kind.as_str()), (7, "Bug"));
        let no_hours = json!({ "CreateDate": "2025-03-01T12:00:00+01:00", "CustomFields": [] });
        assert!(time_record_event(&no_hours, "Bo".into(), "Hours", None, &refs).is_none());
    }

    #[test]
    fn rows_outside_the_window_are_dropped() {
        let ev = |t: &str| event_at(t, "A", 1, Part::Edit("x".into()));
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
        vec![
            event_at(
                "2025-03-02T10:00:00+01:00",
                "Bo",
                2,
                Part::State("Done".into()),
            ),
            event_at("2025-03-01T10:00:00+01:00", "Ann", 1, Part::Created(None)),
            event_at(
                "2025-03-01T09:00:00+01:00",
                "Ann",
                1,
                Part::Comment("hi".into()),
            ),
            event_at(
                "2025-03-03T09:00:00+01:00",
                "Ann",
                2,
                Part::Logged(2.0, String::new()),
            ),
        ]
    }

    #[test]
    fn events_are_grouped_by_person_oldest_first_with_a_count_line_each() {
        let page = render(&mut many(), Group::Person, 0, 100, 10_000);
        let lines: Vec<&str> = page.text.lines().collect();
        assert_eq!(lines[0], "== Ann (3)");
        assert!(lines[1].starts_with("03-01 09:00 Task #1 \"T1\": commented"));
        assert_eq!(lines[4], "== Bo (1)");
        assert_eq!(page.total, 4);
        assert_eq!(page.next, None);
        assert_eq!(
            page.overview,
            "Ann: 3 — 1 created, 1 comment, 2h logged, 2 cards\nBo: 1 — 1 state move, 1 card\n"
        );
        assert_eq!(
            page.summary,
            "1 created, 1 state move, 1 comment, 2h logged, 2 cards"
        );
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
