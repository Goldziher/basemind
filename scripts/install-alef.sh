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
version="${ALEF_VERSION:-1.0.0}"

case "$triple" in
aarch64-apple-darwin)
  asset="alef-aarch64-apple-darwin.tar.gz"
  sha256="f8107804908881949c9b3e8ed14cbd3ff65e7defa06aa2501085fc9bd443e9b0"
  ;;
x86_64-unknown-linux-gnu)
  asset="alef-x86_64-unknown-linux-gnu.tar.gz"
  sha256="a34c2881907d87c7cdb2662de8f3329a0778813851bc0db6d1d7888b2952a5aa"
  ;;
aarch64-unknown-linux-gnu)
  asset="alef-aarch64-unknown-linux-gnu.tar.gz"
  sha256="d89a1592c20bf290ba1c5d4491aa57ae3630b5284347cda1868a5ea47eec8e0e"
  ;;
x86_64-pc-windows-msvc)
  asset="alef-x86_64-pc-windows-msvc.zip"
  sha256="ce0acbeec81a6e2f92c770f864a8a29ff3e2498e4f13f39a00ee0568404d18a2"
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
