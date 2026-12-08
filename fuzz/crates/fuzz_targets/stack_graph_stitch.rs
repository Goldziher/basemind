//! Path stitching over arbitrary, usually cyclic, stack graphs under a phase budget: stitching
//! must stop, in bounded memory, whatever the edges are.

#![no_main]

use std::cell::Cell;

use arbitrary::Arbitrary;
use libfuzzer_sys::fuzz_target;
use stack_graphs::arena::Handle;
use stack_graphs::graph::{Node, StackGraph};
use stack_graphs::partial::PartialPaths;
use stack_graphs::stitching::{Database, DatabaseCandidates, ForwardPartialPathStitcher, StitcherConfig};
use stack_graphs::{CancellationError, CancellationFlag};

const MAX_NODES: usize = 64;
const MAX_EDGES: usize = 256;
const SYMBOLS: u8 = 4;
const MAX_WORK_PER_PHASE: usize = 128;
const MAX_PHASES: u32 = 64;

#[derive(Arbitrary, Debug)]
enum NodeSpec {
    Scope { exported: bool },
    Push { symbol: u8, reference: bool },
    Pop { symbol: u8, definition: bool },
    Drop,
}

#[derive(Arbitrary, Debug)]
struct Input {
    nodes: Vec<NodeSpec>,
    edges: Vec<(u8, u8, i8)>,
    detect_similar_paths: bool,
}

/// Cancels after a fixed number of polls, so a graph that never converges still ends.
struct PhaseBudget(Cell<u32>);

impl CancellationFlag for PhaseBudget {
    fn check(&self, at: &'static str) -> Result<(), CancellationError> {
        let left = self.0.get();
        if left == 0 {
            return Err(CancellationError(at));
        }
        self.0.set(left - 1);
        Ok(())
    }
}

fn build(
    input: &Input,
) -> (
    StackGraph,
    stack_graphs::arena::Handle<stack_graphs::graph::File>,
    Vec<Handle<Node>>,
) {
    let mut graph = StackGraph::new();
    let file = graph.get_or_create_file("fuzz");
    let mut handles = vec![StackGraph::root_node()];
    for spec in input.nodes.iter().take(MAX_NODES) {
        let id = graph.new_node_id(file);
        let handle = match *spec {
            NodeSpec::Scope { exported } => graph.add_scope_node(id, exported),
            NodeSpec::Push { symbol, reference } => {
                let symbol = graph.add_symbol(&format!("s{}", symbol % SYMBOLS));
                graph.add_push_symbol_node(id, symbol, reference)
            }
            NodeSpec::Pop { symbol, definition } => {
                let symbol = graph.add_symbol(&format!("s{}", symbol % SYMBOLS));
                graph.add_pop_symbol_node(id, symbol, definition)
            }
            NodeSpec::Drop => graph.add_drop_scopes_node(id),
        };
        handles.extend(handle);
    }
    for &(from, to, precedence) in input.edges.iter().take(MAX_EDGES) {
        let from = handles[usize::from(from) % handles.len()];
        let to = handles[usize::from(to) % handles.len()];
        graph.add_edge(from, to, i32::from(precedence));
    }
    (graph, file, handles)
}

fuzz_target!(|input: Input| {
    let (graph, file, handles) = build(&input);
    let config = StitcherConfig::default()
        .with_max_work_per_phase(MAX_WORK_PER_PHASE)
        .with_detect_similar_paths(input.detect_similar_paths);
    let mut partials = PartialPaths::new();
    let mut database = Database::new();
    let budget = PhaseBudget(Cell::new(MAX_PHASES));
    let _ = ForwardPartialPathStitcher::find_minimal_partial_path_set_in_file(
        &graph,
        &mut partials,
        file,
        config,
        &budget,
        |g, ps, path| {
            database.add_partial_path(g, ps, path.clone());
        },
    );

    let budget = PhaseBudget(Cell::new(MAX_PHASES));
    let references: Vec<Handle<Node>> = handles
        .into_iter()
        .filter(|handle| graph[*handle].is_reference())
        .collect();
    let _ = ForwardPartialPathStitcher::find_all_complete_partial_paths(
        &mut DatabaseCandidates::new(&graph, &mut partials, &mut database),
        references,
        config,
        &budget,
        |_, _, _| {},
    );
});
