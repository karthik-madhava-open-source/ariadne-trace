//! HTTP round trip through the router: ingest OTLP JSON, protobuf and gzip,
//! then read the run back.

use std::io::Write;
use std::sync::Arc;

use ariadne_trace_collector::{router, MemoryStore};
use axum::body::Body;
use axum::http::{Request, StatusCode};
use http_body_util::BodyExt;
use prost::Message;
use tower::ServiceExt;

const FIXTURE: &[u8] = include_bytes!("../../ariadne-trace-ingest/tests/fixtures/genai_semconv.json");
const TRACE: &str = "5b8efff798038103d269b633813fc60c";

async fn send(app: &axum::Router, req: Request<Body>) -> (StatusCode, Vec<u8>) {
    let resp = app.clone().oneshot(req).await.unwrap();
    let status = resp.status();
    (status, resp.into_body().collect().await.unwrap().to_bytes().to_vec())
}

fn post(ct: &str, enc: Option<&str>, body: Vec<u8>) -> Request<Body> {
    let mut b = Request::post("/v1/traces").header("content-type", ct);
    if let Some(e) = enc {
        b = b.header("content-encoding", e);
    }
    b.body(Body::from(body)).unwrap()
}

async fn run_graph(app: &axum::Router) -> serde_json::Value {
    let (status, body) =
        send(app, Request::get(format!("/v1/runs/{TRACE}")).body(Body::empty()).unwrap()).await;
    assert_eq!(status, StatusCode::OK);
    serde_json::from_slice(&body).unwrap()
}

#[tokio::test]
async fn json_ingest_then_read_run() {
    let app = router(Arc::new(MemoryStore::default()));
    let (status, _) = send(&app, post("application/json", None, FIXTURE.to_vec())).await;
    assert_eq!(status, StatusCode::OK);

    let g = run_graph(&app).await;
    assert_eq!(g["steps"].as_array().unwrap().len(), 4);
    assert_eq!(g["run"]["service"], "weather-service");

    let (_, body) = send(&app, Request::get("/v1/runs").body(Body::empty()).unwrap()).await;
    let runs: serde_json::Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(runs[0]["id"], TRACE);
    assert_eq!(runs[0]["span_count"], 5);
}

#[tokio::test]
async fn gzip_protobuf_ingest_and_spans_split_across_batches() {
    let req = ariadne_trace_ingest::decode(FIXTURE, ariadne_trace_ingest::ContentType::Json).unwrap();
    // Split into two exports, as a batch exporter would.
    let mut first = req.clone();
    let mut second = req.clone();
    first.resource_spans[0].scope_spans[0].spans.truncate(2);
    second.resource_spans[0].scope_spans[0].spans.drain(..2);

    let app = router(Arc::new(MemoryStore::default()));
    for part in [second, first] {
        let mut gz = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
        gz.write_all(&part.encode_to_vec()).unwrap();
        let (status, _) =
            send(&app, post("application/x-protobuf", Some("gzip"), gz.finish().unwrap())).await;
        assert_eq!(status, StatusCode::OK);
    }
    let g = run_graph(&app).await;
    assert_eq!(g["steps"].as_array().unwrap().len(), 4);
    assert_eq!(g["edges"].as_array().unwrap().iter().filter(|e| e["kind"] == "PARENT_OF").count(), 3);
}

#[tokio::test]
async fn bad_requests_are_rejected() {
    let app = router(Arc::new(MemoryStore::default()));
    let (status, _) = send(&app, post("text/plain", None, b"x".to_vec())).await;
    assert_eq!(status, StatusCode::UNSUPPORTED_MEDIA_TYPE);
    let (status, _) = send(&app, post("application/json", None, b"{not json".to_vec())).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    let (status, _) = send(&app, Request::get("/v1/runs/ffff").body(Body::empty()).unwrap()).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}
