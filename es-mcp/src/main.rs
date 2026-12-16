use std::{net::SocketAddr, sync::Arc};

use anyhow::{Context, Result};
use es_mcp::{
    auth::TokenStore,
    build_router,
    config::{AppConfig, Transport},
    es_client::EsClient,
    mcp::AppState,
    serve_stdio,
};
use tokio_util::sync::CancellationToken;
use tracing_subscriber::EnvFilter;

#[tokio::main]
async fn main() -> Result<()> {
    // stdout carries JSON-RPC in stdio mode, so every log line goes to stderr.
    tracing_subscriber::fmt()
        .json()
        .with_writer(std::io::stderr)
        .with_env_filter(
            // rmcp logs every stateless request's lifecycle at INFO; keep it at WARN.
            EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info,rmcp=warn")),
        )
        .with_current_span(false)
        .init();

    let config = AppConfig::from_env()?;
    if config.es.ca_cert_pem.is_none() {
        tracing::warn!("ES_CA_CERT is not set: the Elasticsearch certificate is NOT verified");
    }
    let es = EsClient::new(&config.es, &config.catalog.limits)?;
    tracing::info!(
        es_url = %config.es.url,
        protocols = %config.catalog.protocol_names(),
        time_field = %config.catalog.time_field,
        "starting es-mcp {}",
        env!("CARGO_PKG_VERSION")
    );
    let state = Arc::new(AppState {
        es,
        catalog: config.catalog,
    });

    match config.transport {
        Transport::Stdio { client_name } => {
            tracing::info!(transport = "stdio", client = %client_name, "serving");
            serve_stdio(state, &client_name).await
        }
        Transport::Http {
            listen,
            allowed_hosts,
            tokens,
        } => serve_http(state, listen, allowed_hosts, tokens).await,
    }
}

async fn serve_http(
    state: Arc<AppState>,
    listen: SocketAddr,
    allowed_hosts: Vec<String>,
    tokens: TokenStore,
) -> Result<()> {
    let metrics = metrics_exporter_prometheus::PrometheusBuilder::new()
        .install_recorder()
        .context("installing Prometheus recorder")?;
    tracing::info!(
        transport = "http",
        %listen,
        clients = tokens.len(),
        allowed_hosts = ?allowed_hosts,
        "serving"
    );

    let shutdown = CancellationToken::new();
    let app = build_router(
        state,
        Arc::new(tokens),
        allowed_hosts,
        shutdown.child_token(),
        Some(metrics),
    );
    let listener = tokio::net::TcpListener::bind(listen)
        .await
        .with_context(|| format!("binding {listen}"))?;
    tokio::spawn({
        let shutdown = shutdown.clone();
        async move {
            wait_for_signal().await;
            tracing::info!("shutdown signal received");
            shutdown.cancel();
        }
    });
    axum::serve(listener, app)
        .with_graceful_shutdown(shutdown.cancelled_owned())
        .await
        .context("HTTP server failed")
}

async fn wait_for_signal() {
    let ctrl_c = async {
        let _ = tokio::signal::ctrl_c().await;
    };
    #[cfg(unix)]
    let terminate = async {
        match tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()) {
            Ok(mut signal) => {
                signal.recv().await;
            }
            Err(error) => {
                tracing::error!(%error, "cannot listen for SIGTERM");
                std::future::pending::<()>().await;
            }
        }
    };
    #[cfg(not(unix))]
    let terminate = std::future::pending::<()>();
    tokio::select! {
        () = ctrl_c => {}
        () = terminate => {}
    }
}
