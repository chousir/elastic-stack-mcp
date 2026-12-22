//! Startup configuration (environment plus `datasets.yaml`), validated once so a bad
//! ConfigMap or Secret fails the Pod at startup.

use std::{
    collections::BTreeMap,
    ffi::OsString,
    net::SocketAddr,
    path::{Path, PathBuf},
    time::Duration,
};

use anyhow::{Context, Result, bail, ensure};
use serde::Deserialize;

use crate::{
    auth::{TokenStore, is_client_name},
    timewin::Length,
};

const DEFAULT_LISTEN: &str = "0.0.0.0:8080";
const DEFAULT_CONFIG_DIR: &str = "/etc/es-mcp";
const DEFAULT_ALLOWED_HOSTS: &str = "localhost,127.0.0.1,::1";
const DEFAULT_ES_TIMEOUT_SECS: u64 = 30;
const DEFAULT_STDIO_CLIENT: &str = "stdio";

pub struct AppConfig {
    pub transport: Transport,
    pub es: EsConfig,
    pub catalog: Catalog,
    pub audit: Option<AuditConfig>,
}

/// Daily audit files in addition to stderr.
pub struct AuditConfig {
    pub dir: PathBuf,
    pub keep_days: u16,
}

pub enum Transport {
    Http {
        listen: SocketAddr,
        /// `Host` header allowlist enforced by the MCP transport (DNS-rebinding guard).
        allowed_hosts: Vec<String>,
        /// `None`: clients are not authenticated.
        tokens: Option<TokenStore>,
    },
    /// One client over stdin/stdout; `client_name` labels its audit records.
    Stdio { client_name: String },
}

#[derive(Clone, PartialEq, Eq)]
pub enum EsAuth {
    Basic {
        username: String,
        password: String,
    },
    /// Encoded API key (the `encoded` value returned by `POST /_security/api_key`).
    ApiKey(String),
}

impl std::fmt::Debug for EsAuth {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Basic { username, .. } => write!(f, "Basic({username}:<redacted>)"),
            Self::ApiKey(_) => f.write_str("ApiKey(<redacted>)"),
        }
    }
}

#[derive(Clone)]
pub struct EsConfig {
    /// Base URL without trailing slash, e.g. `https://es-http.elastic.svc:9200`.
    pub url: String,
    pub auth: EsAuth,
    /// CA in PEM form (ECK `<cluster>-es-http-certs-public`); `None` turns
    /// certificate verification off.
    pub ca_cert_pem: Option<Vec<u8>>,
    pub request_timeout: Duration,
}

