//! Syntax-level facts from one Python file, read with tree-sitter.
//!
//! This pass does no name resolution beyond the file: it records code units,
//! call sites, module and function assignments, identifier references,
//! return-statement string literals and `from x import y` names. The SCIP pass
//! and the framework recognisers resolve them afterwards.

use tree_sitter::{Node, Parser};

/// A function or class definition.
#[derive(Debug, Clone)]
pub struct Unit {
    pub qualname: String,
    pub name: String,
    pub is_class: bool,
    /// 1-based, including decorators (matches Python's `inspect.getsourcelines`).
    pub line_start: u32,
    pub line_end: u32,
    /// 0-based position of the name identifier, for SCIP lookups.
    pub name_pos: (u32, u32),
    pub decorators: Vec<Value>,
    /// Base classes, for class definitions.
    pub bases: Vec<Value>,
    /// Enclosing unit.
    pub parent: Option<usize>,
}

/// A syntactic expression, reduced to what recognisers need.
#[derive(Debug, Clone, PartialEq)]
pub enum Value {
    Str(String),
    /// An integer or float literal, as written.
    Num(String),
    Name(String),
    Attr(Box<Value>, String),
    Call(Box<Value>, Vec<Arg>),
    List(Vec<Value>),
    Dict(Vec<(Value, Value)>),
    Other,
}

impl Value {
    /// Dotted text of a name or attribute chain, e.g. `g.add_node`.
    pub fn dotted(&self) -> Option<String> {
        match self {
            Value::Name(n) => Some(n.clone()),
            Value::Attr(obj, attr) => Some(format!("{}.{attr}", obj.dotted()?)),
            _ => None,
        }
    }

    /// Last segment of a name or attribute chain.
    pub fn last_name(&self) -> Option<&str> {
        match self {
            Value::Name(n) => Some(n),
            Value::Attr(_, a) => Some(a),
            _ => None,
        }
    }

    pub fn as_str(&self) -> Option<&str> {
        match self {
            Value::Str(s) => Some(s),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct Arg {
    pub keyword: Option<String>,
    pub value: Value,
}

/// Positional argument `i`, or the keyword argument `kw`.
pub fn arg<'a>(args: &'a [Arg], i: usize, kw: &str) -> Option<&'a Value> {
    args.iter()
        .find(|a| a.keyword.as_deref() == Some(kw))
        .or_else(|| args.iter().filter(|a| a.keyword.is_none()).nth(i))
        .map(|a| &a.value)
}

#[derive(Debug, Clone)]
pub struct CallSite {
    /// Enclosing unit; `None` at module level.
    pub scope: Option<usize>,
    pub callee: Value,
    pub args: Vec<Arg>,
    /// 0-based position of the callee's last identifier.
    pub name_pos: (u32, u32),
    pub line: u32,
}

#[derive(Debug, Clone)]
pub struct Assign {
    pub scope: Option<usize>,
    pub target: String,
    pub value: Value,
    pub line: u32,
    /// 0-based position of the target identifier.
    pub pos: (u32, u32),
}

#[derive(Debug, Clone)]
pub struct NameRef {
    pub scope: usize,
    pub name: String,
    pub pos: (u32, u32),
}

#[derive(Debug, Clone)]
pub struct Import {
    /// Name bound in this file.
    pub local: String,
    /// Dotted module it comes from (relative imports keep their dots).
    pub module: String,
    /// Imported name in that module.
    pub name: String,
}

/// Everything the static pass reads from one file.
#[derive(Debug, Clone, Default)]
pub struct PyFile {
    /// Path relative to the source root, `/`-separated.
    pub path: String,
    pub line_count: u32,
    pub units: Vec<Unit>,
    pub calls: Vec<CallSite>,
    pub assigns: Vec<Assign>,
    pub refs: Vec<NameRef>,
    /// String literals returned by each unit: `(unit, literal)`.
    pub returns: Vec<(usize, String)>,
    pub imports: Vec<Import>,
}

impl PyFile {
    /// Innermost unit whose line range contains `line` (1-based).
    pub fn unit_at(&self, line: u32) -> Option<usize> {
        self.units
            .iter()
            .enumerate()
            .filter(|(_, u)| u.line_start <= line && line <= u.line_end)
            .max_by_key(|(_, u)| u.line_start)
            .map(|(i, _)| i)
    }

    /// Module-level function or class named `name`.
    pub fn top_level(&self, name: &str) -> Option<usize> {
        self.units.iter().position(|u| u.parent.is_none() && u.name == name)
    }

    /// Last module-level assignment to `name`.
    pub fn module_assign(&self, name: &str) -> Option<&Assign> {
        self.assigns.iter().rev().find(|a| a.scope.is_none() && a.target == name)
    }

