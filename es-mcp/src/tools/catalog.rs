//! `get_field_catalog`: the live field list of one dataset.

use rmcp::schemars::{self, JsonSchema};
use serde::{Deserialize, Serialize};
use serde_json::json;

use super::{ToolError, ToolOutput, dataset};
use crate::{
    config::{Catalog, DatasetDef},
    es_client::{EsClient, FieldCapsResponse},
    formatter::Table,
};

pub const NAME: &str = "get_field_catalog";
pub const DESCRIPTION: &str = "列出某個資料集實際存在的欄位、型別、能否聚合與說明（即時讀取 Elasticsearch _field_caps）。\
不確定欄位名稱或型別時先呼叫這個工具，不要猜。dataset 可用值：{datasets}。";

/// Only indices that may hold documents newer than this are consulted.
const LOOKBACK: &str = "now-7d";
const MAX_PATTERN_LEN: usize = 128;

#[derive(Debug, Deserialize, Serialize, JsonSchema)]
pub struct FieldCatalogParams {
    /// 資料集名稱，見 list_datasets
    pub dataset: String,
    /// 只列出符合的欄位，可用 * 萬用字元，例如 `user.*`、`*_id`。省略時列出全部欄位。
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
    let (dataset, def) = dataset(catalog, &params.dataset)?;
    let pattern = match params.field_pattern.as_deref().map(str::trim) {
        None | Some("") => "*",
        Some(p) => {
            validate_pattern(p)?;
            p
        }
    };

    let recent = def
        .time_field
        .as_ref()
        .map(|time| json!({ "range": { time.as_str(): { "gte": LOOKBACK } } }));
    let mut response = es.field_caps(&def.index, pattern, recent).await?;
    let mut scope = if def.time_field.is_some() {
        Scope::Recent
    } else {
        Scope::All
    };
    // No recent data, or a wrong `time_field`: retry unfiltered and say so.
    if response.indices.is_empty() && scope == Scope::Recent {
        scope = Scope::Fallback;
        response = es.field_caps(&def.index, pattern, None).await?;
    }
    if response.indices.is_empty() {
        return Err(ToolError::invalid(format!(
            "找不到符合 `{}` 的索引，請確認索引是否存在。",
            def.index
        )));
    }

