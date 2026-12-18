//! `dryRun: true` on the cards toolset's writes: the call runs as usual, but every POST and
//! DELETE is held back by `http::dry_run`, and the answer lists what would have been sent.

use serde_json::{Value, json};

use super::ToolResult;
use crate::http::dry_run::Plan;
use crate::schema::{Field, Kind, field};

pub const PARAM: &str = "dryRun";

pub fn dry_run_field() -> Field {
    field(PARAM, Kind::Bool)
        .optional()
        .describe("true: show what would be sent; changes nothing")
}

/// Effects the payloads imply, and the ones Targetprocess adds that a dry run cannot see.
fn side_effects(tool: &str, writes: &[Value]) -> Vec<String> {
    let mut out = Vec::new();
    for w in writes {
        let (method, path) = (w["method"].as_str(), w["path"].as_str().unwrap_or_default());
        if let Some(tags) = w["body"].get("Tags").and_then(Value::as_str) {
            out.push(format!(
                "{path}: replaces every tag with [{tags}] (TagObjects would add instead)"
            ));
        }
        if method == Some("DELETE") {
            out.push(format!("{path}: deletes it"));
        }
    }
    match tool {
        "write_create_card" => out.push(
            "Targetprocess adds default assignees to a new card; the real call removes them, then adds the requested people".into(),
        ),
        "write_set_state" => out.push(
            "a child's state change can move the parent's state; the real call reports it".into(),
        ),
        "write_set_role_effort" => out.push(
            "a task's role effort rolls up into its parent story; the real call reports before and after".into(),
        ),
        "delete_card" => out.push(
            "Targetprocess deletes or detaches child cards; the real call lists each".into(),
        ),
        _ => {}
    }
    out
}

/// The dry-run answer for a call that ran under `http::dry_run::record`.
/// With no write held back, an error is the real answer (a refusal or an unresolved name)
/// and a success is what the real call would say too, since it would send nothing either.
pub fn answer(tool: &str, outcome: ToolResult, plan: Plan) -> ToolResult {
    if plan.writes.is_empty() {
        return outcome;
    }
    let mut out = json!({
        "dryRun": true,
        "tool": tool,
        "note": "Nothing was sent.",
        "wouldSend": plan.writes,
    });
    if !plan.resolved.is_empty() {
        out["resolved"] = json!(plan.resolved);
    }
    let effects = side_effects(tool, &plan.writes);
    if !effects.is_empty() {
        out["sideEffects"] = json!(effects);
    }
    if outcome.is_error {
        let first = outcome.text.lines().next().unwrap_or_default();
        out["stoppedWith"] = json!(first);
        out["stoppedNote"] = json!(
            "Steps after the first write depend on its real answer, so they are not simulated; the real call continues."
        );
    }
    ToolResult {
        text: out.to_string(),
        is_error: false,
    }
}
