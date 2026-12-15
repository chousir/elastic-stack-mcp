//! Cross-protocol tools: `correlate_by_flow` (one connection across
//! protocols, as a timeline) and `pivot_entity_summary` (one IP, domain,
//! mailbox or rule across protocols, as counts and top related values).
//!
//! Queries are generated here, never written by the model: field names come
//! from `protocols.yaml` and are checked against `_field_caps` first (a
//! missing field is an ES|QL error; a field whose type differs between
//! indices silently reads as null unless cast), and user values travel as
//! ES|QL parameters. Per-protocol queries run in parallel, bounded by the
//! client's query semaphore.

use std::collections::BTreeMap;

use jiff::Timestamp;
use rmcp::schemars::{self, JsonSchema};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tokio::task::JoinSet;

use super::{ToolError, ToolOutput, cell_text, protocol, warnings_note};
use crate::{
    config::{Catalog, EntityType, ProtocolDef},
    es_client::{EsClient, EsError, EsqlResult},
    formatter::{Table, escape_cell, untrusted_block},
    timewin::{TimeWindow, WindowArgs},
};

const MAX_KEYS: usize = 50;
/// Values above this cannot be represented exactly by JavaScript clients.
const JS_SAFE_INTEGER: u64 = (1 << 53) - 1;
/// Top values listed per related field.
const TOP_VALUES: usize = 5;

/// Which of the wanted fields exist in a protocol's indices with data in the
/// window, and whether their type differs between indices.
struct Fields {
    /// name → mapped with conflicting types
    present: BTreeMap<String, bool>,
}

impl Fields {
    fn has(&self, name: &str) -> bool {
        self.present.contains_key(name)
    }

    fn conflicting(&self, name: &str) -> bool {
        self.present.get(name).copied().unwrap_or(false)
    }

    /// Expression reading the field; conflicting types are cast to string
    /// (otherwise ES|QL returns null for them without an error).
    fn expr(&self, name: &str) -> String {
        if self.conflicting(name) {
            format!("TO_STRING(`{name}`)")
        } else {
            format!("`{name}`")
        }
    }
}

/// `None` when no index of `index` holds data in the window.
async fn fields_in_window(
    es: &EsClient,
    index: &str,
    wanted: &[&str],
    window_filter: &Value,
) -> Result<Option<Fields>, EsError> {
    let caps = es
        .field_caps(index, &wanted.join(","), Some(window_filter.clone()))
        .await?;
    if caps.indices.is_empty() {
        return Ok(None);
    }
    let present = caps
        .fields
        .iter()
        .filter_map(|(name, types)| {
            let kinds = types.keys().filter(|k| *k != "object").count();
            (kinds > 0).then(|| (name.clone(), kinds > 1))
        })
        .collect();
    Ok(Some(Fields { present }))
}

fn resolve_window(
    catalog: &Catalog,
    args: &WindowArgs<'_>,
    now: Timestamp,
) -> Result<TimeWindow, ToolError> {
    let limits = &catalog.limits;
    TimeWindow::resolve(
        args,
        limits.default_stats_window,
        limits.stats_max_window,
        now,
    )
    .map_err(|message| ToolError::Rejected {
        rule: "time_window",
        message,
    })
}

struct Job {
    query: String,
    params: Vec<Value>,
}

