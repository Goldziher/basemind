#!/usr/bin/env bash
# Measure the cpp_ls evaluation (#823, docs/spikes/823-cpp-ls.md) on a C/C++ corpus and compare its
# cross-file edges with the in-core tree-sitter / stack-graph C and C++ resolution.
#
# Usage: measure_cpp_spike.sh [<corpus-dir> [<out-dir>]]
#
# <corpus-dir> defaults to /tmp/tsg-corpora/cpp; <out-dir> defaults to a fresh directory under the temp dir.
# Environment:
#   CPP_LS_BIN          the cpp_ls binary (default: cpp_ls on PATH; cargo install cpp_ls --version =0.6.1 --locked)
#   BASEMIND_BIN        the basemind binary for the in-core baseline (default: target/release/basemind); the baseline
#                       is skipped when it is not executable
#   CPP_SPIKE_MAX_FILES files sampled, seeded (default 300; 0 = every file)
#   CPP_SPIKE_SEED      seed of the file and edge samples (default 1)
# The corpus is only read. Nothing here builds anything; the sample is graded by hand afterwards:
#   scripts/hardening/cpp_ls_spike.py grade --sample <out-dir>/sample.md
set -euo pipefail

here="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd -P)"
repo="$(cd "${here}/../.." && pwd -P)"
corpus="${1:-/tmp/tsg-corpora/cpp}"
out="${2:-$(mktemp -d "${TMPDIR:-/tmp}/cpp-spike.XXXXXX")}"
cpp_ls="${CPP_LS_BIN:-cpp_ls}"
basemind="${BASEMIND_BIN:-${repo}/target/release/basemind}"
max_files="${CPP_SPIKE_MAX_FILES:-300}"
seed="${CPP_SPIKE_SEED:-1}"
spike="${here}/cpp_ls_spike.py"

if [[ ! -d "${corpus}" ]]; then
  echo "error: ${corpus} is not a directory (pass a C/C++ checkout or compile_commands.json project)" >&2
  exit 2
fi
if ! command -v "${cpp_ls}" >/dev/null 2>&1; then
  echo "error: ${cpp_ls} not found; run: cargo install cpp_ls --version =0.6.1 --locked" >&2
  exit 2
fi

mkdir -p "${out}"
python3 "${spike}" run --project "${corpus}" --out "${out}" --cpp-ls "${cpp_ls}" \
  --max-files "${max_files}" --seed "${seed}"

if [[ -x "${basemind}" ]]; then
  python3 "${spike}" baseline --project "${corpus}" --binary "${basemind}" --out "${out}" \
    --max-files "${max_files}" --seed "${seed}"
  python3 "${spike}" compare --spike "${out}/edges.tsv" --baseline "${out}/baseline.tsv"
else
  echo "skipped: no in-core baseline (${basemind} is not executable; set BASEMIND_BIN)" >&2
fi

echo "results in ${out}; grade ${out}/sample.md (ok|wrong), then:"
echo "  ${spike} grade --sample ${out}/sample.md"
