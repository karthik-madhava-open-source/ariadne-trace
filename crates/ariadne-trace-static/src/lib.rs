//! Static pass: builds the code map of an agent's source tree without running it.
//!
//! 1. [`python::parse`] reads each file with tree-sitter into syntax facts:
//!    functions, classes, call sites, assignments, imports.
//! 2. An optional [`ScipIndex`] (from scip-python) resolves call sites and
//!    names to their definitions across files. Without one, calls are resolved
//!    by name within the file and through `from x import y`, at lower
//!    confidence; calls that neither can resolve are dropped.
//! 3. Framework recognisers find agent constructs with their edges:
//!    [`langgraph`] (graphs, graph nodes, routers, tools, model clients) and
//!    [`adk`] (Google ADK apps, agents, sub-agents, hand-offs, tools, models).
//!
//! The result is a [`StaticGraph`] whose paths are relative to the source root,
//! the same form adapters stamp on spans as `code.file.path`.

pub mod adk;
pub mod langgraph;
pub mod python;
pub mod scip;

use std::collections::{BTreeMap, HashMap};
use std::path::Path;

use ariadne_trace_model::{Edge, EdgeKind, Language, StaticGraph, StaticNode, StaticNodeKind};

pub use crate::scip::{ScipError, ScipIndex};
use python::{PyFile, Value};

/// Confidence of an edge read from an explicit call or resolved by SCIP.
pub const CONF_RESOLVED: f64 = 1.0;
/// Confidence of a reference that SCIP did not confirm.
pub const CONF_REFERENCE: f64 = 0.7;
/// Confidence of a call resolved only by name.
pub const CONF_SYNTACTIC: f64 = 0.5;

/// Directories never scanned.
const SKIP_DIRS: &[&str] = &["node_modules", "__pycache__", "site-packages", "target", "dist", "build"];

/// Reads every `.py` file under `root`, skipping hidden directories, virtual
/// environments and build output.
pub fn load_python_tree(root: &Path) -> std::io::Result<Vec<PyFile>> {
    let mut files = Vec::new();
    let walker = walkdir::WalkDir::new(root).sort_by_file_name().into_iter().filter_entry(|e| {
        let name = e.file_name().to_string_lossy();
        e.depth() == 0 || !(name.starts_with('.') || SKIP_DIRS.contains(&name.as_ref()))
    });
    for entry in walker {
        let entry = entry.map_err(std::io::Error::other)?;
        if !entry.file_type().is_file() || entry.path().extension().is_none_or(|e| e != "py") {
            continue;
        }
        let rel = entry.path().strip_prefix(root).unwrap_or(entry.path());
        let rel = rel.to_string_lossy().replace('\\', "/");
        let src = std::fs::read_to_string(entry.path())?;
        files.push(python::parse(&rel, &src));
    }
    Ok(files)
}

/// Runs the static pass over a source tree.
pub fn analyze_dir(root: &Path, scip: Option<&ScipIndex>) -> std::io::Result<StaticGraph> {
    let files = load_python_tree(root)?;
    Ok(analyze(&root.to_string_lossy(), &files, scip))
}

/// Runs the static pass over already-parsed files.
pub fn analyze(root: &str, files: &[PyFile], scip: Option<&ScipIndex>) -> StaticGraph {
    let r = Resolver::new(files, scip);
    let mut b = Builder::default();

    for (fi, f) in files.iter().enumerate() {
        b.node(StaticNode {
            id: module_id(f),
            kind: StaticNodeKind::Module,
            name: f.module_name(),
            file: f.path.clone(),
            line_start: 1,
            line_end: f.line_count.max(1),
            language: Language::Python,
            code_unit: None,
            framework: None,
        });
        for (ui, u) in f.units.iter().enumerate() {
            let id = r.unit_id(fi, ui);
            b.node(StaticNode {
                id: id.clone(),
                kind: if u.is_class { StaticNodeKind::Class } else { StaticNodeKind::Function },
                name: u.qualname.clone(),
                file: f.path.clone(),
                line_start: u.line_start,
                line_end: u.line_end,
                language: Language::Python,
                code_unit: None,
                framework: None,
            });
            b.edge(EdgeKind::DefinedIn, &id, &r.scope_id(fi, u.parent), CONF_RESOLVED);
        }
    }

    // CALLS between code units.
    for (fi, f) in files.iter().enumerate() {
        for c in &f.calls {
            let Some((target, conf)) = r.resolve_call(fi, c) else { continue };
            let from = r.scope_id(fi, c.scope);
            if from != target {
                b.edge(EdgeKind::Calls, &from, &target, conf);
            }
        }
    }

    langgraph::recognise(&r, &mut b);
    adk::recognise(&r, &mut b);

    let (nodes, edges) = b.finish();
    StaticGraph { root: root.to_string(), nodes, edges, scip: scip.is_some() }
}

