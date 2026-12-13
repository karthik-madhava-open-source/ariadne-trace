//! OTLP/HTTP trace receiver and run-graph API.
//!
//! Routes:
//! - `POST /v1/traces`: OTLP/HTTP trace export, protobuf or JSON, optionally gzip.
//! - `GET /v1/runs`: run summaries, newest first.
//! - `GET /v1/runs/{trace_id}`: the normalised [`ariadne_trace_model::RunGraph`] for one run.
//! - `GET /healthz`.

pub mod store;

use std::io::Read;
use std::sync::Arc;

use ariadne_trace_ingest::{build_run_graph, decode, flatten, ContentType};
use axum::body::Bytes;
use axum::extract::{DefaultBodyLimit, Path, State};
use axum::http::{header, HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use opentelemetry_proto::tonic::collector::trace::v1::ExportTraceServiceResponse;
use prost::Message;

pub use store::{MemoryStore, SpanStore};

/// Largest accepted request body, after decompression.
pub const MAX_BODY_BYTES: usize = 32 * 1024 * 1024;

#[derive(Clone)]
pub struct AppState {
    pub store: Arc<dyn SpanStore>,
}

pub fn router(store: Arc<dyn SpanStore>) -> Router {
    Router::new()
        .route("/healthz", get(|| async { "ok" }))
        .route("/v1/traces", post(ingest))
        .route("/v1/runs", get(list_runs))
        .route("/v1/runs/{trace_id}", get(get_run))
        .layer(DefaultBodyLimit::max(MAX_BODY_BYTES))
        .with_state(AppState { store })
}

fn error(status: StatusCode, msg: impl Into<String>) -> Response {
    (status, msg.into()).into_response()
}

async fn ingest(State(state): State<AppState>, headers: HeaderMap, body: Bytes) -> Response {
    let ct_header = headers.get(header::CONTENT_TYPE).and_then(|v| v.to_str().ok()).unwrap_or("");
    let Some(ct) = ContentType::from_header(ct_header) else {
        return error(StatusCode::UNSUPPORTED_MEDIA_TYPE, "use application/x-protobuf or application/json");
    };
    let gzip = headers
        .get(header::CONTENT_ENCODING)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|v| v.eq_ignore_ascii_case("gzip"));
    let raw = if gzip {
        let mut out = Vec::new();
        let mut dec = flate2::read::GzDecoder::new(&body[..]).take(MAX_BODY_BYTES as u64 + 1);
        if let Err(e) = dec.read_to_end(&mut out) {
            return error(StatusCode::BAD_REQUEST, format!("invalid gzip body: {e}"));
        }
        if out.len() > MAX_BODY_BYTES {
            return error(StatusCode::PAYLOAD_TOO_LARGE, "decompressed body too large");
        }
        out
    } else {
        body.to_vec()
    };

    let req = match decode(&raw, ct) {
        Ok(r) => r,
        Err(e) => return error(StatusCode::BAD_REQUEST, e.to_string()),
    };
    let spans = flatten(&req);
    tracing::debug!(spans = spans.len(), "ingested");
    state.store.insert(spans);

    // OTLP/HTTP: reply in the request's encoding.
    let resp = ExportTraceServiceResponse { partial_success: None };
    match ct {
        ContentType::Protobuf => {
            ([(header::CONTENT_TYPE, "application/x-protobuf")], resp.encode_to_vec()).into_response()
        }
        ContentType::Json => Json(resp).into_response(),
    }
}

async fn list_runs(State(state): State<AppState>) -> Response {
    Json(state.store.runs()).into_response()
}

async fn get_run(State(state): State<AppState>, Path(trace_id): Path<String>) -> Response {
    let trace_id = trace_id.to_ascii_lowercase();
    match state.store.trace(&trace_id) {
        Some(spans) => Json(build_run_graph(&trace_id, &spans)).into_response(),
        None => error(StatusCode::NOT_FOUND, "unknown run"),
    }
}
