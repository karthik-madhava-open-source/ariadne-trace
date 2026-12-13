//! Helpers for reading flattened attribute maps.

use std::collections::BTreeMap;

use serde_json::Value;

pub(crate) type Attrs = BTreeMap<String, Value>;

/// First key that is present, as a string. Non-string scalars are rendered;
/// arrays and objects are serialised as JSON.
pub(crate) fn str_of(attrs: &Attrs, keys: &[&str]) -> Option<String> {
    keys.iter().find_map(|k| attrs.get(*k)).and_then(value_to_string)
}

pub(crate) fn u64_of(attrs: &Attrs, keys: &[&str]) -> Option<u64> {
    keys.iter().find_map(|k| attrs.get(*k)).and_then(|v| match v {
        Value::Number(n) => n.as_u64().or_else(|| n.as_f64().map(|f| f as u64)),
        Value::String(s) => s.parse().ok(),
        _ => None,
    })
}

pub(crate) fn f64_of(attrs: &Attrs, keys: &[&str]) -> Option<f64> {
    keys.iter().find_map(|k| attrs.get(*k)).and_then(|v| match v {
        Value::Number(n) => n.as_f64(),
        Value::String(s) => s.parse().ok(),
        _ => None,
    })
}

pub(crate) fn value_to_string(v: &Value) -> Option<String> {
    match v {
        Value::Null => None,
        Value::String(s) => Some(s.clone()),
        Value::Bool(b) => Some(b.to_string()),
        Value::Number(n) => Some(n.to_string()),
        other => Some(other.to_string()),
    }
}

/// OpenInference stores `metadata` as a JSON-encoded string; some exporters
/// send it as a map. Returns the field `key` of that object.
pub(crate) fn metadata_field(attrs: &Attrs, key: &str) -> Option<Value> {
    let md = attrs.get(crate::keys::OI_METADATA)?;
    let obj = match md {
        Value::String(s) => serde_json::from_str::<Value>(s).ok()?,
        other => other.clone(),
    };
    obj.get(key).cloned()
}
