use super::*;

const A: [u8; 32] = [1; 32];
const B: [u8; 32] = [2; 32];

fn delta(changed: usize, removed: usize) -> IndexDelta {
    IndexDelta {
        changed: (0..changed).map(|i| format!("src/c{i}.ts")).collect(),
        removed: (0..removed).map(|i| format!("src/r{i}.ts")).collect(),
    }
}

#[test]
fn only_files_a_resolver_reads_are_resolver_config() {
    let cases = [
        ("package.json", true),
        ("packages/ui/package.json", true),
        ("tsconfig.json", true),
        ("apps/web/tsconfig.base.json", true),
        ("jsconfig.json", true),
        ("pnpm-workspace.yaml", true),
        ("Cargo.toml", true),
        ("crates/a/Cargo.toml", true),
        ("go.mod", true),
        ("go.work", true),
        ("svc/pyproject.toml", true),
        ("setup.cfg", true),
        ("setup.py", true),
        ("pom.xml", true),
        ("build.gradle", true),
        ("build.gradle.kts", true),
        ("src/app.ts", false),
        ("tsconfig.txt", false),
        ("mytsconfig.json", false),
        ("package.json.bak", false),
        ("docs/package-lock.json", false),
        ("src/Cargo.toml.rs", false),
    ];
    for (rel, expected) in cases {
        assert_eq!(is_resolver_config(rel), expected, "{rel}");
    }
}

#[test]
fn the_state_round_trips_and_rejects_foreign_records() {
    let state = ResolveState::current(true, A);
    let bytes = state.encode();
    assert_eq!(bytes.len(), STATE_LEN);
    assert_eq!(ResolveState::decode(&bytes), Some(state));

    let mut other_version = bytes.clone();
    other_version[0] = STATE_VERSION.wrapping_add(1);
    let cases: [(&str, Vec<u8>); 3] = [
        ("another layout revision", other_version),
        ("truncated", bytes[..STATE_LEN - 1].to_vec()),
        ("empty", Vec::new()),
    ];
    for (name, record) in cases {
        assert_eq!(ResolveState::decode(&record), None, "{name}");
    }
}

#[test]
fn the_state_distinguishes_every_input() {
    let base = ResolveState::current(false, A);
    assert_ne!(base.encode(), ResolveState::current(true, A).encode());
    assert_ne!(base.encode(), ResolveState::current(false, B).encode());
}

struct Case {
    name: &'static str,
    probes_complete: bool,
    dirty: bool,
    stored: Option<ResolveState>,
    current: ResolveState,
    indexed_before: usize,
    delta: IndexDelta,
    expected: ResolveMode,
}

fn recorded() -> Option<ResolveState> {
    Some(ResolveState::current(false, A))
}

fn case(name: &'static str, expected: ResolveMode) -> Case {
    Case {
        name,
        probes_complete: true,
        dirty: false,
        stored: recorded(),
        current: ResolveState::current(false, A),
        indexed_before: 100,
        delta: delta(1, 0),
        expected,
    }
}

#[test]
fn the_mode_follows_what_changed_and_what_the_last_pass_ran_under() {
    use ResolveMode::{Incremental, Skipped, Wholesale};
    use WholesaleReason as Why;
    let mut stale_epoch = ResolveState::current(false, A);
    stale_epoch.epoch = stale_epoch.epoch.wrapping_add(1);
    let mut other_build = ResolveState::current(false, A);
    other_build.build = !other_build.build;
    let cases = [
        case("one changed file goes scoped", Incremental),
        Case {
            delta: delta(0, 1),
            ..case("one removed file goes scoped", Incremental)
        },
        Case {
            delta: delta(0, 0),
            ..case("nothing changed skips the pass", Skipped)
        },
        Case {
            delta: delta(25, 0),
            ..case("exactly the threshold is still scoped", Incremental)
        },
        Case {
            delta: delta(20, 6),
            ..case("changes and removals add up", Wholesale(Why::TooManyChanges))
        },
        Case {
            delta: delta(26, 0),
            ..case("past the threshold is wholesale", Wholesale(Why::TooManyChanges))
        },
        Case {
            indexed_before: 0,
            delta: delta(40, 0),
            stored: None,
            probes_complete: false,
            ..case("a first scan is wholesale", Wholesale(Why::FirstScan))
        },
        Case {
            probes_complete: false,
            ..case("incomplete probe rows are wholesale", Wholesale(Why::ProbesIncomplete))
        },
        Case {
            dirty: true,
            delta: delta(0, 0),
            ..case("an owed pass is wholesale", Wholesale(Why::Interrupted))
        },
        Case {
            stored: None,
            delta: delta(0, 0),
            ..case("a missing record is wholesale", Wholesale(Why::NoState))
        },
        Case {
            current: ResolveState::current(true, A),
            delta: delta(0, 0),
            ..case("a precision flip is wholesale", Wholesale(Why::PreciseChanged))
        },
        Case {
            current: ResolveState::current(false, B),
            delta: delta(0, 0),
            ..case("a config digest change is wholesale", Wholesale(Why::ConfigChanged))
        },
        Case {
            stored: Some(stale_epoch),
            ..case("another resolver epoch is wholesale", Wholesale(Why::ResolverChanged))
        },
        Case {
            stored: Some(other_build),
            ..case("another build is wholesale", Wholesale(Why::ResolverChanged))
        },
    ];
    for case in cases {
        let stored = case.stored.as_ref().map(ResolveState::encode);
        let mode = decide(&ModeInputs {
            probes_complete: case.probes_complete,
            dirty: case.dirty,
            stored: stored.as_deref(),
            current: &case.current,
            indexed_before: case.indexed_before,
            delta: &case.delta,
        });
        assert_eq!(mode, case.expected, "{}", case.name);
    }
}

