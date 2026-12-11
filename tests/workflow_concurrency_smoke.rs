//! Every workflow that a push, a schedule or a dispatch can start defines a top-level `concurrency`
//! group, so one kind of run is never queued twice. A workflow only another one calls takes its
//! caller's group.

use std::fs;
use std::path::Path;

/// Workflows that are only ever `workflow_call`ed.
const CALLED_ONLY: [&str; 1] = ["release-build.yaml"];

#[test]
fn every_triggerable_workflow_defines_a_concurrency_group() {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join(".github/workflows");
    let mut missing = Vec::new();
    let mut checked = 0;
    for entry in fs::read_dir(&dir).expect("workflows directory") {
        let path = entry.expect("entry").path();
        let name = path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or_default()
            .to_string();
        if !(name.ends_with(".yaml") || name.ends_with(".yml")) || CALLED_ONLY.contains(&name.as_str()) {
            continue;
        }
        checked += 1;
        let text = fs::read_to_string(&path).expect("workflow");
        let has = text.lines().any(|line| line == "concurrency:");
        let has_group = text.lines().any(|line| line.trim_start().starts_with("group:"));
        if !(has && has_group) {
            missing.push(name);
        }
    }
    assert!(checked >= 8, "the scan found only {checked} workflows");
    assert!(
        missing.is_empty(),
        "workflows without a top-level concurrency group: {missing:?}"
    );
}
