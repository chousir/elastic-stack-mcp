//! Tool implementations, kept free of MCP plumbing so they can be unit tested.

pub mod catalog;
pub mod correlation;
pub mod esql;
pub mod values;

use serde_json::Value;

use crate::{
    config::{Catalog, ProtocolDef},
    es_client::EsError,
    esql_guard::Rejection,
};

#[derive(Debug, thiserror::Error)]
pub enum ToolError {
    /// Refused before reaching Elasticsearch; the message tells the model how
    /// to fix the call and `rule` labels the rejection metric.
    #[error("{message}")]
    Rejected { rule: &'static str, message: String },
    #[error(transparent)]
    Es(#[from] EsError),
}

impl ToolError {
    pub fn invalid(message: impl Into<String>) -> Self {
        Self::Rejected {
            rule: "invalid_argument",
            message: message.into(),
        }
    }
}

impl From<Rejection> for ToolError {
    fn from(r: Rejection) -> Self {
        Self::Rejected {
            rule: r.rule,
            message: r.message,
        }
    }
}

/// Successful tool output: Markdown text plus the row count for auditing.
pub struct ToolOutput {
    pub text: String,
    pub rows: usize,
}

/// Looks up a protocol by (case-insensitive) name.
pub fn protocol<'a>(
    catalog: &'a Catalog,
    name: &str,
) -> Result<(String, &'a ProtocolDef), ToolError> {
    let key = name.trim().to_ascii_lowercase();
    match catalog.protocols.get(&key) {
        Some(def) => Ok((key, def)),
        None => Err(ToolError::invalid(format!(
            "未知的協定 `{name}`。可用的協定：{}",
            catalog.protocol_names()
        ))),
    }
}

/// Field names a tool may interpolate into ES|QL (inside backticks).
pub fn validate_field_name(field: &str) -> Result<(), ToolError> {
    if crate::config::is_field_name(field) {
        Ok(())
    } else {
        Err(ToolError::invalid(format!(
            "欄位名稱 `{field}` 只能包含英數字與 _ . @ -。"
        )))
    }
}

/// Header lines listing ES|QL warnings (values that failed to convert and
/// became null, truncated multi-values…). Escaped: they can quote data.
pub fn warnings_note(warnings: &[String]) -> String {
    if warnings.is_empty() {
        return String::new();
    }
    let mut out =
        "> ⚠️ Elasticsearch 警告（可能影響結果，例如轉換失敗的值會變成空值；下結論前要考慮）：\n"
            .to_owned();
    for warning in warnings {
        out.push_str(&format!(
            ">   - {}\n",
            crate::formatter::escape_cell(warning, 300)
        ));
    }
    out
}

/// Text form of one ES|QL value. Integers keep full precision (e.g. `flow_id`),
/// multi-valued fields are joined.
pub fn cell_text(value: &Value) -> String {
    match value {
        Value::Null => String::new(),
        Value::String(s) => s.clone(),
        Value::Array(items) => format!(
            "[{}]",
            items.iter().map(cell_text).collect::<Vec<_>>().join(", ")
        ),
        other => other.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn cell_text_keeps_integer_precision_and_joins_arrays() {
        let flow_id: Value = serde_json::from_str("1234567890123456789").unwrap();
        assert_eq!(cell_text(&flow_id), "1234567890123456789");
        assert_eq!(cell_text(&json!(["a", 1, null])), "[a, 1, ]");
        assert_eq!(cell_text(&Value::Null), "");
        assert_eq!(cell_text(&json!(true)), "true");
    }

    #[test]
    fn field_names_are_restricted() {
        assert!(validate_field_name("alert.signature_id").is_ok());
        assert!(validate_field_name("@timestamp").is_ok());
        for bad in ["", "a`b", "a b", "a,b", "a|b"] {
            assert!(validate_field_name(bad).is_err(), "{bad}");
        }
    }
}
