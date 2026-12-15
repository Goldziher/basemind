use super::*;

fn write(root: &Path, rel: &str, body: &str) {
    let path = root.join(rel);
    fs::create_dir_all(path.parent().expect("a parent")).expect("mkdir");
    fs::write(path, body).expect("write");
}

/// What `run` reads under `root`. Recordings are process-wide, so reads of tests running beside
/// this one land in the set too; their paths are absolute keys and are dropped.
fn observe(root: &Path, run: impl FnOnce()) -> Recorded {
    let recording = Recording::begin(root, |_| false);
    run();
    let mut recorded = recording.finish();
    recorded.entries.retain(|(_, key), _| !key.starts_with(ABSOLUTE_MARK));
    recorded
}

fn file_entry(recorded: &Recorded, rel: &str) -> Option<Observation> {
    recorded.file(rel)
}

struct Moved {
    name: &'static str,
    files: &'static [(&'static str, &'static str)],
    read: fn(&Path),
    mutate: fn(&Path),
}

fn probed(root: &Path, rel: &str) -> bool {
    is_file(&root.join(rel), Coverage::Probed)
}

fn moved_cases() -> Vec<Moved> {
    vec![
        Moved {
            name: "an edited file that was read",
            files: &[("cfg/base.shared.json", r#"{"a":1}"#)],
            read: |root| drop(read(&root.join("cfg/base.shared.json"), Coverage::Probed)),
            mutate: |root| write(root, "cfg/base.shared.json", r#"{"a":2}"#),
        },
        Moved {
            name: "a deleted file that was read",
            files: &[("a.json", "{}")],
            read: |root| drop(read(&root.join("a.json"), Coverage::Probed)),
            mutate: |root| fs::remove_file(root.join("a.json")).expect("remove"),
        },
        Moved {
            name: "a file that was missing when read",
            files: &[],
            read: |root| drop(read(&root.join("a.json"), Coverage::Probed)),
            mutate: |root| write(root, "a.json", "{}"),
        },
        Moved {
            name: "a probed file that appeared",
            files: &[],
            read: |root| assert!(!probed(root, "gen/x.ts")),
            mutate: |root| write(root, "gen/x.ts", ""),
        },
        Moved {
            name: "a probed file that vanished",
            files: &[("gen/x.ts", "")],
            read: |root| assert!(probed(root, "gen/x.ts")),
            mutate: |root| fs::remove_file(root.join("gen/x.ts")).expect("remove"),
        },
        Moved {
            name: "a directory that gained a file",
            files: &[("pkg/a.py", "")],
            read: |root| drop(read_dir(&root.join("pkg"))),
            mutate: |root| write(root, "pkg/b.py", ""),
        },
        Moved {
            name: "a directory that lost a file",
            files: &[("pkg/a.py", ""), ("pkg/b.py", "")],
            read: |root| drop(read_dir(&root.join("pkg"))),
            mutate: |root| fs::remove_file(root.join("pkg/b.py")).expect("remove"),
        },
        Moved {
            name: "an ignore file that was edited",
            files: &[(".gitignore", "a\n")],
            read: |root| walk(ignore::WalkBuilder::new(root), root).for_each(drop),
            mutate: |root| write(root, ".gitignore", "b\n"),
        },
        Moved {
            name: "an ignore file that appeared in a subdirectory",
            files: &[("sub/x.txt", "")],
            read: |root| walk(ignore::WalkBuilder::new(root), root).for_each(drop),
            mutate: |root| write(root, "sub/.gitignore", "x.txt\n"),
        },
        Moved {
            name: "a git exclude file that appeared",
            files: &[("x.txt", "")],
            read: |root| walk(ignore::WalkBuilder::new(root), root).for_each(drop),
            mutate: |root| write(root, ".git/info/exclude", "x.txt\n"),
        },
    ]
}

#[test]
fn a_recorded_path_that_moved_makes_the_set_differ_and_only_then() {
    for case in moved_cases() {
        let dir = tempfile::tempdir().expect("tempdir");
        for (rel, body) in case.files {
            write(dir.path(), rel, body);
        }
        let recorded = observe(dir.path(), || (case.read)(dir.path()));
        assert!(!recorded.entries.is_empty(), "{}: something was recorded", case.name);
        assert!(!recorded.differs(dir.path()), "{}: nothing moved yet", case.name);
        (case.mutate)(dir.path());
        assert!(recorded.differs(dir.path()), "{}: the move was seen", case.name);
    }
}

#[test]
fn an_edit_that_keeps_size_and_mtime_is_seen_by_content() {
    let dir = tempfile::tempdir().expect("tempdir");
    write(dir.path(), "tsconfig.base.json", r#"{"paths":{"@a":["a"]}}"#);
    let path = dir.path().join("tsconfig.base.json");
    let mtime = fs::metadata(&path).expect("stat").modified().expect("mtime");
    let recorded = observe(dir.path(), || drop(read(&path, Coverage::Probed)));

    write(dir.path(), "tsconfig.base.json", r#"{"paths":{"@a":["b"]}}"#);
    fs::File::options()
        .write(true)
        .open(&path)
        .expect("open")
        .set_modified(mtime)
        .expect("restore the mtime");
    let after = fs::metadata(&path).expect("stat");
    assert_eq!(after.modified().expect("mtime"), mtime, "the fixture keeps the mtime");
    assert_eq!(
        after.len(),
        r#"{"paths":{"@a":["a"]}}"#.len() as u64,
        "the fixture keeps the size"
    );
    assert!(recorded.differs(dir.path()));
}

#[cfg(unix)]
#[test]
fn a_retargeted_link_makes_the_set_differ() {
    use std::os::unix::fs::symlink;
    let dir = tempfile::tempdir().expect("tempdir");
    write(dir.path(), "one/x.ts", "");
    write(dir.path(), "two/x.ts", "");
    symlink(dir.path().join("one"), dir.path().join("link")).expect("symlink");
    let link_path = dir.path().join("link");
    let recorded = observe(dir.path(), || {
        link(
            &link_path,
            fs::canonicalize(&link_path).ok().as_deref(),
            true,
            Coverage::Probed,
        );
        link(
            &link_path,
            fs::read_link(&link_path).ok().as_deref(),
            false,
            Coverage::Probed,
        );
    });
    assert!(!recorded.differs(dir.path()));
    fs::remove_file(&link_path).expect("unlink");
    symlink(dir.path().join("two"), &link_path).expect("symlink");
    assert!(recorded.differs(dir.path()));
}

#[test]
fn a_path_seen_two_ways_never_matches_again() {
    let dir = tempfile::tempdir().expect("tempdir");
    write(dir.path(), "a.json", "{}");
    let recorded = observe(dir.path(), || {
        note_read(&dir.path().join("a.json"), Some(b"one"), Coverage::Probed);
        note_read(&dir.path().join("a.json"), Some(b"two"), Coverage::Probed);
    });
    assert_eq!(
        file_entry(&recorded, "a.json").map(|seen| seen.seen),
        Some(Seen::Unstable)
    );
    assert!(recorded.differs(dir.path()));
}

#[test]
fn a_probe_and_a_read_of_one_path_agree_on_the_read() {
    let dir = tempfile::tempdir().expect("tempdir");
    write(dir.path(), "a.json", "{}");
    let recorded = observe(dir.path(), || {
        assert!(probed(dir.path(), "a.json"));
        drop(read(&dir.path().join("a.json"), Coverage::Unprobed));
    });
    let seen = file_entry(&recorded, "a.json").expect("recorded");
    assert!(matches!(seen.seen, Seen::Hashed(_)));
    assert!(!seen.probed, "one unprobed route makes the whole entry unprobed");
}

#[test]
fn an_indexed_file_is_not_recorded_but_a_missing_candidate_is() {
    let dir = tempfile::tempdir().expect("tempdir");
    write(dir.path(), "src/a.ts", "");
    let recording = Recording::begin(dir.path(), |rel| rel == "src/a.ts");
    assert!(probed(dir.path(), "src/a.ts"));
    assert!(!probed(dir.path(), "src/a.tsx"));
    let recorded = recording.finish();
    assert_eq!(file_entry(&recorded, "src/a.ts"), None);
    assert_eq!(
        file_entry(&recorded, "src/a.tsx").map(|seen| seen.seen),
        Some(Seen::Absent)
    );
}

#[test]
fn a_path_outside_the_root_is_recorded_absolutely() {
    let root = tempfile::tempdir().expect("tempdir");
    let outside = tempfile::tempdir().expect("tempdir");
    write(outside.path(), "shared/base.json", "{}");
    let recording = Recording::begin(root.path(), |_| false);
    drop(read(&outside.path().join("shared/base.json"), Coverage::Probed));
    let mut recorded = recording.finish();
    let key = format!("{ABSOLUTE_MARK}{}", outside.path().join("shared/base.json").display());
    recorded.entries.retain(|(_, known), _| *known == key);
    assert_eq!(recorded.entries.len(), 1);
    assert!(!recorded.differs(root.path()));
    fs::write(outside.path().join("shared/base.json"), "{ }").expect("edit");
    assert!(recorded.differs(root.path()));
}

#[test]
fn more_reads_or_probes_than_the_bounds_overflow_the_record() {
    struct Flood {
        name: &'static str,
        count: usize,
        hashed: bool,
        overflows: bool,
    }
    let floods = [
        Flood {
            name: "reads at the bound",
            count: MAX_RECORDED_READS,
            hashed: true,
            overflows: false,
        },
        Flood {
            name: "the reads of a tree of tens of thousands of directories",
            count: 60_000,
            hashed: true,
            overflows: false,
        },
        Flood {
            name: "one read past the bound",
            count: MAX_RECORDED_READS + 1,
            hashed: true,
            overflows: true,
        },
        Flood {
            name: "probes at the bound",
            count: MAX_RECORDED_PROBES,
            hashed: false,
            overflows: false,
        },
        Flood {
            name: "one probe past the bound",
            count: MAX_RECORDED_PROBES + 1,
            hashed: false,
            overflows: true,
        },
    ];
    for flood in floods {
        // Not registered: the process-wide recordings of tests running beside this one stay out of it.
        let set = ReadSet {
            root: PathBuf::from("/repo"),
            canonical_root: None,
            indexed: Box::new(|_| false),
            collected: Mutex::default(),
        };
        let seen = if flood.hashed {
            Seen::Hashed([1; HASH_LEN])
        } else {
            Seen::Absent
        };
        for n in 0..flood.count {
            set.note(
                Class::File,
                &PathBuf::from(format!("/repo/f{n}")),
                seen,
                Coverage::Probed,
            );
        }
        let collected = set.collected.lock().expect("lock");
        assert_eq!(collected.overflow, flood.overflows, "{}", flood.name);
        if flood.overflows {
            assert!(
                collected.entries.is_empty(),
                "{}: an overflowed record keeps nothing",
                flood.name
            );
        }
    }
}

fn recorded_with(entries: &[(&str, Seen, bool)]) -> Recorded {
    Recorded {
        entries: entries
            .iter()
            .map(|(rel, seen, probed)| {
                (
                    (Class::File, (*rel).to_string()),
                    Observation {
                        seen: *seen,
                        probed: *probed,
                    },
                )
            })
            .collect(),
        overflow: false,
    }
}

#[test]
fn a_later_pass_adds_what_is_new_and_rebaselines_only_what_it_may() {
    let (one, two) = (Seen::Hashed([1; HASH_LEN]), Seen::Hashed([2; HASH_LEN]));
    let stored = recorded_with(&[
        ("probed.json", one, true),
        ("unprobed.json", one, false),
        ("kept.json", one, true),
    ]);
    let later = recorded_with(&[
        ("probed.json", two, true),
        ("unprobed.json", two, false),
        ("kept.json", two, true),
        ("new.json", two, true),
    ]);
    let refresh = ["probed.json".to_string(), "unprobed.json".to_string()];
    let mut merged = stored;
    merged.absorb(later, &refresh);
    let seen = |rel: &str| file_entry(&merged, rel).map(|entry| entry.seen);
    assert_eq!(
        seen("probed.json"),
        Some(two),
        "a probed input the batch changed is re-baselined"
    );
    assert_eq!(
        seen("unprobed.json"),
        Some(one),
        "an unprobed one is not: the next scan must see it"
    );
    assert_eq!(
        seen("kept.json"),
        Some(one),
        "an input the batch did not change keeps its record"
    );
    assert_eq!(seen("new.json"), Some(two), "a path no earlier pass read is added");
}

#[test]
fn absorbing_past_the_bounds_overflows() {
    let mut stored = Recorded::default();
    let later = Recorded {
        overflow: true,
        ..Recorded::default()
    };
    stored.absorb(later, &[]);
    assert!(stored.overflowed());
}

#[test]
fn the_record_round_trips_and_rejects_a_malformed_one() {
    let recorded = Recorded {
        entries: [
            (
                (Class::File, "a/package.json".to_string()),
                Observation {
                    seen: Seen::Hashed([7; HASH_LEN]),
                    probed: true,
                },
            ),
            (
                (Class::File, "gone.ts".to_string()),
                Observation {
                    seen: Seen::Absent,
                    probed: true,
                },
            ),
            (
                (Class::File, "here.ts".to_string()),
                Observation {
                    seen: Seen::Present,
                    probed: false,
                },
            ),
            (
                (Class::Dir, "pkg".to_string()),
                Observation {
                    seen: Seen::Hashed([9; HASH_LEN]),
                    probed: false,
                },
            ),
            (
                (Class::Link, "l".to_string()),
                Observation {
                    seen: Seen::Unstable,
                    probed: false,
                },
            ),
        ]
        .into_iter()
        .collect(),
        overflow: false,
    };
    let mut bytes = Vec::new();
    recorded.encode(&mut bytes);
    let mut cursor = Cursor::new(&bytes);
    assert_eq!(Recorded::decode(&mut cursor), Some(recorded));
    assert!(cursor.finished());

    let mut bad_class = bytes.clone();
    bad_class[5] = 99;
    for (name, record) in [
        ("truncated", bytes[..bytes.len() - 2].to_vec()),
        ("a class that does not exist", bad_class),
    ] {
        assert_eq!(Recorded::decode(&mut Cursor::new(&record)), None, "{name}");
    }
}

#[test]
fn the_walk_records_the_ignore_files_it_consults() {
    let dir = tempfile::tempdir().expect("tempdir");
    write(dir.path(), ".ignore", "ignored/\n");
    write(dir.path(), "kept/package.json", "{}");
    write(dir.path(), "ignored/package.json", "{}");
    let mut found = Vec::new();
    let recorded = observe(dir.path(), || {
        found = walk(ignore::WalkBuilder::new(dir.path()), dir.path())
            .filter(|entry| entry.file_type().is_some_and(|kind| kind.is_file()))
            .map(|entry| entry.file_name().to_string_lossy().into_owned())
            .collect();
    });
    assert_eq!(found, ["package.json"], "the ignored manifest is not found");
    let seen = |rel: &str| file_entry(&recorded, rel).map(|entry| entry.seen);
    assert!(matches!(seen(".ignore"), Some(Seen::Hashed(_))));
    assert_eq!(seen(".gitignore"), Some(Seen::Absent));
    assert_eq!(seen("kept/.gitignore"), Some(Seen::Absent));
    assert_eq!(seen(".git/info/exclude"), Some(Seen::Absent));
    assert_eq!(
        seen("ignored/.gitignore"),
        None,
        "an ignored directory is never entered"
    );
}
