//! Minimal Elasticsearch 9.x client over `reqwest` + rustls.
//!
//! Only the endpoints the tools need are wrapped. The client authenticates with
//! a read-only user or API key; the ES role is the real permission boundary.

use std::{collections::BTreeMap, sync::Arc, time::Duration};

use anyhow::{Context, Result, ensure};
use base64::{Engine, prelude::BASE64_STANDARD as BASE64};
use reqwest::{
    Method, StatusCode,
    header::{AUTHORIZATION, HeaderMap, HeaderValue},
};
use serde::Deserialize;
use serde_json::Value;

use tokio::sync::Semaphore;

use crate::{
    config::{EsAuth, EsConfig, Limits},
    field_types::{TypeCache, TypeMap},
};

/// How long a call waits for a free query slot before giving up.
const SLOT_WAIT: Duration = Duration::from_secs(10);
/// Longest ES error reason passed on to the model.
const MAX_REASON_CHARS: usize = 1000;
pub const PARTIAL_WARNING: &str =
    "結果不完整：部分 shard 查詢失敗，筆數與統計可能少算；縮小時間範圍或稍後重試，結論中要註明";
/// ES|QL warnings kept per query (ES itself records at most 20).
const MAX_WARNINGS: usize = 5;

#[derive(Debug, thiserror::Error)]
pub enum EsError {
    #[error("無法連線到 Elasticsearch：{}", with_causes(.0))]
    Transport(#[source] reqwest::Error),
    #[error("Elasticsearch 回應 {status}：{error_type}：{reason}{}", hint_text(*.hint))]
    Status {
        status: StatusCode,
        error_type: String,
        reason: String,
        /// What the model should do about it, when the error is a known one.
        hint: Option<&'static str>,
    },
    #[error("無法解析 Elasticsearch 回應：{}", with_causes(.0))]
    Decode(#[source] reqwest::Error),
    #[error(
        "查詢超過 {0} 秒仍未完成，已取消。請縮小時間範圍、加上更多 WHERE 條件，或改用 STATS 彙總。"
    )]
    Timeout(u64),
    #[error("目前查詢量過多，請稍後再試。")]
    Busy,
}

fn hint_text(hint: Option<&'static str>) -> String {
    hint.map(|h| format!("\n提示：{h}")).unwrap_or_default()
}

/// Known error shapes → an instruction the model can act on.
fn hint_for(status: StatusCode, error_type: &str, reason: &str) -> Option<&'static str> {
    let r = reason.to_ascii_lowercase();
    let hint = if status == StatusCode::UNAUTHORIZED || status == StatusCode::FORBIDDEN {
        "權限不足：es-mcp 連 ES 用的帳號或 API key 不能讀取這個索引。這不是查詢寫法的問題，不要重試，請告知使用者聯絡管理員。"
    } else if status == StatusCode::TOO_MANY_REQUESTS || error_type == "circuit_breaking_exception"
    {
        "叢集忙碌或查詢佔用記憶體過多：縮小時間範圍、加上 WHERE 條件或改用 STATS 彙總後再試。"
    } else if r.contains("token recognition error at: '''") {
        "ES|QL 的字串要用雙引號，例如 WHERE <欄位> == \"值\"。"
    } else if r.contains("due to ambiguities") || r.contains("incompatible types") {
        "這個欄位在不同索引的型別不一致：用 TO_STRING(欄位) 轉型後再使用，或縮小時間範圍到型別一致的索引；可用 get_field_catalog 查看各型別。"
    } else if r.contains("unknown column") {
        "欄位不存在：先用 get_field_catalog 確認欄位名稱，不要猜。"
    } else if r.contains("unknown index") || error_type == "index_not_found_exception" {
        "索引不存在：這個資料集目前沒有任何索引。"
    } else if r.contains("unknown function") {
        "函式不存在：ES|QL 函式名稱與 SQL 不同，例如 STD_DEV、DATE_EXTRACT、CONCAT。"
    } else if error_type == "parsing_exception" {
        "ES|QL 語法錯誤：比較用 ==、字串用雙引號、條件式用 CASE(條件, 值, …, 預設值)、萬用字元 LIKE \"*x*\"。"
    } else if r.contains("cannot convert string") {
        "比較的值不符合欄位型別：先用 get_field_catalog 確認型別，用 inspect_field_values 看實際的值。"
    } else if error_type == "verification_exception"
        && (r.contains("cannot be used") || r.contains("argument of") || r.contains("must be ["))
    {
        "型別不符：先用 get_field_catalog 確認欄位型別。數字不加引號、字串加雙引號；必要時用 TO_STRING / TO_LONG / TO_IP 轉型。"
    } else {
        return None;
    };
    Some(hint)
}

