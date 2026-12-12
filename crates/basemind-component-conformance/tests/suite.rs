//! The conformance suite, and each fault's host-visible outcome, against the fault component.
//!
//! The suite test is what a component author runs; the tests beside it prove the suite is not
//! vacuous — every fault the binary can inject is caught by something a host actually checks (a
//! decode, the identity rule, a pipe that closes, a deadline, a resident set).

use std::path::PathBuf;
use std::time::{Duration, Instant};

use basemind_component_conformance::{CaseError, Identity, Launcher, Session, cases, run_with, validate_identity};
use basemind_component_protocol::{
    BatchFile, ModuleBatch, ModuleIndex, ModuleItem, PROTOCOL_VERSION, Request, ResolveBatch, Response, decode_response,
};

/// The variable the fault binary reads; the harness sets it explicitly so a developer's own value
/// cannot change what CI runs.
const FAULT_ENV: &str = "BASEMIND_COMPONENT_FAULT";

/// The path the well-behaved fault reports reading outside the batch.
const OK_READ: &str = "vendor/stub.py";

fn identity() -> Identity {
    Identity::new("fault", env!("CARGO_PKG_VERSION"))
}

fn launcher(fault: &str) -> Launcher {
    Launcher::new(
        PathBuf::from(env!("CARGO_BIN_EXE_basemind-component-fault")),
        identity(),
    )
    .env(FAULT_ENV, fault)
}

/// A session for `fault`, handshaken, so a test can drive one call without repeating the setup.
fn session(fault: &str) -> Session {
    let mut session = launcher(fault).start().expect("the fault component starts");
    session.handshake().expect("the handshake answers");
    session
}

fn index() -> Request {
    Request::Index(ModuleIndex { files: Vec::new() })
}

#[test]
fn the_suite_passes_against_a_well_behaved_component() {
    let outcomes = run_with(&launcher("ok"));
    for outcome in &outcomes {
        let verdict = if outcome.ok { "ok  " } else { "FAIL" };
        println!(
            "{verdict} {:<20} {:>6} ms  {}",
            outcome.name, outcome.millis, outcome.detail
        );
    }
    assert_eq!(outcomes.len(), cases().len(), "one outcome per case");
    let failures: Vec<&str> = outcomes
        .iter()
        .filter(|outcome| !outcome.ok)
        .map(|outcome| outcome.name)
        .collect();
    assert!(
        failures.is_empty(),
        "these cases failed: {failures:?}\n{}",
        outcomes
            .iter()
            .filter(|outcome| !outcome.ok)
            .map(|outcome| format!("{}: {}", outcome.name, outcome.detail))
            .collect::<Vec<String>>()
            .join("\n")
    );
}

/// The suite is the whole contract, not whichever cases happen to run: eight cases, one per
/// clause, and a silent drop from the table would show up here.
#[test]
fn the_suite_covers_every_documented_clause() {
    let names: Vec<&str> = cases().iter().map(|case| case.name).collect();
    assert_eq!(
        names,
        [
            "handshake",
            "unknown_method",
            "short_payload",
            "undecodable_header",
            "second_describe",
            "garbage_frame",
            "oversize_frame",
            "deterministic",
        ]
    );
}

#[test]
fn a_garbage_answer_does_not_decode_as_a_response() {
    let mut session = session("garbage");
    let answer = session.call_raw(1, &index()).expect("the producer relays the answer");
    assert_eq!(
        answer.status, 0,
        "the producer passes a component's own answer through with status 0"
    );
    assert!(
        decode_response(&answer.payload).is_err(),
        "a payload that is not an encoded Response must not decode: {:?}",
        String::from_utf8_lossy(&answer.payload)
    );
}

#[test]
fn a_lying_identity_is_refused() {
    let mut session = session("lie_identity");
    let describe = session.describe_call(1).expect("the component describes itself");
    assert_ne!(describe.component, identity().component);
    let error = validate_identity(&identity(), &describe).expect_err("the host refuses another identity");
    assert!(error.to_string().contains("fault-impostor"), "{error}");
}

#[test]
fn a_lying_protocol_version_is_refused() {
    let mut session = session("lie_protocol");
    let describe = session.describe_call(1).expect("the component describes itself");
    assert_ne!(describe.protocol, PROTOCOL_VERSION);
    let error = validate_identity(&identity(), &describe).expect_err("the host refuses another protocol");
    assert!(error.to_string().contains("99"), "{error}");
}

/// A component built for the protocol this one just left is refused: the rule is equality, not
/// "at least", so a helper that would answer with the older message set never receives a call that
/// names a variant it does not have.
#[test]
fn a_v7_only_component_is_refused() {
    let error = refused_protocol("protocol_v7", 7);
    let text = error.to_string();
    assert!(
        text.contains('7') && text.contains(&PROTOCOL_VERSION.to_string()),
        "the refusal must name both versions: {text}"
    );
}

/// One release further behind is refused by the same rule: a component that skipped the version
/// just left is not treated differently from one that missed only the last.
#[test]
fn a_v6_only_component_is_refused() {
    let error = refused_protocol("protocol_v6", 6);
    let text = error.to_string();
    assert!(
        text.contains('6') && text.contains(&PROTOCOL_VERSION.to_string()),
        "the refusal must name both versions: {text}"
    );
}

