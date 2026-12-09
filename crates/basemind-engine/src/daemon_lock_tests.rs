//! Unit tests for the daemon lock and the machine registry.

use super::*;

#[test]
fn self_pid_is_live_and_a_bogus_pid_is_not() {
    assert!(pid_is_live(std::process::id()), "our own pid is live");
    // A pid well above any real one on a fresh machine reads as dead.
    assert!(!pid_is_live(0x7FFF_FFFE), "an absent pid is not live");
}

/// The pid of a process that has exited is not live, even while a handle to it is still held:
/// `child` keeps one open on Windows until it is dropped.
#[test]
fn an_exited_process_is_not_live_while_its_handle_is_held() {
    let mut child = std::process::Command::new(std::env::current_exe().expect("this test binary"))
        .arg("--list")
        .stdout(std::process::Stdio::null())
        .spawn()
        .expect("spawn a child");
    assert!(child.wait().expect("wait for the child").success());
    assert!(!pid_is_live(child.id()), "an exited process is not live");
}

#[test]
fn a_live_daemon_is_found_by_pid_in_any_generation_and_a_dead_one_is_not() {
    let root = tempfile::tempdir().expect("tempdir");
    let record = |pid: u32, version: &str, started_unix: i64| {
        serde_json::json!({
            "pid": pid, "kind": "comms", "dir": "/tmp/comms", "version": version, "started_unix": started_unix,
        })
        .to_string()
    };
    let me = std::process::id();
    assert!(
        registered_daemon_in(root.path(), me).is_none(),
        "an empty registry names nobody"
    );

    std::fs::write(
        root.path().join("comms-dead.pid"),
        record(0x7FFF_FFFE, "0.33.0", now_unix()),
    )
    .expect("write");
    assert!(
        registered_daemon_in(root.path(), 0x7FFF_FFFE).is_none(),
        "a dead pid is nobody"
    );

    let other = root.path().join("g7");
    std::fs::create_dir_all(&other).expect("mkdir generation");
    std::fs::write(other.join("comms-x.pid"), record(me, "0.99.0", now_unix())).expect("write");
    let found = registered_daemon_in(root.path(), me).expect("a record in another generation");
    assert_eq!(found.version, "0.99.0");

    std::fs::write(root.path().join("comms-old.pid"), record(me, "0.33.0", now_unix())).expect("write");
    let found = registered_daemon_in(root.path(), me).expect("a record in the registry root");
    assert_eq!(found.version, "0.33.0", "the pre-generation layout is read too");
}

/// A registry that does not exist is an empty, complete census; a record that cannot be read may
/// be a live daemon's, so the census that skips it says it is incomplete, and still lists the rest.
#[test]
fn a_record_that_cannot_be_read_leaves_the_census_incomplete() {
    let root = tempfile::tempdir().expect("tempdir");
    let missing = registered_daemons_in(&root.path().join("daemons"));
    assert_eq!(
        missing,
        DaemonCensus {
            daemons: Vec::new(),
            complete: true
        }
    );

    let record = serde_json::json!({
        "pid": std::process::id(), "kind": "comms", "dir": "/tmp/comms", "version": "0.34.0", "started_unix": now_unix(),
    });
    std::fs::create_dir_all(root.path().join("g1/comms-unreadable.pid")).expect("a record that cannot be read");
    std::fs::write(root.path().join("g1/comms-live.pid"), record.to_string()).expect("write");
    let census = registered_daemons_in(root.path());
    assert!(!census.complete);
    let listed: Vec<String> = census.daemons.into_iter().map(|daemon| daemon.record.version).collect();
    assert_eq!(listed, ["0.34.0"]);
}

/// Every live daemon is listed with where it recorded itself, so the blob sweep can tell a release up
/// to 0.33 (registry root) from a later one (a generation directory). Dead ones and records outside
/// a generation directory are not.
#[test]
fn every_live_daemon_is_listed_with_whether_it_predates_the_generations() {
    let root = tempfile::tempdir().expect("tempdir");
    let record = |pid: u32, version: &str| {
        serde_json::json!({
            "pid": pid, "kind": "comms", "dir": "/tmp/comms", "version": version, "started_unix": now_unix(),
        })
        .to_string()
    };
    let me = std::process::id();
    let write = |rel: &str, body: String| {
        let path = root.path().join(rel);
        std::fs::create_dir_all(path.parent().expect("a parent")).expect("mkdir");
        std::fs::write(path, body).expect("write");
    };
    write("comms-old.pid", record(me, "0.33.0"));
    write("comms-dead.pid", record(0x7FFF_FFFE, "0.32.0"));
    write("g1/comms-new.pid", record(me, "0.34.0"));
    write("g1/comms-dead.pid", record(0x7FFF_FFFE, "0.34.0"));
    write("scratch/comms-stray.pid", record(me, "0.99.0"));

    let census = registered_daemons_in(root.path());
    assert!(census.complete);
    let mut listed: Vec<(String, bool)> = census
        .daemons
        .into_iter()
        .map(|daemon| (daemon.record.version, daemon.pre_generation))
        .collect();
    listed.sort();

    assert_eq!(listed, [("0.33.0".to_string(), true), ("0.34.0".to_string(), false)]);
    assert!(
        root.path().join("comms-dead.pid").exists() && root.path().join("g1/comms-dead.pid").exists(),
        "listing is read-only"
    );
}

