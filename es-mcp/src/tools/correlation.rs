//! Cross-dataset tools: `correlate_by_key` (records sharing a key, as a
//! timeline) and `summarize_by_key` (one key value, as counts and top values).
//!
//! Queries are generated here, never written by the model: field names come
//! from `datasets.yaml` and are checked against `_field_caps` first, because a
//! missing field is an ES|QL error. Per-dataset queries run in parallel,
//! bounded by the client's query semaphore.

use jiff::Timestamp;
use rmcp::schemars::{self, JsonSchema};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::task::JoinSet;

use super::{
    ToolError, ToolOutput, cell_text, dataset,
    key_match::{self, KeyCondition, KeyValue},
    stats_window, warnings_note,
};
use crate::{
    config::{Catalog, DatasetDef, KeyDef},
    es_client::{EsClient, EsError, EsqlResult},
    field_types::TypeMap,
    formatter::{Table, escape_cell, untrusted_block},
    timewin::{TimeWindow, WindowArgs},
};

const MAX_VALUES: usize = 50;
/// Top values listed per `top_fields` entry.
const TOP_VALUES: usize = 5;

/// Expression reading a field; types that differ between indices are cast to
/// string (otherwise ES|QL returns null for them without an error).
fn expr(types: &TypeMap, name: &str) -> String {
    if types.types(name).len() > 1 {
        format!("TO_STRING(`{name}`)")
    } else {
        format!("`{name}`")
    }
}

/// Types of the wanted fields in indices with data in the window; `None` when
/// no index has any.
async fn types_in_window(
    es: &EsClient,
    index: &str,
    wanted: &[&str],
    window_filter: Option<Value>,
) -> Result<Option<TypeMap>, EsError> {
    let caps = es
        .field_caps(index, &wanted.join(","), window_filter)
        .await?;
    Ok((!caps.indices.is_empty()).then(|| TypeMap::new(&caps)))
}

fn find_key<'a>(catalog: &'a Catalog, name: &str) -> Result<(String, &'a KeyDef), ToolError> {
    let key = name.trim().to_ascii_lowercase();
    match catalog.keys.get(&key) {
        Some(def) => Ok((key, def)),
        None => Err(ToolError::invalid(format!(
            "未知的關聯鍵 `{name}`。可用的關聯鍵：{}",
            catalog.key_names()
        ))),
    }
}

/// The time window, resolved only when a searched dataset has a time field.
fn window_for(
    catalog: &Catalog,
    datasets: &[(String, &DatasetDef)],
    args: &WindowArgs<'_>,
    now: Timestamp,
) -> Result<Option<TimeWindow>, ToolError> {
    if datasets.iter().any(|(_, d)| d.time_field.is_some()) {
        stats_window(catalog, args, now).map(Some)
    } else {
        Ok(None)
    }
}

fn time_filter(def: &DatasetDef, window: Option<&TimeWindow>) -> Option<Value> {
    Some(window?.es_filter(def.time_field.as_deref()?))
}

/// Time window and the key condition's index-backed clause, as one filter.
fn job_filter(time: Option<&Value>, condition: &KeyCondition) -> Option<Value> {
    let clauses: Vec<&Value> = time.into_iter().chain(&condition.prefilter).collect();
    (!clauses.is_empty()).then(|| json!({ "bool": { "filter": clauses } }))
}

struct Job {
    query: String,
    filter: Option<Value>,
    params: Vec<Value>,
}

/// Runs the queries concurrently; results come back in job order.
async fn run_all(es: &EsClient, jobs: &[Job]) -> Vec<Result<EsqlResult, EsError>> {
    let mut set = JoinSet::new();
    for (i, job) in jobs.iter().enumerate() {
        let (es, filter) = (es.clone(), job.filter.clone());
        let (query, params) = (job.query.clone(), job.params.clone());
        set.spawn(async move { (i, es.esql_with_params(&query, filter, params).await) });
    }
    let mut results: Vec<Option<Result<EsqlResult, EsError>>> = jobs.iter().map(|_| None).collect();
    while let Some(joined) = set.join_next().await {
        let (i, result) = joined.expect("ES|QL task panicked");
        results[i] = Some(result);
    }
    results
        .into_iter()
        .map(|r| r.expect("every job reports"))
        .collect()
}

fn column<'a>(result: &'a EsqlResult, row: &'a [Value], name: &str) -> &'a Value {
    result
        .columns
        .iter()
        .position(|c| c.name == name)
        .and_then(|i| row.get(i))
        .unwrap_or(&Value::Null)
}

