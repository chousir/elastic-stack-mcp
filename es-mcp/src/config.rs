//! Startup configuration (environment plus `protocols.yaml`), validated once so a bad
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

use rmcp::schemars::{self, JsonSchema};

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
}

pub enum Transport {
    Http {
        listen: SocketAddr,
        /// `Host` header allowlist enforced by the MCP transport (DNS-rebinding guard).
        allowed_hosts: Vec<String>,
        tokens: TokenStore,
    },
    /// One client over stdin/stdout; `client_name` labels its audit records.
    Stdio { client_name: String },
}

#[derive(Clone)]
pub struct EsConfig {
    /// Base URL without trailing slash, e.g. `https://es-http.elastic.svc:9200`.
    pub url: String,
    /// Encoded API key (the `encoded` value returned by `POST /_security/api_key`).
    pub api_key: String,
    /// CA in PEM form (ECK `<cluster>-es-http-certs-public`); `None` turns
    /// certificate verification off.
    pub ca_cert_pem: Option<Vec<u8>>,
    pub request_timeout: Duration,
}

impl std::fmt::Debug for EsConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("EsConfig")
            .field("url", &self.url)
            .field("api_key", &"<redacted>")
            .field("ca_cert_pem", &self.ca_cert_pem.as_ref().map(|_| "<pem>"))
            .field("request_timeout", &self.request_timeout)
            .finish()
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Catalog {
    pub time_field: String,
    #[serde(default)]
    pub limits: Limits,
    pub protocols: BTreeMap<String, ProtocolDef>,
    /// ECS field name → native EVE field name.
    #[serde(default)]
    pub ecs_aliases: BTreeMap<String, String>,
    /// Fields `pivot_entity_summary` matches per entity type (ip, domain, email, sid).
    #[serde(default)]
    pub entity_fields: BTreeMap<EntityType, Vec<String>>,
}

/// Entity kinds `pivot_entity_summary` can look up.
#[derive(
    Debug,
    Clone,
    Copy,
    PartialEq,
    Eq,
    PartialOrd,
    Ord,
    Hash,
    Deserialize,
    serde::Serialize,
    JsonSchema,
)]
#[serde(rename_all = "lowercase")]
pub enum EntityType {
    Ip,
    Domain,
    Email,
    Sid,
}

impl EntityType {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Ip => "ip",
            Self::Domain => "domain",
            Self::Email => "email",
            Self::Sid => "sid",
        }
    }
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

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProtocolDef {
    pub index_pattern: String,
    pub event_types: Vec<String>,
    pub correlation_keys: Vec<String>,
    #[serde(default)]
    pub drop_by_default: Vec<String>,
    /// Protocol-specific fields shown per event by `correlate_by_flow`.
    #[serde(default)]
    pub summary_fields: Vec<String>,
    /// Fields whose top values `pivot_entity_summary` reports (at most 2).
    #[serde(default)]
    pub top_fields: Vec<String>,
}

impl Catalog {
    pub fn from_yaml(text: &str) -> Result<Self> {
        let catalog: Catalog = serde_yaml_ng::from_str(text).context("parsing protocols.yaml")?;
        catalog.validate()?;
        Ok(catalog)
    }

    pub fn load(path: &Path) -> Result<Self> {
        let text =
            std::fs::read_to_string(path).with_context(|| format!("reading {}", path.display()))?;
        Self::from_yaml(&text).with_context(|| format!("in {}", path.display()))
    }

    fn validate(&self) -> Result<()> {
        ensure!(
            !self.time_field.trim().is_empty(),
            "time_field must not be empty"
        );
        ensure!(
            !self.protocols.is_empty(),
            "at least one protocol is required"
        );
        for (ecs, eve) in &self.ecs_aliases {
            ensure!(
                ecs != eve,
                "ecs_aliases: {ecs} maps to itself and would block a real field"
            );
        }
        let l = &self.limits;
        ensure!(
            l.raw_max_window.0 <= l.stats_max_window.0,
            "limits: raw_max_window must not exceed stats_max_window"
        );
        ensure!(
            l.default_raw_window.0 <= l.raw_max_window.0,
            "limits: default_raw_window must not exceed raw_max_window"
        );
        ensure!(
            l.default_stats_window.0 <= l.stats_max_window.0,
            "limits: default_stats_window must not exceed stats_max_window"
        );
        ensure!(
            (1..=200).contains(&l.max_columns),
            "limits: max_columns must be 1..=200"
        );
        ensure!(
            (2_000..=1_000_000).contains(&l.max_output_chars),
            "limits: max_output_chars must be 2000..=1000000"
        );
        ensure!(
            (1..=l.max_rows).contains(&l.default_rows) && l.max_rows <= 10_000,
            "limits: need 1 <= default_rows <= max_rows <= 10000"
        );
        ensure!(
            l.cell_max_chars >= 16,
            "limits: cell_max_chars must be at least 16"
        );
        ensure!(
            l.max_concurrent_queries >= 1,
            "limits: max_concurrent_queries must be at least 1"
        );
        ensure!(
            (1..=120).contains(&l.query_timeout_secs),
            "limits: query_timeout_secs must be 1..=120"
        );
        for (name, def) in &self.protocols {
            ensure!(
                is_ident(name),
                "protocol name {name:?} must be lowercase letters, digits or '_'"
            );
            ensure!(
                is_index_pattern(&def.index_pattern),
                "protocol {name}: index_pattern {:?} must be one local pattern such as \
                 alert-rollover-* (lowercase letters, digits, '-', '_', '.', a trailing '*'; \
                 no ',', ':' or leading '.', '-', '*')",
                def.index_pattern
            );
            ensure!(
                !def.event_types.is_empty(),
                "protocol {name}: event_types is empty"
            );
            ensure!(
                def.top_fields.len() <= 2,
                "protocol {name}: at most 2 top_fields (each one is a query per pivot)"
            );
            for field in def
                .summary_fields
                .iter()
                .chain(&def.top_fields)
                .chain(&def.correlation_keys)
                .chain(&def.drop_by_default)
            {
                ensure!(
                    is_field_name(field),
                    "protocol {name}: bad field name {field:?}"
                );
            }
        }
        for (kind, fields) in &self.entity_fields {
            ensure!(!fields.is_empty(), "entity_fields.{}: empty", kind.as_str());
            for field in fields {
                ensure!(
                    is_field_name(field),
                    "entity_fields.{}: bad field name {field:?}",
                    kind.as_str()
                );
            }
        }
        ensure!(
            is_field_name(&self.time_field),
            "time_field {:?} is not a field name",
            self.time_field
        );
        Ok(())
    }

