//! Tools, grouped by tier and toolset. The name prefix is the permission contract
//! (`read_` / `write_` / `delete_` / `admin_`); tool names, parameter names and env
//! vars are a contract with the Mamami plugin (approval rules, skills).

pub mod context;
pub mod dry_run;
pub mod generic;
pub mod params;
pub mod respond;
pub mod workflow;

pub use context::{Clock, Ctx};
pub use respond::{Answer, ToolResult, cap_response, failed, failure, invalid, success};

use serde_json::{Value, json};

use crate::http::BoxFuture;
use crate::schema::{self, Args, Field};

pub type Handler = for<'a> fn(&'a Ctx, Args) -> BoxFuture<'a, Answer>;

pub struct Tool {
    /// Registered without a `pounce_` prefix; the tier prefix is the permission contract.
    pub name: &'static str,
    pub description: &'static str,
    pub fields: Vec<Field>,
    pub handler: Handler,
}

/// A handler from a closure-like block: `handler!(|ctx, args| { ... })`.
macro_rules! handler {
    (|$ctx:ident, $args:ident| $body:block) => {{
        #[allow(unused_variables)]
        fn handle<'a>(
            $ctx: &'a $crate::tools::Ctx,
            $args: $crate::schema::Args,
        ) -> $crate::http::BoxFuture<'a, $crate::tools::Answer> {
            Box::pin(async move $body)
        }
        handle
    }};
}
pub(crate) use handler;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tier {
    Read,
    Write,
    Delete,
    Admin,
}

pub fn tier_of(name: &str) -> Option<Tier> {
    match name.split('_').next() {
        Some("read") => Some(Tier::Read),
        Some("write") => Some(Tier::Write),
        Some("delete") => Some(Tier::Delete),
        Some("admin") => Some(Tier::Admin),
        _ => None,
    }
}

/// Groups of tools a server exposes (`POUNCE_TOOLSETS`): `cards` are the layer 2
/// workflow tools, `raw` the layer 1 catalog tools, `admin` the `admin_` tier.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Toolset {
    Cards,
    Raw,
    Admin,
}

pub const TOOLSETS: [Toolset; 3] = [Toolset::Cards, Toolset::Raw, Toolset::Admin];

impl Toolset {
    pub fn name(self) -> &'static str {
        match self {
            Toolset::Cards => "cards",
            Toolset::Raw => "raw",
            Toolset::Admin => "admin",
        }
    }
}

fn group(set: Toolset) -> Vec<Tool> {
    match set {
        Toolset::Cards => {
            let mut tools = workflow::read::tools();
            tools.extend(workflow::changes::tools());
            tools.extend(workflow::write::tools());
            tools.extend(workflow::delete::tools());
            tools.extend(generic::extras::card_tools());
            for tool in tools
                .iter_mut()
                .filter(|t| matches!(tier_of(t.name), Some(Tier::Write | Tier::Delete)))
            {
                tool.fields.push(dry_run::dry_run_field());
            }
            tools
        }
        Toolset::Raw => {
            let mut tools = generic::read::read_tools();
            tools.extend(generic::write::write_tools());
            tools.extend(generic::write::delete_tools());
            tools.extend(generic::extras::raw_tools());
            tools
        }
        Toolset::Admin => {
            let mut tools = generic::write::admin_tools();
            tools.extend(generic::extras::admin_tools());
            tools
        }
    }
}

/// The tools of the given toolsets, in registration order.
pub fn tools_for(sets: &[Toolset]) -> Vec<Tool> {
    let tools: Vec<Tool> = TOOLSETS
        .into_iter()
        .filter(|t| sets.contains(t))
        .flat_map(group)
        .collect();
    for (i, tool) in tools.iter().enumerate() {
        assert!(
            tier_of(tool.name).is_some(),
            "Tool \"{}\" has no tier prefix (read_/write_/delete_/admin_)",
            tool.name
        );
        assert!(
            tools[..i].iter().all(|t| t.name != tool.name),
            "Tool \"{}\" is registered twice",
            tool.name
        );
    }
    tools
}

/// Writes outside the `delete_` tier that can still destroy data: they remove or replace
/// what is there (an assignment, a team, tags, a field value, a stored key). Every other write
/// only adds.
const DESTRUCTIVE: [&str; 9] = [
    "admin_delete",
    "admin_collection_remove",
    "write_assign",
    "write_unassign",
    "write_team",
    "write_update_card",
    "write_update",
    "write_bulk",
    "write_storage",
];

