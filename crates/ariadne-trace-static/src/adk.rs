//! Google ADK (Agent Development Kit) recogniser.
//!
//! Finds, from syntax plus name resolution:
//!
//! - agents: calls to `Agent` / `LlmAgent`, the workflow agents
//!   `SequentialAgent`, `ParallelAgent` and `LoopAgent`, and user classes that
//!   derive from any of them or from `BaseAgent`, with a literal `name=`.
//!   Calls may be assigned, nested inline in `sub_agents=[...]`, or built in a
//!   factory function (whose outermost agent is taken as its return value);
//! - each agent's model (`model="gemini-..."`, `model=LiteLlm(model=...)`, or a
//!   variable holding either), tools (functions, `FunctionTool(f)`,
//!   `LongRunningFunctionTool(f)`, `AgentTool(agent=x)`, tools imported from
//!   `google.adk.tools`, and lists of these) and sub-agents;
//! - apps: the root agent handed to `Runner(agent=...)`, `InMemoryRunner(...)`
//!   or `App(root_agent=...)`, or assigned to `root_agent` (the name
//!   `adk run` / `adk web` load). Each becomes a graph node, since ADK's
//!   `invoke_workflow` span stands for one run of that agent tree.
//!
//! Emitted edges: `DEFINED_IN` (construct to its code unit), `CALLS` (app to
//! root agent, workflow or custom agent to its sub-agents, agent to its model,
//! agent tool to the agent it wraps), `USES_TOOL` (agent and its model to each
//! tool), `MAY_HANDOFF_TO` (LLM agent to the agents `transfer_to_agent` may pick:
//! its sub-agents, plus its parent and peers when the parent is an LLM agent
//! and `disallow_transfer_to_parent` / `_peers` are not set). An LLM agent with
//! hand-off targets also uses ADK's built-in `transfer_to_agent` tool.
//!
//! Only files that import from `google.adk` are read, because `Agent(name=...)`
//! is a common shape in other frameworks too.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

use ariadne_trace_model::{EdgeKind, Language, StaticNode, StaticNodeKind};

use crate::python::{arg, Arg, Value};
use crate::{Builder, Resolver, CONF_REFERENCE, CONF_RESOLVED};

pub const FRAMEWORK: &str = "google-adk";
/// Framework of tools served by an MCP server in the tree.
pub const MCP_FRAMEWORK: &str = "mcp";
/// ADK's built-in hand-off tool, added to LLM agents that can transfer.
pub const TRANSFER_TOOL: &str = "transfer_to_agent";

const ADK_MODULE: &str = "google.adk";
const LLM_AGENTS: &[&str] = &["Agent", "LlmAgent"];
const WORKFLOW_AGENTS: &[&str] = &["SequentialAgent", "ParallelAgent", "LoopAgent"];
const BASE_AGENT: &str = "BaseAgent";
const FUNCTION_TOOLS: &[&str] = &["FunctionTool", "LongRunningFunctionTool"];
const AGENT_TOOL: &str = "AgentTool";
const RUNNERS: &[&str] = &["Runner", "InMemoryRunner"];
const REMOTE_AGENT: &str = "RemoteA2aAgent";
const GRAPH: &str = "Workflow";
const TO_A2A: &str = "to_a2a";
const MCP_TOOLSETS: &[&str] = &["McpToolset", "MCPToolset"];
/// MCP server classes: the official SDK's (`MCPServer`, `FastMCP` before
/// v2) and the standalone `fastmcp` package's.
const MCP_SERVERS: &[&str] = &["MCPServer", "FastMCP"];
/// Workflow node wrappers that take a function and an optional `name=`.
const NODE_WRAPPERS: &[&str] = &["node", "FunctionNode"];
const START: &str = "START";
const APP: &str = "App";
/// Variable name `adk run` and `adk web` load as the app's root agent.
const ROOT_VAR: &str = "root_agent";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum AgentKind {
    /// An LLM agent: calls a model, may use tools and hand off.
    Llm,
    /// Sequential, parallel or loop agent: runs its sub-agents in code.
    Workflow,
    /// A user `BaseAgent` subclass: runs its sub-agents in code.
    Custom,
    /// A `RemoteA2aAgent`: an agent served elsewhere, called over A2A.
    Remote,
    /// An ADK 2 graph `Workflow`. A graph node, not an agent node.
    Graph,
}

struct Decl<'a> {
    file: usize,
    scope: Option<usize>,
    line: u32,
    name: String,
    kind: AgentKind,
    args: &'a [Arg],
}

