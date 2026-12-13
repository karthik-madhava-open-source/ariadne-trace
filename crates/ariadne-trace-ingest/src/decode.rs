//! OTLP/HTTP decoding and flattening.

use std::collections::BTreeMap;

use opentelemetry_proto::tonic::collector::trace::v1::ExportTraceServiceRequest;
use opentelemetry_proto::tonic::common::v1::{any_value, AnyValue, KeyValue};
use opentelemetry_proto::tonic::trace::v1::status::StatusCode;
use prost::Message;
use serde::{Deserialize, Serialize};
use serde_json::Value;

/// Body encodings accepted on `POST /v1/traces`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ContentType {
    Protobuf,
    Json,
}

impl ContentType {
    /// Parses a `Content-Type` header value. Parameters such as charset are ignored.
    pub fn from_header(value: &str) -> Option<Self> {
        let mime = value.split(';').next().unwrap_or("").trim().to_ascii_lowercase();
        match mime.as_str() {
            "application/x-protobuf" | "application/protobuf" => Some(Self::Protobuf),
            "application/json" => Some(Self::Json),
            _ => None,
        }
    }
}

#[derive(Debug, thiserror::Error)]
pub enum DecodeError {
    #[error("invalid OTLP protobuf: {0}")]
    Protobuf(#[from] prost::DecodeError),
    #[error("invalid OTLP JSON: {0}")]
    Json(#[from] serde_json::Error),
}

/// Decodes an OTLP/HTTP trace export body.
pub fn decode(body: &[u8], content_type: ContentType) -> Result<ExportTraceServiceRequest, DecodeError> {
    Ok(match content_type {
        ContentType::Protobuf => ExportTraceServiceRequest::decode(body)?,
        ContentType::Json => serde_json::from_slice(body)?,
    })
}

/// One span with plain attribute values. Resource attributes are kept apart
/// so the graph builder can read run-level fields from them.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SpanRecord {
    pub trace_id: String,
    pub span_id: String,
    pub parent_span_id: Option<String>,
    pub name: String,
    pub scope: Option<String>,
    pub start_unix_nano: u64,
    pub end_unix_nano: u64,
    pub status_error: bool,
    pub status_message: Option<String>,
    pub attributes: BTreeMap<String, Value>,
    pub resource: BTreeMap<String, Value>,
}

/// Flattens an export request into span records. Spans with an empty or
/// malformed trace or span id are dropped.
pub fn flatten(req: &ExportTraceServiceRequest) -> Vec<SpanRecord> {
    let mut out = Vec::new();
    for rs in &req.resource_spans {
        let resource = rs.resource.as_ref().map(|r| kv_map(&r.attributes)).unwrap_or_default();
        for ss in &rs.scope_spans {
            let scope = ss.scope.as_ref().map(|s| s.name.clone()).filter(|n| !n.is_empty());
            for span in &ss.spans {
                if span.trace_id.len() != 16 || span.span_id.len() != 8 {
                    continue;
                }
                let parent = (span.parent_span_id.len() == 8).then(|| hex::encode(&span.parent_span_id));
                let (status_error, status_message) = match &span.status {
                    Some(s) => (
                        s.code == StatusCode::Error as i32,
                        Some(s.message.clone()).filter(|m| !m.is_empty()),
                    ),
                    None => (false, None),
                };
                out.push(SpanRecord {
                    trace_id: hex::encode(&span.trace_id),
                    span_id: hex::encode(&span.span_id),
                    parent_span_id: parent,
                    name: span.name.clone(),
                    scope: scope.clone(),
                    start_unix_nano: span.start_time_unix_nano,
                    end_unix_nano: span.end_time_unix_nano,
                    status_error,
                    status_message,
                    attributes: kv_map(&span.attributes),
                    resource: resource.clone(),
                });
            }
        }
    }
    out
}

fn kv_map(kvs: &[KeyValue]) -> BTreeMap<String, Value> {
    kvs.iter().filter_map(|kv| kv.value.as_ref().map(|v| (kv.key.clone(), any_to_json(v)))).collect()
}

fn any_to_json(v: &AnyValue) -> Value {
    match &v.value {
        None => Value::Null,
        Some(any_value::Value::StringValue(s)) => Value::String(s.clone()),
        Some(any_value::Value::BoolValue(b)) => Value::Bool(*b),
        Some(any_value::Value::IntValue(i)) => Value::from(*i),
        Some(any_value::Value::DoubleValue(d)) => {
            serde_json::Number::from_f64(*d).map(Value::Number).unwrap_or(Value::Null)
        }
        Some(any_value::Value::BytesValue(b)) => Value::String(hex::encode(b)),
        Some(any_value::Value::ArrayValue(a)) => Value::Array(a.values.iter().map(any_to_json).collect()),
        Some(any_value::Value::KvlistValue(kv)) => Value::Object(kv_map(&kv.values).into_iter().collect()),
        // Newer OTLP versions may add variants; keep them visible rather than fail.
        #[allow(unreachable_patterns)]
        Some(_) => Value::Null,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn content_type_ignores_params_and_case() {
        assert_eq!(ContentType::from_header("Application/JSON; charset=utf-8"), Some(ContentType::Json));
        assert_eq!(ContentType::from_header("application/x-protobuf"), Some(ContentType::Protobuf));
        assert_eq!(ContentType::from_header("text/plain"), None);
    }

    #[test]
    fn json_and_protobuf_decode_to_the_same_spans() {
        let json = include_bytes!("../tests/fixtures/genai_semconv.json");
        let req = decode(json, ContentType::Json).unwrap();
        let pb = req.encode_to_vec();
        let req2 = decode(&pb, ContentType::Protobuf).unwrap();
        assert_eq!(flatten(&req), flatten(&req2));
        assert!(!flatten(&req).is_empty());
    }
}
