//! Subcommands for writing and checking `datasets.yaml`. Results go to stdout.

use std::{collections::BTreeMap, process::ExitCode};

use anyhow::{Context, Result, bail, ensure};
use serde_json::json;

use crate::{
    config::{
        Catalog, DatasetDef, EsConfig, Limits, is_field_name, is_ident, is_index_pattern,
        pattern_covers,
    },
    es_client::{EsClient, FieldCapsResponse},
    field_types::{TypeMap, is_date},
    mcp::tool_names,
    tools::{catalog::summarize, cell_text},
};

const USAGE: &str = "用法：
  es-mcp                                        啟動 MCP server
  es-mcp init-dataset --name NAME --index PATTERN  讀 ES 的 mapping，輸出 datasets.yaml 草稿
  es-mcp check-datasets                         檢查 ES 認證、權限，以及 datasets.yaml 與 ES 是否相符
  es-mcp check-datasets --offline               只檢查設定，輸出 JSON 摘要
環境變數與 MCP server 相同（ES_URL、ES_USERNAME、ES_PASSWORD_FILE、ES_CA_CERT、ES_MCP_CONFIG_DIR）。";

pub async fn run(args: &[String]) -> Result<ExitCode> {
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    match args.as_slice() {
        ["init-dataset", rest @ ..] => {
            let (name, index) = init_args(rest)?;
            let es = EsClient::new(&EsConfig::from_env()?, &Limits::default())?;
            let caps = es.field_caps(index, "*", None).await?;
            print!("{}", draft(name, index, &caps)?);
            Ok(ExitCode::SUCCESS)
        }
        ["check-datasets", "--offline"] => {
            println!("{}", offline_summary(&Catalog::from_env()?));
            Ok(ExitCode::SUCCESS)
        }
        ["check-datasets"] => {
            let catalog = Catalog::from_env()?;
            let es = EsClient::new(&EsConfig::from_env()?, &catalog.limits)?;
            check_datasets(&es, &catalog).await
        }
        ["--help" | "-h" | "help"] => {
            println!("{USAGE}");
            Ok(ExitCode::SUCCESS)
        }
        _ => bail!("無法辨識的參數：{}\n{USAGE}", args.join(" ")),
    }
}

fn init_args<'a>(args: &[&'a str]) -> Result<(&'a str, &'a str)> {
    let (name, index) = match *args {
        ["--name", name, "--index", index] | ["--index", index, "--name", name] => (name, index),
        _ => bail!("init-dataset 需要 --name 與 --index\n{USAGE}"),
    };
    ensure!(is_ident(name), "--name {name:?} 只能用小寫英數字與 _");
    ensure!(
        is_index_pattern(index),
        "--index {index:?} 必須是單一本地 pattern（小寫英數字與 - _ .，結尾可加 *）"
    );
    Ok((name, index))
}

/// A `datasets.yaml` that es-mcp accepts as it is.
fn draft(name: &str, index: &str, caps: &FieldCapsResponse) -> Result<String> {
    ensure!(
        !caps.indices.is_empty(),
        "找不到符合 {index} 的索引：索引不存在，或沒有讀取權限"
    );
    let rows = summarize(caps);
    let (usable, unusable): (Vec<_>, Vec<_>) = rows.iter().partition(|r| is_field_name(&r.name));
    let dates: Vec<&str> = usable
        .iter()
        .filter(|r| r.types.iter().all(|t| is_date(t)))
        .map(|r| r.name.as_str())
        .collect();
    let time = dates
        .iter()
        .find(|d| **d == "@timestamp")
        .or(dates.first())
        .copied();

    let mut out = format!(
        "# 由 {} 個索引的 mapping 產生。補上 description 與 fields 的說明，刪掉不需要說明的欄位。\n\
         datasets:\n  {}:\n    index: {}\n    description: \"\"\n",
        caps.indices.len(),
        yaml_key(name),
        json!(index)
    );
    match time {
        Some(time) => {
            let others: Vec<&str> = dates.iter().copied().filter(|d| *d != time).collect();
            let note = if others.is_empty() {
                "唯一的 date 欄位".to_owned()
            } else {
                format!("推測值，其他 date 欄位：{}", others.join("、"))
            };
            out.push_str(&format!("    time_field: {}  # {note}\n", json!(time)));
        }
        None => out.push_str("    # 沒有 date 欄位，不設 time_field：查詢不套用時間範圍\n"),
    }
    if usable.is_empty() {
        out.push_str("    fields: {}\n");
    } else {
        out.push_str("    fields:\n");
    }
    for row in usable {
        let group = if row.aggregatable && row.types == ["keyword"] {
            "，可聚合"
        } else {
            ""
        };
        out.push_str(&format!(
            "      {}: \"\"  # {}{group}\n",
            yaml_key(&row.name),
            row.types.join("、")
        ));
    }
    for row in unusable {
        out.push_str(&format!(
            "      # 名稱含不支援的字元，略過：{}\n",
            json!(row.name)
        ));
    }
    out.push_str(
        "    hidden_fields: []   # 只能過濾、不回傳的欄位\n    \
         summary_fields: []  # correlate_by_key 每筆顯示的欄位\n    \
         top_fields: []      # summarize_by_key 統計 Top 值的欄位，最多 2 個\n",
    );
    Catalog::from_yaml(&out).context("產生的草稿無效")?;
    Ok(out)
}

