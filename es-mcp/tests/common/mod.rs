//! Shared by the end-to-end tests: a real Elasticsearch 9.4.2 (Basic license),
//! available only inside `scripts/dev.sh e2e` (`ES_E2E_URL`).
#![allow(dead_code)]

use std::time::Duration;

use es_mcp::{
    config::{Catalog, EsAuth, EsConfig},
    es_client::EsClient,
    tools::{
        ToolError, ToolOutput,
        correlation::{CorrelateParams, SummarizeParams},
        esql::{self, EsqlParams},
        values::FieldValuesParams,
    },
};
use jiff::{SignedDuration, Timestamp};
use serde_json::{Value, json};

pub struct Admin {
    pub http: reqwest::Client,
    pub url: String,
    pub password: String,
}

impl Admin {
    /// `None` outside `scripts/dev.sh e2e`.
    pub async fn connect() -> Option<Self> {
        let Ok(url) = std::env::var("ES_E2E_URL") else {
            eprintln!("ES_E2E_URL not set; run scripts/dev.sh e2e");
            return None;
        };
        let admin = Self {
            http: reqwest::Client::new(),
            url,
            password: std::env::var("ES_E2E_PASSWORD").unwrap(),
        };
        // The license appears a moment after the cluster turns yellow.
        let mut license = Value::Null;
        for _ in 0..30 {
            license = admin.call(reqwest::Method::GET, "/_license", None).await;
            if !license["license"]["type"].is_null() {
                break;
            }
            tokio::time::sleep(Duration::from_secs(1)).await;
        }
        assert_eq!(
            license["license"]["type"], "basic",
            "e2e must run on the free license"
        );
        Some(admin)
    }

    pub fn client(&self, auth: EsAuth, catalog: &Catalog) -> EsClient {
        EsClient::new(
            &EsConfig {
                url: self.url.clone(),
                auth,
                ca_cert_pem: None,
                request_timeout: Duration::from_secs(30),
            },
            &catalog.limits,
        )
        .unwrap()
    }

    pub async fn call(&self, method: reqwest::Method, path: &str, body: Option<Value>) -> Value {
        let mut request = self
            .http
            .request(method, format!("{}{path}", self.url))
            .basic_auth("elastic", Some(&self.password));
        if let Some(body) = body {
            request = request.json(&body);
        }
        let response = request.send().await.unwrap();
        let status = response.status();
        let body: Value = response.json().await.unwrap_or(Value::Null);
        assert!(
            status.is_success() || status == 404,
            "{path}: {status} {body}"
        );
        body
    }

    pub async fn bulk(&self, index: &str, docs: &[Value]) {
        let mut ndjson = String::new();
        for doc in docs {
            ndjson.push_str(&json!({ "create": { "_index": index } }).to_string());
            ndjson.push('\n');
            ndjson.push_str(&doc.to_string());
            ndjson.push('\n');
        }
        let response = self
            .http
            .post(format!("{}/_bulk?refresh=true", self.url))
            .basic_auth("elastic", Some(&self.password))
            .header("Content-Type", "application/x-ndjson")
            .body(ndjson)
            .send()
            .await
            .unwrap();
        let body: Value = response.json().await.unwrap();
        assert_eq!(body["errors"], false, "bulk {index}: {body}");
    }
}

pub fn ago(now: Timestamp, minutes: i64) -> String {
    (now - SignedDuration::from_mins(minutes)).to_string()
}

/// A read-only key for the catalog's indices.
pub async fn read_only_api_key(admin: &Admin, catalog: &Catalog) -> String {
    let indices: Vec<&str> = catalog
        .datasets
        .values()
        .map(|d| d.index.as_str())
        .collect();
    let body = admin
        .call(
            reqwest::Method::POST,
            "/_security/api_key",
            Some(json!({
                "name": "es-mcp-e2e",
                "expiration": "1h",
                "role_descriptors": { "es_mcp_read": {
                    // No cluster privileges: ES|QL and cancelling one's own async
                    // query need none, and `monitor` would allow inference calls.
                    "cluster": [],
                    "indices": [{ "names": indices, "privileges": ["read", "view_index_metadata"] }]
                } }
            })),
        )
        .await;
    body["encoded"].as_str().unwrap().to_owned()
}