/// A 0.33 daemon was killed and left its record; its pid now belongs to a newer daemon. The
/// stale record is older than that process, so it does not name it.
#[cfg(any(target_os = "macos", target_os = "linux", windows))]
#[test]
fn a_record_older_than_the_process_under_its_pid_does_not_name_that_process() {
    let root = tempfile::tempdir().expect("tempdir");
    let record = |version: &str, started_unix: i64| {
        serde_json::json!({
            "pid": std::process::id(), "kind": "comms", "dir": "/tmp/comms", "version": version,
            "started_unix": started_unix,
        })
        .to_string()
    };
    std::fs::write(root.path().join("comms-stale.pid"), record("0.33.0", 1)).expect("write");
    assert!(registered_daemon_in(root.path(), std::process::id()).is_none());

    let current = root.path().join("g7");
    std::fs::create_dir_all(&current).expect("mkdir generation");
    std::fs::write(current.join("comms-x.pid"), record("0.99.0", now_unix())).expect("write");
    let found = registered_daemon_in(root.path(), std::process::id()).expect("the record it wrote");
    assert_eq!(found.version, "0.99.0");
}

#[test]
fn a_record_written_by_an_older_binary_still_parses_as_a_comms_daemon() {
    let old_shape = br#"{"pid":4242,"comms_dir":"/tmp/old-comms","version":"0.22.0","started_unix":17}"#;
    let record: DaemonRecord = serde_json::from_slice(old_shape).expect("an old-shape record must still parse");
    assert_eq!(record.kind, DaemonKind::Comms, "an untagged record is a comms daemon");
    assert_eq!(
        record.dir,
        PathBuf::from("/tmp/old-comms"),
        "the directory survives the rename"
    );
    assert_eq!(record.pid, 4242);
    assert_eq!(
        (record.process_start, record.boot),
        (None, None),
        "no start recorded: the wall-clock rule applies"
    );
}

#[test]
fn acquire_admits_one_owner_then_reports_already_held() {
    let machine = tempfile::tempdir().expect("machine tempdir");
    let comms = tempfile::tempdir().expect("comms tempdir");
    let first =
        DaemonLock::acquire_at(DaemonKind::Comms, comms.path(), "9.9.9", machine.path()).expect("first acquire");
    assert!(
        matches!(first, DaemonLockOutcome::Acquired(_)),
        "the first daemon wins the lock"
    );
    match DaemonLock::acquire_at(DaemonKind::Comms, comms.path(), "9.9.9", machine.path()).expect("second acquire") {
        DaemonLockOutcome::AlreadyHeld(Some(record)) => {
            assert_eq!(record.pid, std::process::id(), "the holder record names us");
            assert_eq!(
                record.process_start,
                crate::boot_identity::process_start(std::process::id()),
                "and our process start"
            );
        }
        other => panic!("a second acquire must report AlreadyHeld with the holder, got {other:?}"),
    }
}

/// A daemon spawned while the previous one drains (endpoint gone, lock still held) must wait for
/// the lock and become the daemon, not converge and leave none behind.
#[test]
fn a_contender_waits_out_a_holder_that_does_not_answer_and_takes_the_lock() {
    let machine = tempfile::tempdir().expect("machine tempdir");
    let comms = tempfile::tempdir().expect("comms tempdir");
    let draining =
        DaemonLock::acquire_at(DaemonKind::Comms, comms.path(), "9.9.9", machine.path()).expect("holder acquires");
    let releaser = std::thread::spawn(move || {
        std::thread::sleep(std::time::Duration::from_millis(300));
        drop(draining);
    });
    let windows = (std::time::Duration::from_secs(10), std::time::Duration::from_millis(20));
    let outcome = DaemonLock::acquire_waiting(
        DaemonKind::Comms,
        comms.path(),
        "9.9.9",
        machine.path(),
        windows,
        || false,
    )
    .expect("contend");
    releaser.join().expect("release");
    assert!(
        matches!(outcome, DaemonLockOutcome::Acquired(_)),
        "the successor takes over once the draining holder lets go, got {outcome:?}"
    );
}