impl std::fmt::Debug for EsConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("EsConfig")
            .field("url", &self.url)
            .field("auth", &self.auth)
            .field("ca_cert_pem", &self.ca_cert_pem.as_ref().map(|_| "<pem>"))
            .field("request_timeout", &self.request_timeout)
            .finish()
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Catalog {
    /// Server instructions written by the user; fixed rules are always appended.
    #[serde(default)]
    pub instructions: Option<String>,
    #[serde(default)]
    pub limits: Limits,
    pub datasets: BTreeMap<String, DatasetDef>,
    /// Correlation keys shared by datasets whose field names may differ.
    #[serde(default)]
    pub keys: BTreeMap<String, KeyDef>,
    /// Commonly guessed field name → the name to use instead.
    #[serde(default)]
    pub field_aliases: BTreeMap<String, String>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DatasetDef {
    pub index: String,
    #[serde(default)]
    pub description: String,
    /// Date field for the time window; `None` for data without one.
    #[serde(default)]
    pub time_field: Option<String>,
    /// Field name → description. Fields not listed can still be queried.
    #[serde(default)]
    pub fields: BTreeMap<String, Option<String>>,
    /// Usable in `WHERE` only, never returned.
    #[serde(default)]
    pub hidden_fields: Vec<String>,
    /// Shown per record by `correlate_by_key`.
    #[serde(default)]
    pub summary_fields: Vec<String>,
    /// Fields whose top values `summarize_by_key` reports (at most 2).
    #[serde(default)]
    pub top_fields: Vec<String>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct KeyDef {
    #[serde(default)]
    pub description: String,
    #[serde(rename = "type")]
    pub kind: KeyType,
    /// Dataset name → the fields holding this key.
    pub fields: BTreeMap<String, Vec<String>>,
    #[serde(default)]
    pub normalize: Option<Normalize>,
    /// Other spellings of the same value, e.g. `<{value}>`.
    #[serde(default)]
    pub variants: Vec<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum KeyType {
    Ip,
    Keyword,
    Number,
}

impl KeyType {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Ip => "ip",
            Self::Keyword => "keyword",
            Self::Number => "number",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Normalize {
    /// Lowercase, without a trailing dot.
    Domain,
}

impl DatasetDef {
    /// The user's description of `field`, if one was written.
    pub fn field_description(&self, field: &str) -> Option<&str> {
        self.fields
            .get(field)?
            .as_deref()
            .map(str::trim)
            .filter(|d| !d.is_empty())
    }

    pub fn hides(&self, field: &str) -> bool {
        self.hidden_fields
            .iter()
            .any(|h| is_same_or_child(field, h))
    }
}

pub fn is_same_or_child(name: &str, parent: &str) -> bool {
    name == parent
        || name
            .strip_prefix(parent)
            .is_some_and(|rest| rest.starts_with('.'))
}

/// Query budgets.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct Limits {
    /// Longest window for queries returning raw events (no `STATS`).
    pub raw_max_window: Length,
    /// Longest window for aggregating queries (with `STATS`).
    pub stats_max_window: Length,
    /// Window for raw queries (no `STATS`) when a tool call gives none.
    pub default_raw_window: Length,
    /// Window for aggregating queries when a tool call gives none.
    pub default_stats_window: Length,
    pub default_rows: u16,
    pub max_rows: u16,
    /// Longest text kept in one output cell.
    pub cell_max_chars: usize,
    /// Most columns shown in one result table.
    pub max_columns: usize,
    /// Budget for one tool result (characters); rows beyond it are cut.
    pub max_output_chars: usize,
    /// Queries one replica may run against ES at the same time.
    pub max_concurrent_queries: usize,
    /// ES|QL queries still running after this are cancelled.
    pub query_timeout_secs: u64,
}

impl Default for Limits {
    fn default() -> Self {
        let length = |s| Length::parse(s).expect("valid default length");
        Self {
            raw_max_window: length("24h"),
            stats_max_window: length("7d"),
            default_raw_window: length("1h"),
            default_stats_window: length("24h"),
            default_rows: 100,
            max_rows: 500,
            cell_max_chars: 256,
            max_columns: 30,
            max_output_chars: 30_000,
            max_concurrent_queries: 16,
            query_timeout_secs: 20,
        }
    }
}

impl Catalog {
    pub fn from_yaml(text: &str) -> Result<Self> {
        // `Value` refuses duplicate keys, which a map would silently overwrite.
        serde_yaml_ng::from_str::<serde_yaml_ng::Value>(text).context("datasets.yaml 格式錯誤")?;
        let catalog: Catalog = serde_yaml_ng::from_str(text).context("datasets.yaml 格式錯誤")?;
        catalog
            .validate()
            .map_err(|problem| problem.locate(text))
            .context("datasets.yaml 內容錯誤")?;
        Ok(catalog)
    }

    pub fn load(path: &Path) -> Result<Self> {
        let text = std::fs::read_to_string(path).with_context(|| {
            format!(
                "讀不到 {}：映像不內建資料集設定，請掛載 datasets.yaml（範例在 repo 的 examples/，\
                 草稿可用 es-mcp init-dataset 產生）",
                path.display()
            )
        })?;
        Self::from_yaml(&text).with_context(|| format!("in {}", path.display()))
    }

    /// Reads `datasets.yaml` from `ES_MCP_CONFIG_DIR`.
    pub fn from_env() -> Result<Self> {
        let dir = PathBuf::from(env_or("ES_MCP_CONFIG_DIR", DEFAULT_CONFIG_DIR));
        Self::load(&dir.join("datasets.yaml"))
    }

    fn validate(&self) -> Result<(), Problem> {
        check(!self.datasets.is_empty(), &["datasets"], || {
            "至少要有一個資料集".into()
        })?;
        self.limits
            .validate()
            .map_err(|(field, message)| Problem::new(&["limits", field], message))?;
        for (i, (name, def)) in self.datasets.iter().enumerate() {
            def.validate(name)?;
            if let Some((other, earlier)) = self
                .datasets
                .iter()
                .take(i)
                .find(|(_, d)| patterns_overlap(&d.index, &def.index))
            {
                return Err(Problem::new(
                    &["datasets", name, "index"],
                    format!(
                        "{:?} 與資料集 {other} 的 {:?} 會對應到相同的索引。同一筆資料屬於兩個資料集時，\
                         一邊的 hidden_fields 可從另一邊讀出，關聯工具也會重複計算。\
                         改成不重疊的 pattern（例如 fw-* 拆成 fw-a-*、fw-b-* 兩個資料集，一起查時用 FROM fw-a-*, fw-b-*），或合併成一個資料集",
                        def.index, earlier.index
                    ),
                ));
            }
        }
        for (name, key) in &self.keys {
            self.validate_key(name, key)?;
        }
        for (wrong, right) in &self.field_aliases {
            let path = ["field_aliases", wrong.as_str()];
            check(wrong != right, &path, || {
                "左右相同，會擋掉正確的欄位".into()
            })?;
            for field in [wrong, right] {
                check_field(field, &path)?;
            }
        }
        Ok(())
    }

    fn validate_key(&self, name: &str, key: &KeyDef) -> Result<(), Problem> {
        check_name(name, &["keys", name])?;
        check(!key.fields.is_empty(), &["keys", name, "fields"], || {
            "至少要對應一個資料集".into()
        })?;
        for (dataset, fields) in &key.fields {
            let path = ["keys", name, "fields", dataset.as_str()];
            let Some(def) = self.datasets.get(dataset) else {
                return Err(Problem::new(
                    &path,
                    format!("沒有資料集 {dataset:?}，可用的是：{}", self.dataset_names()),
                ));
            };
            check(!fields.is_empty(), &path, || "沒有列出欄位".into())?;
            for field in fields {
                check_field(field, &path)?;
                check(!def.hides(field), &path, || {
                    format!("{field} 是 hidden_fields，不能當關聯鍵（會顯示命中的值）")
                })?;
            }
        }
        check(
            key.kind == KeyType::Keyword || (key.normalize.is_none() && key.variants.is_empty()),
            &["keys", name],
            || "normalize 與 variants 只能用在 type: keyword".into(),
        )?;
        for variant in &key.variants {
            check(
                variant.matches(VARIANT_VALUE).count() == 1 && variant != VARIANT_VALUE,
                &["keys", name, "variants"],
                || format!("{variant:?} 要剛好包含一個 {VARIANT_VALUE} 與其他字元"),
            )?;
        }
        Ok(())
    }

    /// Comma-separated list of valid dataset names, for error messages.
    pub fn dataset_names(&self) -> String {
        join(self.datasets.keys())
    }

    pub fn key_names(&self) -> String {
        join(self.keys.keys())
    }

    /// Up to `n` configured, visible field names of a dataset, for examples.
    pub fn example_fields(&self, dataset: &str, n: usize) -> Vec<&str> {
        let Some(def) = self.datasets.get(dataset) else {
            return Vec::new();
        };
        let keyed = self.keys.values().filter_map(|k| k.fields.get(dataset));
        let mut found: Vec<&str> = Vec::new();
        for field in def
            .top_fields
            .iter()
            .chain(&def.summary_fields)
            .chain(def.fields.keys())
            .chain(keyed.flatten())
        {
            let usable = !def.hides(field) && def.time_field.as_ref() != Some(field);
            if found.len() < n && usable && !found.contains(&field.as_str()) {
                found.push(field);
            }
        }
        found
    }
}

/// Whether the wildcard pattern `a` matches everything `b` matches.
fn patterns_overlap(a: &str, b: &str) -> bool {
    a == b || pattern_covers(a, b) || pattern_covers(b, a)
}

pub fn pattern_covers(a: &str, b: &str) -> bool {
    a.strip_suffix('*')
        .is_some_and(|prefix| b.trim_end_matches('*').starts_with(prefix))
}

/// Placeholder for the value inside `variants`.
pub const VARIANT_VALUE: &str = "{value}";

fn join<'a>(names: impl Iterator<Item = &'a String>) -> String {
    names.cloned().collect::<Vec<_>>().join(", ")
}

impl DatasetDef {
    fn validate(&self, name: &str) -> Result<(), Problem> {
        check_name(name, &["datasets", name])?;
        check(
            is_index_pattern(&self.index),
            &["datasets", name, "index"],
            || {
                format!(
                    "{:?} 必須是單一本地 pattern，例如 logs-app-*（小寫英數字與 - _ .，結尾可加 *；\
                     不可有 , :，不可以 . - _ * 開頭）",
                    self.index
                )
            },
        )?;
        check(
            self.top_fields.len() <= 2,
            &["datasets", name, "top_fields"],
            || "最多 2 個（每個欄位都會多一次查詢）".into(),
        )?;
        for (list, fields) in [
            ("time_field", self.time_field.as_slice()),
            ("hidden_fields", &self.hidden_fields),
            ("summary_fields", &self.summary_fields),
            ("top_fields", &self.top_fields),
        ] {
            let path = ["datasets", name, list];
            for field in fields {
                check_field(field, &path)?;
                check(list == "hidden_fields" || !self.hides(field), &path, || {
                    format!("{field} 是 hidden_fields，不能輸出")
                })?;
            }
        }
        for field in self.fields.keys() {
            check_field(field, &["datasets", name, "fields", field])?;
        }
        Ok(())
    }
}

impl Limits {
    fn validate(&self) -> Result<(), (&'static str, &'static str)> {
        for (ok, field, message) in [
            (
                self.raw_max_window.0 <= self.stats_max_window.0,
                "raw_max_window",
                "不可大於 stats_max_window",
            ),
            (
                self.default_raw_window.0 <= self.raw_max_window.0,
                "default_raw_window",
                "不可大於 raw_max_window",
            ),
            (
                self.default_stats_window.0 <= self.stats_max_window.0,
                "default_stats_window",
                "不可大於 stats_max_window",
            ),
            (
                (1..=200).contains(&self.max_columns),
                "max_columns",
                "必須是 1～200",
            ),
            (
                (2_000..=1_000_000).contains(&self.max_output_chars),
                "max_output_chars",
                "必須是 2000～1000000",
            ),
            (
                (1..=10_000).contains(&self.max_rows),
                "max_rows",
                "必須是 1～10000",
            ),
            (
                (1..=self.max_rows).contains(&self.default_rows),
                "default_rows",
                "必須是 1～max_rows",
            ),
            (self.cell_max_chars >= 16, "cell_max_chars", "至少 16"),
            (
                self.max_concurrent_queries >= 1,
                "max_concurrent_queries",
                "至少 1",
            ),
            (
                (1..=120).contains(&self.query_timeout_secs),
                "query_timeout_secs",
                "必須是 1～120",
            ),
        ] {
            if !ok {
                return Err((field, message));
            }
        }
        Ok(())
    }
}

/// A rule violation and the YAML path it is about.
struct Problem {
    path: Vec<String>,
    message: String,
}

impl Problem {
    fn new(path: &[&str], message: impl Into<String>) -> Self {
        Self {
            path: path.iter().map(|s| (*s).to_owned()).collect(),
            message: message.into(),
        }
    }

    fn locate(self, text: &str) -> anyhow::Error {
        let at = line_of(text, &self.path).map_or(String::new(), |n| format!("第 {n} 行，"));
        anyhow::anyhow!("{at}{}：{}", self.path.join("."), self.message)
    }
}

fn check(ok: bool, path: &[&str], message: impl FnOnce() -> String) -> Result<(), Problem> {
    if ok {
        Ok(())
    } else {
        Err(Problem::new(path, message()))
    }
}

fn check_name(name: &str, path: &[&str]) -> Result<(), Problem> {
    check(is_ident(name), path, || {
        format!("名稱 {name:?} 只能用小寫英數字與 _")
    })
}

fn check_field(field: &str, path: &[&str]) -> Result<(), Problem> {
    check(is_field_name(field), path, || {
        format!("欄位名稱 {field:?} 只能包含英數字與 _ . @ -，最長 128 字元")
    })
}

/// Line (from 1) of the block-style mapping key at `path`, or of its deepest
/// ancestor that has a line of its own (flow style, list items).
fn line_of(text: &str, path: &[String]) -> Option<usize> {
    let lines: Vec<(usize, usize, &str)> = text
        .lines()
        .enumerate()
        .map(|(i, l)| (i + 1, l.len() - l.trim_start().len(), l.trim()))
        .filter(|(_, _, l)| !l.is_empty() && !l.starts_with('#'))
        .collect();
    let mut found = None;
    let mut rest = &lines[..];
    let mut parent: Option<usize> = None;
    for segment in path {
        let Some(&(_, level, _)) = rest.first() else {
            break;
        };
        if parent.is_some_and(|p| level <= p) {
            break;
        }
        let hit = rest
            .iter()
            .take_while(|(_, indent, _)| *indent >= level)
            .position(|(_, indent, line)| {
                let key = line.split_once(':').map_or("", |(k, _)| k.trim());
                *indent == level && key.trim_matches(['"', '\'']) == segment
            });
        let Some(at) = hit else { break };
        found = Some(rest[at].0);
        rest = &rest[at + 1..];
        parent = Some(level);
    }
    found
}

/// One local index pattern: no lists, remote clusters, exclusions or hidden indices.
pub fn is_index_pattern(s: &str) -> bool {
    let body = s.strip_suffix('*').unwrap_or(s);
    body.len() >= 2
        && !body.starts_with(['.', '-', '_', '+'])
        && body
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b"-_.".contains(&b))
}

/// Field names interpolated into generated ES|QL (always inside backticks).
pub fn is_field_name(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 128
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"_.@-".contains(&b))
}

