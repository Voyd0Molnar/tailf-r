//! HTTP control plane: Prometheus scrape target, health probe, JSON API.

use std::net::SocketAddr;

use axum::{extract::State, http::header, response::IntoResponse, routing::get, Json, Router};
use tower_http::{cors::CorsLayer, trace::TraceLayer};
use tracing::info;

use crate::stats::{SharedStats, StatsSnapshot};

async fn metrics(State(stats): State<SharedStats>) -> impl IntoResponse {
    let body = stats.read().prometheus();
    ([(header::CONTENT_TYPE, "text/plain; version=0.0.4; charset=utf-8")], body)
}

async fn stats_json(State(stats): State<SharedStats>) -> Json<StatsSnapshot> {
    Json(stats.read().snapshot())
}

async fn healthz() -> &'static str {
    "ok: the oracle is listening\n"
}

/// Bind and serve in the background. Returns the bound address.
pub async fn serve(addr: SocketAddr, stats: SharedStats) -> std::io::Result<SocketAddr> {
    let app = Router::new()
        .route("/metrics", get(metrics))
        .route("/healthz", get(healthz))
        .route("/v1/stats", get(stats_json))
        .layer(TraceLayer::new_for_http())
        .layer(CorsLayer::permissive())
        .with_state(stats);
    let listener = tokio::net::TcpListener::bind(addr).await?;
    let local = listener.local_addr()?;
    info!(%local, "telemetry control plane up");
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    Ok(local)
}
