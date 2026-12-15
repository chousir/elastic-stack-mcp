//! `get_field_catalog`: the live field list of one protocol's indices.
//!
//! Static meaning of fields lives in the `soc-data-catalog` skill; this tool
//! answers "does this field exist, and with what type" from the cluster itself.

use rmcp::schemars::{self, JsonSchema};
use serde::{Deserialize, Serialize};
use serde_json::json;

use super::{ToolError, ToolOutput, protocol};
use crate::{
    config::Catalog,
    es_client::{EsClient, FieldCapsResponse},
    formatter::Table,
};

pub const NAME: &str = "get_field_catalog";
pub const DESCRIPTION: &str = "列出某個協定索引實際存在的欄位、型別，以及能否聚合（資料來源：Elasticsearch _field_caps）。\
不確定欄位名稱或型別時先呼叫這個工具，不要猜。protocol 可用值：alert、http、mail、sip、ike。";

/// Fields listed before the output is cut; ask for a narrower `field_pattern` beyond this.
const MAX_FIELDS: usize = 400;
/// Only indices that may hold documents newer than this are consulted.
const LOOKBACK: &str = "now-7d";
const MAX_PATTERN_LEN: usize = 128;

#[derive(Debug, Deserialize, Serialize, JsonSchema)]
pub struct FieldCatalogParams {
    /// 協定名稱：alert、http、mail、sip、ike
    #[schemars(extend("enum" = ["alert", "http", "mail", "sip", "ike"]))]
    pub protocol: String,
    /// 只列出符合的欄位，可用 * 萬用字元，例如 `http.*`、`*_ip`。省略時列出全部欄位。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub field_pattern: Option<String>,
}

/// One row of the catalog after metadata and object parents are removed.
#[derive(Debug, PartialEq, Eq)]
pub struct FieldRow {
    pub name: String,
    /// More than one entry means indices disagree on the mapping.
    pub types: Vec<String>,
    pub searchable: bool,
    pub aggregatable: bool,
}

pub async fn run(
    es: &EsClient,
    catalog: &Catalog,
    params: &FieldCatalogParams,
) -> Result<ToolOutput, ToolError> {
    let (protocol, def) = protocol(catalog, &params.protocol)?;
    let pattern = match params.field_pattern.as_deref().map(str::trim) {
        None | Some("") => "*",
        Some(p) => {
            validate_pattern(p)?;
            p
        }
    };

    let recent = json!({ "range": { catalog.time_field.as_str(): { "gte": LOOKBACK } } });
    let mut response = es
        .field_caps(&def.index_pattern, pattern, Some(recent))
        .await?;
    // No recent data, or a wrong `time_field`: retry unfiltered and say so.
    let unfiltered = response.indices.is_empty();
    if unfiltered {
        response = es.field_caps(&def.index_pattern, pattern, None).await?;
    }
    if response.indices.is_empty() {
        return Err(ToolError::invalid(format!(
            "找不到符合 `{}` 的索引，請確認索引是否存在。",
            def.index_pattern
        )));
    }

    let rows = summarize(&response);
    let text = render(&RenderInput {
        protocol: &protocol,
        index_pattern: &def.index_pattern,
        time_field: &catalog.time_field,
        index_count: response.indices.len(),
        unfiltered,
        rows: &rows,
    });
    Ok(ToolOutput {
        text,
        rows: rows.len(),
    })
}

fn validate_pattern(pattern: &str) -> Result<(), ToolError> {
    let ok = pattern.len() <= MAX_PATTERN_LEN
        && pattern
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"_.*@-".contains(&b));
    if ok {
        Ok(())
    } else {
        Err(ToolError::invalid(format!(
            "field_pattern 只能包含英數字與 _ . * @ -，長度不超過 {MAX_PATTERN_LEN}。"
        )))
    }
}

/// Drops metadata fields (`_id`, `_index`…) and object/nested parents' plain
/// `object` entries, and merges per-type capabilities.
pub fn summarize(response: &FieldCapsResponse) -> Vec<FieldRow> {
    response
        .fields
        .iter()
        .filter_map(|(name, by_type)| {
            if by_type.values().any(|c| c.metadata_field) {
                return None;
            }
            let types: Vec<String> = by_type.keys().filter(|t| *t != "object").cloned().collect();
            if types.is_empty() {
                return None;
            }
            Some(FieldRow {
                name: name.clone(),
                searchable: by_type.values().all(|c| c.searchable),
                aggregatable: by_type.values().all(|c| c.aggregatable),
                types,
            })
        })
        .collect()
}

