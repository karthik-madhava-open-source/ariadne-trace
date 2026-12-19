//! Data-flow (`FEEDS`) edges between the steps of one run.
//!
//! A `FEEDS` edge `a -> b` means `b`'s input contains content that `a`
//! produced. Detection runs in the spec's order:
//!
//! 1. **Explicit ids** (confidence 1.0): a model output that requests tool call
//!    `X` feeds the tool step whose call id is `X`; that tool step feeds every
//!    later step whose input carries `X` (the tool result in its context).
//! 2. **Text overlap**: content units a step produced (in its output, not in
//!    its input) found in a later step's input, exactly (0.7 to 0.95 by
//!    length) or by word 5-gram containment (0.5 to 0.9).
//! 3. **Embedding similarity** (optional, [`Embedder`]): only for produced
//!    units nothing else linked, flagged as [`MatchMethod::Embedding`] with
//!    confidence at most 0.5. The causal path ignores these unless asked.
//!
//! Two structural kinds complete the picture: [`MatchMethod::Routing`] (a
//! router step's output names the graph node that ran next, or a hand-off
//! names the agent that ran next) and
//! [`MatchMethod::Containment`] (a container step, such as a graph node or
//! workflow, re-emits content a step inside it produced).

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

use ariadne_trace_model::{Edge, EdgeKind, MatchMethod, RunGraph, Step, StepKind};

use crate::text::Payload;

/// Optional embedding model for the last, low-confidence tier.
pub trait Embedder {
    /// Cosine similarity of two texts in [0, 1].
    fn similarity(&self, a: &str, b: &str) -> f64;
}

#[derive(Clone, Copy)]
pub struct DataflowConfig<'a> {
    /// Shortest content unit (in characters) that can link two steps.
    pub min_unit_len: usize,
    /// Shingle containment needed for a fuzzy text-overlap edge.
    pub min_containment: f64,
    /// Skip substring search in inputs longer than this (bytes); set lookups
    /// and shingles still run.
    pub max_substring_scan: usize,
    pub embedder: Option<&'a dyn Embedder>,
    pub embedding_threshold: f64,
}

impl Default for DataflowConfig<'_> {
    fn default() -> Self {
        Self {
            min_unit_len: 6,
            min_containment: 0.6,
            max_substring_scan: 4 << 20,
            embedder: None,
            embedding_threshold: 0.85,
        }
    }
}

/// Per-run view used by the data-flow pass and the causal path.
pub struct RunIndex<'g> {
    pub run: &'g RunGraph,
    pub pos: HashMap<&'g str, usize>,
    pub parent: HashMap<&'g str, &'g str>,
    pub children: HashMap<&'g str, Vec<&'g str>>,
    pub inputs: Vec<Payload>,
    pub outputs: Vec<Payload>,
}

impl<'g> RunIndex<'g> {
    pub fn new(run: &'g RunGraph, min_unit_len: usize) -> Self {
        let pos = run.steps.iter().enumerate().map(|(i, s)| (s.id.as_str(), i)).collect();
        let mut parent = HashMap::new();
        let mut children: HashMap<&str, Vec<&str>> = HashMap::new();
        for e in run.edges_of(EdgeKind::ParentOf) {
            parent.insert(e.to.as_str(), e.from.as_str());
            children.entry(e.from.as_str()).or_default().push(e.to.as_str());
        }
        let inputs = run.steps.iter().map(|s| Payload::parse(s.input.as_deref(), min_unit_len)).collect();
        let outputs = run.steps.iter().map(|s| Payload::parse(s.output.as_deref(), min_unit_len)).collect();
        Self { run, pos, parent, children, inputs, outputs }
    }

    pub fn step(&self, i: usize) -> &'g Step {
        &self.run.steps[i]
    }

    /// A step with steps inside it (graph node, workflow, agent loop).
    pub fn is_container(&self, id: &str) -> bool {
        self.children.get(id).is_some_and(|c| !c.is_empty())
    }

    pub fn ancestors(&self, id: &str) -> Vec<&'g str> {
        let mut out = Vec::new();
        let mut cur = self.parent.get(id).copied();
        while let Some(p) = cur {
            out.push(p);
            cur = self.parent.get(p).copied();
        }
        out
    }

    pub fn is_ancestor(&self, anc: &str, of: &str) -> bool {
        self.ancestors(of).contains(&anc)
    }

    /// `a` started before `b` did.
    pub fn started_before(&self, a: usize, b: usize) -> bool {
        let (sa, sb) = (self.step(a), self.step(b));
        if sa.start_unix_nano == sb.start_unix_nano {
            return a < b;
        }
        sa.start_unix_nano < sb.start_unix_nano
    }

    /// `a` finished no later than `b` started.
    pub fn before(&self, a: usize, b: usize) -> bool {
        let (sa, sb) = (self.step(a), self.step(b));
        if sa.end_unix_nano == 0 && sb.start_unix_nano == 0 {
            return a < b;
        }
        sa.end_unix_nano <= sb.start_unix_nano && a != b
    }
}