/// Writes that give the same result when repeated with the same arguments.
const IDEMPOTENT: [&str; 3] = [
    "write_set_state",
    "write_set_role_effort",
    "write_set_custom_fields",
];

/// The `tools/list` answer. Every tool says whether it only reads or may destroy
/// data; none reaches beyond the one Targetprocess instance (not open world).
pub fn list(tools: &[Tool]) -> Value {
    let listed: Vec<Value> = tools
        .iter()
        .map(|t| {
            let annotations = match tier_of(t.name) {
                Some(Tier::Read) => json!({ "readOnlyHint": true, "openWorldHint": false }),
                tier => {
                    let mut hints = json!({
                        "destructiveHint": tier == Some(Tier::Delete) || DESTRUCTIVE.contains(&t.name),
                        "openWorldHint": false,
                    });
                    if IDEMPOTENT.contains(&t.name) {
                        hints["idempotentHint"] = json!(true);
                    }
                    hints
                }
            };
            json!({
                "name": t.name,
                "description": t.description,
                "inputSchema": schema::input_schema(&t.fields),
                "annotations": annotations,
            })
        })
        .collect();
    json!({ "tools": listed })
}

/// The parameters naming the cards a tool writes to; calls on the same card run one at a time.
fn card_params(tool: &str) -> &'static [&'static str] {
    match tool {
        "write_set_state"
        | "write_assign"
        | "write_unassign"
        | "write_set_role_effort"
        | "write_set_custom_fields"
        | "write_team"
        | "write_comment"
        | "write_log_time"
        | "write_follow"
        | "write_attachment"
        | "write_update"
        | "delete_card"
        | "delete_entity" => &["id"],
        "write_update_card" => &["id", "parent"],
        "write_relate" | "delete_relation" => &["id", "to"],
        "write_create_card" => &["parent"],
        "write_test_cases" | "write_test_run" => &["testPlan"],
        _ => &[],
    }
}