pub fn recognise(r: &Resolver, b: &mut Builder) {
    let files: Vec<usize> = (0..r.files.len()).filter(|&fi| imports_adk(r, fi)).collect();
    if files.is_empty() {
        return;
    }
    let classes = agent_classes(r);
    let mut cx = Cx { r, classes, factories: HashMap::new(), graphs: HashSet::new(), mcp: mcp_servers(r) };

    // Every agent constructor call with a literal name.
    let mut decls: Vec<Decl> = Vec::new();
    for &fi in &files {
        for c in &r.files[fi].calls {
            let Some(kind) = cx.agent_kind(fi, &c.callee) else { continue };
            let Some(name) = arg(&c.args, usize::MAX, "name").and_then(Value::as_str) else { continue };
            decls.push(Decl {
                file: fi,
                scope: c.scope,
                line: c.line,
                name: name.to_string(),
                kind,
                args: &c.args,
            });
        }
    }
    let kinds: HashMap<&str, AgentKind> = decls.iter().map(|d| (d.name.as_str(), d.kind)).collect();
    cx.factories = factories(&cx, &decls);

    // Graphs first, so their nodes carry the `Workflow(...)` location.
    let graphs: HashSet<String> =
        decls.iter().filter(|d| d.kind == AgentKind::Graph).map(|d| d.name.clone()).collect();
    cx.graphs = graphs;
    for d in decls.iter().filter(|d| d.kind == AgentKind::Graph) {
        workflow(&cx, d, b);
    }
    for d in decls.iter().filter(|d| d.kind != AgentKind::Graph) {
        let id = agent_id(&d.name);
        let scope = r.scope_id(d.file, d.scope);
        b.node(construct(&id, StaticNodeKind::Agent, &d.name, &r.files[d.file].path, d.line, Some(&scope)));
        b.edge(EdgeKind::DefinedIn, &id, &scope, CONF_RESOLVED);
    }

    // Parent of each agent, from `sub_agents` lists.
    let mut children: BTreeMap<&str, Vec<String>> = BTreeMap::new();
    let mut parent: HashMap<String, &Decl> = HashMap::new();
    for d in &decls {
        let subs =
            arg(d.args, usize::MAX, "sub_agents").map(|v| cx.agents_in(d.file, v, 0)).unwrap_or_default();
        for s in &subs {
            parent.entry(s.clone()).or_insert(d);
        }
        children.entry(d.name.as_str()).or_default().extend(subs);
    }

    let mut transfer_users: Vec<(&Decl, Option<String>)> = Vec::new();
    for d in decls.iter().filter(|d| d.kind != AgentKind::Graph) {
        let id = agent_id(&d.name);
        let subs = &children[d.name.as_str()];
        let model = (d.kind == AgentKind::Llm)
            .then(|| arg(d.args, usize::MAX, "model"))
            .flatten()
            .and_then(|v| cx.model(d.file, v, 0))
            .map(|name| {
                let mid = format!("model:{name}");
                let module = r.scope_id(d.file, None);
                b.node(construct(
                    &mid,
                    StaticNodeKind::Model,
                    &name,
                    &r.files[d.file].path,
                    d.line,
                    Some(&module),
                ));
                b.edge(EdgeKind::DefinedIn, &mid, &module, CONF_RESOLVED);
                b.edge(EdgeKind::Calls, &id, &mid, CONF_RESOLVED);
                mid
            });

        if let Some(v) = arg(d.args, usize::MAX, "tools") {
            for tool in cx.tools_in(d.file, v, d.line, b, 0) {
                b.edge(EdgeKind::UsesTool, &id, &tool, CONF_RESOLVED);
                if let Some(m) = &model {
                    b.edge(EdgeKind::UsesTool, m, &tool, CONF_RESOLVED);
                }
            }
        }

        match d.kind {
            AgentKind::Workflow | AgentKind::Custom => {
                for s in subs {
                    b.edge(EdgeKind::Calls, &id, &cx.ref_id(s), CONF_RESOLVED);
                }
            }
            AgentKind::Remote | AgentKind::Graph => {}
            AgentKind::Llm => {
                let mut targets: BTreeSet<&str> = subs.iter().map(String::as_str).collect();
                if let Some(p) = parent.get(&d.name).filter(|p| p.kind == AgentKind::Llm) {
                    if !flag(d.args, "disallow_transfer_to_parent") {
                        targets.insert(&p.name);
                    }
                    if !flag(d.args, "disallow_transfer_to_peers") {
                        targets.extend(children[p.name.as_str()].iter().map(String::as_str));
                    }
                }
                targets.remove(d.name.as_str());
                for t in &targets {
                    if kinds.get(t).is_some_and(|k| *k != AgentKind::Graph) {
                        b.edge(EdgeKind::MayHandoffTo, &id, &agent_id(t), CONF_RESOLVED);
                    }
                }
                if !targets.is_empty() {
                    transfer_users.push((d, model));
                }
            }
        }
    }

    if let Some((first, _)) = transfer_users.first() {
        let tid = format!("tool:{TRANSFER_TOOL}");
        let module = r.scope_id(first.file, None);
        b.node(construct(
            &tid,
            StaticNodeKind::Tool,
            TRANSFER_TOOL,
            &r.files[first.file].path,
            first.line,
            None,
        ));
        b.edge(EdgeKind::DefinedIn, &tid, &module, CONF_RESOLVED);
        for (d, model) in &transfer_users {
            b.edge(EdgeKind::UsesTool, &agent_id(&d.name), &tid, CONF_RESOLVED);
            if let Some(m) = model {
                b.edge(EdgeKind::UsesTool, m, &tid, CONF_RESOLVED);
            }
        }
    }

    apps(&cx, &files, &decls, b);
}

struct Cx<'a> {
    r: &'a Resolver<'a>,
    /// User classes deriving from an ADK agent class.
    classes: HashMap<String, AgentKind>,
    /// Functions that build and return one agent tree: `(file, unit)` to the
    /// name of its outermost agent.
    factories: HashMap<(usize, usize), String>,
    /// Names of ADK 2 `Workflow` graphs.
    graphs: HashSet<String>,
    /// MCP servers in this tree, by file.
    mcp: HashMap<usize, Vec<(String, usize, usize)>>,
}

