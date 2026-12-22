//! Replays the tool transcripts recorded from the TypeScript build
//! (`tests/golden/transcripts/`): every tool call with its arguments, every request
//! it sent to Targetprocess with the answer it got, and the tool's result. pounce
//! must send the same requests (in any order within a call) and give the same
//! answers. Tests that drove the context directly or overlapped calls are skipped
//! here and covered by unit tests instead.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde_json::{Value, json};

use crate::config::Config;
use crate::http::{Body, BoxFuture, FormField, Request, Response, Transport};
use crate::tools::{self, Clock, TOOLSETS, Toolset, context};

const BASE: &str = "https://tp.example";
const TOKEN: &str = "test-token-0000";

/// Equal JSON, numbers compared by value (6 and 6.0) and objects in any key order.
pub fn same(a: &Value, b: &Value) -> bool {
    match (a, b) {
        (Value::Number(x), Value::Number(y)) => x.as_f64() == y.as_f64(),
        (Value::Array(x), Value::Array(y)) => {
            x.len() == y.len() && x.iter().zip(y).all(|(p, q)| same(p, q))
        }
        (Value::Object(x), Value::Object(y)) => {
            x.len() == y.len() && x.iter().all(|(k, v)| y.get(k).is_some_and(|w| same(v, w)))
        }
        _ => a == b,
    }
}

/// A recorded request with its answer.
#[derive(Debug, Clone)]
struct Exchange {
    method: String,
    path: String,
    query: Vec<(String, String)>,
    body: Value,
    response: Value,
}

impl Exchange {
    fn from_event(e: &Value) -> Self {
        let mut query: Vec<(String, String)> = e["query"]
            .as_array()
            .into_iter()
            .flatten()
            .map(|p| {
                (
                    p[0].as_str().unwrap_or_default().to_string(),
                    p[1].as_str().unwrap_or_default().to_string(),
                )
            })
            .collect();
        query.sort();
        Exchange {
            method: e["method"].as_str().unwrap_or_default().to_string(),
            path: e["path"].as_str().unwrap_or_default().to_string(),
            query,
            body: e["body"].clone(),
            response: e["response"].clone(),
        }
    }

    fn describe(&self) -> String {
        let query: Vec<String> = self.query.iter().map(|(k, v)| format!("{k}={v}")).collect();
        let body = if self.body.is_null() {
            String::new()
        } else {
            format!(" {}", self.body)
        };
        format!("{} {}?{}{body}", self.method, self.path, query.join("&"))
    }
}

/// The request as the transcript keeps it.
fn recorded_form(request: &Request) -> Exchange {
    let url = url::Url::parse(&request.url).expect("pounce builds valid URLs");
    let mut query: Vec<(String, String)> = url
        .query_pairs()
        .map(|(k, v)| (k.into_owned(), v.into_owned()))
        .collect();
    query.sort();
    let body = match &request.body {
        Body::Empty => Value::Null,
        Body::Json(v) => json!({ "json": v }),
        Body::Form(fields) => {
            use base64::Engine;
            let fields: Vec<Value> = fields
                .iter()
                .map(|f| match f {
                    FormField::Text { name, value } => json!({ "name": name, "value": value }),
                    FormField::File {
                        name,
                        filename,
                        content_type,
                        bytes,
                    } => json!({
                        "name": name,
                        "filename": filename,
                        "type": content_type,
                        "base64": base64::engine::general_purpose::STANDARD.encode(bytes),
                    }),
                })
                .collect();
            json!({ "form": fields })
        }
    };
    Exchange {
        method: request.method.as_str().to_string(),
        path: url.path().to_string(),
        query,
        body,
        response: Value::Null,
    }
}

/// Answers from the exchanges recorded for the current call, each once.
#[derive(Default)]
struct Replay {
    expected: Mutex<Vec<(Exchange, bool)>>,
    unexpected: Mutex<Vec<String>>,
    /// Every POST and DELETE that reached the transport.
    writes: Mutex<Vec<String>>,
}

#[derive(Clone)]
struct Shared(Arc<Replay>);