fn truncate(text: &str, max: usize) -> String {
    match text.char_indices().nth(max) {
        Some((at, _)) => format!("{}…", &text[..at]),
        None => text.to_owned(),
    }
}

/// Datasets to search: the requested ones (validated) or all, in config order.
fn selected<'a>(
    catalog: &'a Catalog,
    requested: Option<&[String]>,
) -> Result<Vec<(String, &'a DatasetDef)>, ToolError> {
    match requested {
        None | Some([]) => Ok(catalog
            .datasets
            .iter()
            .map(|(name, def)| (name.clone(), def))
            .collect()),
        Some(names) => {
            let mut out: Vec<(String, &DatasetDef)> = Vec::new();
            for name in names {
                let (key, def) = dataset(catalog, name)?;
                if !out.iter().any(|(k, _)| *k == key) {
                    out.push((key, def));
                }
            }
            Ok(out)
        }
    }
}

fn status_line(label: &str, items: &[String]) -> String {
    if items.is_empty() {
        String::new()
    } else {
        format!("> {label}：{}\n", items.join("；"))
    }
}

/// Header lines: the window, and which datasets it does not apply to.
fn scope_lines(
    window: Option<&TimeWindow>,
    args: &WindowArgs<'_>,
    datasets: &[(String, &DatasetDef)],
) -> String {
    let untimed: Vec<&str> = datasets
        .iter()
        .filter(|(_, d)| d.time_field.is_none())
        .map(|(n, _)| n.as_str())
        .collect();
    let mut out = window.map_or(String::new(), |w| format!("> 時間範圍：{}\n", w.describe()));
    if !untimed.is_empty() {
        out.push_str(&format!(
            "> {}：{}\n",
            args.ignored_note(),
            untimed.join("、")
        ));
    }
    out
}

pub const CORRELATE_NAME: &str = "correlate_by_key";
pub const CORRELATE_DESCRIPTION: &str = "用關聯鍵的值找出各資料集中相符的資料，依時間排序合併成一張時間軸；沒有時間欄位的資料集另列。\
key 可用值：{keys}。values 一次 1～50 個，原樣複製（長數字用字串，不要四捨五入或改寫）。\
時間範圍預設最近 {default_stats}、上限 {stats_max}；已知事件時間時，建議用前後各 1 小時（time_from / time_to）。";

#[derive(Debug, Deserialize, Serialize, JsonSchema)]
pub struct CorrelateParams {
    /// 關聯鍵名稱，見 list_datasets
    pub key: String,
    /// 要追查的值（1～50 個），一律用字串。型別是 ip 的關聯鍵可用 CIDR
    #[schemars(with = "Vec<String>", extend("minItems" = 1, "maxItems" = 50))]
    pub values: Vec<Value>,
    /// 相對時間長度：數字加 m、h、d，例如 2h、24h。與 time_from 擇一。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(extend("pattern" = "^[0-9]{1,6}[mhd]$"))]
    pub time_range: Option<String>,
    /// 起始時間，必須含時區（RFC 3339），例如 2026-12-09T10:00:00+08:00。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub time_from: Option<String>,
    /// 結束時間，必須含時區（RFC 3339），預設為現在。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub time_to: Option<String>,
    /// 只查這些資料集，預設全部。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub datasets: Option<Vec<String>>,
}

/// Validated, deduplicated values and notes about them.
fn parse_values(
    name: &str,
    key: &KeyDef,
    raw: &[Value],
) -> Result<(Vec<KeyValue>, Vec<String>), ToolError> {
    if raw.is_empty() || raw.len() > MAX_VALUES {
        return Err(ToolError::invalid(format!(
            "values 需要 1～{MAX_VALUES} 個值。"
        )));
    }
    let mut values = Vec::new();
    let mut notes = Vec::new();
    for item in raw {
        let (value, note) = key_match::parse(name, key, item)?;
        if !values.contains(&value) {
            values.push(value);
            notes.extend(note);
        }
    }
    Ok((values, notes))
}

struct Record {
    time: String,
    dataset: String,
    hit: String,
    detail: String,
}

