//! LangGraph / LangChain recogniser.
//!
//! Finds, from syntax plus name resolution:
//!
//! - tools: functions under `@tool` / `@tool("name")`, and
//!   `StructuredTool.from_function(func=f, name=...)` assignments;
//! - model clients: assignments of a chat-model constructor (`ChatOpenAI(model=...)`,
//!   `init_chat_model("...")`, or any class deriving from `BaseChatModel`),
//!   through `.bind_tools(...)` and similar chained calls;
//! - graphs: `StateGraph(...)` assignments, with `add_node`, `add_edge`,
//!   `add_conditional_edges`, `set_entry_point` and `set_finish_point` calls on
//!   them, and `ToolNode([...])` nodes.
//!
//! Emitted edges: `DEFINED_IN` (construct to its code unit), `MAY_ROUTE_TO`
//! (graph node to graph node, router to graph node), `CALLS` (graph node to its
//! router, function to the model client it references), `USES_TOOL` (tool
//! node or tool-bound model to tool).

use std::collections::{BTreeSet, HashMap};

use ariadne_trace_model::{EdgeKind, Language, StaticNode, StaticNodeKind};

use crate::python::{arg, Value};
use crate::{Builder, Resolver, CONF_REFERENCE, CONF_RESOLVED};

const FRAMEWORK: &str = "langgraph";
/// Name LangGraph gives a compiled graph when `compile(name=...)` is not set,
/// which is also the name of its root span.
pub const DEFAULT_GRAPH_NAME: &str = "LangGraph";
pub const START: &str = "__start__";
pub const END: &str = "__end__";
/// Confidence of a route target read from a router's `return "x"` literals
/// rather than an explicit path map.
const CONF_ROUTER_RETURN: f64 = 0.8;

/// Model constructors recognised without looking at class hierarchies.
fn is_model_ctor(name: &str, user_models: &BTreeSet<String>) -> bool {
    name == "init_chat_model"
        || user_models.contains(name)
        || (name.starts_with("Chat") && name.chars().nth(4).is_some_and(|c| c.is_ascii_uppercase()))
        || name.ends_with("ChatModel")
}

pub fn recognise(r: &Resolver, b: &mut Builder) {
    let tools = tools(r, b);
    let models = models(r, b, &tools);
    model_refs(r, b, &models);
    graphs(r, b, &tools);
}

/// `(file, variable)` to tool id.
type ToolVars = HashMap<(usize, String), String>;

fn tools(r: &Resolver, b: &mut Builder) -> ToolVars {
    let mut out = ToolVars::new();
    for (fi, f) in r.files.iter().enumerate() {
        for (ui, u) in f.units.iter().enumerate() {
            if u.is_class {
                continue;
            }
            let Some(dec) = u.decorators.iter().find(|d| decorator_name(d) == Some("tool")) else { continue };
            let name = match dec {
                Value::Call(_, args) => arg(args, 0, "name").and_then(Value::as_str).map(str::to_string),
                _ => None,
            }
            .unwrap_or_else(|| u.name.clone());
            let fn_id = r.unit_id(fi, ui);
            add_tool(b, &name, &f.path, u.line_start, u.line_end, &fn_id);
            if u.parent.is_none() {
                out.insert((fi, u.name.clone()), format!("tool:{name}"));
            }
        }
        // `x = StructuredTool.from_function(func=f, name="...")`, `Tool(name=..., func=f)`.
        for a in f.assigns.iter().filter(|a| a.scope.is_none()) {
            let Value::Call(callee, args) = &a.value else { continue };
            if !matches!(callee.last_name(), Some("from_function" | "Tool" | "StructuredTool")) {
                continue;
            }
            let Some(Value::Name(func)) = arg(args, 0, "func") else { continue };
            let name = arg(args, usize::MAX, "name").and_then(Value::as_str).unwrap_or(func).to_string();
            let Some((tf, tu)) = r.resolve_name(fi, func, None) else { continue };
            let unit = &r.files[tf].units[tu];
            add_tool(b, &name, &r.files[tf].path, unit.line_start, unit.line_end, &r.unit_id(tf, tu));
            out.insert((fi, a.target.clone()), format!("tool:{name}"));
        }
    }
    out
}

