//! `read_changes`: what happened in a time window, from history rows, comments and time entries.

use std::collections::HashSet;

use serde_json::Value;

use super::common::unresolved;
use super::read::{limit_of, list};
use crate::catalog::Request;
use crate::domain::changes::{
    CardRef, Event, Group, collapse_bulk, comment_event, history_event, merge_close, parse_moment,
    render, server_day, time_event, time_record_event, within,
};
use crate::domain::time::time_record_backend;
use crate::format::html::html_to_text;
use crate::format::shape::person;
use crate::http::Res;
use crate::schema::{Kind, field, limit, string};
use crate::tools::generic::extras::history_entry;
use crate::tools::params::name_or_id;
use crate::tools::respond::MAX_RESPONSE_BYTES;
use crate::tools::{Ctx, Tool, ToolResult, handler, invalid};

/// The card types whose history is read; each is skipped when the instance has no history for it.
const HISTORY_TYPES: [&str; 6] = ["UserStory", "Bug", "Task", "Feature", "Epic", "Request"];

/// Rows read per source; more is reported, never dropped silently.
const SOURCE_ROWS: usize = 2000;

/// Room left under the answer cap for the header and the continuation line.
const TEXT_BUDGET: usize = MAX_RESPONSE_BYTES - 2_000;

fn name_of(value: &Value) -> String {
    person(value)["name"]
        .as_str()
        .unwrap_or("someone")
        .to_string()
}

/// Of `ids`, those that are cards in the project and team (Targetprocess answers; comments
/// and time entries carry no project or team of their own).
async fn in_scope(
    ctx: &Ctx,
    ids: &[i64],
    project: Option<i64>,
    team: Option<i64>,
) -> Res<HashSet<i64>> {
    let mut found = HashSet::new();
    for chunk in ids.chunks(100) {
        let mut where_ = vec![format!(
            "Id in ({})",
            chunk
                .iter()
                .map(i64::to_string)
                .collect::<Vec<_>>()
                .join(",")
        )];
        if let Some(p) = project {
            where_.push(format!("(Project.Id eq {p})"));
        }
        if let Some(t) = team {
            where_.push(format!("(Team.Id eq {t})"));
        }
        let rows = ctx
            .v1
            .list(
                "Assignables",
                &list(Some(where_.join(" and ")), "[Id]", None, Some(chunk.len())),
            )
            .await?;
        found.extend(rows.items.iter().filter_map(|r| r["Id"].as_i64()));
    }
    Ok(found)
}