impl Transport for Shared {
    fn send(
        &self,
        request: Request,
        _timeout: Duration,
    ) -> BoxFuture<'_, Result<Response, String>> {
        Box::pin(async move {
            let got = recorded_form(&request);
            if got.method != "GET" {
                self.0.writes.lock().unwrap().push(got.describe());
            }
            let mut expected = self.0.expected.lock().unwrap();
            let hit = expected.iter_mut().find(|(e, used)| {
                !*used
                    && e.method == got.method
                    && e.path == got.path
                    && e.query == got.query
                    && same(&e.body, &got.body)
            });
            let Some((exchange, used)) = hit else {
                self.0.unexpected.lock().unwrap().push(got.describe());
                return Ok(Response {
                    status: 599,
                    location: None,
                    retry_after: None,
                    body: Ok(format!("UNSTUBBED {}", got.describe())),
                });
            };
            *used = true;
            let r = &exchange.response;
            if let Some(reason) = r.get("networkError").and_then(Value::as_str) {
                return Err(format!("TypeError: {reason}"));
            }
            let location = r["headers"]
                .as_object()
                .and_then(|h| h.iter().find(|(k, _)| k.eq_ignore_ascii_case("location")))
                .and_then(|(_, v)| v.as_str())
                .map(str::to_string);
            Ok(Response {
                status: r["status"].as_u64().unwrap_or(200) as u16,
                location,
                retry_after: None,
                body: Ok(r["text"].as_str().unwrap_or_default().to_string()),
            })
        })
    }
}

fn toolsets(config: &Value) -> Option<Vec<Toolset>> {
    let names = config.get("toolsets")?.as_array()?;
    Some(
        TOOLSETS
            .into_iter()
            .filter(|t| names.iter().any(|n| n.as_str() == Some(t.name())))
            .collect(),
    )
}

struct Server {
    ctx: tools::Ctx,
    tools: Vec<tools::Tool>,
    replay: Arc<Replay>,
}

fn start(settings: &Value, live_catalog: bool, now_ms: i64) -> Server {
    let mut config = Config::new(BASE, TOKEN);
    config.default_project_id = settings.get("defaultProjectId").and_then(Value::as_i64);
    config.default_team_id = settings.get("defaultTeamId").and_then(Value::as_i64);
    config.toolsets = toolsets(settings);
    let sets = config.toolsets.clone().unwrap_or(TOOLSETS.to_vec());
    let replay = Arc::new(Replay::default());
    let catalog =
        (!live_catalog).then(|| crate::catalog::Provider::fixed(crate::catalog::snapshot()));
    let ctx = context::context(
        config,
        context::Options {
            transport: Box::new(Shared(replay.clone())),
            log: Arc::new(|_| {}),
            clock: Clock::fixed(now_ms),
            catalog,
            settle_delays_ms: vec![0],
        },
    );
    Server {
        ctx,
        tools: tools::tools_for(&sets),
        replay,
    }
}

/// The answer must be the same text: what the model reads, key order and number
/// formatting included.
fn result_matches(want: &Value, got: &tools::ToolResult) -> bool {
    want["isError"].as_bool().unwrap_or(false) == got.is_error
        && want["text"].as_str().unwrap_or_default() == got.text
}

/// Replays one transcript file; `Err` lists every difference.
async fn replay_file(name: &str) -> Result<usize, Vec<String>> {
    replay_file_as(name, false, &mut Vec::new()).await
}

