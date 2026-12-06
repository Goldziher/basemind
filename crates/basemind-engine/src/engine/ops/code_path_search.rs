//! The bounded bidirectional breadth-first search behind `code path` (#687), over any [`CallGraph`]:
//! the shortest routes between two definitions along followed call edges, and, when there is none,
//! the calls the search could not follow, ranked by whether following them would close the route.

use std::collections::{BTreeMap, BTreeSet};

use crate::engine::types::path::{PathBoundary, PathNode, PathSite, PathStep};

/// Definitions whose calls or callers the search reads at most (each read is one `code_refs` call).
pub(super) const EXAMINED_MAX: usize = 300;

/// A followed call edge to `node`, graded by how the index resolved it.
pub(super) struct Edge {
    pub node: PathNode,
    pub grade: &'static str,
}

/// A call the search does not follow: its binding is not proven, or it leaves the index.
pub(super) struct Unfollowed {
    pub kind: &'static str,
    /// The callee (when expanding calls) or the calling definition (when expanding callers).
    pub name: String,
    pub site: Option<PathSite>,
}

/// What reading one definition's calls or callers yields.
#[derive(Default)]
pub(super) struct Expansion {
    pub edges: Vec<Edge>,
    pub unfollowed: Vec<Unfollowed>,
    /// Some callers were not read, so the edges are a subset.
    pub incomplete: bool,
}

/// The call graph the search walks.
pub(super) trait CallGraph {
    /// The definitions `node` calls over proven edges, and the calls it makes that are not proven.
    fn callees(&mut self, node: &PathNode) -> Expansion;
    /// The definitions calling `node` over proven edges, and the call sites that are not proven.
    fn callers(&mut self, node: &PathNode) -> Expansion;
}

/// What the search found.
pub(super) struct Search {
    pub routes: Vec<Vec<PathStep>>,
    pub truncated: Option<&'static str>,
    pub examined: usize,
    pub reached_from: usize,
    pub reached_to: usize,
    /// Every unfollowed call of the reached definitions, the ones that link the two sides first.
    pub boundaries: Vec<PathBoundary>,
}