fn add_tool(b: &mut Builder, name: &str, file: &str, start: u32, end: u32, fn_id: &str) {
    let id = format!("tool:{name}");
    b.node(StaticNode {
        id: id.clone(),
        kind: StaticNodeKind::Tool,
        name: name.to_string(),
        file: file.to_string(),
        line_start: start,
        line_end: end,
        language: Language::Python,
        code_unit: Some(fn_id.to_string()),
        framework: Some("langchain".into()),
    });
    b.edge(EdgeKind::DefinedIn, &id, fn_id, CONF_RESOLVED);
}

/// Name of a decorator written as a bare name, `@tool` or `@tool("x")`.
/// Attribute decorators such as an MCP server's `@server.tool()` are not
/// LangChain tools.
fn decorator_name(d: &Value) -> Option<&str> {
    match d {
        Value::Call(callee, _) => match callee.as_ref() {
            Value::Name(n) => Some(n),
            _ => None,
        },
        Value::Name(n) => Some(n),
        _ => None,
    }
}

/// Tool ids named by `v`: a tool variable, a list of them, or a variable
/// holding such a list.
fn tools_in(r: &Resolver, tools: &ToolVars, fi: usize, v: &Value, depth: u8) -> Vec<String> {
    match v {
        Value::List(items) => items.iter().flat_map(|i| tools_in(r, tools, fi, i, depth)).collect(),
        Value::Name(n) => {
            let key = r.origin(fi, n);
            if let Some(t) = tools.get(&key) {
                return vec![t.clone()];
            }
            match r.files[key.0].module_assign(&key.1) {
                Some(a) if depth < 4 => tools_in(r, tools, key.0, &a.value, depth + 1),
                _ => Vec::new(),
            }
        }
        _ => Vec::new(),
    }
}

/// `(file, variable)` to model id, plus the assignment's target position.
type ModelVars = HashMap<(usize, String), (String, (u32, u32))>;

fn models(r: &Resolver, b: &mut Builder, tools: &ToolVars) -> ModelVars {
    // Classes that derive from a chat model base, e.g. a scripted test model.
    let user_models: BTreeSet<String> = r
        .files
        .iter()
        .flat_map(|f| f.units.iter())
        .filter(|u| {
            u.is_class
                && u.bases
                    .iter()
                    .any(|b| b.last_name().is_some_and(|n| n.ends_with("ChatModel") || n == "BaseLLM"))
        })
        .map(|u| u.name.clone())
        .collect();

    let mut out = ModelVars::new();
    for (fi, f) in r.files.iter().enumerate() {
        for a in f.assigns.iter().filter(|a| a.scope.is_none()) {
            // Peel chained calls: `Ctor(...).bind_tools([...]).with_retry()`.
            let mut v = &a.value;
            let mut bound: Vec<String> = Vec::new();
            let ctor = loop {
                let Value::Call(callee, args) = v else { break None };
                match callee.as_ref() {
                    Value::Attr(inner, method) if matches!(inner.as_ref(), Value::Call(..)) => {
                        if method == "bind_tools" {
                            if let Some(t) = arg(args, 0, "tools") {
                                bound.extend(tools_in(r, tools, fi, t, 0));
                            }
                        }
                        v = inner;
                    }
                    c => break c.last_name().map(|n| (n, args)),
                }
            };
            let Some((ctor, args)) = ctor else { continue };
            if !is_model_ctor(ctor, &user_models) {
                continue;
            }
            let name = ["model", "model_name", "model_id"]
                .iter()
                .find_map(|k| args.iter().find(|x| x.keyword.as_deref() == Some(*k)))
                .map(|x| &x.value)
                .or_else(|| (ctor == "init_chat_model").then(|| arg(args, 0, "model")).flatten())
                .and_then(Value::as_str)
                .unwrap_or(ctor)
                .to_string();
            let id = format!("model:{name}");
            let module = r.scope_id(fi, None);
            b.node(StaticNode {
                id: id.clone(),
                kind: StaticNodeKind::Model,
                name,
                file: f.path.clone(),
                line_start: a.line,
                line_end: a.line,
                language: Language::Python,
                code_unit: Some(module.clone()),
                framework: Some("langchain".into()),
            });
            b.edge(EdgeKind::DefinedIn, &id, &module, CONF_RESOLVED);
            for t in bound {
                b.edge(EdgeKind::UsesTool, &id, &t, CONF_RESOLVED);
            }
            out.insert((fi, a.target.clone()), (id, a.pos));
        }
    }
    out
}

