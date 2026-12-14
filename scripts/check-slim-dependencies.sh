#!/usr/bin/env bash
# Prove the slim core does not link an engine that belongs in a component (ADR-0063, ADR-0064, #853,
# #855).
#
# The whole point of `slim` is that ty/ruff/salsa are reached through the `resolver-python` helper
# and the document stack through the `documents` helper (or not at all), never through the core's
# graph. A dependency that drags any of them in would make the helper's raison d'etre false and grow
# the core by the engine it was meant to remove. Run by the `core-size` CI job beside the size gate.
set -euo pipefail

tree="$(cargo tree -p basemind --no-default-features --features slim -e normal --prefix none)"
packages="$(printf '%s\n' "$tree" | awk '{print $1}' | sort -u)"

# Component engines: the Python type checker and its linters.
engines='^(salsa|ruff_|ty_|ty-)'
# The document stack: xberg and the format/parser/native crates its extraction features pull in.
# `xberg-tesseract` vendors Tesseract and leptonica; `heifer` is the HEIC decoder.
documents='^(xberg|xberg-.*|tesseract.*|lept.*|leptonica.*|libheif.*|libde265.*|heifer|pdfium-render|lopdf|calamine|quick-xml|cfb|biblatex|typst-syntax|html-to-markdown-rs|mail-parser|outlook-pst)$'
# The retrieval stack: LanceDB, DataFusion, Arrow, the ONNX Runtime the embeddings and NER use,
# and the o200k tokenizer tables.
retrieval='^(lancedb|lancedb-.*|datafusion|datafusion-.*|arrow|arrow-.*|ort|ort-sys|tokenizers)$'

check() {
  local label="$1" pattern="$2" offenders
  offenders="$(printf '%s\n' "$packages" | grep -E "$pattern" || true)"
  if [[ -z "$offenders" ]]; then
    return 0
  fi
  echo "the slim core links a $label engine:" >&2
  while IFS= read -r crate; do printf '  %s\n' "$crate" >&2; done <<<"$offenders"
  echo "move it behind the component, or stop calling this build slim" >&2
  return 1
}

status=0
check "component" "$engines" || status=1
check "document" "$documents" || status=1
check "retrieval" "$retrieval" || status=1
[[ "$status" -eq 0 ]] || exit 1

printf 'slim links no component, document or retrieval engine (%s packages)\n' "$(printf '%s\n' "$packages" | wc -l | tr -d ' ')"