/// Content units each step produced: in its output, not in its input. For a
/// container, units first produced by a step inside it are left out (they
/// become containment edges instead).
pub fn produced_units(ix: &RunIndex) -> (Vec<Vec<String>>, Vec<Edge>) {
    let n = ix.run.steps.len();
    let mut order: Vec<usize> = (0..n).collect();
    order.sort_by_key(|&i| (ix.step(i).end_unix_nano, i));

    let mut producers: HashMap<String, Vec<usize>> = HashMap::new();
    let mut produced = vec![Vec::new(); n];
    let mut containment: BTreeSet<(usize, usize)> = BTreeSet::new();
    for &i in &order {
        let s = ix.step(i);
        for u in &ix.outputs[i].units {
            if ix.inputs[i].contains(u) {
                continue;
            }
            let inner = producers
                .get(u)
                .and_then(|ps| ps.iter().copied().find(|&p| ix.is_ancestor(&s.id, &ix.step(p).id)));
            match inner {
                Some(p) => {
                    containment.insert((p, i));
                }
                None => {
                    produced[i].push(u.clone());
                    producers.entry(u.clone()).or_default().push(i);
                }
            }
        }
    }
    let edges =
        containment.into_iter().map(|(p, c)| feeds(ix, p, c, MatchMethod::Containment, 1.0)).collect();
    (produced, edges)
}

fn feeds(ix: &RunIndex, from: usize, to: usize, method: MatchMethod, confidence: f64) -> Edge {
    Edge {
        kind: EdgeKind::Feeds,
        from: ix.step(from).id.clone(),
        to: ix.step(to).id.clone(),
        method: Some(method),
        confidence: Some((confidence * 1000.0).round() / 1000.0),
    }
}

fn exact_confidence(unit: &str) -> f64 {
    match unit.chars().count() {
        n if n >= 24 => 0.95,
        n if n >= 12 => 0.85,
        _ => 0.7,
    }
}

/// Infers every `FEEDS` edge in `run`. Edges are deduplicated per pair, keeping
/// the strongest method (explicit id, then exact text, then fuzzy text, then
/// embedding); containment and routing edges are kept beside them.
pub fn infer_feeds(run: &RunGraph, cfg: &DataflowConfig) -> Vec<Edge> {
    let ix = RunIndex::new(run, cfg.min_unit_len);
    infer_feeds_indexed(&ix, cfg)
}

