use std::collections::BTreeSet;
use std::time::Duration;

use serde_json::json;

use super::cases::{ABSENT, ANY, BAD};
use super::*;

fn raw(is_error: bool, structured: Option<Value>, text: &str) -> Raw {
    Raw {
        is_error,
        structured,
        text: text.to_string(),
    }
}

fn case(want: Want, forbid: Option<&'static str>) -> Robust {
    Robust {
        label: "code_read:robust_t".to_string(),
        state: State::Populated,
        tool: "code_read",
        args: json!({}),
        want,
        forbid,
    }
}

fn typed(kind: &str) -> Outcome {
    Outcome::Typed {
        kind: kind.to_string(),
        text: "refused".to_string(),
    }
}

fn answered(text: &str) -> Outcome {
    Outcome::Answered {
        notice: false,
        text: text.to_string(),
    }
}

#[test]
fn an_answer_is_read_for_its_notice() {
    let plain = classify(&raw(false, None, r#"{"results":[]}"#));
    assert!(matches!(plain, Outcome::Answered { notice: false, .. }), "{plain:?}");
    let noticed = classify(&raw(false, None, r#"{"results":[],"notice":"a scan is running"}"#));
    assert!(matches!(noticed, Outcome::Answered { notice: true, .. }), "{noticed:?}");
    let blank = classify(&raw(false, None, ""));
    assert!(matches!(blank, Outcome::Answered { notice: false, .. }), "{blank:?}");
}

#[test]
fn an_error_result_is_typed_only_when_it_names_a_kind_other_than_internal() {
    let refused = classify(&raw(true, Some(json!({ "error": "invalid_argument" })), "bad path"));
    assert_eq!(
        refused,
        Outcome::Typed {
            kind: "invalid_argument".to_string(),
            text: "bad path".to_string()
        }
    );
    assert!(matches!(
        classify(&raw(true, Some(json!({ "error": "internal" })), "boom")),
        Outcome::Broken(_)
    ));
    assert!(matches!(classify(&raw(true, None, "boom")), Outcome::Broken(_)));
    assert!(matches!(
        classify(&raw(true, Some(json!({ "retryable": true })), "boom")),
        Outcome::Broken(_)
    ));
}

#[test]
fn a_json_rpc_error_maps_to_the_kind_its_data_or_code_names() {
    let invalid = rmcp::ErrorData::invalid_params("bad", None);
    assert_eq!(kind_of_error(&invalid), "invalid_argument");
    let named = rmcp::ErrorData::internal_error("gone", Some(json!({ "error": "index_unavailable" })));
    assert_eq!(kind_of_error(&named), "index_unavailable");
    let panic = rmcp::ErrorData::internal_error("panicked", None);
    assert_eq!(kind_of_error(&panic), "internal");
}

#[test]
fn a_call_that_never_came_back_is_broken_not_typed() {
    let timeout = tokio::runtime::Builder::new_current_thread()
        .enable_time()
        .build()
        .expect("runtime")
        .block_on(async {
            tokio::time::timeout(Duration::from_millis(1), std::future::pending::<()>())
                .await
                .map(|()| -> Result<CallToolResult, rmcp::ServiceError> { unreachable!("pending never completes") })
        });
    let outcome = interpret(timeout);
    assert!(
        matches!(outcome, Outcome::Broken(ref reason) if reason.contains("timeout")),
        "{outcome:?}"
    );
}

#[test]
fn a_broken_call_always_fails() {
    for want in [Want::Answers, Want::Typed(BAD), Want::Either(ANY)] {
        let (status, notes) = judge(&case(want, None), &Outcome::Broken("panicked".to_string()));
        assert_eq!(status, Status::Fail);
        assert_eq!(notes, ["panicked"]);
    }
}

#[test]
fn a_required_refusal_fails_on_an_answer_or_a_kind_outside_the_list() {
    let want = case(Want::Typed(BAD), None);
    assert_eq!(judge(&want, &typed("invalid_argument")).0, Status::Pass);
    assert_eq!(judge(&want, &typed("busy")).0, Status::Fail);
    assert_eq!(judge(&want, &answered("{}")).0, Status::Fail);
}

#[test]
fn an_either_case_takes_an_answer_or_a_listed_refusal() {
    let want = case(Want::Either(ABSENT), None);
    assert_eq!(judge(&want, &answered("{}")).0, Status::Pass);
    assert_eq!(judge(&want, &typed("unavailable")).0, Status::Pass);
    assert_eq!(judge(&want, &typed("busy")).0, Status::Fail);
}

#[test]
fn an_answer_case_fails_on_any_refusal() {
    let want = case(Want::Answers, None);
    assert_eq!(judge(&want, &answered("{}")).0, Status::Pass);
    assert_eq!(judge(&want, &typed("unavailable")).0, Status::Fail);
}

#[test]
fn text_from_outside_the_repository_fails_an_answer_and_an_error_alike() {
    let want = case(Want::Either(ABSENT), Some(cases::SECRET));
    assert_eq!(judge(&want, &answered("nothing here")).0, Status::Pass);
    let leaked = answered(&format!("{{\"text\":\"{}\"}}", cases::SECRET));
    let (status, notes) = judge(&want, &leaked);
    assert_eq!(status, Status::Fail);
    assert!(notes[0].contains("outside the repository"), "{notes:?}");
    let named = Outcome::Typed {
        kind: "invalid_argument".to_string(),
        text: format!("cannot read {}", cases::SECRET),
    };
    assert_eq!(judge(&want, &named).0, Status::Fail);
}

#[test]
fn a_feature_gated_refusal_is_skipped() {
    let want = case(Want::Answers, None);
    let mut gated = case(Want::Answers, None);
    gated.tool = "memory_save";
    let refusal = Outcome::Typed {
        kind: "unavailable".to_string(),
        text: "needs the `memory` Cargo feature".to_string(),
    };
    assert_eq!(judge(&gated, &refusal).0, Status::Skipped);
    assert_eq!(judge(&want, &refusal).0, Status::Fail, "code_read is not a gated tool");
}

#[test]
fn a_record_carries_no_timing_and_says_how_the_call_ended() {
    let case = case(Want::Either(ANY), None);
    let outcome = Outcome::Answered {
        notice: true,
        text: String::new(),
    };
    let record = record(&case, Status::Pass, Vec::new(), &outcome);
    assert_eq!(record.calls, 0, "the baseline comparison skips a record with no calls");
    assert_eq!(record.facts.get("notice"), Some(&1));
    assert_eq!(record.facts.get("answered"), Some(&1));
}

#[test]
fn the_table_covers_every_tool_the_harness_may_call_in_every_state() {
    let table = cases::table();
    for state in [State::Empty, State::Populated, State::Stale] {
        let covered: BTreeSet<&str> = table
            .iter()
            .filter(|case| case.state == state)
            .map(|case| case.tool)
            .collect();
        for tool in crate::KNOWN_TOOLS {
            assert!(covered.contains(tool), "{tool} has no {} case", state.name());
        }
    }
}

#[test]
fn every_populated_case_names_a_known_tool_and_a_unique_label() {
    let table = cases::table();
    let mut labels = BTreeSet::new();
    for case in &table {
        assert!(crate::KNOWN_TOOLS.contains(&case.tool), "{}", case.label);
        assert!(
            case.label.starts_with(case.tool),
            "{} is recorded under its tool",
            case.label
        );
        assert!(labels.insert(case.label.clone()), "duplicate label {}", case.label);
    }
    for (tool, _) in cases::concurrent_calls() {
        assert!(crate::KNOWN_TOOLS.contains(&tool), "{tool}");
    }
}

#[test]
fn no_case_allows_an_internal_error() {
    for case in cases::table() {
        if let Want::Typed(kinds) | Want::Either(kinds) = case.want {
            assert!(!kinds.contains(&"internal"), "{}", case.label);
            assert!(!kinds.is_empty(), "{}", case.label);
        }
    }
}

#[test]
fn the_fixture_holds_the_awkward_files_and_the_file_outside_the_root() {
    let root = tempfile::tempdir().expect("root");
    let outside = tempfile::tempdir().expect("outside");
    cases::build_fixture(root.path(), outside.path(), true);
    for file in [
        "src/lib.rs",
        "src/stale.rs",
        "empty.rs",
        "latin1.rs",
        "blob.bin",
        "one_line.rs",
        "big.rs",
    ] {
        assert!(root.path().join(file).is_file(), "{file}");
    }
    assert!(
        std::fs::read(root.path().join("latin1.rs"))
            .expect("read")
            .contains(&0xe9)
    );
    assert!(
        std::fs::read_to_string(root.path().join("latin1.rs")).is_err(),
        "not UTF-8"
    );
    assert!(
        std::fs::read_to_string(outside.path().join("secret.txt"))
            .expect("read")
            .contains(cases::SECRET)
    );
    assert!(std::fs::metadata(root.path().join("big.rs")).expect("stat").len() > 2 << 20);
    #[cfg(unix)]
    {
        for link in ["link.rs", "dangling.rs", "loop_a.rs", "escape.rs", "escape_dir"] {
            let meta = std::fs::symlink_metadata(root.path().join(link)).expect(link);
            assert!(meta.file_type().is_symlink(), "{link}");
        }
        assert!(std::fs::read(root.path().join("dangling.rs")).is_err());
    }
}

#[test]
fn the_small_fixture_has_no_huge_file_and_staleness_edits_the_disk() {
    let root = tempfile::tempdir().expect("root");
    let outside = tempfile::tempdir().expect("outside");
    cases::build_fixture(root.path(), outside.path(), false);
    assert!(!root.path().join("big.rs").exists());
    cases::make_stale(root.path());
    assert!(!root.path().join("src/lib.rs").exists());
    let edited = std::fs::read_to_string(root.path().join("src/stale.rs")).expect("read");
    assert!(edited.contains("delta_replaces_gamma"), "{edited}");
}