impl Cx<'_> {
    /// The ADK name a callee in file `fi` refers to: `LlmAgent` for `LlmAgent`,
    /// an alias of it, `agents.LlmAgent` or `google.adk.agents.LlmAgent`.
    fn adk_name(&self, fi: usize, callee: &Value) -> Option<String> {
        let f = &self.r.files[fi];
        match callee {
            Value::Name(n) => {
                let imp = f.imports.iter().find(|i| &i.local == n)?;
                is_adk_module(&imp.module).then(|| imp.name.clone())
            }
            Value::Attr(obj, attr) => {
                let d = obj.dotted()?;
                let adk = is_adk_module(&d)
                    || f.imports
                        .iter()
                        .any(|i| i.local == d && is_adk_module(&format!("{}.{}", i.module, i.name)));
                adk.then(|| attr.clone())
            }
            _ => None,
        }
    }

    /// Static id for an agent tree member: `graph:` for a workflow graph,
    /// `agent:` otherwise.
    fn ref_id(&self, name: &str) -> String {
        if self.graphs.contains(name) {
            format!("graph:{name}")
        } else {
            agent_id(name)
        }
    }

    fn agent_kind(&self, fi: usize, callee: &Value) -> Option<AgentKind> {
        if let Some(n) = self.adk_name(fi, callee) {
            return builtin_kind(&n);
        }
        let Value::Name(n) = callee else { return None };
        let (_, class) = self.r.origin(fi, n);
        self.classes.get(&class).copied()
    }

    /// Agent names referred to by `v`: an agent call, a variable holding one,
    /// or a list of these.
    fn agents_in(&self, fi: usize, v: &Value, depth: u8) -> Vec<String> {
        match v {
            Value::List(items) => items.iter().flat_map(|i| self.agents_in(fi, i, depth)).collect(),
            Value::Call(callee, args) if self.agent_kind(fi, callee).is_some() => {
                arg(args, usize::MAX, "name")
                    .and_then(Value::as_str)
                    .map(str::to_string)
                    .into_iter()
                    .collect()
            }
            // A call to a factory function in this tree.
            Value::Call(callee, _) => match callee.as_ref() {
                Value::Name(n) => self
                    .r
                    .resolve_name(fi, n, None)
                    .and_then(|key| self.factories.get(&key))
                    .cloned()
                    .into_iter()
                    .collect(),
                _ => Vec::new(),
            },
            Value::Name(n) if depth < 4 => {
                let (tf, tname) = self.r.origin(fi, n);
                self.var(tf, &tname).map(|a| self.agents_in(tf, a, depth + 1)).unwrap_or_default()
            }
            _ => Vec::new(),
        }
    }

    /// Value last assigned to `name` in file `fi`, at module level first.
    fn var(&self, fi: usize, name: &str) -> Option<&Value> {
        let f = &self.r.files[fi];
        f.module_assign(name).or_else(|| f.assigns.iter().rev().find(|a| a.target == name)).map(|a| &a.value)
    }

    /// Model name for a `model=` value.
    fn model(&self, fi: usize, v: &Value, depth: u8) -> Option<String> {
        match v {
            Value::Str(s) => Some(s.clone()),
            Value::Call(callee, args) => ["model", "model_name", "model_id"]
                .iter()
                .find_map(|k| args.iter().find(|a| a.keyword.as_deref() == Some(*k)))
                .map(|a| &a.value)
                .or_else(|| arg(args, 0, "model"))
                .and_then(Value::as_str)
                .or_else(|| callee.last_name())
                .map(str::to_string),
            Value::Name(n) if depth < 4 => {
                let (tf, tname) = self.r.origin(fi, n);
                self.var(tf, &tname).and_then(|a| self.model(tf, a, depth + 1))
            }
            _ => None,
        }
    }

    /// Tool ids for a `tools=` value, adding tool nodes as they are found.
    fn tools_in(&self, fi: usize, v: &Value, line: u32, b: &mut Builder, depth: u8) -> Vec<String> {
        let r = self.r;
        match v {
            Value::List(items) => items.iter().flat_map(|i| self.tools_in(fi, i, line, b, depth)).collect(),
            Value::Call(callee, args) => match callee.last_name() {
                Some(n) if FUNCTION_TOOLS.contains(&n) => match arg(args, 0, "func") {
                    Some(Value::Name(f)) => self.function_tool(fi, f, b).into_iter().collect(),
                    _ => Vec::new(),
                },
                Some(n) if MCP_TOOLSETS.contains(&n) => self.mcp_tools(fi, args, b),
                Some(AGENT_TOOL) => {
                    let Some(agent) = arg(args, 0, "agent").and_then(|a| self.agents_in(fi, a, 0).pop())
                    else {
                        return Vec::new();
                    };
                    let tid = format!("tool:{agent}");
                    let module = r.scope_id(fi, None);
                    b.node(construct(&tid, StaticNodeKind::Tool, &agent, &r.files[fi].path, line, None));
                    b.edge(EdgeKind::DefinedIn, &tid, &module, CONF_RESOLVED);
                    b.edge(EdgeKind::Calls, &tid, &self.ref_id(&agent), CONF_RESOLVED);
                    vec![tid]
                }
                _ => Vec::new(),
            },
            Value::Name(n) => {
                if let Some(t) = self.function_tool(fi, n, b) {
                    return vec![t];
                }
                let (tf, tname) = r.origin(fi, n);
                if let Some(val) = self.var(tf, &tname).filter(|_| depth < 4) {
                    return self.tools_in(tf, val, line, b, depth + 1);
                }
                // A tool ADK ships, such as `exit_loop` or `load_memory`:
                // a function tool named after the function.
                let imp = r.files[fi].imports.iter().find(|i| &i.local == n);
                match imp {
                    Some(i)
                        if is_adk_module(&i.module)
                            && i.name.chars().all(|c| c.is_ascii_lowercase() || c == '_') =>
                    {
                        let tid = format!("tool:{}", i.name);
                        let module = r.scope_id(fi, None);
                        b.node(construct(&tid, StaticNodeKind::Tool, &i.name, &r.files[fi].path, line, None));
                        b.edge(EdgeKind::DefinedIn, &tid, &module, CONF_RESOLVED);
                        vec![tid]
                    }
                    _ => Vec::new(),
                }
            }
            _ => Vec::new(),
        }
    }

    /// Tools an `McpToolset(...)` exposes, when its stdio command runs an MCP
    /// server in this tree: a `path/to/server.py` argument, or `-m module`.
    /// `tool_filter=[...]` and `tool_name_prefix=` apply as in ADK.
    fn mcp_tools(&self, fi: usize, args: &[Arg], b: &mut Builder) -> Vec<String> {
        let r = self.r;
        let mut strs = Vec::new();
        for a in args.iter().filter(|a| a.keyword.as_deref() != Some("tool_filter")) {
            strs_in_resolved(self, fi, &a.value, &mut strs, 0);
        }
        let server = strs.iter().enumerate().find_map(|(i, s)| {
            let by_path = |want: &str| {
                let want = want.replace('\\', "/");
                self.mcp.keys().copied().find(|&sf| {
                    let p = &r.files[sf].path;
                    want == *p || want.ends_with(&format!("/{p}")) || p.ends_with(&format!("/{want}")) || {
                        let base = p.rsplit('/').next().unwrap_or(p);
                        want == base || want.ends_with(&format!("/{base}"))
                    }
                })
            };
            if s.ends_with(".py") {
                by_path(s)
            } else if *s == "-m" {
                let module = strs.get(i + 1)?;
                self.mcp.keys().copied().find(|&sf| {
                    let m = r.files[sf].module_name();
                    m == *module || m.ends_with(&format!(".{module}"))
                })
            } else {
                None
            }
        });
        let Some(server) = server else { return Vec::new() };
        let filter: Option<Vec<&str>> = match arg(args, usize::MAX, "tool_filter") {
            Some(Value::List(items)) => Some(items.iter().filter_map(Value::as_str).collect()),
            _ => None,
        };
        let prefix = arg(args, usize::MAX, "tool_name_prefix").and_then(Value::as_str);
        self.mcp[&server]
            .iter()
            .filter(|(name, ..)| filter.as_ref().is_none_or(|f| f.contains(&name.as_str())))
            .map(|(name, tf, tu)| {
                let name = match prefix {
                    Some(p) => format!("{p}_{name}"),
                    None => name.clone(),
                };
                let u = &r.files[*tf].units[*tu];
                let tid = format!("tool:{name}");
                let fn_id = r.unit_id(*tf, *tu);
                b.node(StaticNode {
                    id: tid.clone(),
                    kind: StaticNodeKind::Tool,
                    name,
                    file: r.files[*tf].path.clone(),
                    line_start: u.line_start,
                    line_end: u.line_end,
                    language: Language::Python,
                    code_unit: Some(fn_id.clone()),
                    framework: Some(MCP_FRAMEWORK.into()),
                });
                b.edge(EdgeKind::DefinedIn, &tid, &fn_id, CONF_RESOLVED);
                tid
            })
            .collect()
    }

    /// Members of a workflow chain element: one node, a tuple (fan-out), or
    /// every target of a routing map.
    fn flatten_nodes(&self, fi: usize, v: &Value, line: u32) -> Vec<NodeRef> {
        match v {
            Value::List(items) => items.iter().flat_map(|i| self.flatten_nodes(fi, i, line)).collect(),
            Value::Dict(pairs) => pairs.iter().flat_map(|(_, t)| self.flatten_nodes(fi, t, line)).collect(),
            other => self.node_ref(fi, other, line, 0).into_iter().collect(),
        }
    }

    /// The workflow node `v` stands for: `START`, an agent or workflow, a
    /// function (named by `@node(name=...)` when set), or `node(f, name=...)`.
    fn node_ref(&self, fi: usize, v: &Value, line: u32, depth: u8) -> Option<NodeRef> {
        let r = self.r;
        let start = |fi| NodeRef { name: "__start__".into(), code_unit: None, file: fi, lines: (line, line) };
        match v {
            Value::Str(s) if s == START => return Some(start(fi)),
            Value::Name(n) | Value::Attr(_, n) if n == START => return Some(start(fi)),
            _ => {}
        }
        if let Some(name) = self.agents_in(fi, v, 0).pop() {
            return Some(NodeRef {
                code_unit: Some(self.ref_id(&name)),
                name,
                file: fi,
                lines: (line, line),
            });
        }
        match v {
            Value::Call(callee, args) if callee.last_name().is_some_and(|n| NODE_WRAPPERS.contains(&n)) => {
                let mut n = self.node_ref(fi, arg(args, 0, "func")?, line, depth + 1)?;
                if let Some(name) = arg(args, usize::MAX, "name").and_then(Value::as_str) {
                    n.name = name.to_string();
                }
                Some(n)
            }
            Value::Name(n) => {
                if let Some((tf, tu)) =
                    r.resolve_name(fi, n, None).filter(|(tf, tu)| !r.files[*tf].units[*tu].is_class)
                {
                    let u = &r.files[tf].units[tu];
                    let name = u
                        .decorators
                        .iter()
                        .find_map(|d| match d {
                            Value::Call(c, a) if c.last_name() == Some("node") => {
                                arg(a, usize::MAX, "name").and_then(Value::as_str)
                            }
                            _ => None,
                        })
                        .unwrap_or(&u.name);
                    return Some(NodeRef {
                        name: name.to_string(),
                        code_unit: Some(r.unit_id(tf, tu)),
                        file: tf,
                        lines: (u.line_start, u.line_end),
                    });
                }
                let (tf, tname) = r.origin(fi, n);
                let val = self.var(tf, &tname).filter(|_| depth < 4)?;
                self.node_ref(tf, val, line, depth + 1)
            }
            _ => None,
        }
    }

    /// A function in this tree used as a tool: ADK names it after the function.
    fn function_tool(&self, fi: usize, name: &str, b: &mut Builder) -> Option<String> {
        let r = self.r;
        let (tf, tu) = r.resolve_name(fi, name, None)?;
        let u = &r.files[tf].units[tu];
        if u.is_class {
            return None;
        }
        let tid = format!("tool:{}", u.name);
        let fn_id = r.unit_id(tf, tu);
        b.node(StaticNode {
            id: tid.clone(),
            kind: StaticNodeKind::Tool,
            name: u.name.clone(),
            file: r.files[tf].path.clone(),
            line_start: u.line_start,
            line_end: u.line_end,
            language: Language::Python,
            code_unit: Some(fn_id.clone()),
            framework: Some(FRAMEWORK.into()),
        });
        b.edge(EdgeKind::DefinedIn, &tid, &fn_id, CONF_RESOLVED);
        Some(tid)
    }
}

