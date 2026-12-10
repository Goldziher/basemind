#!/usr/bin/env bash
# Build one component's executable payload for alef (`producer_language = "executable"`).
#
# Usage: build-component.sh <component> <triple> <profile> <out>
#
# The component crates live in the root workspace, so the root Cargo.lock is the fingerprint's
# dependency half; alef hashes the sources and this script's inputs. `{out}` must be the finished
# executable, named with `.exe` on a Windows target because that is what cargo writes.
set -euo pipefail

component="${1:?component name}"
target="${2:?target triple}"
profile="${3:?profile (release or debug)}"
out="${4:?output path}"

crate="basemind-component-${component}"
target_dir="${CARGO_TARGET_DIR:-target}"

if [[ "$profile" == "release" ]]; then
  cargo build --locked --release -p "$crate" --bin "$crate" --target "$target"
  built="${target_dir}/${target}/release/${crate}"
else
  cargo build --locked -p "$crate" --bin "$crate" --target "$target"
  built="${target_dir}/${target}/debug/${crate}"
fi

if [[ "$target" == *windows* ]]; then
  built="${built}.exe"
fi
if [[ ! -f "$built" ]]; then
  echo "build-component: cargo produced no $built" >&2
  exit 1
fi
install -m 0755 "$built" "$out"