pub fn is_ident(s: &str) -> bool {
    !s.is_empty()
        && s.bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_')
}

impl AppConfig {
    /// Reads configuration from the environment (variables listed in README.md).
    pub fn from_env() -> Result<Self> {
        let transport = match env_or("ES_MCP_TRANSPORT", "http").trim() {
            "http" => Transport::http_from_env()?,
            "stdio" => Transport::stdio_from_env()?,
            other => bail!("ES_MCP_TRANSPORT must be http or stdio, got {other:?}"),
        };

        let catalog = Catalog::from_env()?;
        let es = EsConfig::from_env()?;
        Ok(Self {
            transport,
            es,
            catalog,
            audit: AuditConfig::from_env()?,
        })
    }
}

impl AuditConfig {
    fn from_env() -> Result<Option<Self>> {
        let Some(dir) = std::env::var_os("ES_MCP_AUDIT_DIR").filter(|d| !d.is_empty()) else {
            return Ok(None);
        };
        let keep_days: u16 = env_or("ES_MCP_AUDIT_KEEP_DAYS", "90")
            .trim()
            .parse()
            .ok()
            .filter(|d| (1..=3650).contains(d))
            .context("ES_MCP_AUDIT_KEEP_DAYS must be an integer from 1 to 3650")?;
        Ok(Some(Self {
            dir: PathBuf::from(dir),
            keep_days,
        }))
    }
}