/// `CALLS` from each function to the model clients it references.
fn model_refs(r: &Resolver, b: &mut Builder, models: &ModelVars) {
    for (fi, f) in r.files.iter().enumerate() {
        for rf in &f.refs {
            let key = r.origin(fi, &rf.name);
            let Some((model, def_pos)) = models.get(&key) else { continue };
            // SCIP confirms the reference is the module variable, not a local
            // that shadows it.
            let conf = match (r.symbol_at(fi, rf.pos), r.symbol_at(key.0, *def_pos)) {
                (Some(a), Some(d)) if a == d => CONF_RESOLVED,
                (Some(_), Some(_)) => continue,
                _ => CONF_REFERENCE,
            };
            b.edge(EdgeKind::Calls, &r.unit_id(fi, rf.scope), model, conf);
        }
    }
}

struct GraphCtx<'a> {
    key: String,
    file: usize,
    scope: Option<usize>,
    var: &'a str,
    /// Local aliases of `START` / `END`.
    start: Vec<String>,
    end: Vec<String>,
}

impl GraphCtx<'_> {
    fn graph_id(&self) -> String {
        format!("graph:{}", self.key)
    }

    fn node_id(&self, name: &str) -> String {
        format!("node:{}/{name}", self.key)
    }

    /// A node reference in an edge call: a string, or `START` / `END`.
    fn node_ref(&self, v: &Value) -> Vec<String> {
        match v {
            Value::Str(s) => vec![s.clone()],
            Value::Name(n) | Value::Attr(_, n) if self.start.contains(n) => vec![START.into()],
            Value::Name(n) | Value::Attr(_, n) if self.end.contains(n) => vec![END.into()],
            Value::List(items) => items.iter().flat_map(|i| self.node_ref(i)).collect(),
            _ => Vec::new(),
        }
    }
}

fn graphs(r: &Resolver, b: &mut Builder, tools: &ToolVars) {
    for (fi, f) in r.files.iter().enumerate() {
        let alias = |name: &str| -> Vec<String> {
            let mut v = vec![name.to_string()];
            v.extend(f.imports.iter().filter(|i| i.name == name).map(|i| i.local.clone()));
            v
        };
        for a in &f.assigns {
            let Value::Call(callee, _) = &a.value else { continue };
            if !matches!(callee.last_name(), Some("StateGraph" | "MessageGraph")) {
                continue;
            }
            let key = match a.scope {
                Some(s) => f.units[s].qualname.clone(),
                None => format!("{}.{}", f.module_name(), a.target),
            };
            let g = GraphCtx {
                key,
                file: fi,
                scope: a.scope,
                var: &a.target,
                start: alias("START"),
                end: alias("END"),
            };
            graph(r, b, tools, &g, a.line);
        }
    }
}

