use super::*;

fn grammar_missing(lang: LangId) -> bool {
    let _ = crate::lang::ensure_grammars();
    if crate::lang::language(lang).is_ok() {
        return false;
    }
    crate::testing::unavailable(
        "BASEMIND_TEST_ALLOW_NO_GRAMMAR",
        &format!("the {lang} grammar is unavailable"),
    );
    true
}

fn one_long_line(bytes: usize) -> String {
    "x = 1; ".repeat(bytes / 7 + 1)
}

fn many_short_lines(bytes: usize) -> String {
    "a = 1\n".repeat(bytes / 6 + 1)
}

#[test]
fn skip_rule_separates_hand_written_from_large_and_minified() {
    let dense_but_wrapped = "y = 1\n".repeat(MINIFIED_MIN_BYTES);
    let wide_lines = format!("{}\n", "z".repeat(MINIFIED_AVG_LINE_BYTES + 500)).repeat(8);
    let cases: Vec<(&str, String, bool)> = vec![
        ("empty", String::new(), false),
        ("small hand-written", "def f(a):\n    return a\n".to_string(), false),
        ("short file with a long line", one_long_line(2_000), false),
        (
            "many short lines at the size limit",
            many_short_lines(MAX_STACKGRAPH_BYTES - 6),
            false,
        ),
        ("many short lines under the size limit", dense_but_wrapped, false),
        (
            "over the size limit",
            many_short_lines(MAX_STACKGRAPH_BYTES + 100),
            true,
        ),
        ("one minified line", one_long_line(MINIFIED_LINE_BYTES + 1_000), true),
        ("wide average line", wide_lines, true),
    ];
    for (name, src, expected) in cases {
        assert_eq!(skips_stackgraph(&src), expected, "{name} ({} bytes)", src.len());
    }
}

#[test]
fn large_and_minified_files_fall_back_and_are_counted() {
    for (name, src) in [
        ("minified", one_long_line(MINIFIED_LINE_BYTES * 2)),
        ("large", many_short_lines(MAX_STACKGRAPH_BYTES + 6)),
    ] {
        let before = snapshot_stats();
        assert!(
            resolve_stackgraph("python", src.as_bytes()).is_none(),
            "{name} source must fall back to the locals engine"
        );
        let after = snapshot_stats();
        assert!(
            after.fallback_large > before.fallback_large,
            "{name} source must be counted as a large fallback"
        );
    }
}

const PYTHON_SAMPLES: &[&str] = &[
    "from m import x\nX = 1\ndef f():\n    x = 2\n    return x\n",
    "def first(a):\n    return a\ndef second(a, b):\n    return a + b + first(a)\n",
    "import os\nclass K:\n    def m(self, v):\n        return [v for v in range(3)] + [os.sep]\n",
];

const JAVA_SAMPLES: &[&str] = &[
    "class C {\n  private int v = 1;\n  int m() {\n    int v = 2;\n    return v;\n  }\n}\n",
    "import a.b.Foo;\nclass D {\n  void g() { Foo f = null; f.h(); }\n  void h() { g(); }\n}\n",
];

fn samples() -> Vec<(LangId, &'static str)> {
    PYTHON_SAMPLES
        .iter()
        .map(|s| ("python", *s))
        .chain(JAVA_SAMPLES.iter().map(|s| ("java", *s)))
        .collect()
}

/// The admission wrapper and the skip rule must not change a resolved file's edges: compare
/// against the bare build-and-stitch path with no admission.
#[test]
fn admitted_resolution_matches_the_unadmitted_reference() {
    for (lang, src) in samples() {
        if grammar_missing(lang) {
            return;
        }
        let engine = engine(lang).expect("engine builds");
        let (reference, _tree) = resolve_intra(&engine, lang, src).expect("reference resolves");
        assert!(!reference.is_empty(), "{lang} sample must have edges: {src:?}");
        let admitted = resolve_stackgraph(lang, src.as_bytes()).expect("admitted resolves");
        assert_eq!(
            format!("{reference:?}"),
            format!("{:?}", admitted.intra),
            "{lang}: {src:?}"
        );
    }
}

/// Resolving different files back to back, repeatedly and from several threads, never leaks one
/// file's state into the next.
#[test]
fn repeated_resolves_of_different_files_are_identical() {
    let all = samples();
    if all.iter().any(|&(lang, _)| grammar_missing(lang)) {
        return;
    }
    let render = |lang: LangId, src: &str| {
        let refs = resolve_stackgraph(lang, src.as_bytes()).expect("resolves");
        format!("{:?}|{:?}|{:?}", refs.intra, refs.imports, refs.exports)
    };
    let first: Vec<String> = all.iter().map(|&(l, s)| render(l, s)).collect();
    std::thread::scope(|scope| {
        let handles: Vec<_> = (0..4)
            .map(|offset| {
                let all = &all;
                let first = &first;
                scope.spawn(move || {
                    for round in 0..3 {
                        for i in 0..all.len() {
                            let k = (i + offset + round) % all.len();
                            let (lang, src) = all[k];
                            assert_eq!(render(lang, src), first[k], "sample {k} drifted");
                        }
                    }
                })
            })
            .collect();
        for h in handles {
            h.join().expect("worker");
        }
    });
}

