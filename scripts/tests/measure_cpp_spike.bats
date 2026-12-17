#!/usr/bin/env bats
# Tests of scripts/hardening/measure_cpp_spike.sh argument and environment checks; nothing is measured.

setup() {
  script="$BATS_TEST_DIRNAME/../hardening/measure_cpp_spike.sh"
}

@test "a missing corpus directory exits 2 and names it" {
  run env CPP_LS_BIN=/bin/true "$script" "$BATS_TEST_TMPDIR/absent"
  [ "$status" -eq 2 ]
  [[ "$output" == *"absent is not a directory"* ]]
}

@test "a missing cpp_ls binary exits 2 with the install command" {
  mkdir -p "$BATS_TEST_TMPDIR/corpus"
  run env CPP_LS_BIN=/nonexistent/cpp_ls "$script" "$BATS_TEST_TMPDIR/corpus"
  [ "$status" -eq 2 ]
  [[ "$output" == *"cargo install cpp_ls --version =0.6.1 --locked"* ]]
}
