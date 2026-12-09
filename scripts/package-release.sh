#!/usr/bin/env bash
set -euo pipefail

# NOTE: the archive contents are at the ROOT (no leading staging-dir component) so

if [ $# -ne 1 ]; then
  echo "Usage: $0 <target-triple>" >&2
  exit 1
fi

TRIPLE="$1"

case "$TRIPLE" in
x86_64-unknown-linux-gnu | aarch64-unknown-linux-gnu)
  SYSTEM="linux"
  BINEXT=""
  ;;
aarch64-apple-darwin)
  SYSTEM="macos"
  BINEXT=""
  ;;
x86_64-pc-windows-msvc)
  SYSTEM="windows"
  BINEXT=".exe"
  ;;
*)
  echo "Unknown target triple: $TRIPLE" >&2
  exit 1
  ;;
esac

RELEASE_DIR="target/${TRIPLE}/release"
SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"

# The archive ships the code-map/MCP server alone.
BINARIES=(basemind)

for bin in "${BINARIES[@]}"; do
  bin_path="${RELEASE_DIR}/${bin}${BINEXT}"
  if [ ! -f "$bin_path" ]; then
    echo "Binary not found at $bin_path" >&2
    exit 1
  fi
done

# THIRD_PARTY_LICENSES is generated, not tracked: `mise run release:licenses` writes it.
if [ ! -f THIRD_PARTY_LICENSES ]; then
  echo "THIRD_PARTY_LICENSES not found; generate it with: mise run release:licenses" >&2
  exit 1
fi

STAGING_DIR="basemind-staging-${TRIPLE}"
rm -rf "$STAGING_DIR"
mkdir -p "$STAGING_DIR/lib"

# The licence and the third-party notices travel with the binary and its bundled libraries.
cp LICENSE ATTRIBUTIONS.md THIRD_PARTY_LICENSES "$STAGING_DIR/"

# Native code linked statically into every release binary, which cargo metadata does not see:
# ONNX Runtime (through ort-sys), Tesseract with Leptonica (through xberg-tesseract) and the typeshed stubs
# (through ty_vendored). ATTRIBUTIONS.md
# names each file; scripts/smoke_release_archive.py holds the same list as LINKED_NOTICES.
LINKED_NOTICES=(
  licenses/onnxruntime.txt
  licenses/onnxruntime-ThirdPartyNotices.txt
  licenses/tesseract.txt
  licenses/leptonica.txt
  licenses/typeshed.txt
)
mkdir -p "$STAGING_DIR/licenses"
cp "${LINKED_NOTICES[@]}" "$STAGING_DIR/licenses/"

BINS_IN_STAGING=()
for bin in "${BINARIES[@]}"; do
  cp "${RELEASE_DIR}/${bin}${BINEXT}" "$STAGING_DIR/${bin}${BINEXT}"
  BINS_IN_STAGING+=("$STAGING_DIR/${bin}${BINEXT}")
done

