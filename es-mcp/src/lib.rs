//! es-mcp: guarded, read-only MCP access to the Elasticsearch datasets in `datasets.yaml`.

pub mod audit;
pub mod auth;
pub mod cli;
pub mod config;
pub mod es_client;
pub mod esql_guard;
pub mod field_types;
pub mod formatter;
pub mod mcp;
pub mod timewin;
pub mod tools;

use std::sync::Arc;

use anyhow::{Context, Result};
use axum::{Router, middleware, routing::get};
use metrics_exporter_prometheus::PrometheusHandle;
use rmcp::{
    ServiceExt,
    transport::{
        io::stdio,
        streamable_http_server::{
            StreamableHttpServerConfig, StreamableHttpService, session::never::NeverSessionManager,
        },
    },
};
use tokio_util::sync::CancellationToken;

use crate::{
    auth::TokenStore,
    mcp::{AppState, EsMcp},
};

/// Builds the HTTP app: `/mcp` (bearer-protected when `tokens` is set), `/healthz` (open, for probes)
/// and, when a Prometheus recorder is installed, `/metrics`.
///
/// The MCP transport runs stateless with plain JSON responses, so any replica
/// can answer any request and no session affinity is needed behind a Service.
pub fn build_router(
    state: Arc<AppState>,
    tokens: Option<Arc<TokenStore>>,
    allowed_hosts: Vec<String>,
    shutdown: CancellationToken,
    metrics: Option<PrometheusHandle>,
) -> Router {
    let config = StreamableHttpServerConfig::default()
        .with_legacy_session_mode(false)
        .with_json_response(true)
        .with_sse_keep_alive(None)
        .with_allowed_hosts(allowed_hosts)
        .with_cancellation_token(shutdown);
    let server = EsMcp::new(state);
    let service = StreamableHttpService::new(
        move || Ok(server.clone()),
        Arc::new(NeverSessionManager::default()),
        config,
    );

    let mut mcp = Router::new().route_service("/mcp", service);
    if let Some(tokens) = tokens {
        mcp = mcp.route_layer(middleware::from_fn_with_state(tokens, auth::require_bearer));
    }

    let mut router = Router::new()
        .route("/healthz", get(|| async { "ok" }))
        .merge(mcp);
    if let Some(handle) = metrics {
        router = router.route("/metrics", get(move || std::future::ready(handle.render())));
    }
    router
}

/// Serves one MCP client over stdin/stdout until stdin closes.
pub async fn serve_stdio(state: Arc<AppState>, client: &str) -> Result<()> {
    let service = EsMcp::with_client(state, client)
        .serve(stdio())
        .await
        .context("MCP initialization over stdio failed")?;
    service
        .waiting()
        .await
        .context("stdio MCP service failed")?;
    Ok(())
}