/// A holder that answers is a live daemon: converge at once, without waiting.
#[test]
fn a_contender_converges_at_once_on_a_holder_that_answers() {
    let machine = tempfile::tempdir().expect("machine tempdir");
    let comms = tempfile::tempdir().expect("comms tempdir");
    let _live =
        DaemonLock::acquire_at(DaemonKind::Comms, comms.path(), "9.9.9", machine.path()).expect("holder acquires");
    let started = std::time::Instant::now();
    let windows = (std::time::Duration::from_secs(10), std::time::Duration::from_millis(20));
    let outcome = DaemonLock::acquire_waiting(
        DaemonKind::Comms,
        comms.path(),
        "9.9.9",
        machine.path(),
        windows,
        || true,
    )
    .expect("contend");
    assert!(matches!(outcome, DaemonLockOutcome::AlreadyHeld(_)));
    assert!(started.elapsed() < std::time::Duration::from_secs(2));
}

#[test]
fn count_prunes_dead_holders_and_counts_live_ones() {
    let machine = tempfile::tempdir().expect("machine tempdir");
    let comms = tempfile::tempdir().expect("comms tempdir");
    let held = DaemonLock::acquire_at(DaemonKind::Comms, comms.path(), "9.9.9", machine.path()).expect("acquire");
    assert!(matches!(held, DaemonLockOutcome::Acquired(_)));
    assert_eq!(
        live_daemons_in(machine.path()).len(),
        1,
        "our live daemon is counted once"
    );

    // Plant a registry entry for a dead pid; the scan must prune it.
    let dead = DaemonRecord {
        pid: 0x7FFF_FFFE,
        kind: DaemonKind::Comms,
        dir: PathBuf::from("/nonexistent"),
        version: "9.9.9".to_string(),
        blob_schema: None,
        started_unix: now_unix(),
        process_start: None,
        boot: None,
        host: None,
        pid_namespace: None,
    };
    let dead_path = machine.path().join("dead.pid");
    write_record(&dead_path, &dead);
    assert_eq!(
        live_daemons_in(machine.path()).len(),
        1,
        "the dead holder is pruned, only the live one counts"
    );
    assert!(!dead_path.exists(), "the dead pidfile was reaped");
}

/// Another pid namespace on one kernel: the reader's identity and the record's differ. A container
/// that shares a data home gets this, and must neither prune nor name nor take over the record.
const THIS_NAMESPACE: u64 = 0x1111;
const OTHER_NAMESPACE: u64 = 0x2222;

fn foreign_record(pid: u32) -> DaemonRecord {
    DaemonRecord {
        pid,
        kind: DaemonKind::Comms,
        dir: PathBuf::from("/nonexistent"),
        version: "9.9.9".to_string(),
        blob_schema: None,
        started_unix: now_unix(),
        process_start: None,
        boot: None,
        host: None,
        pid_namespace: Some(OTHER_NAMESPACE),
    }
}

/// A record written in another pid namespace names a process this one cannot see. Its pid reads
/// gone here, but the record is neither stale nor this process's to prune: it stays, it is listed,
/// and it is never named as the holder of the local process that may carry its pid.
#[test]
fn a_foreign_record_is_kept_and_never_named_as_a_local_holder() {
    use crate::boot_identity::PidState;

    let machine = tempfile::tempdir().expect("machine tempdir");
    let record = foreign_record(0x7FFF_FFFE);
    let path = machine.path().join("comms-foreign.pid");
    write_record(&path, &record);

    let listed = live_daemons_judged_by(machine.path(), |_pid| PidState::Gone, Some(THIS_NAMESPACE));
    assert_eq!(listed.iter().map(|r| r.pid).collect::<Vec<_>>(), [record.pid]);
    assert!(path.exists(), "a foreign record is not this process's to prune");

    let root = tempfile::tempdir().expect("registry root");
    write_record(&root.path().join("comms-foreign.pid"), &record);
    assert!(
        registered_daemon_judged_by(root.path(), record.pid, |_pid| PidState::Live, Some(THIS_NAMESPACE)).is_none(),
        "the pid names a foreign process, not a local one"
    );
    assert_eq!(
        count_recorded_in(root.path(), DaemonKind::Comms, Some(THIS_NAMESPACE)),
        1,
        "a foreign record counts toward the ceiling"
    );
    assert_eq!(
        count_recorded_in(root.path(), DaemonKind::Comms, Some(OTHER_NAMESPACE)),
        0,
        "in its own namespace the unused pid is gone"
    );

    let dir = tempfile::tempdir().expect("daemon dir");
    write_record(&dir.path().join(DAEMON_PID_FILE), &record);
    assert!(
        recorded_holder_judged_by(dir.path(), |_pid| PidState::Live, Some(THIS_NAMESPACE)).is_none(),
        "a foreign record is not a holder this process may signal"
    );
}

