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

use std::collections::{BTreeMap, BTreeSet, HashMap};

use ariadne_trace_model::{EdgeKind, Language, StaticNode, StaticNodeKind};

use crate::python::{arg, Arg, Value};
use crate::{Builder, Resolver, CONF_RESOLVED};

pub const FRAMEWORK: &str = "google-adk";
/// ADK's built-in hand-off tool, added to LLM agents that can transfer.
pub const TRANSFER_TOOL: &str = "transfer_to_agent";

const ADK_MODULE: &str = "google.adk";
const LLM_AGENTS: &[&str] = &["Agent", "LlmAgent"];
const WORKFLOW_AGENTS: &[&str] = &["SequentialAgent", "ParallelAgent", "LoopAgent"];
const BASE_AGENT: &str = "BaseAgent";
const FUNCTION_TOOLS: &[&str] = &["FunctionTool", "LongRunningFunctionTool"];
const AGENT_TOOL: &str = "AgentTool";
const RUNNERS: &[&str] = &["Runner", "InMemoryRunner"];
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
    let mut cx = Cx { r, classes, factories: HashMap::new() };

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

    for d in &decls {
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
    for d in &decls {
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
                    b.edge(EdgeKind::Calls, &id, &agent_id(s), CONF_RESOLVED);
                }
            }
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
                    if kinds.contains_key(t) {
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

    apps(&cx, &files, b);
}

struct Cx<'a> {
    r: &'a Resolver<'a>,
    /// User classes deriving from an ADK agent class.
    classes: HashMap<String, AgentKind>,
    /// Functions that build and return one agent tree: `(file, unit)` to the
    /// name of its outermost agent.
    factories: HashMap<(usize, usize), String>,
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
                Some(AGENT_TOOL) => {
                    let Some(agent) = arg(args, 0, "agent").and_then(|a| self.agents_in(fi, a, 0).pop())
                    else {
                        return Vec::new();
                    };
                    let tid = format!("tool:{agent}");
                    let module = r.scope_id(fi, None);
                    b.node(construct(&tid, StaticNodeKind::Tool, &agent, &r.files[fi].path, line, None));
                    b.edge(EdgeKind::DefinedIn, &tid, &module, CONF_RESOLVED);
                    b.edge(EdgeKind::Calls, &tid, &agent_id(&agent), CONF_RESOLVED);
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

/// Graph nodes for apps: the root agent of each runner or `App`, and the
/// agent assigned to `root_agent`.
fn apps(cx: &Cx, files: &[usize], b: &mut Builder) {
    let r = cx.r;
    let mut roots: BTreeMap<String, (usize, u32)> = BTreeMap::new();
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
                _ => None,
            };
            for name in root.map(|v| cx.agents_in(fi, v, 0)).unwrap_or_default() {
                roots.entry(name).or_insert((fi, c.line));
            }
        }
        for a in f.assigns.iter().filter(|a| a.scope.is_none() && a.target == ROOT_VAR) {
            for name in cx.agents_in(fi, &a.value, 0) {
                roots.entry(name).or_insert((fi, a.line));
            }
        }
    }
    for (name, (fi, line)) in roots {
        let gid = format!("graph:{name}");
        let module = r.scope_id(fi, None);
        b.node(construct(&gid, StaticNodeKind::Graph, &name, &r.files[fi].path, line, Some(&module)));
        b.edge(EdgeKind::DefinedIn, &gid, &module, CONF_RESOLVED);
        b.edge(EdgeKind::Calls, &gid, &agent_id(&name), CONF_RESOLVED);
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
}