/// And one three releases behind is refused by the same rule: a component that skipped two versions
/// is not treated differently from one that missed only the last.
#[test]
fn a_v5_only_component_is_refused() {
    let error = refused_protocol("protocol_v5", 5);
    let text = error.to_string();
    assert!(
        text.contains('5') && text.contains(&PROTOCOL_VERSION.to_string()),
        "the refusal must name both versions: {text}"
    );
}

/// Start `fault`, assert it declares `declared`, and return the host's refusal.
fn refused_protocol(fault: &str, declared: u16) -> CaseError {
    let mut session = session(fault);
    let describe = session.describe_call(1).expect("the component describes itself");
    assert_eq!(describe.protocol, declared);
    validate_identity(&identity(), &describe).expect_err("the host refuses an older protocol")
}

#[test]
fn a_crashing_component_ends_the_connection() {
    let mut session = session("crash");
    let answer = session.call_raw(1, &index());
    assert!(
        matches!(answer, Err(CaseError::Frame(_))),
        "a child that exited on the call leaves the answer unreadable: {answer:?}"
    );
    let status = session.ended().expect("the child is reaped within the deadline");
    assert!(!status.success(), "the crash must not read as a clean shutdown");
}

#[test]
fn a_hung_component_misses_the_deadline() {
    let deadline = Duration::from_millis(500);
    let mut session = launcher("hang").deadline(deadline).start().expect("the fault starts");
    session.handshake().expect("the handshake answers before the fault");
    let started = Instant::now();
    let answer = session.call_raw(1, &index());
    assert!(
        matches!(answer, Err(CaseError::Timeout { .. })),
        "a call past the deadline is a timeout: {answer:?}"
    );
    assert!(
        started.elapsed() < Duration::from_secs(10),
        "the wait is bounded by the deadline, not by the component's {}s sleep",
        Duration::from_secs(600).as_secs()
    );
}

#[test]
fn a_component_that_reports_a_read_is_visible_to_the_host() {
    let mut session = session("ok");
    let answer = session
        .call(
            1,
            &Request::ResolveModule(ModuleBatch {
                config_id: 0,
                engine: "fault".to_string(),
                lookups: vec![ModuleItem {
                    importer: "app.py".to_string(),
                    specifier: "pkg.mod".to_string(),
                    imported: None,
                    submodule: false,
                    package: None,
                }],
            }),
        )
        .expect("a module answer");
    let Response::Modules(result) = answer else {
        panic!("a module batch answers modules, not {answer:?}");
    };
    assert_eq!(result.targets, vec![None]);
    assert!(
        result.reads.contains(&OK_READ.to_string()),
        "a path read outside the batch must be reported: {:?}",
        result.reads
    );

    let answer = session
        .call(
            2,
            &Request::Resolve(ResolveBatch {
                config_id: 0,
                engine: "fault".to_string(),
                threads: 0,
                files: vec![BatchFile {
                    path: "app.py".to_string(),
                    language: "python".to_string(),
                    digest: String::new(),
                    start: 0,
                    len: 0,
                }],
            }),
        )
        .expect("a resolve answer");
    let Response::Resolved(result) = answer else {
        panic!("a resolve batch answers facts, not {answer:?}");
    };
    assert_eq!(result.reads.len(), 1);
    assert!(
        result.reads[0].hashed_digest().is_some(),
        "a `hashed` observation carries a 16-byte digest"
    );
}

#[test]
fn a_leaking_component_raises_its_resident_set() {
    let mut session = session("leak");
    let answer = session
        .call_raw(1, &index())
        .expect("the leak answers after allocating");
    assert_eq!(answer.status, 0);
    let Some(kilobytes) = resident_kilobytes(session.pid()) else {
        eprintln!("skipped: this platform cannot read another process's resident set size");
        return;
    };
    println!("the leaking component's resident set is {kilobytes} KiB");
    assert!(
        kilobytes >= 200 * 1024,
        "the component allocated and touched 256 MiB but its resident set is {kilobytes} KiB"
    );
}

/// The peak resident set of `pid`, in KiB, on the platforms that can report it.
#[cfg(target_os = "linux")]
fn resident_kilobytes(pid: u32) -> Option<u64> {
    let status = std::fs::read_to_string(format!("/proc/{pid}/status")).ok()?;
    let line = status.lines().find(|line| line.starts_with("VmHWM:"))?;
    line.split_whitespace().nth(1)?.parse().ok()
}

/// `ps` reports the current resident set, which holds the ballast because the component keeps it.
#[cfg(target_os = "macos")]
fn resident_kilobytes(pid: u32) -> Option<u64> {
    let output = std::process::Command::new("ps")
        .args(["-o", "rss=", "-p", &pid.to_string()])
        .output()
        .ok()?;
    String::from_utf8(output.stdout).ok()?.trim().parse().ok()
}

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
fn resident_kilobytes(_pid: u32) -> Option<u64> {
    None
}