/// A record of an older release names no pid namespace. It is judged by its pid exactly as before,
/// in whichever namespace the reader runs.
#[test]
fn a_record_without_a_pid_namespace_is_judged_by_its_pid_as_before() {
    use crate::boot_identity::PidState;

    let machine = tempfile::tempdir().expect("machine tempdir");
    let record = DaemonRecord {
        pid_namespace: None,
        ..foreign_record(0x7FFF_FFFE)
    };
    let path = machine.path().join("comms-old.pid");
    write_record(&path, &record);

    let listed = live_daemons_judged_by(machine.path(), |_pid| PidState::Live, Some(THIS_NAMESPACE));
    assert_eq!(listed.iter().map(|r| r.pid).collect::<Vec<_>>(), [record.pid]);

    let listed = live_daemons_judged_by(machine.path(), |_pid| PidState::Gone, Some(THIS_NAMESPACE));
    assert!(listed.is_empty());
    assert!(!path.exists(), "a local gone holder is pruned as before");
}

/// Pid namespace inodes are not host-unique, so a record that names another machine is foreign even
/// when its namespace inode reads equal here. One without a host is judged by its namespace, as an
/// older release's was.
#[test]
fn a_record_of_another_host_is_foreign_even_with_the_same_namespace() {
    let record = DaemonRecord {
        host: Some("host:elsewhere".to_string()),
        pid_namespace: Some(THIS_NAMESPACE),
        ..foreign_record(0x7FFF_FFFE)
    };
    assert!(record.is_foreign_with(Some("host:here"), Some(THIS_NAMESPACE)));
    assert!(!record.is_foreign_with(Some("host:elsewhere"), Some(THIS_NAMESPACE)));

    let old = DaemonRecord {
        host: None,
        ..record.clone()
    };
    assert!(
        !old.is_foreign_with(Some("host:here"), Some(THIS_NAMESPACE)),
        "a record with no host is judged by its namespace, not taken for foreign"
    );
}

/// A foreign record of another generation is not swept when its directory or lock reads gone here:
/// neither says anything about a process this namespace cannot see.
#[test]
fn a_foreign_record_of_another_generation_is_not_swept_by_this_one() {
    let root = tempfile::tempdir().expect("registry root");
    let generation = root.path().join("g9");
    std::fs::create_dir_all(&generation).expect("another generation's registry");
    let path = generation.join("comms-foreign.pid");
    write_record(&path, &foreign_record(0x7FFF_FFFE));

    assert_eq!(
        prune_other_generations_in(root.path(), false, Some(THIS_NAMESPACE)),
        0,
        "a foreign record's directory and lock are not evidence here"
    );
    assert!(path.exists(), "only a reader in its own namespace can prune it");

    assert_eq!(
        prune_other_generations_in(root.path(), false, Some(OTHER_NAMESPACE)),
        1,
        "the control: from its own namespace the missing directory proves it gone"
    );
    assert!(!path.exists());
}

/// The writer lock a daemon takes is the same record: a foreign holder refuses it even when the
/// lock file reads free here, because taking it would put a second writer over one data home.
#[test]
fn the_writer_lock_refuses_to_take_over_a_foreign_record() {
    let machine = tempfile::tempdir().expect("machine tempdir");
    let comms = tempfile::tempdir().expect("comms tempdir");
    let foreign = foreign_record(0x7FFF_FFFE);
    write_record(&comms.path().join(DAEMON_PID_FILE), &foreign);

    match DaemonLock::acquire_at_in(
        DaemonKind::Comms,
        comms.path(),
        "9.9.9",
        machine.path(),
        Some(THIS_NAMESPACE),
    )
    .expect("refuse a foreign record")
    {
        DaemonLockOutcome::AlreadyHeld(Some(record)) => assert_eq!(record, foreign),
        other => panic!("a foreign holder must not be taken over, got {other:?}"),
    }
    assert_eq!(
        lock_state(comms.path()),
        LockState::Absent,
        "the lock was not even opened"
    );

    // Control: the same record without an identity is not foreign, so the free lock is taken.
    write_record(
        &comms.path().join(DAEMON_PID_FILE),
        &DaemonRecord {
            pid_namespace: None,
            ..foreign
        },
    );
    let acquired = DaemonLock::acquire_at_in(
        DaemonKind::Comms,
        comms.path(),
        "9.9.9",
        machine.path(),
        Some(THIS_NAMESPACE),
    )
    .expect("acquire a local record");
    assert!(matches!(acquired, DaemonLockOutcome::Acquired(_)));
}