    /// Comma-separated list of valid protocol names, for error messages.
    pub fn protocol_names(&self) -> String {
        self.protocols
            .keys()
            .cloned()
            .collect::<Vec<_>>()
            .join(", ")
    }
}

/// One local index pattern: no lists, remote clusters, exclusions or hidden indices.
fn is_index_pattern(s: &str) -> bool {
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

fn is_ident(s: &str) -> bool {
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

        let config_dir = PathBuf::from(env_or("ES_MCP_CONFIG_DIR", DEFAULT_CONFIG_DIR));
        let catalog = Catalog::load(&config_dir.join("protocols.yaml"))?;

        let es = EsConfig {
            url: required_env("ES_URL")?.trim_end_matches('/').to_owned(),
            api_key: read_api_key()?,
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

        Ok(Self {
            transport,
            es,
            catalog,
        })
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
        let tokens_path = required_env("ES_MCP_CLIENT_TOKENS_FILE")?;
        let tokens = TokenStore::from_file(Path::new(&tokens_path))?;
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

/// The API key travels in a header, so plain HTTP is refused unless explicitly
/// allowed (local tests). Credentials in the URL would end up in logs.
fn check_es_url(url: &str, allow_http: bool) -> Result<()> {
    let rest = if let Some(rest) = url.strip_prefix("https://") {
        rest
    } else if let Some(rest) = url.strip_prefix("http://") {
        ensure!(
            allow_http,
            "ES_URL uses http://: the API key would be sent in clear text. Use https:// \
             or ES_MCP_ALLOW_INSECURE_HTTP=true for local tests only"
        );
        rest
    } else {
        bail!("ES_URL must start with https://");
    };
    let authority = rest.split('/').next().unwrap_or_default();
    ensure!(
        !authority.contains('@'),
        "ES_URL must not contain credentials; use ES_API_KEY_FILE"
    );
    ensure!(!authority.is_empty(), "ES_URL has no host");
    Ok(())
}

fn env_flag(name: &str) -> bool {
    std::env::var(name).is_ok_and(|v| matches!(v.trim(), "1" | "true" | "TRUE" | "yes"))
}

fn read_api_key() -> Result<String> {
    let key = if let Some(path) = std::env::var_os("ES_API_KEY_FILE") {
        std::fs::read_to_string(&path)
            .with_context(|| format!("reading ES_API_KEY_FILE {path:?}"))?
    } else if let Ok(key) = std::env::var("ES_API_KEY") {
        key
    } else {
        bail!("set ES_API_KEY_FILE (preferred) or ES_API_KEY");
    };
    let key = key.trim().to_owned();
    ensure!(!key.is_empty(), "Elasticsearch API key is empty");
    Ok(key)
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

    #[test]
    fn bundled_protocols_yaml_is_valid() {
        let text = include_str!("../config/protocols.yaml");
        let catalog = Catalog::from_yaml(text).unwrap();
        assert_eq!(catalog.protocol_names(), "alert, http, ike, mail, sip");
        assert_eq!(catalog.protocols["alert"].index_pattern, "alert-rollover-*");
    }

    #[test]
    fn rejects_unsafe_index_patterns() {
        let yaml = r#"
time_field: "@timestamp"
protocols:
  alert:
    index_pattern: "*"
    event_types: [alert]
    correlation_keys: []
"#;
        let err = Catalog::from_yaml(yaml).unwrap_err().to_string();
        assert!(err.contains("index_pattern"), "{err}");
        for ok in [
            "alert-rollover-*",
            "suricata-alert-*",
            "logs-suricata.alert-default",
        ] {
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
    fn limits_default_when_absent_and_are_checked() {
        let yaml = r#"
time_field: "@timestamp"
protocols:
  alert: { index_pattern: "alert-rollover-*", event_types: [alert], correlation_keys: [] }
"#;
        assert_eq!(Catalog::from_yaml(yaml).unwrap().limits.max_rows, 500);
        let bad = format!("{yaml}limits:\n  raw_max_window: 30d\n");
        let err = format!("{:#}", Catalog::from_yaml(&bad).unwrap_err());
        assert!(err.contains("raw_max_window"), "{err}");
        let bad = format!("{yaml}limits:\n  default_raw_window: 2d\n");
        let err = format!("{:#}", Catalog::from_yaml(&bad).unwrap_err());
        assert!(err.contains("default_raw_window"), "{err}");
        let bad = format!("{yaml}limits:\n  max_output_chars: 100\n");
        assert!(Catalog::from_yaml(&bad).is_err());
    }

    #[test]
    fn rejects_unknown_keys() {
        let yaml = r#"
time_field: "@timestamp"
protocols: {}
extra: {}
"#;
        assert!(Catalog::from_yaml(yaml).is_err());
    }

    #[test]
    fn parses_host_list() {
        assert_eq!(parse_list(" a, ,b ,"), vec!["a", "b"]);
    }
}
