#!/usr/bin/env bash
# Fetch the public Python corpus the ty gates run over: pallets/flask at the pinned tag 3.1.0, the
# corpus of the numbers in docs/hardening.md ("Python resolver gate").
#
# Usage: fetch_python_corpus.sh [DEST]
#
# DEST defaults to $BASEMIND_PY_CORPUS_DIR, else <repo>/target/python-corpus/flask. Prints the corpus
# path on stdout, so `corpus="$(scripts/fetch_python_corpus.sh)"` works. The clone is untrusted data:
# hooks are disabled and nothing in it is run. A DEST already at the pinned commit is reused.
set -euo pipefail

here="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd -P)"
dest="${1:-${BASEMIND_PY_CORPUS_DIR:-$here/../target/python-corpus/flask}}"

# shellcheck source=scripts/harden_fetch.sh
source "${here}/harden_fetch.sh"

export GIT_CONFIG_COUNT=1 GIT_CONFIG_KEY_0=core.hooksPath GIT_CONFIG_VALUE_0=/dev/null
export GIT_LFS_SKIP_SMUDGE=1

# The commit the pallets/flask tag 3.1.0 points at.
harden_fetch flask https://github.com/pallets/flask ab8149664182b662453a563161aa89013c806dc9 1 "$dest" >&2
cd "$dest" && pwd -P