/// `field=value` for every key field value that matched.
fn hits(result: &EsqlResult, row: &[Value], fields: &[&str], values: &[KeyValue]) -> String {
    let mut found: Vec<String> = Vec::new();
    for field in fields {
        let cell = column(result, row, field);
        let items = match cell {
            Value::Array(items) => items.as_slice(),
            one => std::slice::from_ref(one),
        };
        for item in items {
            let hit = format!("{field}={}", cell_text(item));
            if !item.is_null() && values.iter().any(|v| v.matches(item)) && !found.contains(&hit) {
                found.push(hit);
            }
        }
    }
    found.join("; ")
}

pub async fn correlate(
    es: &EsClient,
    catalog: &Catalog,
    params: &CorrelateParams,
    now: Timestamp,
) -> Result<ToolOutput, ToolError> {
    let (key_name, key) = find_key(catalog, &params.key)?;
    let (values, mut notes) = parse_values(&key_name, key, &params.values)?;
    let (searched, no_key): (Vec<_>, Vec<_>) = selected(catalog, params.datasets.as_deref())?
        .into_iter()
        .partition(|(name, _)| key.fields.contains_key(name));
    let args = WindowArgs {
        time_range: params.time_range.as_deref(),
        time_from: params.time_from.as_deref(),
        time_to: params.time_to.as_deref(),
    };
    let window = window_for(catalog, &searched, &args, now)?;
    let limits = &catalog.limits;
    let per_dataset = limits.default_rows;

    let mut no_data = Vec::new();
    let mut no_field = Vec::new();
    let mut conflicts = Vec::new();
    let mut jobs = Vec::new();
    let mut planned: Vec<(&str, &DatasetDef, Vec<&str>)> = Vec::new();
    for (name, def) in &searched {
        let key_fields: Vec<&str> = key.fields[name].iter().map(String::as_str).collect();
        let mut wanted: Vec<&str> = def.time_field.as_deref().into_iter().collect();
        for field in key_fields
            .iter()
            .copied()
            .chain(def.summary_fields.iter().map(String::as_str))
        {
            if !wanted.contains(&field) {
                wanted.push(field);
            }
        }
        let in_window = time_filter(def, window.as_ref());
        let Some(types) = types_in_window(es, &def.index, &wanted, in_window.clone()).await? else {
            no_data.push(name.clone());
            continue;
        };
        let key_fields: Vec<&str> = key_fields.into_iter().filter(|f| types.has(f)).collect();
        let Some(condition) = key_match::condition(&key_fields, &types, &values) else {
            no_field.push(name.clone());
            continue;
        };
        wanted.retain(|f| types.has(f));
        let drifting: Vec<&str> = wanted
            .iter()
            .copied()
            .filter(|f| types.types(f).len() > 1)
            .collect();
        conflicts.extend(drifting.iter().map(|f| format!("{f}（{name}）")));
        let mut query = format!("FROM {}\n| WHERE {}", def.index, condition.condition);
        if !drifting.is_empty() {
            let casts: Vec<String> = drifting
                .iter()
                .map(|f| format!("`{f}` = TO_STRING(`{f}`)"))
                .collect();
            query.push_str(&format!("\n| EVAL {}", casts.join(", ")));
        }
        let keep: Vec<String> = wanted.iter().map(|f| format!("`{f}`")).collect();
        query.push_str(&format!("\n| KEEP {}", keep.join(", ")));
        if let Some(time) = def.time_field.as_deref().filter(|t| types.has(t)) {
            query.push_str(&format!("\n| SORT `{time}`"));
        }
        query.push_str(&format!("\n| LIMIT {per_dataset}"));
        jobs.push(Job {
            query,
            filter: job_filter(in_window.as_ref(), &condition),
            params: condition.params,
        });
        planned.push((name, def, key_fields));
    }

    let results = run_all(es, &jobs).await;
    let mut timeline = Vec::new();
    let mut untimed = Vec::new();
    let mut counts = Vec::new();
    let mut warnings = Vec::new();
    let mut failures = Vec::new();
    for ((name, def, key_fields), result) in planned.iter().zip(results) {
        let result = match result {
            Ok(r) => r,
            Err(e) => {
                failures.push((*name, e));
                continue;
            }
        };
        warnings.extend(result.warnings.iter().cloned());
        let n = result.values.len();
        counts.push(if n >= usize::from(per_dataset) {
            format!("{name} {n} 筆（已達每個資料集的上限）")
        } else {
            format!("{name} {n} 筆")
        });
        for row in &result.values {
            let detail: Vec<String> = def
                .summary_fields
                .iter()
                .filter_map(|f| {
                    let value = cell_text(column(&result, row, f));
                    (!value.is_empty())
                        .then(|| format!("{f}={}", truncate(&value, limits.cell_max_chars)))
                })
                .collect();
            let record = Record {
                time: def
                    .time_field
                    .as_deref()
                    .map(|t| cell_text(column(&result, row, t)))
                    .unwrap_or_default(),
                dataset: (*name).to_owned(),
                hit: hits(&result, row, key_fields, &values),
                detail: detail.join("; "),
            };
            if def.time_field.is_some() {
                timeline.push(record);
            } else {
                untimed.push(record);
            }
        }
    }
    if !failures.is_empty() && failures.len() == jobs.len() {
        return Err(failures.remove(0).1.into());
    }
    for (name, error) in &failures {
        notes.push(format!(
            "{name} 查詢失敗：{}",
            truncate(&error.to_string(), 300)
        ));
    }
    // Parsed, because `date` and `date_nanos` print different precisions.
    timeline.sort_by_cached_key(|r| (r.time.parse::<Timestamp>().ok(), r.dataset.clone()));

    let shown_values: Vec<String> = values.iter().map(KeyValue::shown).collect();
    let mut out = scope_lines(window.as_ref(), &args, &searched);
    out.push_str(&format!(
        "> 追查 {key_name}（{} 個）：{}\n",
        values.len(),
        escape_cell(&shown_values.join("、"), 600)
    ));
    out.push_str(&status_line("找到", &counts));
    out.push_str(&status_line("此時間範圍沒有資料", &no_data));
    out.push_str(&status_line(
        "對應欄位不存在或型別不可能相符（未查）",
        &no_field,
    ));
    let no_key: Vec<String> = no_key.into_iter().map(|(n, _)| n).collect();
    out.push_str(&status_line(
        &format!("沒有設定 {key_name}（未查）"),
        &no_key,
    ));
    if !conflicts.is_empty() {
        notes.push(format!(
            "這些欄位在不同索引的型別不一致，已轉成字串：{}",
            conflicts.join("、")
        ));
    }
    for note in &notes {
        out.push_str(&format!("> ⚠️ {note}\n"));
    }
    out.push_str(&warnings_note(&warnings));
    if !jobs.is_empty() {
        let queries: Vec<&str> = jobs.iter().map(|j| j.query.as_str()).collect();
        out.push_str(&format!(
            "> 執行的 ES|QL（每個資料集一個查詢；`?` 依序代入追查的值）：\n```esql\n{}\n```\n\n",
            queries.join("\n\n")
        ));
    }
    let total = timeline.len() + untimed.len();
    if total == 0 {
        out.push_str(&format!(
            "（找不到這些 {key_name} 的資料。可放寬時間範圍，或用 inspect_field_values 確認值的實際寫法。）\n"
        ));
        return Ok(ToolOutput { text: out, rows: 0 });
    }

    let mut budget = limits
        .max_output_chars
        .saturating_sub(out.chars().count() + 300);
    let mut body = Vec::new();
    let mut shown = 0;
    for (records, timed) in [(&timeline, true), (&untimed, false)] {
        if records.is_empty() {
            continue;
        }
        let header: &[&str] = if timed {
            &["時間", "資料集", "命中", "內容"]
        } else {
            &["資料集", "命中", "內容"]
        };
        let mut table = Table::new(header, limits.cell_max_chars * 3);
        for r in records {
            let cells = [&r.time, &r.dataset, &r.hit, &r.detail];
            table.push(&cells[usize::from(!timed)..]);
        }
        let (markdown, n) = table.to_markdown_within(budget);
        budget = budget.saturating_sub(markdown.chars().count());
        shown += n;
        body.push(if timed {
            markdown
        } else {
            format!("沒有時間欄位的資料集：\n\n{markdown}")
        });
    }
    if shown < total {
        out.push_str(&format!(
            "> ⚠️ 輸出已截斷：只顯示 {shown}／{total} 筆。請縮小時間範圍、減少 values 或指定 datasets。\n\n"
        ));
    }
    out.push_str(&untrusted_block(&body.join("\n")));
    Ok(ToolOutput {
        text: out,
        rows: total,
    })
}

