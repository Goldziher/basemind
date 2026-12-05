use serde_json::json;

use super::*;

fn record(label: &str, facts: &[(&str, u64)]) -> VerbRecord {
    VerbRecord {
        label: label.to_string(),
        tool: "code_refs".to_string(),
        status: Status::Pass,
        calls: 1,
        p50_us: 0,
        p95_us: 0,
        true_positives: 0,
        missed: 0,
        spurious: 0,
        notes: Vec::new(),
        facts: facts.iter().map(|(key, value)| (key.to_string(), *value)).collect(),
    }
}

fn set(items: &[&str]) -> BTreeSet<String> {
    items.iter().map(|item| item.to_string()).collect()
}

#[test]
fn percentile_is_the_nearest_rank() {
    let samples: Vec<u128> = (1..=20).collect();
    assert_eq!(percentile(&samples, 50), 10);
    assert_eq!(percentile(&samples, 95), 19);
    assert_eq!(percentile(&samples, 100), 20);
    assert_eq!(percentile(&[7], 95), 7);
    assert_eq!(percentile(&[], 50), 0);
}

#[test]
fn a_closed_comparison_counts_misses_and_extras_and_an_open_one_only_misses() {
    let expected = set(&["a:1", "b:2"]);
    let found = set(&["a:1", "c:3"]);
    let closed = Judgement::compare(&expected, &found, true);
    assert_eq!((closed.true_positives, closed.missed, closed.spurious), (1, 1, 1));
    assert!(closed.failed());
    let open = Judgement::compare(&expected, &found, false);
    assert_eq!((open.true_positives, open.missed, open.spurious), (1, 1, 0));
    let exact = Judgement::compare(&expected, &expected, true);
    assert!(!exact.failed());
}

#[test]
fn symbol_rows_split_a_row_into_path_line_and_text() {
    let body = json!({ "results": ["src/a.rs:12: fn open()", "src/b.rs:3: struct Open", "garbage"] });
    assert_eq!(
        symbol_rows(&body),
        [
            ("src/a.rs".to_string(), 12, "fn open()".to_string()),
            ("src/b.rs".to_string(), 3, "struct Open".to_string()),
        ]
    );
    assert!(symbol_rows(&json!({})).is_empty());
}

#[test]
fn grep_hits_keep_match_rows_and_drop_context_rows() {
    let body = json!({
        "hits": {
            "src/a.rs": { "open": ["3: fn open() {", "4- context"], "": ["9: // open"] },
            "src/b.rs": ["1: open"],
        }
    });
    assert_eq!(grep_hits(&body), set(&["src/a.rs:3", "src/a.rs:9", "src/b.rs:1"]));
}

#[test]
fn a_call_site_without_a_resolution_has_the_pages_default_and_a_bare_page_is_name_only() {
    let graded = json!({
        "resolution_default": "same_file",
        "hits": { "src/a.rs": [{ "line": 4 }, { "line": 9, "resolution": "imported" }] },
    });
    assert_eq!(
        ref_rows(&graded),
        [
            ("src/a.rs".to_string(), 4, "same_file".to_string()),
            ("src/a.rs".to_string(), 9, "imported".to_string()),
        ]
    );
    let bare = json!({ "hits": { "src/a.rs": [{ "line": "7" }] } });
    assert_eq!(ref_rows(&bare), [("src/a.rs".to_string(), 7, "name_only".to_string())]);
}

#[test]
fn file_paths_read_strings_and_objects() {
    let body = json!({ "files": ["a.rs", { "path": "b.rs", "lines": 3 }, 4] });
    assert_eq!(file_paths(&body), ["a.rs", "b.rs"]);
}

#[test]
fn a_name_only_fallback_needs_a_pinned_answer_that_grades_the_call() {
    let mut records = vec![
        record(UNPINNED, &[("resolution.name_only", 4)]),
        record(PINNED, &[("resolution.same_file", 2)]),
    ];
    assert_eq!(flag_name_only_fallbacks(&mut records), 4);
    assert_eq!(records[0].facts.get("name_only_fallbacks"), Some(&4));

    let mut ungraded = vec![
        record(UNPINNED, &[("resolution.name_only", 4)]),
        record(PINNED, &[("resolution.name_only", 4)]),
    ];
    assert_eq!(flag_name_only_fallbacks(&mut ungraded), 0, "no scoped answer exists");
    assert_eq!(flag_name_only_fallbacks(&mut []), 0);
}

#[test]
fn a_refused_call_is_a_pass_only_when_a_refusal_was_expected() {
    let refused = Answer {
        body: None,
        error: "is_error: invalid_argument".to_string(),
        elapsed: Duration::ZERO,
    };
    let case = Case::new("t", "code_read", json!({}), Expect::Refused);
    assert_eq!(judge(&case, &refused).0, Status::Pass);
    let answers = Case::new("t", "code_read", json!({}), Expect::Answers);
    assert_eq!(judge(&answers, &refused).0, Status::Fail);

    let answered = Answer {
        body: Some(json!({})),
        error: String::new(),
        elapsed: Duration::ZERO,
    };
    assert_eq!(judge(&case, &answered).0, Status::Fail);
    assert_eq!(judge(&answers, &answered).0, Status::Pass);
}

#[test]
fn a_feature_gated_refusal_is_skipped_not_failed() {
    let gated = Answer {
        body: None,
        error: "is_error: needs the `memory` Cargo feature".to_string(),
        elapsed: Duration::ZERO,
    };
    let case = Case::new("memory_save", "memory_save", json!({}), Expect::Answers);
    assert_eq!(judge(&case, &gated).0, Status::Skipped);
    let code = Case::new("code_read", "code_read", json!({}), Expect::Answers);
    assert_eq!(judge(&code, &gated).0, Status::Fail);
}

#[test]
fn every_tool_in_the_table_is_one_the_harness_may_call() {
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
    for case in cases::table(root) {
        assert!(
            super::super::KNOWN_TOOLS.contains(&case.tool) || super::super::CLI_TOOLS.contains(&case.tool),
            "{}: {}",
            case.label,
            case.tool
        );
        assert!(
            case.label.starts_with(case.tool),
            "{} is recorded under its tool",
            case.label
        );
    }
}
