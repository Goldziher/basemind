use super::*;
use crate::intel::model::ImportEdge;

/// The `(start, end)` of the first `token` inside the one occurrence of `context` in `source`.
pub(super) fn locate(source: &str, context: &str, token: &str, nth: usize) -> (u32, u32) {
    assert_eq!(
        source.matches(context).count(),
        1,
        "the context {context:?} must occur exactly once"
    );
    let base = source.find(context).expect("context");
    let within = context
        .match_indices(token)
        .nth(nth)
        .unwrap_or_else(|| panic!("{token:?} #{nth} is not in {context:?}"))
        .0;
    let start = u32::try_from(base + within).expect("offset");
    (start, start + u32::try_from(token.len()).expect("length"))
}

fn names(source: &str) -> Vec<ResolvedEdge> {
    TyNameEngine
        .resolve_names(source.as_bytes())
        .expect("ty resolves the file")
}

fn pairs(edges: &[ResolvedEdge]) -> Vec<((u32, u32), (u32, u32))> {
    edges
        .iter()
        .map(|edge| ((edge.use_start, edge.use_end), (edge.def_start, edge.def_end)))
        .collect()
}

#[test]
fn a_plain_name_binds_to_its_assignment_with_exact_spans() {
    let source = "value = 1\nprint(value)\n";
    assert_eq!(
        pairs(&names(source)),
        vec![(
            locate(source, "print(value)", "value", 0),
            locate(source, "value = 1", "value", 0)
        )]
    );
}

#[test]
fn an_augmented_assignment_target_resolves_to_the_earlier_binding() {
    let source = "n = 1\nn += 1\n";
    let edges = pairs(&names(source));
    assert!(
        edges.contains(&(locate(source, "n += 1", "n", 0), locate(source, "n = 1", "n", 0))),
        "{edges:?}"
    );
}

#[test]
fn a_definition_outside_the_file_yields_no_edge() {
    assert!(
        names("print(len('x'))\n").is_empty(),
        "builtins live in typeshed, not in the file"
    );
}

#[test]
fn an_import_binding_is_the_alias_or_the_first_segment() {
    let source = "import a.b as n\nfrom m import x as y\nimport p.q\nprint(n, y, p)\n";
    let edges = pairs(&names(source));
    for (used, binding) in [("n", "as n"), ("y", "as y")] {
        assert!(
            edges.contains(&(locate(source, "(n, y, p)", used, 0), locate(source, binding, used, 0))),
            "{used}: {edges:?}"
        );
    }
    assert!(
        edges.contains(&(locate(source, "(n, y, p)", "p", 0), locate(source, "p.q", "p", 0))),
        "an `import p.q` binds `p`: {edges:?}"
    );
}

#[test]
fn every_import_binding_matches_the_import_edge_local_start() {
    let _ = crate::lang::ensure_grammars();
    let source = "import a.b as n\nfrom m import x as y\nimport p.q\nprint(n, y, p)\n";
    let mut facts = crate::intel::model::FileResolvedRefs::new("python");
    crate::intel::stackgraph::populate_imports_exports("python", source.as_bytes(), &mut facts);
    if facts.imports.is_empty() {
        crate::testing::unavailable("BASEMIND_TEST_ALLOW_NO_GRAMMAR", "the python grammar is unavailable");
        return;
    }
    let starts: Vec<u32> = facts
        .imports
        .iter()
        .map(|import: &ImportEdge| import.local_start)
        .collect();
    for edge in names(source) {
        assert!(
            starts.contains(&edge.def_start),
            "the definition at {} is not an import's local_start {starts:?}",
            edge.def_start
        );
    }
}

