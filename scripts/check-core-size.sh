#!/usr/bin/env bash
# Fail when the released core grows past its recorded ceiling (ADR-0063, #844).
#
# Usage: check-core-size.sh [--target <triple>] [--features <set>] [--record]
#
# Builds the core (`slim` by default), strips a copy like the release archive, and compares its bytes
# against `benchmarks/core-size.json`. `--record` rewrites that triple's entry with the measurement
# (and 10% headroom) instead of checking it; commit the result with the measurement in the message.
set -euo pipefail

target=""
features="slim"
record=false
while [[ $# -gt 0 ]]; do
  case "$1" in
  --target)
    target="${2:?missing target triple}"
    shift 2
    ;;
  --features)
    features="${2:?missing feature set}"
    shift 2
    ;;
  --record)
    record=true
    shift
    ;;
  *)
    echo "check-core-size: unknown argument $1" >&2
    exit 2
    ;;
  esac
done

baseline="$(dirname "$0")/../benchmarks/core-size.json"
measured="$(scripts/measure-size.sh --features "$features" ${target:+--target "$target"} --json)"

if $record; then
  python3 - "$baseline" "$measured" <<'PY'
import json, sys
path, measured = sys.argv[1], json.loads(sys.argv[2])
data = json.load(open(path)) if __import__("os").path.exists(path) else {}
entry = {
    "features": measured["features"],
    "strip_bytes": measured["strip_bytes"],
    "text_bytes": measured["text_bytes"],
    "ceiling_bytes": int(measured["strip_bytes"] * 1.1),
}
data.setdefault("triples", {})[measured["target"]] = entry
with open(path, "w") as handle:
    json.dump(data, handle, indent=2)
    handle.write("\n")
print(f"recorded {measured['target']}: {entry}")
PY
  exit 0
fi

python3 - "$baseline" "$measured" <<'PY'
import json, sys
baseline, measured = sys.argv[1], json.loads(sys.argv[2])
try:
    entry = json.load(open(baseline))["triples"][measured["target"]]
except (FileNotFoundError, KeyError):
    print(f"no core-size baseline for {measured['target']}; run scripts/check-core-size.sh --record and commit it")
    sys.exit(0)
if entry["features"] != measured["features"]:
    print(f"{measured['target']} is baselined for `{entry['features']}`, not `{measured['features']}`; re-record it")
    sys.exit(1)
print(f"{measured['target']} ({measured['features']}): {measured['strip_bytes']} bytes stripped, ceiling {entry['ceiling_bytes']}")
if measured["strip_bytes"] > entry["ceiling_bytes"]:
    print(
        f"core grew past its ceiling by {measured['strip_bytes'] - entry['ceiling_bytes']} bytes; "
        "move an engine out or raise the ceiling with the reason in the commit",
        file=sys.stderr,
    )
    sys.exit(1)
PY