case "$SYSTEM" in
linux)
  echo "Gathering Linux dynamic dependencies (ldd transitive closure)..."
  for bin_in_staging in "${BINS_IN_STAGING[@]}"; do
    while IFS= read -r line; do
      lib=$(awk '{ for (i=1;i<=NF;i++){ if ($i=="=>" && $(i+1) ~ /^\//){print $(i+1); exit} if ($i ~ /^\// && $i !~ /^\(/){print $i; exit} } }' <<<"$line")
      [ -n "$lib" ] && [ -f "$lib" ] || continue
      base=$(basename "$lib")
      case "$base" in
      libc.so* | libm.so* | libpthread.so* | libdl.so* | librt.so* | libresolv.so* | \
        ld-linux*.so* | ld-musl*.so* | libgcc_s.so*) continue ;;
      esac
      [ -f "$STAGING_DIR/lib/$base" ] && continue
      cp -L "$lib" "$STAGING_DIR/lib/" 2>/dev/null || true
    done < <(ldd "$bin_in_staging" 2>/dev/null || true)
  done

  if [ -d "${RELEASE_DIR}/deps" ]; then
    for lib in "${RELEASE_DIR}/deps"/*.so*; do
      [ -f "$lib" ] || continue
      base=$(basename "$lib")
      [ -f "$STAGING_DIR/lib/$base" ] && continue
      cp -L "$lib" "$STAGING_DIR/lib/" 2>/dev/null || true
    done
  fi
  bash "$SCRIPT_DIR/check-bundled-libs.sh" linux "$STAGING_DIR"

  for bin_in_staging in "${BINS_IN_STAGING[@]}"; do
    # shellcheck disable=SC2016  # literal $ORIGIN is intended — patchelf/ld expands it at load time
    patchelf --set-rpath '$ORIGIN/lib' "$bin_in_staging"
  done
  for so in "$STAGING_DIR/lib/"*.so*; do
    [ -f "$so" ] || continue
    # shellcheck disable=SC2016  # literal $ORIGIN is intended — patchelf/ld expands it at load time
    patchelf --set-rpath '$ORIGIN' "$so" 2>/dev/null || true
  done
  tar czf "basemind-${TRIPLE}.tar.gz" -C "$STAGING_DIR" .
  echo "✓ Created basemind-${TRIPLE}.tar.gz"
  ;;

macos)
  echo "Gathering macOS dynamic dependencies (otool transitive closure)..."
  copied_bases=()
  copied_olds=()
  was_copied() {
    [ ${#copied_bases[@]} -eq 0 ] && return 1
    local b="$1" existing
    for existing in "${copied_bases[@]}"; do
      [ "$existing" = "$b" ] && return 0
    done
    return 1
  }
  QUEUE=("${BINS_IN_STAGING[@]}")
  while [ ${#QUEUE[@]} -gt 0 ]; do
    cur="${QUEUE[0]}"
    QUEUE=("${QUEUE[@]:1}")
    otool -L "$cur" 2>/dev/null | tail -n +2 | while read -r dep _; do echo "$dep"; done >/tmp/_otool_$$ || true
    while IFS= read -r dep; do
      [ -n "$dep" ] || continue
      case "$dep" in
      /usr/lib/* | /System/*) continue ;;
      @rpath/* | @loader_path/* | @executable_path/*) continue ;;
      esac
      [ -f "$dep" ] || continue
      base=$(basename "$dep")
      was_copied "$base" && continue
      cp -L "$dep" "$STAGING_DIR/lib/$base" 2>/dev/null || continue
      chmod u+w "$STAGING_DIR/lib/$base" 2>/dev/null || true
      copied_bases+=("$base")
      copied_olds+=("$dep")
      QUEUE+=("$STAGING_DIR/lib/$base")
    done </tmp/_otool_$$
    rm -f /tmp/_otool_$$
  done
  bash "$SCRIPT_DIR/check-bundled-libs.sh" macos "$STAGING_DIR"

  idx=0
  while [ "$idx" -lt ${#copied_bases[@]} ]; do
    base="${copied_bases[$idx]}"
    old="${copied_olds[$idx]}"
    install_name_tool -id "@loader_path/lib/$base" "$STAGING_DIR/lib/$base" 2>/dev/null || true
    for bin_in_staging in "${BINS_IN_STAGING[@]}"; do
      install_name_tool -change "$old" "@loader_path/lib/$base" "$bin_in_staging" 2>/dev/null || true
    done
    for other in "$STAGING_DIR/lib/"*.dylib; do
      [ -f "$other" ] || continue
      install_name_tool -change "$old" "@loader_path/$base" "$other" 2>/dev/null || true
    done
    idx=$((idx + 1))
  done
  for bin_in_staging in "${BINS_IN_STAGING[@]}"; do
    install_name_tool -add_rpath "@loader_path/lib" "$bin_in_staging" 2>/dev/null || true
  done

  echo "Re-signing bundled dylibs + binaries (ad-hoc) after install_name_tool..."
  for dylib in "$STAGING_DIR/lib/"*.dylib; do
    [ -f "$dylib" ] || continue
    codesign --force --sign - "$dylib"
  done
  for bin_in_staging in "${BINS_IN_STAGING[@]}"; do
    codesign --force --sign - "$bin_in_staging"
    codesign --verify --strict "$bin_in_staging"
  done

  tar czf "basemind-${TRIPLE}.tar.gz" -C "$STAGING_DIR" .
  echo "✓ Created basemind-${TRIPLE}.tar.gz"
  ;;

windows)
  echo "Gathering Windows DLL dependencies..."
  if [ -d "${RELEASE_DIR}/deps" ]; then
    for dll in "${RELEASE_DIR}/deps"/*.dll; do
      [ -f "$dll" ] || continue
      base=$(basename "$dll")
      [ -f "$STAGING_DIR/$base" ] && continue
      cp -L "$dll" "$STAGING_DIR/" 2>/dev/null || true
    done
  fi
  # libheif and libde265 from the vcpkg tree .github/actions/install-libheif installs, which holds
  # nothing else.
  if [ -n "${VCPKG_ROOT:-}" ] && [ -n "${VCPKGRS_TRIPLET:-}" ]; then
    for dll in "$VCPKG_ROOT/installed/$VCPKGRS_TRIPLET/bin"/*.dll; do
      [ -f "$dll" ] || continue
      base=$(basename "$dll")
      [ -f "$STAGING_DIR/$base" ] && continue
      cp -L "$dll" "$STAGING_DIR/"
    done
  fi
  for ort_path in "C:/Program Files/onnxruntime" "C:/Program Files (x86)/onnxruntime" "${ONNXRUNTIME_ROOT:-}"; do
    [ -n "$ort_path" ] && [ -d "$ort_path/lib" ] || continue
    for dll in "$ort_path/lib"/*.dll; do
      [ -f "$dll" ] || continue
      base=$(basename "$dll")
      [ -f "$STAGING_DIR/$base" ] && continue
      cp -L "$dll" "$STAGING_DIR/" 2>/dev/null || true
    done
  done
  bash "$SCRIPT_DIR/check-bundled-libs.sh" windows "$STAGING_DIR"

  (cd "$STAGING_DIR" && {
    7z a -tzip "../basemind-${TRIPLE}.zip" . >/dev/null 2>&1 ||
      zip -q -r "../basemind-${TRIPLE}.zip" . ||
      powershell -Command "Compress-Archive -Path '*' -DestinationPath '../basemind-${TRIPLE}.zip' -Force"
  })
  echo "✓ Created basemind-${TRIPLE}.zip"
  ;;
esac

rm -rf "$STAGING_DIR"
echo "✓ Release package ready: basemind-${TRIPLE}.$([ "$SYSTEM" = "windows" ] && echo "zip" || echo "tar.gz")"
