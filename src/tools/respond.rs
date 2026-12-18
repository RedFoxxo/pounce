//! How tools answer: compact JSON on success; on failure a one-line summary, then
//! Targetprocess's `status` and raw `body`.

use serde_json::{Map, Value, json};

use crate::http::TpErr;

/// What a tool answers: text, and whether it is an error.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ToolResult {
    pub text: String,
    pub is_error: bool,
}

impl ToolResult {
    pub fn to_json(&self) -> Value {
        let mut result = json!({ "content": [{ "type": "text", "text": self.text }] });
        if self.is_error {
            result["isError"] = json!(true);
        }
        result
    }
}

/// `Err` is an early answer (a failure, or a refusal before anything was sent).
pub type Answer = Result<ToolResult, ToolResult>;

/// Compact JSON success response.
pub fn success(data: Value) -> Answer {
    Ok(ToolResult {
        text: data.to_string(),
        is_error: false,
    })
}

/// The longest answer sent back: about 25k tokens. A client pays for every byte in its context.
pub const MAX_RESPONSE_BYTES: usize = 100_000;

const SHRINK_HINT: &str = "The answer was cut to fit the size limit; narrow it with where/filters, a smaller limit or a shorter include.";

/// Keeps a success answer within [`MAX_RESPONSE_BYTES`]. A JSON object with a list loses items
/// from the end of its longest list and says so (`truncated`, `truncatedBy`, `shown`); anything
/// else becomes a `preview` of its start. Errors pass unchanged.
pub fn cap_response(result: ToolResult) -> ToolResult {
    if result.is_error || result.text.len() <= MAX_RESPONSE_BYTES {
        return result;
    }
    let original = result.text.len();
    let text = match serde_json::from_str::<Value>(&result.text) {
        Ok(Value::Object(root)) => shrink_lists(root, original),
        _ => None,
    }
    .unwrap_or_else(|| {
        let mut end = MAX_RESPONSE_BYTES / 2;
        while !result.text.is_char_boundary(end) {
            end -= 1;
        }
        json!({
            "truncated": true,
            "truncatedBy": "bytes",
            "originalBytes": original,
            "hint": SHRINK_HINT,
            "preview": &result.text[..end],
        })
        .to_string()
    });
    ToolResult {
        text,
        is_error: false,
    }
}

fn shrink_lists(mut root: Map<String, Value>, original: usize) -> Option<String> {
    let (key, items) = root
        .iter()
        .filter_map(|(k, v)| v.as_array().map(|a| (k.clone(), a.clone())))
        .max_by_key(|(_, a)| a.len())?;
    root.insert("truncated".into(), json!(true));
    root.insert("truncatedBy".into(), json!("bytes"));
    root.insert("originalBytes".into(), json!(original));
    root.insert("hint".into(), json!(SHRINK_HINT));
    let with = |n: usize| {
        let mut shown = root.clone();
        shown.insert(key.clone(), Value::Array(items[..n].to_vec()));
        shown.insert("shown".into(), json!(n));
        Value::Object(shown).to_string()
    };
    // The largest count of items that still fits (the size grows with the count).
    let (mut low, mut high) = (0, items.len());
    while low < high {
        let mid = (low + high).div_ceil(2);
        if with(mid).len() <= MAX_RESPONSE_BYTES {
            low = mid;
        } else {
            high = mid - 1;
        }
    }
    let text = with(low);
    (text.len() <= MAX_RESPONSE_BYTES).then_some(text)
}

/// Failure response: a one-line summary, then Targetprocess's `status` and raw
/// `body` when the failure came from a request, then `details` when given.
pub fn failure(
    summary: &str,
    error: Option<&TpErr>,
    extra: Option<&Map<String, Value>>,
) -> ToolResult {
    let mut parts = summary.splitn(2, '\n');
    let mut lines = vec![parts.next().unwrap_or("").to_string()];
    let rest = parts.next().unwrap_or("").trim();
    if !rest.is_empty() {
        lines.push(rest.to_string());
    }
    if let Some(e) = error {
        if !e.message.is_empty() && !summary.contains(&e.message) {
            lines.push(format!("message: {}", e.message));
        }
        lines.push(format!("status: {}", e.status));
        lines.push(format!(
            "body: {}",
            if e.body.is_empty() {
                "(empty)"
            } else {
                &e.body
            }
        ));
        if let Some(request) = &e.request {
            lines.push(format!("request: {request}"));
        }
    }
    if let Some(extra) = extra.filter(|m| !m.is_empty()) {
        lines.push(format!("details: {}", Value::Object(extra.clone())));
    }
    ToolResult {
        text: lines.join("\n"),
        is_error: true,
    }
}

/// `failure` for `map_err`: the summary, then Targetprocess's side.
pub fn failed(summary: impl Into<String>) -> impl FnOnce(TpErr) -> ToolResult {
    let summary = summary.into();
    move |e| failure(&summary, Some(&e), None)
}

/// A call rejected before anything was sent.
pub fn invalid(message: impl AsRef<str>) -> ToolResult {
    failure(&format!("Not sent: {}", message.as_ref()), None, None)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ok(text: String) -> ToolResult {
        ToolResult {
            text,
            is_error: false,
        }
    }

    #[test]
    fn a_small_answer_is_untouched() {
        let small = ok(json!({ "items": [1, 2, 3] }).to_string());
        assert_eq!(cap_response(small.clone()), small);
    }

    #[test]
    fn a_long_list_loses_its_tail_and_says_so() {
        let items: Vec<Value> = (0..20_000)
            .map(|i| json!({ "Id": i, "Name": "x".repeat(20) }))
            .collect();
        let big = ok(json!({ "count": 20_000, "truncated": false, "items": items }).to_string());
        let capped = cap_response(big);
        assert!(capped.text.len() <= MAX_RESPONSE_BYTES);
        let v: Value = serde_json::from_str(&capped.text).unwrap();
        assert_eq!(v["truncated"], true);
        assert_eq!(v["truncatedBy"], "bytes");
        let shown = v["shown"].as_u64().unwrap() as usize;
        assert!(shown > 100 && shown < 20_000);
        assert_eq!(v["items"].as_array().unwrap().len(), shown);
        assert_eq!(v["items"][0]["Id"], 0);
    }

    #[test]
    fn an_oversized_answer_without_a_list_becomes_a_preview() {
        let big = ok(json!({ "Description": "é".repeat(80_000) }).to_string());
        let capped = cap_response(big);
        assert!(capped.text.len() <= MAX_RESPONSE_BYTES);
        let v: Value = serde_json::from_str(&capped.text).unwrap();
        assert_eq!(v["truncatedBy"], "bytes");
        assert!(v["preview"].as_str().unwrap().starts_with('{'));
    }

    #[test]
    fn an_error_is_never_cut() {
        let long = ToolResult {
            text: "x".repeat(MAX_RESPONSE_BYTES + 1),
            is_error: true,
        };
        assert_eq!(cap_response(long.clone()), long);
    }
}