/// A record whose process Windows refuses to open may name a live daemon of another account or
/// sandbox sharing the data home: it is listed and its pidfile kept, never pruned as dead.
#[test]
fn a_record_whose_process_refuses_to_be_opened_is_kept() {
    use crate::boot_identity::{PidState, windows_state};
    const ERROR_ACCESS_DENIED: i32 = 5;
    let machine = tempfile::tempdir().expect("machine tempdir");
    let record = DaemonRecord {
        pid: 0x7FFF_FFFE,
        kind: DaemonKind::Comms,
        dir: PathBuf::from("/nonexistent"),
        version: "9.9.9".to_string(),
        blob_schema: None,
        started_unix: now_unix(),
        process_start: None,
        boot: None,
        host: None,
        pid_namespace: None,
    };
    let path = machine.path().join("unopenable.pid");
    write_record(&path, &record);

    let unopenable = |_pid: u32| windows_state(Err(Some(ERROR_ACCESS_DENIED)));
    let listed = live_daemons_judged_by(machine.path(), unopenable, crate::boot_identity::namespace());
    assert_eq!(listed.iter().map(|r| r.pid).collect::<Vec<_>>(), [record.pid]);
    assert!(path.exists(), "the pidfile is kept");

    assert!(
        live_daemons_judged_by(machine.path(), |_pid| PidState::Gone, crate::boot_identity::namespace()).is_empty()
    );
    assert!(!path.exists(), "a gone process's pidfile is pruned");
}

/// A daemon whose process Windows refuses to open may be one of another account or sandbox sharing
/// the data home: the census the blob sweep holds namespaces by lists it, in every generation, but
/// it is not named as the holder of a pid.
#[test]
fn a_daemon_whose_process_refuses_to_be_opened_holds_but_is_not_named() {
    use crate::boot_identity::{PidState, windows_state};
    const ERROR_ACCESS_DENIED: i32 = 5;
    const PID: u32 = 0x7FFF_FFFE;
    let root = tempfile::tempdir().expect("tempdir");
    let record = |version: &str| DaemonRecord {
        pid: PID,
        kind: DaemonKind::Comms,
        dir: PathBuf::from("/nonexistent"),
        version: version.to_string(),
        blob_schema: None,
        started_unix: now_unix(),
        process_start: None,
        boot: None,
        host: None,
        pid_namespace: None,
    };
    write_record(&root.path().join("comms-old.pid"), &record("0.33.0"));
    std::fs::create_dir_all(root.path().join("g1")).expect("mkdir generation");
    write_record(&root.path().join("g1/comms-new.pid"), &record("0.34.0"));
    let unopenable = |_pid: u32| windows_state(Err(Some(ERROR_ACCESS_DENIED)));

    let listed: Vec<(String, bool)> =
        registered_daemons_judged_by(root.path(), unopenable, crate::boot_identity::namespace())
            .daemons
            .into_iter()
            .map(|daemon| (daemon.record.version, daemon.pre_generation))
            .collect();
    assert_eq!(listed, [("0.33.0".to_string(), true), ("0.34.0".to_string(), false)]);
    assert!(
        registered_daemons_judged_by(root.path(), |_pid| PidState::Gone, crate::boot_identity::namespace())
            .daemons
            .is_empty()
    );

    assert_eq!(
        registered_daemon_judged_by(root.path(), PID, unopenable, crate::boot_identity::namespace()),
        None
    );
    let named = registered_daemon_judged_by(
        root.path(),
        PID,
        |_pid| PidState::Live,
        crate::boot_identity::namespace(),
    )
    .expect("a live holder");
    assert_eq!(named.version, "0.33.0");
}

#[test]
fn the_ceiling_counts_each_kind_separately() {
    let machine = tempfile::tempdir().expect("machine tempdir");
    let comms = tempfile::tempdir().expect("comms tempdir");
    let shells = tempfile::tempdir().expect("shells tempdir");
    let _comms_lock =
        DaemonLock::acquire_at(DaemonKind::Comms, comms.path(), "9.9.9", machine.path()).expect("comms acquire");
    let _shells_lock =
        DaemonLock::acquire_at(DaemonKind::Shells, shells.path(), "9.9.9", machine.path()).expect("shells acquire");

    assert_eq!(live_daemons_in(machine.path()).len(), 2, "both families are registered");
    let comms_only = live_daemons_of_in(machine.path(), DaemonKind::Comms);
    assert_eq!(comms_only.len(), 1, "a shells daemon does not count against comms");
    assert_eq!(comms_only[0].dir, comms.path(), "the comms entry names the comms dir");
    assert_eq!(
        live_daemons_of_in(machine.path(), DaemonKind::Shells).len(),
        1,
        "the shells daemon is counted under its own kind"
    );
}

