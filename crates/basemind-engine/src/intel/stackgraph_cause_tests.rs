use super::*;

#[test]
fn an_empty_counter_summarises_as_none() {
    let counts = CauseCounts::default();
    assert_eq!(counts.summary(), "none");
    assert_eq!(counts.total(), 0);
    assert_eq!(counts.count(FailureCause::StepCap), 0);
}

#[test]
fn counts_accumulate_per_cause_in_a_stable_order() {
    let mut counts = CauseCounts::default();
    for cause in [
        FailureCause::StepCap,
        FailureCause::TooLarge,
        FailureCause::StepCap,
        FailureCause::SyntaxError,
    ] {
        counts.record(cause);
    }
    assert_eq!(counts.count(FailureCause::StepCap), 2);
    assert_eq!(counts.count(FailureCause::TooLarge), 1);
    assert_eq!(counts.count(FailureCause::PathCap), 0);
    assert_eq!(counts.total(), 4);
    assert_eq!(counts.summary(), "too_large=1 step_cap=2 syntax_error=1");
}

#[test]
fn every_cause_has_a_distinct_name() {
    let all = [
        FailureCause::TooLarge,
        FailureCause::StepCap,
        FailureCause::StitchCap,
        FailureCause::PathCap,
        FailureCause::Deadline,
        FailureCause::SyntaxError,
        FailureCause::NonUtf8,
        FailureCause::Unsupported,
        FailureCause::Other,
    ];
    let names: std::collections::BTreeSet<_> = all.iter().map(|c| c.as_str()).collect();
    assert_eq!(names.len(), all.len());
}
