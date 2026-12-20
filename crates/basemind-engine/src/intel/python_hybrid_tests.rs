use std::sync::atomic::{AtomicBool, Ordering};

use super::*;
use crate::intel::model::{ExportEdge, GiveUp};

const fn edge(use_start: u32, def_start: u32) -> ResolvedEdge {
    ResolvedEdge {
        use_start,
        use_end: use_start + 1,
        def_start,
        def_end: def_start + 1,
    }
}

fn export(name: &str) -> ExportEdge {
    ExportEdge {
        name: name.to_string(),
        name_start: 0,
    }
}

/// The stack-graph answer of the fixtures: a plain name at 10 bound to 7 (ty says 0) and an
/// attribute identifier at 20 bound to 5.
fn stackgraph_facts(_: &[u8]) -> Result<FileResolvedRefs, GiveUp> {
    let mut facts = FileResolvedRefs::new("python");
    facts.intra = vec![edge(10, 7), edge(20, 5)];
    facts.exports = vec![export("from_stackgraph")];
    facts.engine = Some(ResolveEngine::Stackgraph);
    Ok(facts)
}

fn stackgraph_gives_up(_: &[u8]) -> Result<FileResolvedRefs, GiveUp> {
    Err(GiveUp {
        reason: DegradedReason::NodeCap,
        cause: Some("step_cap"),
        detail: None,
    })
}

fn stackgraph_must_not_run(_: &[u8]) -> Result<FileResolvedRefs, GiveUp> {
    panic!("the ty mode builds no stack graph")
}

fn imports_only(_: &[u8]) -> FileResolvedRefs {
    let mut facts = FileResolvedRefs::new("python");
    facts.exports = vec![export("from_imports")];
    facts
}

fn locals(_: &[u8]) -> FileResolvedRefs {
    let mut facts = FileResolvedRefs::new("python");
    facts.intra = vec![edge(30, 31)];
    facts.engine = Some(ResolveEngine::Locals);
    facts
}

fn attributes(_: &[u8]) -> Result<Vec<(u32, u32)>, DegradedReason> {
    Ok(vec![(20, 21)])
}

fn attributes_fail(_: &[u8]) -> Result<Vec<(u32, u32)>, DegradedReason> {
    Err(DegradedReason::Error)
}

const SIDES: Sides = Sides {
    stackgraph: stackgraph_facts,
    imports: imports_only,
    locals,
    attribute_uses: attributes,
};

struct Fake(Result<Vec<ResolvedEdge>, DegradedReason>);

impl NameEngine for Fake {
    fn resolve_names(&self, _: &[u8]) -> Result<Vec<ResolvedEdge>, DegradedReason> {
        self.0.clone()
    }
}

struct Panicking;

impl NameEngine for Panicking {
    fn resolve_names(&self, _: &[u8]) -> Result<Vec<ResolvedEdge>, DegradedReason> {
        panic!("database poisoned")
    }
}

struct Heavy(AtomicBool);

impl NameEngine for Heavy {
    fn resolve_names(&self, _: &[u8]) -> Result<Vec<ResolvedEdge>, DegradedReason> {
        Ok(Vec::new())
    }

    fn retained_bytes(&self) -> u64 {
        MAX_RETAINED_BYTES_PER_WORKER + 1
    }

    fn trim(&self) {
        self.0.store(true, Ordering::SeqCst);
    }
}

fn ty_answers() -> Fake {
    Fake(Ok(vec![edge(10, 0)]))
}

#[test]
fn hybrid_takes_plain_names_from_ty_and_attributes_from_the_stack_graph() {
    let facts = resolve_with(PythonResolver::Hybrid, Some(&ty_answers()), b"", &SIDES);
    assert_eq!(facts.intra, vec![edge(10, 0), edge(20, 5)]);
    assert_eq!(facts.engine, Some(ResolveEngine::TyStackgraph));
    assert_eq!(facts.degraded_reason, None);
    assert_eq!(facts.exports, vec![export("from_stackgraph")]);
}