fn graph(r: &Resolver, b: &mut Builder, tools: &ToolVars, g: &GraphCtx, line: u32) {
    let f = &r.files[g.file];
    let scope_id = r.scope_id(g.file, g.scope);
    // Calls on the graph variable, in source order.
    let calls: Vec<_> = f
        .calls
        .iter()
        .filter(|c| c.scope == g.scope)
        .filter_map(|c| match &c.callee {
            Value::Attr(obj, m) if matches!(obj.as_ref(), Value::Name(v) if v == g.var) => {
                Some((m.as_str(), c))
            }
            _ => None,
        })
        .collect();

    let name = calls
        .iter()
        .find(|(m, _)| *m == "compile")
        .and_then(|(_, c)| arg(&c.args, usize::MAX, "name"))
        .and_then(Value::as_str)
        .unwrap_or(DEFAULT_GRAPH_NAME)
        .to_string();
    let graph_id = g.graph_id();
    b.node(StaticNode {
        id: graph_id.clone(),
        kind: StaticNodeKind::Graph,
        name,
        file: f.path.clone(),
        line_start: line,
        line_end: line,
        language: Language::Python,
        code_unit: Some(scope_id.clone()),
        framework: Some(FRAMEWORK.into()),
    });
    b.edge(EdgeKind::DefinedIn, &graph_id, &scope_id, CONF_RESOLVED);

    let graph_node = |b: &mut Builder, name: &str, at: (&str, u32, u32), code_unit: Option<String>| {
        let id = g.node_id(name);
        b.node(StaticNode {
            id: id.clone(),
            kind: StaticNodeKind::GraphNode,
            name: name.to_string(),
            file: at.0.to_string(),
            line_start: at.1,
            line_end: at.2,
            language: Language::Python,
            code_unit: code_unit.clone(),
            framework: Some(FRAMEWORK.into()),
        });
        b.edge(EdgeKind::DefinedIn, &id, code_unit.as_deref().unwrap_or(&graph_id), CONF_RESOLVED);
        id
    };

    // Nodes first, so edges and routers can check names.
    let mut names: BTreeSet<String> = BTreeSet::new();
    for (_, c) in calls.iter().filter(|(m, _)| *m == "add_node") {
        let (name, target) = match (arg(&c.args, 0, "node"), arg(&c.args, 1, "action")) {
            (Some(Value::Str(n)), t) => (n.clone(), t),
            // `add_node(fn)`: the node takes the function's name.
            (Some(t @ Value::Name(n)), None) => (n.clone(), Some(t)),
            _ => continue,
        };
        match target {
            Some(Value::Name(fname)) => match r.resolve_name(g.file, fname, None) {
                Some((tf, tu)) => {
                    let u = &r.files[tf].units[tu];
                    graph_node(
                        b,
                        &name,
                        (&r.files[tf].path, u.line_start, u.line_end),
                        Some(r.unit_id(tf, tu)),
                    );
                }
                None => {
                    graph_node(b, &name, (&f.path, c.line, c.line), None);
                }
            },
            Some(Value::Call(ctor, args)) if ctor.last_name() == Some("ToolNode") => {
                let id = graph_node(b, &name, (&f.path, c.line, c.line), None);
                if let Some(t) = arg(args, 0, "tools") {
                    for tool in tools_in(r, tools, g.file, t, 0) {
                        b.edge(EdgeKind::UsesTool, &id, &tool, CONF_RESOLVED);
                    }
                }
            }
            _ => {
                graph_node(b, &name, (&f.path, c.line, c.line), None);
            }
        }
        names.insert(name);
    }

    let mut ends: BTreeSet<&str> = BTreeSet::new();
    let route = |b: &mut Builder, from: &str, to: &str, conf: f64, ends: &mut BTreeSet<&str>| {
        for n in [from, to] {
            if n == START {
                ends.insert(START);
            } else if n == END {
                ends.insert(END);
            }
        }
        b.edge(EdgeKind::MayRouteTo, &g.node_id(from), &g.node_id(to), conf);
    };

    for (m, c) in &calls {
        match *m {
            "add_edge" => {
                let froms = arg(&c.args, 0, "start_key").map(|v| g.node_ref(v)).unwrap_or_default();
                let tos = arg(&c.args, 1, "end_key").map(|v| g.node_ref(v)).unwrap_or_default();
                for a in &froms {
                    for t in &tos {
                        route(b, a, t, CONF_RESOLVED, &mut ends);
                    }
                }
            }
            "set_entry_point" | "set_finish_point" => {
                for n in arg(&c.args, 0, "key").map(|v| g.node_ref(v)).unwrap_or_default() {
                    if *m == "set_entry_point" {
                        route(b, START, &n, CONF_RESOLVED, &mut ends);
                    } else {
                        route(b, &n, END, CONF_RESOLVED, &mut ends);
                    }
                }
            }
            "add_conditional_edges" | "set_conditional_entry_point" => {
                let (sources, path, path_map) = if *m == "add_conditional_edges" {
                    (
                        arg(&c.args, 0, "source").map(|v| g.node_ref(v)).unwrap_or_default(),
                        arg(&c.args, 1, "path"),
                        arg(&c.args, 2, "path_map"),
                    )
                } else {
                    (vec![START.to_string()], arg(&c.args, 0, "path"), arg(&c.args, 1, "path_map"))
                };
                let router = path.and_then(|p| match p {
                    Value::Name(n) => r.resolve_name(g.file, n, None),
                    _ => None,
                });
                let (targets, conf) = match path_map {
                    Some(Value::Dict(pairs)) => {
                        (pairs.iter().flat_map(|(_, v)| g.node_ref(v)).collect(), CONF_RESOLVED)
                    }
                    Some(v @ Value::List(_)) => (g.node_ref(v), CONF_RESOLVED),
                    // No path map: the router's string returns that name a node.
                    _ => (
                        router
                            .map(|(tf, tu)| {
                                r.files[tf]
                                    .returns
                                    .iter()
                                    .filter(|(u, _)| *u == tu)
                                    .map(|(_, s)| s.clone())
                                    .filter(|s| names.contains(s) || s == END)
                                    .collect()
                            })
                            .unwrap_or_default(),
                        CONF_ROUTER_RETURN,
                    ),
                };
                let router_id = router.map(|(tf, tu)| {
                    let u = &r.files[tf].units[tu];
                    let id = format!("router:{}/{}", g.key, u.name);
                    let fn_id = r.unit_id(tf, tu);
                    b.node(StaticNode {
                        id: id.clone(),
                        kind: StaticNodeKind::Router,
                        name: u.name.clone(),
                        file: r.files[tf].path.clone(),
                        line_start: u.line_start,
                        line_end: u.line_end,
                        language: Language::Python,
                        code_unit: Some(fn_id.clone()),
                        framework: Some(FRAMEWORK.into()),
                    });
                    b.edge(EdgeKind::DefinedIn, &id, &fn_id, CONF_RESOLVED);
                    id
                });
                for s in &sources {
                    if let Some(rid) = &router_id {
                        b.edge(EdgeKind::Calls, &g.node_id(s), rid, CONF_RESOLVED);
                    }
                    for t in &targets {
                        route(b, s, t, conf, &mut ends);
                    }
                }
                if let Some(rid) = &router_id {
                    for t in &targets {
                        b.edge(EdgeKind::MayRouteTo, rid, &g.node_id(t), conf);
                        if t == END {
                            ends.insert(END);
                        }
                    }
                }
            }
            _ => {}
        }
    }

    for end in ends {
        graph_node(b, end, (&f.path, line, line), None);
    }
}

