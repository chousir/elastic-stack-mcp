//! `inspect_field_values`: the real Top-N values of one field, so the model
//! filters on values that exist instead of guessing them.

use jiff::Timestamp;
use rmcp::schemars::{self, JsonSchema};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::{ToolError, ToolOutput, cell_text, protocol, validate_field_name, warnings_note};
use crate::{
    config::Catalog,
    es_client::{EsClient, EsqlResult, FieldCap},
    formatter::{Table, escape_cell, untrusted_block},
    timewin::{TimeWindow, WindowArgs},
};

pub const NAME: &str = "inspect_field_values";
pub const DESCRIPTION: &str = "查某個欄位實際出現的值（Top-N 與筆數），以及資料的總筆數、不同值個數與時間起訖。\
在 WHERE 條件裡比對某個值之前先用這個工具確認真實的值，不要猜（例如 alert.action、sip.method、ike.exchange_type）。\
全文（text）欄位會自動改用 .keyword 子欄位或直接統計；欄位在不同索引型別不一致時會轉成字串合併統計，並在結果中註明。\
時間範圍用 time_range 或 time_from / time_to，預設最近 24 小時，上限 7 天。";

const DEFAULT_TOP_N: u8 = 10;
const MAX_TOP_N: u8 = 30;

#[derive(Debug, Deserialize, Serialize, JsonSchema)]
pub struct FieldValuesParams {
    /// 協定名稱：alert、http、mail、sip、ike
    #[schemars(extend("enum" = ["alert", "http", "mail", "sip", "ike"]))]
    pub protocol: String,
    /// 欄位名稱（EVE 名稱），例如 alert.signature、http.hostname、src_ip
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
    let (protocol, def) = protocol(catalog, &params.protocol)?;
    let field = params.field.trim();
    validate_field_name(field)?;
    if let Some(eve) = catalog.ecs_aliases.get(field) {
        return Err(ToolError::Rejected {
            rule: "ecs_field",
            message: format!("資料是 Suricata 原生 EVE 欄位，不是 ECS。請改用 `{eve}`。"),
        });
    }

    let limits = &catalog.limits;
    let window = TimeWindow::resolve(
        &WindowArgs {
            time_range: params.time_range.as_deref(),
            time_from: params.time_from.as_deref(),
            time_to: params.time_to.as_deref(),
        },
        limits.default_stats_window,
        limits.stats_max_window,
        now,
    )
    .map_err(|message| ToolError::Rejected {
        rule: "time_window",
        message,
    })?;
    let time = &catalog.time_field;
    let filter = window.es_filter(time);
    let index = &def.index_pattern;
    let plan = plan_field(es, index, field, &filter).await?;

    let top_n = params.top_n.unwrap_or(DEFAULT_TOP_N).clamp(1, MAX_TOP_N);
    let expr = &plan.expr;
    let top_query = format!(
        "FROM {index}\n| STATS count = COUNT(*) BY value = {expr}\n| SORT count DESC\n| LIMIT {top_n}"
    );
    let summary_query = format!(
        "FROM {index}\n| STATS total = COUNT(*), distinct = COUNT_DISTINCT({expr}), first_seen = MIN(`{time}`), last_seen = MAX(`{time}`)\n| LIMIT 1"
    );
    let (top, summary) = tokio::join!(
        es.esql(&top_query, filter.clone()),
        es.esql(&summary_query, filter)
    );
    let (top, summary) = (top?, summary?);

    let rows = top.values.len();
    let text = render(&RenderInput {
        protocol: &protocol,
        index,
        field,
        window: &window,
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
    window_filter: &Value,
) -> Result<FieldPlan, ToolError> {
    let keyword = format!("{field}.keyword");
    let fields = format!("{field},{keyword}");
    let mut caps = es
        .field_caps(index, &fields, Some(window_filter.clone()))
        .await?;
    if caps.indices.is_empty() {
        caps = es.field_caps(index, &fields, None).await?;
    }
    if caps.indices.is_empty() {
        return Err(ToolError::invalid(format!(
            "`{index}` 目前沒有任何索引，這個協定沒有資料。"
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
            "`{index}` 中沒有欄位 `{field}`。請先用 get_field_catalog 確認欄位名稱（EVE 欄位，不是 ECS）。"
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
    protocol: &'a str,
    index: &'a str,
    field: &'a str,
    window: &'a TimeWindow,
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
        "> 時間範圍：{}\n> 協定：{}｜索引：`{}`｜欄位：`{}`\n",
        input.window.describe(),
        input.protocol,
        input.index,
        input.field
    );
    for note in input.notes {
        out.push_str(&format!("> ⚠️ {note}\n"));
    }
    let mut warnings = input.top.warnings.clone();
    warnings.extend(input.summary.warnings.iter().cloned());
    out.push_str(&warnings_note(&warnings));
    if total == 0 {
        out.push_str("\n（這個時間範圍內沒有資料）\n");
        return out;
    }
    out.push_str(&format!(
        "> 總筆數：{total}｜不同值約 {} 個｜資料時間：{} ~ {}\n",
        escape_cell(&cell_text(&summary("distinct")), 32),
        escape_cell(&cell_text(&summary("first_seen")), 40),
        escape_cell(&cell_text(&summary("last_seen")), 40),
    ));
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
        let window = TimeWindow {
            from: "2026-12-09T02:00:00Z".parse().unwrap(),
            to: "2026-12-10T02:00:00Z".parse().unwrap(),
        };
        let text = render(&RenderInput {
            protocol: "alert",
            index: "alert-rollover-*",
            field: "alert.action",
            window: &window,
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
        let window = TimeWindow {
            from: "2026-12-09T02:00:00Z".parse().unwrap(),
            to: "2026-12-10T02:00:00Z".parse().unwrap(),
        };
        let text = render(&RenderInput {
            protocol: "sip",
            index: "sip-rollover-*",
            field: "sip.method",
            window: &window,
            top: &esql(json!({})),
            summary: &summary,
            notes: &[],
            queries: ["q1", "q2"],
            cell_max_chars: 256,
        });
        assert!(text.contains("沒有資料"));
    }
}