#[test]
fn hybrid_never_gives_a_use_edges_from_both_engines() {
    let facts = resolve_with(PythonResolver::Hybrid, Some(&ty_answers()), b"", &SIDES);
    let at_plain_name: Vec<_> = facts.intra.iter().filter(|e| e.use_start == 10).collect();
    assert_eq!(
        at_plain_name,
        vec![&edge(10, 0)],
        "the stack graph's edge for the plain name is dropped"
    );
}

#[test]
fn hybrid_keeps_the_full_stack_graph_facts_when_ty_fails() {
    let facts = resolve_with(
        PythonResolver::Hybrid,
        Some(&Fake(Err(DegradedReason::Timeout))),
        b"",
        &SIDES,
    );
    assert_eq!(facts.intra, vec![edge(10, 7), edge(20, 5)]);
    assert_eq!(facts.engine, Some(ResolveEngine::Stackgraph));
    assert_eq!(facts.degraded_reason, Some(DegradedReason::Timeout));
}

#[test]
fn hybrid_keeps_ty_edges_and_the_stack_graph_reason_when_the_rules_fail() {
    let sides = Sides {
        stackgraph: stackgraph_gives_up,
        ..SIDES
    };
    let facts = resolve_with(PythonResolver::Hybrid, Some(&ty_answers()), b"", &sides);
    assert_eq!(facts.intra, vec![edge(10, 0)]);
    assert_eq!(facts.engine, Some(ResolveEngine::Ty));
    assert_eq!(facts.degraded_reason, Some(DegradedReason::NodeCap));
    assert_eq!(facts.degraded_cause.as_deref(), Some("step_cap"));
    assert_eq!(facts.exports, vec![export("from_imports")]);
}

#[test]
fn stackgraph_mode_records_the_cause_the_rules_gave_up_with() {
    let sides = Sides {
        stackgraph: stackgraph_gives_up,
        ..SIDES
    };
    let facts = resolve_with(PythonResolver::Stackgraph, None, b"", &sides);
    assert_eq!(facts.engine, Some(ResolveEngine::Locals));
    assert_eq!(facts.degraded_reason, Some(DegradedReason::NodeCap));
    assert_eq!(facts.degraded_cause.as_deref(), Some("step_cap"));
}

#[test]
fn a_ty_failure_carries_no_stack_graph_cause() {
    let facts = resolve_with(
        PythonResolver::Hybrid,
        Some(&Fake(Err(DegradedReason::Timeout))),
        b"",
        &SIDES,
    );
    assert_eq!(facts.degraded_cause, None);
}

#[test]
fn hybrid_treats_an_unparsable_attribute_scan_as_the_rules_failing() {
    let sides = Sides {
        attribute_uses: attributes_fail,
        ..SIDES
    };
    let facts = resolve_with(PythonResolver::Hybrid, Some(&ty_answers()), b"", &sides);
    assert_eq!(facts.intra, vec![edge(10, 0)]);
    assert_eq!(facts.engine, Some(ResolveEngine::Ty));
    assert_eq!(facts.degraded_reason, Some(DegradedReason::Error));
}

#[test]
fn hybrid_falls_back_to_locals_when_both_engines_fail() {
    let sides = Sides {
        stackgraph: stackgraph_gives_up,
        ..SIDES
    };
    let facts = resolve_with(
        PythonResolver::Hybrid,
        Some(&Fake(Err(DegradedReason::Error))),
        b"",
        &sides,
    );
    assert_eq!(facts.intra, vec![edge(30, 31)]);
    assert_eq!(facts.engine, Some(ResolveEngine::Locals));
    assert_eq!(facts.degraded_reason, Some(DegradedReason::Error));
}