fn builtin_kind(name: &str) -> Option<AgentKind> {
    if LLM_AGENTS.contains(&name) {
        Some(AgentKind::Llm)
    } else if WORKFLOW_AGENTS.contains(&name) {
        Some(AgentKind::Workflow)
    } else if name == REMOTE_AGENT {
        Some(AgentKind::Remote)
    } else if name == GRAPH {
        Some(AgentKind::Graph)
    } else {
        None
    }
}

fn is_adk_module(m: &str) -> bool {
    m == ADK_MODULE || m.starts_with("google.adk.")
}

fn imports_adk(r: &Resolver, fi: usize) -> bool {
    r.files[fi].imports.iter().any(|i| is_adk_module(&i.module))
}

/// User classes deriving (directly or through other user classes) from an
/// ADK agent class, with the kind they inherit. Bases are matched by their
/// last name, which is enough inside files that import ADK.
fn agent_classes(r: &Resolver) -> HashMap<String, AgentKind> {
    let mut out: HashMap<String, AgentKind> = HashMap::new();
    loop {
        let mut changed = false;
        for (fi, f) in r.files.iter().enumerate() {
            if !imports_adk(r, fi) {
                continue;
            }
            for u in f.units.iter().filter(|u| u.is_class) {
                if out.contains_key(&u.name) {
                    continue;
                }
                let kind = u.bases.iter().filter_map(Value::last_name).find_map(|b| {
                    builtin_kind(b)
                        .or_else(|| (b == BASE_AGENT).then_some(AgentKind::Custom))
                        .or_else(|| out.get(b).copied())
                });
                if let Some(k) = kind {
                    out.insert(u.name.clone(), k);
                    changed = true;
                }
            }
        }
        if !changed {
            return out;
        }
    }
}

