#!/usr/bin/env bash
# Copy real documents into the corpus directories of the document-lane fuzz targets.
#
# Usage: fuzz/docs/seed.sh [corpus-root]
#
# A corpus entry for `docs_scan_file` and `xberg_extract` is `[format][label][flags]` followed by the
# payload (see `DocInput::decode`): flag 1 makes the payload the document itself, so a real file is a
# seed libFuzzer mutates byte by byte, and entries without the flag drive structural mutations of the
# built-in documents. Only files under 200 KB are taken. `docs_chunking` reads structured text input,
# so its corpus is left to the fuzzer.
set -euo pipefail

corpus_root="${1:-/tmp/basemind-fuzz/docs}"
sources=(/tmp/basemind-docs-corpus /tmp/xberg-fuzz)
max_kib=200
same_label=377 # octal 0xFF: the file is named for its own format
verbatim=001   # octal flag bit 0

# The index of each extension in `Format::ALL`; empty for one the lane does not take.
format_index() {
  case "$1" in
    pdf) echo 0 ;;
    docx) echo 1 ;;
    xlsx) echo 2 ;;
    pptx) echo 3 ;;
    html | htm) echo 4 ;;
    eml) echo 5 ;;
    msg) echo 6 ;;
    rtf) echo 7 ;;
    epub) echo 8 ;;
    csv) echo 9 ;;
    md | markdown) echo 10 ;;
    ipynb) echo 11 ;;
    png) echo 12 ;;
    jpg | jpeg) echo 13 ;;
    txt) echo 14 ;;
    *) echo "" ;;
  esac
}

targets=(docs_scan_file xberg_extract docs_chunking)
for target in "${targets[@]}"; do
  mkdir -p "${corpus_root}/${target}"
done

copied=0
for source_dir in "${sources[@]}"; do
  if [[ ! -d "${source_dir}" ]]; then
    echo "skip ${source_dir}: not a directory" >&2
    continue
  fi
  while IFS= read -r -d '' file; do
    name="$(basename "${file}")"
    extension="$(printf '%s' "${name##*.}" | tr '[:upper:]' '[:lower:]')"
    index="$(format_index "${extension}")"
    [[ -n "${index}" ]] || continue
    octal_index="$(printf '%03o' "${index}")"
    for target in docs_scan_file xberg_extract; do
      destination="${corpus_root}/${target}/$(basename "${source_dir}")-${name}"
      {
        printf "\\${octal_index}\\${same_label}\\${verbatim}"
        cat "${file}"
      } >"${destination}"
    done
    copied=$((copied + 1))
  done < <(find "${source_dir}" -maxdepth 1 -type f -size -"${max_kib}"k -print0)
done

echo "seeded ${copied} documents into ${corpus_root}"
