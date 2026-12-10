use super::*;

const A: Hash = [1; HASH_LEN];
const B: Hash = [2; HASH_LEN];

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
    assert_ne!(base.encode(), base.vouching_for(b"inputs").encode());
    let mut other_rules = base.clone();
    other_rules.rulesets = other_rules.rulesets.wrapping_add(1);
    assert_ne!(base.encode(), other_rules.encode());
    assert!(!base.same_run(&other_rules), "a rule edit is a different resolver");
}

#[test]
fn the_origin_names_the_view_and_the_root() {
    let cases = [
        ("same view and root", ("working", "/r"), ("working", "/r"), true),
        ("another view", ("working", "/r"), ("other", "/r"), false),
        ("another root", ("working", "/r"), ("working", "/s"), false),
        ("fields do not run together", ("ab", "c"), ("a", "bc"), false),
    ];
    for (name, (left_view, left_root), (right_view, right_root), same) in cases {
        let equal = origin(left_view, Path::new(left_root)) == origin(right_view, Path::new(right_root));
        assert_eq!(equal, same, "{name}");
    }
}

struct Case {
    name: &'static str,
    probes_complete: bool,
    dirty: bool,
    stored: Option<ResolveState>,
    current: ResolveState,
    inputs: InputsVerdict,
    indexed_before: usize,
    delta: IndexDelta,
    max_moved: usize,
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
        inputs: InputsVerdict::Unchanged,
        indexed_before: 100,
        delta: delta(1, 0),
        max_moved: 0,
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
    let mut other_rules = ResolveState::current(false, A);
    other_rules.rulesets = other_rules.rulesets.wrapping_add(1);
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
            max_moved: 500,
            delta: delta(300, 100),
            ..case("a configured bound above the default keeps it scoped", Incremental)
        },
        Case {
            max_moved: 500,
            delta: delta(300, 201),
            ..case("past a configured bound is wholesale", Wholesale(Why::TooManyChanges))
        },
        Case {
            max_moved: 2,
            delta: delta(2, 0),
            ..case("a configured bound below the default is scoped at it", Incremental)
        },
        Case {
            max_moved: 2,
            delta: delta(2, 1),
            ..case(
                "a configured bound below the default is wholesale past it",
                Wholesale(Why::TooManyChanges),
            )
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
            ..case(
                "a record for another view or root is wholesale",
                Wholesale(Why::NoState),
            )
        },
        Case {
            inputs: InputsVerdict::NamedChanged,
            delta: delta(0, 0),
            ..case("a named config change is wholesale", Wholesale(Why::ConfigChanged))
        },
        Case {
            inputs: InputsVerdict::ReadsChanged,
            delta: delta(0, 0),
            ..case("a recorded input change is wholesale", Wholesale(Why::InputsChanged))
        },
        Case {
            inputs: InputsVerdict::ReadsChanged,
            ..case(
                "a recorded input change beats a scoped pass",
                Wholesale(Why::InputsChanged),
            )
        },
        Case {
            inputs: InputsVerdict::Unbounded,
            delta: delta(0, 0),
            ..case(
                "an overflowed record is wholesale every time",
                Wholesale(Why::InputsUnbounded),
            )
        },
        Case {
            inputs: InputsVerdict::Missing,
            delta: delta(0, 0),
            ..case("a record without its inputs is wholesale", Wholesale(Why::NoState))
        },
        Case {
            stored: Some(stale_epoch),
            ..case("another resolver epoch is wholesale", Wholesale(Why::ResolverChanged))
        },
        Case {
            stored: Some(other_build),
            ..case("another build is wholesale", Wholesale(Why::ResolverChanged))
        },
        Case {
            stored: Some(other_rules),
            ..case("an edited ruleset is wholesale", Wholesale(Why::ResolverChanged))
        },
    ];
    for case in cases {
        let stored = case.stored.as_ref().map(ResolveState::encode);
        let mode = decide(&ModeInputs {
            probes_complete: case.probes_complete,
            dirty: case.dirty,
            stored: stored.as_deref(),
            current: &case.current,
            inputs: &|| case.inputs,
            indexed_before: case.indexed_before,
            delta: &case.delta,
            max_moved: case.max_moved,
        });
        assert_eq!(mode, case.expected, "{}", case.name);
    }
}

#[test]
fn the_inputs_are_only_re_observed_when_nothing_cheaper_decides() {
    let stored = ResolveState::current(false, A).encode();
    let current = ResolveState::current(false, A);
    let other_precision = ResolveState::current(true, A);
    let never = || -> InputsVerdict { panic!("the inputs were re-observed") };
    // (name, probes complete, dirty, record, state the pass would run under)
    type Case<'a> = (&'a str, bool, bool, Option<&'a [u8]>, &'a ResolveState);
    let cases: [Case; 4] = [
        ("an owed pass", true, true, Some(&stored), &current),
        ("incomplete probes", false, false, Some(&stored), &current),
        ("no record", true, false, None, &current),
        ("a precision flip", true, false, Some(&stored), &other_precision),
    ];
    for (name, probes_complete, dirty, stored, current) in cases {
        let mode = decide(&ModeInputs {
            probes_complete,
            dirty,
            stored,
            current,
            inputs: &never,
            indexed_before: 100,
            delta: &delta(0, 0),
            max_moved: 0,
        });
        assert!(matches!(mode, ResolveMode::Wholesale(_)), "{name}");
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
        inputs: &|| InputsVerdict::Unchanged,
        indexed_before: 100,
        delta: &delta(0, 0),
        max_moved: 0,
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
    let names = [
        (WholesaleReason::ConfigChanged, "config_changed"),
        (WholesaleReason::InputsChanged, "inputs_changed"),
        (WholesaleReason::InputsUnbounded, "inputs_unbounded"),
        (WholesaleReason::TooManyChanges, "too_many_changes"),
    ];
    for (reason, name) in names {
        assert_eq!(reason.as_str(), name);
    }
}