pub fn infer_feeds_indexed(ix: &RunIndex, cfg: &DataflowConfig) -> Vec<Edge> {
    let n = ix.run.steps.len();
    let mut best: BTreeMap<(usize, usize), (u8, MatchMethod, f64)> = BTreeMap::new();
    let mut put = |from: usize, to: usize, rank: u8, m: MatchMethod, c: f64| {
        let e = best.entry((from, to)).or_insert((rank, m, c));
        if (rank, -c) < (e.0, -e.2) {
            *e = (rank, m, c);
        }
    };

    // 1. Explicit ids.
    let tool_by_call: HashMap<&str, usize> =
        (0..n).filter_map(|i| ix.step(i).tool_call_id.as_deref().map(|id| (id, i))).collect();
    for (&call, &t) in &tool_by_call {
        // Requester: the latest step before the tool whose output carries the id.
        // Some frameworks (Google ADK) keep the model's span open while the
        // tools it asked for run, so the requester only has to start first.
        let requester = (0..n)
            .filter(|&a| a != t && ix.started_before(a, t) && !ix.is_container(&ix.step(a).id))
            .filter(|&a| ix.outputs[a].ids.contains(call) || raw_has(ix.step(a).output.as_deref(), call))
            .filter(|&a| !raw_has(ix.step(a).input.as_deref(), call))
            .max_by_key(|&a| (ix.step(a).start_unix_nano, a));
        if let Some(a) = requester {
            put(a, t, 0, MatchMethod::ExplicitId, 1.0);
        }
        // Later readers carrying the id saw the request and, once the tool
        // has run, its result.
        for b in 0..n {
            if b == t || ix.is_container(&ix.step(b).id) {
                continue;
            }
            if !(ix.inputs[b].ids.contains(call) || raw_has(ix.step(b).input.as_deref(), call)) {
                continue;
            }
            if ix.before(t, b) {
                put(t, b, 0, MatchMethod::ExplicitId, 1.0);
            }
            if let Some(a) = requester.filter(|&a| a != b && ix.before(a, b)) {
                put(a, b, 0, MatchMethod::ExplicitId, 1.0);
            }
        }
    }

    // 2. Text overlap from produced units.
    let (produced, containment) = produced_units(ix);
    let mut linked: HashSet<(usize, usize)> = HashSet::new();
    for (a, units) in produced.iter().enumerate() {
        for u in units {
            // The most recent producer of the same content wins, so collect
            // candidates and resolve per target below.
            for b in 0..n {
                // Containers pass input through to the steps inside them,
                // which are the real readers.
                if b == a || !ix.before(a, b) || ix.is_container(&ix.step(b).id) {
                    continue;
                }
                let inp = &ix.inputs[b];
                let exact = inp.unit_set.contains(u)
                    || (inp.text.len() <= cfg.max_substring_scan && inp.text.contains(u.as_str()));
                if exact {
                    put(a, b, 1, MatchMethod::TextOverlap, exact_confidence(u));
                    linked.insert((a, b));
                } else if let Some(c) = inp.shingle_containment(u) {
                    if c >= cfg.min_containment {
                        put(
                            a,
                            b,
                            2,
                            MatchMethod::TextOverlap,
                            0.5 + 0.4 * (c - cfg.min_containment) / (1.0 - cfg.min_containment).max(1e-9),
                        );
                        linked.insert((a, b));
                    }
                }
            }
        }
    }

    // 3. Embeddings, only for produced units that reached nothing.
    if let Some(emb) = cfg.embedder {
        for (a, units) in produced.iter().enumerate() {
            if linked.iter().any(|&(x, _)| x == a) {
                continue;
            }
            for u in units {
                for b in 0..n {
                    if b == a || !ix.before(a, b) || ix.is_container(&ix.step(b).id) {
                        continue;
                    }
                    let sim = emb.similarity(u, &ix.inputs[b].text);
                    if sim >= cfg.embedding_threshold {
                        put(a, b, 3, MatchMethod::Embedding, (sim * 0.5).min(0.5));
                    }
                }
            }
        }
    }

    // A unit produced by several steps (the same passage fetched twice) links
    // only from the most recent producer before each reader.
    let mut edges: Vec<Edge> = Vec::new();
    for ((a, b), (_, m, c)) in &best {
        if *m == MatchMethod::TextOverlap && shadowed(ix, &produced, *a, *b) {
            continue;
        }
        edges.push(feeds(ix, *a, *b, *m, *c));
    }
    edges.extend(containment);
    edges.extend(routing_edges(ix));
    edges.sort_by(|x, y| {
        (ix.pos[x.from.as_str()], ix.pos[x.to.as_str()])
            .cmp(&(ix.pos[y.from.as_str()], ix.pos[y.to.as_str()]))
    });
    edges
}

/// True when every unit `a` gave `b` was produced again by a step between them.
fn shadowed(ix: &RunIndex, produced: &[Vec<String>], a: usize, b: usize) -> bool {
    let inp = &ix.inputs[b];
    let shared: Vec<&String> = produced[a].iter().filter(|u| inp.contains(u)).collect();
    if shared.is_empty() {
        return false;
    }
    shared.iter().all(|u| {
        (0..produced.len())
            .any(|m| m != a && ix.before(a, m) && ix.before(m, b) && produced[m].iter().any(|x| x == *u))
    })
}

fn raw_has(raw: Option<&str>, id: &str) -> bool {
    id.len() >= 6 && raw.is_some_and(|r| r.contains(id))
}