impl EsConfig {
    pub fn from_env() -> Result<Self> {
        let es = Self {
            url: required_env("ES_URL")?.trim_end_matches('/').to_owned(),
            auth: EsAuth::from_vars(|name| std::env::var_os(name))?,
            ca_cert_pem: read_ca_cert(std::env::var_os("ES_CA_CERT"))?,
            request_timeout: Duration::from_secs(
                env_or(
                    "ES_REQUEST_TIMEOUT_SECS",
                    &DEFAULT_ES_TIMEOUT_SECS.to_string(),
                )
                .parse()
                .context("ES_REQUEST_TIMEOUT_SECS is not an integer")?,
            ),
        };
        check_es_url(&es.url, env_flag("ES_MCP_ALLOW_INSECURE_HTTP"))?;
        if es.ca_cert_pem.is_none() {
            tracing::warn!("ES_CA_CERT is not set: the Elasticsearch certificate is NOT verified");
        }
        Ok(es)
    }
}

impl Transport {
    fn http_from_env() -> Result<Self> {
        let listen = env_or("ES_MCP_LISTEN", DEFAULT_LISTEN)
            .parse()
            .context("ES_MCP_LISTEN is not a socket address")?;
        let allowed_hosts = parse_list(&env_or("ES_MCP_ALLOWED_HOSTS", DEFAULT_ALLOWED_HOSTS));
        ensure!(
            !allowed_hosts.is_empty(),
            "ES_MCP_ALLOWED_HOSTS must not be empty"
        );
        let tokens = std::env::var_os("ES_MCP_CLIENT_TOKENS_FILE")
            .filter(|path| !path.is_empty())
            .map(|path| TokenStore::from_file(Path::new(&path)))
            .transpose()?;
        Ok(Self::Http {
            listen,
            allowed_hosts,
            tokens,
        })
    }

