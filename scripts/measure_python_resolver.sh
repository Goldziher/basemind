#!/usr/bin/env bash
# Measure the Python resolver engines over one corpus and check the budgets of #765 (#772, #773).
#
# Usage: measure_python_resolver.sh <corpus-dir> <out-dir> [--sample N] [--seed S]
#
# Runs `examples/python_resolver_dump.rs` once per engine (stackgraph, hybrid, ty), each in its own
# process under /usr/bin/time so the peak RSS is a true high-water mark, then compares stackgraph with
# hybrid and with ty. Writes the TSVs under <out-dir> and prints the verdicts. The corpus is read only;
# commit nothing from <out-dir> that holds private paths or source (the samples do).
#
# `stackgraph` is the default engine; `hybrid` and `ty` are opt-in (`[code_intel] python_resolver`), so
# their cost is reported, not gated against the default's memory (the numbers cover the Python resolve
# phase plus process start):
#   ty      gated: peak RSS <= 25% of stackgraph's, wall <= stackgraph's
#   hybrid  gated: wall <= 1.35x stackgraph's; peak RSS is reported as a percentage over stackgraph's
#           (measured +16% on pallets/flask, so it is not held to a budget)
# The attribute coverage bar (hybrid keeps >= 95% of stackgraph's attribute uses) is asserted by
# python_resolver_sample.py coverage. The 60 + 60 sample judgement material is written to
# <out-dir>/sample.md (seeded by --seed, default 11; --sample sets the per-kind count, default 60).
# Needs a build with ty: cargo build --release --example python_resolver_dump --features code-intel-ty
set -euo pipefail

usage() {
  echo "usage: measure_python_resolver.sh <corpus-dir> <out-dir> [--sample N] [--seed S]" >&2
  exit 2
}

[[ $# -ge 2 ]] || usage
corpus="$1"
out="$2"
shift 2
extra=()
seed=11
count=60
while [[ $# -gt 0 ]]; do
  case "$1" in
  --sample | --seed)
    extra+=("$1" "${2:?missing value for $1}")
    [[ "$1" == --seed ]] && seed="$2" || count="$2"
    shift 2
    ;;
  *) usage ;;
  esac
done
[[ -d "$corpus" ]] || {
  echo "measure_python_resolver: $corpus is not a directory" >&2
  exit 2
}

root="$(cd "$(dirname "$0")/.." && pwd)"
bin="${DUMP_BIN:-$root/target/release/examples/python_resolver_dump}"
[[ -x "$bin" ]] || {
  echo "measure_python_resolver: $bin is not an executable; build the example with --features code-intel-ty" >&2
  exit 2
}
mkdir -p "$out"

if [[ "$(uname -s)" == "Darwin" ]]; then
  time_args=(-l)
  rss_to_kb() { awk '/maximum resident set size/ {print int($1 / 1024)}' "$1"; }
else
  time_args=(-v)
  rss_to_kb() { awk -F: '/Maximum resident set size/ {gsub(/ /, "", $2); print $2}' "$1"; }
fi

for engine in stackgraph hybrid ty; do
  /usr/bin/time "${time_args[@]}" -o "$out/$engine.time" \
    "$bin" run --engine "$engine" --root "$corpus" --out "$out/$engine.tsv" >"$out/$engine.run.txt"
  # The in-process `ps` reading is a floor; replace it with the high-water mark `time` saw.
  awk -F'\t' -v OFS='\t' -v rss="$(rss_to_kb "$out/$engine.time")" '{$3 = rss; print}' \
    "$out/$engine.run" >"$out/$engine.run.tmp"
  mv "$out/$engine.run.tmp" "$out/$engine.run"
done

for engine in hybrid ty; do
  "$bin" compare --root "$corpus" --a "$out/stackgraph.tsv" --b "$out/$engine.tsv" \
    --a-name stackgraph --b-name "$engine" --out "$out/vs_$engine" ${extra[@]+"${extra[@]}"} >/dev/null
done

field() { awk -F'\t' -v col="$2" '{print $col}' "$out/$1.run"; }
verdict=0
check() {
  if [[ "$2" == 1 ]]; then echo "PASS  $1"; else
    echo "FAIL  $1"
    verdict=1
  fi
}
sg_wall="$(field stackgraph 2)"
sg_rss="$(field stackgraph 3)"
ty_wall="$(field ty 2)"
ty_rss="$(field ty 3)"
hy_wall="$(field hybrid 2)"
hy_rss="$(field hybrid 3)"
printf 'engine\twall_ms\tpeak_rss_kb\n'
printf 'stackgraph\t%s\t%s\nhybrid\t%s\t%s\nty\t%s\t%s\n' "$sg_wall" "$sg_rss" "$hy_wall" "$hy_rss" "$ty_wall" "$ty_rss"
check "ty peak RSS <= 25% of stackgraph" "$(awk -v a="$ty_rss" -v b="$sg_rss" 'BEGIN {print (a <= 0.25 * b)}')"
check "ty wall <= stackgraph" "$(awk -v a="$ty_wall" -v b="$sg_wall" 'BEGIN {print (a <= b)}')"
awk -v a="$hy_rss" -v b="$sg_rss" 'BEGIN {printf "INFO  hybrid peak RSS %+.1f%% over stackgraph (opt-in cost, not gated)\n", (a / b - 1) * 100}'
check "hybrid wall <= 1.35x stackgraph" "$(awk -v a="$hy_wall" -v b="$sg_wall" 'BEGIN {print (a <= 1.35 * b)}')"
sampler="$root/scripts/python_resolver_sample.py"
check "hybrid keeps >= 95% of stackgraph's attribute uses" \
  "$(python3 -I "$sampler" coverage --root "$corpus" --runs "$out" --min 0.95 >"$out/coverage.txt" && echo 1 || echo 0)"
cat "$out/coverage.txt"
python3 -I "$sampler" sample --root "$corpus" --runs "$out" --out "$out/sample.md" --seed "$seed" --count "$count"
echo "Grade $out/sample.md by reading the source, then record the numbers (docs/hardening.md)."
exit "$verdict"