/// The text of `Warning: 299 Elasticsearch-x.y.z-hash "text"` headers.
fn parse_warning(header: &str) -> Option<String> {
    let start = header.find('"')? + 1;
    let end = header.rfind('"')?;
    (end > start).then(|| header[start..end].replace("\\\"", "\""))
}

fn truncate_chars(text: &str, max: usize) -> String {
    match text.char_indices().nth(max) {
        Some((at, _)) => format!("{}…", &text[..at]),
        None => text.to_owned(),
    }
}

/// `reqwest` puts the useful part (connection refused, timeout, bad
/// certificate) in the source chain; include it so the message is actionable.
fn with_causes(error: &dyn std::error::Error) -> String {
    let mut text = error.to_string();
    let mut source = error.source();
    while let Some(cause) = source {
        text.push('：');
        text.push_str(&cause.to_string());
        source = cause.source();
    }
    text
}

#[derive(Clone)]
pub struct EsClient {
    http: reqwest::Client,
    base_url: String,
    /// Bounds concurrent ES|QL queries from this replica.
    query_slots: Arc<Semaphore>,
    query_timeout: Duration,
    types: Arc<TypeCache>,
}

/// ES|QL result in row form.
#[derive(Debug, Deserialize)]
pub struct EsqlResult {
    /// Some shards or clusters failed; counts may be too low.
    #[serde(default)]
    pub is_partial: bool,
    #[serde(default)]
    pub columns: Vec<EsqlColumn>,
    #[serde(default)]
    pub values: Vec<Vec<Value>>,
    /// ES|QL warnings (`Warning` response headers), e.g. values that failed
    /// to convert and became null.
    #[serde(skip)]
    pub warnings: Vec<String>,
}

#[derive(Debug, Deserialize)]
pub struct EsqlColumn {
    pub name: String,
    #[serde(rename = "type")]
    pub kind: String,
}

#[derive(Deserialize)]
struct AsyncEsqlResponse {
    #[serde(default)]
    id: Option<String>,
    #[serde(default)]
    is_running: bool,
    #[serde(flatten)]
    result: EsqlResult,
}

/// `GET <index>/_field_caps` response.
#[derive(Debug, Deserialize)]
pub struct FieldCapsResponse {
    #[serde(default)]
    pub indices: Vec<String>,
    /// field name → (type → capabilities)
    #[serde(default)]
    pub fields: BTreeMap<String, BTreeMap<String, FieldCap>>,
}

#[derive(Debug, Deserialize)]
pub struct FieldCap {
    #[serde(default)]
    pub metadata_field: bool,
    #[serde(default)]
    pub searchable: bool,
    #[serde(default)]
    pub aggregatable: bool,
    /// Indices with this type; only present when indices disagree on the type.
    #[serde(default)]
    pub indices: Option<Vec<String>>,
}

#[derive(Debug, Deserialize)]
pub struct AuthenticateResponse {
    pub username: String,
    /// `realm` for a username and password, `api_key` for an API key.
    pub authentication_type: String,
}

#[derive(Debug, Deserialize)]
pub struct PrivilegesResponse {
    pub cluster: BTreeMap<String, bool>,
    /// index pattern → (privilege → granted)
    pub index: BTreeMap<String, BTreeMap<String, bool>>,
}

impl EsClient {
    pub fn new(cfg: &EsConfig, limits: &Limits) -> Result<Self> {
        let auth = match &cfg.auth {
            EsAuth::ApiKey(key) => format!("ApiKey {key}"),
            EsAuth::Basic { username, password } => {
                format!("Basic {}", BASE64.encode(format!("{username}:{password}")))
            }
        };
        let mut auth = HeaderValue::from_str(&auth)
            .context("API key contains characters not allowed in a header")?;
        auth.set_sensitive(true);
        let mut headers = HeaderMap::new();
        headers.insert(AUTHORIZATION, auth);

        let builder = reqwest::Client::builder()
            .default_headers(headers)
            .timeout(cfg.request_timeout)
            .connect_timeout(std::time::Duration::from_secs(5))
            .user_agent(concat!("es-mcp/", env!("CARGO_PKG_VERSION")));
        let builder = match &cfg.ca_cert_pem {
            Some(pem) => {
                let certs =
                    reqwest::Certificate::from_pem_bundle(pem).context("parsing ES_CA_CERT")?;
                ensure!(!certs.is_empty(), "ES_CA_CERT contains no certificate");
                certs
                    .into_iter()
                    .fold(builder, reqwest::ClientBuilder::add_root_certificate)
            }
            None => builder.danger_accept_invalid_certs(true),
        };
        Ok(Self {
            http: builder.build().context("building HTTP client")?,
            base_url: cfg.url.clone(),
            query_slots: Arc::new(Semaphore::new(limits.max_concurrent_queries)),
            query_timeout: Duration::from_secs(limits.query_timeout_secs),
            types: Arc::default(),
        })
    }