/// A router step (an adapter-stamped function under a graph node) whose output
/// is the name of the next graph node to run.
fn routing_edges(ix: &RunIndex) -> Vec<Edge> {
    let mut out = Vec::new();
    let n = ix.run.steps.len();
    for r in 0..n {
        let s = ix.step(r);
        if s.kind != StepKind::Function {
            continue;
        }
        let Some(choice) = s.output.as_deref().map(str::trim) else { continue };
        if choice.is_empty() || choice.len() > 128 {
            continue;
        }
        let next = (0..n)
            .filter(|&b| ix.step(b).kind == StepKind::Node && ix.before(r, b))
            .min_by_key(|&b| (ix.step(b).start_unix_nano, b));
        if let Some(b) = next.filter(|&b| ix.step(b).name == choice) {
            out.push(feeds(ix, r, b, MatchMethod::Routing, 1.0));
        }
    }
    // Hand-offs: a handoff step, or a transfer/handoff tool (ADK's
    // transfer_to_agent, OpenAI Agents' transfer_to_*), whose arguments name
    // the agent that runs next. The target often runs as a sibling of the
    // agent that handed off, not as its child.
    for h in 0..n {
        let s = ix.step(h);
        let tool = s.tool_name.as_deref().unwrap_or(&s.name).to_lowercase();
        let is_handoff = s.kind == StepKind::Handoff
            || (s.kind == StepKind::Tool && (tool.contains("transfer") || tool.contains("handoff")));
        if !is_handoff {
            continue;
        }
        let args = &ix.inputs[h];
        let next = (0..n)
            .filter(|&b| ix.step(b).kind == StepKind::Agent && b != h && ix.started_before(h, b))
            .filter(|&b| !ix.is_ancestor(&ix.step(b).id, &s.id))
            .filter(|&b| {
                ix.step(b).agent.as_deref().is_some_and(|a| {
                    let a = crate::text::normalise(a);
                    args.unit_set.contains(&a)
                        || tool.ends_with(&format!("_{a}"))
                        || args.text.lines().any(|l| l == a)
                })
            })
            .min_by_key(|&b| (ix.step(b).start_unix_nano, b));
        if let Some(b) = next {
            out.push(feeds(ix, h, b, MatchMethod::Routing, 1.0));
        }
    }
    out
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use ariadne_trace_model::{Outcome, Run, SourceSchema};

    pub(crate) fn step(id: &str, kind: StepKind, name: &str, input: &str, output: &str, t: u64) -> Step {
        Step {
            id: id.into(),
            run_id: "r".into(),
            kind,
            name: name.into(),
            schema: SourceSchema::OpenInference,
            agent: None,
            model: None,
            tool_name: None,
            tool_call_id: None,
            input: Some(input.into()),
            output: Some(output.into()),
            tokens: Default::default(),
            cost_usd: None,
            start_unix_nano: t * 10,
            end_unix_nano: t * 10 + 5,
            error: false,
            code: None,
            attributes: Default::default(),
        }
    }

    pub(crate) fn graph(steps: Vec<Step>, parents: &[(&str, &str)]) -> RunGraph {
        RunGraph {
            run: Run {
                id: "r".into(),
                service: None,
                agent_version: None,
                task_id: None,
                input: None,
                final_output: None,
                outcome: Outcome::Unknown,
                start_unix_nano: 0,
                end_unix_nano: 0,
            },
            steps,
            agents: vec![],
            tools: vec![],
            edges: parents.iter().map(|(p, c)| Edge::new(EdgeKind::ParentOf, *p, *c)).collect(),
        }
    }

    #[test]
    fn tool_result_quoted_later_is_an_edge() {
        let g = graph(
            vec![
                step("a", StepKind::Tool, "search", "q", "The capital of France is Paris.", 1),
                step(
                    "b",
                    StepKind::Llm,
                    "llm",
                    "Context: the capital of France is Paris. Answer?",
                    "Paris",
                    2,
                ),
                step("c", StepKind::Llm, "chatter", "unrelated", "Something entirely different here", 3),
            ],
            &[],
        );
        let e = infer_feeds(&g, &DataflowConfig::default());
        assert_eq!(e.len(), 1);
        assert_eq!((e[0].from.as_str(), e[0].to.as_str()), ("a", "b"));
        assert_eq!(e[0].method, Some(MatchMethod::TextOverlap));
    }

    #[test]
    fn no_edge_backwards_in_time() {
        let g = graph(
            vec![
                step("b", StepKind::Llm, "llm", "the capital of france is paris", "ok then fine", 1),
                step("a", StepKind::Tool, "search", "q", "The capital of France is Paris.", 2),
            ],
            &[],
        );
        assert!(infer_feeds(&g, &DataflowConfig::default()).is_empty());
    }

    #[test]
    fn paraphrase_links_by_shingles() {
        let g = graph(
            vec![
                step(
                    "a",
                    StepKind::Tool,
                    "t",
                    "q",
                    "the quarterly revenue grew by twelve percent year on year in europe",
                    1,
                ),
                step(
                    "b",
                    StepKind::Llm,
                    "l",
                    "notes: the quarterly revenue grew by twelve percent year on year in asia",
                    "x",
                    2,
                ),
            ],
            &[],
        );
        let e = infer_feeds(&g, &DataflowConfig::default());
        assert_eq!(e.len(), 1);
        assert!(e[0].confidence.unwrap() < 0.9);
    }

    #[test]
    fn explicit_tool_call_ids() {
        let mut llm =
            step("l", StepKind::Llm, "llm", "q", r#"{"tool_calls":[{"id":"call_abc123","args":{}}]}"#, 1);
        llm.end_unix_nano = 15;
        let mut tool = step("t", StepKind::Tool, "calc", "2+2", "4", 2);
        tool.tool_call_id = Some("call_abc123".into());
        let reader =
            step("w", StepKind::Llm, "writer", r#"{"tool_call_id":"call_abc123","content":"4"}"#, "four", 3);
        let g = graph(vec![llm, tool, reader], &[]);
        let e = infer_feeds(&g, &DataflowConfig::default());
        let pairs: Vec<_> = e.iter().map(|e| (e.from.as_str(), e.to.as_str(), e.method.unwrap())).collect();
        assert!(pairs.contains(&("l", "t", MatchMethod::ExplicitId)));
        assert!(pairs.contains(&("t", "w", MatchMethod::ExplicitId)));
    }

    #[test]
    fn model_span_still_open_while_its_tool_runs() {
        // Google ADK shape: the tool step starts and ends inside the model
        // step's time window, as a sibling under the agent.
        let mut llm = step(
            "l",
            StepKind::Llm,
            "llm",
            "q",
            r#"{"function_call":{"id":"call_s_0","args":{"query":"rev"}}}"#,
            1,
        );
        llm.end_unix_nano = 100;
        let mut tool =
            step("t", StepKind::Tool, "search", r#"{"query":"rev"}"#, "Revenue was 4.2 million dollars", 2);
        tool.tool_call_id = Some("call_s_0".into());
        let g = graph(vec![llm, tool], &[]);
        let e = infer_feeds(&g, &DataflowConfig::default());
        assert!(
            e.iter()
                .any(|e| (e.from.as_str(), e.to.as_str(), e.method)
                    == ("l", "t", Some(MatchMethod::ExplicitId)))
        );
    }

    #[test]
    fn transfer_tool_routes_to_the_sibling_agent_it_names() {
        let mut a = step("coord", StepKind::Agent, "invoke_agent coordinator", "", "", 1);
        a.agent = Some("coordinator".into());
        a.end_unix_nano = 40;
        let mut t = step(
            "xfer",
            StepKind::Tool,
            "transfer_to_agent",
            r#"{"agent_name":"research_pipeline"}"#,
            "{}",
            2,
        );
        t.tool_name = Some("transfer_to_agent".into());
        let mut b = step("rp", StepKind::Agent, "invoke_agent research_pipeline", "", "", 5);
        b.agent = Some("research_pipeline".into());
        let g = graph(vec![a, t, b], &[("coord", "xfer")]);
        let e = infer_feeds(&g, &DataflowConfig::default());
        let r: Vec<_> = e
            .iter()
            .filter(|e| e.method == Some(MatchMethod::Routing))
            .map(|e| (e.from.as_str(), e.to.as_str()))
            .collect();
        assert_eq!(r, vec![("xfer", "rp")]);
    }

    #[test]
    fn most_recent_producer_wins() {
        let g = graph(
            vec![
                step("a", StepKind::Tool, "fetch", "q1", "Passage about the treaty of 1648.", 1),
                step("b", StepKind::Tool, "fetch", "q2", "Passage about the treaty of 1648.", 2),
                step("c", StepKind::Llm, "l", "passage about the treaty of 1648.", "answer", 3),
            ],
            &[],
        );
        let e = infer_feeds(&g, &DataflowConfig::default());
        let pairs: Vec<_> = e.iter().map(|e| (e.from.as_str(), e.to.as_str())).collect();
        assert_eq!(pairs, vec![("b", "c")]);
    }

    #[test]
    fn container_re_emitting_child_output_is_containment() {
        let mut node = step("n", StepKind::Node, "tools", "in", "Result: forty two point five", 1);
        node.end_unix_nano = 100;
        let child = step("t", StepKind::Tool, "calc", "x", "Result: forty two point five", 2);
        let g = graph(vec![node, child], &[("n", "t")]);
        let e = infer_feeds(&g, &DataflowConfig::default());
        assert_eq!(e.len(), 1);
        assert_eq!(e[0].method, Some(MatchMethod::Containment));
        assert_eq!((e[0].from.as_str(), e[0].to.as_str()), ("t", "n"));
    }
}