/// Validates the arguments and runs the tool. Never fails: every outcome is an answer.
pub async fn call(ctx: &Ctx, tools: &[Tool], name: &str, args: &Value) -> ToolResult {
    let Some(tool) = tools.iter().find(|t| t.name == name) else {
        return ToolResult {
            text: format!("MCP error -32602: Tool {name} not found"),
            is_error: true,
        };
    };
    match schema::validate(&tool.fields, args) {
        Err(problems) => ToolResult {
            text: format!(
                "MCP error -32602: Input validation error: Invalid arguments for tool {name}: {problems}"
            ),
            is_error: true,
        },
        Ok(args) => {
            // Domain rule 8: writes to one card are sequential, also across concurrent calls.
            let cards: Vec<i64> = card_params(name)
                .iter()
                .filter_map(|p| args.opt_id(p))
                .collect();
            let _held = ctx.lock_cards(&cards).await;
            let dry =
                tool.fields.iter().any(|f| f.name == dry_run::PARAM) && args.bool(dry_run::PARAM);
            let run = (tool.handler)(ctx, args);
            let outcome = if dry {
                let (outcome, plan) = crate::http::dry_run::record(run).await;
                dry_run::answer(name, outcome.unwrap_or_else(|early| early), plan)
            } else {
                run.await.unwrap_or_else(|early| early)
            };
            cap_response(outcome)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `tools/list` is a contract with the Mamami plugin (approval rules, skills) and
    /// with every model prompt: a change is deliberate and updates the golden file.
    #[test]
    fn lists_the_released_tools() {
        let golden: Value =
            serde_json::from_str(include_str!("../../tests/golden/tools.json")).unwrap();
        let listed = list(&tools_for(&TOOLSETS));
        let (want, got) = (
            golden.as_array().unwrap(),
            listed["tools"].as_array().unwrap(),
        );
        let names = |tools: &[Value]| -> Vec<String> {
            tools
                .iter()
                .map(|t| t["name"].as_str().unwrap().to_string())
                .collect()
        };
        assert_eq!(names(got), names(want));
        for (g, w) in got.iter().zip(want) {
            assert!(
                crate::replay::same(g, w),
                "{} differs:\n got: {g}\nwant: {w}",
                w["name"]
            );
        }
    }

    #[test]
    fn exposes_only_the_configured_toolsets() {
        let cards = tools_for(&[Toolset::Cards]);
        assert!(cards.iter().all(|t| tier_of(t.name) != Some(Tier::Admin)));
        assert!(cards.iter().any(|t| t.name == "read_card"));
        assert!(cards.iter().all(|t| t.name != "read_query"));
        let admin = tools_for(&[Toolset::Admin]);
        assert!(admin.iter().all(|t| tier_of(t.name) == Some(Tier::Admin)));
    }

    #[test]
    fn every_tool_has_a_tier_prefix_no_pounce_prefix_and_a_unique_name() {
        let tools = tools_for(&TOOLSETS);
        for (i, t) in tools.iter().enumerate() {
            assert!(tier_of(t.name).is_some(), "{}", t.name);
            assert!(!t.name.starts_with("pounce_"), "{}", t.name);
            assert!(tools[..i].iter().all(|u| u.name != t.name), "{}", t.name);
        }
    }

    #[test]
    fn reads_are_read_only_and_only_removals_and_replacements_are_destructive() {
        for t in list(&tools_for(&TOOLSETS))["tools"].as_array().unwrap() {
            let name = t["name"].as_str().unwrap();
            let a = &t["annotations"];
            assert_eq!(a["openWorldHint"], false, "{name}");
            if name.starts_with("read_") {
                assert_eq!(a["readOnlyHint"], true, "{name}");
                assert!(a.get("destructiveHint").is_none(), "{name}");
            } else {
                assert!(a.get("readOnlyHint").is_none(), "{name}");
                let removes = name.starts_with("delete_") || DESTRUCTIVE.contains(&name);
                assert_eq!(a["destructiveHint"], removes, "{name}");
                assert_eq!(
                    a.get("idempotentHint").is_some(),
                    IDEMPOTENT.contains(&name),
                    "{name}"
                );
            }
        }
    }

    mod serialized {
        use super::super::*;
        use crate::catalog::{Provider, snapshot};
        use crate::config::Config;
        use crate::http::{Request, Response, Transport};
        use std::sync::atomic::{AtomicUsize, Ordering};
        use std::time::Duration;

        struct Down;

        impl Transport for Down {
            fn send(
                &self,
                _request: Request,
                _timeout: Duration,
            ) -> BoxFuture<'_, Result<Response, String>> {
                Box::pin(async { Err("down".to_string()) })
            }
        }

        static RUNNING: AtomicUsize = AtomicUsize::new(0);
        static MOST: AtomicUsize = AtomicUsize::new(0);

        /// A write that takes a while and records how many run at once.
        fn slow_write() -> Tool {
            Tool {
                name: "write_update_card",
                description: "",
                fields: vec![
                    crate::tools::params::id("id"),
                    crate::tools::params::id("other"),
                ],
                handler: handler!(|ctx, args| {
                    let now = RUNNING.fetch_add(1, Ordering::SeqCst) + 1;
                    MOST.fetch_max(now, Ordering::SeqCst);
                    tokio::time::sleep(Duration::from_millis(30)).await;
                    RUNNING.fetch_sub(1, Ordering::SeqCst);
                    success(json!({ "ok": true }))
                }),
            }
        }

        fn ctx() -> Ctx {
            let config = Config {
                base_url: "https://tp.test".into(),
                token: "t".into(),
                default_project_id: None,
                default_team_id: None,
                toolsets: None,
            };
            context::context(
                config,
                context::Options {
                    transport: Box::new(Down),
                    log: Arc::new(|_| {}),
                    clock: Clock::system(),
                    catalog: Some(Provider::fixed(snapshot())),
                    settle_delays_ms: vec![0],
                },
            )
        }

        use std::sync::Arc;

        #[tokio::test]
        async fn writes_to_one_card_run_one_at_a_time_and_other_cards_in_parallel() {
            let (ctx, tools) = (ctx(), vec![slow_write()]);
            let call = |id: i64| {
                let args = json!({ "id": id, "other": 1 });
                let (ctx, tools) = (&ctx, &tools);
                async move { call(ctx, tools, "write_update_card", &args).await }
            };
            tokio::join!(call(7), call(7), call(7));
            assert_eq!(MOST.load(Ordering::SeqCst), 1);
            MOST.store(0, Ordering::SeqCst);
            tokio::join!(call(1), call(2), call(3));
            assert_eq!(MOST.load(Ordering::SeqCst), 3);
        }
    }
}
