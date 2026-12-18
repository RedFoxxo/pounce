//! MCP over stdio: one JSON-RPC message per line. pounce only serves tools, so it answers
//! `initialize`, `server/discover`, `ping`, `tools/list` and `tools/call`; tool calls run
//! concurrently and stop on `notifications/cancelled`.
//!
//! Both eras of the protocol are served. A client of 2025-11-25 or earlier opens with
//! `initialize`; a client of 2026-07-28 or later sends no handshake and names its version in
//! each request's `_meta`, and gets `resultType`, the server's identity and cache hints back.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncRead, AsyncWrite, AsyncWriteExt, BufReader};
use tokio::sync::mpsc;
use tokio::task::AbortHandle;

use crate::tools::{self, Ctx, Tool, ToolResult};

const LATEST_PROTOCOL_VERSION: &str = "2025-11-25";
const SUPPORTED_PROTOCOL_VERSIONS: [&str; 5] = [
    LATEST_PROTOCOL_VERSION,
    "2025-06-18",
    "2025-03-26",
    "2024-11-05",
    "2024-10-07",
];
/// Revisions without the `initialize` handshake: each request names its version in `_meta`.
const STATELESS_PROTOCOL_VERSIONS: [&str; 1] = ["2026-07-28"];
const VERSION_KEY: &str = "io.modelcontextprotocol/protocolVersion";
const SERVER_INFO_KEY: &str = "io.modelcontextprotocol/serverInfo";
const UNSUPPORTED_PROTOCOL_VERSION: i64 = -32022;
/// How long a stateless client may keep the tool list: it never changes while pounce runs.
const LIST_TTL_MS: u64 = 3_600_000;

fn reply(id: Value, result: Value) -> String {
    json!({ "jsonrpc": "2.0", "id": id, "result": result }).to_string()
}

fn error(id: Value, code: i64, message: &str) -> String {
    json!({ "jsonrpc": "2.0", "id": id, "error": { "code": code, "message": message } }).to_string()
}

fn server_info() -> Value {
    json!({ "name": "pounce", "version": env!("CARGO_PKG_VERSION") })
}

/// Every version served: the stateless ones first, then those that open with `initialize`.
fn all_versions() -> Vec<&'static str> {
    STATELESS_PROTOCOL_VERSIONS
        .iter()
        .chain(SUPPORTED_PROTOCOL_VERSIONS.iter())
        .copied()
        .collect()
}

/// The protocol version a request names in its `_meta` (2026-07-28 and later), if any.
fn requested_version(params: &Value) -> Option<&str> {
    params.get("_meta")?.get(VERSION_KEY)?.as_str()
}

/// A result as a stateless request gets it: marked complete and naming the server.
fn stateless(mut result: Value) -> Value {
    result["resultType"] = json!("complete");
    if !result["_meta"].is_object() {
        result["_meta"] = json!({});
    }
    result["_meta"][SERVER_INFO_KEY] = server_info();
    result
}

/// A result that may be cached: a stateless client keeps it for [`LIST_TTL_MS`].
fn cacheable(mut result: Value) -> Value {
    result["ttlMs"] = json!(LIST_TTL_MS);
    result["cacheScope"] = json!("private");
    stateless(result)
}

/// Serves until stdin closes, then waits for the calls still running.
pub async fn serve(ctx: Arc<Ctx>, tools: Arc<Vec<Tool>>) {
    serve_on(tokio::io::stdin(), tokio::io::stdout(), ctx, tools).await;
}