#[test]
fn ty_mode_resolves_names_with_ty_and_builds_no_stack_graph() {
    let sides = Sides {
        stackgraph: stackgraph_must_not_run,
        ..SIDES
    };
    let engine = Fake(Ok(vec![edge(40, 3), edge(10, 0)]));
    let facts = resolve_with(PythonResolver::Ty, Some(&engine), b"", &sides);
    assert_eq!(facts.intra, vec![edge(10, 0), edge(40, 3)], "ordered by use position");
    assert_eq!(facts.engine, Some(ResolveEngine::Ty));
    assert_eq!(facts.degraded_reason, None);
    assert_eq!(facts.exports, vec![export("from_imports")]);
}

#[test]
fn ty_mode_falls_back_to_the_stack_graph_facts_when_ty_fails() {
    let facts = resolve_with(
        PythonResolver::Ty,
        Some(&Fake(Err(DegradedReason::Timeout))),
        b"",
        &SIDES,
    );
    assert_eq!(facts.intra, vec![edge(10, 7), edge(20, 5)]);
    assert_eq!(facts.engine, Some(ResolveEngine::Stackgraph));
    assert_eq!(facts.degraded_reason, Some(DegradedReason::Timeout));
}

#[test]
fn ty_mode_falls_back_to_locals_when_ty_and_the_rules_fail() {
    let sides = Sides {
        stackgraph: stackgraph_gives_up,
        ..SIDES
    };
    let facts = resolve_with(
        PythonResolver::Ty,
        Some(&Fake(Err(DegradedReason::Timeout))),
        b"",
        &sides,
    );
    assert_eq!(facts.intra, vec![edge(30, 31)]);
    assert_eq!(facts.engine, Some(ResolveEngine::Locals));
    assert_eq!(facts.degraded_reason, Some(DegradedReason::Timeout));
}

#[test]
fn a_mode_with_no_registered_engine_degrades_as_unsupported() {
    let hybrid = resolve_with(PythonResolver::Hybrid, None, b"", &SIDES);
    assert_eq!(hybrid.engine, Some(ResolveEngine::Stackgraph));
    assert_eq!(hybrid.degraded_reason, Some(DegradedReason::Unsupported));
    let ty = resolve_with(PythonResolver::Ty, None, b"", &SIDES);
    assert_eq!(ty.engine, Some(ResolveEngine::Stackgraph));
    assert_eq!(ty.degraded_reason, Some(DegradedReason::Unsupported));
}

#[test]
fn a_panicking_engine_degrades_the_file_as_an_error() {
    let facts = resolve_with(PythonResolver::Ty, Some(&Panicking), b"", &SIDES);
    assert_eq!(facts.degraded_reason, Some(DegradedReason::Error));
    assert_eq!(facts.engine, Some(ResolveEngine::Stackgraph));
}

#[test]
fn the_stackgraph_mode_ignores_the_engine() {
    let facts = resolve_with(PythonResolver::Stackgraph, Some(&Panicking), b"", &SIDES);
    assert_eq!(facts.intra, vec![edge(10, 7), edge(20, 5)]);
    assert_eq!(facts.degraded_reason, None);
}

#[test]
fn an_engine_over_its_worker_budget_is_trimmed_after_the_file() {
    let heavy = Heavy(AtomicBool::new(false));
    resolve_with(PythonResolver::Ty, Some(&heavy), b"", &SIDES);
    assert!(
        heavy.0.load(Ordering::SeqCst),
        "retained bytes over the budget trim the engine"
    );
}

#[test]
fn merge_keeps_ty_for_a_use_both_engines_answer_and_orders_by_use() {
    let merged = merge(
        vec![edge(20, 1), edge(5, 2)],
        vec![edge(20, 9), edge(12, 8), edge(30, 4)],
        &[(20, 21), (12, 13)],
    );
    assert_eq!(merged, vec![edge(5, 2), edge(12, 8), edge(20, 1)]);
}

