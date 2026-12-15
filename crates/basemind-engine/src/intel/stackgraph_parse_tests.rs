//! The neutralised retry of a C# file whose conditional compilation the grammar cannot parse.

use super::super::resolve_stackgraph;
use super::super::tests::grammar_unavailable;
use super::*;

#[test]
fn a_source_without_conditionals_is_left_alone() {
    assert_eq!(neutralize_conditionals("class A {}\n#region r\n#endregion\n"), None);
}

#[test]
fn directives_and_branches_after_the_first_become_blank_with_the_same_offsets() {
    let src = "a\n#if X\nb\n#elif Y\nc\n#else\nd\n#endif\ne\n";
    let neutral = neutralize_conditionals(src).expect("conditionals present");
    assert_eq!(neutral.len(), src.len());
    assert_eq!(
        neutral.lines().map(str::trim).collect::<Vec<_>>(),
        ["a", "", "b", "", "", "", "", "", "e"]
    );
}

#[test]
fn a_nested_conditional_inside_a_dropped_branch_is_dropped_with_it() {
    let src = "#if A\nx\n#else\n#if B\ny\n#else\nz\n#endif\nw\n#endif\nv\n";
    let neutral = neutralize_conditionals(src).expect("conditionals present");
    let kept: Vec<&str> = neutral.lines().map(str::trim).filter(|l| !l.is_empty()).collect();
    assert_eq!(kept, ["x", "v"]);
}

#[test]
fn multibyte_text_in_a_dropped_branch_keeps_the_byte_length() {
    let src = "#if A\nok\n#else\n// caf\u{e9} \u{1f600}\n#endif\n";
    let neutral = neutralize_conditionals(src).expect("conditionals present");
    assert_eq!(neutral.len(), src.len());
    assert!(neutral.is_ascii());
}

#[test]
fn indented_and_spaced_directives_are_recognised() {
    let neutral = neutralize_conditionals("  #  if X\nb\n\t#endif\n").expect("conditionals present");
    assert_eq!(neutral.trim(), "b");
}

#[test]
fn a_directive_inside_a_type_parameter_list_still_builds() {
    if grammar_unavailable("csharp") {
        return;
    }
    let src = "interface IBag<\n#if VARIANT\n    out\n#endif\n        T> where T : class\n{\n    T Item { get; }\n}\n\
               class Use { IBag<string> bag; }\n";
    let refs = resolve_stackgraph("csharp", src.as_bytes()).expect("the retry builds the file");
    assert!(!refs.intra.is_empty());
}

#[test]
fn a_conditional_switch_section_still_builds() {
    if grammar_unavailable("csharp") {
        return;
    }
    let src = "class C\n{\n    int F(object key)\n    {\n        switch (key)\n        {\n            case int i:\n                return i;\n\
               #if NEWER\n            case long l:\n                return (int)l;\n#endif\n            default:\n                return 0;\n        }\n    }\n}\n";
    let refs = resolve_stackgraph("csharp", src.as_bytes()).expect("the retry builds the file");
    assert!(!refs.intra.is_empty());
}

fn failure(reason: DegradedReason, cause: crate::intel::stackgraph::FailureCause, detail: &str) -> StackgraphFailure {
    StackgraphFailure {
        reason,
        cause,
        detail: detail.to_owned(),
    }
}

#[test]
fn a_retry_that_parsed_and_spent_a_budget_is_the_failure_reported() {
    use crate::intel::stackgraph::FailureCause;
    let first = failure(
        DegradedReason::Error,
        FailureCause::Other,
        "build_stack_graph_into: Error parsing source",
    );
    let retry = failure(
        DegradedReason::NodeCap,
        FailureCause::StitchCap,
        "find_all_complete_partial_paths cancelled",
    );
    let reported = failure_to_report(first, retry);
    assert_eq!(reported.cause, FailureCause::StitchCap);
    assert_eq!(reported.reason, DegradedReason::NodeCap);
}

#[test]
fn a_retry_that_still_fails_to_parse_reports_the_first_failure() {
    use crate::intel::stackgraph::FailureCause;
    let first = failure(
        DegradedReason::Error,
        FailureCause::Other,
        "build_stack_graph_into: Error parsing source (first)",
    );
    let retry = failure(
        DegradedReason::Error,
        FailureCause::Other,
        "build_stack_graph_into: Error parsing source (retry)",
    );
    assert!(failure_to_report(first, retry).detail.ends_with("(first)"));
}

#[test]
fn a_retry_that_hits_an_engine_error_is_reported_as_that_error() {
    use crate::intel::stackgraph::FailureCause;
    let first = failure(
        DegradedReason::Error,
        FailureCause::Other,
        "build_stack_graph_into: Error parsing source",
    );
    let retry = failure(
        DegradedReason::Error,
        FailureCause::Other,
        "build_stack_graph_into: Error executing edge",
    );
    assert!(failure_to_report(first, retry).detail.contains("Error executing edge"));
}