/// Functions whose agent calls form one tree: the outermost agent (built in
/// the function and not a sub-agent of another agent built there) is taken to
/// be what the function returns.
fn factories(cx: &Cx, decls: &[Decl]) -> HashMap<(usize, usize), String> {
    let mut by_fn: BTreeMap<(usize, usize), Vec<&Decl>> = BTreeMap::new();
    for d in decls {
        if let Some(u) = d.scope {
            by_fn.entry((d.file, u)).or_default().push(d);
        }
    }
    by_fn
        .into_iter()
        .filter_map(|(key, ds)| {
            let nested: BTreeSet<String> = ds
                .iter()
                .filter_map(|d| arg(d.args, usize::MAX, "sub_agents"))
                .flat_map(|v| cx.agents_in(key.0, v, 0))
                .collect();
            let mut outer = ds.iter().filter(|d| !nested.contains(&d.name));
            match (outer.next(), outer.next()) {
                (Some(one), None) => Some((key, one.name.clone())),
                _ => None,
            }
        })
        .collect()
}

/// Graph nodes for apps: the root agent of each runner, `App` or A2A server
/// (`to_a2a`), and the agent assigned to `root_agent`. A root that is itself a
/// `Workflow` already has its graph node. Remote agents whose agent-card URL
/// names the port of an A2A server in this tree call that server's app.
fn apps(cx: &Cx, files: &[usize], decls: &[Decl], b: &mut Builder) {
    let r = cx.r;
    let mut roots: BTreeMap<String, (usize, u32)> = BTreeMap::new();
    let mut served: BTreeMap<String, String> = BTreeMap::new();
    for &fi in files {
        let f = &r.files[fi];
        for c in &f.calls {
            let n = cx.adk_name(fi, &c.callee);
            let root = match n.as_deref() {
                Some(n) if RUNNERS.contains(&n) => arg(&c.args, usize::MAX, "agent").or_else(|| {
                    // `Runner(app=App(...))` is handled by the `App` call itself.
                    (n == "InMemoryRunner").then(|| arg(&c.args, 0, "agent")).flatten()
                }),
                Some(APP) => arg(&c.args, usize::MAX, "root_agent"),
                Some(TO_A2A) => arg(&c.args, 0, "agent"),
                _ => None,
            };
            let names = root.map(|v| cx.agents_in(fi, v, 0)).unwrap_or_default();
            if n.as_deref() == Some(TO_A2A) {
                let port_arg = arg(&c.args, usize::MAX, "port").map(|v| match v {
                    Value::Name(n) => {
                        let (tf, tname) = r.origin(fi, n);
                        cx.var(tf, &tname).unwrap_or(v)
                    }
                    other => other,
                });
                let port = match port_arg {
                    Some(Value::Num(p)) => p.clone(),
                    // ADK's default.
                    None => "8000".to_string(),
                    _ => String::new(),
                };
                if let (false, Some(name)) = (port.is_empty(), names.first()) {
                    served.insert(port, name.clone());
                }
            }
            for name in names {
                roots.entry(name).or_insert((fi, c.line));
            }
        }
        for a in f.assigns.iter().filter(|a| a.scope.is_none() && a.target == ROOT_VAR) {
            for name in cx.agents_in(fi, &a.value, 0) {
                roots.entry(name).or_insert((fi, a.line));
            }
        }
    }
    for (name, (fi, line)) in &roots {
        let gid = format!("graph:{name}");
        let module = r.scope_id(*fi, None);
        b.node(construct(&gid, StaticNodeKind::Graph, name, &r.files[*fi].path, *line, Some(&module)));
        b.edge(EdgeKind::DefinedIn, &gid, &module, CONF_RESOLVED);
        if !cx.graphs.contains(name) {
            b.edge(EdgeKind::Calls, &gid, &agent_id(name), CONF_RESOLVED);
        }
    }
    for d in decls.iter().filter(|d| d.kind == AgentKind::Remote) {
        let Some(url) = arg(d.args, usize::MAX, "agent_card").and_then(Value::as_str) else { continue };
        if let Some(target) = url_port(url).and_then(|p| served.get(&p)) {
            b.edge(EdgeKind::Calls, &agent_id(&d.name), &format!("graph:{target}"), CONF_REFERENCE);
        }
    }
}

/// Port of an `http(s)://host:port/...` URL, or the scheme's default.
fn url_port(url: &str) -> Option<String> {
    let (scheme, rest) = url.split_once("://")?;
    let authority = rest.split(['/', '?', '#']).next()?;
    match authority.rsplit_once(':') {
        Some((_, port)) if !port.is_empty() && port.chars().all(|c| c.is_ascii_digit()) => {
            Some(port.to_string())
        }
        _ => Some(if scheme == "https" { "443" } else { "80" }.to_string()),
    }
}

/// A node reference in a `Workflow` edge: its name in the graph and the code
/// that implements it.
struct NodeRef {
    name: String,
    /// `agent:`, `graph:` or `fn:` id; `None` for `START`.
    code_unit: Option<String>,
    file: usize,
    lines: (u32, u32),
}