#[test]
fn a_spent_budget_is_classified_by_the_cap_that_tripped() {
    // A count-cancelled poll leaves `MAX + 2` in its counter; `MAX + 1` is a poll the clock cancelled.
    use std::sync::atomic::Ordering::Relaxed;
    let classify = |prepare: fn(&Deadline)| {
        let deadline = Deadline::start(std::time::Duration::from_secs(3600));
        prepare(&deadline);
        let failure = deadline.failure(String::new());
        (failure.reason, failure.cause)
    };
    assert_eq!(classify(|_| {}), (DegradedReason::Error, FailureCause::Other));
    assert_eq!(
        classify(|d| d.steps.store(MAX_STEPS + 2, Relaxed)),
        (DegradedReason::NodeCap, FailureCause::StepCap)
    );
    assert_eq!(
        classify(|d| d.phases.store(MAX_STITCH_PHASES + 2, Relaxed)),
        (DegradedReason::NodeCap, FailureCause::StitchCap)
    );
    assert_eq!(
        classify(|d| d.paths.store(MAX_PARTIAL_PATHS + 1, Relaxed)),
        (DegradedReason::NodeCap, FailureCause::PathCap)
    );
    let expired = Deadline::start(std::time::Duration::ZERO);
    std::thread::sleep(std::time::Duration::from_millis(2));
    let timed_out = expired.failure(String::new());
    assert_eq!(
        (timed_out.reason, timed_out.cause),
        (DegradedReason::Timeout, FailureCause::Deadline)
    );
}

#[test]
fn files_the_engine_skips_report_why() {
    assert_eq!(
        resolve_stackgraph_detailed("python", &[0xff, 0xfe, 0x00]).unwrap_err(),
        DegradedReason::NonUtf8
    );
    let large = many_short_lines(MAX_STACKGRAPH_BYTES + 6);
    assert_eq!(
        resolve_stackgraph_detailed("python", large.as_bytes()).unwrap_err(),
        DegradedReason::NodeCap
    );
}

#[test]
fn a_degraded_file_records_the_cause_the_build_failed_with() {
    use crate::intel::resolve::resolve_file;

    if grammar_missing("java") {
        return;
    }
    let large = many_short_lines(MAX_STACKGRAPH_BYTES + 6);
    let refs = resolve_file("java", std::path::Path::new("Big.java"), large.as_bytes(), true);
    assert_eq!(refs.degraded_reason, Some(DegradedReason::NodeCap));
    assert_eq!(refs.degraded_cause.as_deref(), Some("too_large"));
    assert!(
        refs.degraded_detail
            .as_deref()
            .is_some_and(|detail| detail.contains("too large or minified")),
        "{:?}",
        refs.degraded_detail
    );

    let refs = resolve_file("java", std::path::Path::new("Bad.java"), &[0xff, 0xfe, 0x00], true);
    assert_eq!(refs.degraded_cause.as_deref(), Some("non_utf8"));

    let refs = resolve_file(
        "java",
        std::path::Path::new("Ok.java"),
        b"class A { int x; int y() { return x; } }",
        true,
    );
    assert_eq!((refs.degraded_reason, refs.degraded_cause), (None, None));
}

#[test]
fn diagnosed_failures_carry_the_detail_behind_the_reason() {
    let non_utf8 = resolve_stackgraph_diagnosed("python", &[0xff, 0xfe, 0x00]).unwrap_err();
    assert_eq!(non_utf8.reason, DegradedReason::NonUtf8);
    assert_eq!(non_utf8.cause, FailureCause::NonUtf8);
    assert!(
        non_utf8.detail.starts_with("source is not UTF-8"),
        "{}",
        non_utf8.detail
    );

    let large = many_short_lines(MAX_STACKGRAPH_BYTES + 6);
    let capped = resolve_stackgraph_diagnosed("python", large.as_bytes()).unwrap_err();
    assert_eq!(capped.reason, DegradedReason::NodeCap);
    assert_eq!(capped.cause, FailureCause::TooLarge);
    assert!(capped.detail.contains("too large or minified"), "{}", capped.detail);
}

#[test]
fn first_syntax_error_locates_the_broken_node() {
    if grammar_missing("python") {
        return;
    }
    assert_eq!(parse::first_syntax_error("python", b"x = 1\ny = 2\n"), None);
    let located = parse::first_syntax_error("python", b"x = 1\ny = (\n").expect("a parse error");
    assert!(located.starts_with("2:") || located.starts_with("3:"), "{located}");
}

#[test]
fn a_recorded_detail_is_one_line_cut_at_a_character_boundary() {
    assert_eq!(bounded_detail("steps=1 phases=2\nsecond line"), "steps=1 phases=2");
    assert_eq!(bounded_detail(""), "");
    let long = "é".repeat(MAX_RECORDED_DETAIL);
    let cut = bounded_detail(&long);
    assert_eq!(cut.len(), MAX_RECORDED_DETAIL);
    assert!(cut.chars().all(|c| c == 'é'));
}
