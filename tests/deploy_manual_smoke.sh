#!/usr/bin/env bash
# Runs the one-shot CI job example from docs/manual/deploy.md against a small fixture repository,
# so the page fails a build when its commands stop working. The example is read out of the page,
# not copied here: editing the page edits what this checks.
#
# Usage: tests/deploy_manual_smoke.sh [path/to/basemind]
# The binary defaults to target/debug/basemind of the checkout.

set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "$0")" && pwd)"
REPO_ROOT="$(cd "$SCRIPT_DIR/.." && pwd)"
PAGE="$REPO_ROOT/docs/manual/deploy.md"
BASEMIND="${1:-$REPO_ROOT/target/debug/basemind}"

[[ -x "$BASEMIND" ]] || {
  printf 'no basemind binary at %s\n' "$BASEMIND" >&2
  exit 2
}

# The first fenced sh block under the "A one-shot CI job" heading.
example="$(awk '
  /^## A one-shot CI job/ { in_section = 1; next }
  in_section && /^## / { exit }
  in_section && /^```sh$/ { in_block = 1; next }
  in_block && /^```$/ { exit }
  in_block { print }
' "$PAGE")"

[[ -n "$example" ]] || {
  printf 'no sh example under "A one-shot CI job" in %s\n' "$PAGE" >&2
  exit 1
}

grep -q 'BASEMIND_NO_AUTOSPAWN=1' <<<"$example" || {
  printf 'the example no longer sets BASEMIND_NO_AUTOSPAWN=1\n' >&2
  exit 1
}

SANDBOX="$(mktemp -d)"
FIXTURE="$SANDBOX/checkout"
mkdir -p "$FIXTURE" "$SANDBOX/runner-temp" "$SANDBOX/bin"
ln -s "$BASEMIND" "$SANDBOX/bin/basemind"

# poly's commit gate exports GIT_DIR and GIT_INDEX_FILE; the fixture must not inherit them.
while IFS= read -r git_var; do
  unset "$git_var"
done < <(git rev-parse --local-env-vars)

cat >"$FIXTURE/service.rs" <<'RS'
pub struct ExampleService;

impl ExampleService {
    pub fn run(&self) {}
}
RS
git -C "$FIXTURE" init -q
git -C "$FIXTURE" add service.rs
git -C "$FIXTURE" -c user.name=ci -c user.email=ci@example.invalid commit -q -m "fixture"

export RUNNER_TEMP="$SANDBOX/runner-temp"
export BASEMIND_COMMS_DIR="$SANDBOX/comms"
export PATH="$SANDBOX/bin:$PATH"

output="$(cd "$FIXTURE" && bash -euo pipefail -c "$example")"

grep -q 'ExampleService' <<<"$output" || {
  printf 'the symbol query in the example did not find ExampleService:\n%s\n' "$output" >&2
  exit 1
}

# The guard is real: with it set, a command that would start a daemon fails naming the variable.
if guarded="$(cd "$FIXTURE" && BASEMIND_NO_AUTOSPAWN=1 BASEMIND_DATA_HOME="$RUNNER_TEMP/basemind-data" \
  basemind comms start 2>&1)"; then
  printf 'comms start succeeded with BASEMIND_NO_AUTOSPAWN=1:\n%s\n' "$guarded" >&2
  exit 1
fi
grep -q 'BASEMIND_NO_AUTOSPAWN' <<<"$guarded" || {
  printf 'the autospawn refusal does not name the variable:\n%s\n' "$guarded" >&2
  exit 1
}

printf 'deploy manual one-shot CI example: ok\n'