async fn serve_on(
    input: impl AsyncRead + Unpin,
    mut output: impl AsyncWrite + Unpin + Send + 'static,
    ctx: Arc<Ctx>,
    tools: Arc<Vec<Tool>>,
) {
    // The list is built once and says the same on every request.
    let listed = tools::list(&tools);
    let (out, mut lines_out) = mpsc::unbounded_channel::<String>();
    let writer = tokio::spawn(async move {
        while let Some(line) = lines_out.recv().await {
            let written = async {
                output.write_all(line.as_bytes()).await?;
                output.write_all(b"\n").await?;
                output.flush().await
            };
            if written.await.is_err() {
                break;
            }
        }
    });

    // The running tool calls by request id, so `notifications/cancelled` can stop one.
    let running: Arc<Mutex<HashMap<String, AbortHandle>>> = Arc::default();
    let mut lines = BufReader::new(input).lines();
    while let Ok(Some(line)) = lines.next_line().await {
        if line.trim().is_empty() {
            continue;
        }
        let Ok(message) = serde_json::from_str::<Value>(&line) else {
            let _ = out.send(error(Value::Null, -32700, "Parse error"));
            continue;
        };
        // A cancelled call stops and is not answered (MCP: cancellation).
        if message.get("method").and_then(Value::as_str) == Some("notifications/cancelled") {
            if let Some(request_id) = message.get("params").and_then(|p| p.get("requestId"))
                && let Some(call) = running.lock().unwrap().remove(&request_id.to_string())
            {
                call.abort();
            }
            continue;
        }
        // Notifications (no id) and the client's answers (no method) need nothing back.
        let (Some(method), Some(id)) = (
            message.get("method").and_then(Value::as_str),
            message.get("id").cloned(),
        ) else {
            continue;
        };
        let params = message.get("params").cloned().unwrap_or(Value::Null);
        // A version in `_meta` makes the request stateless (2026-07-28); none keeps the old era.
        let modern = match requested_version(&params) {
            Some(asked) if STATELESS_PROTOCOL_VERSIONS.contains(&asked) => true,
            // An older version named in `_meta` is served as that era: no handshake needed.
            Some(asked) if SUPPORTED_PROTOCOL_VERSIONS.contains(&asked) => false,
            Some(asked) if method != "initialize" => {
                let refused = json!({ "jsonrpc": "2.0", "id": id, "error": {
                    "code": UNSUPPORTED_PROTOCOL_VERSION,
                    "message": "Unsupported protocol version",
                    "data": { "supported": all_versions(), "requested": asked },
                } });
                let _ = out.send(refused.to_string());
                continue;
            }
            _ => false,
        };
        match method {
            "server/discover" => {
                let result = json!({
                    "supportedVersions": all_versions(),
                    "capabilities": { "tools": {} },
                });
                let _ = out.send(reply(id, cacheable(result)));
            }
            "initialize" => {
                let asked = params
                    .get("protocolVersion")
                    .and_then(Value::as_str)
                    .unwrap_or("");
                let version = if SUPPORTED_PROTOCOL_VERSIONS.contains(&asked) {
                    asked
                } else {
                    LATEST_PROTOCOL_VERSION
                };
                let result = json!({
                    "protocolVersion": version,
                    "capabilities": { "tools": {} },
                    "serverInfo": server_info(),
                });
                let _ = out.send(reply(id, result));
            }
            // Gone in 2026-07-28, still answered: legacy clients need it.
            "ping" => {
                let _ = out.send(reply(id, json!({})));
            }
            "tools/list" => {
                let result = if modern {
                    cacheable(listed.clone())
                } else {
                    listed.clone()
                };
                let _ = out.send(reply(id, result));
            }
            "tools/call" => {
                let Some(name) = params
                    .get("name")
                    .and_then(Value::as_str)
                    .map(str::to_string)
                else {
                    let _ = out.send(error(
                        id,
                        -32602,
                        "Invalid params: tools/call needs a tool name",
                    ));
                    continue;
                };
                let args = params.get("arguments").cloned().unwrap_or(Value::Null);
                let (ctx, tools, out) = (ctx.clone(), tools.clone(), out.clone());
                // A panic in one tool answers that call with an error instead of leaving it unanswered.
                let call =
                    tokio::spawn(async move { tools::call(&ctx, &tools, &name, &args).await });
                let key = id.to_string();
                running
                    .lock()
                    .unwrap()
                    .insert(key.clone(), call.abort_handle());
                let running = running.clone();
                tokio::spawn(async move {
                    let outcome = call.await;
                    running.lock().unwrap().remove(&key);
                    let result = match outcome {
                        Ok(result) => result,
                        // Cancelled by the client: no answer.
                        Err(e) if e.is_cancelled() => return,
                        Err(_) => ToolResult {
                            text: "pounce: internal error".into(),
                            is_error: true,
                        },
                    };
                    let result = if modern {
                        stateless(result.to_json())
                    } else {
                        result.to_json()
                    };
                    let _ = out.send(reply(id, result));
                });
            }
            _ => {
                let _ = out.send(error(id, -32601, "Method not found"));
            }
        }
    }
    drop(out);
    let _ = writer.await;
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::catalog::{Provider, snapshot};
    use crate::config::Config;
    use crate::http::{BoxFuture, Request, Response, Transport};
    use crate::tools::context::{self, Clock};
    use std::time::Duration;
    use tokio::io::AsyncReadExt;

    /// An instance that cannot be reached.
    struct Down;

    impl Transport for Down {
        fn send(
            &self,
            _request: Request,
            _timeout: Duration,
        ) -> BoxFuture<'_, Result<Response, String>> {
            Box::pin(async { Err("connection refused".to_string()) })
        }
    }

    /// An instance that never answers.
    struct Hang;

    impl Transport for Hang {
        fn send(
            &self,
            _request: Request,
            _timeout: Duration,
        ) -> BoxFuture<'_, Result<Response, String>> {
            Box::pin(std::future::pending())
        }
    }

    /// Writes `requests`, one per line, and returns the answers in id order.
    async fn exchange(requests: &[Value]) -> Vec<Value> {
        exchange_with(Box::new(Down), requests).await
    }

    async fn exchange_with(transport: Box<dyn Transport>, requests: &[Value]) -> Vec<Value> {
        let input: String = requests.iter().map(|r| format!("{r}\n")).collect();
        let config = Config {
            base_url: "https://tp.test".into(),
            token: "t".into(),
            default_project_id: None,
            default_team_id: None,
            toolsets: None,
        };
        let sets = config.exposed_toolsets();
        let ctx = Arc::new(context::context(
            config,
            context::Options {
                transport,
                log: Arc::new(|_| {}),
                clock: Clock::system(),
                catalog: Some(Provider::fixed(snapshot())),
                settle_delays_ms: vec![0],
            },
        ));
        let tools = Arc::new(tools::tools_for(&sets));
        let (output, mut written) = tokio::io::duplex(1 << 20);
        serve_on(input.as_bytes(), output, ctx, tools).await;
        let mut text = String::new();
        written.read_to_string(&mut text).await.unwrap();
        let mut answers: Vec<Value> = text
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect();
        answers.sort_by_key(|a| a["id"].as_u64());
        answers
    }

    fn meta(version: &str) -> Value {
        json!({ "_meta": {
            VERSION_KEY: version,
            "io.modelcontextprotocol/clientCapabilities": {},
        } })
    }

    #[tokio::test]
    async fn a_legacy_client_opens_with_initialize_and_gets_plain_results() {
        let answers = exchange(&[
            json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-06-18","capabilities":{},"clientInfo":{"name":"t","version":"0"}}}),
            json!({"jsonrpc":"2.0","method":"notifications/initialized"}),
            json!({"jsonrpc":"2.0","id":2,"method":"tools/list"}),
        ])
        .await;
        assert_eq!(answers[0]["result"]["protocolVersion"], "2025-06-18");
        assert_eq!(answers[0]["result"]["serverInfo"]["name"], "pounce");
        assert_eq!(answers[0]["result"]["capabilities"], json!({ "tools": {} }));
        assert!(answers[1]["result"]["tools"].is_array());
        assert!(answers[1]["result"].get("resultType").is_none());
    }

    #[tokio::test]
    async fn a_stateless_client_discovers_and_calls_without_a_handshake() {
        let mut list = meta("2026-07-28");
        list["cursor"] = Value::Null;
        let mut call = meta("2026-07-28");
        call["name"] = json!("no_such_tool");
        call["arguments"] = json!({});
        let answers = exchange(&[
            json!({"jsonrpc":"2.0","id":1,"method":"server/discover","params":meta("2026-07-28")}),
            json!({"jsonrpc":"2.0","id":2,"method":"tools/list","params":list}),
            json!({"jsonrpc":"2.0","id":3,"method":"tools/call","params":call}),
        ])
        .await;
        let discovered = &answers[0]["result"];
        assert_eq!(discovered["supportedVersions"], json!(all_versions()));
        assert_eq!(discovered["supportedVersions"][0], "2026-07-28");
        assert_eq!(discovered["capabilities"], json!({ "tools": {} }));
        assert_eq!(discovered["resultType"], "complete");
        assert_eq!(discovered["cacheScope"], "private");
        assert_eq!(discovered["_meta"][SERVER_INFO_KEY]["name"], "pounce");
        let listed = &answers[1]["result"];
        assert!(listed["tools"].is_array());
        assert_eq!(listed["ttlMs"], LIST_TTL_MS);
        assert_eq!(listed["resultType"], "complete");
        let called = &answers[2]["result"];
        assert_eq!(called["isError"], true);
        assert_eq!(called["resultType"], "complete");
        assert_eq!(
            called["_meta"][SERVER_INFO_KEY]["version"],
            env!("CARGO_PKG_VERSION")
        );
    }

    #[tokio::test]
    async fn an_unknown_version_in_meta_is_refused_with_the_supported_ones() {
        let answers = exchange(&[
            json!({"jsonrpc":"2.0","id":1,"method":"tools/list","params":meta("1900-01-01")}),
        ])
        .await;
        let refused = &answers[0]["error"];
        assert_eq!(refused["code"], UNSUPPORTED_PROTOCOL_VERSION);
        assert_eq!(refused["data"]["supported"], json!(all_versions()));
        assert_eq!(refused["data"]["requested"], "1900-01-01");
    }

    #[tokio::test]
    async fn an_older_version_in_meta_is_served_as_that_era() {
        let answers = exchange(&[
            json!({"jsonrpc":"2.0","id":1,"method":"tools/list","params":{"_meta":{VERSION_KEY:"2025-11-25"}}}),
            json!({"jsonrpc":"2.0","id":2,"method":"ping"}),
        ])
        .await;
        assert!(answers[0]["result"]["tools"].is_array());
        assert!(answers[0]["result"].get("resultType").is_none());
        assert_eq!(answers[1]["result"], json!({}));
    }

    #[tokio::test]
    async fn a_cancelled_call_stops_and_is_not_answered() {
        let call = json!({"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"read_card","arguments":{"id":1}}});
        let cancel =
            json!({"jsonrpc":"2.0","method":"notifications/cancelled","params":{"requestId":1}});
        let ping = json!({"jsonrpc":"2.0","id":2,"method":"ping"});
        let answers = tokio::time::timeout(
            Duration::from_secs(10),
            exchange_with(Box::new(Hang), &[call, cancel, ping]),
        )
        .await
        .expect("the cancelled call must stop");
        assert_eq!(answers.len(), 1);
        assert_eq!(answers[0]["id"], 2);
    }
}