/// An ADK 2 graph `Workflow(name=..., edges=[...])`: a graph node, a graph
/// node per member (function nodes, agents, nested workflows, `START`) and a
/// `MAY_ROUTE_TO` edge for each edge, routed or not.
///
/// Edge items are chains `(a, b, c)`, where an element may be a tuple
/// (fan-out) or a routing map `{"route": node}`, or explicit
/// `Edge(from_node=..., to_node=..., route=...)` calls.
fn workflow(cx: &Cx, d: &Decl, b: &mut Builder) {
    let r = cx.r;
    let gid = format!("graph:{}", d.name);
    let scope = r.scope_id(d.file, d.scope);
    b.node(construct(&gid, StaticNodeKind::Graph, &d.name, &r.files[d.file].path, d.line, Some(&scope)));
    b.edge(EdgeKind::DefinedIn, &gid, &scope, CONF_RESOLVED);

    let add = |b: &mut Builder, n: &NodeRef| -> String {
        let id = format!("node:{}/{}", d.name, n.name);
        b.node(StaticNode {
            id: id.clone(),
            kind: StaticNodeKind::GraphNode,
            name: n.name.clone(),
            file: r.files[n.file].path.clone(),
            line_start: n.lines.0,
            line_end: n.lines.1,
            language: Language::Python,
            code_unit: n.code_unit.clone(),
            framework: Some(FRAMEWORK.into()),
        });
        b.edge(EdgeKind::DefinedIn, &id, n.code_unit.as_deref().unwrap_or(&gid), CONF_RESOLVED);
        id
    };
    let link = |b: &mut Builder, from: &[NodeRef], to: &[NodeRef]| {
        for f in from {
            let fid = add(b, f);
            for t in to {
                let tid = add(b, t);
                b.edge(EdgeKind::MayRouteTo, &fid, &tid, CONF_RESOLVED);
            }
        }
    };

    let Some(Value::List(items)) = arg(d.args, usize::MAX, "edges") else { return };
    for item in items {
        match item {
            Value::List(chain) => {
                for pair in chain.windows(2) {
                    let from = cx.flatten_nodes(d.file, &pair[0], d.line);
                    let to = cx.flatten_nodes(d.file, &pair[1], d.line);
                    link(b, &from, &to);
                }
            }
            Value::Call(callee, args) if callee.last_name() == Some("Edge") => {
                let from = arg(args, 0, "from_node")
                    .map(|v| cx.flatten_nodes(d.file, v, d.line))
                    .unwrap_or_default();
                let to =
                    arg(args, 1, "to_node").map(|v| cx.flatten_nodes(d.file, v, d.line)).unwrap_or_default();
                link(b, &from, &to);
            }
            _ => {}
        }
    }
}

/// MCP servers defined in this tree: server file to its tools, as
/// `(registered name, function file, function unit)`. A tool is a function
/// under `@server.tool()` / `@server.tool`, where `server` is assigned an
/// `MCPServer(...)` or `FastMCP(...)`; `name=` overrides the function name.
fn mcp_servers(r: &Resolver) -> HashMap<usize, Vec<(String, usize, usize)>> {
    let mut out: HashMap<usize, Vec<(String, usize, usize)>> = HashMap::new();
    for (fi, f) in r.files.iter().enumerate() {
        let servers: HashSet<&str> = f
            .assigns
            .iter()
            .filter(|a| a.scope.is_none())
            .filter(|a| matches!(&a.value, Value::Call(c, _) if c.last_name().is_some_and(|n| MCP_SERVERS.contains(&n))))
            .map(|a| a.target.as_str())
            .collect();
        if servers.is_empty() {
            continue;
        }
        for (ui, u) in f.units.iter().enumerate().filter(|(_, u)| !u.is_class) {
            for dec in &u.decorators {
                let (target, args) = match dec {
                    Value::Call(c, args) => (c.as_ref(), args.as_slice()),
                    other => (other, &[][..]),
                };
                let Value::Attr(obj, m) = target else { continue };
                if m != "tool" || !matches!(obj.as_ref(), Value::Name(n) if servers.contains(n.as_str())) {
                    continue;
                }
                let name = arg(args, usize::MAX, "name").and_then(Value::as_str).unwrap_or(&u.name);
                out.entry(fi).or_default().push((name.to_string(), fi, ui));
            }
        }
    }
    out
}

/// String literals inside a value, following variables (`args=[SERVER]`).
fn strs_in_resolved<'v>(cx: &'v Cx, fi: usize, v: &'v Value, out: &mut Vec<&'v str>, depth: u8) {
    match v {
        Value::Name(n) if depth < 4 => {
            let (tf, tname) = cx.r.origin(fi, n);
            if let Some(val) = cx.var(tf, &tname) {
                strs_in_resolved(cx, tf, val, out, depth + 1);
            }
        }
        Value::List(items) => items.iter().for_each(|i| strs_in_resolved(cx, fi, i, out, depth)),
        Value::Call(c, args) => {
            strings_in(c, out);
            args.iter().for_each(|a| strs_in_resolved(cx, fi, &a.value, out, depth));
        }
        other => strings_in(other, out),
    }
}

/// Every string literal inside a value, in order.
fn strings_in<'v>(v: &'v Value, out: &mut Vec<&'v str>) {
    match v {
        Value::Str(s) => out.push(s),
        Value::List(items) => items.iter().for_each(|i| strings_in(i, out)),
        Value::Dict(pairs) => pairs.iter().for_each(|(k, x)| {
            strings_in(k, out);
            strings_in(x, out);
        }),
        Value::Call(c, args) => {
            strings_in(c, out);
            args.iter().for_each(|a| strings_in(&a.value, out));
        }
        Value::Attr(o, _) => strings_in(o, out),
        _ => {}
    }
}

fn agent_id(name: &str) -> String {
    format!("agent:{name}")
}

/// Whether keyword `kw` is passed as the literal `True`.
fn flag(args: &[Arg], kw: &str) -> bool {
    matches!(args.iter().find(|a| a.keyword.as_deref() == Some(kw)).map(|a| &a.value), Some(Value::Name(n)) if n == "True")
}

