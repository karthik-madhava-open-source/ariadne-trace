//! Reads a SCIP index (from scip-python or scip-typescript) into the two
//! lookups the static pass needs: which symbol sits at a source position, and
//! where a symbol is defined.

use std::collections::HashMap;

use protobuf::Message;
use scip::types::{occurrence::Typed_range, Index, SymbolRole};

#[derive(Debug, thiserror::Error)]
#[error("invalid SCIP index: {0}")]
pub struct ScipError(#[from] protobuf::Error);

#[derive(Debug, Clone)]
struct Occ {
    line: u32,
    start: u32,
    end: u32,
    symbol: String,
}

/// Position and definition lookups over a SCIP index.
#[derive(Debug, Clone, Default)]
pub struct ScipIndex {
    /// Occurrences per document path, sorted by (line, start).
    occurrences: HashMap<String, Vec<Occ>>,
    /// Symbol to (document path, 0-based definition line).
    definitions: HashMap<String, (String, u32)>,
}

impl ScipIndex {
    pub fn from_bytes(bytes: &[u8]) -> Result<Self, ScipError> {
        let index = Index::parse_from_bytes(bytes)?;
        let mut out = ScipIndex::default();
        for doc in index.documents {
            let path = doc.relative_path.replace('\\', "/");
            let mut occs = Vec::with_capacity(doc.occurrences.len());
            for o in doc.occurrences {
                if o.symbol.is_empty() || o.symbol.starts_with("local ") {
                    continue;
                }
                let Some((line, start, end)) = range(&o.range, o.typed_range.as_ref()) else { continue };
                if o.symbol_roles & SymbolRole::Definition as i32 != 0 {
                    out.definitions.entry(o.symbol.clone()).or_insert((path.clone(), line));
                }
                occs.push(Occ { line, start, end, symbol: o.symbol });
            }
            occs.sort_by_key(|o| (o.line, o.start));
            out.occurrences.insert(path, occs);
        }
        Ok(out)
    }

    /// Global symbol whose occurrence covers 0-based (`line`, `col`) in `path`.
    pub fn symbol_at(&self, path: &str, line: u32, col: u32) -> Option<&str> {
        let occs = self.occurrences.get(path)?;
        let i = occs.partition_point(|o| (o.line, o.start) <= (line, col));
        occs[..i].iter().rev().take_while(|o| o.line == line).find(|o| col < o.end).map(|o| o.symbol.as_str())
    }

    /// Where `symbol` is defined in this index, as (path, 0-based line).
    /// `None` for symbols from dependencies.
    pub fn definition(&self, symbol: &str) -> Option<(&str, u32)> {
        self.definitions.get(symbol).map(|(p, l)| (p.as_str(), *l))
    }

    pub fn has_document(&self, path: &str) -> bool {
        self.occurrences.contains_key(path)
    }
}

/// (line, start, end) of a single-line occurrence; multi-line ranges keep
/// their first line and run to the end of it.
fn range(r: &[i32], typed: Option<&Typed_range>) -> Option<(u32, u32, u32)> {
    let to = |v: i32| u32::try_from(v).ok();
    match (r.len(), typed) {
        (3, _) => Some((to(r[0])?, to(r[1])?, to(r[2])?)),
        (4, _) if r[0] == r[2] => Some((to(r[0])?, to(r[1])?, to(r[3])?)),
        (4, _) => Some((to(r[0])?, to(r[1])?, u32::MAX)),
        (_, Some(Typed_range::SingleLineRange(s))) => {
            Some((to(s.line)?, to(s.start_character)?, to(s.end_character)?))
        }
        (_, Some(Typed_range::MultiLineRange(m))) => {
            Some((to(m.start_line)?, to(m.start_character)?, u32::MAX))
        }
        _ => None,
    }
}