pub const READER: (&str, &str) = ("es-mcp-e2e", "e2e-reader-password");

/// A user whose role only reads the catalog's indices, as documented in docs/setup.md.
pub async fn read_only_user(admin: &Admin, catalog: &Catalog) -> EsAuth {
    let indices: Vec<&str> = catalog
        .datasets
        .values()
        .map(|d| d.index.as_str())
        .collect();
    let (username, password) = READER;
    let role = json!({
        "cluster": [],
        "indices": [{ "names": indices, "privileges": ["read", "view_index_metadata"] }]
    });
    let user = json!({ "password": password, "roles": [username] });
    for (kind, body) in [("role", role), ("user", user)] {
        let path = format!("/_security/{kind}/{username}");
        admin.call(reqwest::Method::PUT, &path, Some(body)).await;
    }
    EsAuth::Basic {
        username: username.into(),
        password: password.into(),
    }
}

pub fn ok(result: Result<ToolOutput, ToolError>) -> String {
    match result {
        Ok(out) => out.text,
        Err(e) => panic!("tool failed: {e}"),
    }
}

pub fn err(result: Result<ToolOutput, ToolError>) -> String {
    match result {
        Ok(out) => panic!("expected an error, got:\n{}", out.text),
        Err(e) => e.to_string(),
    }
}

pub fn field_values(dataset: &str, field: &str) -> FieldValuesParams {
    FieldValuesParams {
        dataset: dataset.into(),
        field: field.into(),
        time_range: None,
        time_from: None,
        time_to: None,
        top_n: None,
    }
}

pub fn esql_params(query: &str, time_range: Option<&str>) -> EsqlParams {
    EsqlParams {
        query: query.into(),
        time_range: time_range.map(Into::into),
        time_from: None,
        time_to: None,
        max_rows: None,
        params: None,
    }
}

pub fn correlate_params(key: &str, values: Vec<Value>, time_range: &str) -> CorrelateParams {
    CorrelateParams {
        key: key.into(),
        values,
        time_range: Some(time_range.into()),
        time_from: None,
        time_to: None,
        datasets: None,
    }
}

pub fn summarize_params(key: &str, value: &str, time_range: &str) -> SummarizeParams {
    SummarizeParams {
        key: key.into(),
        value: json!(value),
        time_range: Some(time_range.into()),
        time_from: None,
        time_to: None,
    }
}

/// Runs every ```esql block of `dir/*/SKILL.md` through the guard on real ES
/// and returns (skill name, combined output).
pub async fn run_skill_blocks(
    es: &EsClient,
    catalog: &Catalog,
    dir: &str,
    now: Timestamp,
) -> Vec<(String, String)> {
    let mut skills = Vec::new();
    for entry in std::fs::read_dir(dir).unwrap() {
        let folder = entry.unwrap().path();
        let Ok(text) = std::fs::read_to_string(folder.join("SKILL.md")) else {
            continue;
        };
        let mut output = String::new();
        for block in text.split("```esql\n").skip(1) {
            let (query, after) = block.split_once("```").unwrap();
            let query = query.lines().map(str::trim).collect::<Vec<_>>().join("\n");
            let mut params = esql_params(query.trim(), Some("24h"));
            params.params = after
                .lines()
                .map(str::trim)
                .find(|l| !l.is_empty())
                .and_then(|l| l.strip_prefix("參數：`")?.strip_suffix('`'))
                .map(|json| serde_json::from_str(json).expect("參數 line is a JSON object"));
            match esql::run(es, catalog, &params, now).await {
                Ok(out) => output.push_str(&out.text),
                Err(e) => panic!("{}: ES|QL block failed: {e}\n{query}", folder.display()),
            }
        }
        let name = folder.file_name().unwrap().to_string_lossy().into_owned();
        skills.push((name, output));
    }
    skills
}