/// A registry record as a release up to 0.33 writes it. Serialized, not formatted: a Windows `dir`
/// holds backslashes, which JSON must escape.
fn comms_record(pid: u32, dir: &str) -> String {
    serde_json::json!({"pid": pid, "kind": "comms", "dir": dir, "version": "0.33.0", "started_unix": 1}).to_string()
}

/// What a release up to 0.33 sees of the registry: the `*.pid` files directly in its root.
fn flat_scan(root: &Path) -> Vec<PathBuf> {
    std::fs::read_dir(root)
        .expect("read registry root")
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| path.extension().and_then(|e| e.to_str()) == Some("pid"))
        .collect()
}

#[test]
fn this_generations_daemons_register_where_a_pre_generation_scan_cannot_see_them() {
    assert_eq!(
        daemons_dir(),
        daemons_root().join(format!("g{RENDEZVOUS_GENERATION}")),
        "the registry this binary writes and lists is its generation's subdirectory"
    );

    let root = tempfile::tempdir().expect("registry root");
    let comms = tempfile::tempdir().expect("comms tempdir");
    let own = generation_registry_in(root.path());
    let held = DaemonLock::acquire_at(DaemonKind::Comms, comms.path(), "9.9.9", &own).expect("acquire");
    assert!(matches!(held, DaemonLockOutcome::Acquired(_)));

    assert_eq!(live_daemons_in(&own).len(), 1, "registered in its own generation");
    assert_eq!(
        flat_scan(root.path()),
        Vec::<PathBuf>::new(),
        "nothing a release up to 0.33 would list, stop or prune"
    );
}