fn read_changes() -> Tool {
    Tool {
        name: "read_changes",
        description: "What changed since a date or time: state moves, new cards, field changes, comments and time logged, grouped by person or card. Assignment changes are not recorded by Targetprocess.",
        fields: vec![
            field("since", string())
                .describe("Date 2025-03-01 or date and time 2025-03-01T09:00 (local time unless it has an offset)"),
            field("until", string()).optional().describe("Same form; default now"),
            name_or_id("project").optional().describe("Only this project, by name, abbreviation or id"),
            name_or_id("team").optional().describe("Only this team's cards. Comments and time need it too, so they cost an extra lookup"),
            name_or_id("person")
                .optional()
                .describe("Only this person's changes; \"me\" for yourself"),
            field("groupBy", Kind::OneOf(&["person", "card"])).optional().describe("Default person"),
            limit("limit", 40, 500).describe("Events per page. Default 40"),
            field(
                "offset",
                Kind::Num { int: true, positive: false, min: Some(0.0), max: None },
            )
            .optional()
            .describe("Where to continue, from the previous answer"),
        ],
        handler: handler!(|ctx, args| {
            let since = parse_moment(&args.str("since"), false).map_err(invalid)?;
            let until = match args.opt_str("until").filter(|u| !u.trim().is_empty()) {
                Some(u) => Some(parse_moment(&u, true).map_err(invalid)?),
                None => None,
            };
            if until.is_some_and(|u| u < since) {
                return Err(invalid("until is before since"));
            }

            let mut scope = Vec::new();
            let user = match args.opt_str("person").filter(|p| !p.trim().is_empty()) {
                Some(p) => {
                    let found = if p.trim().eq_ignore_ascii_case("me") {
                        ctx.directory.me().await
                    } else {
                        ctx.directory.user_loose(&p, true).await
                    };
                    let u = found.map_err(|r| unresolved(&r))?;
                    scope.push(format!("person {}", crate::resolve::directory::full_name(&u)));
                    Some(u.id)
                }
                None => None,
            };
            let project = match args.opt_str("project").filter(|p| !p.trim().is_empty()) {
                Some(p) => {
                    let found = ctx.directory.project_loose(&p).await.map_err(|r| unresolved(&r))?;
                    scope.push(format!("project {}", found.name));
                    Some(found.id)
                }
                None => None,
            };
            let team = match args.opt_str("team").filter(|t| !t.trim().is_empty()) {
                Some(t) => {
                    let found = ctx.directory.team(&t, true).await.map_err(|r| unresolved(&r))?;
                    scope.push(format!("team {}", found.name));
                    Some(found.id)
                }
                None => None,
            };
            let group = if args.opt_str("groupBy").as_deref() == Some("card") {
                Group::Card
            } else {
                Group::Person
            };
            let (page_size, offset) = (
                limit_of(&args, 40),
                args.opt_num("offset").map_or(0, |n| n as usize),
            );

            let (from_day, to_day) = (server_day(since, false), until.map(|u| server_day(u, true)));
            let bounds = |field: &str| {
                let mut clauses = vec![format!("({field} gte '{from_day}')")];
                if let Some(day) = &to_day {
                    clauses.push(format!("({field} lte '{day}')"));
                }
                clauses
            };

            let mut events: Vec<Event> = Vec::new();
            let mut warnings: Vec<String> = Vec::new();
            let (mut read_ok, mut read_failed) = (0, 0);

            // State moves, new cards and field changes: the full history of each card type.
            let names: Vec<String> = HISTORY_TYPES.iter().map(|t| format!("{t}Histories")).collect();
            let catalog = ctx.catalog.get(&Request::Names(names.clone())).await;
            for (kind, name) in HISTORY_TYPES.iter().zip(&names) {
                let Some(history) = catalog.find(name).filter(|h| h.available) else {
                    continue;
                };
                let mut clauses = bounds("Date");
                if let Some(p) = project {
                    clauses.push(format!("(Project.Id eq {p})"));
                }
                if let Some(t) = team {
                    clauses.push(format!("(Team.Id eq {t})"));
                }
                if let Some(u) = user {
                    clauses.push(format!("(Modifier.Id eq {u})"));
                }
                let options = crate::http::v1::ListOptions {
                    where_: Some(clauses.join(" and ")),
                    order_by_desc: Some("Date".into()),
                    limit: Some(SOURCE_ROWS),
                    ..Default::default()
                };
                match ctx.v1.list(&history.path, &options).await {
                    Ok(rows) => {
                        read_ok += 1;
                        if rows.truncated {
                            warnings.push(format!("{kind} history cut at {SOURCE_ROWS} rows; narrow the window or the scope"));
                        }
                        for raw in &rows.items {
                            let Some(id) = raw["SourceEntityId"].as_i64() else { continue };
                            let card = CardRef {
                                id,
                                kind: (*kind).to_string(),
                                name: raw["Name"].as_str().unwrap_or_default().to_string(),
                            };
                            events.extend(history_event(&history_entry(raw), card));
                        }
                    }
                    Err(e) => {
                        read_failed += 1;
                        warnings.push(format!("{kind} history not read: {}", e.message));
                    }
                }
            }

            // Comments and time logged. Neither carries a project or team, so those scopes ask
            // Targetprocess which of the cards involved belong to them.
            let card_scoped = project.is_some() || team.is_some();
            let mut comments: Vec<Event> = Vec::new();
            let mut clauses = bounds("CreateDate");
            if let Some(u) = user {
                clauses.push(format!("(Owner.Id eq {u})"));
            }
            let options = list(
                Some(clauses.join(" and ")),
                "[Id,Description,CreateDate,Owner[Id,FirstName,LastName,Login],General[Id,Name,EntityType[Name]]]",
                Some("CreateDate"),
                Some(SOURCE_ROWS),
            );
            match ctx.v1.list("Comments", &options).await {
                Ok(rows) => {
                    read_ok += 1;
                    if rows.truncated {
                        warnings.push(format!("comments cut at {SOURCE_ROWS} rows; narrow the window or the scope"));
                    }
                    comments.extend(rows.items.iter().filter_map(|c| {
                        comment_event(c, name_of(&c["Owner"]), &html_to_text(c["Description"].as_str()))
                    }));
                }
                Err(e) => {
                    read_failed += 1;
                    warnings.push(format!("comments not read: {}", e.message));
                }
            }
            let mut times: Vec<Event> = Vec::new();
            let mut clauses = bounds("CreateDate");
            if let Some(u) = user {
                clauses.push(format!("(User.Id eq {u})"));
            }
            let options = list(
                Some(clauses.join(" and ")),
                "[Id,Spent,Date,CreateDate,Description,User[Id,FirstName,LastName,Login],Assignable[Id,Name,EntityType[Name]]]",
                Some("CreateDate"),
                Some(SOURCE_ROWS),
            );
            match ctx.v1.list("Times", &options).await {
                Ok(rows) => {
                    read_ok += 1;
                    if rows.truncated {
                        warnings.push(format!("time entries cut at {SOURCE_ROWS} rows; narrow the window or the scope"));
                    }
                    times.extend(rows.items.iter().filter_map(|t| time_event(t, name_of(&t["User"]))));
                }
                Err(e) => {
                    read_failed += 1;
                    warnings.push(format!("time not read: {}", e.message));
                }
            }
            // Instances that track time in a custom TimeRecord type (see domain::time).
            match time_record_backend(ctx).await {
                Ok(Some(record)) => {
                    let mut clauses = bounds("CreateDate");
                    if let Some(u) = user {
                        clauses.push(format!("(ConnectedUser.Id eq {u})"));
                    }
                    let refs: Vec<String> = record
                        .card_refs
                        .iter()
                        .map(|k| format!("{k}[Id,Name]"))
                        .collect();
                    let options = list(
                        Some(clauses.join(" and ")),
                        &format!(
                            "[Id,CreateDate,Description,ConnectedUser[Id,FirstName,LastName,Login],{},CustomFields]",
                            refs.join(",")
                        ),
                        Some("CreateDate"),
                        Some(SOURCE_ROWS),
                    );
                    match ctx.v1.list(&record.resource.path, &options).await {
                        Ok(rows) => {
                            read_ok += 1;
                            if rows.truncated {
                                warnings.push(format!("{} cut at {SOURCE_ROWS} rows; narrow the window or the scope", record.resource.name));
                            }
                            times.extend(rows.items.iter().filter_map(|t| {
                                time_record_event(
                                    t,
                                    name_of(&t["ConnectedUser"]),
                                    &record.hours,
                                    record.date.as_deref(),
                                    &record.card_refs,
                                )
                            }));
                        }
                        Err(e) => {
                            read_failed += 1;
                            warnings.push(format!("{} not read: {}", record.resource.name, e.message));
                        }
                    }
                }
                Ok(None) => {}
                Err(p) => warnings.push(format!("time records not read: {}", p.message)),
            }
            if card_scoped {
                let mut ids: Vec<i64> = comments
                    .iter()
                    .chain(&times)
                    .filter_map(|e| e.card.as_ref().map(|c| c.id))
                    .collect();
                ids.sort_unstable();
                ids.dedup();
                match in_scope(ctx, &ids, project, team).await {
                    Ok(allowed) => {
                        let keep = |e: &Event| e.card.as_ref().is_some_and(|c| allowed.contains(&c.id));
                        comments.retain(keep);
                        times.retain(keep);
                    }
                    Err(e) => {
                        warnings.push(format!(
                            "comments and time left out: could not check their cards against the scope: {}",
                            e.message
                        ));
                        comments.clear();
                        times.clear();
                    }
                }
            }
            events.extend(comments);
            events.extend(times);

            if read_ok == 0 && read_failed > 0 {
                return Err(ToolResult {
                    text: format!("Could not read any changes: {}", warnings.join("; ")),
                    is_error: true,
                });
            }
            within(&mut events, since, until);
            let mut events = merge_close(events);
            if group == Group::Person {
                events = collapse_bulk(events);
            }

            let page = render(&mut events, group, offset, page_size, TEXT_BUDGET);
            let mut text = format!(
                "Changes since {}{}{}: {} event{} ({})\n",
                since.format("%Y-%m-%d %H:%M"),
                until.map_or(String::new(), |u| format!(" until {}", u.format("%Y-%m-%d %H:%M"))),
                if scope.is_empty() { String::new() } else { format!(" ({})", scope.join(", ")) },
                page.total,
                if page.total == 1 { "" } else { "s" },
                page.summary,
            );
            for w in &warnings {
                text.push_str(&format!("Note: {w}\n"));
            }
            if page.total == 0 {
                text.push_str("Nothing changed in this window.\n");
            } else if offset >= page.total {
                text.push_str(&format!("offset {offset} is past the last event ({}).\n", page.total));
            }
            if offset == 0 {
                text.push_str(&page.overview);
            }
            text.push_str(&page.text);
            if let Some(next) = page.next {
                text.push_str(&format!(
                    "-- {} more event{}: call again with offset={next} (same arguments).\n",
                    page.total - next,
                    if page.total - next == 1 { "" } else { "s" },
                ));
            }
            Ok(ToolResult { text, is_error: false })
        }),
    }
}