    fn stdio_from_env() -> Result<Self> {
        let client_name = env_or("ES_MCP_CLIENT_NAME", DEFAULT_STDIO_CLIENT);
        ensure!(
            is_client_name(&client_name),
            "ES_MCP_CLIENT_NAME must be [A-Za-z0-9._-]+"
        );
        Ok(Self::Stdio { client_name })
    }
}

/// Credentials travel in a header, so plain HTTP is refused unless explicitly
/// allowed (local tests). Credentials in the URL would end up in logs.
fn check_es_url(url: &str, allow_http: bool) -> Result<()> {
    let rest = if let Some(rest) = url.strip_prefix("https://") {
        rest
    } else if let Some(rest) = url.strip_prefix("http://") {
        ensure!(
            allow_http,
            "ES_URL uses http://: credentials would be sent in clear text. Use https:// \
             or ES_MCP_ALLOW_INSECURE_HTTP=true for local tests only"
        );
        rest
    } else {
        bail!("ES_URL must start with https://");
    };
    let authority = rest.split('/').next().unwrap_or_default();
    ensure!(
        !authority.contains('@'),
        "ES_URL must not contain credentials; use ES_USERNAME and ES_PASSWORD_FILE"
    );
    ensure!(!authority.is_empty(), "ES_URL has no host");
    Ok(())
}

fn env_flag(name: &str) -> bool {
    std::env::var(name).is_ok_and(|v| matches!(v.trim(), "1" | "true" | "TRUE" | "yes"))
}

