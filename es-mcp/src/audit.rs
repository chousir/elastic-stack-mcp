//! Structured audit records (guardrail G8).
//!
//! Every tool call emits one JSON log line with `target = "audit"` on stdout;
//! the cluster log pipeline ships it to Elasticsearch.

use std::time::Duration;

use serde_json::Value;

pub enum Outcome<'a> {
    Ok { rows: usize },
    Rejected { rule: &'a str, reason: &'a str },
    Failed { error: &'a str },
}

pub fn tool_call(client: &str, tool: &str, args: &Value, outcome: &Outcome<'_>, elapsed: Duration) {
    let elapsed_ms = u64::try_from(elapsed.as_millis()).unwrap_or(u64::MAX);
    let args = args.to_string();
    match outcome {
        Outcome::Ok { rows } => tracing::info!(
            target: "audit", event = "tool_call", client, tool, args, outcome = "ok", rows, elapsed_ms
        ),
        Outcome::Rejected { rule, reason } => tracing::warn!(
            target: "audit", event = "tool_call", client, tool, args, outcome = "rejected", rule, reason, elapsed_ms
        ),
        Outcome::Failed { error } => tracing::error!(
            target: "audit", event = "tool_call", client, tool, args, outcome = "failed", error, elapsed_ms
        ),
    }
}