/// One side of the search: what it reached from its origin, and how.
struct Side {
    depth: u32,
    frontier: Vec<PathNode>,
    dist: BTreeMap<PathNode, u32>,
    /// For each reached node, the nodes one hop closer to the origin and the grade of the edge between.
    toward: BTreeMap<PathNode, Vec<(PathNode, &'static str)>>,
    unfollowed: Vec<(PathNode, Unfollowed)>,
}

impl Side {
    fn start(origin: &PathNode) -> Self {
        Self {
            depth: 0,
            frontier: vec![origin.clone()],
            dist: BTreeMap::from([(origin.clone(), 0)]),
            toward: BTreeMap::new(),
            unfollowed: Vec::new(),
        }
    }
}

#[derive(Default)]
struct Run {
    examined: usize,
    truncated: Option<&'static str>,
}

/// The shortest routes (up to `k`) of at most `max_depth` calls from `from` to `to`.
pub(super) fn search<G: CallGraph>(graph: &mut G, from: &PathNode, to: &PathNode, max_depth: u32, k: usize) -> Search {
    let mut forward = Side::start(from);
    let mut backward = Side::start(to);
    let mut run = Run::default();
    let mut met = from == to;
    while !met {
        let expand_forward = match (forward.frontier.is_empty(), backward.frontier.is_empty()) {
            (true, true) => break,
            (true, false) => false,
            (false, true) => true,
            (false, false) => forward.frontier.len() <= backward.frontier.len(),
        };
        if forward.depth + backward.depth >= max_depth {
            run.truncated.get_or_insert("depth");
            break;
        }
        met = if expand_forward {
            expand(graph, &mut forward, &backward, true, &mut run)
        } else {
            expand(graph, &mut backward, &forward, false, &mut run)
        };
        if run.truncated == Some("scan_cap") {
            break;
        }
    }
    let routes = if met {
        routes(&forward, &backward, k)
    } else {
        Vec::new()
    };
    Search {
        routes,
        truncated: run.truncated,
        examined: run.examined,
        reached_from: forward.dist.len(),
        reached_to: backward.dist.len(),
        boundaries: boundaries(&forward, &backward),
    }
}

/// Read every node of `side`'s frontier and move the frontier one hop out; whether any node it
/// reached is already reached from the other side.
fn expand<G: CallGraph>(graph: &mut G, side: &mut Side, other: &Side, forward: bool, run: &mut Run) -> bool {
    let layer = side.depth + 1;
    let mut next: Vec<PathNode> = Vec::new();
    let mut met = false;
    for node in std::mem::take(&mut side.frontier) {
        if run.examined >= EXAMINED_MAX {
            run.truncated = Some("scan_cap");
            break;
        }
        run.examined += 1;
        let expansion = if forward {
            graph.callees(&node)
        } else {
            graph.callers(&node)
        };
        if expansion.incomplete {
            run.truncated.get_or_insert("limit");
        }
        for edge in expansion.edges {
            match side.dist.get(&edge.node) {
                Some(&reached) if reached < layer => continue,
                Some(_) => {}
                None => {
                    side.dist.insert(edge.node.clone(), layer);
                    next.push(edge.node.clone());
                }
            }
            let parents = side.toward.entry(edge.node.clone()).or_default();
            if !parents.iter().any(|(parent, _)| *parent == node) {
                parents.push((node.clone(), edge.grade));
            }
            met |= other.dist.contains_key(&edge.node);
        }
        side.unfollowed
            .extend(expansion.unfollowed.into_iter().map(|call| (node.clone(), call)));
    }
    next.sort();
    side.frontier = next;
    side.depth = layer;
    met
}

type Chain = Vec<(PathNode, Option<&'static str>)>;

/// Every chain from `node` back to the origin (up to `cap`), each element carrying the grade of the
/// edge to the next one.
fn chains(toward: &BTreeMap<PathNode, Vec<(PathNode, &'static str)>>, node: &PathNode, cap: usize) -> Vec<Chain> {
    fn walk(
        toward: &BTreeMap<PathNode, Vec<(PathNode, &'static str)>>,
        node: &PathNode,
        cap: usize,
        stack: &mut Chain,
        out: &mut Vec<Chain>,
    ) {
        match toward.get(node) {
            Some(parents) if !parents.is_empty() => {
                for (parent, grade) in parents {
                    if out.len() >= cap {
                        return;
                    }
                    stack.push((node.clone(), Some(*grade)));
                    walk(toward, parent, cap, stack, out);
                    stack.pop();
                }
            }
            _ => {
                let mut done = stack.clone();
                done.push((node.clone(), None));
                out.push(done);
            }
        }
    }
    let mut out = Vec::new();
    walk(toward, node, cap, &mut Vec::new(), &mut out);
    out
}

/// Up to `k` routes of the shortest length through the nodes both sides reached.
fn routes(forward: &Side, backward: &Side, k: usize) -> Vec<Vec<PathStep>> {
    let total = |node: &PathNode, from_origin: &u32| backward.dist.get(node).map(|to_origin| from_origin + to_origin);
    let Some(best) = forward.dist.iter().filter_map(|(node, d)| total(node, d)).min() else {
        return Vec::new();
    };
    let mut seen: BTreeSet<Vec<PathNode>> = BTreeSet::new();
    let mut out: Vec<Vec<PathStep>> = Vec::new();
    let meets = forward.dist.iter().filter(|(node, d)| total(node, d) == Some(best));
    for (meet, _) in meets {
        let heads = chains(&forward.toward, meet, k);
        let tails = chains(&backward.toward, meet, k);
        for head in &heads {
            for tail in &tails {
                if out.len() >= k {
                    return out;
                }
                let route = join(head, tail);
                if seen.insert(route.iter().map(|step| step.node.clone()).collect()) {
                    out.push(route);
                }
            }
        }
    }
    out
}

/// A route from the chain `head` (the meeting node back to `from`) and `tail` (the meeting node on
/// to `to`).
fn join(head: &Chain, tail: &Chain) -> Vec<PathStep> {
    let mut steps: Vec<PathStep> = head
        .iter()
        .rev()
        .map(|(node, via)| PathStep {
            node: node.clone(),
            via: (*via).map(str::to_string),
        })
        .collect();
    for pair in tail.windows(2) {
        steps.push(PathStep {
            node: pair[1].0.clone(),
            via: (pair[0].1).map(str::to_string),
        });
    }
    steps
}

/// How likely a kind of unfollowed call is to hide the missing link: lower is likelier.
fn kind_rank(kind: &str) -> u8 {
    match kind {
        "dynamic_dispatch" => 0,
        "name_only" => 1,
        _ => 2,
    }
}

/// The unfollowed calls of both sides. A call from the `from` side to a name some definition
/// reaching `to` bears, or a call into the `to` side from a name some definition reached from `from`
/// bears, `links` the sides.
fn boundaries(forward: &Side, backward: &Side) -> Vec<PathBoundary> {
    let names = |side: &Side| -> BTreeSet<String> { side.dist.keys().map(|node| node.name.clone()).collect() };
    let (from_names, to_names) = (names(forward), names(backward));
    let make = |side: &'static str, at: &PathNode, call: &Unfollowed, other: &BTreeSet<String>| PathBoundary {
        side: (side).to_string(),
        kind: (call.kind).to_string(),
        at: at.clone(),
        name: call.name.clone(),
        site: call.site.clone(),
        links: other.contains(&call.name),
    };
    let mut out: Vec<PathBoundary> = forward
        .unfollowed
        .iter()
        .map(|(at, call)| make("from", at, call, &to_names))
        .chain(
            backward
                .unfollowed
                .iter()
                .map(|(at, call)| make("to", at, call, &from_names)),
        )
        .collect();
    out.sort_by(|a, b| {
        (!a.links, kind_rank(&(a.kind)), &a.side, &a.at, &a.name, &a.site).cmp(&(
            !b.links,
            kind_rank(&(b.kind)),
            &b.side,
            &b.at,
            &b.name,
            &b.site,
        ))
    });
    out.dedup();
    out
}
