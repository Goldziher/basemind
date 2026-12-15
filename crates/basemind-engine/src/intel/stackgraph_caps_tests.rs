//! The per-language step and stitch-phase caps.

use std::sync::atomic::Ordering::Relaxed;

use super::super::{STITCH_PHASE_CHECK, STITCH_PHASE_WORK};
use super::*;

#[test]
fn csharp_and_java_get_two_and_a_half_times_the_default_caps() {
    for lang in ["csharp", "java"] {
        let caps = caps_for(lang);
        assert_eq!(caps.steps, MAX_STEPS * 5 / 2, "{lang} steps");
        assert_eq!(caps.phases, MAX_STITCH_PHASES * 5 / 2, "{lang} phases");
    }
}

#[test]
fn other_languages_keep_the_default_caps() {
    for lang in [
        "go",
        "python",
        "bash",
        "starlark",
        "hcl",
        "terraform",
        "proto",
        "kotlin",
        "cpp",
        "c",
        "rust",
    ] {
        assert_eq!(caps_for(lang), Caps::DEFAULT, "{lang}");
    }
}

#[test]
fn the_larger_phase_cap_keeps_the_extension_work_in_the_low_millions() {
    let work = STITCH_PHASE_WORK.saturating_mul(caps_for("csharp").phases);
    assert!(work < 4_000_000, "extension work per file: {work}");
}

#[test]
fn a_csharp_deadline_runs_past_the_default_phase_cap_and_stops_at_its_own() {
    let deadline = Deadline::start_for(std::time::Duration::from_secs(3600), "csharp");
    let cap = caps_for("csharp").phases;
    assert!(cap > MAX_STITCH_PHASES);
    for _ in 0..=cap {
        assert!(stack_graphs::CancellationFlag::check(&deadline, STITCH_PHASE_CHECK).is_ok());
    }
    assert!(stack_graphs::CancellationFlag::check(&deadline, STITCH_PHASE_CHECK).is_err());
}

#[test]
fn a_go_deadline_stops_at_the_default_phase_cap() {
    let deadline = Deadline::start_for(std::time::Duration::from_secs(3600), "go");
    for _ in 0..=MAX_STITCH_PHASES {
        assert!(stack_graphs::CancellationFlag::check(&deadline, STITCH_PHASE_CHECK).is_ok());
    }
    assert!(stack_graphs::CancellationFlag::check(&deadline, STITCH_PHASE_CHECK).is_err());
}

#[test]
fn a_spent_csharp_step_cap_is_classified_with_its_own_cap() {
    use crate::intel::stackgraph::FailureCause;
    let deadline = Deadline::start_for(std::time::Duration::from_secs(3600), "csharp");
    deadline.steps.store(caps_for("csharp").steps + 2, Relaxed);
    assert_eq!(deadline.failure(String::new()).cause, FailureCause::StepCap);
    deadline.steps.store(MAX_STEPS + 2, Relaxed);
    assert_eq!(deadline.failure(String::new()).cause, FailureCause::Other);
}
