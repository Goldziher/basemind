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
version="${ALEF_VERSION:-1.3.1}"

case "$triple" in
aarch64-apple-darwin)
  asset="alef-aarch64-apple-darwin.tar.gz"
  sha256="31ec12eb24a2881bd8f3c32671cfc0bb17029175b81379cdeb2cee37c5301e97"
  ;;
x86_64-unknown-linux-gnu)
  asset="alef-x86_64-unknown-linux-gnu.tar.gz"
  sha256="2acafeb7a457e5dfa577d2c6510b98b79838ddfcde93479a914044dd04c3b939"
  ;;
aarch64-unknown-linux-gnu)
  asset="alef-aarch64-unknown-linux-gnu.tar.gz"
  sha256="18facea5d289efef9bc96aaca1ec28dd40c6c16b52c648d2b11affa073c59107"
  ;;
x86_64-pc-windows-msvc)
  asset="alef-x86_64-pc-windows-msvc.zip"
  sha256="4639e7f5490cc089d2114e7b3389740958425c257df8d806de93ae91f20ecad4"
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
  # The Windows asset is a zip of `alef-<triple>/alef.exe`. Git Bash has no `unzip`, and a native
  # PowerShell needs Windows paths, so convert through cygpath for it.
  if command -v unzip >/dev/null 2>&1; then
    unzip -q "$staging/$asset" -d "$staging/unpacked"
  elif command -v powershell.exe >/dev/null 2>&1 && command -v cygpath >/dev/null 2>&1; then
    powershell.exe -NoProfile -NonInteractive -Command \
      "Expand-Archive -LiteralPath '$(cygpath -w "$staging/$asset")' -DestinationPath '$(cygpath -w "$staging/unpacked")' -Force"
  else
    echo "install-alef: neither unzip nor PowerShell can extract $asset" >&2
    exit 1
  fi
  built="$staging/unpacked/${asset%.zip}/alef.exe"
else
  tar -xzf "$staging/$asset" -C "$staging" --strip-components=1
  built="$staging/alef"
fi
# Installed under the name the platform runs: `alef.exe` from the zip, `alef` otherwise. The
# workflow resolves the path it exists at into `ALEF_BIN` and every step uses that.
installed="alef"
if [[ "$asset" == *.zip ]]; then installed="alef.exe"; fi
cp "$built" "$dest/$installed"
chmod +x "$dest/$installed"
"$dest/$installed" --version
