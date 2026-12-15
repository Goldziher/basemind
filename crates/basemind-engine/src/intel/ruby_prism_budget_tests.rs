//! Time and memory budget of the prism Ruby pass (#989) on a large synthetic tree.
//!
//! The tree matches the desk spike on the Ruby 4.0 stdlib (1,474 files, 12.3 MB: 305 ms, 9.7 MB peak
//! resident). The tests are opt-in because a debug build is an order of magnitude slower than the
//! release one the budget describes and the peak resident size is per process: run one alone, in
//! release, as `scripts/ruby_gate.sh budget`. `BASEMIND_RUBY_BUDGET_MS` and
//! `BASEMIND_RUBY_BUDGET_RSS_MB` override the budgets.

use std::fmt::Write as _;
use std::time::{Duration, Instant};

use super::*;

/// Files in the synthetic tree.
const FILES: usize = 1500;
/// Methods per class; sets the file size to about 8 KB, 12 MB over the tree.
const METHODS: usize = 120;
/// Time budget for the whole pass: the spike's 305 ms with generous headroom for a slower runner.
const DEFAULT_BUDGET_MS: u64 = 3000;
/// Growth of the peak resident size over the pass, in MB: the spike's 9.7 MB with headroom.
#[cfg(unix)]
const DEFAULT_BUDGET_RSS_MB: u64 = 128;

fn synthetic_file(index: usize) -> String {
    let mut source = String::new();
    let _ = writeln!(source, "module Gen{}\n  class Widget{index} < Base", index % 40);
    for method in 0..METHODS {
        let _ = writeln!(
            source,
            "    def m{method}(a, b)\n      total = a + b\n      helper{}(total)\n      Util::Fmt.call(total)\n    end",
            method.saturating_sub(1)
        );
    }
    source.push_str("  end\nend\n");
    source
}

fn env_u64(name: &str, default: u64) -> u64 {
    std::env::var(name)
        .ok()
        .and_then(|value| value.parse().ok())
        .unwrap_or(default)
}

/// The peak resident set size of this process, in MB.
#[cfg(unix)]
fn peak_rss_mb() -> u64 {
    // SAFETY: `getrusage` fills the zeroed struct it is given and has no other effect.
    let usage = unsafe {
        let mut usage: libc::rusage = std::mem::zeroed();
        libc::getrusage(libc::RUSAGE_SELF, &mut usage);
        usage
    };
    let raw = u64::try_from(usage.ru_maxrss).unwrap_or(0);
    if cfg!(target_os = "macos") {
        raw / (1024 * 1024)
    } else {
        raw / 1024
    }
}

#[test]
fn the_synthetic_file_parses_clean() {
    assert!(resolve(synthetic_file(0).as_bytes()).is_ok());
}

#[test]
#[ignore = "opt-in budget: run alone in release, see docs/manual/resolution.md"]
fn the_prism_pass_over_a_large_synthetic_tree_stays_in_its_time_budget() {
    let sources: Vec<String> = (0..FILES).map(synthetic_file).collect();
    let bytes: usize = sources.iter().map(String::len).sum();
    let started = Instant::now();
    let mut exports = 0;
    for source in &sources {
        exports += resolve(source.as_bytes())
            .expect("a synthetic file resolves")
            .exports
            .len();
    }
    let elapsed = started.elapsed();
    let budget = Duration::from_millis(env_u64("BASEMIND_RUBY_BUDGET_MS", DEFAULT_BUDGET_MS));
    assert!(exports >= FILES * METHODS, "every method is an export, got {exports}");
    assert!(
        elapsed <= budget,
        "{FILES} files, {bytes} bytes took {elapsed:?}, budget {budget:?}"
    );
}

#[cfg(unix)]
#[test]
#[ignore = "opt-in budget: run alone in release, see docs/manual/resolution.md"]
fn the_prism_pass_over_a_large_synthetic_tree_stays_in_its_memory_budget() {
    let sources: Vec<String> = (0..FILES).map(synthetic_file).collect();
    let before = peak_rss_mb();
    for source in &sources {
        resolve(source.as_bytes()).expect("a synthetic file resolves");
    }
    let growth = peak_rss_mb().saturating_sub(before);
    let budget = env_u64("BASEMIND_RUBY_BUDGET_RSS_MB", DEFAULT_BUDGET_RSS_MB);
    assert!(
        growth <= budget,
        "peak resident size grew {growth} MB, budget {budget} MB"
    );
}
