//! `inspect_field_values`: the real Top-N values of one field, so the model
//! filters on values that exist instead of guessing them.

use jiff::Timestamp;
use rmcp::schemars::{self, JsonSchema};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::{
    ToolError, ToolOutput, cell_text, dataset, stats_window, validate_field_name, warnings_note,
};
use crate::{
    config::Catalog,
    es_client::{EsClient, EsqlResult, FieldCap},
    esql_guard::hidden_message,
    formatter::{Table, escape_cell, untrusted_block},
    timewin::WindowArgs,
};

pub const NAME: &str = "inspect_field_values";
pub const DESCRIPTION: &str = "查某個欄位實際出現的值（Top-N 與筆數），以及資料的總筆數、不同值個數與時間起訖。\
在 WHERE 條件裡比對某個值之前先用這個工具確認真實的值，不要猜。\
全文（text）欄位會自動改用 .keyword 子欄位或直接統計；欄位在不同索引型別不一致時會轉成字串合併統計，並在結果中註明。\
時間範圍用 time_range 或 time_from / time_to，預設最近 {default_stats}，上限 {stats_max}；資料集沒有時間欄位時忽略。";

const DEFAULT_TOP_N: u8 = 10;
const MAX_TOP_N: u8 = 30;

#[derive(Debug, Deserialize, Serialize, JsonSchema)]
pub struct FieldValuesParams {
    /// 資料集名稱，見 list_datasets
    pub dataset: String,
    /// 欄位名稱，例如 {field}；由 get_field_catalog 取得
    pub field: String,
    /// 相對時間長度：數字加 m、h、d，例如 1h、24h、7d。與 time_from 擇一。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(extend("pattern" = "^[0-9]{1,6}[mhd]$"))]
    pub time_range: Option<String>,
    /// 起始時間，必須含時區（RFC 3339），例如 2026-12-09T10:00:00+08:00。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub time_from: Option<String>,
    /// 結束時間，必須含時區（RFC 3339），預設為現在。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub time_to: Option<String>,
    /// 列出前幾名，預設 10，上限 30。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(extend("minimum" = 1, "maximum" = 30))]
    pub top_n: Option<u8>,
}

pub async fn run(
    es: &EsClient,
    catalog: &Catalog,
    params: &FieldValuesParams,
    now: Timestamp,
) -> Result<ToolOutput, ToolError> {
    let (dataset, def) = dataset(catalog, &params.dataset)?;
    let field = params.field.trim();
    validate_field_name(field)?;
    if def.hides(field) {
        return Err(ToolError::Rejected {
            rule: "hidden_field",
            message: hidden_message(catalog, field, field),
        });
    }
    let index = &def.index;
    if let Some(right) = catalog.field_aliases.get(field)
        && es.field_types(index).await.is_none_or(|t| !t.has(field))
    {
        return Err(ToolError::Rejected {
            rule: "field_alias",
            message: format!("沒有欄位 `{field}`，請改用 `{right}`。"),
        });
    }

    let limits = &catalog.limits;
    let args = WindowArgs {
        time_range: params.time_range.as_deref(),
        time_from: params.time_from.as_deref(),
        time_to: params.time_to.as_deref(),
    };
    let timed = match &def.time_field {
        Some(time) => Some((time, stats_window(catalog, &args, now)?)),
        None => None,
    };
    let filter = timed.as_ref().map(|(time, window)| window.es_filter(time));
    let plan = plan_field(es, index, field, filter.as_ref()).await?;

    let top_n = params.top_n.unwrap_or(DEFAULT_TOP_N).clamp(1, MAX_TOP_N);
    let expr = &plan.expr;
    let top_query = format!(
        "FROM {index}\n| STATS count = COUNT(*) BY value = {expr}\n| SORT count DESC\n| LIMIT {top_n}"
    );
    let mut stats = format!("total = COUNT(*), distinct = COUNT_DISTINCT({expr})");
    if let Some((time, _)) = &timed {
        stats.push_str(&format!(
            ", first_seen = MIN(`{time}`), last_seen = MAX(`{time}`)"
        ));
    }
    let summary_query = format!("FROM {index}\n| STATS {stats}\n| LIMIT 1");
    let (top, summary) = tokio::join!(
        es.esql(&top_query, filter.clone()),
        es.esql(&summary_query, filter)
    );
    let (top, summary) = (top?, summary?);

    let rows = top.values.len();
    let text = render(&RenderInput {
        dataset: &dataset,
        index,
        field,
        scope: &timed.map_or_else(
            || args.ignored_note().to_owned(),
            |(_, window)| format!("時間範圍：{}", window.describe()),
        ),
        top: &top,
        summary: &summary,
        notes: &plan.notes,
        queries: [&top_query, &summary_query],
        cell_max_chars: limits.cell_max_chars,
    });
    Ok(ToolOutput { text, rows })
}