    /// Dotted module name of this file, e.g. `reference_agent.agent`.
    pub fn module_name(&self) -> String {
        let p = self.path.strip_suffix(".py").unwrap_or(&self.path);
        let p = p.strip_suffix("/__init__").unwrap_or(p);
        p.replace('/', ".")
    }
}

/// Parses `source` and collects its facts.
pub fn parse(path: &str, source: &str) -> PyFile {
    let mut parser = Parser::new();
    parser.set_language(&tree_sitter_python::LANGUAGE.into()).expect("python grammar matches tree-sitter");
    let mut file =
        PyFile { path: path.to_string(), line_count: source.lines().count() as u32, ..Default::default() };
    if let Some(tree) = parser.parse(source, None) {
        let mut w = Walker { src: source.as_bytes(), file: &mut file };
        w.walk(tree.root_node(), None, None);
    }
    file
}

struct Walker<'a> {
    src: &'a [u8],
    file: &'a mut PyFile,
}

fn pos(n: Node) -> (u32, u32) {
    let p = n.start_position();
    (p.row as u32, p.column as u32)
}

impl Walker<'_> {
    fn text(&self, n: Node) -> String {
        n.utf8_text(self.src).unwrap_or_default().to_string()
    }

    /// `outer` is the node whose lines the unit spans (the decorated
    /// definition when there are decorators).
    fn walk(&mut self, node: Node, scope: Option<usize>, outer: Option<Node>) {
        match node.kind() {
            "decorated_definition" => {
                if let Some(def) = node.child_by_field_name("definition") {
                    self.walk(def, scope, Some(node));
                }
                return;
            }
            "function_definition" | "class_definition" => {
                let span = outer.unwrap_or(node);
                let decorators = outer
                    .map(|o| {
                        let mut c = o.walk();
                        o.children(&mut c)
                            .filter(|d| d.kind() == "decorator")
                            .filter_map(|d| d.named_child(0))
                            .map(|e| self.value(e))
                            .collect()
                    })
                    .unwrap_or_default();
                // Decorator expressions are calls too (`@tool("x")`).
                if let Some(o) = outer {
                    let mut c = o.walk();
                    for d in o.children(&mut c).filter(|d| d.kind() == "decorator") {
                        self.walk(d, scope, None);
                    }
                }
                let name_node = node.child_by_field_name("name");
                let name = name_node.map(|n| self.text(n)).unwrap_or_default();
                let qualname = match scope {
                    Some(s) => format!("{}.{name}", self.file.units[s].qualname),
                    None => name.clone(),
                };
                let is_class = node.kind() == "class_definition";
                let bases = if is_class {
                    node.child_by_field_name("superclasses")
                        .map(|sc| {
                            let mut c = sc.walk();
                            sc.named_children(&mut c).map(|b| self.value(b)).collect()
                        })
                        .unwrap_or_default()
                } else {
                    Vec::new()
                };
                self.file.units.push(Unit {
                    qualname,
                    name,
                    is_class,
                    line_start: span.start_position().row as u32 + 1,
                    line_end: span.end_position().row as u32 + 1,
                    name_pos: name_node.map(pos).unwrap_or_else(|| pos(node)),
                    decorators,
                    bases,
                    parent: scope,
                });
                let idx = self.file.units.len() - 1;
                if let Some(params) = node.child_by_field_name("parameters") {
                    self.walk(params, Some(idx), None);
                }
                if let Some(body) = node.child_by_field_name("body") {
                    self.walk(body, Some(idx), None);
                }
                return;
            }
            "call" => {
                if let Some(f) = node.child_by_field_name("function") {
                    let callee = self.value(f);
                    let name_node =
                        if f.kind() == "attribute" { f.child_by_field_name("attribute") } else { Some(f) };
                    let args =
                        node.child_by_field_name("arguments").map(|a| self.args(a)).unwrap_or_default();
                    self.file.calls.push(CallSite {
                        scope,
                        callee,
                        args,
                        name_pos: pos(name_node.unwrap_or(f)),
                        line: node.start_position().row as u32 + 1,
                    });
                }
            }
            "assignment" => {
                if let (Some(l), Some(r)) =
                    (node.child_by_field_name("left"), node.child_by_field_name("right"))
                {
                    if l.kind() == "identifier" {
                        let value = self.value(r);
                        self.file.assigns.push(Assign {
                            scope,
                            target: self.text(l),
                            value,
                            line: node.start_position().row as u32 + 1,
                            pos: pos(l),
                        });
                    }
                }
            }
            "return_statement" => {
                if let Some(s) = scope {
                    let mut lits = Vec::new();
                    self.strings(node, &mut lits);
                    self.file.returns.extend(lits.into_iter().map(|l| (s, l)));
                }
            }
            "import_from_statement" => {
                self.import_from(node);
                return;
            }
            "identifier" => {
                if let Some(s) = scope {
                    let name = self.text(node);
                    self.file.refs.push(NameRef { scope: s, name, pos: pos(node) });
                }
            }
            _ => {}
        }
        let mut c = node.walk();
        for child in node.children(&mut c) {
            self.walk(child, scope, None);
        }
    }

    fn import_from(&mut self, node: Node) {
        let module = node.child_by_field_name("module_name").map(|m| self.text(m)).unwrap_or_default();
        let mut c = node.walk();
        for n in node.children_by_field_name("name", &mut c) {
            let (name, local) = match n.kind() {
                "aliased_import" => {
                    let name = n.child_by_field_name("name").map(|x| self.text(x)).unwrap_or_default();
                    let alias =
                        n.child_by_field_name("alias").map(|x| self.text(x)).unwrap_or_else(|| name.clone());
                    (name, alias)
                }
                _ => {
                    let t = self.text(n);
                    (t.clone(), t)
                }
            };
            self.file.imports.push(Import { local, module: module.clone(), name });
        }
    }

    fn strings(&self, node: Node, out: &mut Vec<String>) {
        if node.kind() == "string" {
            if let Value::Str(s) = self.value(node) {
                out.push(s);
            }
            return;
        }
        let mut c = node.walk();
        for child in node.named_children(&mut c) {
            self.strings(child, out);
        }
    }

    fn args(&self, node: Node) -> Vec<Arg> {
        let mut c = node.walk();
        node.named_children(&mut c)
            .filter(|a| a.kind() != "comment")
            .map(|a| {
                if a.kind() == "keyword_argument" {
                    Arg {
                        keyword: a.child_by_field_name("name").map(|n| self.text(n)),
                        value: a.child_by_field_name("value").map(|v| self.value(v)).unwrap_or(Value::Other),
                    }
                } else {
                    Arg { keyword: None, value: self.value(a) }
                }
            })
            .collect()
    }

    fn value(&self, node: Node) -> Value {
        match node.kind() {
            "identifier" => Value::Name(self.text(node)),
            "attribute" => {
                match (node.child_by_field_name("object"), node.child_by_field_name("attribute")) {
                    (Some(o), Some(a)) => Value::Attr(Box::new(self.value(o)), self.text(a)),
                    _ => Value::Other,
                }
            }
            "call" => {
                let f = node.child_by_field_name("function").map(|f| self.value(f)).unwrap_or(Value::Other);
                let args = node.child_by_field_name("arguments").map(|a| self.args(a)).unwrap_or_default();
                Value::Call(Box::new(f), args)
            }
            "string" => {
                let mut c = node.walk();
                let mut out = String::new();
                for part in node.named_children(&mut c) {
                    match part.kind() {
                        "string_content" => out.push_str(&self.text(part)),
                        "interpolation" => return Value::Other,
                        _ => {}
                    }
                }
                Value::Str(out)
            }
            "list" | "tuple" => {
                let mut c = node.walk();
                Value::List(node.named_children(&mut c).map(|e| self.value(e)).collect())
            }
            "dictionary" => {
                let mut c = node.walk();
                Value::Dict(
                    node.named_children(&mut c)
                        .filter(|p| p.kind() == "pair")
                        .filter_map(|p| {
                            Some((
                                self.value(p.child_by_field_name("key")?),
                                self.value(p.child_by_field_name("value")?),
                            ))
                        })
                        .collect(),
                )
            }
            // Constants read as names, so `x=True` can be told from `x=False`.
            "true" | "false" | "none" => Value::Name(self.text(node)),
            "integer" | "float" => Value::Num(self.text(node)),
            "parenthesized_expression" => node.named_child(0).map(|n| self.value(n)).unwrap_or(Value::Other),
            _ => Value::Other,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SRC: &str = r#"
from langgraph.graph import StateGraph, START as S

@tool("lookup")
@other
def search(q: str) -> str:
    return helper(q)

def helper(q):
    return "a" if q else "b"

class Planner(Base):
    def run(self):
        return MODEL.invoke([])

MODEL = Chat(model="m1").bind_tools([search])
"#;

    #[test]
    fn collects_units_calls_and_assigns() {
        let f = parse("pkg/mod.py", SRC);
        let names: Vec<_> = f.units.iter().map(|u| u.qualname.as_str()).collect();
        assert_eq!(names, ["search", "helper", "Planner", "Planner.run"]);
        let search = &f.units[0];
        assert_eq!((search.line_start, search.line_end), (4, 7));
        assert_eq!(
            search.decorators[0],
            Value::Call(
                Box::new(Value::Name("tool".into())),
                vec![Arg { keyword: None, value: Value::Str("lookup".into()) }]
            )
        );
        assert!(f.units[2].is_class);
        assert_eq!(f.units[2].bases, [Value::Name("Base".into())]);
        assert_eq!(f.unit_at(14), Some(3));

        let helper_call = f.calls.iter().find(|c| c.callee.dotted().as_deref() == Some("helper")).unwrap();
        assert_eq!(helper_call.scope, Some(0));
        let m = f.module_assign("MODEL").unwrap();
        let Value::Call(callee, _) = &m.value else { panic!() };
        assert_eq!(callee.last_name(), Some("bind_tools"));

        let rets: Vec<_> = f.returns.iter().filter(|(u, _)| *u == 1).map(|(_, s)| s.as_str()).collect();
        assert_eq!(rets, ["a", "b"]);
        assert_eq!(f.imports[1].local, "S");
        assert_eq!(f.imports[1].name, "START");
        assert_eq!(f.module_name(), "pkg.mod");
        assert!(f.refs.iter().any(|r| r.scope == 3 && r.name == "MODEL"));
    }
}
