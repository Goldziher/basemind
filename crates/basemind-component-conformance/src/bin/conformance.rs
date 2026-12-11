//! Run the component conformance suite against one component binary.
//!
//! ```text
//! basemind-component-conformance <binary> [component-id] [version]
//! ```
//!
//! The component id defaults to the binary's name without alef's `basemind-component-` prefix, and
//! the version to `0.0.0`, which is what every in-tree component crate is pinned to. Pass both
//! explicitly for a component whose binary is named otherwise. The exit status is 1 when any case
//! fails, so a release pipeline can gate on it.

use std::path::Path;
use std::process::ExitCode;

use basemind_component_conformance::{Identity, run};

/// The prefix every component binary carries, stripped to guess the component id.
const PREFIX: &str = "basemind-component-";

fn main() -> ExitCode {
    let arguments: Vec<String> = std::env::args().skip(1).collect();
    let Some(binary) = arguments.first() else {
        eprintln!("usage: basemind-component-conformance <binary> [component-id] [version]");
        return ExitCode::from(2);
    };
    // `Command::new` resolves a name with no separator through PATH, not the working directory, so
    // the path the check validated is resolved once here and that same file is launched.
    let path = match std::fs::canonicalize(binary) {
        Ok(path) if path.is_file() => path,
        _ => {
            eprintln!("basemind-component-conformance: {binary} is not a file");
            return ExitCode::from(2);
        }
    };
    let identity = Identity::new(
        arguments.get(1).cloned().unwrap_or_else(|| guess_component(&path)),
        arguments.get(2).cloned().unwrap_or_else(|| "0.0.0".to_string()),
    );
    let outcomes = run(&path, &identity);
    let mut failures = 0;
    for outcome in &outcomes {
        if outcome.ok {
            println!("ok    {:>20} {:>6} ms", outcome.name, outcome.millis);
        } else {
            failures += 1;
            println!(
                "FAIL  {:>20} {:>6} ms  {}",
                outcome.name, outcome.millis, outcome.detail
            );
        }
    }
    println!(
        "\n{}/{} cases passed against {binary} as {} {}",
        outcomes.len() - failures,
        outcomes.len(),
        identity.component,
        identity.version
    );
    if failures == 0 {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    }
}

/// The component id a binary's name implies: `basemind-component-resolver-python` is
/// `resolver-python`, which is what its manifest and the host's index call it.
fn guess_component(binary: &Path) -> String {
    let stem = binary
        .file_stem()
        .map_or_else(|| String::from("component"), |stem| stem.to_string_lossy().into_owned());
    stem.strip_prefix(PREFIX).map_or_else(|| stem.clone(), str::to_string)
}