/// With `dry_run`, replays only the cards toolset's write and delete calls, each with
/// `dryRun: true`, and fails if any POST or DELETE reaches the transport.
/// Returns how many calls ran that way.
async fn replay_file_as(
    name: &str,
    dry_run: bool,
    answers: &mut Vec<(String, String)>,
) -> Result<usize, Vec<String>> {
    let path = format!(
        "{}/tests/golden/transcripts/{name}.json",
        env!("CARGO_MANIFEST_DIR")
    );
    let file: Value = serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
    let now_ms = chrono::DateTime::parse_from_rfc3339(file["now"].as_str().unwrap())
        .unwrap()
        .timestamp_millis();
    let mut problems = Vec::new();
    let mut replayed = 0;
    for test in file["tests"].as_array().unwrap() {
        if test["direct"] == true || test["concurrent"] == true {
            continue;
        }
        replayed += 1;
        let mut label = test["name"].as_str().unwrap_or_default().to_string();
        let events = test["events"].as_array().unwrap();
        let mut current: Option<Server> = None;
        let mut i = 0;
        while i < events.len() {
            let e = &events[i];
            match e["type"].as_str().unwrap_or_default() {
                "test" => label = e["name"].as_str().unwrap_or_default().to_string(),
                "harness" => {
                    current = Some(start(&e["config"], e["liveCatalog"] == true, now_ms));
                }
                "listTools" => {
                    let s = current.as_ref().expect("a harness comes first");
                    let listed = tools::list(&s.tools);
                    if !same(&listed["tools"], &e["tools"]) {
                        problems.push(format!("{name} > {label}: tools/list differs"));
                    }
                }
                "call" => {
                    let s = current.as_ref().expect("a harness comes first");
                    let tool = e["tool"].as_str().unwrap_or_default();
                    let mut j = i + 1;
                    if dry_run {
                        let mut reads = Vec::new();
                        while events[j]["type"] == "http" {
                            if events[j]["method"] == "GET" {
                                reads.push((Exchange::from_event(&events[j]), false));
                            }
                            j += 1;
                        }
                        *s.replay.expected.lock().unwrap() = reads;
                        let has_flag = s
                            .tools
                            .iter()
                            .any(|t| t.name == tool && t.fields.iter().any(|f| f.name == "dryRun"));
                        if has_flag && e["args"].is_object() {
                            replayed += 1;
                            let mut args = e["args"].clone();
                            args["dryRun"] = json!(true);
                            let got = tools::call(&s.ctx, &s.tools, tool, &args).await;
                            answers.push((format!("{label} {tool}"), got.text.clone()));
                            for w in s.replay.writes.lock().unwrap().drain(..) {
                                problems.push(format!("{name} > {label}: {tool} sent {w}"));
                            }
                            if !got.is_error && !got.text.contains("\"dryRun\":true") {
                                // No write was needed: the answer is the real one.
                                let wrote = events[i + 1..j]
                                    .iter()
                                    .any(|h| h["type"] == "http" && h["method"] != "GET");
                                if wrote && !got.text.contains("\"already") {
                                    problems.push(format!(
                                        "{name} > {label}: {tool} {args} answered without a plan: {}",
                                        got.text
                                    ));
                                }
                            }
                        }
                        i = j;
                        i += 1;
                        continue;
                    }
                    let mut batch = Vec::new();
                    while events[j]["type"] == "http" {
                        batch.push((Exchange::from_event(&events[j]), false));
                        j += 1;
                    }
                    let want = &events[j];
                    *s.replay.expected.lock().unwrap() = batch;
                    let got = tools::call(&s.ctx, &s.tools, tool, &e["args"]).await;
                    let mut lines = Vec::new();
                    for u in s.replay.unexpected.lock().unwrap().drain(..) {
                        lines.push(format!("  unexpected request: {u}"));
                    }
                    for (x, used) in s.replay.expected.lock().unwrap().iter() {
                        if !used {
                            lines.push(format!("  missing request: {}", x.describe()));
                        }
                    }
                    if !result_matches(want, &got) {
                        lines.push(format!(
                            "  result differs\n    want: {}\n    got:  {}",
                            want["text"].as_str().unwrap_or_default(),
                            got.text
                        ));
                    }
                    if !lines.is_empty() {
                        problems.push(format!(
                            "{name} > {label}: {tool} {}\n{}",
                            e["args"],
                            lines.join("\n")
                        ));
                    }
                    i = j;
                }
                _ => {}
            }
            i += 1;
        }
    }
    if problems.is_empty() {
        Ok(replayed)
    } else {
        Err(problems)
    }
}

/// Dry run holds every write back, across all recorded write and delete calls.
#[tokio::test]
async fn dry_run_sends_no_write_for_any_recorded_call() {
    let mut calls = 0;
    for file in [
        "tools/workflow-write",
        "tools/workflow-delete",
        "tools/acceptance",
        "tools/extras",
    ] {
        match replay_file_as(file, true, &mut Vec::new()).await {
            Ok(n) => calls += n,
            Err(problems) => panic!("{}", problems.join("\n")),
        }
    }
    assert!(calls > 30, "only {calls} calls were replayed as dry runs");
}

/// The dry-run answers of a transcript file, as `(test name + tool, text)`.
async fn dry_answers(file: &str) -> Vec<(String, String)> {
    let mut answers = Vec::new();
    replay_file_as(file, true, &mut answers)
        .await
        .unwrap_or_else(|p| panic!("{}", p.join("\n")));
    answers
}

fn answer_of(answers: &[(String, String)], label: &str, tool: &str) -> Value {
    let (_, text) = answers
        .iter()
        .find(|(l, _)| l.contains(label) && l.ends_with(tool))
        .unwrap_or_else(|| panic!("no {tool} call labelled {label}"));
    serde_json::from_str(text).unwrap_or_else(|_| panic!("not JSON: {text}"))
}

#[tokio::test]
async fn a_dry_run_says_what_would_be_sent_and_how_names_resolved() {
    let answers = dry_answers("tools/workflow-write").await;

    let state = answer_of(&answers, "moves the card", "write_set_state");
    assert_eq!(state["dryRun"], true);
    assert_eq!(state["note"], "Nothing was sent.");
    let sent = state["wouldSend"].as_array().unwrap();
    assert_eq!(sent[0]["method"], "POST");
    assert!(sent[0]["path"].as_str().unwrap().contains("36406"));
    assert!(state["sideEffects"][0].as_str().unwrap().contains("parent"));

    let exclusive = answer_of(&answers, "exclusive removes only the o", "write_assign");
    let methods: Vec<&str> = exclusive["wouldSend"]
        .as_array()
        .unwrap()
        .iter()
        .map(|w| w["method"].as_str().unwrap())
        .collect();
    assert!(
        methods.contains(&"DELETE") && methods.contains(&"POST"),
        "{methods:?}"
    );
    assert!(
        exclusive["resolved"][0]
            .as_str()
            .unwrap()
            .starts_with("user \"giorgia@example.com\" -> "),
        "{}",
        exclusive["resolved"]
    );

    let create = answer_of(
        &answers,
        "inherits the project, clears default ass",
        "write_create_card",
    );
    assert_eq!(create["wouldSend"][0]["path"], "/api/v1/Tasks");
    assert!(create["wouldSend"][0]["body"]["Name"] == "Write the endpoint");
    assert!(
        create["sideEffects"]
            .to_string()
            .contains("default assignees")
    );
    assert!(create["resolved"].to_string().contains("-> 447 Core Team"));
}

