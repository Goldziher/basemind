#!/usr/bin/env bash
# Run the opt-in measurements of the prism Ruby engine (#989).
#
# Usage:
#   ruby_gate.sh gate <app-dir> <app-dir> [...]   precision gate on public Rails checkouts
#   ruby_gate.sh budget                           time and memory on a large synthetic tree
#
# `gate` samples 40 edges per app and fails when more than 1 is wrong against the name-matching oracle;
# the sample lands in $BASEMIND_RUBY_GATE_REPORT (default /tmp/ruby_gate_report.tsv) for the review
# against trekr. A reviewer's extra verdicts go in $BASEMIND_RUBY_GATE_WRONG (one `<app>#<n>` per line).
# `budget` runs the two budget tests, each in its own process, in release; BASEMIND_RUBY_BUDGET_MS and
# BASEMIND_RUBY_BUDGET_RSS_MB override the budgets.
set -euo pipefail

usage() {
  echo "usage: ruby_gate.sh gate <app-dir> <app-dir> [...] | budget" >&2
  exit 2
}

[[ $# -ge 1 ]] || usage
mode="$1"
shift
root="$(cd "$(dirname "$0")/.." && pwd)"
cd "$root"

run_test() {
  cargo test --release -p basemind-engine --lib --features code-intel-ruby "$1" -- --ignored --exact --nocapture
}

case "$mode" in
  gate)
    [[ $# -ge 2 ]] || usage
    apps=""
    for app in "$@"; do
      [[ -d "$app" ]] || {
        echo "ruby_gate: $app is not a directory" >&2
        exit 2
      }
      apps="${apps:+$apps:}$(cd "$app" && pwd)"
    done
    BASEMIND_RUBY_GATE_APPS="$apps" \
      BASEMIND_RUBY_GATE_REPORT="${BASEMIND_RUBY_GATE_REPORT:-/tmp/ruby_gate_report.tsv}" \
      run_test intel::ruby_prism::gate::the_prism_engine_is_at_most_one_wrong_in_forty_sampled_edges_per_app
    ;;
  budget)
    [[ $# -eq 0 ]] || usage
    run_test intel::ruby_prism::budget::the_prism_pass_over_a_large_synthetic_tree_stays_in_its_time_budget
    run_test intel::ruby_prism::budget::the_prism_pass_over_a_large_synthetic_tree_stays_in_its_memory_budget
    ;;
  *) usage ;;
esac