pub const SUMMARIZE_NAME: &str = "summarize_by_key";
pub const SUMMARIZE_DESCRIPTION: &str = "查單一關聯鍵的值在所有資料集的全貌：各資料集的筆數、首次與最後出現時間，以及常見的相關值（Top 值）。\
key 可用值：{keys}。型別是 ip 的關聯鍵可用 CIDR，例如 10.0.0.0/24。\
時間範圍預設最近 {default_stats}、上限 {stats_max}。適合當作分析的第一步，再用 run_guarded_esql 或 correlate_by_key 看細節。";

#[derive(Debug, Deserialize, Serialize, JsonSchema)]
pub struct SummarizeParams {
    /// 關聯鍵名稱，見 list_datasets
    pub key: String,
    /// 要查的值，一律用字串
    #[schemars(with = "String")]
    pub value: Value,
    /// 相對時間長度：數字加 m、h、d，例如 24h、7d。與 time_from 擇一。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(extend("pattern" = "^[0-9]{1,6}[mhd]$"))]
    pub time_range: Option<String>,
    /// 起始時間，必須含時區（RFC 3339）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub time_from: Option<String>,
    /// 結束時間，必須含時區（RFC 3339），預設為現在。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub time_to: Option<String>,
}

struct SummaryPlan<'a> {
    dataset: &'a str,
    matched: Vec<&'a str>,
    condition: String,
    summary_job: usize,
    /// (field, job index)
    top_jobs: Vec<(&'a str, usize)>,
}