#[test]
fn an_undecodable_record_is_wholesale() {
    let current = ResolveState::current(false, A);
    let mode = decide(&ModeInputs {
        probes_complete: true,
        dirty: false,
        stored: Some(&[9, 9, 9]),
        current: &current,
        indexed_before: 100,
        delta: &delta(0, 0),
    });
    assert_eq!(mode, ResolveMode::Wholesale(WholesaleReason::ResolverChanged));
}

#[test]
fn reasons_and_modes_have_stable_names() {
    assert_eq!(ResolveMode::Skipped.as_str(), "skipped");
    assert_eq!(ResolveMode::Incremental.as_str(), "incremental");
    assert_eq!(
        ResolveMode::Wholesale(WholesaleReason::ConfigChanged).as_str(),
        "wholesale"
    );
    assert_eq!(WholesaleReason::TooManyChanges.as_str(), "too_many_changes");
}

fn digest_of(dir: &Path, candidates: &[&str]) -> [u8; 32] {
    let keys: Vec<String> = candidates.iter().map(|rel| (*rel).to_string()).collect();
    config_digest(dir, "working", &keys, &[])
}

fn write(dir: &Path, rel: &str, body: &str) {
    let path = dir.join(rel);
    std::fs::create_dir_all(path.parent().expect("a parent")).expect("mkdir");
    std::fs::write(path, body).expect("write");
}

#[test]
fn the_config_digest_moves_with_a_config_file_and_only_with_one() {
    let dir = tempfile::tempdir().expect("tempdir");
    write(dir.path(), "tsconfig.json", "{}");
    write(dir.path(), "src/app.ts", "export const a = 1;\n");
    let candidates = ["src/app.ts", "tsconfig.json"];
    let before = digest_of(dir.path(), &candidates);
    assert_eq!(
        before,
        digest_of(dir.path(), &candidates),
        "stable for an unchanged tree"
    );

    write(dir.path(), "src/app.ts", "export const a = 12345;\n");
    assert_eq!(
        before,
        digest_of(dir.path(), &candidates),
        "a source edit is not a config edit"
    );

    write(dir.path(), "tsconfig.json", "{\"compilerOptions\":{}}");
    let edited = digest_of(dir.path(), &candidates);
    assert_ne!(before, edited, "a config file's size changed");

    write(dir.path(), "package.json", "{}");
    let added = digest_of(dir.path(), &["src/app.ts", "tsconfig.json", "package.json"]);
    assert_ne!(edited, added, "a config file appeared");

    std::fs::remove_file(dir.path().join("package.json")).expect("remove");
    assert_ne!(
        added,
        digest_of(dir.path(), &["src/app.ts", "tsconfig.json"]),
        "a config file left the candidates"
    );
    assert_ne!(
        digest_of(dir.path(), &["src/app.ts", "tsconfig.json"]),
        digest_of(dir.path(), &["src/app.ts", "tsconfig.json", "package.json"]),
        "a candidate that cannot be stat'ed is not the same as an absent one"
    );
}

#[test]
fn the_config_digest_is_scoped_to_the_view_and_reads_list_only_files() {
    let dir = tempfile::tempdir().expect("tempdir");
    write(dir.path(), "package.json", "{}");
    let keys = vec!["package.json".to_string()];
    assert_ne!(
        config_digest(dir.path(), "working", &keys, &[]),
        config_digest(dir.path(), "other", &keys, &[])
    );

    let listed = vec![(
        "go.mod".to_string(),
        ListedEntry {
            kind: crate::config::list_only::ListKind::Data,
            size_bytes: 10,
            mtime: 5,
        },
    )];
    let touched = vec![(
        "go.mod".to_string(),
        ListedEntry {
            mtime: 6,
            ..listed[0].1
        },
    )];
    assert_ne!(
        config_digest(dir.path(), "working", &keys, &listed),
        config_digest(dir.path(), "working", &keys, &touched)
    );
}