/// How to aggregate the field: the ES|QL expression plus notes for the model.
struct FieldPlan {
    expr: String,
    notes: Vec<String>,
}

/// Looks the field up with `_field_caps` (only indices holding data in the
/// window, falling back to all) and picks an expression ES|QL can group by.
async fn plan_field(
    es: &EsClient,
    index: &str,
    field: &str,
    window_filter: Option<&Value>,
) -> Result<FieldPlan, ToolError> {
    let keyword = format!("{field}.keyword");
    let fields = format!("{field},{keyword}");
    let mut caps = es
        .field_caps(index, &fields, window_filter.cloned())
        .await?;
    if caps.indices.is_empty() && window_filter.is_some() {
        caps = es.field_caps(index, &fields, None).await?;
    }
    if caps.indices.is_empty() {
        return Err(ToolError::invalid(format!(
            "`{index}` 目前沒有任何索引，這個資料集沒有資料。"
        )));
    }
    let types_of = |name: &str| -> Vec<(&String, &FieldCap)> {
        caps.fields
            .get(name)
            .map(|t| t.iter().filter(|(k, _)| *k != "object").collect())
            .unwrap_or_default()
    };
    let quoted = format!("`{field}`");
    let types = types_of(field);
    match types.as_slice() {
        [] => Err(ToolError::invalid(format!(
            "`{index}` 中沒有欄位 `{field}`。請先用 get_field_catalog 確認欄位名稱。"
        ))),
        [(_, cap)] if cap.aggregatable => Ok(FieldPlan {
            expr: quoted,
            notes: vec![],
        }),
        [(ty, _)] if ty.as_str() == "text" || ty.as_str() == "match_only_text" => {
            let keyword_ok = matches!(types_of(&keyword).as_slice(), [(_, c)] if c.aggregatable);
            Ok(if keyword_ok {
                FieldPlan {
                    expr: format!("`{keyword}`"),
                    notes: vec![format!(
                        "`{field}` 是全文欄位，改用 `{keyword}` 統計；超過 ignore_above 長度的值不會出現在 keyword 中（會算進「（無此欄位）」）。ES|QL 中請用 `{keyword}` 做比對與彙總。"
                    )],
                }
            } else {
                FieldPlan {
                    expr: quoted,
                    notes: vec![format!(
                        "`{field}` 是全文欄位且沒有 keyword 子欄位，直接統計（較慢，長值可能很多）。"
                    )],
                }
            })
        }
        [(ty, _)] => Err(ToolError::invalid(format!(
            "`{field}` 的型別是 {ty}，無法統計值。"
        ))),
        conflicting => {
            let described: Vec<String> = conflicting
                .iter()
                .map(|(ty, cap)| match &cap.indices {
                    Some(indices) => format!("{ty}（{}）", indices.join("、")),
                    None => (*ty).clone(),
                })
                .collect();
            Ok(FieldPlan {
                expr: format!("TO_STRING({quoted})"),
                notes: vec![format!(
                    "`{field}` 在不同索引的型別不一致：{}。已用 TO_STRING 合併統計；在 run_guarded_esql 中使用這個欄位時也要寫 TO_STRING({quoted})。",
                    described.join("；")
                )],
            })
        }
    }
}

struct RenderInput<'a> {
    dataset: &'a str,
    index: &'a str,
    field: &'a str,
    /// Time window, or why there is none.
    scope: &'a str,
    top: &'a EsqlResult,
    summary: &'a EsqlResult,
    notes: &'a [String],
    queries: [&'a str; 2],
    cell_max_chars: usize,
}