pub fn tools() -> Vec<Tool> {
    vec![read_changes()]
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex};
    use std::time::Duration;

    use serde_json::json;

    use super::*;
    use crate::catalog::{Provider, snapshot};
    use crate::config::Config;
    use crate::http::{BoxFuture, Request, Response, Transport};
    use crate::tools::{Clock, TOOLSETS, call, context, tools_for};

    type Route = Box<dyn Fn(&str) -> Option<(u16, Value)> + Send + Sync>;

    /// A Targetprocess that answers by URL and remembers every request.
    struct Fake {
        route: Route,
        seen: Arc<Mutex<Vec<String>>>,
    }

    impl Transport for Fake {
        fn send(
            &self,
            request: Request,
            _timeout: Duration,
        ) -> BoxFuture<'_, Result<Response, String>> {
            let url = percent_encoding::percent_decode_str(&request.url.replace('+', " "))
                .decode_utf8_lossy()
                .into_owned();
            self.seen.lock().unwrap().push(url.clone());
            let (status, body) = (self.route)(&url).unwrap_or((404, json!({})));
            Box::pin(async move {
                Ok(Response {
                    status,
                    location: None,
                    retry_after: None,
                    body: Ok(body.to_string()),
                })
            })
        }
    }

    fn items(rows: Vec<Value>) -> Option<(u16, Value)> {
        Some((200, json!({ "Items": rows })))
    }

    static NEXT_ID: std::sync::atomic::AtomicI64 = std::sync::atomic::AtomicI64::new(1);

    fn history(card: i64, who: (i64, &str), at: &str, state: Option<&str>) -> Value {
        let mut row = json!({
            "Id": NEXT_ID.fetch_add(1, std::sync::atomic::Ordering::SeqCst),
            "SourceEntityId": card,
            "Name": format!("Card {card}"),
            "Date": at,
            "Modification": "Update",
            "Modifier": { "Id": who.0, "FirstName": who.1, "LastName": "Lee" },
        });
        if let Some(s) = state {
            row["IsChangedEntityState"] = json!(true);
            row["EntityState"] = json!({ "Id": 9, "Name": s });
        }
        row
    }

    fn run(route: Route, args: Value) -> (ToolResult, Vec<String>) {
        let seen = Arc::new(Mutex::new(Vec::new()));
        let config = Config {
            base_url: "https://tp.test".into(),
            token: "t".into(),
            default_project_id: None,
            default_team_id: None,
            toolsets: None,
        };
        let ctx = context::context(
            config,
            context::Options {
                transport: Box::new(Fake {
                    route,
                    seen: seen.clone(),
                }),
                log: Arc::new(|_| {}),
                clock: Clock::fixed(1_700_000_000_000),
                catalog: Some(Provider::fixed(snapshot())),
                settle_delays_ms: vec![0],
            },
        );
        let tools = tools_for(&TOOLSETS);
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_time()
            .build()
            .unwrap();
        let result = rt.block_on(call(&ctx, &tools, "read_changes", &args));
        let seen = seen.lock().unwrap().clone();
        (result, seen)
    }

    fn standup_route() -> Route {
        Box::new(|url| {
            if url.contains("/UserStoryHistories?") {
                items(vec![
                    history(7, (1, "Ann"), "2025-03-01T10:15:00+01:00", Some("Coded")),
                    history(7, (2, "Bo"), "2025-03-01T09:00:00+01:00", Some("Open")),
                    // before the window: the server's day is wider than asked, the rows are cut exactly
                    history(7, (1, "Ann"), "2025-02-28T22:00:00+01:00", Some("Old")),
                ])
            } else if url.contains("Histories?") || url.contains("/CustomFields?") {
                items(vec![])
            } else if url.contains("/Comments?") {
                items(vec![json!({
                    "Id": 1, "Description": "<p>looks good</p>", "CreateDate": "2025-03-01T11:00:00+01:00",
                    "Owner": { "Id": 2, "FirstName": "Bo", "LastName": "Lee" },
                    "General": { "Id": 7, "Name": "Card 7", "EntityType": { "Name": "UserStory" } }
                })])
            } else if url.contains("/Times?") {
                items(vec![json!({
                    "Id": 2, "Spent": 2, "Date": "2025-03-01T00:00:00+01:00", "CreateDate": "2025-03-01T12:00:00+01:00",
                    "User": { "Id": 1, "FirstName": "Ann", "LastName": "Lee" },
                    "Assignable": { "Id": 7, "Name": "Card 7", "EntityType": { "Name": "UserStory" } }
                })])
            } else {
                None
            }
        })
    }

    const WINDOW: &str = "2025-03-01T00:00:00+01:00";

    #[test]
    fn answers_who_did_what_grouped_by_person() {
        let (result, _) = run(
            standup_route(),
            json!({ "since": WINDOW, "until": "2025-03-02T00:00:00+01:00" }),
        );
        assert!(!result.is_error, "{}", result.text);
        let lines: Vec<&str> = result.text.lines().collect();
        assert!(
            lines[0].starts_with("Changes since 2025-03-01 00:00"),
            "{}",
            result.text
        );
        assert!(lines[0].contains(": 4 events ("), "{}", lines[0]);
        let text = &result.text;
        assert!(text.contains("== Ann Lee (2)"), "{text}");
        assert!(
            text.contains("03-01 10:15 UserStory #7 \"Card 7\": state → Coded"),
            "{text}"
        );
        assert!(
            text.contains("03-01 12:00 UserStory #7 \"Card 7\": logged 2h"),
            "{text}"
        );
        assert!(text.contains("== Bo Lee (2)"), "{text}");
        assert!(text.contains("commented: looks good"), "{text}");
        assert!(
            !text.contains("Old"),
            "a row before the window was kept: {text}"
        );
    }

    #[test]
    fn time_logged_as_time_records_shows_next_to_time_entries() {
        let route: Route = Box::new(|url| {
            if url.contains("/CustomFields?") && url.contains("TimeRecord") {
                items(vec![
                    json!({ "Id": 1, "Name": "Hours", "FieldType": "Number" }),
                    json!({ "Id": 2, "Name": "Date", "FieldType": "Date" }),
                ])
            } else if url.contains("/TimeRecords?") {
                items(vec![json!({
                    "Id": 3, "CreateDate": "2025-03-01T13:00:00+01:00", "Description": "fix",
                    "ConnectedUser": { "Id": 2, "FirstName": "Bo", "LastName": "Lee" },
                    "Bug": { "Id": 8, "Name": "Card 8" },
                    "CustomFields": [
                        { "Name": "Hours", "Value": 3.0 },
                        { "Name": "Date", "Value": "2025-03-01T00:00:00+01:00" }
                    ]
                })])
            } else {
                items(vec![])
            }
        });
        let (result, seen) = run(
            route,
            json!({ "since": WINDOW, "until": "2025-03-02T00:00:00+01:00" }),
        );
        assert!(
            result
                .text
                .contains("03-01 13:00 Bug #8 \"Card 8\": logged 3h: fix"),
            "{}",
            result.text
        );
        assert!(result.text.contains("3h logged"), "{}", result.text);
        assert!(
            seen.iter().any(|u| u.contains("/TimeRecords?")
                && u.contains("(CreateDate gte '2025-02-28')")),
            "{seen:?}"
        );
    }

    #[test]
    fn can_group_by_card() {
        let (result, _) = run(
            standup_route(),
            json!({ "since": WINDOW, "groupBy": "card" }),
        );
        assert!(
            result.text.contains("== UserStory #7 \"Card 7\" (4)"),
            "{}",
            result.text
        );
        assert!(
            result.text.contains("03-01 09:00 Bo Lee: state → Open"),
            "{}",
            result.text
        );
    }

    #[test]
    fn a_person_filters_every_source_on_the_server() {
        let route: Route = Box::new(|url| {
            if url.contains("/Users?") {
                items(vec![
                    json!({ "Id": 1, "FirstName": "Ann", "LastName": "Lee", "Login": "ann", "IsActive": true }),
                ])
            } else {
                items(vec![])
            }
        });
        let (result, seen) = run(route, json!({ "since": WINDOW, "person": "Ann" }));
        assert!(result.text.contains("(person Ann Lee)"), "{}", result.text);
        assert!(result.text.contains("Nothing changed"), "{}", result.text);
        let has =
            |path: &str, clause: &str| seen.iter().any(|u| u.contains(path) && u.contains(clause));
        assert!(has("/TaskHistories?", "(Modifier.Id eq 1)"), "{seen:?}");
        assert!(has("/Comments?", "(Owner.Id eq 1)"), "{seen:?}");
        assert!(has("/Times?", "(User.Id eq 1)"), "{seen:?}");
        assert!(
            has("/Comments?", "(CreateDate gte '2025-02-28')"),
            "{seen:?}"
        );
    }

    #[test]
    fn a_project_scope_filters_histories_and_checks_the_cards_of_comments_and_time() {
        let route: Route = Box::new(|url| {
            if url.contains("/Projects?") {
                items(vec![
                    json!({ "Id": 30, "Name": "Shop", "Abbreviation": "SHP", "IsActive": true, "Process": { "Id": 1 } }),
                ])
            } else if url.contains("/Assignables?") {
                // only card 7 is in the project
                items(vec![json!({ "Id": 7 })])
            } else if url.contains("/Comments?") {
                items(vec![
                    json!({ "Id": 1, "Description": "in", "CreateDate": "2025-03-01T11:00:00+01:00",
                        "Owner": { "Id": 2, "FirstName": "Bo" },
                        "General": { "Id": 7, "Name": "Card 7", "EntityType": { "Name": "Task" } } }),
                    json!({ "Id": 2, "Description": "elsewhere", "CreateDate": "2025-03-01T11:30:00+01:00",
                        "Owner": { "Id": 2, "FirstName": "Bo" },
                        "General": { "Id": 8, "Name": "Card 8", "EntityType": { "Name": "Task" } } }),
                ])
            } else {
                items(vec![])
            }
        });
        let (result, seen) = run(route, json!({ "since": WINDOW, "project": "Shop" }));
        assert!(result.text.contains("(project Shop)"), "{}", result.text);
        assert!(result.text.contains("commented: in"), "{}", result.text);
        assert!(!result.text.contains("elsewhere"), "{}", result.text);
        assert!(
            seen.iter()
                .any(|u| u.contains("/BugHistories?") && u.contains("(Project.Id eq 30)")),
            "{seen:?}"
        );
        assert!(
            seen.iter().any(|u| u.contains("/Assignables?")
                && u.contains("Id in (7,8)")
                && u.contains("(Project.Id eq 30)")),
            "{seen:?}"
        );
    }

    #[test]
    fn a_long_answer_is_paged_with_a_continuation_hint() {
        let route: Route = Box::new(|url| {
            if url.contains("/TaskHistories?") {
                items(
                    (0..25)
                        .map(|i| {
                            history(
                                i + 1,
                                (1, "Ann"),
                                &format!("2025-03-01T10:{:02}:00+01:00", i),
                                Some(&format!("S{i}")),
                            )
                        })
                        .collect(),
                )
            } else {
                items(vec![])
            }
        });
        let (first, _) = run(route, json!({ "since": WINDOW, "limit": 10 }));
        assert!(first.text.contains(": 25 events"), "{}", first.text);
        assert_eq!(first.text.matches("state → S").count(), 10);
        assert!(
            first
                .text
                .trim_end()
                .ends_with("-- 15 more events: call again with offset=10 (same arguments)."),
            "{}",
            first.text
        );
        let route: Route = Box::new(|url| {
            if url.contains("/TaskHistories?") {
                items(
                    (0..25)
                        .map(|i| {
                            history(
                                i + 1,
                                (1, "Ann"),
                                &format!("2025-03-01T10:{:02}:00+01:00", i),
                                Some(&format!("S{i}")),
                            )
                        })
                        .collect(),
                )
            } else {
                items(vec![])
            }
        });
        let (last, _) = run(route, json!({ "since": WINDOW, "limit": 10, "offset": 20 }));
        assert_eq!(last.text.matches("state → S").count(), 5);
        assert!(
            last.text.contains("== Ann Lee (25, continued)"),
            "{}",
            last.text
        );
        assert!(!last.text.contains("call again"), "{}", last.text);
    }

    #[test]
    fn the_answer_stays_inside_the_size_budget() {
        let route: Route = Box::new(|url| {
            if url.contains("/TaskHistories?") {
                items(
                    (0..1500)
                        .map(|i| {
                            let mut row = history(
                                i + 1,
                                (1, "Ann"),
                                "2025-03-01T10:00:00+01:00",
                                Some(&format!("S{i}")),
                            );
                            row["Name"] = json!("x".repeat(60));
                            row
                        })
                        .collect(),
                )
            } else {
                items(vec![])
            }
        });
        let (result, _) = run(route, json!({ "since": WINDOW, "limit": 500 }));
        assert!(
            result.text.len() <= MAX_RESPONSE_BYTES,
            "{}",
            result.text.len()
        );
        assert!(
            result.text.contains("call again with offset="),
            "no continuation hint"
        );
    }

    #[test]
    fn a_source_that_fails_is_named_and_the_rest_still_answers() {
        let route: Route = Box::new(|url| {
            if url.contains("/Comments?") {
                Some((500, json!({ "Message": "boom" })))
            } else if url.contains("/TaskHistories?") {
                items(vec![history(
                    3,
                    (1, "Ann"),
                    "2025-03-01T10:15:00+01:00",
                    Some("Coded"),
                )])
            } else {
                items(vec![])
            }
        });
        let (result, _) = run(route, json!({ "since": WINDOW }));
        assert!(!result.is_error, "{}", result.text);
        assert!(
            result.text.contains("Note: comments not read"),
            "{}",
            result.text
        );
        assert!(result.text.contains("state → Coded"), "{}", result.text);
    }

    #[test]
    fn it_fails_when_nothing_could_be_read() {
        let route: Route = Box::new(|_| Some((500, json!({ "Message": "down" }))));
        let (result, _) = run(route, json!({ "since": WINDOW }));
        assert!(result.is_error);
        assert!(
            result.text.starts_with("Could not read any changes"),
            "{}",
            result.text
        );
    }

    #[test]
    fn bad_dates_and_reversed_windows_are_refused_before_any_request() {
        let (result, seen) = run(Box::new(|_| None), json!({ "since": "last week" }));
        assert!(
            result.is_error && result.text.contains("is not a date"),
            "{}",
            result.text
        );
        let (result, seen2) = run(
            Box::new(|_| None),
            json!({ "since": "2025-03-05", "until": "2025-03-01" }),
        );
        assert!(
            result.text.contains("until is before since"),
            "{}",
            result.text
        );
        assert!(seen.is_empty() && seen2.is_empty());
    }
}
