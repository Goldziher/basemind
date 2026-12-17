#!/usr/bin/env bash
# Fetch the pinned corpora of the stack-graph sweep (tsg_corpora.tsv) into one directory and print
# one sweep command per language. Nothing is built or run here.
#
#   scripts/hardening/tsg_sweep_all.sh [DEST [LANG...]]
#
# DEST defaults to a fresh directory under the system temp dir; LANG defaults to every language
# below. The corpora (pinned by commit in tsg_corpora.tsv):
#   java       google/gson                          (the JSON library of #862)
#   csharp     JamesNK/Newtonsoft.Json
#   go         hashicorp/terraform
#   bash       nvm-sh/nvm
#   starlark   bazelbuild/bazel-skylib
#   hcl        terraform-aws-modules/terraform-aws-vpc
#   terraform  terraform-aws-modules/terraform-aws-vpc
#   proto      googleapis/googleapis
#   python     pallets/flask
# Set BASEMIND_TSG_CEILING_<LANG> (a percent) on a run to override that language's CEILING_<LANG>.
set -euo pipefail

here="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd -P)"
dest="${1:-$(mktemp -d "${TMPDIR:-/tmp}/tsg-corpora.XXXXXX")}"
if [ "$#" -gt 0 ]; then shift; fi
languages=("$@")
if [ "${#languages[@]}" -eq 0 ]; then
  languages=(java csharp go bash starlark hcl terraform proto python)
fi

mkdir -p "${dest}"
for lang in "${languages[@]}"; do
  "${here}/fetch_tsg_corpus.sh" "${lang}" "${dest}/${lang}" | tail -n 1
done
