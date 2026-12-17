#!/usr/bin/env bash
# Measure the hcl-edit Terraform reference spike (#827) against the stack-graph baseline.
#
#   scripts/hardening/measure_hcl_spike.sh CORPUS_DIR [SAMPLE]
#
# CORPUS_DIR holds .tf files (for example the `terraform` row of tsg_corpora.tsv, fetched with
# scripts/hardening/fetch_tsg_corpus.sh terraform /tmp/tsg-corpora/terraform). Each engine runs in its
# own process so time and peak RSS are per engine. The spike prints SAMPLE (default 60) edges, evenly
# spaced, for manual precision grading: a wrong edge is one whose use and declaration are not the same
# Terraform address. The stack-graph baseline counts its in-file edges and unbound references; the
# cross-file module join is not run by this driver.
set -euo pipefail

corpus="${1:?usage: measure_hcl_spike.sh CORPUS_DIR [SAMPLE]}"
sample="${2:-60}"
here="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd -P)"
repo="$(cd "${here}/../.." && pwd -P)"
[ -d "${corpus}" ] || {
  echo "error: ${corpus} is not a directory" >&2
  exit 2
}

cd "${repo}"
cargo build --release -p basemind-engine --example hcl_spike --features code-intel-hcl-spike,unstable-internals
bin="${CARGO_TARGET_DIR:-${repo}/target}/release/examples/hcl_spike"

case "$(uname -s)" in
  Darwin)
    time_cmd=(/usr/bin/time -l)
    rss_pattern='maximum resident set size'
    rss_div=1048576
    ;;
  *)
    time_cmd=(/usr/bin/time -v)
    rss_pattern='Maximum resident set size'
    rss_div=1024
    ;;
esac

run_engine() {
  local engine="$1" out err
  out="$(mktemp)"
  err="$(mktemp)"
  "${time_cmd[@]}" "${bin}" --engine "${engine}" "${corpus}" --sample "${sample}" >"${out}" 2>"${err}"
  cat "${out}"
  # macOS reports bytes, GNU time kilobytes.
  awk -v pat="${rss_pattern}" -v div="${rss_div}" \
    'index($0, pat) { for (i = 1; i <= NF; i++) if ($i ~ /^[0-9]+$/) { printf "peak_rss_mb=%.1f\n", $i / div; break } }' "${err}"
  rm -f "${out}" "${err}"
}

run_engine tsg
echo
run_engine spike
