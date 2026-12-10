#!/usr/bin/env bash
# Install the pinned alef CLI for a release job (ADR-0063, #851).
#
# Usage: install-alef.sh <triple> <destination-directory>
#
# alef is a release tool, not a build dependency: it is fetched from its own GitHub release, pinned
# by version and SHA-256, into a per-job directory (never the repo). The version must speak the lock
# schema the embedded `alef-component-runtime` reads; bump both together.
#
# Triples: aarch64-apple-darwin, x86_64-unknown-linux-gnu, aarch64-unknown-linux-gnu,
# x86_64-pc-windows-msvc.
set -euo pipefail

triple="${1:?target triple}"
dest="${2:?destination directory}"
version="${ALEF_VERSION:-0.135.12}"

case "$triple" in
aarch64-apple-darwin)
  asset="alef-aarch64-apple-darwin.tar.gz"
  sha256="9b7b6d1b00d8ce7a3ee47b58f47891afc8dd4b44ef9ce030cb2e18456806818b"
  ;;
x86_64-unknown-linux-gnu)
  asset="alef-x86_64-unknown-linux-gnu.tar.gz"
  sha256="3ad64e9ba4a514c35a2a1eaae88676f0def43c364aa7aa812830d63be145f9a5"
  ;;
aarch64-unknown-linux-gnu)
  asset="alef-aarch64-unknown-linux-gnu.tar.gz"
  sha256="a02888616064c21a013f3dbe99e7afdae1dae83cdd0c03ef4eeded82cd3476c7"
  ;;
x86_64-pc-windows-msvc)
  asset="alef-x86_64-pc-windows-msvc.zip"
  sha256="97ff2ac5f606e2a63b91d8e7a0c6591e895c4fbdfd85f3006de0c16e5c7a8d62"
  ;;
*)
  echo "install-alef: no pinned alef release for $triple" >&2
  exit 1
  ;;
esac

staging="$(mktemp -d)"
trap 'rm -rf "$staging"' EXIT
url="https://github.com/xberg-io/alef/releases/download/v${version}/${asset}"
curl --fail --silent --show-error --location --retry 3 --output "$staging/$asset" "$url"
if command -v sha256sum >/dev/null 2>&1; then
  echo "${sha256}  $staging/$asset" | sha256sum -c -
else
  echo "${sha256}  $staging/$asset" | shasum -a 256 -c -
fi
mkdir -p "$dest"
if [[ "$asset" == *.zip ]]; then
  unzip -q "$staging/$asset" -d "$staging/unpacked"
else
  tar -xzf "$staging/$asset" -C "$staging" --strip-components=1
  mkdir -p "$staging/unpacked"
  cp "$staging/alef" "$staging/unpacked/alef"
fi
cp "$staging/unpacked/alef" "$dest/alef"
chmod +x "$dest/alef"
"$dest/alef" --version
