use super::*;
use crate::config::ConfigV1;

fn roles() -> PathRoles {
    PathRoles::from_scan(&ConfigV1::with_defaults().scan)
}

#[test]
fn definition_kinds_are_boosted_and_context_chunks_are_not() {
    assert_eq!(definition_bias("function"), DEFINITION_BONUS);
    assert_eq!(definition_bias("struct"), DEFINITION_BONUS);
    assert_eq!(definition_bias("module"), 0.0);
    assert_eq!(definition_bias(""), 0.0);
}

#[test]
fn test_paths_are_demoted_by_directory_and_by_file_name() {
    for path in [
        "tests/search.rs",
        "src/__tests__/a.ts",
        "pkg/testdata/in.go",
        "src/foo_test.go",
        "src/test_foo.py",
        "web/app.spec.ts",
        "web/app.test.tsx",
        "svc/conftest.py",
        "src/search_tests.rs",
    ] {
        assert_eq!(test_demotion(path, &roles()), -TEST_PENALTY, "{path}");
    }
}

#[test]
fn source_paths_are_not_taken_for_tests() {
    for path in [
        "src/search.rs",
        "src/latest.rs",
        "src/contest/mod.rs",
        "src/attest.py",
        "testing.rs",
    ] {
        assert_eq!(test_demotion(path, &roles()), 0.0, "{path}");
    }
}

#[test]
fn generated_paths_are_demoted() {
    for path in [
        "api/v1.pb.go",
        "proto/svc_pb2.py",
        "web/app.min.js",
        "src/generated/schema.rs",
        "lib/model.g.dart",
        "src/types.generated.ts",
    ] {
        assert_eq!(generated_demotion(path), -GENERATED_PENALTY, "{path}");
    }
    assert_eq!(generated_demotion("src/generator.rs"), 0.0);
    assert_eq!(generated_demotion("src/search.rs"), 0.0);
}

#[test]
fn vendored_paths_are_demoted_by_directory_only() {
    for path in [
        "vendor/lib/a.go",
        "web/node_modules/x/index.js",
        "third_party/z/z.c",
        ".venv/lib/site-packages/a.py",
    ] {
        assert_eq!(vendored_demotion(path), -VENDORED_PENALTY, "{path}");
    }
    assert_eq!(vendored_demotion("src/vendor.rs"), 0.0);
}

#[test]
fn depth_penalty_is_free_then_linear_then_capped() {
    assert_eq!(depth_penalty("a/b/c/d/file.rs"), 0.0);
    assert_eq!(depth_penalty("a/b/c/d/e/file.rs"), -DEPTH_PENALTY_PER_LEVEL);
    assert_eq!(depth_penalty("a/b/c/d/e/f/file.rs"), -2.0 * DEPTH_PENALTY_PER_LEVEL);
    assert_eq!(depth_penalty("a/b/c/d/e/f/g/h/i/j/k/l/m/file.rs"), -MAX_DEPTH_PENALTY);
    assert_eq!(depth_penalty("file.rs"), 0.0);
}

#[test]
fn contribution_totals_the_signals_that_apply() {
    let contribution = SignalContribution::of("vendor/tests/a/b/c/d/e/x.go", "function", &roles());
    assert_eq!(contribution.definition, DEFINITION_BONUS);
    assert_eq!(contribution.test, -TEST_PENALTY);
    assert_eq!(contribution.vendored, -VENDORED_PENALTY);
    assert_eq!(contribution.generated, 0.0);
    assert_eq!(contribution.depth, -3.0 * DEPTH_PENALTY_PER_LEVEL);
    assert_eq!(
        contribution.total(),
        DEFINITION_BONUS - TEST_PENALTY - VENDORED_PENALTY - 3.0 * DEPTH_PENALTY_PER_LEVEL
    );
}

#[test]
fn reordering_without_signals_keeps_the_fused_order() {
    assert_eq!(reordered(&[0.0, 0.0, 0.0]), vec![0, 1, 2]);
    assert_eq!(reordered(&[]), Vec::<usize>::new());
}

#[test]
fn a_demoted_hit_sinks_and_a_boosted_one_rises_past_its_neighbours() {
    // Position 0 is demoted by 1.5 (past 1), position 2 boosted by 2 (past 1 and 0).
    assert_eq!(reordered(&[-1.5, 0.0, 2.0]), vec![2, 1, 0]);
}

#[test]
fn equal_keys_keep_the_fused_order() {
    // Keys: 0 - 1 = -1, 1 - 0 = 1, 2 - 1 = 1: the last two tie.
    assert_eq!(reordered(&[1.0, 0.0, 1.0]), vec![0, 1, 2]);
}
