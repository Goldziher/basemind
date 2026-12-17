#!/usr/bin/env bash
# Measure the rust-analyzer deep mode (the `resolver-rust` helper) on one Cargo repository and check
# the bars of #842: ripgrep under 30 s and under 1 GB.
#
#   scripts/hardening/measure_ra_deep.sh <repo-dir> [--lookups N] [--memory-mb N]
#
# Two numbers are reported apart, because they answer different questions:
#
#   initial indexing   the peak resident set of the helper while its first lookup loads the Cargo
#                      workspace, and how long that load took. It is the cost a cold scan pays once.
#   resident           the resident set the helper keeps after answering that first lookup, once it has
#                      rested; the cost of leaving the analysis host loaded between calls. This is the
#                      figure the 1 GB bar and `[components.limits] memory_mb` are about.
#
# The helper is driven over its real transport by `measure-resolver-rust` (the conformance crate), which
# samples the child's resident set every 100 ms. When BASEMIND_BIN names a basemind binary, a cold
# tree-sitter `basemind scan` of the same repository is measured too, in a throwaway data home, so the
# deep mode's cost reads against the default's. The repository is read only; it needs a `git` checkout
# with a Cargo workspace, and the helper's toolchain needs `cargo` and the sysroot sources.
#
# Environment:
#   RESOLVER_RUST_BIN   a built `basemind-component-resolver-rust` (features code-intel-rust-analyzer);
#                       default: built here in release mode
#   MEASURE_DRIVER_BIN  a built `measure-resolver-rust`; default: built here in release mode
#   BASEMIND_BIN        a basemind binary, for the tree-sitter baseline scan (default: skipped)
#   RA_MAX_SECONDS      the initial-indexing bar (default 30)
#   RA_MAX_RESIDENT_MB  the resident bar (default 1024)
#
# Exit status: 0 when both bars hold, 1 when one fails, 2 on a usage error.
set -euo pipefail

usage() {
  echo "usage: measure_ra_deep.sh <repo-dir> [--lookups N] [--memory-mb N]" >&2
  exit 2
}

[[ $# -ge 1 ]] || usage
repo="$1"
shift
lookups=200
memory_mb=""
while [[ $# -gt 0 ]]; do
  case "$1" in
  --lookups)
    lookups="${2:?missing value for --lookups}"
    shift 2
    ;;
  --memory-mb)
    memory_mb="${2:?missing value for --memory-mb}"
    shift 2
    ;;
  *) usage ;;
  esac
done
[[ -d "$repo" ]] || {
  echo "measure_ra_deep: $repo is not a directory" >&2
  exit 2
}
[[ -f "$repo/Cargo.toml" ]] || {
  echo "measure_ra_deep: $repo holds no Cargo.toml" >&2
  exit 2
}

root="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
repo="$(cd "$repo" && pwd)"
max_seconds="${RA_MAX_SECONDS:-30}"
max_resident_mb="${RA_MAX_RESIDENT_MB:-1024}"

helper="${RESOLVER_RUST_BIN:-}"
if [[ -z "$helper" ]]; then
  cargo build --release --locked --manifest-path "$root/crates/basemind-component-resolver-rust/Cargo.toml" \
    --features code-intel-rust-analyzer
  helper="$root/crates/basemind-component-resolver-rust/target/release/basemind-component-resolver-rust"
fi
driver="${MEASURE_DRIVER_BIN:-}"
if [[ -z "$driver" ]]; then
  cargo build --release -p basemind-component-conformance --bin measure-resolver-rust
  driver="$root/target/release/measure-resolver-rust"
fi
[[ -x "$helper" ]] || {
  echo "measure_ra_deep: $helper is not an executable" >&2
  exit 2
}
[[ -x "$driver" ]] || {
  echo "measure_ra_deep: $driver is not an executable" >&2
  exit 2
}

if [[ "$(uname -s)" == "Darwin" ]]; then
  time_args=(-l)
  scan_rss_mb() { awk '/maximum resident set size/ {print int($1 / 1048576)}' "$1"; }
else
  time_args=(-v)
  scan_rss_mb() { awk -F: '/Maximum resident set size/ {gsub(/ /, "", $2); print int($2 / 1024)}' "$1"; }
fi

work="$(mktemp -d "${TMPDIR:-/tmp}/measure-ra-deep.XXXXXX")"
echo "work directory: $work"

if [[ -n "${BASEMIND_BIN:-}" ]]; then
  BASEMIND_DATA_HOME="$work/data" /usr/bin/time "${time_args[@]}" -o "$work/scan.time" \
    "$BASEMIND_BIN" scan --root "$repo" >"$work/scan.out"
  printf 'baseline (tree-sitter scan)\tpeak_rss_mb=%s\n' "$(scan_rss_mb "$work/scan.time")"
else
  printf 'baseline (tree-sitter scan)\tskipped: set BASEMIND_BIN to measure it\n'
fi

driver_args=("$helper" "$repo" "$lookups")
[[ -z "$memory_mb" ]] || driver_args+=("$memory_mb")
"$driver" "${driver_args[@]}" >"$work/helper.tsv"

field() { awk -F'\t' -v key="$1" '$1 == key {print $2}' "$work/helper.tsv"; }
seconds="$(field initial_index_seconds)"
initial_mb="$(field initial_index_peak_rss_mb)"
resident_mb="$(field resident_rss_mb)"
hits="$(field lookup_hits)"
asked="$(field lookups)"

printf 'rust files\t%s\n' "$(field rust_files)"
printf 'lookups answered\t%s of %s\n' "$hits" "$asked"
printf 'initial indexing\tpeak_rss_mb=%s\tseconds=%s\n' "$initial_mb" "$seconds"
printf 'resident after first query\trss_mb=%s\tpeak_during_batch_mb=%s\tbatch_seconds=%s\n' \
  "$resident_mb" "$(field resident_peak_rss_mb)" "$(field resident_batch_seconds)"

verdict=0
check() {
  if [[ "$2" == 1 ]]; then echo "PASS  $1"; else
    echo "FAIL  $1"
    verdict=1
  fi
}
check "the helper answered at least one lookup" "$(awk -v h="$hits" 'BEGIN {print (h > 0)}')"
check "initial indexing <= ${max_seconds} s" "$(awk -v s="$seconds" -v m="$max_seconds" 'BEGIN {print (s <= m)}')"
check "resident RSS <= ${max_resident_mb} MB" "$(awk -v r="$resident_mb" -v m="$max_resident_mb" 'BEGIN {print (r <= m)}')"
echo "Record the numbers in docs/spikes/842-rust-analyzer-deep-mode.md with the ra_ap release and the repository commit."
exit "$verdict"
