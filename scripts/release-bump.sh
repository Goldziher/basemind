#!/usr/bin/env bash
# Atomically bump the basemind version across every shipped surface.
# Usage: ./scripts/release-bump.sh <version>
#   Cargo.toml                            [package] version, and its basemind-engine and basemind-agents requirements
#   crates/basemind-engine/Cargo.toml     [package] version (published beside basemind, lock-step)
#   crates/basemind-agents/Cargo.toml     [package] version (published beside basemind, lock-step)
#   crates/basemind-component-protocol/Cargo.toml
#                                         [package] version (published beside basemind, lock-step)
#   crates/{lsp-positions,stack-graphs,tree-sitter-graph,tree-sitter-stack-graphs}/Cargo.toml
#                                         [package] version and every dependent's `version` requirement on them
#   crates/basemind-engine/src/version.rs RELEASE_MINOR, when the minor changes
#   npm-package/package.json              "version"

set -euo pipefail

VERSION="${1:?usage: release-bump.sh <version>}"

if ! [[ "$VERSION" =~ ^[0-9]+\.[0-9]+\.[0-9]+(-rc\.[0-9]+)?$ ]]; then
  echo "error: version must be MAJOR.MINOR.PATCH or MAJOR.MINOR.PATCH-rc.N (got '$VERSION')" >&2
  exit 1
fi

PY_VERSION="${VERSION//-rc./rc}"

# Checked before any file is rewritten, so a missing ai-rulez cannot leave a half-bumped tree. ~keep
AI_RULEZ="${AI_RULEZ:-ai-rulez}"
command -v "$AI_RULEZ" >/dev/null 2>&1 || {
  echo "error: ai-rulez is required to regenerate the Hermes package" >&2
  exit 1
}

REPO_ROOT="$(cd "$(dirname "$0")/.." && pwd)"
cd "$REPO_ROOT"

MAJOR="$(echo "$VERSION" | cut -d. -f1)"
MINOR="$(echo "$VERSION" | cut -d. -f2)"
RELEASE_MINOR=$((MAJOR * 100 + MINOR))

if [[ "$MAJOR" == "0" ]]; then
  RELEASE_MINOR="$MINOR"
fi

CURRENT_RELEASE_MINOR="$(grep -E 'pub const RELEASE_MINOR' crates/basemind-engine/src/version.rs | sed -E 's/.* = ([0-9]+);.*/\1/')"

echo "→ Cargo.toml         → $VERSION"
sed -i.bak -E "s/^version = \"[^\"]+\"$/version = \"$VERSION\"/" Cargo.toml
sed -i.bak -E "s/^(basemind-agents = \{ version = \")[^\"]+(\")/\1$VERSION\2/" Cargo.toml
sed -i.bak -E "s/^(basemind-engine = \{ version = \")[^\"]+(\")/\1$VERSION\2/" Cargo.toml
sed -i.bak -E "s/^(basemind-component-protocol = \{ version = \")[^\"]+(\")/\1$VERSION\2/" Cargo.toml
rm Cargo.toml.bak

# basemind-engine is published to crates.io with basemind and moves with it (ADR-0039).
echo "→ basemind-engine    → $VERSION"
sed -i.bak -E "s/^version = \"[^\"]+\"$/version = \"$VERSION\"/" crates/basemind-engine/Cargo.toml
rm crates/basemind-engine/Cargo.toml.bak

# basemind-agents is published to crates.io with basemind and moves with it (ADR-0040).
echo "→ basemind-agents    → $VERSION"
sed -i.bak -E "s/^version = \"[^\"]+\"$/version = \"$VERSION\"/" crates/basemind-agents/Cargo.toml
rm crates/basemind-agents/Cargo.toml.bak

# basemind-component-protocol is published to crates.io with basemind and moves with it (ADR-0063).
echo "→ basemind-component-protocol → $VERSION"
sed -i.bak -E "s/^version = \"[^\"]+\"$/version = \"$VERSION\"/" crates/basemind-component-protocol/Cargo.toml
rm crates/basemind-component-protocol/Cargo.toml.bak