fn write(dir: &Path, rel: &str, body: &str) {
    let path = dir.join(rel);
    std::fs::create_dir_all(path.parent().expect("a parent")).expect("mkdir");
    std::fs::write(path, body).expect("write");
}

fn named_of(dir: &Path, candidates: &[&str]) -> NamedConfigs {
    let keys: Vec<String> = candidates.iter().map(|rel| (*rel).to_string()).collect();
    named_configs(dir, &keys, &[])
}

#[test]
fn the_named_configs_move_with_a_config_file_and_only_with_one() {
    let dir = tempfile::tempdir().expect("tempdir");
    write(dir.path(), "tsconfig.json", "{}");
    write(dir.path(), "src/app.ts", "export const a = 1;\n");
    let candidates = ["src/app.ts", "tsconfig.json"];
    let before = named_of(dir.path(), &candidates);
    assert_eq!(
        before,
        named_of(dir.path(), &candidates),
        "stable for an unchanged tree"
    );

    write(dir.path(), "src/app.ts", "export const a = 12345;\n");
    assert_eq!(
        before,
        named_of(dir.path(), &candidates),
        "a source edit is not a config edit"
    );

    write(dir.path(), "tsconfig.json", "{\"compilerOptions\":{}}");
    let edited = named_of(dir.path(), &candidates);
    assert_ne!(before, edited, "a config file's content changed");

    write(dir.path(), "package.json", "{}");
    let added = named_of(dir.path(), &["src/app.ts", "tsconfig.json", "package.json"]);
    assert_ne!(edited, added, "a config file appeared");

    std::fs::remove_file(dir.path().join("package.json")).expect("remove");
    assert_ne!(
        named_of(dir.path(), &["src/app.ts", "tsconfig.json"]),
        named_of(dir.path(), &["src/app.ts", "tsconfig.json", "package.json"]),
        "a candidate that cannot be read is not the same as an absent one"
    );
}

#[test]
fn a_config_edit_that_keeps_its_size_and_mtime_is_still_seen() {
    let dir = tempfile::tempdir().expect("tempdir");
    write(dir.path(), "package.json", "{\"name\":\"aa\"}");
    let path = dir.path().join("package.json");
    let before_mtime = std::fs::metadata(&path).expect("stat").modified().expect("mtime");
    let before = named_of(dir.path(), &["package.json"]);

    write(dir.path(), "package.json", "{\"name\":\"bb\"}");
    std::fs::File::options()
        .write(true)
        .open(&path)
        .expect("open")
        .set_modified(before_mtime)
        .expect("restore the mtime");
    assert_eq!(
        std::fs::metadata(&path).expect("stat").modified().expect("mtime"),
        before_mtime,
        "the fixture must keep size and mtime"
    );
    assert_ne!(before, named_of(dir.path(), &["package.json"]));
}

#[test]
fn the_named_configs_read_list_only_files() {
    let dir = tempfile::tempdir().expect("tempdir");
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
        named_configs(dir.path(), &[], &listed),
        named_configs(dir.path(), &[], &touched)
    );
}

fn inputs_with(named: &[(&str, u8)]) -> Inputs {
    Inputs {
        named: NamedConfigs(
            named
                .iter()
                .map(|(rel, byte)| ((*rel).to_string(), [*byte; HASH_LEN]))
                .collect(),
        ),
        reads: Recorded::default(),
    }
}

#[test]
fn the_inputs_round_trip_and_reject_a_malformed_record() {
    let inputs = inputs_with(&[("a/package.json", 1), ("tsconfig.json", 2)]);
    let bytes = inputs.encode();
    assert_eq!(Inputs::decode(&bytes), Some(inputs));

    let mut other_version = bytes.clone();
    other_version[0] = INPUTS_VERSION.wrapping_add(1);
    let mut trailing = bytes.clone();
    trailing.push(0);
    let cases: [(&str, Vec<u8>); 4] = [
        ("another layout revision", other_version),
        ("truncated", bytes[..bytes.len() - 1].to_vec()),
        ("trailing bytes", trailing),
        ("empty", Vec::new()),
    ];
    for (name, record) in cases {
        assert_eq!(Inputs::decode(&record), None, "{name}");
    }
}

#[test]
fn the_verdict_follows_the_inputs_row() {
    let dir = tempfile::tempdir().expect("tempdir");
    let named = inputs_with(&[("package.json", 1)]).named;
    let overflowed = Inputs {
        named: named.clone(),
        reads: Recorded::overflowed_marker(),
    };
    let cases = [
        ("no row", None, InputsVerdict::Missing),
        ("an overflowed record", Some(overflowed), InputsVerdict::Unbounded),
        (
            "other named configs",
            Some(inputs_with(&[("package.json", 2)])),
            InputsVerdict::NamedChanged,
        ),
        (
            "everything holds",
            Some(inputs_with(&[("package.json", 1)])),
            InputsVerdict::Unchanged,
        ),
    ];
    for (name, stored, expected) in cases {
        assert_eq!(verdict(dir.path(), stored.as_ref(), &named), expected, "{name}");
    }
}
