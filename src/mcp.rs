//! MCP over stdio, spoken by the shared `den` crate (`mcp-den`): both protocol eras,
//! cancellation and panic safety live there. This file wires pounce's tools into it.

use std::sync::Arc;

use crate::tools::{self, Ctx, Tool};

/// pounce's tools as a `den` handler: each call runs `tools::call`, which takes the per-card
/// lock and the dry-run recorder inside the task den gives that call.
struct Pounce {
    ctx: Arc<Ctx>,
    tools: Arc<Vec<Tool>>,
}

impl den::Handler for Pounce {
    async fn call(self: Arc<Self>, call: den::Call) -> den::Reply {
        let result = tools::call(&self.ctx, &self.tools, &call.name, &call.arguments).await;
        result.to_json().into()
    }
}

fn server(tools: &[Tool]) -> den::Server {
    // The list is built once and says the same on every request.
    den::Server::new("pounce", env!("CARGO_PKG_VERSION"), tools::list(tools))
}

/// Serves until stdin closes, then waits for the calls still running.
pub async fn serve(ctx: Arc<Ctx>, tools: Arc<Vec<Tool>>) {
    server(&tools).serve(Arc::new(Pounce { ctx, tools })).await;
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::catalog::{Provider, snapshot};
    use crate::config::Config;
    use crate::http::{BoxFuture, Request, Response, Transport};
    use crate::tools::context::{self, Clock};
    use serde_json::{Value, json};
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
        server(&tools)
            .serve_on(input.as_bytes(), output, Arc::new(Pounce { ctx, tools }))
            .await;
        let mut text = String::new();
        written.read_to_string(&mut text).await.unwrap();
        let mut answers: Vec<Value> = text
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect();
        answers.sort_by_key(|a| a["id"].as_u64());
        answers
    }

    #[tokio::test]
    async fn the_server_names_itself_and_lists_the_tools_pounce_exposes() {
        let answers = exchange(&[
            json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-06-18","capabilities":{},"clientInfo":{"name":"t","version":"0"}}}),
            json!({"jsonrpc":"2.0","method":"notifications/initialized"}),
            json!({"jsonrpc":"2.0","id":2,"method":"tools/list"}),
        ])
        .await;
        assert_eq!(answers[0]["result"]["serverInfo"]["name"], "pounce");
        assert_eq!(
            answers[0]["result"]["serverInfo"]["version"],
            env!("CARGO_PKG_VERSION")
        );
        assert_eq!(answers[0]["result"]["capabilities"], json!({ "tools": {} }));
        assert_eq!(answers[1]["result"]["tools"].as_array().unwrap().len(), 35);
    }

    #[tokio::test]
    async fn an_unknown_tool_is_a_tool_error_not_a_protocol_error() {
        let answers = exchange(&[
            json!({"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"no_such_tool","arguments":{}}}),
        ])
        .await;
        assert_eq!(answers[0]["result"]["isError"], true);
        assert!(answers[0].get("error").is_none());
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
