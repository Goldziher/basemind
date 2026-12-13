#!/usr/bin/env bash
# Measure a cold scan of one Python corpus under each Python resolver mode (#808).
#
# Usage: bench_python_resolver.sh <corpus-dir> [runs]
#
# Each run is its own process, on its own copy of the corpus and its own data home, so no cache and
# no RSS high-water mark is shared. Modes:
#   locals      [code_intel] precise_resolution = false: no precise engine, the baseline of the scan
#   stackgraph  python_resolver = "stackgraph": stack-graph rules, imports and exports read by ruff's parser
#   ruff        python_resolver = "ruff": ruff's semantic model
#
# Prints one TSV row per run: mode, run, wall seconds, peak RSS in MiB. The resolve cost of a mode is
# its wall time minus the `locals` rows. `ruff` needs a binary built with `code-intel-python`
# (`--features code-intel`); another build resolves with the stack-graph engine and reads as `stackgraph`.
#
# Environment: BASEMIND_BIN is the binary under test (default target/release/basemind).
set -euo pipefail

usage() {
  echo "usage: bench_python_resolver.sh <corpus-dir> [runs]" >&2
  exit 2
}

[[ $# -ge 1 && $# -le 2 ]] || usage
corpus="$1"
runs="${2:-3}"
[[ -d "$corpus" ]] || {
  echo "bench_python_resolver: $corpus is not a directory" >&2
  exit 2
}
[[ "$runs" =~ ^[1-9][0-9]*$ ]] || {
  echo "bench_python_resolver: runs must be a positive integer, got $runs" >&2
  exit 2
}

root="$(cd "$(dirname "$0")/.." && pwd)"
bin="${BASEMIND_BIN:-$root/target/release/basemind}"
[[ -x "$bin" ]] || {
  echo "bench_python_resolver: $bin is not an executable; build it or set BASEMIND_BIN" >&2
  exit 2
}

config_for() {
  case "$1" in
  locals) printf '"$schema" = "v1"\n[code_intel]\nprecise_resolution = false\n' ;;
  stackgraph) printf '"$schema" = "v1"\n[code_intel]\npython_resolver = "stackgraph"\n' ;;
  ruff) printf '"$schema" = "v1"\n[code_intel]\npython_resolver = "ruff"\n' ;;
  esac
}

# Print "<wall seconds> <peak RSS MiB>" of the command in "$@", with the `time` the platform has.
measure() {
  local log status=0
  log="$(mktemp)"
  if [[ "$(uname -s)" == "Darwin" ]]; then
    /usr/bin/time -l "$@" >/dev/null 2>"$log" || status=$?
  else
    /usr/bin/time -v "$@" >/dev/null 2>"$log" || status=$?
  fi
  if ((status != 0)); then
    cat "$log" >&2
    rm -f "$log"
    echo "bench_python_resolver: scan failed with status $status" >&2
    return "$status"
  fi
  if [[ "$(uname -s)" == "Darwin" ]]; then
    awk '/ real / {wall = $1} /maximum resident set size/ {rss = $1 / 1048576} END {printf "%s %.1f\n", wall, rss}' "$log"
  else
    awk -F': ' '
      /Elapsed \(wall clock\)/ {n = split($2, p, ":"); wall = (n == 3) ? p[1] * 3600 + p[2] * 60 + p[3] : p[1] * 60 + p[2]}
      /Maximum resident set size/ {rss = $2 / 1024}
      END {printf "%s %.1f\n", wall, rss}' "$log"
  fi
  rm -f "$log"
}

work="$(mktemp -d)"
trap 'rm -rf "$work"' EXIT
printf 'mode\trun\twall_s\tpeak_rss_mib\n'
for mode in locals stackgraph ruff; do
  for run in $(seq 1 "$runs"); do
    repo="$work/$mode-$run/repo"
    mkdir -p "$repo" "$work/$mode-$run/data"
    cp -R "$corpus/." "$repo/"
    rm -f "$repo/basemind.toml"
    config_for "$mode" >"$repo/basemind.toml"
    export BASEMIND_DATA_HOME="$work/$mode-$run/data"
    read -r wall rss < <(measure "$bin" scan --root "$repo" --quiet --no-git-history)
    printf '%s\t%s\t%s\t%s\n' "$mode" "$run" "$wall" "$rss"
    rm -rf "$work/$mode-$run"
  done
done
