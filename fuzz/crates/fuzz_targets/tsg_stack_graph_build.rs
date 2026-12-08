//! The embedded Python rules executed against arbitrary source text: build the stack graph, then
//! stitch its partial paths under a time limit.

#![no_main]

use std::time::{Duration, Instant};

use libfuzzer_sys::fuzz_target;
use stack_graphs::graph::StackGraph;
use stack_graphs::partial::PartialPaths;
use stack_graphs::stitching::{ForwardPartialPathStitcher, StitcherConfig};
use stack_graphs::{CancellationError, CancellationFlag};
use tree_sitter_graph::Variables;
use tree_sitter_stack_graphs::{CancelAfterDuration, StackGraphLanguage};

const PYTHON_TSG: &str = include_str!("../../../crates/basemind-engine/src/intel/tsg/python.tsg");
const MAX_SOURCE_BYTES: usize = 8 * 1024;
const MAX_WORK_PER_PHASE: usize = 256;
const TIME_LIMIT: Duration = Duration::from_millis(500);

/// The rules as the engine compiles them: the two `except_group_clause` references its grammar lacks
/// are removed (`stackgraph.rs::adapt_python_tsg`).
fn adapted_rules() -> String {
    PYTHON_TSG
        .replace("\r\n", "\n")
        .replace("  (except_group_clause)\n", "")
        .replace("(except_group_clause) {}\n", "")
}

thread_local! {
    static LANGUAGE: StackGraphLanguage = StackGraphLanguage::from_str(tree_sitter_python::LANGUAGE.into(), &adapted_rules())
        .expect("the embedded rules compile");
}

struct Deadline(Instant);

impl CancellationFlag for Deadline {
    fn check(&self, at: &'static str) -> Result<(), CancellationError> {
        if self.0.elapsed() > TIME_LIMIT {
            return Err(CancellationError(at));
        }
        Ok(())
    }
}

fuzz_target!(|data: &[u8]| {
    if data.len() > MAX_SOURCE_BYTES {
        return;
    }
    let Ok(source) = std::str::from_utf8(data) else {
        return;
    };
    let mut graph = StackGraph::new();
    let file = graph.get_or_create_file("fuzz.py");
    let globals = Variables::new();
    let built = LANGUAGE.with(|language| {
        let flag = CancelAfterDuration::new(TIME_LIMIT);
        language.build_stack_graph_into(&mut graph, file, source, &globals, &flag)
    });
    if built.is_err() {
        return;
    }
    let mut partials = PartialPaths::new();
    let config = StitcherConfig::default().with_max_work_per_phase(MAX_WORK_PER_PHASE);
    let _ = ForwardPartialPathStitcher::find_minimal_partial_path_set_in_file(
        &graph,
        &mut partials,
        file,
        config,
        &Deadline(Instant::now()),
        |_, _, _| {},
    );
});
