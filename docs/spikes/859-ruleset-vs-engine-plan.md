# Spike 859: language ruleset-versus-engine plan

Desk review of the plan in the issue, using its own numbers plus the #799 and #842 findings. Nothing was run or rebuilt.

## What the plan decides

For each language it picks one of: tsg stays primary, tsg becomes fallback under a precise engine, new ruleset, improved ruleset, or a vendored `locals` query. Candidates are scored `U^2 x G x A / C` and a new ruleset needs score at least 30, `A >= 2`, symbols extracted, and mostly lexical binding. Four languages pass: C and Rust now, C++ and Kotlin behind their spikes.

## Review

Strengths:

- It names the real gap: Rust, C, C++, Kotlin, PHP, Dart, Elixir, D and SCSS have no `locals` query in the pack and so get `ResolveEngine::None` (every reference a name match). The vendored `locals` floor (row 13, #860) is cheap and correct to do first.
- It orders prerequisites (#838 ruleset hash in cache key, #837 sweep, #836 failure causes) before ruleset work, which avoids manual epoch bumps and undiagnosable failures.
- It keeps tsg as fallback under the component architecture, consistent with #799.

Weaknesses and risks:

- **The score is subjective.** `U`, `G` and `A` are judgment values; row order near the cut (score 30 vs 32) is not stable. Treat the gate as a prioritisation aid, and require the measured precision gate (at most 1 wrong in 40) as the real admission test.
- **Rust is scored as a new ruleset (L cost) and also has #842.** Spike 842 shows rust-analyzer reaches 80/80 correct but costs 1-7 GB; a lexical `rust.tsg` cannot resolve method calls or traits, so its expected gain is limited to paths and local bindings. The ruleset should be justified as the budget-free fallback only, with its precision measured against `ra_ap_*` before it becomes default.
- **C and C++ binding is not mostly lexical** (macros, overloads, templates, includes). The gate's "mostly lexical" clause is the weak point for rows 4 and 6; the cpp_ls spike (#823) and scip-clang decide C++.
- **Kotlin (#868)** is gated on #821. The desk evaluation of 821 recommends not adopting kotlin-analyzer, which makes a Kotlin ruleset more likely; Kotlin typing (extensions, inference) will cap its precision.
- **Java dominates the improve list** (#862, #831, #830) while the plan keeps `A = 2`; that matches the #822 recommendation to stay on tsg.
- **Authoring cost is high:** about 17 items, with several L-cost rulesets, are scheduled for 0.36.0. The release scope should be cut by the sweep results, not by score alone.

## Verdict: adopt with changes

Adopt the plan's structure and phase ordering. Changes: (a) make the 1-in-40 measured gate, not the score, the admission test for every new ruleset; (b) mark C, C++ and Rust rulesets as fallback-only until measured; (c) schedule #860 and the three prerequisites strictly before any new ruleset; (d) re-score after the #837 sweep, since six rulesets have never been swept.

## Could not be measured here, and the measurement to run

1. **Sweep baseline.** #837 harness on one public corpus per language with a ruleset: build-failure rate, degraded-file rate, peak RSS, time. Needed to fill the "never swept" rows and re-score.
2. **Name-only precision for the nine languages without `locals`.** Fixed-seed 40-edge sample per language (Rust measured about 7%; others unknown). Decides whether #860 alone is enough.
3. **Locals gain.** After vendoring #860, re-sample the same edges; the delta is the value of a full ruleset on top.
4. **Ruleset authoring cost.** Time-box one C ruleset prototype and record lines, fixtures and sampled precision to replace the S/M/L estimates.
5. **Binary and build impact.** Each new `.tsg` is included data, so measure `size` of the release binary and clean build time with all new rulesets enabled.
6. **Usage inputs.** The survey shares quoted are external; confirm against telemetry or the target users' repositories if any exist.
