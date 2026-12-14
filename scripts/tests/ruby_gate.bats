#!/usr/bin/env bats
# Tests of scripts/ruby_gate.sh. `cargo` is a stub on PATH that records its arguments and the
# environment the script sets, so nothing is built or run.

usage_line="usage: ruby_gate.sh gate <app-dir> <app-dir> [...] | budget"
cargo_prefix="test --release -p basemind-engine --lib --features code-intel-ruby"
cargo_suffix="-- --ignored --exact --nocapture"

setup() {
  script="$BATS_TEST_DIRNAME/../ruby_gate.sh"
  stubs="$BATS_TEST_TMPDIR/stubs"
  mkdir -p "$stubs"
  export CARGO_LOG="$BATS_TEST_TMPDIR/cargo.log"
  cat >"$stubs/cargo" <<'STUB'
#!/usr/bin/env bash
printf 'ARGS=%s\nAPPS=%s\nREPORT=%s\n' "$*" "${BASEMIND_RUBY_GATE_APPS-unset}" "${BASEMIND_RUBY_GATE_REPORT-unset}" >>"$CARGO_LOG"
STUB
  chmod +x "$stubs/cargo"
  mkdir -p "$BATS_TEST_TMPDIR/app_one" "$BATS_TEST_TMPDIR/app_two"
}

ruby_gate() {
  env -u BASEMIND_RUBY_GATE_REPORT PATH="$stubs:$PATH" "$script" "$@"
}

@test "no mode prints the usage and exits 2" {
  run ruby_gate
  [ "$status" -eq 2 ]
  [ "$output" = "$usage_line" ]
}

@test "an unknown mode prints the usage and exits 2" {
  run ruby_gate publish
  [ "$status" -eq 2 ]
  [ "$output" = "$usage_line" ]
  [ ! -e "$CARGO_LOG" ]
}

@test "gate with fewer than two app directories exits 2 without running cargo" {
  run ruby_gate gate "$BATS_TEST_TMPDIR/app_one"
  [ "$status" -eq 2 ]
  [ "$output" = "$usage_line" ]
  [ ! -e "$CARGO_LOG" ]
}

@test "gate names an app that is not a directory and exits 2" {
  run ruby_gate gate "$BATS_TEST_TMPDIR/app_one" "$BATS_TEST_TMPDIR/missing"
  [ "$status" -eq 2 ]
  [ "$output" = "ruby_gate: $BATS_TEST_TMPDIR/missing is not a directory" ]
  [ ! -e "$CARGO_LOG" ]
}

@test "gate runs the precision test once with the apps joined by colons and the default report" {
  run ruby_gate gate "$BATS_TEST_TMPDIR/app_one" "$BATS_TEST_TMPDIR/app_two"
  [ "$status" -eq 0 ]
  one="$(cd "$BATS_TEST_TMPDIR/app_one" && pwd)"
  two="$(cd "$BATS_TEST_TMPDIR/app_two" && pwd)"
  expected="ARGS=$cargo_prefix intel::ruby_prism::gate::the_prism_engine_is_at_most_one_wrong_in_forty_sampled_edges_per_app $cargo_suffix
APPS=$one:$two
REPORT=/tmp/ruby_gate_report.tsv"
  [ "$(cat "$CARGO_LOG")" = "$expected" ]
}

@test "gate keeps the report path the caller sets" {
  BASEMIND_RUBY_GATE_REPORT="$BATS_TEST_TMPDIR/report.tsv" PATH="$stubs:$PATH" \
    run "$script" gate "$BATS_TEST_TMPDIR/app_one" "$BATS_TEST_TMPDIR/app_two"
  [ "$status" -eq 0 ]
  grep -Fxq "REPORT=$BATS_TEST_TMPDIR/report.tsv" "$CARGO_LOG"
}

@test "budget runs the time test and then the memory test" {
  run ruby_gate budget
  [ "$status" -eq 0 ]
  expected="ARGS=$cargo_prefix intel::ruby_prism::budget::the_prism_pass_over_a_large_synthetic_tree_stays_in_its_time_budget $cargo_suffix
APPS=unset
REPORT=unset
ARGS=$cargo_prefix intel::ruby_prism::budget::the_prism_pass_over_a_large_synthetic_tree_stays_in_its_memory_budget $cargo_suffix
APPS=unset
REPORT=unset"
  [ "$(cat "$CARGO_LOG")" = "$expected" ]
}

@test "budget with an extra argument exits 2 without running cargo" {
  run ruby_gate budget extra
  [ "$status" -eq 2 ]
  [ "$output" = "$usage_line" ]
  [ ! -e "$CARGO_LOG" ]
}

@test "a failing cargo run fails the script with its status" {
  printf '#!/usr/bin/env bash\nexit 101\n' >"$stubs/cargo"
  run ruby_gate budget
  [ "$status" -eq 101 ]
}
