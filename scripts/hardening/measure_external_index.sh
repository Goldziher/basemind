#!/usr/bin/env bash
# Measure one external indexer on one corpus: coverage, edges ingested, wall time, peak RSS and a
# 60-edge precision sample.
#
#   scripts/hardening/measure_external_index.sh CORPUS_DIR INDEXER [SAMPLES]
#
# INDEXER is a family of scripts/grade_external_index.py (clang, ruby, go, java, dotnet, dart, python).
# CORPUS_DIR is a checkout the indexer can index (clang needs a compile_commands.json or a CMake
# project; ruby a Gemfile or sorbet/config). The scan runs with `--external-indexes` when the corpus
# has no index.scip yet, which needs `run_indexers = true` in the operator's settings. The corpus is
# untrusted data: its files are read, never executed by this script. Needs `basemind` (built with
# `code-intel-scip`), `python3` and the `scip` CLI on PATH; set BASEMIND_BIN to name the binary.
set -euo pipefail

here="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd -P)"
usage="usage: measure_external_index.sh CORPUS_DIR INDEXER [SAMPLES]"
corpus="${1:?${usage}}"
indexer="${2:?${usage}}"
samples="${3:-60}"
basemind_bin="${BASEMIND_BIN:-basemind}"

case "${indexer}" in
  go | clang | java | dotnet | ruby | dart | python) ;;
  *)
    echo "error: unknown indexer '${indexer}' (go, clang, java, dotnet, ruby, dart, python)" >&2
    exit 2
    ;;
esac
[ -d "${corpus}" ] || {
  echo "error: ${corpus} is not a directory" >&2
  exit 2
}
corpus="$(cd "${corpus}" && pwd -P)"

case "$(uname -s)" in
  Darwin)
    time_flag="-l"
    rss_pattern='maximum resident set size'
    rss_divisor=1024
    ;;
  *)
    time_flag="-v"
    rss_pattern='Maximum resident set size'
    rss_divisor=1
    ;;
esac

work="$(mktemp -d "${TMPDIR:-/tmp}/measure-external-index.XXXXXX")"
config="${corpus}/basemind.toml"
wrote_config=0
cleanup() {
  if [ "${wrote_config}" = 1 ]; then
    rm -f "${config}"
  fi
  rm -rf "${work}"
}
trap cleanup EXIT
if [ ! -e "${config}" ]; then
  printf '"$schema" = "v1"\n[code_intel.external_indexes]\nenabled = true\nauto_detect = true\n' >"${config}"
  wrote_config=1
fi

scan_args=(scan)
if [ ! -f "${corpus}/index.scip" ]; then
  scan_args+=(--external-indexes)
fi

export BASEMIND_DATA_HOME="${work}/data"
export RUST_LOG=info
start="$(date +%s)"
(cd "${corpus}" && /usr/bin/time "${time_flag}" -o "${work}/time.txt" "${basemind_bin}" "${scan_args[@]}") \
  >"${work}/scan.log" 2>&1 || {
  echo "error: the scan failed; its output:" >&2
  tail -n 40 "${work}/scan.log" >&2
  exit 1
}
end="$(date +%s)"

rss_raw="$(grep -i "${rss_pattern}" "${work}/time.txt" | grep -Eo '[0-9]+' | tail -n 1 || true)"
rss_mb=$((${rss_raw:-0} / rss_divisor / 1024))

echo "corpus:    ${corpus}"
echo "indexer:   ${indexer}"
echo "wall time: $((end - start)) s"
echo "peak RSS:  ${rss_mb} MB"
echo "ingest:"
grep 'scip ingest' "${work}/scan.log" | sed 's/^/  /' || echo "  (no 'scip ingest' line: is the index enabled and the binary built with code-intel-scip?)"
echo "coverage:"
status="$(cd "${corpus}" && "${basemind_bin}" status 2>/dev/null || true)"
if command -v jq >/dev/null 2>&1; then
  printf '%s' "${status}" | jq -c '.. | objects | select(has("external_indexes")) | .external_indexes[]?' | sed 's/^/  /' || true
else
  printf '%s\n' "${status}" | grep -i 'external_index' | sed 's/^/  /' || echo "  (install jq for a readable coverage listing)"
fi

echo "precision sample (${samples} edges, fill the grade column):"
python3 -I "${here}/../grade_external_index.py" "${corpus}" --family "${indexer}" --skip-indexer \
  --samples "${samples}" --basemind "${basemind_bin}"
