#!/usr/bin/env bats
# Tests of scripts/hardening/measure_ra_deep.sh. The helper and the driver are stubs, so nothing is
# built, no workspace is loaded and no process is measured.

setup() {
  script="$BATS_TEST_DIRNAME/../hardening/measure_ra_deep.sh"
  repo="$BATS_TEST_TMPDIR/repo"
  mkdir -p "$repo"
  : >"$repo/Cargo.toml"
  export RESOLVER_RUST_BIN="$BATS_TEST_TMPDIR/helper"
  export MEASURE_DRIVER_BIN="$BATS_TEST_TMPDIR/driver"
  printf '#!/usr/bin/env bash\n' >"$RESOLVER_RUST_BIN"
  chmod +x "$RESOLVER_RUST_BIN"
  export TMPDIR="$BATS_TEST_TMPDIR"
}

# A driver stub: hits, initial peak MB, initial seconds, resident MB.
driver() {
  cat >"$MEASURE_DRIVER_BIN" <<STUB
#!/usr/bin/env bash
printf '%s\t%s\n' rust_files 100 lookups 200 lookup_hits $1 initial_index_peak_rss_mb $2 \
  initial_index_seconds $3 resident_rss_mb $4 resident_peak_rss_mb 900 resident_batch_seconds 1.5
printf 'ARGS=%s\n' "\$*" >"$BATS_TEST_TMPDIR/driver.args"
STUB
  chmod +x "$MEASURE_DRIVER_BIN"
}

@test "no argument prints the usage and exits 2" {
  run "$script"
  [ "$status" -eq 2 ]
  [[ "$output" == *"usage: measure_ra_deep.sh"* ]]
}

@test "a directory with no Cargo.toml exits 2" {
  mkdir "$BATS_TEST_TMPDIR/empty"
  run "$script" "$BATS_TEST_TMPDIR/empty"
  [ "$status" -eq 2 ]
  [[ "$output" == *"holds no Cargo.toml"* ]]
}

@test "an unknown option exits 2" {
  run "$script" "$repo" --verbose
  [ "$status" -eq 2 ]
}

@test "numbers inside both bars pass and report initial indexing apart from resident" {
  driver 180 950 12.5 640
  run "$script" "$repo"
  [ "$status" -eq 0 ]
  [[ "$output" == *"initial indexing"*"peak_rss_mb=950"*"seconds=12.5"* ]]
  [[ "$output" == *"resident after first query"*"rss_mb=640"* ]]
  [[ "$output" == *"PASS  initial indexing <= 30 s"* ]]
  [[ "$output" == *"PASS  resident RSS <= 1024 MB"* ]]
}

@test "a resident set over the bar fails even when the initial peak is the larger number" {
  driver 180 4000 12.5 2048
  run "$script" "$repo"
  [ "$status" -eq 1 ]
  [[ "$output" == *"FAIL  resident RSS <= 1024 MB"* ]]
}

@test "a slow initial indexing fails" {
  driver 180 950 31 640
  run "$script" "$repo"
  [ "$status" -eq 1 ]
  [[ "$output" == *"FAIL  initial indexing <= 30 s"* ]]
}

@test "a helper that answered no lookup fails" {
  driver 0 100 1 100
  run "$script" "$repo"
  [ "$status" -eq 1 ]
  [[ "$output" == *"FAIL  the helper answered at least one lookup"* ]]
}

@test "the bars come from the environment" {
  driver 180 950 31 2000
  RA_MAX_SECONDS=60 RA_MAX_RESIDENT_MB=4096 run "$script" "$repo"
  [ "$status" -eq 0 ]
}

@test "the lookup count and the memory ceiling reach the driver" {
  driver 180 950 12 640
  run "$script" "$repo" --lookups 7 --memory-mb 512
  [ "$status" -eq 0 ]
  grep -q " 7 512" "$BATS_TEST_TMPDIR/driver.args"
}

@test "the baseline scan is skipped without BASEMIND_BIN" {
  driver 180 950 12 640
  run "$script" "$repo"
  [[ "$output" == *"skipped: set BASEMIND_BIN"* ]]
}
