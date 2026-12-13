//! Content units: the pieces of text a step reads and writes, pulled out of
//! JSON payloads so that framework envelopes (ids, types, metadata) do not
//! count as content.

use std::collections::hash_map::DefaultHasher;
use std::collections::HashSet;
use std::hash::{Hash, Hasher};

/// Keys whose values are envelope or metadata, never content.
const ENVELOPE_KEYS: &[&str] = &[
    "id",
    "ids",
    "tool_call_id",
    "run_id",
    "lc",
    "type",
    "name",
    "role",
    "model",
    "model_name",
    "system_fingerprint",
    "created",
    "object",
    "finish_reason",
    "stop_reason",
    "status",
    "index",
    "logprobs",
    "response_metadata",
    "usage_metadata",
    "usage",
    "generation_info",
    "additional_kwargs",
    "invalid_tool_calls",
    "artifact",
    "example",
    "invocation_id",
    "author",
    "timestamp",
];

/// Keys whose string values are identifiers worth matching exactly.
const ID_KEYS: &[&str] = &["id", "tool_call_id", "call_id", "message_id", "handoff_id"];

/// Lower-case and collapse whitespace.
pub fn normalise(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut space = false;
    for c in s.chars() {
        if c.is_whitespace() {
            space = !out.is_empty();
        } else {
            if space {
                out.push(' ');
                space = false;
            }
            out.extend(c.to_lowercase());
        }
    }
    out
}

/// What one payload (a step's input or output) contains.
#[derive(Debug, Default, Clone)]
pub struct Payload {
    /// Normalised content strings, at least `min_len` characters, deduplicated,
    /// in first-seen order.
    pub units: Vec<String>,
    /// The same units as a set, for exact lookups.
    pub unit_set: HashSet<String>,
    /// All content joined with newlines, normalised, for substring checks.
    pub text: String,
    /// Identifier values found under id keys (tool-call ids and the like).
    pub ids: HashSet<String>,
    /// Hashes of the word 5-grams of `text`.
    pub shingles: HashSet<u64>,
    /// Every content string as written (not normalised), with its normalised
    /// form, in order; for showing content to people and judges.
    pub leaves: Vec<(String, String)>,
}

impl Payload {
    pub fn parse(raw: Option<&str>, min_len: usize) -> Self {
        let mut p = Payload::default();
        let Some(raw) = raw else { return p };
        let mut leaves = Vec::new();
        match serde_json::from_str::<serde_json::Value>(raw) {
            Ok(v) if v.is_object() || v.is_array() => walk(&v, &mut leaves, &mut p.ids, 0),
            _ => leaves.push(raw.to_string()),
        }
        let mut text = String::new();
        for leaf in leaves {
            let n = normalise(&leaf);
            if n.is_empty() {
                continue;
            }
            text.push_str(&n);
            text.push('\n');
            p.leaves.push((leaf.trim().to_string(), n.clone()));
            if n.chars().count() >= min_len && p.unit_set.insert(n.clone()) {
                p.units.push(n);
            }
        }
        p.shingles = shingles(&text).collect();
        p.text = text;
        p
    }

    /// Whether `unit` (normalised) occurs in this payload.
    pub fn contains(&self, unit: &str) -> bool {
        self.unit_set.contains(unit) || self.text.contains(unit)
    }

    /// Fraction of `unit`'s word 5-grams present here; `None` for units under
    /// five words.
    pub fn shingle_containment(&self, unit: &str) -> Option<f64> {
        let hs: Vec<u64> = shingles(unit).collect();
        if hs.is_empty() {
            return None;
        }
        let hit = hs.iter().filter(|h| self.shingles.contains(h)).count();
        Some(hit as f64 / hs.len() as f64)
    }
}

fn walk(v: &serde_json::Value, leaves: &mut Vec<String>, ids: &mut HashSet<String>, depth: usize) {
    use serde_json::Value::*;
    if depth > 64 {
        return;
    }
    match v {
        String(s) => {
            let t = s.trim_start();
            // Tool arguments are often a JSON document inside a string.
            if (t.starts_with('{') || t.starts_with('[')) && t.len() > 1 {
                if let Ok(inner) = serde_json::from_str::<serde_json::Value>(s) {
                    walk(&inner, leaves, ids, depth + 1);
                    return;
                }
            }
            leaves.push(s.clone());
        }
        Array(a) => a.iter().for_each(|x| walk(x, leaves, ids, depth + 1)),
        Object(o) => {
            for (k, x) in o {
                if ID_KEYS.contains(&k.as_str()) {
                    if let String(s) = x {
                        ids.insert(s.clone());
                    }
                }
                if ENVELOPE_KEYS.contains(&k.as_str()) {
                    continue;
                }
                walk(x, leaves, ids, depth + 1);
            }
        }
        Number(_) | Bool(_) | Null => {}
    }
}

/// Hashes of word 5-grams.
pub fn shingles(text: &str) -> impl Iterator<Item = u64> + '_ {
    let words: Vec<&str> = text.split_whitespace().collect();
    let n = words.len();
    (0..n.saturating_sub(4)).map(move |i| {
        let mut h = DefaultHasher::new();
        words[i..i + 5].hash(&mut h);
        h.finish()
    })
}

/// Numbers in a text, normalised (`4,200,000` and `4200000.0` both become `4200000`).
pub fn numbers(text: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let flush = |cur: &mut String, out: &mut Vec<String>| {
        let t = cur.trim_end_matches('.').replace(',', "");
        if t.chars().any(|c| c.is_ascii_digit()) {
            let t = match t.split_once('.') {
                Some((int, frac)) if frac.chars().all(|c| c == '0') => int.to_string(),
                _ => t,
            };
            out.push(t);
        }
        cur.clear();
    };
    let chars: Vec<char> = text.chars().collect();
    for (i, &c) in chars.iter().enumerate() {
        let joins =
            (c == ',' || c == '.') && !cur.is_empty() && chars.get(i + 1).is_some_and(|n| n.is_ascii_digit());
        if c.is_ascii_digit() || joins {
            cur.push(c);
        } else if !cur.is_empty() {
            flush(&mut cur, &mut out);
        }
    }
    if !cur.is_empty() {
        flush(&mut cur, &mut out);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn json_envelope_is_not_content() {
        let raw = r#"{"messages":[{"type":"tool","data":{"content":"Annual report: revenue was 4,200,000 USD","id":"lc_1","tool_call_id":"call_x","status":"success"}}]}"#;
        let p = Payload::parse(Some(raw), 6);
        assert_eq!(p.units, vec!["annual report: revenue was 4,200,000 usd"]);
        assert!(p.ids.contains("call_x"));
        assert!(!p.text.contains("success"));
    }

    #[test]
    fn nested_json_strings_are_opened() {
        let raw = r#"{"arguments":"{\"expression\": \"4200000 * 0.17\"}"}"#;
        let p = Payload::parse(Some(raw), 6);
        assert_eq!(p.units, vec!["4200000 * 0.17"]);
    }

    #[test]
    fn plain_text_is_one_unit() {
        let p = Payload::parse(Some("  Hello   World "), 3);
        assert_eq!(p.units, vec!["hello world"]);
    }

    #[test]
    fn numbers_are_normalised() {
        assert_eq!(numbers("was 4,200,000 USD, up 12% on 2024."), vec!["4200000", "12", "2024"]);
        assert_eq!(numbers("The answer is 714000.0 USD"), vec!["714000"]);
        assert_eq!(numbers("pi is 3.14."), vec!["3.14"]);
    }
}