/// Runs the queries concurrently; results come back in job order.
async fn run_all(es: &EsClient, filter: &Value, jobs: &[Job]) -> Vec<Result<EsqlResult, EsError>> {
    let mut set = JoinSet::new();
    for (i, job) in jobs.iter().enumerate() {
        let (es, filter) = (es.clone(), filter.clone());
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

/// Protocols to search: the requested ones (validated) or all, in config order.
fn selected_protocols<'a>(
    catalog: &'a Catalog,
    requested: Option<&[String]>,
) -> Result<Vec<(String, &'a ProtocolDef)>, ToolError> {
    match requested {
        None | Some([]) => Ok(catalog
            .protocols
            .iter()
            .map(|(name, def)| (name.clone(), def))
            .collect()),
        Some(names) => {
            let mut out: Vec<(String, &ProtocolDef)> = Vec::new();
            for name in names {
                let (key, def) = protocol(catalog, name)?;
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

pub const CORRELATE_NAME: &str = "correlate_by_flow";
pub const CORRELATE_DESCRIPTION: &str = "用 flow_id 或 community_id 追查同一條連線在各協定（alert、http、mail、sip、ike）的所有事件，依時間排序合併成一張時間軸。\
用在：看某筆告警當下的 HTTP 請求、郵件或 SIP／IKE 內容。keys 一次 1～50 個，flow_id 請以字串原樣複製（不要四捨五入或改寫）。\
時間範圍預設最近 24 小時、上限 7 天；建議用告警時間前後各 1 小時（time_from / time_to）。flow_id 只在同一感測器內唯一，跨感測器請用 community_id。";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum KeyType {
    /// Suricata 的連線 ID（同一感測器內唯一）
    FlowId,
    /// Community ID（跨感測器、跨工具）
    CommunityId,
}

impl KeyType {
    fn field(self) -> &'static str {
        match self {
            Self::FlowId => "flow_id",
            Self::CommunityId => "community_id",
        }
    }
}

#[derive(Debug, Deserialize, Serialize, JsonSchema)]
pub struct CorrelateParams {
    /// 關聯鍵種類：flow_id 或 community_id
    pub key_type: KeyType,
    /// 要追查的值（1～50 個）。flow_id 請用字串，例如 ["1234567890123456789"]
    #[schemars(with = "Vec<String>", extend("minItems" = 1, "maxItems" = 50))]
    pub keys: Vec<Value>,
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
    /// 只查這些協定（alert、http、mail、sip、ike），預設全部。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub protocols: Option<Vec<String>>,
}

/// Validated keys: ES|QL parameters, their display form, and notes.
#[derive(Debug)]
struct ParsedKeys {
    params: Vec<Value>,
    shown: Vec<String>,
    notes: Vec<String>,
}

fn parse_keys(key_type: KeyType, keys: &[Value]) -> Result<ParsedKeys, ToolError> {
    if keys.is_empty() || keys.len() > MAX_KEYS {
        return Err(ToolError::invalid(format!(
            "keys 需要 1～{MAX_KEYS} 個值。"
        )));
    }
    let mut params = Vec::new();
    let mut shown: Vec<String> = Vec::new();
    let mut notes = Vec::new();
    for key in keys {
        let text = match key {
            Value::String(s) => s.trim().to_owned(),
            Value::Number(n) => {
                if key_type == KeyType::FlowId && n.as_u64().is_none_or(|v| v > JS_SAFE_INTEGER) {
                    notes.push(format!(
                        "flow_id `{n}` 是以數字傳入，超過 2^53 的值可能已被 client 四捨五入；請以字串原樣複製後再查一次。"
                    ));
                }
                n.to_string()
            }
            other => {
                return Err(ToolError::invalid(format!(
                    "keys 中的 `{other}` 不是字串或數字。"
                )));
            }
        };
        let param = match key_type {
            KeyType::FlowId => {
                let value = (!text.is_empty()
                    && text.len() <= 20
                    && text.bytes().all(|b| b.is_ascii_digit()))
                .then(|| text.parse::<u64>().ok())
                .flatten()
                .filter(|v| i64::try_from(*v).is_ok())
                .ok_or_else(|| {
                    ToolError::invalid(format!("`{text}` 不是有效的 flow_id（正整數）。"))
                })?;
                Value::from(value)
            }
            KeyType::CommunityId => {
                let valid = text.split_once(':').is_some_and(|(version, hash)| {
                    !version.is_empty()
                        && version.bytes().all(|b| b.is_ascii_digit())
                        && (1..=64).contains(&hash.len())
                        && hash
                            .bytes()
                            .all(|b| b.is_ascii_alphanumeric() || b"+/=".contains(&b))
                });
                if !valid {
                    return Err(ToolError::invalid(format!(
                        "`{text}` 不是有效的 community_id（格式如 1:hO+sN4H+MG5MY/8hIrXPqc4ZQz0=）。"
                    )));
                }
                Value::from(text.clone())
            }
        };
        if !shown.contains(&text) {
            shown.push(text);
            params.push(param);
        }
    }
    Ok(ParsedKeys {
        params,
        shown,
        notes,
    })
}

/// Common per-event columns shown for every protocol (besides summary fields).
const COMMON_FIELDS: &[&str] = &[
    "event_type",
    "src_ip",
    "src_port",
    "dest_ip",
    "dest_port",
    "proto",
    "app_proto",
];

struct TimelineRow {
    time: String,
    protocol: String,
    key: String,
    source: String,
    target: String,
    detail: String,
}

pub async fn correlate(
    es: &EsClient,
    catalog: &Catalog,
    params: &CorrelateParams,
    now: Timestamp,
) -> Result<ToolOutput, ToolError> {
    let ParsedKeys {
        params: key_params,
        shown: shown_keys,
        mut notes,
    } = parse_keys(params.key_type, &params.keys)?;
    let protocols = selected_protocols(catalog, params.protocols.as_deref())?;
    let window = resolve_window(
        catalog,
        &WindowArgs {
            time_range: params.time_range.as_deref(),
            time_from: params.time_from.as_deref(),
            time_to: params.time_to.as_deref(),
        },
        now,
    )?;
    let limits = &catalog.limits;
    let time = catalog.time_field.as_str();
    let key = params.key_type.field();
    let filter = window.es_filter(time);
    let per_protocol = limits.default_rows;

    let mut no_data = Vec::new();
    let mut no_key = Vec::new();
    let mut jobs = Vec::new();
    let mut planned: Vec<(String, &ProtocolDef, Fields)> = Vec::new();
    for (name, def) in protocols {
        if !def.correlation_keys.iter().any(|k| k == key) {
            no_key.push(name);
            continue;
        }
        let mut wanted: Vec<&str> = vec![time, key];
        wanted.extend(COMMON_FIELDS);
        wanted.extend(def.summary_fields.iter().map(String::as_str));
        let Some(fields) = fields_in_window(es, &def.index_pattern, &wanted, &filter).await? else {
            no_data.push(name);
            continue;
        };
        if !fields.has(key) {
            no_key.push(name);
            continue;
        }
        let keep: Vec<&str> = wanted.iter().copied().filter(|f| fields.has(f)).collect();
        let casts: Vec<String> = keep
            .iter()
            .filter(|f| fields.conflicting(f))
            .map(|f| format!("`{f}` = TO_STRING(`{f}`)"))
            .collect();
        let placeholders = vec!["?"; key_params.len()].join(", ");
        let mut query = format!(
            "FROM {}\n| WHERE {} IN ({placeholders})",
            def.index_pattern,
            fields.expr(key)
        );
        if !casts.is_empty() {
            query.push_str(&format!("\n| EVAL {}", casts.join(", ")));
        }
        let keep_list: Vec<String> = keep.iter().map(|f| format!("`{f}`")).collect();
        query.push_str(&format!(
            "\n| KEEP {}\n| SORT `{time}`\n| LIMIT {per_protocol}",
            keep_list.join(", ")
        ));
        let job_params = if fields.conflicting(key) {
            key_params
                .iter()
                .map(|v| Value::from(cell_text(v)))
                .collect()
        } else {
            key_params.clone()
        };
        jobs.push(Job {
            query,
            params: job_params,
        });
        planned.push((name, def, fields));
    }

    let results = run_all(es, &filter, &jobs).await;
    let mut timeline = Vec::new();
    let mut counts = Vec::new();
    let mut warnings = Vec::new();
    let mut failures = Vec::new();
    for ((name, def, _), result) in planned.iter().zip(results) {
        let result = match result {
            Ok(r) => r,
            Err(e) => {
                failures.push((name.clone(), e));
                continue;
            }
        };
        warnings.extend(result.warnings.iter().cloned());
        let n = result.values.len();
        counts.push(if n >= usize::from(per_protocol) {
            format!("{name} {n} 筆（已達每協定上限）")
        } else {
            format!("{name} {n} 筆")
        });
        for row in &result.values {
            let endpoint = |ip: &str, port: &str| {
                let ip = cell_text(column(&result, row, ip));
                let port = cell_text(column(&result, row, port));
                if port.is_empty() {
                    ip
                } else {
                    format!("{ip}:{port}")
                }
            };
            let detail: Vec<String> = def
                .summary_fields
                .iter()
                .filter_map(|f| {
                    let value = cell_text(column(&result, row, f));
                    (!value.is_empty())
                        .then(|| format!("{f}={}", truncate(&value, limits.cell_max_chars)))
                })
                .collect();
            timeline.push(TimelineRow {
                time: cell_text(column(&result, row, time)),
                protocol: name.clone(),
                key: cell_text(column(&result, row, key)),
                source: endpoint("src_ip", "src_port"),
                target: endpoint("dest_ip", "dest_port"),
                detail: detail.join("; "),
            });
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
    timeline.sort_by(|a, b| {
        a.time
            .cmp(&b.time)
            .then_with(|| a.protocol.cmp(&b.protocol))
    });

    let total = timeline.len();
    let mut out = format!(
        "> 時間範圍：{}\n> 追查 {key}（{} 個）：{}\n",
        window.describe(),
        shown_keys.len(),
        escape_cell(&shown_keys.join("、"), 600)
    );
    out.push_str(&status_line("找到", &counts));
    out.push_str(&status_line("此時間範圍沒有資料", &no_data));
    out.push_str(&status_line(&format!("沒有 {key} 欄位（未查）"), &no_key));
    let conflicts: Vec<String> = planned
        .iter()
        .flat_map(|(name, _, f)| {
            f.present
                .iter()
                .filter(|(_, c)| **c)
                .map(move |(field, _)| format!("{field}（{name}）"))
        })
        .collect();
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
            "> 執行的 ES|QL（每個協定一個查詢；`?` 依序代入追查的值）：\n```esql\n{}\n```\n\n",
            queries.join("\n\n")
        ));
    }
    if total == 0 {
        out.push_str(&format!(
            "（這個時間範圍內找不到這些 {key} 的事件。{key} 若來自告警，請用告警時間前後各 1 小時重查；\
             flow_id 只在同一感測器內唯一。）\n"
        ));
        return Ok(ToolOutput { text: out, rows: 0 });
    }

    let mut table = Table::new(
        &["時間", "協定", key, "來源", "目的", "內容"],
        limits.cell_max_chars * 3,
    );
    for row in &timeline {
        table.push([
            &row.time,
            &row.protocol,
            &row.key,
            &row.source,
            &row.target,
            &row.detail,
        ]);
    }
    let budget = limits
        .max_output_chars
        .saturating_sub(out.chars().count() + 200);
    let (markdown, shown) = table.to_markdown_within(budget);
    if shown < total {
        out.push_str(&format!(
            "> ⚠️ 輸出已截斷：只顯示前 {shown}／{total} 筆。請縮小時間範圍、減少 keys 或指定 protocols。\n\n"
        ));
    }
    out.push_str(&untrusted_block(&markdown));
    Ok(ToolOutput {
        text: out,
        rows: total,
    })
}

pub const PIVOT_NAME: &str = "pivot_entity_summary";
pub const PIVOT_DESCRIPTION: &str = "查單一實體在所有協定的全貌：ip（可用 CIDR，例如 10.0.0.0/24）、domain（網域）、email（信箱）、sid（規則 ID）。\
回傳各協定的事件數、來源與目的數、首次與最後出現時間，以及 Top 關聯對象（例如告警規則、目的 IP、網站、寄件者）。\
時間範圍預設最近 24 小時、上限 7 天。適合當作調查的第一步，再用 run_guarded_esql 或 correlate_by_flow 看細節。";

#[derive(Debug, Deserialize, Serialize, JsonSchema)]
pub struct PivotParams {
    /// 實體種類：ip、domain、email、sid
    pub entity_type: EntityType,
    /// 實體的值，例如 203.0.113.10、10.0.0.0/24、victim.example、a@evil.example、2000001
    pub value: String,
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

/// How a field is compared with the entity value.
#[derive(Debug, PartialEq)]
enum Matcher {
    /// `field == ?`
    Equals(Value),
    /// `CIDR_MATCH(field, ?)`
    Cidr(String),
    /// `MV_CONTAINS(field, ?) OR …`: multi-valued fields (recipients) do not
    /// match `==` at all in ES|QL, and SMTP envelopes may wrap the address in `<>`.
    AnyOf(Vec<String>),
}

impl Matcher {
    /// The entity as it appears in results, to drop it from its own top lists.
    fn displays_as(&self, value: &str) -> bool {
        match self {
            Self::Equals(v) => cell_text(v) == value,
            Self::Cidr(_) => false,
            Self::AnyOf(vs) => vs.iter().any(|v| v == value),
        }
    }

    fn condition(&self, expr: &str, params: &mut Vec<Value>) -> String {
        match self {
            Self::Equals(v) => {
                // A field read through TO_STRING (type drift) compares as text.
                params.push(if expr.starts_with("TO_STRING(") {
                    Value::from(cell_text(v))
                } else {
                    v.clone()
                });
                format!("{expr} == ?")
            }
            Self::Cidr(c) => {
                params.push(Value::from(c.clone()));
                format!("CIDR_MATCH(TO_IP({expr}), ?)")
            }
            Self::AnyOf(vs) => {
                let parts: Vec<String> = vs
                    .iter()
                    .map(|v| {
                        params.push(Value::from(v.clone()));
                        format!("MV_CONTAINS({expr}, ?)")
                    })
                    .collect();
                parts.join(" OR ")
            }
        }
    }
}

fn parse_entity(kind: EntityType, raw: &str) -> Result<(Matcher, String), ToolError> {
    let value = raw.trim();
    let bad =
        |what: &str| ToolError::invalid(format!("`{}` 不是有效的{what}。", escape_cell(value, 80)));
    match kind {
        EntityType::Ip => {
            if let Some((addr, prefix)) = value.split_once('/') {
                let addr: std::net::IpAddr = addr.parse().map_err(|_| bad("IP 或 CIDR"))?;
                let max = if addr.is_ipv4() { 32 } else { 128 };
                let prefix: u8 = prefix
                    .parse()
                    .ok()
                    .filter(|p| *p <= max)
                    .ok_or_else(|| bad("CIDR"))?;
                let cidr = format!("{addr}/{prefix}");
                Ok((Matcher::Cidr(cidr.clone()), cidr))
            } else {
                let addr: std::net::IpAddr = value.parse().map_err(|_| bad("IP"))?;
                Ok((
                    Matcher::Equals(Value::from(addr.to_string())),
                    addr.to_string(),
                ))
            }
        }
        EntityType::Domain => {
            let domain = value.trim_end_matches('.').to_ascii_lowercase();
            let ok = !domain.is_empty()
                && domain.len() <= 253
                && domain
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"-._".contains(&b));
            if !ok {
                return Err(bad("網域"));
            }
            Ok((Matcher::Equals(Value::from(domain.clone())), domain))
        }
        EntityType::Email => {
            let email = value.trim_start_matches('<').trim_end_matches('>').trim();
            let ok = email.len() <= 254
                && email.matches('@').count() == 1
                && !email.starts_with('@')
                && !email.ends_with('@')
                && !email
                    .chars()
                    .any(|c| c.is_whitespace() || c.is_control() || "<>\"'`|,;()[]\\".contains(c));
            if !ok {
                return Err(bad("信箱"));
            }
            Ok((
                Matcher::AnyOf(vec![email.to_owned(), format!("<{email}>")]),
                email.to_owned(),
            ))
        }
        EntityType::Sid => {
            let sid: u64 = (value.len() <= 10
                && !value.is_empty()
                && value.bytes().all(|b| b.is_ascii_digit()))
            .then(|| value.parse().ok())
            .flatten()
            .ok_or_else(|| bad("規則 SID（正整數）"))?;
            Ok((Matcher::Equals(Value::from(sid)), sid.to_string()))
        }
    }
}

struct PivotPlan {
    protocol: String,
    matched: Vec<String>,
    condition: String,
    summary_job: usize,
    /// (field, job index)
    top_jobs: Vec<(String, usize)>,
}

pub async fn pivot(
    es: &EsClient,
    catalog: &Catalog,
    params: &PivotParams,
    now: Timestamp,
) -> Result<ToolOutput, ToolError> {
    let kind = params.entity_type;
    let (matcher, shown) = parse_entity(kind, &params.value)?;
    let Some(entity_fields) = catalog.entity_fields.get(&kind) else {
        return Err(ToolError::invalid(format!(
            "protocols.yaml 沒有設定 entity_fields.{}，無法查詢這種實體。",
            kind.as_str()
        )));
    };
    let window = resolve_window(
        catalog,
        &WindowArgs {
            time_range: params.time_range.as_deref(),
            time_from: params.time_from.as_deref(),
            time_to: params.time_to.as_deref(),
        },
        now,
    )?;
    let limits = &catalog.limits;
    let time = catalog.time_field.as_str();
    let filter = window.es_filter(time);

    let mut no_data = Vec::new();
    let mut no_fields = Vec::new();
    let mut jobs: Vec<Job> = Vec::new();
    let mut plans: Vec<PivotPlan> = Vec::new();
    for (name, def) in &catalog.protocols {
        let mut wanted: Vec<&str> = vec![time, "src_ip", "dest_ip"];
        wanted.extend(entity_fields.iter().map(String::as_str));
        wanted.extend(def.top_fields.iter().map(String::as_str));
        let Some(fields) = fields_in_window(es, &def.index_pattern, &wanted, &filter).await? else {
            no_data.push(name.clone());
            continue;
        };
        let matched: Vec<String> = entity_fields
            .iter()
            .filter(|f| fields.has(f))
            .cloned()
            .collect();
        if matched.is_empty() {
            no_fields.push(name.clone());
            continue;
        }
        let build_where = |params: &mut Vec<Value>| -> String {
            let parts: Vec<String> = matched
                .iter()
                .map(|f| format!("({})", matcher.condition(&fields.expr(f), params)))
                .collect();
            parts.join(" OR ")
        };
        let mut summary_params = Vec::new();
        let condition = build_where(&mut summary_params);
        let mut stats =
            format!("events = COUNT(*), first_seen = MIN(`{time}`), last_seen = MAX(`{time}`)");
        for (column, field) in [("sources", "src_ip"), ("targets", "dest_ip")] {
            if fields.has(field) {
                stats.push_str(&format!(
                    ", {column} = COUNT_DISTINCT({})",
                    fields.expr(field)
                ));
            }
        }
        let summary_job = jobs.len();
        jobs.push(Job {
            query: format!(
                "FROM {}\n| WHERE {condition}\n| STATS {stats}\n| LIMIT 1",
                def.index_pattern
            ),
            params: summary_params,
        });
        let mut top_jobs = Vec::new();
        for field in def.top_fields.iter().filter(|f| fields.has(f)) {
            let mut top_params = Vec::new();
            let condition = build_where(&mut top_params);
            top_jobs.push((field.clone(), jobs.len()));
            jobs.push(Job {
                query: format!(
                    "FROM {}\n| WHERE {condition}\n| STATS n = COUNT(*) BY value = TO_STRING({})\n| SORT n DESC\n| LIMIT {}",
                    def.index_pattern,
                    fields.expr(field),
                    TOP_VALUES + 1
                ),
                params: top_params,
            });
        }
        plans.push(PivotPlan {
            protocol: name.clone(),
            matched,
            condition,
            summary_job,
            top_jobs,
        });
    }

    let mut results: Vec<Option<Result<EsqlResult, EsError>>> = run_all(es, &filter, &jobs)
        .await
        .into_iter()
        .map(Some)
        .collect();
    let mut take = |i: usize| results[i].take().expect("each job read once");

    let mut summary = Table::new(
        &["協定", "事件數", "來源數", "目的數", "首次", "最後"],
        limits.cell_max_chars,
    );
    let mut tops = Table::new(
        &["協定", "關聯欄位", "Top 值（筆數）"],
        limits.cell_max_chars * 4,
    );
    let mut total = 0u64;
    let mut warnings = Vec::new();
    let mut failures: Vec<(String, EsError)> = Vec::new();
    let mut matched_lines = Vec::new();
    for plan in &plans {
        matched_lines.push(format!("{}（{}）", plan.protocol, plan.matched.join("、")));
        let result = match take(plan.summary_job) {
            Ok(r) => r,
            Err(e) => {
                failures.push((plan.protocol.clone(), e));
                for (_, job) in &plan.top_jobs {
                    let _ = take(*job);
                }
                continue;
            }
        };
        warnings.extend(result.warnings.iter().cloned());
        let row = result.values.first().map(Vec::as_slice).unwrap_or_default();
        let events = column(&result, row, "events").as_u64().unwrap_or(0);
        total += events;
        summary.push([
            plan.protocol.clone(),
            events.to_string(),
            cell_text(column(&result, row, "sources")),
            cell_text(column(&result, row, "targets")),
            cell_text(column(&result, row, "first_seen")),
            cell_text(column(&result, row, "last_seen")),
        ]);
        for (field, job) in &plan.top_jobs {
            let result = match take(*job) {
                Ok(r) => r,
                Err(e) => {
                    failures.push((format!("{}.{field}", plan.protocol), e));
                    continue;
                }
            };
            warnings.extend(result.warnings.iter().cloned());
            if events == 0 {
                continue;
            }
            let values: Vec<String> = result
                .values
                .iter()
                .filter_map(|row| {
                    let value = cell_text(column(&result, row, "value"));
                    let n = cell_text(column(&result, row, "n"));
                    if matcher.displays_as(&value) {
                        return None;
                    }
                    let value = if value.is_empty() {
                        "（無此欄位）".to_owned()
                    } else {
                        value
                    };
                    Some(format!("{} ({n})", truncate(&value, 120)))
                })
                .take(TOP_VALUES)
                .collect();
            if !values.is_empty() {
                tops.push([plan.protocol.clone(), field.clone(), values.join("、")]);
            }
        }
    }
    if !failures.is_empty()
        && plans
            .iter()
            .all(|p| failures.iter().any(|(n, _)| *n == p.protocol))
    {
        return Err(failures.remove(0).1.into());
    }

    let mut out = format!(
        "> 實體：{} `{}`｜時間範圍：{}\n",
        kind.as_str(),
        escape_cell(&shown, 260),
        window.describe()
    );
    out.push_str(&status_line("比對欄位", &matched_lines));
    out.push_str(&status_line("此時間範圍沒有資料", &no_data));
    out.push_str(&status_line("沒有可比對的欄位（未查）", &no_fields));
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
            .map(|p| format!("{}: WHERE {}", p.protocol, p.condition))
            .collect();
        out.push_str(&format!(
            "> 查詢條件（`?` 代入實體值；每個協定再分別做 STATS 摘要與 Top 值統計）：\n```esql\n{}\n```\n\n",
            conditions.join("\n")
        ));
    }
    if total == 0 {
        out.push_str("（這個時間範圍內各協定都沒有這個實體的事件。可放寬時間範圍，或用 inspect_field_values 確認值的實際寫法。）\n");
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

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn flow_ids_are_validated_and_precision_risks_flagged() {
        let ParsedKeys {
            params,
            shown,
            notes,
        } = parse_keys(
            KeyType::FlowId,
            &[
                json!("1234567890123456789"),
                json!(" 1234567890123456789 "),
                json!(42),
            ],
        )
        .unwrap();
        assert_eq!(params, vec![json!(1_234_567_890_123_456_789u64), json!(42)]);
        assert_eq!(shown, ["1234567890123456789", "42"]);
        assert!(notes.is_empty());

        let big: Value = serde_json::from_str("1234567890123456800").unwrap();
        let parsed = parse_keys(KeyType::FlowId, &[big]).unwrap();
        assert!(parsed.notes[0].contains("字串原樣複製"), "{parsed:?}");

        for bad in [
            json!("12a"),
            json!("-1"),
            json!("99999999999999999999"),
            json!(true),
            json!(""),
        ] {
            assert!(
                parse_keys(KeyType::FlowId, std::slice::from_ref(&bad)).is_err(),
                "{bad}"
            );
        }
        assert!(parse_keys(KeyType::FlowId, &[]).is_err());
        assert!(parse_keys(KeyType::FlowId, &vec![json!("1"); 51]).is_err());
    }

    #[test]
    fn community_ids_are_validated() {
        assert!(
            parse_keys(
                KeyType::CommunityId,
                &[json!("1:hO+sN4H+MG5MY/8hIrXPqc4ZQz0=")]
            )
            .is_ok()
        );
        for bad in ["hO+sN4H", "1:a\"b", "1:", "x:abc", "1:a b"] {
            assert!(
                parse_keys(KeyType::CommunityId, &[json!(bad)]).is_err(),
                "{bad}"
            );
        }
    }

    #[test]
    fn entities_are_validated_and_normalized() {
        assert_eq!(
            parse_entity(EntityType::Ip, " 203.0.113.10 ").unwrap(),
            (
                Matcher::Equals(json!("203.0.113.10")),
                "203.0.113.10".into()
            )
        );
        assert_eq!(
            parse_entity(EntityType::Ip, "10.0.0.0/24").unwrap().0,
            Matcher::Cidr("10.0.0.0/24".into())
        );
        assert!(parse_entity(EntityType::Ip, "10.0.0.0/33").is_err());
        assert!(parse_entity(EntityType::Ip, "10.0.0.1\" OR true").is_err());
        assert_eq!(
            parse_entity(EntityType::Domain, "Victim.Example.")
                .unwrap()
                .1,
            "victim.example"
        );
        assert!(parse_entity(EntityType::Domain, "a b").is_err());
        assert_eq!(
            parse_entity(EntityType::Email, "<a@evil.example>")
                .unwrap()
                .0,
            Matcher::AnyOf(vec!["a@evil.example".into(), "<a@evil.example>".into()])
        );
        assert!(parse_entity(EntityType::Email, "a@b@c").is_err());
        assert!(parse_entity(EntityType::Email, "a\"@b").is_err());
        assert_eq!(
            parse_entity(EntityType::Sid, "2000001").unwrap().0,
            Matcher::Equals(json!(2_000_001))
        );
        assert!(parse_entity(EntityType::Sid, "20000010000").is_err());
    }

    #[test]
    fn conditions_use_parameters_and_casts() {
        let fields = Fields {
            present: [
                ("src_ip".to_owned(), false),
                ("smtp.rcpt_to".to_owned(), true),
            ]
            .into(),
        };
        let mut params = Vec::new();
        let m = Matcher::AnyOf(vec!["a@x".into(), "<a@x>".into()]);
        assert_eq!(
            m.condition(&fields.expr("smtp.rcpt_to"), &mut params),
            "MV_CONTAINS(TO_STRING(`smtp.rcpt_to`), ?) OR MV_CONTAINS(TO_STRING(`smtp.rcpt_to`), ?)"
        );
        assert_eq!(params, vec![json!("a@x"), json!("<a@x>")]);
        let mut params = Vec::new();
        assert_eq!(
            Matcher::Cidr("10.0.0.0/8".into()).condition(&fields.expr("src_ip"), &mut params),
            "CIDR_MATCH(TO_IP(`src_ip`), ?)"
        );
        assert!(m.displays_as("<a@x>"));
        let mut params = Vec::new();
        Matcher::Equals(json!(2_000_001)).condition("TO_STRING(`alert.signature_id`)", &mut params);
        assert_eq!(params, vec![json!("2000001")]);
    }
}
