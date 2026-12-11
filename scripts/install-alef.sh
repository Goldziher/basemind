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