#[test]
fn listings_cover_this_generation_only_and_the_ceiling_counts_all_of_them() {
    let root = tempfile::tempdir().expect("registry root");
    let comms = tempfile::tempdir().expect("comms tempdir");
    let own = generation_registry_in(root.path());
    let _held = DaemonLock::acquire_at(DaemonKind::Comms, comms.path(), "9.9.9", &own).expect("acquire");

    let other = root.path().join(format!("g{}", RENDEZVOUS_GENERATION + 6));
    std::fs::create_dir_all(&other).expect("another generation's registry");
    let not_a_generation = root.path().join("gone");
    std::fs::create_dir_all(&not_a_generation).expect("unrelated directory");
    let pre_generation = root.path().join("comms-flat.pid");
    let other_live = other.join("comms-live.pid");
    let other_dead = other.join("comms-dead.pid");
    let other_unreadable = other.join("comms-newer-shape.pid");
    let live = std::process::id();
    std::fs::write(&pre_generation, comms_record(live, "/tmp/pre-generation")).expect("write");
    std::fs::write(&other_live, comms_record(live, "/tmp/other-generation")).expect("write");
    std::fs::write(&other_dead, comms_record(0x7FFF_FFFE, "/tmp/dead")).expect("write");
    std::fs::write(&other_unreadable, br#"{"pid":"a later shape"}"#).expect("write");
    std::fs::write(not_a_generation.join("comms-x.pid"), comms_record(live, "/tmp/x")).expect("write");

    let listed = live_daemons_of_in(&own, DaemonKind::Comms);
    assert_eq!(listed.len(), 1, "only this generation's daemon is listed: {listed:?}");
    assert_eq!(listed[0].dir, comms.path());
    assert_eq!(
        count_other_generations_in(root.path(), DaemonKind::Comms, crate::boot_identity::namespace()),
        2
    );
    assert_eq!(
        count_all_generations_in(root.path(), DaemonKind::Comms),
        3,
        "this generation's, the pre-generation one and the other generation's live one"
    );
    assert_eq!(count_all_generations_in(root.path(), DaemonKind::Shells), 0);
    for kept in [&pre_generation, &other_live, &other_dead, &other_unreadable] {
        assert!(kept.exists(), "{} is another generation's to prune", kept.display());
    }
}

#[test]
fn the_lock_state_tells_absent_free_and_held_apart() {
    let dir = tempfile::tempdir().expect("tempdir");
    let machine = tempfile::tempdir().expect("machine tempdir");
    assert_eq!(lock_state(dir.path()), LockState::Absent);
    assert_eq!(lock_state(&dir.path().join("missing")), LockState::Absent);

    let held = DaemonLock::acquire_at(DaemonKind::Comms, dir.path(), "9.9.9", machine.path()).expect("acquire");
    assert!(matches!(held, DaemonLockOutcome::Acquired(_)));
    assert_eq!(lock_state(dir.path()), LockState::Held);

    drop(held);
    assert_eq!(lock_state(dir.path()), LockState::Free);
    let again = DaemonLock::acquire_at(DaemonKind::Comms, dir.path(), "9.9.9", machine.path()).expect("acquire");
    assert!(
        matches!(again, DaemonLockOutcome::Acquired(_)),
        "testing the lock does not keep it"
    );
}

/// A registry record whose pid was reused counts as a live daemon for good, unless something
/// that can prove the daemon gone removes it.
#[test]
fn records_of_other_generations_are_pruned_only_when_their_daemon_is_provably_gone() {
    let root = tempfile::tempdir().expect("registry root");
    let dirs = tempfile::tempdir().expect("daemon dirs");
    let other = root.path().join(format!("g{}", RENDEZVOUS_GENERATION + 3));
    let own = generation_registry_in(root.path());
    std::fs::create_dir_all(&other).expect("another generation's registry");
    std::fs::create_dir_all(&own).expect("this generation's registry");
    let live = std::process::id();
    let daemon_dir = |name: &str, lock: bool| {
        let dir = dirs.path().join(name);
        std::fs::create_dir_all(&dir).expect("daemon dir");
        if lock {
            std::fs::write(dir.join(DAEMON_LOCK_FILE), b"").expect("lock file");
        }
        dir
    };
    let record = |registry: &Path, name: &str, dir: &Path| {
        let path = registry.join(format!("comms-{name}.pid"));
        std::fs::write(&path, comms_record(live, &dir.to_string_lossy())).expect("write record");
        path
    };
    let unlocked = daemon_dir("unlocked", true);
    let running = daemon_dir("running", true);
    let other_scheme = daemon_dir("other-scheme", false);
    let holder = OpenOptions::new()
        .read(true)
        .write(true)
        .open(running.join(DAEMON_LOCK_FILE))
        .expect("open lock");
    holder.try_lock_exclusive().expect("hold the running daemon's lock");

    let dir_gone = record(root.path(), "dir-gone", &dirs.path().join("removed"));
    let lock_free = record(&other, "lock-free", &unlocked);
    let lock_held = record(&other, "lock-held", &running);
    let no_lock = record(&other, "no-lock", &other_scheme);
    let ours = record(&own, "ours", &dirs.path().join("removed"));
    let unreadable = other.join("comms-newer-shape.pid");
    std::fs::write(&unreadable, br#"{"pid":"a later shape"}"#).expect("write");
    assert_eq!(
        count_other_generations_in(root.path(), DaemonKind::Comms, crate::boot_identity::namespace()),
        4
    );

    assert_eq!(
        prune_other_generations_in(root.path(), true, crate::boot_identity::namespace()),
        2,
        "a dry run counts"
    );
    assert!(dir_gone.exists() && lock_free.exists(), "and removes nothing");

    assert_eq!(
        prune_other_generations_in(root.path(), false, crate::boot_identity::namespace()),
        2
    );
    assert!(!dir_gone.exists(), "its directory is gone");
    assert!(!lock_free.exists(), "its lock is free");
    assert!(lock_held.exists(), "a held lock is a running daemon");
    assert!(no_lock.exists(), "no daemon.lock proves nothing");
    assert!(unreadable.exists(), "an unreadable record may be a later shape");
    assert!(ours.exists(), "this generation prunes its own records by pid");
    assert_eq!(
        count_other_generations_in(root.path(), DaemonKind::Comms, crate::boot_identity::namespace()),
        2
    );
    drop(holder);
}

#[test]
fn a_record_an_older_release_wrote_for_a_shells_daemon_still_parses_and_is_kept() {
    let machine = tempfile::tempdir().expect("machine tempdir");
    let path = machine.path().join("shells-legacy.pid");
    let record = format!(
        r#"{{"pid":{},"kind":"shells","dir":"/tmp/x","version":"0.33.0","started_unix":1}}"#,
        std::process::id()
    );
    std::fs::write(&path, record).expect("write legacy record");

    let parsed = read_record(&path).expect("a shells record from an older release still parses");
    assert_eq!(parsed.kind, DaemonKind::Shells);
    assert_eq!(live_daemons_of_in(machine.path(), DaemonKind::Shells).len(), 1);
    assert!(live_daemons_of_in(machine.path(), DaemonKind::Comms).is_empty());
    assert!(path.exists(), "a live legacy daemon's record is not reaped as corrupt");
}

#[test]
fn a_record_naming_the_removed_agent_kind_is_reaped_without_crashing() {
    let machine = tempfile::tempdir().expect("machine tempdir");
    let path = machine.path().join("legacy.pid");
    let record = |kind: &str| {
        format!(
            r#"{{"pid":{},"kind":"{kind}","dir":"/tmp/x","version":"1","started_unix":1}}"#,
            std::process::id()
        )
    };
    // Control: the same record with a live kind parses, so only the kind can explain the reap.
    std::fs::write(&path, record("comms")).expect("write control record");
    assert!(read_record(&path).is_some(), "fixture is otherwise valid");
    std::fs::write(&path, record("agent")).expect("write legacy record");
    assert!(read_record(&path).is_none(), "the removed kind no longer parses");
    assert!(live_daemons_in(machine.path()).is_empty());
    assert!(!path.exists(), "the unreadable record is reaped like any corrupt one");
}

#[test]
fn drop_releases_the_lock_and_removes_the_registry_entry() {
    let machine = tempfile::tempdir().expect("machine tempdir");
    let comms = tempfile::tempdir().expect("comms tempdir");
    {
        let held = DaemonLock::acquire_at(DaemonKind::Comms, comms.path(), "9.9.9", machine.path()).expect("acquire");
        assert!(matches!(held, DaemonLockOutcome::Acquired(_)));
        assert_eq!(live_daemons_in(machine.path()).len(), 1);
    }
    assert_eq!(
        live_daemons_in(machine.path()).len(),
        0,
        "dropping the lock deregisters the daemon"
    );
    let reacquired =
        DaemonLock::acquire_at(DaemonKind::Comms, comms.path(), "9.9.9", machine.path()).expect("re-acquire");
    assert!(matches!(reacquired, DaemonLockOutcome::Acquired(_)));
}

#[cfg(unix)]
#[test]
fn drop_unlocks_even_if_the_open_file_description_is_shared() {
    let machine = tempfile::tempdir().expect("machine tempdir");
    let comms = tempfile::tempdir().expect("comms tempdir");
    let held = DaemonLock::acquire_at(DaemonKind::Comms, comms.path(), "9.9.9", machine.path()).expect("acquire");
    let DaemonLockOutcome::Acquired(held) = held else {
        panic!("must acquire a fresh lock");
    };
    let inherited = held.lock.try_clone().expect("duplicate the lock fd");
    drop(held);
    let reacquired =
        DaemonLock::acquire_at(DaemonKind::Comms, comms.path(), "9.9.9", machine.path()).expect("re-acquire");
    assert!(matches!(reacquired, DaemonLockOutcome::Acquired(_)));
    drop(inherited);
}

/// A concurrent fork/exec carries a copy of a just-dropped lock's fd until it execs, so the lock
/// reads as held for a few ms with no record behind it. Re-acquiring right after a drop must
/// still win rather than report a phantom peer.
#[test]
fn reacquire_after_drop_wins_despite_concurrent_fork_exec() {
    let machine = tempfile::tempdir().expect("machine tempdir");
    let comms = tempfile::tempdir().expect("comms tempdir");
    let stop = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let spawners: Vec<_> = (0..4)
        .map(|_| {
            let stop = stop.clone();
            std::thread::spawn(move || {
                while !stop.load(std::sync::atomic::Ordering::Relaxed) {
                    let _ = std::process::Command::new("true").status();
                }
            })
        })
        .collect();
    let mut phantom_holders = 0;
    for _ in 0..200 {
        match DaemonLock::acquire_at(DaemonKind::Comms, comms.path(), "9.9.9", machine.path()).expect("acquire") {
            DaemonLockOutcome::Acquired(lock) => drop(lock),
            DaemonLockOutcome::AlreadyHeld(_) => phantom_holders += 1,
        }
    }
    stop.store(true, std::sync::atomic::Ordering::Relaxed);
    for spawner in spawners {
        spawner.join().expect("spawner thread");
    }
    assert_eq!(phantom_holders, 0, "a released lock was reported as held by a peer");
}

/// A wait too long to represent as a deadline is a wait without one, not an overflow.
#[test]
fn a_contender_with_an_unrepresentable_wait_takes_over_once_the_holder_lets_go() {
    let machine = tempfile::tempdir().expect("machine tempdir");
    let comms = tempfile::tempdir().expect("comms tempdir");
    let draining =
        DaemonLock::acquire_at(DaemonKind::Comms, comms.path(), "9.9.9", machine.path()).expect("holder acquires");
    let releaser = std::thread::spawn(move || {
        std::thread::sleep(std::time::Duration::from_millis(100));
        drop(draining);
    });
    let windows = (std::time::Duration::MAX, std::time::Duration::from_millis(20));
    let outcome = DaemonLock::acquire_waiting(
        DaemonKind::Comms,
        comms.path(),
        "9.9.9",
        machine.path(),
        windows,
        || false,
    )
    .expect("contend");
    releaser.join().expect("release");
    assert!(matches!(outcome, DaemonLockOutcome::Acquired(_)), "got {outcome:?}");
}

#[test]
fn an_oversized_pidfile_reads_as_no_record() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("1.pid");
    std::fs::write(&file, vec![b' '; (1 << 20) + 1]).unwrap();
    assert!(read_record(&file).is_none());
}