#[cfg(test)]
mod tests {
    use crate::{analyze, python};
    use ariadne_trace_model::{EdgeKind, StaticNodeKind};

    const SRC: &str = r#"
from langchain_core.tools import tool
from langgraph.graph import END, START, StateGraph
from langgraph.prebuilt import ToolNode
from langchain_openai import ChatOpenAI

@tool
def search(q: str) -> str:
    return q

@tool("calc")
def calculator(e: str) -> str:
    return e

TOOLS = [search, calculator]
MODEL = ChatOpenAI(model="gpt-x").bind_tools(TOOLS)

def agent(state):
    return {"messages": [MODEL.invoke(state["messages"])]}

def route(state):
    if state["done"]:
        return END
    return "tools" if state["x"] else "review"

def review(state):
    return state

def build():
    g = StateGraph(dict)
    g.add_node("agent", agent)
    g.add_node("tools", ToolNode(TOOLS))
    g.add_node(review)
    g.add_edge(START, "agent")
    g.add_conditional_edges("agent", route)
    g.add_edge(["tools", "review"], "agent")
    return g.compile(name="research")
"#;

    #[test]
    fn recognises_graph_tools_models_and_routes() {
        let g = analyze(".", &[python::parse("app.py", SRC)], None);
        let kinds = |k| g.nodes.iter().filter(|n| n.kind == k).map(|n| n.id.as_str()).collect::<Vec<_>>();
        assert_eq!(kinds(StaticNodeKind::Tool), ["tool:calc", "tool:search"]);
        assert_eq!(kinds(StaticNodeKind::Model), ["model:gpt-x"]);
        assert_eq!(kinds(StaticNodeKind::Graph), ["graph:build"]);
        assert_eq!(g.node("graph:build").unwrap().name, "research");
        assert_eq!(
            kinds(StaticNodeKind::GraphNode),
            ["node:build/__start__", "node:build/agent", "node:build/review", "node:build/tools"]
        );
        assert_eq!(kinds(StaticNodeKind::Router), ["router:build/route"]);
        assert_eq!(g.node("node:build/agent").unwrap().code_unit.as_deref(), Some("fn:app.py:agent"));

        let edges = |k| {
            let mut v: Vec<_> =
                g.edges.iter().filter(|e| e.kind == k).map(|e| format!("{} -> {}", e.from, e.to)).collect();
            v.sort();
            v
        };
        assert_eq!(
            edges(EdgeKind::MayRouteTo),
            [
                "node:build/__start__ -> node:build/agent",
                "node:build/agent -> node:build/review",
                "node:build/agent -> node:build/tools",
                "node:build/review -> node:build/agent",
                "node:build/tools -> node:build/agent",
                "router:build/route -> node:build/review",
                "router:build/route -> node:build/tools",
            ]
        );
        assert_eq!(
            edges(EdgeKind::UsesTool),
            [
                "model:gpt-x -> tool:calc",
                "model:gpt-x -> tool:search",
                "node:build/tools -> tool:calc",
                "node:build/tools -> tool:search",
            ]
        );
        assert!(edges(EdgeKind::Calls).contains(&"fn:app.py:agent -> model:gpt-x".to_string()));
        assert!(edges(EdgeKind::Calls).contains(&"node:build/agent -> router:build/route".to_string()));
    }
}