impl EsAuth {
    /// Exactly one of username/password and API key must be configured. An empty
    /// variable counts as unset.
    fn from_vars(var: impl Fn(&str) -> Option<OsString>) -> Result<Self> {
        let secret = |name: &'static str, file: &'static str| -> Result<Option<String>> {
            let get = |name| var(name).filter(|value| !value.is_empty());
            match (get(name), get(file)) {
                (Some(_), Some(_)) => bail!("{name} 與 {file} 只能設定一個"),
                (Some(value), None) => {
                    let value = value.into_string();
                    Ok(Some(
                        value.map_err(|_| anyhow::anyhow!("{name} 不是 UTF-8 文字"))?,
                    ))
                }
                (None, Some(path)) => {
                    let text = std::fs::read_to_string(&path)
                        .with_context(|| format!("無法讀取 {file} {path:?}"))?;
                    let text = text.trim_end_matches(['\r', '\n']);
                    ensure!(!text.is_empty(), "{file} {path:?} 是空的");
                    Ok(Some(text.to_owned()))
                }
                (None, None) => Ok(None),
            }
        };
        let username = var("ES_USERNAME")
            .map(|name| name.to_string_lossy().trim().to_owned())
            .filter(|name| !name.is_empty());
        let password = secret("ES_PASSWORD", "ES_PASSWORD_FILE")?;
        let api_key = secret("ES_API_KEY", "ES_API_KEY_FILE")?;
        match (username, password, api_key) {
            (None, None, Some(key)) => {
                let key = key.trim();
                ensure!(!key.is_empty(), "Elasticsearch API key 是空的");
                Ok(Self::ApiKey(key.to_owned()))
            }
            (Some(username), Some(password), None) => {
                ensure!(!username.contains(':'), "ES_USERNAME 不可包含 :");
                Ok(Self::Basic { username, password })
            }
            (None, None, None) => bail!(
                "沒有設定 Elasticsearch 認證：設定 ES_USERNAME 與 ES_PASSWORD_FILE，或 ES_API_KEY_FILE"
            ),
            (_, _, Some(_)) => bail!(
                "Elasticsearch 認證只能選一種：同時設定了帳號密碼（ES_USERNAME、ES_PASSWORD）與 API key（ES_API_KEY）"
            ),
            (Some(_), None, None) => {
                bail!("有 ES_USERNAME，但沒有 ES_PASSWORD_FILE 或 ES_PASSWORD")
            }
            (None, Some(_), None) => bail!("有 Elasticsearch 密碼，但沒有 ES_USERNAME"),
        }
    }
}

/// An empty value counts as unset: client templates expand missing variables to "".
/// A path that cannot be read is an error, never a silent fallback to no verification.
fn read_ca_cert(path: Option<OsString>) -> Result<Option<Vec<u8>>> {
    path.filter(|p| !p.is_empty())
        .map(|p| std::fs::read(&p).with_context(|| format!("reading ES_CA_CERT {p:?}")))
        .transpose()
}

fn env_or(name: &str, default: &str) -> String {
    std::env::var(name).unwrap_or_else(|_| default.to_owned())
}

fn required_env(name: &str) -> Result<String> {
    std::env::var(name).with_context(|| format!("{name} is required"))
}

