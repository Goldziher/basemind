#!/usr/bin/env bats
# Tests of scripts/hardening/measure_external_index.sh. Argument handling and failure cleanup only: a
# real run needs an indexer and a basemind build.

setup() {
  script="$BATS_TEST_DIRNAME/../hardening/measure_external_index.sh"
}

@test "no arguments prints the usage" {
  run "$script"
  [ "$status" -ne 0 ]
  [[ "$output" == *"usage: measure_external_index.sh CORPUS_DIR INDEXER [SAMPLES]"* ]]
}

@test "an unknown indexer is refused before anything runs" {
  run "$script" "$BATS_TEST_TMPDIR" cobol
  [ "$status" -eq 2 ]
  [[ "$output" == *"unknown indexer 'cobol'"* ]]
}

@test "a corpus that is not a directory is refused" {
  run "$script" "$BATS_TEST_TMPDIR/missing" clang
  [ "$status" -eq 2 ]
  [[ "$output" == *"is not a directory"* ]]
}

@test "a failing scan reports its output and leaves no basemind.toml behind" {
  stubs="$BATS_TEST_TMPDIR/stubs"
  corpus="$BATS_TEST_TMPDIR/corpus"
  mkdir -p "$stubs" "$corpus"
  printf '#!/usr/bin/env bash\necho scan-broke >&2\nexit 3\n' >"$stubs/basemind"
  chmod +x "$stubs/basemind"
  BASEMIND_BIN="$stubs/basemind" run "$script" "$corpus" clang
  [ "$status" -eq 1 ]
  [[ "$output" == *"the scan failed"* ]]
  [ ! -e "$corpus/basemind.toml" ]
}
