#!/usr/bin/env bash
# Builds the Dockerfile from docs/manual/deploy.md ("A container image") around a local archive,
# then runs a scan and a query in the image as its non-root user and checks the comms directory
# leaves room for the daemon socket. The Dockerfile is read out of the page, not copied here.
#
# Usage: tests/deploy_manual_container_smoke.sh [path/to/basemind] [base image]
# The binary defaults to target/debug/basemind of the checkout. The base image is passed to the
# Dockerfile as BASE_IMAGE and must carry a C library at least as new as the binary's build host
# (default ubuntu:24.04, the CI runner's system).

set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "$0")" && pwd)"
REPO_ROOT="$(cd "$SCRIPT_DIR/.." && pwd)"
PAGE="$REPO_ROOT/docs/manual/deploy.md"
BASEMIND="${1:-$REPO_ROOT/target/debug/basemind}"
BASE_IMAGE="${2:-ubuntu:24.04}"
# Linux binds at most 107 bytes of socket path: <comms dir>/g1/comms.sock.
SOCKET_PATH_LIMIT=107

for needed in docker python3 curl; do
  command -v "$needed" >/dev/null || {
    printf 'missing %s\n' "$needed" >&2
    exit 2
  }
done
[[ -x "$BASEMIND" ]] || {
  printf 'no basemind binary at %s\n' "$BASEMIND" >&2
  exit 2
}

# The first fenced dockerfile block under the "A container image" heading.
dockerfile="$(awk '
  /^## A container image/ { in_section = 1; next }
  in_section && /^## / { exit }
  in_section && /^```dockerfile$/ { in_block = 1; next }
  in_block && /^```$/ { exit }
  in_block { print }
' "$PAGE")"

[[ -n "$dockerfile" ]] || {
  printf 'no dockerfile block under "A container image" in %s\n' "$PAGE" >&2
  exit 1
}

SANDBOX="$(mktemp -d)"
CONTEXT="$SANDBOX/context"
SERVED="$SANDBOX/served"
IMAGE="basemind-deploy-smoke:$$"
SERVER_PID=""
cleanup() {
  [[ -z "$SERVER_PID" ]] || kill "$SERVER_PID" 2>/dev/null || true
  docker image rm -f "$IMAGE" >/dev/null 2>&1 || true
}
trap cleanup EXIT

mkdir -p "$CONTEXT" "$SERVED/stage"
printf '%s\n' "$dockerfile" >"$CONTEXT/Dockerfile"

# The release archive layout: the binary at the root.
cp "$BASEMIND" "$SERVED/stage/basemind"
tar -czf "$SERVED/basemind.tar.gz" -C "$SERVED/stage" basemind

port="$(python3 -c 'import socket; s = socket.socket(); s.bind(("127.0.0.1", 0)); print(s.getsockname()[1])')"
python3 -m http.server "$port" --bind 127.0.0.1 --directory "$SERVED" >"$SANDBOX/http.log" 2>&1 &
SERVER_PID=$!
for _ in $(seq 1 50); do
  curl -fsS "http://127.0.0.1:$port/basemind.tar.gz" -o /dev/null && break
  sleep 0.1
done

# Host networking lets the build reach the server on the loopback address.
docker build --quiet --network host \
  --build-arg "BASE_IMAGE=$BASE_IMAGE" \
  --build-arg "ARCHIVE_URL=http://127.0.0.1:$port/basemind.tar.gz" \
  --tag "$IMAGE" "$CONTEXT" >/dev/null

[[ "$(docker run --rm --entrypoint id "$IMAGE" -u)" != 0 ]] || {
  printf 'the image runs as root\n' >&2
  exit 1
}

fixture="$SANDBOX/checkout"
mkdir -p "$fixture"
cat >"$fixture/service.rs" <<'RS'
pub struct ExampleService;

impl ExampleService {
    pub fn run(&self) {}
}
RS
# poly's commit gate exports GIT_DIR and GIT_INDEX_FILE; the fixture must not inherit them.
while IFS= read -r git_var; do
  unset "$git_var"
done < <(git rev-parse --local-env-vars)
# The example runs in a checkout; the root guard refuses a directory that is neither a git
# repository nor one holding a basemind config.
git -C "$fixture" init -q
git -C "$fixture" add service.rs
git -C "$fixture" -c user.name=ci -c user.email=ci@example.invalid commit -q -m "fixture"
chmod -R a+rX "$fixture"

# The scan writes under the image's /data volume, so the checkout is mounted read-only.
output="$(docker run --rm --volume "$fixture:/work:ro" --workdir /work --entrypoint sh "$IMAGE" -euc '
  basemind scan --root /work >/dev/null
  basemind code symbols ExampleService --root /work --limit 10 --json
')"
grep -q 'ExampleService' <<<"$output" || {
  printf 'the symbol query in the image did not find ExampleService:\n%s\n' "$output" >&2
  exit 1
}

comms_dir="$(docker run --rm --entrypoint sh "$IMAGE" -c 'printf %s "$BASEMIND_COMMS_DIR"')"
socket_path="$comms_dir/g1/comms.sock"
((${#socket_path} <= SOCKET_PATH_LIMIT)) || {
  printf 'the socket path %s is %d bytes, over the %d limit\n' "$socket_path" "${#socket_path}" "$SOCKET_PATH_LIMIT" >&2
  exit 1
}

printf 'deploy manual container image: ok\n'
