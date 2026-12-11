//! The conformance suite against the real `resolver-python` binary (ADR-0063).
//!
//! The suite's own crate cannot reach this binary: a test binary only sees its own package's
//! `CARGO_BIN_EXE_*`. Driving it from here also proves the suite holds for a component that links a
//! resolver (ty, its salsa and ruff crates) rather than the fault component's stubs.

use std::path::Path;

use basemind_component_conformance::{Identity, run};

#[test]
fn should_conform_over_stdio() {
    let identity = Identity::new("resolver-python", env!("CARGO_PKG_VERSION"));
    let outcomes = run(
        Path::new(env!("CARGO_BIN_EXE_basemind-component-resolver-python")),
        &identity,
    );
    for outcome in &outcomes {
        println!(
            "{} {:<20} {:>6} ms  {}",
            if outcome.ok { "ok  " } else { "FAIL" },
            outcome.name,
            outcome.millis,
            outcome.detail
        );
    }
    let failures: Vec<String> = outcomes
        .iter()
        .filter(|outcome| !outcome.ok)
        .map(|outcome| format!("{}: {} ({} ms)", outcome.name, outcome.detail, outcome.millis))
        .collect();
    assert!(
        failures.is_empty(),
        "resolver-python fails {} of {} conformance cases:\n{}",
        failures.len(),
        outcomes.len(),
        failures.join("\n")
    );
}