    /// Runs ES|QL through the async API so slow queries can be cancelled
    /// server-side. `filter` is the injected time window, if any.
    pub async fn esql(&self, query: &str, filter: Option<Value>) -> Result<EsqlResult, EsError> {
        self.esql_with_params(query, filter, Vec::new()).await
    }

    /// Like [`esql`](Self::esql) with `?` parameters (positional values, or
    /// `{"name": value}` objects for `?name`): values travel as data, never as query text.
    pub async fn esql_with_params(
        &self,
        query: &str,
        filter: Option<Value>,
        params: Vec<Value>,
    ) -> Result<EsqlResult, EsError> {
        let _slot = tokio::time::timeout(SLOT_WAIT, self.query_slots.acquire())
            .await
            .map_err(|_| EsError::Busy)?
            .map_err(|_| EsError::Busy)?;
        let wait = self.query_timeout.as_secs();
        let mut body = serde_json::json!({
            "query": query,
            "wait_for_completion_timeout": format!("{wait}s"),
            "keep_on_completion": false,
            "keep_alive": "1m",
        });
        if let Some(filter) = filter {
            body["filter"] = filter;
        }
        if !params.is_empty() {
            body["params"] = Value::Array(params);
        }
        let response = self
            .http
            .post(format!("{}/_query/async", self.base_url))
            .query(&[
                ("drop_null_columns", "true"),
                ("allow_partial_results", "false"),
            ])
            .timeout(self.query_timeout + Duration::from_secs(10))
            .json(&body)
            .send()
            .await
            .map_err(EsError::Transport)?;
        let warnings: Vec<String> = response
            .headers()
            .get_all("warning")
            .iter()
            .filter_map(|v| v.to_str().ok().and_then(parse_warning))
            .take(MAX_WARNINGS)
            .collect();
        let mut reply: AsyncEsqlResponse = Self::decode(response).await?;
        reply.result.warnings = warnings;
        if reply.result.is_partial {
            reply.result.warnings.insert(0, PARTIAL_WARNING.to_owned());
        }
        if reply.is_running {
            if let Some(id) = reply.id {
                self.cancel_async(&id).await;
            }
            metrics::counter!("es_mcp_esql_cancelled_total").increment(1);
            return Err(EsError::Timeout(wait));
        }
        Ok(reply.result)
    }

    /// Best-effort cancel of a still-running async query.
    async fn cancel_async(&self, id: &str) {
        let result = self
            .http
            .delete(format!("{}/_query/async/{id}", self.base_url))
            .send()
            .await;
        if let Err(error) = result {
            tracing::warn!(%error, query_id = id, "failed to cancel async ES|QL query");
        }
    }

    /// Field capabilities for `index` (a validated pattern such as `logs-app-*`).
    ///
    /// With `index_filter`, only indices that may contain matching documents are
    /// consulted, which keeps the call cheap across many rollover indices.
    pub async fn field_caps(
        &self,
        index: &str,
        fields: &str,
        index_filter: Option<Value>,
    ) -> Result<FieldCapsResponse, EsError> {
        let url = format!("{}/{}/_field_caps", self.base_url, index);
        let query = [
            ("fields", fields),
            ("ignore_unavailable", "true"),
            ("allow_no_indices", "true"),
        ];
        let request = match index_filter {
            Some(filter) => self
                .http
                .request(Method::POST, url)
                .query(&query)
                .json(&serde_json::json!({ "index_filter": filter })),
            None => self.http.request(Method::GET, url).query(&query),
        };
        let response = request.send().await.map_err(EsError::Transport)?;
        Self::decode(response).await
    }

    pub async fn authenticate(&self) -> Result<AuthenticateResponse, EsError> {
        let request = self
            .http
            .get(format!("{}/_security/_authenticate", self.base_url));
        Self::decode(request.send().await.map_err(EsError::Transport)?).await
    }

    pub async fn has_privileges(&self, body: &Value) -> Result<PrivilegesResponse, EsError> {
        let request = self
            .http
            .post(format!("{}/_security/user/_has_privileges", self.base_url))
            .json(body);
        Self::decode(request.send().await.map_err(EsError::Transport)?).await
    }

