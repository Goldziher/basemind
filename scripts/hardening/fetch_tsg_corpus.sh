#!/usr/bin/env bash
# Fetch the pinned corpus of one stack-graph sweep language and print the command that sweeps it.
#
#   scripts/hardening/fetch_tsg_corpus.sh LANG DEST
#
# LANG is a row of tsg_corpora.tsv. The fetch is scripts/harden_fetch.sh's. The clone is untrusted
# data: hooks are disabled and nothing in it is run.
set -euo pipefail

here="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd -P)"
lang="${1:?usage: fetch_tsg_corpus.sh LANG DEST}"
dest="${2:?usage: fetch_tsg_corpus.sh LANG DEST}"

# shellcheck source=scripts/harden_fetch.sh
source "${here}/../harden_fetch.sh"

export GIT_CONFIG_COUNT=1 GIT_CONFIG_KEY_0=core.hooksPath GIT_CONFIG_VALUE_0=/dev/null
export GIT_LFS_SKIP_SMUDGE=1

while IFS=$'\t' read -r row url commit depth; do
  case "${row}" in '' | '#'*) continue ;; esac
  [ "${row}" = "${lang}" ] || continue
  harden_fetch "${lang}" "${url}" "${commit}" "${depth}" "${dest}"
  upper="$(printf '%s' "${lang}" | tr '[:lower:]' '[:upper:]')"
  echo "BASEMIND_TSG_CORPUS_${upper}=${dest} cargo test --features code-intel-stack --test tsg_sweep tsg_sweep_${lang} -- --ignored --nocapture"
  exit 0
done <"${here}/tsg_corpora.tsv"

echo "error: ${lang} is not a row of tsg_corpora.tsv" >&2
exit 2
