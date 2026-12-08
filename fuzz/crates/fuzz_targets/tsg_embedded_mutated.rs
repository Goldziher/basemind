//! The embedded Python rule file, mutated by structured edits. Every file that still parses is
//! executed against a small source under a time limit, so the rule executor sees rules the
//! hand-written files never contain.

#![no_main]

use std::sync::LazyLock;
use std::time::Duration;

use arbitrary::Arbitrary;
use libfuzzer_sys::fuzz_target;
use stack_graphs::graph::StackGraph;
use tree_sitter::Language;
use tree_sitter_graph::Variables;
use tree_sitter_stack_graphs::{CancelAfterDuration, StackGraphLanguage};

const PYTHON_TSG: &str = include_str!("../../../crates/basemind-engine/src/intel/tsg/python.tsg");
const SOURCE: &str =
    "import os\n\nclass A(B):\n    x = 1\n\n    def f(self, y):\n        return os.path.join(y, self.x)\n\nA().f(2)\n";
const MAX_EDITS: usize = 16;
const TIME_LIMIT: Duration = Duration::from_millis(250);

static PYTHON: LazyLock<Language> = LazyLock::new(|| tree_sitter_python::LANGUAGE.into());

#[derive(Arbitrary, Debug)]
enum Edit {
    Insert { at: u16, byte: u8 },
    Delete { at: u16, len: u8 },
    Replace { at: u16, byte: u8 },
    Duplicate { at: u16, len: u8, to: u16 },
    Swap { first: u16, second: u16 },
}

fn apply(bytes: &mut Vec<u8>, edit: &Edit) {
    if bytes.is_empty() {
        return;
    }
    let len = bytes.len();
    let clamp = |at: u16| usize::from(at) % len;
    match *edit {
        Edit::Insert { at, byte } => {
            let at = clamp(at);
            bytes.insert(at, byte);
        }
        Edit::Delete { at, len } => {
            let at = clamp(at);
            let end = (at + usize::from(len)).min(bytes.len());
            bytes.drain(at..end);
        }
        Edit::Replace { at, byte } => {
            let at = clamp(at);
            bytes[at] = byte;
        }
        Edit::Duplicate { at, len, to } => {
            let at = clamp(at);
            let end = (at + usize::from(len)).min(bytes.len());
            let chunk = bytes[at..end].to_vec();
            let to = clamp(to);
            bytes.splice(to..to, chunk);
        }
        Edit::Swap { first, second } => {
            let (first, second) = (clamp(first), clamp(second));
            bytes.swap(first, second);
        }
    }
}

fuzz_target!(|edits: Vec<Edit>| {
    let mut bytes = PYTHON_TSG
        .replace("\r\n", "\n")
        .replace("  (except_group_clause)\n", "")
        .replace("(except_group_clause) {}\n", "")
        .into_bytes();
    for edit in edits.iter().take(MAX_EDITS) {
        apply(&mut bytes, edit);
    }
    let rules = String::from_utf8_lossy(&bytes);
    let Ok(language) = StackGraphLanguage::from_str(PYTHON.clone(), &rules) else {
        return;
    };
    let mut graph = StackGraph::new();
    let file = graph.get_or_create_file("fuzz.py");
    let globals = Variables::new();
    let flag = CancelAfterDuration::new(TIME_LIMIT);
    let _ = language.build_stack_graph_into(&mut graph, file, SOURCE, &globals, &flag);
});