    /// Field types of `index`, cached; `None` when they cannot be read, so
    /// callers skip type checks and leave errors to Elasticsearch.
    pub async fn field_types(&self, index: &str) -> Option<Arc<TypeMap>> {
        if let Some(types) = self.types.get(index) {
            return Some(types);
        }
        match self.field_caps(index, "*", None).await {
            Ok(caps) if !caps.indices.is_empty() => {
                let types = Arc::new(TypeMap::new(&caps));
                self.types.put(index, types.clone());
                Some(types)
            }
            Ok(_) => None,
            Err(error) => {
                tracing::warn!(%error, index, "cannot read field types");
                None
            }
        }
    }

    async fn decode<T: serde::de::DeserializeOwned>(
        response: reqwest::Response,
    ) -> Result<T, EsError> {
        let status = response.status();
        if status.is_success() {
            return response.json().await.map_err(EsError::Decode);
        }
        let body: Value = response.json().await.unwrap_or(Value::Null);
        Err(status_error(status, &body))
    }
}

/// Builds a short, actionable error from an ES error body: no stack traces,
/// the most specific reason, a length cap and a hint when the shape is known.
fn status_error(status: StatusCode, body: &Value) -> EsError {
    let error = &body["error"];
    let error_type = error["type"].as_str().unwrap_or("unknown").to_owned();
    let top = error["reason"]
        .as_str()
        .or_else(|| error.as_str())
        .unwrap_or("(no reason given)");
    // Wrapper errors ("all shards failed", "[es/query] failed") carry the real
    // cause in caused_by / root_cause.
    let detail = error["caused_by"]["reason"]
        .as_str()
        .or_else(|| error["root_cause"][0]["reason"].as_str())
        .filter(|d| *d != top);
    let generic = top.chars().count() < 40 || top.contains("all shards failed");
    let reason = match detail {
        Some(d) if generic => format!("{top}：{d}"),
        _ => top.to_owned(),
    };
    let hint = hint_for(status, &error_type, &reason);
    EsError::Status {
        status,
        error_type,
        reason: truncate_chars(&reason, MAX_REASON_CHARS),
        hint,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn parses_warning_headers() {
        let h = r#"299 Elasticsearch-9.4.2-c402c2b "Line 1:34: evaluation of [REPEAT(payload, 3000)] failed, treating result as null. \"x\"""#;
        assert_eq!(
            parse_warning(h).unwrap(),
            r#"Line 1:34: evaluation of [REPEAT(payload, 3000)] failed, treating result as null. "x""#
        );
        assert_eq!(parse_warning("299 no quotes"), None);
    }

    #[test]
    fn errors_are_short_specific_and_hinted() {
        let e = status_error(
            StatusCode::BAD_REQUEST,
            &json!({ "error": { "type": "parsing_exception", "reason": "line 1:47: token recognition error at: '''" } }),
        );
        assert!(e.to_string().contains("雙引號"), "{e}");

        let e = status_error(
            StatusCode::BAD_REQUEST,
            &json!({ "error": {
                "type": "search_phase_execution_exception", "reason": "all shards failed",
                "root_cause": [{ "reason": "No mapping found for [x]" }],
                "stack_trace": "java.lang...."
            } }),
        );
        let text = e.to_string();
        assert!(
            text.contains("all shards failed：No mapping found for [x]"),
            "{text}"
        );
        assert!(!text.contains("java.lang"), "{text}");

        let long = "x".repeat(5000);
        let e = status_error(
            StatusCode::BAD_REQUEST,
            &json!({ "error": { "type": "t", "reason": long } }),
        );
        assert!(e.to_string().chars().count() < 1100);

        let e = status_error(
            StatusCode::FORBIDDEN,
            &json!({ "error": { "type": "security_exception", "reason": "action [indices:data/read] is unauthorized" } }),
        );
        assert!(e.to_string().contains("不要重試"), "{e}");

        let e = status_error(
            StatusCode::BAD_REQUEST,
            &json!({ "error": { "type": "verification_exception", "reason": "Found 1 problem\nline 1:45: Cannot use field [http.url] due to ambiguities being mapped as [2] incompatible types" } }),
        );
        assert!(e.to_string().contains("TO_STRING"), "{e}");
        let hint = hint_for(
            StatusCode::BAD_REQUEST,
            "verification_exception",
            "first argument of [status == \"x\"] is [numeric] so second argument must also be [numeric]",
        );
        assert!(hint.unwrap().contains("get_field_catalog"));
        assert!(hint_for(StatusCode::BAD_REQUEST, "x", "something else").is_none());
    }
}