/// Plain when YAML reads it back as the same string, quoted otherwise.
fn yaml_key(name: &str) -> String {
    const SPECIAL: [&str; 12] = [
        "true", "false", "null", "yes", "no", "on", "off", "y", "n", "nan", "inf", "none",
    ];
    let plain = name.starts_with(|c: char| c.is_ascii_alphabetic())
        && !name.contains('@')
        && !SPECIAL.contains(&name.to_ascii_lowercase().as_str());
    if plain {
        name.to_owned()
    } else {
        json!(name).to_string()
    }
}

fn offline_summary(catalog: &Catalog) -> serde_json::Value {
    let datasets: serde_json::Map<String, serde_json::Value> = catalog
        .datasets
        .iter()
        .map(|(name, d)| {
            (
                name.clone(),
                json!({ "index": d.index, "time_field": d.time_field }),
            )
        })
        .collect();
    json!({ "datasets": datasets, "tools": tool_names(catalog) })
}

async fn check_datasets(es: &EsClient, catalog: &Catalog) -> Result<ExitCode> {
    let identity = es.authenticate().await.context("ES 認證失敗")?;
    println!(
        "  ok: ES 認證成功：{}（{}）",
        identity.username, identity.authentication_type
    );
    let excess = wrong_privileges(es, catalog).await?;
    let mut failed = !excess.is_empty();
    if failed {
        println!(
            "  失敗: 權限不符，role 只能有 datasets.yaml 中索引的 read 與 view_index_metadata：{}",
            excess.join("、")
        );
    } else {
        println!("  ok: 權限只有 datasets.yaml 中索引的 read 與 view_index_metadata");
    }
    let mut owners: BTreeMap<String, &str> = BTreeMap::new();
    for (name, def) in &catalog.datasets {
        match check_dataset(es, catalog, name, def).await {
            Ok((summary, warnings, indices)) => {
                println!("  ok: {name}：{summary}");
                for warning in warnings {
                    println!("  警告: {name}：{warning}");
                }
                for index in indices {
                    if let Some(other) = owners.insert(index.clone(), name) {
                        failed = true;
                        println!(
                            "  失敗: {name}：索引 {index} 也屬於資料集 {other}（例如 alias 指向同一個索引）；一個索引只能屬於一個資料集"
                        );
                    }
                }
            }
            Err(error) => {
                failed = true;
                println!("  失敗: {name}：{error:#}");
            }
        }
    }
    Ok(if failed {
        ExitCode::FAILURE
    } else {
        ExitCode::SUCCESS
    })
}

/// Privileges missing on the configured indices, or granted beyond them.
async fn wrong_privileges(es: &EsClient, catalog: &Catalog) -> Result<Vec<String>> {
    const READ: [&str; 2] = ["read", "view_index_metadata"];
    let allowed: Vec<&str> = catalog
        .datasets
        .values()
        .map(|d| d.index.as_str())
        .collect();
    let others: Vec<&str> = [
        ".kibana*",
        ".security*",
        ".async-search*",
        "logs-*",
        "metrics-*",
        "*",
    ]
    .into_iter()
    .filter(|other| !allowed.iter().any(|index| pattern_covers(index, other)))
    .collect();
    let body = json!({
        "cluster": ["monitor", "manage", "manage_security", "manage_api_key", "manage_own_api_key", "all"],
        "index": [
            { "names": allowed, "privileges": READ },
            { "names": allowed, "privileges": [
                "write", "index", "create", "create_doc", "delete", "manage", "create_index", "delete_index"
            ] },
            { "names": others, "privileges": ["read"] },
        ]
    });
    let reply = es.has_privileges(&body).await?;
    let mut wrong: Vec<String> = reply
        .cluster
        .iter()
        .filter(|(_, granted)| **granted)
        .map(|(privilege, _)| format!("多了 cluster:{privilege}"))
        .collect();
    for (index, privileges) in &reply.index {
        for (privilege, granted) in privileges {
            let wanted = READ.contains(&privilege.as_str()) && allowed.contains(&index.as_str());
            if *granted != wanted {
                let state = if *granted { "多了" } else { "缺少" };
                wrong.push(format!("{state} {index}:{privilege}"));
            }
        }
    }
    Ok(wrong)
}

