use std::{net::SocketAddr, process::ExitCode, sync::Arc};

use anyhow::{Context, Result};
use es_mcp::{
    audit,
    auth::TokenStore,
    build_router, cli,
    config::{AppConfig, Transport},
    es_client::EsClient,
    mcp::AppState,
    serve_stdio,
};
use tokio_util::sync::CancellationToken;
use tracing_subscriber::EnvFilter;

#[tokio::main]
async fn main() -> Result<ExitCode> {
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

    let args: Vec<String> = std::env::args().skip(1).collect();
    if !args.is_empty() {
        return cli::run(&args).await;
    }

    let config = AppConfig::from_env()?;
    if let Some(files) = &config.audit {
        audit::init_files(&files.dir, files.keep_days)?;
        tracing::info!(dir = %files.dir.display(), keep_days = files.keep_days, "writing audit files");
    }
    let es = EsClient::new(&config.es, &config.catalog.limits)?;
    tracing::info!(
        es_url = %config.es.url,
        datasets = %config.catalog.dataset_names(),
        keys = %config.catalog.key_names(),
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
            serve_stdio(state, &client_name).await?;
        }
        Transport::Http {
            listen,
            allowed_hosts,
            tokens,
        } => serve_http(state, listen, allowed_hosts, tokens).await?,
    }
    Ok(ExitCode::SUCCESS)
}

async fn serve_http(
    state: Arc<AppState>,
    listen: SocketAddr,
    allowed_hosts: Vec<String>,
    tokens: Option<TokenStore>,
) -> Result<()> {
    let metrics = metrics_exporter_prometheus::PrometheusBuilder::new()
        .install_recorder()
        .context("installing Prometheus recorder")?;
    tracing::info!(
        transport = "http",
        %listen,
        clients = tokens.as_ref().map(TokenStore::len),
        allowed_hosts = ?allowed_hosts,
        "serving"
    );
    if tokens.is_none() {
        tracing::warn!(
            "ES_MCP_CLIENT_TOKENS_FILE is not set: clients are NOT authenticated, anyone who can reach this port can query the datasets"
        );
    }

    let shutdown = CancellationToken::new();
    let app = build_router(
        state,
        tokens.map(Arc::new),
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
