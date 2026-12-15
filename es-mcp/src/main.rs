use std::sync::Arc;

use anyhow::{Context, Result};
use es_mcp::{build_router, config::AppConfig, es_client::EsClient, mcp::AppState};
use tokio_util::sync::CancellationToken;
use tracing_subscriber::EnvFilter;

#[tokio::main]
async fn main() -> Result<()> {
    tracing_subscriber::fmt()
        .json()
        .with_env_filter(
            // rmcp logs every stateless request's lifecycle at INFO; keep it at WARN.
            EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info,rmcp=warn")),
        )
        .with_current_span(false)
        .init();

    let config = AppConfig::from_env()?;
    let es = EsClient::new(&config.es, &config.catalog.limits)?;
    let metrics = metrics_exporter_prometheus::PrometheusBuilder::new()
        .install_recorder()
        .context("installing Prometheus recorder")?;
    tracing::info!(
        listen = %config.listen,
        es_url = %config.es.url,
        protocols = %config.catalog.protocol_names(),
        time_field = %config.catalog.time_field,
        clients = config.tokens.len(),
        allowed_hosts = ?config.allowed_hosts,
        "starting es-mcp {}",
        env!("CARGO_PKG_VERSION")
    );

    let shutdown = CancellationToken::new();
    let state = Arc::new(AppState {
        es,
        catalog: config.catalog,
    });
    let app = build_router(
        state,
        Arc::new(config.tokens),
        config.allowed_hosts,
        shutdown.child_token(),
        Some(metrics),
    );

    let listener = tokio::net::TcpListener::bind(config.listen)
        .await
        .with_context(|| format!("binding {}", config.listen))?;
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
