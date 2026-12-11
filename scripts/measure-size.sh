#!/usr/bin/env bash
# Measure one release build's stripped size and text section (ADR-0063, #844).
#
# Usage: measure-size.sh [--features <set> | --no-features] [--target <triple>] [--json]
#
# Builds `basemind` with exactly `--features` (default: the `slim` core), strips a copy the way the
# release archives are stripped, and prints its bytes and text section. `--json` prints one object,
# which `check-core-size.sh` and the baseline table read.
set -euo pipefail

features="slim"
no_features=false
target=""
json=false
while [[ $# -gt 0 ]]; do
  case "$1" in
  --features)
    features="${2:?missing feature set}"
    shift 2
    ;;
  --no-features)
    no_features=true
    shift
    ;;
  --target)
    target="${2:?missing target triple}"
    shift 2
    ;;
  --json)
    json=true
    shift
    ;;
  *)
    echo "measure-size: unknown argument $1" >&2
    exit 2
    ;;
  esac
done

target_args=()
if [[ -n "$target" ]]; then target_args=(--target "$target"); fi
feature_args=(--features "$features")
if $no_features; then feature_args=(); fi
cargo build --locked --release --bin basemind --no-default-features "${feature_args[@]}" "${target_args[@]}"

profile_dir="${CARGO_TARGET_DIR:-target}"
if [[ -n "$target" ]]; then profile_dir="${profile_dir}/${target}"; fi
binary="${profile_dir}/release/basemind"
if [[ ! -f "$binary" ]]; then
  echo "measure-size: cargo produced no $binary" >&2
  exit 1
fi

staged="$(mktemp -d)"
trap 'rm -rf "$staged"' EXIT
cp "$binary" "$staged/basemind"
if [[ "$(uname -s)" == "Darwin" ]]; then
  strip -x "$staged/basemind"
  text_bytes="$(size -m "$staged/basemind" | awk '/Section __text:/ {print $3}')"
else
  strip --strip-unneeded "$staged/basemind"
  # `size` reports decimal bytes; the text row is the first field of the `text` column.
  text_bytes="$(size -A "$staged/basemind" | awk '$1 == ".text" {print $2}')"
fi
strip_bytes="$(wc -c <"$staged/basemind" | tr -d ' ')"
triple="${target:-$(rustc -vV | sed -n 's/^host: //p')}"

if $json; then
  label="$features"
  if $no_features; then label="none"; fi
  printf '{"features":"%s","target":"%s","strip_bytes":%s,"text_bytes":%s}\n' \
    "$label" "$triple" "$strip_bytes" "${text_bytes:-0}"
else
  printf '%s\t%s\t%s bytes stripped\t%s bytes text\n' "$features" "$triple" "$strip_bytes" "${text_bytes:-0}"
fi