fn construct(
    id: &str,
    kind: StaticNodeKind,
    name: &str,
    file: &str,
    line: u32,
    code_unit: Option<&str>,
) -> StaticNode {
    StaticNode {
        id: id.to_string(),
        kind,
        name: name.to_string(),
        file: file.to_string(),
        line_start: line,
        line_end: line,
        language: Language::Python,
        code_unit: code_unit.map(str::to_string),
        framework: Some(FRAMEWORK.into()),
    }
}

#[cfg(test)]
mod tests {
    use crate::{analyze, python};
    use ariadne_trace_model::{EdgeKind, StaticGraph, StaticNodeKind};

    const TOOLS: &str = r#"
def lookup(q: str) -> str:
    return q
"#;

    const SRC: &str = r#"
from google.adk.agents import Agent, LlmAgent as Llm, LoopAgent, BaseAgent
from google.adk import agents
from google.adk.models.lite_llm import LiteLlm
from google.adk.tools import FunctionTool, exit_loop
from google.adk.tools.agent_tool import AgentTool
from google.adk.runners import Runner
from .tools import lookup

FAST = "gemini-flash"

def shout(text: str) -> str:
    return text.upper()

class Checker(BaseAgent):
    async def _run_async_impl(self, ctx):
        yield

class StrictChecker(Checker):
    pass

critic = Llm(name="critic", model=LiteLlm(model="openai/gpt-x"), tools=[exit_loop])

def make_refiner():
    return LoopAgent(name="refiner", sub_agents=[
        critic,
        agents.LlmAgent(name="fixer", model=FAST, tools=[FunctionTool(func=shout)]),
    ])

billing = Agent(name="billing", model=FAST, tools=[lookup], disallow_transfer_to_peers=True)
support = Agent(name="support", model=FAST, disallow_transfer_to_parent=True)
gate = StrictChecker(name="gate", sub_agents=[make_refiner()])

helpdesk = Agent(
    name="helpdesk",
    model="gemini-pro",
    sub_agents=[billing, support],
    tools=[AgentTool(agent=gate)],
)

runner = Runner(agent=helpdesk, app_name="desk", session_service=None)
"#;

    /// Same constructor shapes without an ADK import: not ADK.
    const OTHER: &str = r#"
from agents import Agent
triage = Agent(name="triage", tools=[])
"#;

    fn graph() -> StaticGraph {
        let files = [
            python::parse("app/tools.py", TOOLS),
            python::parse("app/agent.py", SRC),
            python::parse("other.py", OTHER),
        ];
        analyze(".", &files, None)
    }

    fn edges(g: &StaticGraph, k: EdgeKind) -> Vec<String> {
        let mut v: Vec<_> = g
            .edges
            .iter()
            .filter(|e| e.kind == k && !e.from.starts_with("fn:") && !e.from.starts_with("module:"))
            .map(|e| format!("{} -> {}", e.from, e.to))
            .collect();
        v.sort();
        v
    }

    #[test]
    fn recognises_agents_tools_models_and_apps() {
        let g = graph();
        let ids = |k| g.nodes.iter().filter(|n| n.kind == k).map(|n| n.id.as_str()).collect::<Vec<_>>();
        assert_eq!(
            ids(StaticNodeKind::Agent),
            [
                "agent:billing",
                "agent:critic",
                "agent:fixer",
                "agent:gate",
                "agent:helpdesk",
                "agent:refiner",
                "agent:support"
            ]
        );
        assert_eq!(ids(StaticNodeKind::Graph), ["graph:helpdesk"]);
        assert_eq!(
            ids(StaticNodeKind::Model),
            ["model:gemini-flash", "model:gemini-pro", "model:openai/gpt-x"]
        );
        assert_eq!(
            ids(StaticNodeKind::Tool),
            ["tool:exit_loop", "tool:gate", "tool:lookup", "tool:shout", "tool:transfer_to_agent"]
        );
        // A tool defined in another module links to its function there.
        assert_eq!(g.node("tool:lookup").unwrap().code_unit.as_deref(), Some("fn:app/tools.py:lookup"));
        // An agent built in a factory function is defined in that function.
        assert_eq!(
            g.node("agent:refiner").unwrap().code_unit.as_deref(),
            Some("fn:app/agent.py:make_refiner")
        );
    }

    #[test]
    fn workflow_and_custom_agents_call_their_sub_agents() {
        let g = graph();
        assert_eq!(
            edges(&g, EdgeKind::Calls),
            [
                "agent:billing -> model:gemini-flash",
                "agent:critic -> model:openai/gpt-x",
                "agent:fixer -> model:gemini-flash",
                "agent:gate -> agent:refiner",
                "agent:helpdesk -> model:gemini-pro",
                "agent:refiner -> agent:critic",
                "agent:refiner -> agent:fixer",
                "agent:support -> model:gemini-flash",
                "graph:helpdesk -> agent:helpdesk",
                "tool:gate -> agent:gate",
            ]
        );
    }

    #[test]
    fn llm_agents_hand_off_to_sub_agents_parent_and_peers_unless_disallowed() {
        let g = graph();
        // billing may return to its parent but not reach peers; support may
        // reach peers but not its parent. Under the loop agent, critic and
        // fixer cannot transfer at all: their parent is not an LLM agent.
        assert_eq!(
            edges(&g, EdgeKind::MayHandoffTo),
            [
                "agent:billing -> agent:helpdesk",
                "agent:helpdesk -> agent:billing",
                "agent:helpdesk -> agent:support",
                "agent:support -> agent:billing",
            ]
        );
        let uses = edges(&g, EdgeKind::UsesTool);
        for a in ["billing", "helpdesk", "support"] {
            assert!(uses.contains(&format!("agent:{a} -> tool:transfer_to_agent")), "{a}");
        }
        assert!(!uses.iter().any(|e| e.starts_with("agent:critic -> tool:transfer")));
    }