pub async fn summarize(
    es: &EsClient,
    catalog: &Catalog,
    params: &SummarizeParams,
    now: Timestamp,
) -> Result<ToolOutput, ToolError> {
    let (key_name, key) = find_key(catalog, &params.key)?;
    let (value, note) = key_match::parse(&key_name, key, &params.value)?;
    let values = std::slice::from_ref(&value);
    let (searched, no_key): (Vec<_>, Vec<_>) = selected(catalog, None)?
        .into_iter()
        .partition(|(name, _)| key.fields.contains_key(name));
    let args = WindowArgs {
        time_range: params.time_range.as_deref(),
        time_from: params.time_from.as_deref(),
        time_to: params.time_to.as_deref(),
    };
    let window = window_for(catalog, &searched, &args, now)?;
    let limits = &catalog.limits;

    let mut no_data = Vec::new();
    let mut no_field = Vec::new();
    let mut jobs: Vec<Job> = Vec::new();
    let mut plans: Vec<SummaryPlan<'_>> = Vec::new();
    for (name, def) in &searched {
        let key_fields = &key.fields[name];
        let wanted: Vec<&str> = def
            .time_field
            .iter()
            .chain(key_fields)
            .chain(&def.top_fields)
            .map(String::as_str)
            .collect();
        let in_window = time_filter(def, window.as_ref());
        let Some(types) = types_in_window(es, &def.index, &wanted, in_window.clone()).await? else {
            no_data.push(name.clone());
            continue;
        };
        let matched: Vec<&str> = key_fields
            .iter()
            .map(String::as_str)
            .filter(|f| types.has(f))
            .collect();
        let Some(condition) = key_match::condition(&matched, &types, values) else {
            no_field.push(name.clone());
            continue;
        };
        let filter = job_filter(in_window.as_ref(), &condition);
        let from = format!("FROM {}\n| WHERE {}", def.index, condition.condition);
        let mut stats = "events = COUNT(*)".to_owned();
        if let Some(time) = def.time_field.as_deref().filter(|t| types.has(t)) {
            stats.push_str(&format!(
                ", first_seen = MIN(`{time}`), last_seen = MAX(`{time}`)"
            ));
        }
        let mut add = |query: String| {
            jobs.push(Job {
                query,
                filter: filter.clone(),
                params: condition.params.clone(),
            });
            jobs.len() - 1
        };
        let summary_job = add(format!("{from}\n| STATS {stats}\n| LIMIT 1"));
        let top_jobs = def
            .top_fields
            .iter()
            .map(String::as_str)
            .filter(|f| types.has(f))
            .map(|field| {
                let job = add(format!(
                    "{from}\n| STATS n = COUNT(*) BY value = TO_STRING({})\n| SORT n DESC\n| LIMIT {}",
                    expr(&types, field),
                    TOP_VALUES + 1
                ));
                (field, job)
            })
            .collect();
        plans.push(SummaryPlan {
            dataset: name,
            matched,
            condition: condition.condition,
            summary_job,
            top_jobs,
        });
    }

    let mut results: Vec<Option<Result<EsqlResult, EsError>>> =
        run_all(es, &jobs).await.into_iter().map(Some).collect();
    let mut take = |i: usize| results[i].take().expect("each job read once");

    let mut summary = Table::new(&["資料集", "筆數", "首次", "最後"], limits.cell_max_chars);
    let mut tops = Table::new(
        &["資料集", "相關欄位", "Top 值（筆數）"],
        limits.cell_max_chars * 4,
    );
    let mut total = 0u64;
    let mut warnings = Vec::new();
    let mut failures: Vec<(String, EsError)> = Vec::new();
    let mut matched_lines = Vec::new();
    for plan in &plans {
        matched_lines.push(format!("{}（{}）", plan.dataset, plan.matched.join("、")));
        let result = match take(plan.summary_job) {
            Ok(r) => r,
            Err(e) => {
                failures.push((plan.dataset.to_owned(), e));
                continue;
            }
        };
        warnings.extend(result.warnings.iter().cloned());
        let row = result.values.first().map(Vec::as_slice).unwrap_or_default();
        let events = column(&result, row, "events").as_u64().unwrap_or(0);
        total += events;
        summary.push([
            plan.dataset.to_owned(),
            events.to_string(),
            cell_text(column(&result, row, "first_seen")),
            cell_text(column(&result, row, "last_seen")),
        ]);
        for (field, job) in &plan.top_jobs {
            let result = match take(*job) {
                Ok(r) => r,
                Err(e) => {
                    failures.push((format!("{}.{field}", plan.dataset), e));
                    continue;
                }
            };
            warnings.extend(result.warnings.iter().cloned());
            if events == 0 {
                continue;
            }
            let top: Vec<String> = result
                .values
                .iter()
                .filter_map(|row| {
                    let cell = column(&result, row, "value");
                    let n = cell_text(column(&result, row, "n"));
                    // The value itself is no news in its own top list.
                    if !matches!(value, KeyValue::Cidr(..)) && value.matches(cell) {
                        return None;
                    }
                    let text = if cell.is_null() {
                        "（無此欄位）".to_owned()
                    } else {
                        truncate(&cell_text(cell), 120)
                    };
                    Some(format!("{text} ({n})"))
                })
                .take(TOP_VALUES)
                .collect();
            if !top.is_empty() {
                tops.push([plan.dataset.to_owned(), (*field).to_owned(), top.join("、")]);
            }
        }
    }
    if !failures.is_empty()
        && plans
            .iter()
            .all(|p| failures.iter().any(|(n, _)| n == p.dataset))
    {
        return Err(failures.remove(0).1.into());
    }

    let mut out = scope_lines(window.as_ref(), &args, &searched);
    out.push_str(&format!(
        "> {key_name}：`{}`\n",
        escape_cell(&value.shown(), 260)
    ));
    out.push_str(&status_line("比對欄位", &matched_lines));
    out.push_str(&status_line("此時間範圍沒有資料", &no_data));
    out.push_str(&status_line(
        "對應欄位不存在或型別不可能相符（未查）",
        &no_field,
    ));
    let no_key: Vec<String> = no_key.into_iter().map(|(n, _)| n).collect();
    out.push_str(&status_line(
        &format!("沒有設定 {key_name}（未查）"),
        &no_key,
    ));
    if let Some(note) = note {
        out.push_str(&format!("> ⚠️ {note}\n"));
    }
    for (name, error) in &failures {
        out.push_str(&format!(
            "> ⚠️ {name} 查詢失敗：{}\n",
            truncate(&error.to_string(), 300)
        ));
    }
    out.push_str(&warnings_note(&warnings));
    if !plans.is_empty() {
        let conditions: Vec<String> = plans
            .iter()
            .map(|p| format!("{}: WHERE {}", p.dataset, p.condition))
            .collect();
        out.push_str(&format!(
            "> 查詢條件（`?` 代入要查的值；每個資料集再分別做 STATS 摘要與 Top 值統計）：\n```esql\n{}\n```\n\n",
            conditions.join("\n")
        ));
    }
    if total == 0 {
        out.push_str("（各資料集都沒有這個值。可放寬時間範圍，或用 inspect_field_values 確認值的實際寫法。）\n");
        return Ok(ToolOutput { text: out, rows: 0 });
    }
    let mut body = summary.to_markdown();
    if !tops.is_empty() {
        body.push('\n');
        body.push_str(&tops.to_markdown());
    }
    out.push_str(&untrusted_block(&truncate(
        &body,
        limits
            .max_output_chars
            .saturating_sub(out.chars().count() + 200),
    )));
    Ok(ToolOutput {
        text: out,
        rows: usize::try_from(total).unwrap_or(usize::MAX),
    })
}