#[tokio::test]
async fn a_dry_run_refused_before_any_write_gives_the_real_refusal() {
    let answers = dry_answers("tools/workflow-write").await;
    let (_, text) = answers
        .iter()
        .find(|(l, _)| l.contains("fails before posting when no project res"))
        .unwrap();
    assert!(!text.contains("\"dryRun\""), "{text}");
    assert!(text.contains("project"), "{text}");
}

macro_rules! replays {
    ($($test:ident => $file:literal),* $(,)?) => {$(
        #[tokio::test]
        async fn $test() {
            if let Err(problems) = replay_file($file).await {
                panic!("{} difference(s):\n\n{}", problems.len(), problems.join("\n\n"));
            }
        }
    )*};
}

replays! {
    generic => "tools/generic",
    extras => "tools/extras",
    workflow_read => "tools/workflow-read",
    workflow_write => "tools/workflow-write",
    workflow_delete => "tools/workflow-delete",
    acceptance => "tools/acceptance",
    coverage => "tools/coverage",
    server_tools => "server",
}

#[test]
fn same_ignores_key_order_and_number_form() {
    assert!(same(
        &json!({ "a": 6, "b": [1.5] }),
        &json!({ "b": [1.5], "a": 6.0 })
    ));
    assert!(!same(&json!({ "a": 6 }), &json!({ "a": 6, "b": null })));
}

/// Answers every request with project 42 in process 7, and records what is written.
struct ProjectOnly(Arc<Mutex<Vec<String>>>);

impl Transport for ProjectOnly {
    fn send(
        &self,
        request: Request,
        _timeout: Duration,
    ) -> BoxFuture<'_, Result<Response, String>> {
        Box::pin(async move {
            let got = recorded_form(&request);
            if got.method != "GET" {
                self.0.lock().unwrap().push(got.describe());
            }
            let project = json!({ "Id": 42, "Name": "Website", "Process": { "Id": 7 } });
            let body = json!({
                "ResourceType": "Project", "Id": 42, "Name": "Website", "Project": project,
                "EntityType": { "Id": 1, "Name": "Project" },
            });
            Ok(Response {
                status: 200,
                location: None,
                retry_after: None,
                body: Ok(body.to_string()),
            })
        })
    }
}

/// `Generals/{id}` also finds projects, programs and teams: the card tools must not become a
/// way around the `admin_` tier.
#[tokio::test]
async fn card_tools_refuse_administration_resources_before_any_write() {
    let writes = Arc::new(Mutex::new(Vec::new()));
    let ctx = context::context(
        Config::new(BASE, TOKEN),
        context::Options {
            transport: Box::new(ProjectOnly(writes.clone())),
            log: Arc::new(|_| {}),
            clock: Clock::fixed(0),
            catalog: Some(crate::catalog::Provider::fixed(crate::catalog::snapshot())),
            settle_delays_ms: vec![0],
        },
    );
    let tools = tools::tools_for(&TOOLSETS);
    for (tool, args) in [
        (
            "write_update_card",
            json!({ "id": 42, "fields": { "IsActive": false } }),
        ),
        ("write_update_card", json!({ "id": 42, "name": "Renamed" })),
        (
            "write_set_custom_fields",
            json!({ "id": 42, "fields": { "Budget": 1 } }),
        ),
        ("write_set_state", json!({ "id": 42, "state": "Done" })),
        (
            "write_set_role_effort",
            json!({ "id": 42, "efforts": [{ "role": "Developer", "effort": 1 }] }),
        ),
        ("write_team", json!({ "id": 42, "add": ["Web"] })),
    ] {
        let got = tools::call(&ctx, &tools, tool, &args).await;
        assert!(got.is_error, "{tool}: {}", got.text);
        assert!(
            got.text.contains("use admin_update"),
            "{tool}: {}",
            got.text
        );
    }
    assert!(
        writes.lock().unwrap().is_empty(),
        "{:?}",
        writes.lock().unwrap()
    );
}
