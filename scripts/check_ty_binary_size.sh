#!/usr/bin/env bash
# Report the text-section growth that `code-intel-ty` adds to the `full` binary (#773).
#
# Usage: check_ty_binary_size.sh [--target <triple>]
#
# Builds `full` and `full,code-intel-ty` through measure-size.sh and prints both text sections and the
# growth. Fails when the build with ty does not link, or when its text section is over
# MAX_TEXT_BYTES (default 120 MiB): on aarch64-apple-darwin the link has a 128 MiB branch-range
# cliff (see the `[profile.release.package."*"]` comment in Cargo.toml) and ty must leave a margin.
# Until this passes, `code-intel-ty` stays out of `code-intel` and `full`.
set -euo pipefail

target_args=()
if [[ "${1:-}" == "--target" ]]; then
  target_args=(--target "${2:?missing target triple}")
fi

here="$(cd "$(dirname "$0")" && pwd)"
max_text="${MAX_TEXT_BYTES:-$((120 * 1024 * 1024))}"

text_of() {
  "$here/measure-size.sh" --features "$1" --json "${target_args[@]}" | sed -n 's/.*"text_bytes":\([0-9]*\).*/\1/p'
}

without="$(text_of full)"
with="$(text_of full,code-intel-ty)" || {
  echo "check_ty_binary_size: the build with code-intel-ty failed to link; keep it out of full" >&2
  exit 1
}
[[ -n "$without" && -n "$with" ]] || {
  echo "check_ty_binary_size: could not read a text section" >&2
  exit 1
}
printf 'full\t%s bytes text\nfull+ty\t%s bytes text\ngrowth\t%s bytes\n' "$without" "$with" "$((with - without))"
if ((with > max_text)); then
  echo "check_ty_binary_size: $with bytes of text is over the $max_text budget" >&2
  exit 1
fi
