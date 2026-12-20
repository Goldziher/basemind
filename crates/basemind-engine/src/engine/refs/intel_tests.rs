//! The position and span helpers behind `code_refs` relation `definition`.

use super::*;

#[test]
fn line_col_to_offset_maps_positions() {
    let src = b"const count = 1;\nreturn count;\n";
    assert_eq!(line_col_to_offset(src, 1, 6), Some(6));
    let second = (src.iter().position(|&b| b == b'\n').unwrap() + 1 + "return ".len()) as u32;
    assert_eq!(line_col_to_offset(src, 2, 7), Some(second));
    assert_eq!(line_col_to_offset(src, 9, 0), None);
    assert_eq!(
        line_col_to_offset(src, 1, 17),
        None,
        "col past EOL must be None, not next line"
    );
    assert_eq!(line_col_to_offset(src, 1, 16), Some(16));
}

#[test]
fn identifier_at_reads_the_token() {
    let src = b"const count = 1;";
    assert_eq!(identifier_at(src, 6), "count");
    assert_eq!(identifier_at(b"let a_1$ = 2;", 4), "a_1$");
    assert_eq!(identifier_at(src, 5), "");
    assert_eq!(identifier_at(src, 999), "");
}

#[test]
fn offset_to_line_col_roundtrips() {
    let src = b"a\nbb\nccc";
    assert_eq!(offset_to_line_col(src, 0), (1, 0));
    assert_eq!(offset_to_line_col(src, 2), (2, 0));
    assert_eq!(offset_to_line_col(src, 5), (3, 0));
    assert_eq!(offset_to_line_col(src, 999), (3, 3));
}

#[test]
fn containing_edge_respects_spans() {
    let zero_width = ResolvedEdge {
        use_start: 10,
        use_end: 10,
        def_start: 0,
        def_end: 0,
    };
    assert!(containing_edge(std::slice::from_ref(&zero_width), 10).is_some());
    assert!(containing_edge(std::slice::from_ref(&zero_width), 11).is_none());

    let spanned = ResolvedEdge {
        use_start: 20,
        use_end: 25,
        def_start: 0,
        def_end: 5,
    };
    assert!(containing_edge(std::slice::from_ref(&spanned), 20).is_some());
    assert!(containing_edge(std::slice::from_ref(&spanned), 24).is_some());
    assert!(containing_edge(std::slice::from_ref(&spanned), 25).is_none());
}

#[test]
fn a_degraded_file_is_noted_with_its_reason_and_engine() {
    assert_eq!(
        degraded_note(Some(ResolveEngine::Locals), Some(DegradedReason::NodeCap)).as_deref(),
        Some("resolution degraded for this file: node_cap (engine: locals)")
    );
    assert_eq!(
        degraded_note(None, Some(DegradedReason::NonUtf8)).as_deref(),
        Some("resolution degraded for this file: non_utf8 (engine: none)")
    );
}

#[test]
fn a_file_the_preferred_engine_resolved_gets_no_note() {
    assert_eq!(degraded_note(Some(ResolveEngine::Stackgraph), None), None);
    assert_eq!(degraded_note(None, None), None);
}

#[test]
fn a_component_fallback_is_appended_to_the_definition_note() {
    let fallback = "component `resolver-python` is not installed; run `basemind component install resolver-python`";
    let cases = [
        (None, None, None),
        (Some("a"), None, Some("a".to_owned())),
        (None, Some(fallback), Some(fallback.to_owned())),
        (Some("a"), Some(fallback), Some(format!("a; {fallback}"))),
    ];
    for (note, component, expected) in cases {
        assert_eq!(
            with_component_fallback(note.map(str::to_owned), component.map(str::to_owned)),
            expected
        );
    }
}