#[test]
fn import_edges_and_ty_edges_agree_on_every_binding_in_both_directions() {
    let _ = crate::lang::ensure_grammars();
    let source = "import a.b as n\nfrom m import x as y\nimport p.q\nprint(n, y, p)\n";
    let mut facts = crate::intel::model::FileResolvedRefs::new("python");
    crate::intel::stackgraph::populate_imports_exports("python", source.as_bytes(), &mut facts);
    if facts.imports.is_empty() {
        crate::testing::unavailable("BASEMIND_TEST_ALLOW_NO_GRAMMAR", "the python grammar is unavailable");
        return;
    }
    let expected = [
        (locate(source, "(n, y, p)", "n", 0), locate(source, "as n", "n", 0)),
        (locate(source, "(n, y, p)", "y", 0), locate(source, "as y", "y", 0)),
        (locate(source, "(n, y, p)", "p", 0), locate(source, "p.q", "p", 0)),
    ];

    let mut edges = pairs(&names(source));
    edges.sort_unstable();
    let mut wanted = expected.to_vec();
    wanted.sort_unstable();
    assert_eq!(
        edges, wanted,
        "ty binds each use to the binding identifier of its import"
    );

    let mut local_starts: Vec<u32> = facts.imports.iter().map(|import| import.local_start).collect();
    local_starts.sort_unstable();
    let mut definition_starts: Vec<u32> = expected.iter().map(|(_, definition)| definition.0).collect();
    definition_starts.sort_unstable();
    assert_eq!(
        local_starts, definition_starts,
        "every ImportEdge::local_start is the definition span of the ty edge of its use, and no other import is recorded"
    );
}

#[test]
fn a_reused_database_gives_the_same_edges_as_a_fresh_one() {
    let first = "import os\nclass A:\n    pass\nx = A()\n";
    let second = "import json\ny = json.dumps({})\nz = y\n";
    let fresh = std::thread::spawn(move || names(second)).join().expect("fresh worker");
    let reused = std::thread::spawn(move || {
        names(first);
        names(second)
    })
    .join()
    .expect("reused worker");
    assert_eq!(fresh, reused);
}

#[test]
fn an_earlier_file_never_satisfies_a_later_import() {
    let outcome = std::thread::spawn(|| {
        names("def helper():\n    pass\n");
        names("from module import helper\nhelper()\n")
    })
    .join()
    .expect("worker");
    let source = "from module import helper\nhelper()\n";
    assert_eq!(
        pairs(&outcome),
        vec![(
            locate(source, "helper()", "helper", 0),
            locate(source, "import helper", "helper", 0)
        )],
        "the use binds to the import in its own file, never to a definition of the previous file"
    );
}

#[test]
fn trimming_drops_the_retained_estimate() {
    std::thread::spawn(|| {
        names("a = 1\n");
        assert!(TyNameEngine.retained_bytes() > 0);
        TyNameEngine.trim();
        assert_eq!(TyNameEngine.retained_bytes(), 0);
        assert!(
            names("a = 1\nb = a\n").len() == 1,
            "a trimmed worker rebuilds its database"
        );
    })
    .join()
    .expect("worker");
}

#[test]
fn non_utf8_source_degrades_as_non_utf8() {
    assert_eq!(TyNameEngine.resolve_names(&[0xff, 0xfe]), Err(DegradedReason::NonUtf8));
}

#[test]
fn an_oversized_file_degrades_as_a_node_cap() {
    let source = "x = 1\n".repeat(crate::intel::stackgraph::MAX_STACKGRAPH_BYTES / 6 + 1);
    assert_eq!(
        TyNameEngine.resolve_names(source.as_bytes()),
        Err(DegradedReason::NodeCap)
    );
}

#[test]
fn a_definition_range_is_narrowed_to_its_binding_identifier() {
    for (text, range, expected) in [
        ("import a.b", (7, 10), (7, 8)),
        ("import a.b as n", (14, 15), (14, 15)),
        ("x = 1", (0, 1), (0, 1)),
        ("x", (5, 9), (5, 9)),
    ] {
        assert_eq!(binding_identifier(text, range), expected, "{text:?}");
    }
}
