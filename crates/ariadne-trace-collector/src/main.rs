use std::net::SocketAddr;
use std::sync::Arc;

use ariadne_trace_collector::{router, MemoryStore};

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env().unwrap_or_else(|_| "info".into()),
        )
        .init();

    // 4318 is the standard OTLP/HTTP port, so exporters work with no endpoint change.
    let addr: SocketAddr =
        std::env::var("ARIADNE_COLLECTOR_ADDR").unwrap_or_else(|_| "127.0.0.1:4318".into()).parse()?;
    let app = router(Arc::new(MemoryStore::default()));
    let listener = tokio::net::TcpListener::bind(addr).await?;
    tracing::info!(%addr, "ariadne-trace-collector listening");
    axum::serve(listener, app).await?;
    Ok(())
}