struct RenderInput<'a> {
    protocol: &'a str,
    index_pattern: &'a str,
    time_field: &'a str,
    index_count: usize,
    unfiltered: bool,
    rows: &'a [FieldRow],
}

fn render(input: &RenderInput<'_>) -> String {
    let mut out = String::new();
    let scope = if input.unfiltered {
        "全部"
    } else {
        "近 7 天有資料的"
    };
    out.push_str(&format!(
        "> 協定：{}｜索引：`{}`（{} {} 個索引）｜欄位數：{}\n",
        input.protocol,
        input.index_pattern,
        scope,
        input.index_count,
        input.rows.len()
    ));
    if input.unfiltered {
        out.push_str(&format!(
            "> ⚠️ 用時間欄位 `{}` 篩選近 7 天時沒有任何索引符合，已改查全部索引。\
如果這些索引其實有近期資料，代表 protocols.yaml 的 time_field 設定可能不正確。\n",
            input.time_field
        ));
    }
    if input.rows.iter().any(|r| r.types.len() > 1) {
        out.push_str("> ⚠️ 有欄位在不同索引的型別不一致（型別欄出現多個值），查詢時要留意。\n");
    }
    if input.rows.len() > MAX_FIELDS {
        out.push_str(&format!(
            "> 已截斷：只列出前 {MAX_FIELDS} 個欄位，請用 field_pattern 縮小範圍。\n"
        ));
    }
    out.push('\n');

    let mut table = Table::new(&["欄位", "型別", "可聚合", "可搜尋"], 120);
    for row in input.rows.iter().take(MAX_FIELDS) {
        table.push([
            row.name.as_str(),
            &row.types.join(", "),
            mark(row.aggregatable),
            mark(row.searchable),
        ]);
    }
    out.push_str(&table.to_markdown());
    out
}

fn mark(flag: bool) -> &'static str {
    if flag { "✓" } else { "✗" }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample() -> FieldCapsResponse {
        serde_json::from_value(json!({
            "indices": ["alert-rollover-000001", "alert-rollover-000002"],
            "fields": {
                "_id": { "_id": { "type": "_id", "metadata_field": true, "searchable": true, "aggregatable": false } },
                "alert": { "object": { "type": "object", "metadata_field": false, "searchable": false, "aggregatable": false } },
                "alert.signature_id": { "long": { "type": "long", "metadata_field": false, "searchable": true, "aggregatable": true } },
                "http.url": {
                    "keyword": { "type": "keyword", "metadata_field": false, "searchable": true, "aggregatable": true },
                    "text": { "type": "text", "metadata_field": false, "searchable": true, "aggregatable": false }
                }
            }
        }))
        .unwrap()
    }

    #[test]
    fn summarize_drops_metadata_and_objects_and_merges_conflicts() {
        let rows = summarize(&sample());
        assert_eq!(
            rows,
            vec![
                FieldRow {
                    name: "alert.signature_id".into(),
                    types: vec!["long".into()],
                    searchable: true,
                    aggregatable: true
                },
                FieldRow {
                    name: "http.url".into(),
                    types: vec!["keyword".into(), "text".into()],
                    searchable: true,
                    aggregatable: false
                },
            ]
        );
    }

    #[test]
    fn render_flags_unfiltered_and_conflicts() {
        let rows = summarize(&sample());
        let text = render(&RenderInput {
            protocol: "alert",
            index_pattern: "alert-rollover-*",
            time_field: "@timestamp",
            index_count: 2,
            unfiltered: true,
            rows: &rows,
        });
        assert!(text.contains("（全部 2 個索引）"));
        assert!(text.contains("time_field 設定可能不正確"));
        assert!(text.contains("型別不一致"));
        assert!(text.contains("| alert.signature_id | long | ✓ | ✓ |"));
    }

    #[test]
    fn pattern_validation() {
        assert!(validate_pattern("http.*").is_ok());
        assert!(validate_pattern("@timestamp").is_ok());
        assert!(validate_pattern("a&b").is_err());
        assert!(validate_pattern("x,y").is_err());
        assert!(validate_pattern(&"a".repeat(200)).is_err());
    }
}