    #[test]
    fn agents_and_their_models_use_their_tools() {
        let uses = edges(&graph(), EdgeKind::UsesTool);
        for e in [
            "agent:billing -> tool:lookup",
            "model:gemini-flash -> tool:lookup",
            "agent:fixer -> tool:shout",
            "agent:critic -> tool:exit_loop",
            "agent:helpdesk -> tool:gate",
            "model:gemini-pro -> tool:gate",
        ] {
            assert!(uses.contains(&e.to_string()), "{e}: {uses:?}");
        }
    }

    #[test]
    fn files_without_an_adk_import_are_ignored() {
        let g = graph();
        assert!(g.node("agent:triage").is_none());
    }

    // ADK 2: a graph Workflow, an MCP server and toolset, and A2A.
    const SERVER: &str = r#"
from mcp.server.fastmcp import FastMCP

mcp = FastMCP("kb")

@mcp.tool()
def search(q: str) -> str:
    return q

@mcp.tool(name="fetch_page")
def fetch(url: str) -> str:
    return url

@mcp.tool()
def admin_reset() -> str:
    return "ok"
"#;

    const REMOTE: &str = r#"
from google.adk.agents import Agent
from google.adk.a2a.utils.agent_to_a2a import to_a2a

PORT = 9100
reviewer = Agent(name="reviewer", model="gemini-flash")
app = to_a2a(reviewer, port=PORT)
"#;

    const FLOW: &str = r#"
import sys
from google.adk import Agent, Workflow, Edge
from google.adk.workflow import node, START
from google.adk.agents.remote_a2a_agent import RemoteA2aAgent
from google.adk.tools.mcp_tool import McpToolset, StdioConnectionParams
from mcp import StdioServerParameters

ARGS = ["-m", "app2.server"]
kb = McpToolset(
    connection_params=StdioConnectionParams(
        server_params=StdioServerParameters(command=sys.executable, args=ARGS)
    ),
    tool_filter=["search", "fetch_page"],
    tool_name_prefix="kb",
)

def triage(node_input):
    return node_input

@node(name="refuse")
def say_no(node_input):
    return "no"

def tidy(node_input):
    return node_input

drafter = Agent(name="drafter", model="gemini-pro", tools=[kb])
review = RemoteA2aAgent(name="review", agent_card="http://localhost:9100/.well-known/agent-card.json")
polisher = Agent(name="polisher", model="gemini-flash")

root_agent = Workflow(
    name="pipeline",
    edges=[
        (START, triage, {"draft": drafter, "refuse": say_no}),
        (drafter, (review, node(tidy, name="cleanup"))),
        Edge(from_node=review, to_node=polisher),
    ],
)
"#;

    fn graph2() -> StaticGraph {
        let files = [
            python::parse("app2/server.py", SERVER),
            python::parse("app2/remote.py", REMOTE),
            python::parse("app2/flow.py", FLOW),
        ];
        analyze(".", &files, None)
    }

    #[test]
    fn workflow_members_and_routes_become_graph_nodes_and_edges() {
        let g = graph2();
        assert_eq!(g.node("graph:pipeline").unwrap().kind, StaticNodeKind::Graph);
        assert!(g.node("agent:pipeline").is_none(), "a workflow is a graph, not an agent");
        let unit = |m: &str| g.node(&format!("node:pipeline/{m}")).unwrap().code_unit.clone();
        assert_eq!(unit("__start__"), None);
        assert_eq!(unit("triage").as_deref(), Some("fn:app2/flow.py:triage"));
        // `@node(name=...)` and `node(f, name=...)` rename the node.
        assert_eq!(unit("refuse").as_deref(), Some("fn:app2/flow.py:say_no"));
        assert_eq!(unit("cleanup").as_deref(), Some("fn:app2/flow.py:tidy"));
        assert_eq!(unit("drafter").as_deref(), Some("agent:drafter"));
        assert_eq!(unit("review").as_deref(), Some("agent:review"));
        let routes: Vec<_> = edges(&g, EdgeKind::MayRouteTo)
            .into_iter()
            .filter_map(|e| e.strip_prefix("node:pipeline/").map(|e| e.replace("node:pipeline/", "")))
            .collect();
        assert_eq!(
            routes,
            [
                "__start__ -> triage",
                "drafter -> cleanup",
                "drafter -> review",
                "review -> polisher",
                "triage -> drafter",
                "triage -> refuse",
            ]
        );
    }

    #[test]
    fn mcp_toolsets_resolve_filtered_prefixed_tools_to_server_functions() {
        let g = graph2();
        let tool = |id: &str| g.node(id).unwrap_or_else(|| panic!("no {id}"));
        assert_eq!(tool("tool:kb_search").code_unit.as_deref(), Some("fn:app2/server.py:search"));
        // `name=` on the decorator sets the registered name.
        assert_eq!(tool("tool:kb_fetch_page").code_unit.as_deref(), Some("fn:app2/server.py:fetch"));
        assert_eq!(tool("tool:kb_search").framework.as_deref(), Some(super::MCP_FRAMEWORK));
        assert!(g.node("tool:kb_admin_reset").is_none(), "filtered out");
        let uses = edges(&g, EdgeKind::UsesTool);
        for e in ["agent:drafter -> tool:kb_search", "model:gemini-pro -> tool:kb_fetch_page"] {
            assert!(uses.contains(&e.to_string()), "{e}: {uses:?}");
        }
    }

    #[test]
    fn a_remote_agent_calls_the_agent_served_on_its_card_port() {
        let g = graph2();
        assert_eq!(g.node("graph:reviewer").unwrap().kind, StaticNodeKind::Graph);
        let calls = edges(&g, EdgeKind::Calls);
        assert!(calls.contains(&"agent:review -> graph:reviewer".to_string()), "{calls:?}");
        assert!(calls.contains(&"graph:reviewer -> agent:reviewer".to_string()), "{calls:?}");
        // The workflow root is a graph already: no agent to call.
        assert!(!calls.iter().any(|e| e.starts_with("graph:pipeline -> agent:")), "{calls:?}");
    }

    #[test]
    fn mcp_server_decorators_are_not_langchain_tools() {
        let g = graph2();
        assert!(g.nodes.iter().all(|n| n.framework.as_deref() != Some("langgraph")));
    }
}