#[test]
fn attribute_uses_finds_the_identifier_after_each_dot() {
    let _ = crate::lang::ensure_grammars();
    if with_parser(PYTHON, |_| ()).is_err() {
        crate::testing::unavailable("BASEMIND_TEST_ALLOW_NO_GRAMMAR", "the python grammar is unavailable");
        return;
    }
    let source = "import os\n\nclass A:\n    def f(self):\n        return self.g(os.sep)\n";
    let at = |needle: &str| u32::try_from(source.find(needle).expect("needle")).expect("offset");
    let g = at("g(os");
    let sep = at("sep");
    assert_eq!(
        attribute_uses(source.as_bytes()).expect("parses"),
        vec![(g, g + 1), (sep, sep + 3)],
        "`self` and `os` are plain names and are not listed"
    );
}

struct WithAttributes(Result<Vec<ResolvedEdge>, DegradedReason>);

impl NameEngine for WithAttributes {
    fn resolve_names(&self, _: &[u8]) -> Result<Vec<ResolvedEdge>, DegradedReason> {
        Ok(vec![edge(10, 0)])
    }

    fn resolve_attributes(&self, _: &[u8]) -> Result<Vec<ResolvedEdge>, DegradedReason> {
        self.0.clone()
    }
}

#[test]
fn the_ty_mode_adds_the_engines_attribute_edges_in_use_order() {
    let engine = WithAttributes(Ok(vec![edge(20, 9)]));
    let facts = resolve_with(PythonResolver::Ty, Some(&engine), b"", &SIDES);
    assert_eq!(facts.intra, vec![edge(10, 0), edge(20, 9)]);
    assert_eq!(facts.engine, Some(ResolveEngine::Ty));
}

#[test]
fn the_hybrid_mode_leaves_attributes_to_the_stack_graph() {
    let engine = WithAttributes(Ok(vec![edge(20, 9)]));
    let facts = resolve_with(PythonResolver::Hybrid, Some(&engine), b"", &SIDES);
    assert_eq!(facts.intra, vec![edge(10, 0), edge(20, 5)]);
}

#[test]
fn a_failed_attribute_pass_degrades_the_ty_mode_file() {
    let engine = WithAttributes(Err(DegradedReason::Timeout));
    let facts = resolve_with(PythonResolver::Ty, Some(&engine), b"", &SIDES);
    assert_eq!(facts.degraded_reason, Some(DegradedReason::Timeout));
    assert_eq!(facts.engine, Some(ResolveEngine::Stackgraph));
    assert_eq!(
        facts.intra,
        vec![edge(10, 7), edge(20, 5)],
        "the whole file falls back, names included"
    );
}

/// The committed facts of the `stackgraph` mode for a fixed source: the use of the parameter `x` in
/// `return x` (bytes 21..22) is bound to the parameter's binding identifier (bytes 6..7). A change to
/// the rules, to the span convention or to the mode dispatch moves this edge.
const GOLDEN_SOURCE: &str = "def f(x):\n    return x\n";
const GOLDEN_EDGE: ResolvedEdge = edge(21, 6);

#[test]
fn the_stackgraph_mode_facts_equal_the_committed_golden() {
    let _ = crate::lang::ensure_grammars();
    let facts = resolve(PythonResolver::Stackgraph, GOLDEN_SOURCE.as_bytes());
    if facts.engine != Some(ResolveEngine::Stackgraph) {
        crate::testing::unavailable(
            "BASEMIND_TEST_ALLOW_NO_GRAMMAR",
            "the python stack-graph rules are unavailable",
        );
        return;
    }
    assert_eq!(
        &GOLDEN_SOURCE[21..22],
        "x",
        "the golden's use span is the `x` of `return x`"
    );
    assert_eq!(
        &GOLDEN_SOURCE[6..7],
        "x",
        "the golden's definition span is the parameter `x`"
    );
    assert_eq!(facts.degraded_reason, None);
    assert_eq!(facts.intra, vec![GOLDEN_EDGE]);
}
