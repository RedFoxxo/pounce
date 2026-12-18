//! Dry run: the one place a write is stopped. While a call runs inside [`record`], every
//! POST and DELETE that reaches [`super::Http::request`] is written down instead of sent
//! and answered with an echo; GETs go out as usual, so names still resolve against the
//! real instance. Nothing else in pounce knows about it: a tool needs no dry-run code.

use std::sync::{Arc, Mutex};

use serde_json::{Value, json};

use super::{Body, FormField, Method, Spec};

/// What a dry-run call would have done.
#[derive(Debug, Default, Clone)]
pub struct Plan {
    /// The requests held back, in order: `{method, path, body}`.
    pub writes: Vec<Value>,
    /// Names resolved to ids on the way, e.g. `user "Ann" -> 12 Ann Lee`.
    pub resolved: Vec<String>,
}

tokio::task_local! {
    static PLAN: Arc<Mutex<Plan>>;
}

/// Runs `work` with writes held back; returns its output and the plan.
pub async fn record<F: Future>(work: F) -> (F::Output, Plan) {
    let plan = Arc::new(Mutex::new(Plan::default()));
    let output = PLAN.scope(plan.clone(), work).await;
    let plan = plan.lock().unwrap_or_else(|e| e.into_inner()).clone();
    (output, plan)
}

/// True inside [`record`].
pub fn active() -> bool {
    PLAN.try_with(|_| ()).is_ok()
}

/// Notes a name resolved to an id (once); a no-op outside a dry run.
pub fn resolved(kind: &str, input: &str, id: i64, name: &str) {
    let _ = PLAN.try_with(|plan| {
        let line = format!("{kind} \"{}\" -> {id} {name}", input.trim());
        let mut plan = plan.lock().unwrap_or_else(|e| e.into_inner());
        if !plan.resolved.contains(&line) {
            plan.resolved.push(line);
        }
    });
}

/// Inside a dry run, a write is recorded and answered; `None` means send it.
pub(super) fn intercept(spec: &Spec) -> Option<Value> {
    if spec.method == Method::Get {
        return None;
    }
    let body = match &spec.body {
        Body::Empty => Value::Null,
        Body::Json(v) => v.clone(),
        Body::Form(fields) => {
            let parts: Vec<Value> = fields
                .iter()
                .map(|f| match f {
                    FormField::Text { name, value } => json!({ name: value }),
                    FormField::File {
                        name,
                        filename,
                        content_type,
                        bytes,
                    } => json!({
                        name: format!("{filename} ({content_type}, {} bytes)", bytes.len())
                    }),
                })
                .collect();
            json!({ "upload": parts })
        }
    };
    let path = percent_encoding::percent_decode_str(&spec.path)
        .decode_utf8()
        .map(|p| p.into_owned())
        .unwrap_or_else(|_| spec.path.clone());
    let entry = json!({ "method": spec.method.as_str(), "path": path, "body": body });
    PLAN.try_with(|plan| {
        plan.lock()
            .unwrap_or_else(|e| e.into_inner())
            .writes
            .push(entry);
        // The answer a write gets: the entity as sent (with an Id when it had none), or nothing.
        match (&spec.method, &spec.body) {
            _ if spec.expect_text => Value::String(String::new()),
            (Method::Post, Body::Json(Value::Object(sent))) => {
                let mut echo = sent.clone();
                echo.entry("Id").or_insert(json!(0));
                Value::Object(echo)
            }
            _ => Value::Null,
        }
    })
    .ok()
}