fn parse_list(s: &str) -> Vec<String> {
    s.split(',')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    const MINIMAL: &str = "datasets:\n  fw:\n    index: \"fw-logs-*\"\n";

    fn error(yaml: &str) -> String {
        format!("{:#}", Catalog::from_yaml(yaml).unwrap_err())
    }

    #[test]
    fn every_example_is_valid() {
        let dir = concat!(env!("CARGO_MANIFEST_DIR"), "/../examples");
        let mut seen = Vec::new();
        for entry in std::fs::read_dir(dir).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                Catalog::load(&path.join("datasets.yaml")).unwrap_or_else(|e| panic!("{e:#}"));
                seen.push(path.file_name().unwrap().to_str().unwrap().to_owned());
            }
        }
        seen.sort();
        assert_eq!(seen, ["orders", "suricata"]);
    }

    #[test]
    fn only_the_index_is_required() {
        let catalog = Catalog::from_yaml(MINIMAL).unwrap();
        assert_eq!(catalog.limits.max_rows, 500);
        assert!(catalog.datasets["fw"].time_field.is_none());
        assert!(catalog.example_fields("fw", 3).is_empty());
    }

    #[test]
    fn index_patterns_are_restricted() {
        for ok in ["alert-rollover-*", "logs-app.web-default", "products"] {
            assert!(is_index_pattern(ok), "{ok}");
        }
        for bad in [
            "*",
            "a*,b*",
            "remote:a*",
            "-a*",
            ".security*",
            "a*b",
            "A-*",
            "x",
        ] {
            assert!(!is_index_pattern(bad), "{bad}");
        }
    }

    #[test]
    fn errors_name_the_line_and_path() {
        let base = r#"# comment
instructions: |
  datasets:
    fw: not a dataset

datasets:
  fw:
    index: "fw-logs-*"
    time_field: "@timestamp"
    fields:
      "src.address": 來源 IP
    hidden_fields: [raw]
    summary_fields: [action]
    top_fields: [action]
  orders:
    index: "orders-*"
keys:
  ip:
    type: ip
    fields:
      fw: [src.address]
  sku: { type: keyword, fields: { orders: [sku] } }
limits:
  max_rows: 500
"#;
        Catalog::from_yaml(base).unwrap();
        for (from, to, expected) in [
            ("\"fw-logs-*\"", "\"*\"", "第 8 行，datasets.fw.index"),
            (
                "\"orders-*\"",
                "\"fw-logs-*\"",
                "第 16 行，datasets.orders.index",
            ),
            (
                "  orders:\n",
                "  Orders:\n",
                "第 15 行，datasets.Orders：名稱",
            ),
            (
                "\"src.address\"",
                "\"src address\"",
                "第 11 行，datasets.fw.fields.src address",
            ),
            (
                "top_fields: [action]",
                "top_fields: [a, b, c]",
                "第 14 行，datasets.fw.top_fields：最多 2 個",
            ),
            (
                "summary_fields: [action]",
                "summary_fields: [raw.x]",
                "第 13 行，datasets.fw.summary_fields：raw.x 是 hidden_fields",
            ),
            (
                "fw: [src.address]",
                "web: [src.address]",
                "第 21 行，keys.ip.fields.web：沒有資料集 \"web\"，可用的是：fw, orders",
            ),
            (
                "fw: [src.address]",
                "fw: [raw]",
                "第 21 行，keys.ip.fields.fw：raw 是 hidden_fields",
            ),
            (
                "{ orders: [sku] }",
                "{ nope: [sku] }",
                "第 22 行，keys.sku.fields.nope",
            ),
            (
                "type: ip\n",
                "type: ip\n    normalize: domain\n",
                "第 18 行，keys.ip：normalize",
            ),
            ("max_rows: 500", "max_rows: 0", "第 24 行，limits.max_rows"),
            (
                "max_rows: 500",
                "raw_max_window: 30d",
                "第 24 行，limits.raw_max_window",
            ),
        ] {
            assert!(base.contains(from), "{from}");
            let message = error(&base.replacen(from, to, 1));
            assert!(message.contains(expected), "{expected}: {message}");
        }
    }

    #[test]
    fn unknown_and_duplicate_keys_are_rejected_with_a_line() {
        for (yaml, expected) in [
            (format!("{MINIMAL}extra: {{}}\n"), "unknown field `extra`"),
            (
                format!("{MINIMAL}    event_types: [x]\n"),
                "unknown field `event_types`",
            ),
            (
                format!("{MINIMAL}keys:\n  a: {{ type: date, fields: {{ fw: [x] }} }}\n"),
                "unknown variant `date`",
            ),
            (
                format!("{MINIMAL}  fw:\n    index: \"other-*\"\n"),
                "duplicate",
            ),
        ] {
            let message = error(&yaml);
            assert!(message.contains(expected), "{expected}: {message}");
            assert!(message.contains(" line "), "{message}");
        }
        assert!(error("datasets: {}").contains("至少要有一個資料集"));
    }

    #[test]
    fn variants_and_aliases_are_checked() {
        let key = |variant: &str| {
            format!(
                "{MINIMAL}keys:\n  m: {{ type: keyword, variants: [\"{variant}\"], fields: {{ fw: [x] }} }}\n"
            )
        };
        Catalog::from_yaml(&key("<{value}>")).unwrap();
        for bad in ["<>", "{value}", "{value}{value}"] {
            assert!(error(&key(bad)).contains("variants"), "{bad}");
        }
        assert!(error(&format!("{MINIMAL}field_aliases:\n  a.b: a.b\n")).contains("第 5 行"));
    }

    #[test]
    fn overlapping_patterns_are_rejected() {
        let two = |a: &str, b: &str| {
            format!("datasets:\n  aa:\n    index: \"{a}\"\n  bb:\n    index: \"{b}\"\n")
        };
        for (a, b) in [
            ("fw-*", "fw-a-*"),
            ("fw-a*", "fw-ab-*"),
            ("fw-*", "fw-x"),
            ("fw-a-*", "fw-*"),
            ("fw-*", "fw-*"),
            ("logs", "logs"),
        ] {
            let message = error(&two(a, b));
            assert!(
                message.contains("第 5 行，datasets.bb.index"),
                "{a} {b}: {message}"
            );
            assert!(
                message.contains("資料集 aa") && message.contains("hidden_fields"),
                "{message}"
            );
        }
        for (a, b) in [
            ("fw-a-*", "fw-ab-*"),
            ("fw-a", "fw-ab"),
            ("fw-*", "web-*"),
            ("logs", "logs-x-*"),
        ] {
            assert!(Catalog::from_yaml(&two(a, b)).is_ok(), "{a} {b}");
        }
    }

    #[test]
    fn missing_file_explains_what_to_mount() {
        let message = format!(
            "{:#}",
            Catalog::load(Path::new("/no/datasets.yaml")).unwrap_err()
        );
        assert!(message.contains("請掛載 datasets.yaml"), "{message}");
    }

    #[test]
    fn es_url_must_be_https_without_credentials() {
        assert!(check_es_url("https://es.example:9200", false).is_ok());
        assert!(check_es_url("http://es:9200", true).is_ok());
        let err = check_es_url("http://es:9200", false)
            .unwrap_err()
            .to_string();
        assert!(err.contains("clear text"), "{err}");
        assert!(check_es_url("https://elastic:pw@es:9200", false).is_err());
        assert!(check_es_url("https://", false).is_err());
        assert!(check_es_url("ftp://es", true).is_err());
    }

    fn auth(vars: &[(&str, &str)]) -> Result<EsAuth> {
        EsAuth::from_vars(|name| {
            let (_, value) = vars.iter().find(|(n, _)| *n == name)?;
            Some((*value).into())
        })
    }

    #[test]
    fn exactly_one_elasticsearch_credential() {
        let dir = std::env::temp_dir().join(format!("es-mcp-auth-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = |name: &str, text: &str| {
            let path = dir.join(name);
            std::fs::write(&path, text).unwrap();
            path.to_str().unwrap().to_owned()
        };
        let (password, key) = (file("password", " p:w \n"), file("key", "a2V5\n"));
        let basic = EsAuth::Basic {
            username: "reader".into(),
            password: " p:w ".into(),
        };
        for vars in [
            [("ES_USERNAME", "reader"), ("ES_PASSWORD", " p:w ")],
            [("ES_USERNAME", "reader"), ("ES_PASSWORD_FILE", &password)],
        ] {
            assert_eq!(auth(&vars).unwrap(), basic);
        }
        for vars in [
            &[("ES_API_KEY", "a2V5")][..],
            &[("ES_API_KEY_FILE", &key)],
            &[
                ("ES_API_KEY", "a2V5"),
                ("ES_USERNAME", ""),
                ("ES_PASSWORD", ""),
            ],
        ] {
            assert_eq!(auth(vars).unwrap(), EsAuth::ApiKey("a2V5".into()));
        }
        assert!(!format!("{basic:?}").contains("p:w"));

        let empty = file("empty", "\n");
        for (vars, expected) in [
            (&[][..], "沒有設定 Elasticsearch 認證"),
            (&[("ES_USERNAME", "reader")], "沒有 ES_PASSWORD_FILE"),
            (&[("ES_PASSWORD", "x")], "沒有 ES_USERNAME"),
            (
                &[
                    ("ES_USERNAME", "r"),
                    ("ES_PASSWORD", "x"),
                    ("ES_API_KEY", "k"),
                ],
                "只能選一種",
            ),
            (&[("ES_USERNAME", "r"), ("ES_API_KEY", "k")], "只能選一種"),
            (
                &[
                    ("ES_USERNAME", "r"),
                    ("ES_PASSWORD", "x"),
                    ("ES_PASSWORD_FILE", &password),
                ],
                "只能設定一個",
            ),
            (
                &[("ES_USERNAME", "a:b"), ("ES_PASSWORD", "x")],
                "不可包含 :",
            ),
            (
                &[("ES_USERNAME", "r"), ("ES_PASSWORD_FILE", &empty)],
                "是空的",
            ),
            (
                &[("ES_API_KEY_FILE", "/no/such/key")],
                "無法讀取 ES_API_KEY_FILE",
            ),
        ] {
            let message = format!("{:#}", auth(vars).unwrap_err());
            assert!(message.contains(expected), "{vars:?}: {message}");
        }
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn ca_cert_is_optional_but_must_be_readable_when_set() {
        assert!(read_ca_cert(None).unwrap().is_none());
        assert!(read_ca_cert(Some("".into())).unwrap().is_none());
        assert!(read_ca_cert(Some("Cargo.toml".into())).unwrap().is_some());
        let err = format!(
            "{:#}",
            read_ca_cert(Some("/no/such/ca.crt".into())).unwrap_err()
        );
        assert!(err.contains("ES_CA_CERT"), "{err}");
    }

    #[test]
    fn parses_host_list() {
        assert_eq!(parse_list(" a, ,b ,"), vec!["a", "b"]);
    }
}