fn module_id(f: &PyFile) -> String {
    format!("module:{}", f.path)
}

/// Collects nodes and edges, deduplicating by id and keeping the highest
/// confidence for repeated edges.
#[derive(Default)]
pub struct Builder {
    nodes: BTreeMap<String, StaticNode>,
    edges: BTreeMap<(EdgeKind, String, String), f64>,
}

impl Builder {
    pub fn node(&mut self, n: StaticNode) {
        self.nodes.entry(n.id.clone()).or_insert(n);
    }

    pub fn has_node(&self, id: &str) -> bool {
        self.nodes.contains_key(id)
    }

    pub fn edge(&mut self, kind: EdgeKind, from: &str, to: &str, confidence: f64) {
        let e = self.edges.entry((kind, from.to_string(), to.to_string())).or_insert(confidence);
        *e = e.max(confidence);
    }

    fn finish(self) -> (Vec<StaticNode>, Vec<Edge>) {
        let edges = self
            .edges
            .into_iter()
            .filter(|((_, from, to), _)| self.nodes.contains_key(from) && self.nodes.contains_key(to))
            .map(|((kind, from, to), c)| Edge { kind, from, to, method: None, confidence: Some(c) })
            .collect();
        (self.nodes.into_values().collect(), edges)
    }
}

/// Name and call resolution over all files, SCIP first, syntax second.
pub struct Resolver<'a> {
    pub files: &'a [PyFile],
    scip: Option<&'a ScipIndex>,
    by_path: HashMap<&'a str, usize>,
}

impl<'a> Resolver<'a> {
    fn new(files: &'a [PyFile], scip: Option<&'a ScipIndex>) -> Self {
        let by_path = files.iter().enumerate().map(|(i, f)| (f.path.as_str(), i)).collect();
        Self { files, scip, by_path }
    }

    pub fn unit_id(&self, fi: usize, ui: usize) -> String {
        let f = &self.files[fi];
        let u = &f.units[ui];
        format!("{}:{}:{}", if u.is_class { "class" } else { "fn" }, f.path, u.qualname)
    }

    /// Id of a unit, or of the module for module-level code.
    pub fn scope_id(&self, fi: usize, scope: Option<usize>) -> String {
        match scope {
            Some(u) => self.unit_id(fi, u),
            None => module_id(&self.files[fi]),
        }
    }