#[test]
fn a_ty_resolved_file_names_ty_and_the_reason_the_rules_gave_up() {
    for (engine, reason, note) in [
        (
            ResolveEngine::Ty,
            DegradedReason::NodeCap,
            "resolution degraded for this file: node_cap (engine: ty)",
        ),
        (
            ResolveEngine::Ty,
            DegradedReason::Error,
            "resolution degraded for this file: error (engine: ty)",
        ),
        (
            ResolveEngine::TyStackgraph,
            DegradedReason::Timeout,
            "resolution degraded for this file: timeout (engine: ty_stackgraph)",
        ),
    ] {
        assert_eq!(degraded_note(Some(engine), Some(reason)).as_deref(), Some(note));
    }
}

#[test]
fn a_file_both_ty_and_the_rules_resolved_gets_no_note() {
    assert_eq!(degraded_note(Some(ResolveEngine::TyStackgraph), None), None);
    assert_eq!(degraded_note(Some(ResolveEngine::Ty), None), None);
}

#[cfg(feature = "code-intel-ty")]
mod hybrid {
    use super::*;
    use crate::config::PythonResolver;
    use crate::intel::model::{FileResolvedRefs, GiveUp};
    use crate::intel::python_hybrid::{NameEngine, Sides, resolve_with};

    struct NoNames;

    impl NameEngine for NoNames {
        fn resolve_names(&self, _: &[u8]) -> Result<Vec<ResolvedEdge>, DegradedReason> {
            Ok(Vec::new())
        }
    }

    struct Failing;

    impl NameEngine for Failing {
        fn resolve_names(&self, _: &[u8]) -> Result<Vec<ResolvedEdge>, DegradedReason> {
            Err(DegradedReason::Timeout)
        }
    }

    fn rules_give_up(_: &[u8]) -> Result<FileResolvedRefs, GiveUp> {
        Err(GiveUp {
            reason: DegradedReason::NodeCap,
            cause: Some("step_cap"),
            detail: None,
        })
    }

    fn rules_answer(_: &[u8]) -> Result<FileResolvedRefs, GiveUp> {
        let mut facts = FileResolvedRefs::new("python");
        facts.engine = Some(ResolveEngine::Stackgraph);
        Ok(facts)
    }

    fn empty(_: &[u8]) -> FileResolvedRefs {
        FileResolvedRefs::new("python")
    }

    fn no_attributes(_: &[u8]) -> Result<Vec<(u32, u32)>, DegradedReason> {
        Ok(Vec::new())
    }

    fn sides(stackgraph: fn(&[u8]) -> Result<FileResolvedRefs, GiveUp>) -> Sides {
        Sides {
            stackgraph,
            imports: empty,
            locals: empty,
            attribute_uses: no_attributes,
        }
    }

    #[test]
    fn the_definition_note_of_a_hybrid_file_whose_stack_graph_degraded_names_ty_and_node_cap() {
        let facts = resolve_with(PythonResolver::Hybrid, Some(&NoNames), b"", &sides(rules_give_up));
        assert_eq!(
            degraded_note(facts.engine, facts.degraded_reason).as_deref(),
            Some("resolution degraded for this file: node_cap (engine: ty)")
        );
    }

    #[test]
    fn the_definition_note_of_a_hybrid_file_whose_ty_degraded_names_the_rules_and_the_reason() {
        let facts = resolve_with(PythonResolver::Hybrid, Some(&Failing), b"", &sides(rules_answer));
        assert_eq!(
            degraded_note(facts.engine, facts.degraded_reason).as_deref(),
            Some("resolution degraded for this file: timeout (engine: stackgraph)")
        );
    }

    #[test]
    fn a_hybrid_file_both_engines_answered_has_no_definition_note() {
        let facts = resolve_with(PythonResolver::Hybrid, Some(&NoNames), b"", &sides(rules_answer));
        assert_eq!(facts.engine, Some(ResolveEngine::TyStackgraph));
        assert_eq!(degraded_note(facts.engine, facts.degraded_reason), None);
    }
}