fn render(input: &RenderInput<'_>) -> String {
    let summary = |name: &str| -> Value {
        let idx = input.summary.columns.iter().position(|c| c.name == name);
        idx.and_then(|i| {
            input
                .summary
                .values
                .first()
                .and_then(|row| row.get(i))
                .cloned()
        })
        .unwrap_or(Value::Null)
    };
    let total = summary("total").as_u64().unwrap_or(0);

    let mut out = format!(
        "> {}\n> 資料集：{}｜索引：`{}`｜欄位：`{}`\n",
        input.scope, input.dataset, input.index, input.field
    );
    for note in input.notes {
        out.push_str(&format!("> ⚠️ {note}\n"));
    }
    let mut warnings = input.top.warnings.clone();
    warnings.extend(input.summary.warnings.iter().cloned());
    out.push_str(&warnings_note(&warnings));
    if total == 0 {
        out.push_str("\n（沒有資料）\n");
        return out;
    }
    out.push_str(&format!(
        "> 總筆數：{total}｜不同值約 {} 個",
        escape_cell(&cell_text(&summary("distinct")), 32),
    ));
    if !summary("first_seen").is_null() {
        out.push_str(&format!(
            "｜資料時間：{} ~ {}",
            escape_cell(&cell_text(&summary("first_seen")), 40),
            escape_cell(&cell_text(&summary("last_seen")), 40),
        ));
    }
    out.push('\n');
    out.push_str(&format!(
        "> 執行的 ES|QL：\n```esql\n{}\n```\n\n",
        input.queries.join("\n\n")
    ));

    let value_col = input.top.columns.iter().position(|c| c.name == "value");
    let count_col = input.top.columns.iter().position(|c| c.name == "count");
    let mut table = Table::new(&["值", "筆數", "占比"], input.cell_max_chars);
    for row in &input.top.values {
        let value = value_col.and_then(|i| row.get(i)).unwrap_or(&Value::Null);
        let count = count_col
            .and_then(|i| row.get(i))
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let shown = if value.is_null() {
            "（無此欄位）".to_owned()
        } else {
            cell_text(value)
        };
        #[allow(clippy::cast_precision_loss)]
        let share = count as f64 * 100.0 / total as f64;
        table.push([shown, count.to_string(), format!("{share:.1}%")]);
    }
    out.push_str(&untrusted_block(&table.to_markdown()));
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn esql(v: Value) -> EsqlResult {
        serde_json::from_value(v).unwrap()
    }

    #[test]
    fn renders_values_with_share_and_null_bucket() {
        let top = esql(json!({
            "columns": [{ "name": "count", "type": "long" }, { "name": "value", "type": "keyword" }],
            "values": [[75, "allowed"], [20, "blocked"], [5, null]]
        }));
        let summary = esql(json!({
            "columns": [
                { "name": "total", "type": "long" }, { "name": "distinct", "type": "long" },
                { "name": "first_seen", "type": "date" }, { "name": "last_seen", "type": "date" }
            ],
            "values": [[100, 2, "2026-12-09T02:00:01.000Z", "2026-12-10T01:59:00.000Z"]]
        }));
        let text = render(&RenderInput {
            dataset: "alert",
            index: "alert-rollover-*",
            field: "alert.action",
            scope: "時間範圍：x",
            top: &top,
            summary: &summary,
            notes: &[],
            queries: ["q1", "q2"],
            cell_max_chars: 256,
        });
        assert!(text.contains("總筆數：100｜不同值約 2 個"), "{text}");
        assert!(text.contains("| allowed | 75 | 75.0% |"), "{text}");
        assert!(text.contains("| （無此欄位） | 5 | 5.0% |"), "{text}");
    }

    #[test]
    fn empty_window_says_so() {
        let summary =
            esql(json!({ "columns": [{ "name": "total", "type": "long" }], "values": [[0]] }));
        let text = render(&RenderInput {
            dataset: "sip",
            index: "sip-rollover-*",
            field: "sip.method",
            scope: "時間範圍：x",
            top: &esql(json!({})),
            summary: &summary,
            notes: &[],
            queries: ["q1", "q2"],
            cell_max_chars: 256,
        });
        assert!(text.contains("沒有資料"));
    }
}