    /// SCIP symbol at a position, if an index covers this file.
    pub fn symbol_at(&self, fi: usize, pos: (u32, u32)) -> Option<&'a str> {
        self.scip?.symbol_at(&self.files[fi].path, pos.0, pos.1)
    }

    fn scip_covers(&self, fi: usize) -> bool {
        self.scip.is_some_and(|s| s.has_document(&self.files[fi].path))
    }

    /// Unit defined by `symbol` in this source tree.
    fn unit_of_symbol(&self, symbol: &str) -> Option<(usize, usize)> {
        // Only method (`f().`) and type (`C#`) descriptors name a unit; a
        // parameter (`f().(x)`) is defined on its function's line too.
        if !(symbol.ends_with("().") || symbol.ends_with('#')) {
            return None;
        }
        let (path, line) = self.scip?.definition(symbol)?;
        let fi = *self.by_path.get(path)?;
        let ui = self.files[fi].units.iter().position(|u| u.name_pos.0 == line)?;
        Some((fi, ui))
    }

    /// Resolves a call site to the unit it calls, with confidence.
    fn resolve_call(&self, fi: usize, c: &python::CallSite) -> Option<(String, f64)> {
        if self.scip_covers(fi) {
            // SCIP is authoritative where it has an occurrence: a symbol from a
            // dependency means the call leaves this tree.
            if let Some(sym) = self.symbol_at(fi, c.name_pos) {
                return self.unit_of_symbol(sym).map(|(f, u)| (self.unit_id(f, u), CONF_RESOLVED));
            }
        }
        let (tf, tu) = match &c.callee {
            Value::Name(n) => self.resolve_global(fi, n)?,
            // `self.method()` inside a class: a sibling method.
            Value::Attr(obj, m) if matches!(obj.as_ref(), Value::Name(s) if s == "self") => {
                let f = &self.files[fi];
                let method = c.scope?;
                let class = f.units[method].parent.filter(|&p| f.units[p].is_class)?;
                let ui = f.units.iter().position(|u| u.parent == Some(class) && &u.name == m)?;
                (fi, ui)
            }
            _ => return None,
        };
        Some((self.unit_id(tf, tu), CONF_SYNTACTIC))
    }

    /// Resolves a name used in file `fi` to a function or class, using SCIP at
    /// `pos` when available, then module scope and imports.
    pub fn resolve_name(&self, fi: usize, name: &str, pos: Option<(u32, u32)>) -> Option<(usize, usize)> {
        if let Some(sym) = pos.and_then(|p| self.symbol_at(fi, p)) {
            if let Some(hit) = self.unit_of_symbol(sym) {
                return Some(hit);
            }
        }
        self.resolve_global(fi, name)
    }

    fn resolve_global(&self, fi: usize, name: &str) -> Option<(usize, usize)> {
        let (tf, tname) = self.origin(fi, name);
        self.files[tf].top_level(&tname).map(|u| (tf, u))
    }

    /// The file and name a module-level name in `fi` comes from, following
    /// `from x import y` into this tree. Names not imported stay in `fi`.
    pub fn origin(&self, fi: usize, name: &str) -> (usize, String) {
        let f = &self.files[fi];
        if let Some(imp) = f.imports.iter().find(|i| i.local == name) {
            if let Some(tf) = self.module_file(fi, &imp.module) {
                return (tf, imp.name.clone());
            }
        }
        (fi, name.to_string())
    }

    fn module_file(&self, fi: usize, module: &str) -> Option<usize> {
        let dots = module.chars().take_while(|&c| c == '.').count();
        let target = if dots > 0 {
            let f = &self.files[fi];
            let current = f.module_name();
            let mut parts: Vec<&str> = current.split('.').collect();
            // A module's package is its name minus the last part; `__init__`
            // files are their own package.
            if !f.path.ends_with("__init__.py") {
                parts.pop();
            }
            for _ in 1..dots {
                parts.pop();
            }
            let rest = &module[dots..];
            if !rest.is_empty() {
                parts.push(rest);
            }
            parts.join(".")
        } else {
            module.to_string()
        };
        let suffix = format!(".{target}");
        self.files.iter().position(|f| {
            let m = f.module_name();
            m == target || m.ends_with(&suffix)
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn syntactic_calls_resolve_within_file_and_through_imports() {
        let a = python::parse(
            "pkg/a.py",
            "from .b import helper\n\ndef main():\n    helper()\n    local()\n\ndef local():\n    pass\n",
        );
        let b = python::parse("pkg/b.py", "def helper():\n    print('x')\n");
        let g = analyze(".", &[a, b], None);
        let calls: Vec<_> = g
            .edges
            .iter()
            .filter(|e| e.kind == EdgeKind::Calls)
            .map(|e| (e.from.as_str(), e.to.as_str(), e.confidence.unwrap()))
            .collect();
        assert_eq!(
            calls,
            [
                ("fn:pkg/a.py:main", "fn:pkg/a.py:local", CONF_SYNTACTIC),
                ("fn:pkg/a.py:main", "fn:pkg/b.py:helper", CONF_SYNTACTIC)
            ]
        );
    }
}