async fn check_dataset(
    es: &EsClient,
    catalog: &Catalog,
    name: &str,
    def: &DatasetDef,
) -> Result<(String, Vec<String>, Vec<String>)> {
    let caps = es.field_caps(&def.index, "*", None).await?;
    ensure!(
        !caps.indices.is_empty(),
        "找不到符合 {} 的索引（不存在，或沒有讀取權限）",
        def.index
    );
    let types = TypeMap::new(&caps);
    if let Some(time) = &def.time_field {
        let kinds = types.types(time);
        ensure!(!kinds.is_empty(), "time_field {time} 不存在");
        ensure!(
            kinds.iter().all(|k| is_date(k)),
            "time_field {time} 的型別是 {}，必須是 date",
            kinds.join("、")
        );
    }
    let query = format!("FROM {} | STATS n = COUNT(*) | LIMIT 1", def.index);
    let result = es.esql(&query, None).await?;
    let count = result
        .values
        .first()
        .and_then(|row| row.first())
        .map(cell_text)
        .unwrap_or_default();
    ensure!(
        !matches!(count.as_str(), "" | "0"),
        "{} 沒有資料",
        def.index
    );

    let mut warnings = Vec::new();
    let lists = [
        ("fields", def.fields.keys().collect::<Vec<_>>()),
        ("hidden_fields", def.hidden_fields.iter().collect()),
        ("summary_fields", def.summary_fields.iter().collect()),
        ("top_fields", def.top_fields.iter().collect()),
    ]
    .map(|(list, fields)| (list.to_owned(), fields));
    let keys = catalog.keys.iter().filter_map(|(key, k)| {
        let fields = k.fields.get(name)?;
        Some((format!("keys.{key}"), fields.iter().collect()))
    });
    for (list, fields) in lists.into_iter().chain(keys) {
        // Looked up in the raw reply: objects are valid hidden_fields.
        let missing: Vec<&str> = fields
            .into_iter()
            .filter(|f| !caps.fields.contains_key(*f))
            .map(String::as_str)
            .collect();
        if !missing.is_empty() {
            warnings.push(format!("{list} 中不存在的欄位：{}", missing.join("、")));
        }
    }
    let summary = format!(
        "{} 個索引、{count} 筆，時間欄位 {}",
        caps.indices.len(),
        def.time_field.as_deref().unwrap_or("無")
    );
    Ok((summary, warnings, caps.indices))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn caps(fields: serde_json::Value) -> FieldCapsResponse {
        serde_json::from_value(json!({ "indices": ["a-1", "a-2"], "fields": fields })).unwrap()
    }

    #[test]
    fn drafts_load_unchanged() {
        let cap =
            |kind: &str| json!({ kind: { "searchable": true, "aggregatable": kind != "text" } });
        let text = draft(
            "fw",
            "a-*",
            &caps(json!({
                "created": cap("date"), "@timestamp": cap("date_nanos"), "action": cap("keyword"),
                "no": cap("long"), "1st": cap("text"), "has space": cap("keyword"), "obj": { "object": {} }
            })),
        )
        .unwrap();
        for expected in [
            "time_field: \"@timestamp\"  # 推測值，其他 date 欄位：created",
            "      action: \"\"  # keyword，可聚合",
            "      \"no\": \"\"  # long",
            "      \"1st\": \"\"  # text",
            "# 名稱含不支援的字元，略過：\"has space\"",
        ] {
            assert!(text.contains(expected), "{expected}:\n{text}");
        }
        let catalog = Catalog::from_yaml(&text).unwrap();
        let def = &catalog.datasets["fw"];
        assert_eq!(def.fields.len(), 5);
        assert_eq!(def.field_description("action"), None);
        assert_eq!(tool_names(&catalog).len(), 4, "no keys, no key tools");

        let text = draft("products", "a", &caps(json!({ "sku": cap("keyword") }))).unwrap_err();
        assert!(format!("{text:#}").contains("草稿無效"), "one-letter index");
        let text = draft(
            "products",
            "products",
            &caps(json!({ "sku": cap("keyword") })),
        )
        .unwrap();
        assert!(text.contains("不設 time_field"), "{text}");
        assert!(draft("x", "a-*", &caps(json!({}))).is_ok());
        assert!(draft("x", "a-*", &serde_json::from_str("{}").unwrap()).is_err());
    }

    #[test]
    fn arguments_are_checked() {
        assert_eq!(
            init_args(&["--name", "fw", "--index", "fw-*"]).unwrap(),
            ("fw", "fw-*")
        );
        assert_eq!(
            init_args(&["--index", "fw-*", "--name", "fw"]).unwrap(),
            ("fw", "fw-*")
        );
        for bad in [
            &["--name", "fw"][..],
            &["--name", "FW", "--index", "fw-*"],
            &["--name", "fw", "--index", "*"],
        ] {
            assert!(init_args(bad).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn offline_summary_lists_tools() {
        let catalog =
            Catalog::from_yaml(include_str!("../../examples/orders/datasets.yaml")).unwrap();
        let summary = offline_summary(&catalog);
        assert_eq!(summary["datasets"]["products"]["index"], "products");
        assert!(summary["datasets"]["products"]["time_field"].is_null());
        assert_eq!(summary["tools"].as_array().unwrap().len(), 6);
    }
}