# The four vendored forks are published to crates.io with basemind and carry the same version. Their
# requirement in every dependent manifest names the fork by its published package name.
FORK_DIRS=(lsp-positions stack-graphs tree-sitter-graph tree-sitter-stack-graphs)
FORK_PACKAGES=(basemind-lsp-positions basemind-stack-graphs basemind-tree-sitter-graph basemind-tree-sitter-stack-graphs)
for fork in "${FORK_DIRS[@]}"; do
  echo "→ crates/$fork → $VERSION"
  sed -i.bak -E "s/^version = \"[^\"]+\"$/version = \"$VERSION\"/" "crates/$fork/Cargo.toml"
  rm "crates/$fork/Cargo.toml.bak"
done
for manifest in Cargo.toml crates/*/Cargo.toml; do
  for package in "${FORK_PACKAGES[@]}"; do
    sed -i.bak -E "s/(package = \"$package\", version = \")[^\"]+(\")/\1$VERSION\2/" "$manifest"
  done
  rm "$manifest.bak"
done

if [[ -f npm-package/package.json ]]; then
  echo "→ npm-package        → $VERSION"
  sed -i.bak -E "s/\"version\": \"[^\"]+\"/\"version\": \"$VERSION\"/" npm-package/package.json
  rm npm-package/package.json.bak
fi

if [[ -f pip-package/pyproject.toml ]]; then
  echo "→ pip-package        → $PY_VERSION"
  sed -i.bak -E "s/^version = \"[^\"]+\"$/version = \"$PY_VERSION\"/" pip-package/pyproject.toml
  rm pip-package/pyproject.toml.bak
fi

if [[ -f pip-package/basemind/__init__.py ]]; then
  sed -i.bak -E "s/^__version__ = \"[^\"]+\"$/__version__ = \"$PY_VERSION\"/" pip-package/basemind/__init__.py
  rm pip-package/basemind/__init__.py.bak
fi

echo "→ Hermes ai-rulez source → $VERSION"
VERSION="$VERSION" perl -0pi -e \
  's/(\[plugin\][^\[]*?\nversion\s*=\s*")[^"]+(")/$1$ENV{VERSION}$2/s' plugin/.ai-rulez/config.plugins.toml

bump_json_version() {
  local file="$1"
  [[ -f "$file" ]] || return 0
  echo "→ ${file}        → $VERSION"
  sed -i.bak -E "s/(\"version\"[[:space:]]*:[[:space:]]*\")[^\"]+(\")/\1${VERSION}\2/" "$file"
  rm "${file}.bak"
}

bump_json_version package.json
bump_json_version opencode-plugin/package.json
bump_json_version .claude-plugin/plugin.json
bump_json_version .codex-plugin/plugin.json
bump_json_version .cursor-plugin/plugin.json
bump_json_version gemini-extension.json
bump_json_version kimi.plugin.json
bump_json_version .claude-plugin/marketplace.json
bump_json_version .agents/plugins/marketplace.json

python3 scripts/sync_plugin_version.py
AI_RULEZ="$AI_RULEZ" bash scripts/sync-plugin-skills.sh

if [[ "$CURRENT_RELEASE_MINOR" != "$RELEASE_MINOR" ]]; then
  echo "→ RELEASE_MINOR      $CURRENT_RELEASE_MINOR → $RELEASE_MINOR (minor bump — schema wipe on next scan)"
  sed -i.bak -E "s/^pub const RELEASE_MINOR: u16 = [0-9]+;/pub const RELEASE_MINOR: u16 = $RELEASE_MINOR;/" crates/basemind-engine/src/version.rs
  rm crates/basemind-engine/src/version.rs.bak
else
  echo "→ RELEASE_MINOR      $CURRENT_RELEASE_MINOR (no change — patch bump)"
fi

# Rewrites the version of the basemind entry in Cargo.lock without compiling anything; a failure ~keep
# here (an unresolvable manifest, no network for a missing index entry) stops the bump. ~keep
cargo metadata --format-version 1 >/dev/null

echo
echo "Validating version consistency across all surfaces..."
python3 scripts/check_release_versions.py "$VERSION"

echo
echo "Done. Review with: git diff"
echo "Next: cargo test --workspace && git commit -am 'chore(release): v$VERSION'"