    let mut rows = summarize(&response);
    // Described fields first, so a cut list keeps them.
    rows.sort_by_key(|r| def.field_description(&r.name).is_none());
    let missing: Vec<&str> = def
        .fields
        .keys()
        .filter(|f| matches_pattern(f, pattern) && !response.fields.contains_key(*f))
        .map(String::as_str)
        .collect();
    let text = render(&RenderInput {
        dataset: &dataset,
        def,
        index_count: response.indices.len(),
        scope,
        rows: &rows,
        missing: &missing,
        max_chars: catalog.limits.max_output_chars,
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

/// `*` matches any run of characters, as in `_field_caps`.
fn matches_pattern(name: &str, pattern: &str) -> bool {
    match pattern.split_once('*') {
        None => name == pattern,
        Some((prefix, rest)) => name.strip_prefix(prefix).is_some_and(|tail| {
            rest.is_empty()
                || tail
                    .char_indices()
                    .map(|(i, _)| i)
                    .chain([tail.len()])
                    .any(|i| matches_pattern(&tail[i..], rest))
        }),
    }
}

/// Which indices the field list covers.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Scope {
    Recent,
    All,
    /// `Recent` matched nothing.
    Fallback,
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
    dataset: &'a str,
    def: &'a DatasetDef,
    index_count: usize,
    scope: Scope,
    rows: &'a [FieldRow],
    /// Described in the configuration but absent from the mapping.
    missing: &'a [&'a str],
    max_chars: usize,
}

fn render(input: &RenderInput<'_>) -> String {
    let mut out = String::new();
    let scope = match input.scope {
        Scope::Recent => "近 7 天有資料的",
        Scope::All | Scope::Fallback => "全部",
    };
    out.push_str(&format!(
        "> 資料集：{}｜索引：`{}`（{} {} 個索引）｜欄位數：{}\n",
        input.dataset,
        input.def.index,
        scope,
        input.index_count,
        input.rows.len()
    ));
    if input.scope == Scope::Fallback {
        out.push_str(&format!(
            "> ⚠️ 用時間欄位 `{}` 篩選近 7 天時沒有任何索引符合，已改查全部索引。\
如果這些索引其實有近期資料，代表 datasets.yaml 的 time_field 設定可能不正確。\n",
            input.def.time_field.as_deref().unwrap_or_default()
        ));
    }
    if !input.missing.is_empty() {
        out.push_str(&format!(
            "> ⚠️ datasets.yaml 有說明、但{scope}索引中不存在的欄位（不要使用）：{}\n",
            input.missing.join("、")
        ));
    }
    if input.rows.iter().any(|r| r.types.len() > 1) {
        out.push_str("> ⚠️ 有欄位在不同索引的型別不一致（型別欄出現多個值），查詢時要留意。\n");
    }
    let mut table = Table::new(&["欄位", "型別", "可聚合", "可搜尋", "說明"], 200);
    for row in input.rows {
        let mut description = input
            .def
            .field_description(&row.name)
            .unwrap_or("未說明")
            .to_owned();
        if input.def.hides(&row.name) {
            description.push_str("（只能在 WHERE 中使用，不回傳）");
        }
        table.push([
            row.name.as_str(),
            &row.types.join(", "),
            mark(row.aggregatable),
            mark(row.searchable),
            &description,
        ]);
    }
    let budget = input.max_chars.saturating_sub(out.chars().count() + 200);
    let (markdown, shown) = table.to_markdown_within(budget);
    if shown < input.rows.len() {
        out.push_str(&format!(
            "> ⚠️ 輸出已截斷：只列出 {shown} 個欄位，還有 {} 個未列出（單次輸出上限約 {} 字元）。請用 field_pattern 縮小範圍，例如 `http.*`。\n",
            input.rows.len() - shown,
            input.max_chars
        ));
    }
    out.push('\n');
    out.push_str(&markdown);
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
        let catalog = Catalog::from_yaml(
            "datasets:\n  web:\n    index: web-*\n    time_field: \"@timestamp\"\n    \
             fields: { alert.signature_id: 編號 }\n    hidden_fields: [http]\n",
        )
        .unwrap();
        let text = render(&RenderInput {
            dataset: "web",
            def: &catalog.datasets["web"],
            index_count: 2,
            scope: Scope::Fallback,
            rows: &rows,
            missing: &["gone"],
            max_chars: 30_000,
        });
        assert!(text.contains("不存在的欄位（不要使用）：gone"), "{text}");
        assert!(
            text.contains("未說明（只能在 WHERE 中使用，不回傳）"),
            "{text}"
        );
        assert!(text.contains("（全部 2 個索引）"));
        assert!(text.contains("time_field 設定可能不正確"));
        assert!(text.contains("型別不一致"));
        assert!(text.contains("| alert.signature_id | long | ✓ | ✓ | 編號 |"));
    }

    #[test]
    fn render_cuts_to_the_output_limit() {
        let rows: Vec<FieldRow> = (0..500)
            .map(|i| FieldRow {
                name: format!("field.number_{i}"),
                types: vec!["keyword".into()],
                searchable: true,
                aggregatable: true,
            })
            .collect();
        let catalog = Catalog::from_yaml("datasets:\n  web:\n    index: web-*\n").unwrap();
        let text = render(&RenderInput {
            dataset: "web",
            def: &catalog.datasets["web"],
            index_count: 1,
            scope: Scope::All,
            rows: &rows,
            missing: &[],
            max_chars: 4000,
        });
        assert!(text.chars().count() <= 4000, "{}", text.chars().count());
        assert!(text.contains("請用 field_pattern 縮小範圍"), "{text}");
        assert!(text.contains("| field.number_0 |"));
    }

    #[test]
    fn patterns_match_like_field_caps() {
        for (name, pattern, expected) in [
            ("a.b", "*", true),
            ("a.b", "a.*", true),
            ("a.b", "*.b", true),
            ("a.b.c", "a*c", true),
            ("a.b", "a", false),
            ("a.b", "*c*", false),
        ] {
            assert_eq!(matches_pattern(name, pattern), expected, "{name} {pattern}");
        }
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
