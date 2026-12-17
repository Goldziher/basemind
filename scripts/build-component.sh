#!/usr/bin/env bash
# Build one component's executable payload for alef (`producer_language = "executable"`).
#
# Usage: build-component.sh <component> <triple> <profile> <out>
#
# The component crates live in the root workspace, so the root Cargo.lock is the fingerprint's
# dependency half; alef hashes the sources and this script's inputs. `{out}` must be the finished
# executable, named with `.exe` on a Windows target because that is what cargo writes. `resolver-rust`
# is the exception: rust-analyzer's salsa cannot share the root lockfile with ty's, so it is a
# workspace of its own with its own `Cargo.lock` and `target` directory.
set -euo pipefail

component="${1:?component name}"
target="${2:?target triple}"
profile="${3:?profile (release or debug)}"
out="${4:?output path}"

crate="basemind-component-${component}"
# ~keep The semantic helper's vector-store feature is off by default so a workspace build does not
# ~keep unify the LanceDB tier into every other member's test build; its binary needs it (ADR-0065).
feature_args=()
case "$component" in
semantic) feature_args=(--features vector) ;;
# The documents helper ships with Tesseract for images and scanned pages, and the pure-Rust HEIC
# decoder, so the archive carries no native library (#855).
documents) feature_args=(--features "ocr,heic") ;;
resolver-rust) feature_args=(--features code-intel-rust-analyzer) ;;
esac
# Where cargo is pointed: the root workspace's package, or the standalone workspace's manifest.
repo_root="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
if [[ "$component" == "resolver-rust" ]]; then
  select_args=(--manifest-path "${repo_root}/crates/${crate}/Cargo.toml")
  workspace_dir="${repo_root}/crates/${crate}"
else
  select_args=(-p "$crate")
  workspace_dir=""
fi
# alef runs the build in `producer_dir`, so a relative `target` would name the member's own
# directory and miss the workspace's artifacts entirely; ask cargo where the workspace is (a
# relative CARGO_TARGET_DIR stays relative to this same directory, as cargo reads it).
if [[ -n "${CARGO_TARGET_DIR:-}" ]]; then
  target_dir="${CARGO_TARGET_DIR}"
elif [[ -n "$workspace_dir" ]]; then
  target_dir="${workspace_dir}/target"
else
  target_dir="$(dirname "$(cargo locate-project --workspace --message-format plain)")/target"
fi

if [[ "$profile" == "release" ]]; then
  cargo build --locked --release "${select_args[@]}" --bin "$crate" --target "$target" "${feature_args[@]}"
  built="${target_dir}/${target}/release/${crate}"
else
  cargo build --locked "${select_args[@]}" --bin "$crate" --target "$target" "${feature_args[@]}"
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
