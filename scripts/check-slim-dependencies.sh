#!/usr/bin/env bash
# Prove the slim core does not link an engine that belongs in a component (ADR-0063, #853).
#
# The whole point of `slim` is that ty/ruff/salsa are reached through the `resolver-python` helper
# (or not at all), never through the core's graph. A dependency that drags any of them in would make
# the helper's raison d'etre false and grow the core by the engine it was meant to remove. Run by
# the `core-size` CI job beside the size gate.
set -euo pipefail

tree="$(cargo tree -p basemind --no-default-features --features slim -e normal --prefix none)"
offenders="$(printf '%s\n' "$tree" | awk '{print $1}' | grep -E '^(salsa|ruff_|ty_|ty-)' | sort -u || true)"
if [[ -n "$offenders" ]]; then
  echo "the slim core links a component engine:" >&2
  while IFS= read -r crate; do printf '  %s\n' "$crate" >&2; done <<<"$offenders"
  echo "move it behind the component, or stop calling this build slim" >&2
  exit 1
fi
printf 'slim links no salsa, ruff or ty crate (%s packages)\n' "$(printf '%s\n' "$tree" | wc -l | tr -d ' ')"
