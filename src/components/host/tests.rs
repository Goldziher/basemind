//! The supervisor's contract, against an in-process fake sidecar: batching, identity, crash
//! isolation, deadlines, the memory watchdog, the restart budget, idle exit and reaping.

use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use basemind_component_protocol::{ExtractOutcome, FileOutcome, PROTOCOL_VERSION, ProbeClass, ProbeRecord, ProbeSeen};
use basemind_engine::intel::file_resolver::{FileResolver, ResolveRequest};
use basemind_engine::intel::model::{DegradedReason, ResolveEngine};

use super::fake::{FakeControl, FakeOpener, Script, describe};
use super::supervisor::{BatchInput, DocumentInput, SupervisorOptions};
use super::{ComponentLimits, HelperProxy, HostError, Limits, Supervisor};
use crate::components::{InstallPolicy, Installed};

const COMPONENT: &str = "resolver-python";
const VERSION: &str = "0.36.0";

fn install(component: &str) -> Installed {
    Installed {
        component: component.to_owned(),
        version: VERSION.to_owned(),
        root: PathBuf::from("/nonexistent/components"),
        path: PathBuf::from("/nonexistent/components/sha256/abc"),
        digest: "ab".repeat(32),
        from_store: false,
    }
}

fn control() -> Arc<FakeControl> {
    Arc::new(FakeControl::default())
}

fn options(root: &str, limits: Limits) -> SupervisorOptions {
    let mut options = SupervisorOptions::new(root);
    options.limits = limits;
    options
}

fn supervisor(control: &Arc<FakeControl>, limits: Limits) -> Arc<Supervisor> {
    let opener = Arc::new(FakeOpener {
        control: Arc::clone(control),
    });
    Supervisor::for_test(options("/repo", limits), opener, vec![install(COMPONENT)])
}

fn input<'a>(path: &str, language: &'a str, source: &'a [u8]) -> BatchInput<'a> {
    BatchInput {
        path: path.to_owned(),
        language,
        source,
    }
}

fn facts(item: &FileOutcome) -> bool {
    matches!(item, FileOutcome::Facts(_))
}

fn failure(item: &FileOutcome) -> Option<&str> {
    match item {
        FileOutcome::Failed(reason) => Some(reason.as_str()),
        _ => None,
    }
}

#[test]
fn an_extraction_batch_answers_one_outcome_per_document() {
    let control = control();
    let supervisor = supervisor(&control, Limits::default());
    let documents = [
        DocumentInput {
            path: "docs/a.txt".to_owned(),
            mime_type: "text/plain",
            source: b"a",
        },
        DocumentInput {
            path: "docs/b.md".to_owned(),
            mime_type: "text/markdown",
            source: b"b",
        },
    ];
    let reply = supervisor.extract(COMPONENT, "xberg", &documents);
    assert_eq!(reply.items.len(), 2);
    assert!(
        matches!(&reply.items[0], ExtractOutcome::Extracted(document) if document.text == "text of docs/a.txt"),
        "{:?}",
        reply.items
    );
    assert!(
        matches!(&reply.items[1], ExtractOutcome::Extracted(document) if document.text == "text of docs/b.md"),
        "{:?}",
        reply.items
    );
    assert_eq!(control.batch_sizes(), vec![2]);
}

/// A document whose extraction crashes the helper fails that document only: the crash is retried
/// once for the member in flight, and the documents after it are still served by a fresh child.
#[test]
fn a_crash_in_a_document_batch_fails_only_that_document() {
    let control = control();
    // doc 0 answers; doc 1 crashes the child, and its retry crashes the fresh one too; doc 2 is then
    // served by the child spawned after the retry.
    control.script([Script::Answer, Script::Crash, Script::Crash, Script::Answer]);
    let limits = Limits {
        max_batch_files: 1,
        max_in_flight: 1,
        ..Limits::default()
    };
    let supervisor = supervisor(&control, limits);
    let documents = [
        DocumentInput {
            path: "docs/a.txt".to_owned(),
            mime_type: "text/plain",
            source: b"a",
        },
        DocumentInput {
            path: "docs/b.txt".to_owned(),
            mime_type: "text/plain",
            source: b"b",
        },
        DocumentInput {
            path: "docs/c.txt".to_owned(),
            mime_type: "text/plain",
            source: b"c",
        },
    ];
    let reply = supervisor.extract(COMPONENT, "xberg", &documents);
    assert!(
        matches!(&reply.items[0], ExtractOutcome::Extracted(document) if document.text == "text of docs/a.txt"),
        "{:?}",
        reply.items
    );
    assert!(
        matches!(&reply.items[1], ExtractOutcome::Failed(reason) if reason == "error"),
        "the crashed document is degraded: {:?}",
        reply.items
    );
    assert!(
        matches!(&reply.items[2], ExtractOutcome::Extracted(document) if document.text == "text of docs/c.txt"),
        "the scan continues after the crash: {:?}",
        reply.items
    );
}

#[test]
fn an_embedding_batch_answers_one_vector_per_text_in_order() {
    let control = control();
    let supervisor = supervisor(&control, Limits::default());
    let reply = supervisor
        .embed(COMPONENT, "xberg", "fast", &["one", "two"])
        .expect("the fake embeds");
    assert_eq!(reply.model, "fast");
    assert_eq!(reply.dimensions, 2);
    assert_eq!(reply.vectors, vec![vec![0.5, 0.5], vec![0.5, 0.5]]);
    assert_eq!(control.batch_sizes(), vec![2], "one call for the whole batch");
}

/// A batch larger than the per-call file cap is split, and its answers are concatenated in request
/// order, so the caller pairs each vector with its own text.
#[test]
fn a_large_embedding_batch_is_split_and_concatenated_in_order() {
    let control = control();
    let limits = Limits {
        max_batch_files: 2,
        ..Limits::default()
    };
    let supervisor = supervisor(&control, limits);
    let reply = supervisor
        .embed(COMPONENT, "xberg", "fast", &["one", "two", "three"])
        .expect("the fake embeds");
    assert_eq!(reply.vectors.len(), 3);
    assert_eq!(control.batch_sizes(), vec![2, 1]);
}

#[test]
fn an_empty_embedding_batch_never_starts_the_child() {
    let control = control();
    let supervisor = supervisor(&control, Limits::default());
    let reply = supervisor
        .embed(COMPONENT, "xberg", "fast", &[])
        .expect("nothing to embed");
    assert_eq!(reply.vectors.len(), 0);
    assert!(control.batch_sizes().is_empty(), "no call for an empty batch");
}

#[test]
fn a_batch_resolves_every_file_and_sends_the_threads_budget() {
    let control = control();
    let limits = Limits {
        threads: 7,
        ..Limits::default()
    };
    let supervisor = supervisor(&control, limits);
    let files = [input("a.py", "python", b"a = 1"), input("b.py", "python", b"b = 2")];
    let reply = supervisor.resolve(COMPONENT, "ty", &files);
    assert_eq!(reply.items.len(), 2);
    assert!(reply.items.iter().all(facts));
    assert_eq!(control.batch_sizes(), vec![2]);
    assert_eq!(control.thread_budgets(), vec![7]);
}

#[test]
fn a_batch_is_capped_at_the_file_limit() {
    let control = control();
    let limits = Limits {
        threads: 0,
        max_in_flight: 1,
        ..Limits::default()
    };
    let supervisor = supervisor(&control, limits);
    let sources: Vec<[u8; 1]> = (0..300).map(|index| [index as u8]).collect();
    let files: Vec<BatchInput<'_>> = sources
        .iter()
        .enumerate()
        .map(|(index, source)| input(&format!("f{index}.py"), "python", source))
        .collect();
    let reply = supervisor.resolve(COMPONENT, "ty", &files);
    assert_eq!(reply.items.len(), 300);
    assert_eq!(control.batch_sizes(), vec![256, 44]);
}

#[test]
fn a_file_past_the_byte_cap_is_declined_without_a_call() {
    let control = control();
    let limits = Limits {
        max_batch_bytes: 8,
        ..Limits::default()
    };
    let supervisor = supervisor(&control, limits);
    let large = [0u8; 16];
    let files = [
        input("large.py", "python", &large),
        input("small.py", "python", b"x = 1"),
    ];
    let reply = supervisor.resolve(COMPONENT, "ty", &files);
    let reason = failure(&reply.items[0]).expect("the oversized file fails");
    assert!(reason.contains("batch budget"), "unexpected reason: {reason}");
    assert!(facts(&reply.items[1]));
    assert_eq!(control.batch_sizes(), vec![1]);
}

#[test]
fn a_reply_whose_identity_differs_from_the_manifest_is_refused() {
    let control = FakeControl::with_describe(describe(COMPONENT, "9.9.9"));
    let limits = Limits {
        restart_budget: 0,
        ..Limits::default()
    };
    let supervisor = supervisor(&control, limits);
    let reply = supervisor.resolve(COMPONENT, "ty", &[input("a.py", "python", b"a")]);
    assert_eq!(failure(&reply.items[0]), Some("unavailable"));
    assert_eq!(control.opens(), 1);
    assert_eq!(control.alive(), 0);

    // The budget is spent, so a second pass does not fork the same doomed child again.
    let again = supervisor.resolve(COMPONENT, "ty", &[input("b.py", "python", b"b")]);
    assert_eq!(failure(&again.items[0]), Some("unavailable"), "restart budget");
    assert_eq!(control.opens(), 1, "the refused child was not opened again");
}

/// A child built against another protocol version is refused the way an identity mismatch is: the
/// connection never becomes ready, so no call is sent to a helper whose answers mean something else.
/// A module batch indexes the corpus once, sends one lookup, and returns its target and reads.
#[test]
fn should_index_once_and_answer_a_module_lookup() {
    let control = control();
    *control
        .module_targets
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner) = vec![Some("pkg/mod.py".to_owned())];
    let mut options = options("/repo", Limits::default());
    options.module_index = Arc::new(vec![
        "app.py".to_owned(),
        "pkg/__init__.py".to_owned(),
        "pkg/mod.py".to_owned(),
    ]);
    let opener = Arc::new(FakeOpener {
        control: Arc::clone(&control),
    });
    let supervisor = Supervisor::for_test(options, opener, vec![install(COMPONENT)]);
    let proxy = super::ModuleHelperProxy::new(Arc::clone(&supervisor), COMPONENT, "ty");
    let import = basemind_engine::intel::model::ImportEdge {
        local: "mod".to_owned(),
        specifier: "pkg.mod".to_owned(),
        imported: None,
        is_type: false,
        local_start: 0,
        module_only: false,
    };

    let answer = basemind_engine::intel::module_seam::ModuleResolver::resolve(&proxy, "app.py", &import);
    assert_eq!(
        answer.target.as_ref().and_then(|path| path.as_str()),
        Some("pkg/mod.py")
    );
    assert_eq!(answer.reads, ["pkg"]);
    assert_eq!(
        control
            .indexes
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .as_slice(),
        [3],
        "the corpus is sent once"
    );

    // The second lookup does not re-index the same child.
    let answer = basemind_engine::intel::module_seam::ModuleResolver::resolve(&proxy, "app.py", &import);
    assert!(answer.target.is_some());
    assert_eq!(
        control
            .indexes
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .len(),
        1
    );
}

/// A required proxy records the first component-wide failure; a fallback proxy stays silent.
#[test]
fn should_record_a_required_components_failure() {
    let control = control();
    let opener = Arc::new(FakeOpener {
        control: Arc::clone(&control),
    });
    // No installed components: every call fails before a child is spawned.
    let supervisor = Supervisor::for_test(options("/repo", Limits::default()), opener, Vec::new());
    let proxy = super::ModuleHelperProxy::new(Arc::clone(&supervisor), COMPONENT, "ty").required(true);
    let import = basemind_engine::intel::model::ImportEdge {
        local: "mod".to_owned(),
        specifier: "pkg.mod".to_owned(),
        imported: None,
        is_type: false,
        local_start: 0,
        module_only: false,
    };
    let answer = basemind_engine::intel::module_seam::ModuleResolver::resolve(&proxy, "app.py", &import);
    assert!(answer.target.is_none());
    assert!(basemind_engine::intel::module_seam::ModuleResolver::required(&proxy));
    let failure = basemind_engine::intel::module_seam::ModuleResolver::failure(&proxy).expect("a failure");
    assert!(failure.contains(COMPONENT), "{failure}");
}

/// The same miss on a fallback proxy is recorded but not fatal: the scan reports the fallback.
#[test]
fn should_record_a_fallback_without_failing_the_scan() {
    let control = control();
    let opener = Arc::new(FakeOpener {
        control: Arc::clone(&control),
    });
    let supervisor = Supervisor::for_test(options("/repo", Limits::default()), opener, Vec::new());
    let proxy = super::ModuleHelperProxy::new(Arc::clone(&supervisor), COMPONENT, "ty");
    let import = basemind_engine::intel::model::ImportEdge {
        local: "mod".to_owned(),
        specifier: "pkg.mod".to_owned(),
        imported: None,
        is_type: false,
        local_start: 0,
        module_only: false,
    };
    let answer = basemind_engine::intel::module_seam::ModuleResolver::resolve(&proxy, "app.py", &import);
    assert!(answer.target.is_none());
    assert!(!basemind_engine::intel::module_seam::ModuleResolver::required(&proxy));
    let failure = basemind_engine::intel::module_seam::ModuleResolver::failure(&proxy).expect("a fallback");
    assert!(failure.contains("basemind component install"), "{failure}");
    // The daemon installs what this reason names, so the message and the parser must agree.
    assert_eq!(super::proxy::component_in_reason(&failure).as_deref(), Some(COMPONENT));
    assert!(
        supervisor.remembers_failure(COMPONENT),
        "the install failure is recorded"
    );
    // The store outlives one scan under the watcher: a new pass starts from a clean record, the
    // supervisor's included, so a component installed since is verified again rather than reported
    // missing for the rest of the process's life.
    basemind_engine::intel::module_seam::ModuleResolver::begin_pass(&proxy);
    assert!(basemind_engine::intel::module_seam::ModuleResolver::failure(&proxy).is_none());
    assert!(
        !supervisor.remembers_failure(COMPONENT),
        "the proxy reached the supervisor"
    );
}

/// A pass forgets a failed install under `Never` and `Background`; under `Auto` it keeps it, because
/// this scan already paid for a network attempt and its passes must not each repeat it.
#[test]
fn should_forget_a_failed_install_between_passes() {
    for (policy, forgotten) in [
        (InstallPolicy::Never, true),
        (InstallPolicy::Background, true),
        (InstallPolicy::Auto, false),
    ] {
        let control = control();
        let opener = Arc::new(FakeOpener {
            control: Arc::clone(&control),
        });
        let mut options = options("/repo", Limits::default());
        options.install = policy;
        let supervisor = Supervisor::for_test(options, opener, Vec::new());
        let reply = supervisor.resolve(COMPONENT, "ty", &[input("a.py", "python", b"a")]);
        assert_eq!(failure(&reply.items[0]), Some("unavailable"));
        assert!(supervisor.remembers_failure(COMPONENT));
        supervisor.begin_pass();
        assert_eq!(
            !supervisor.remembers_failure(COMPONENT),
            forgotten,
            "{policy:?} after a pass"
        );
    }
}

/// The documents proxy starts a pass the same way. The store outlives one pass under the watcher and
/// the daemon, so a verify that failed before the component was installed is attempted again by the
/// next drive instead of being remembered for the store's life.
#[cfg(feature = "documents")]
#[test]
fn should_forget_a_failed_documents_install_between_passes() {
    const DOCUMENTS: &str = "documents";
    let control = control();
    let opener = Arc::new(FakeOpener {
        control: Arc::clone(&control),
    });
    let supervisor = Supervisor::for_test(options("/repo", Limits::default()), opener, Vec::new());
    let proxy = super::DocumentHelperProxy::new(Arc::clone(&supervisor), DOCUMENTS, "xberg");
    let documents = [DocumentInput {
        path: "docs/a.txt".to_owned(),
        mime_type: "text/plain",
        source: b"a",
    }];
    let reply = supervisor.extract(DOCUMENTS, "xberg", &documents);
    assert!(
        matches!(&reply.items[0], ExtractOutcome::Failed(reason) if reason == "unavailable"),
        "{:?}",
        reply.items
    );
    assert!(supervisor.remembers_failure(DOCUMENTS));
    basemind_engine::extract::doc_seam::DocumentExtractor::begin_pass(&proxy);
    assert!(
        !supervisor.remembers_failure(DOCUMENTS),
        "the proxy reached the supervisor"
    );
}

/// The documents proxy names the component and its locked version as the `<component>@<version>`
/// engine tag the document digest carries (#855).
#[cfg(feature = "documents")]
#[test]
fn the_documents_proxy_names_its_component_and_version() {
    let control = control();
    let opener = Arc::new(FakeOpener {
        control: Arc::clone(&control),
    });
    let supervisor = Supervisor::for_test(options("/repo", Limits::default()), opener, Vec::new());
    let proxy = super::DocumentHelperProxy::new(Arc::clone(&supervisor), "documents", "xberg");
    assert_eq!(
        basemind_engine::extract::doc_seam::DocumentExtractor::engine_tag(&proxy),
        None,
        "an unversioned proxy has no tag"
    );
    let proxy = proxy.with_version("0.36.0");
    assert_eq!(
        basemind_engine::extract::doc_seam::DocumentExtractor::engine_tag(&proxy).as_deref(),
        Some("documents@0.36.0")
    );
}

/// The semantic proxy answers NER and token counting over the same session (#854).
#[test]
fn the_semantic_proxy_answers_ner_and_tokenize() {
    let control = control();
    let opener = Arc::new(FakeOpener {
        control: Arc::clone(&control),
    });
    let supervisor = Supervisor::for_test(options("/repo", Limits::default()), opener, vec![install("semantic")]);
    let proxy = super::SemanticHelperProxy::new(Arc::clone(&supervisor), "semantic", "xberg");

    let config = basemind_engine::config::NerConfig {
        enabled: true,
        model: Some("gliner".to_owned()),
        ..basemind_engine::config::NerConfig::default()
    };
    let entities = basemind_engine::ner_seam::NerExtractor::extract_entities(&proxy, "Ada works", &config)
        .expect("the fake answers NER");
    assert_eq!(entities.len(), 1);
    assert_eq!(entities[0].text, "Ada");
    assert_eq!(entities[0].category, "person");
    assert_eq!((entities[0].start, entities[0].end), (0, 3));

    let counts = basemind_engine::token_seam::Tokenizer::count_batch(&proxy, &["abcd", "abcdef"])
        .expect("the fake answers token counts");
    assert_eq!(counts, vec![4, 6]);
}

/// A submodule lookup carries the package file the stitch already resolved.
#[test]
fn should_carry_the_package_of_a_submodule_lookup() {
    let control = control();
    *control
        .module_targets
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner) = vec![Some("pkg/views.py".to_owned())];
    let opener = Arc::new(FakeOpener {
        control: Arc::clone(&control),
    });
    let supervisor = Supervisor::for_test(options("/repo", Limits::default()), opener, vec![install(COMPONENT)]);
    let proxy = super::ModuleHelperProxy::new(Arc::clone(&supervisor), COMPONENT, "ty");
    let import = basemind_engine::intel::model::ImportEdge {
        local: "views".to_owned(),
        specifier: ".".to_owned(),
        imported: Some("views".to_owned()),
        is_type: false,
        local_start: 0,
        module_only: false,
    };
    let package = basemind_engine::path::RelPath::new("pkg/__init__.py");
    let answer = basemind_engine::intel::module_seam::ModuleResolver::resolve_submodule(
        &proxy,
        "pkg/__init__.py",
        Some(&package),
        &import,
    );
    assert_eq!(
        answer.target.as_ref().and_then(|path| path.as_str()),
        Some("pkg/views.py")
    );
    let lookups = control
        .module_lookups
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    assert!(lookups[0].submodule);
    assert_eq!(lookups[0].package.as_deref(), Some("pkg/__init__.py"));
}

#[test]
fn a_helper_speaking_another_protocol_version_is_refused() {
    let mut described = describe(COMPONENT, VERSION);
    // The helper a protocol bump strands: built for the version this core used to speak.
    described.protocol = PROTOCOL_VERSION - 1;
    let control = FakeControl::with_describe(described);
    let limits = Limits {
        restart_budget: 0,
        ..Limits::default()
    };
    let supervisor = supervisor(&control, limits);
    let reply = supervisor.resolve(COMPONENT, "ty", &[input("a.py", "python", b"a")]);
    assert_eq!(failure(&reply.items[0]), Some("unavailable"));
    assert_eq!(control.opens(), 1);
    assert_eq!(control.alive(), 0);
}

/// The refusal itself, not just the degraded answer: the message names both versions, so a user
/// can tell a stale install from a broken component.
#[test]
fn a_protocol_version_mismatch_names_both_versions() {
    let installed = install(COMPONENT);
    let mut described = describe(COMPONENT, VERSION);
    described.protocol = PROTOCOL_VERSION - 1;
    let error = super::sidecar::validate_identity(COMPONENT, &installed, &described).expect_err("a mismatch");
    assert!(
        matches!(
            error,
            HostError::ProtocolVersion { got, expected, .. }
                if got == PROTOCOL_VERSION - 1 && expected == PROTOCOL_VERSION
        ),
        "{error}"
    );
    let text = error.to_string();
    assert!(
        text.contains(&(PROTOCOL_VERSION - 1).to_string()) && text.contains(&PROTOCOL_VERSION.to_string()),
        "{text}"
    );
}

#[test]
fn one_crash_spends_one_restart_with_two_calls_in_flight() {
    let control = control();
    // One call hangs, the other kills the child under it: both in-flight calls fail on the same
    // child. The crash must be counted once, so the budget of one is not spent and the member
    // retries can respawn.
    control.script([Script::Hang(Duration::from_secs(2)), Script::Crash]);
    let limits = Limits {
        max_batch_files: 1,
        max_in_flight: 2,
        restart_budget: 1,
        ..Limits::default()
    };
    let supervisor = supervisor(&control, limits);
    let files = [input("a.py", "python", b"a"), input("b.py", "python", b"b")];
    let reply = supervisor.resolve(COMPONENT, "ty", &files);
    assert!(
        facts(&reply.items[0]),
        "the first member's retry answers: {:?}",
        reply.items[0]
    );
    assert!(
        facts(&reply.items[1]),
        "the second member's retry answers: {:?}",
        reply.items[1]
    );
    assert!(control.opens() >= 2, "a new child was spawned for the retries");
}

#[test]
fn a_crash_fails_only_the_member_in_flight() {
    let control = control();
    control.script([Script::Answer, Script::Crash, Script::Crash, Script::Answer]);
    let limits = Limits {
        max_batch_files: 1,
        max_in_flight: 1,
        ..Limits::default()
    };
    let supervisor = supervisor(&control, limits);
    let files = [
        input("a.py", "python", b"a"),
        input("b.py", "python", b"b"),
        input("c.py", "python", b"c"),
    ];
    let reply = supervisor.resolve(COMPONENT, "ty", &files);
    assert!(facts(&reply.items[0]));
    assert_eq!(failure(&reply.items[1]), Some("error"));
    assert!(facts(&reply.items[2]));
    // The two answering calls are the first batch and the third file's batch; the crash and its
    // retry answered nothing.
    assert_eq!(control.batch_sizes(), vec![1, 1]);
}

#[test]
fn a_hang_is_killed_at_its_deadline() {
    let control = control();
    control.script([Script::Hang(Duration::from_secs(5))]);
    let limits = Limits {
        request_timeout: Duration::from_millis(50),
        ..Limits::default()
    };
    let supervisor = supervisor(&control, limits);
    let started = Instant::now();
    let reply = supervisor.resolve(COMPONENT, "ty", &[input("a.py", "python", b"a")]);
    assert_eq!(failure(&reply.items[0]), Some("timeout"));
    assert!(
        started.elapsed() < Duration::from_secs(2),
        "the deadline did not bound the call"
    );
    assert_eq!(control.alive(), 0);
}

#[test]
fn an_over_budget_helper_is_killed_degraded_and_restarted() {
    let control = control();
    control.set_rss_mb(Some(2048));
    let limits = Limits {
        memory_mb: Some(1024),
        ..Limits::default()
    };
    let supervisor = supervisor(&control, limits);
    let files = [input("a.py", "python", b"a")];
    let over = supervisor.resolve(COMPONENT, "ty", &files);
    assert_eq!(failure(&over.items[0]), Some("memory"));
    assert_eq!(control.opens(), 1);
    assert_eq!(control.alive(), 0);

    control.set_rss_mb(Some(64));
    let again = supervisor.resolve(COMPONENT, "ty", &files);
    assert!(facts(&again.items[0]));
    assert_eq!(control.opens(), 2);
}

#[test]
fn the_restart_budget_stops_the_respawns() {
    let control = control();
    control.script([Script::Crash, Script::Crash, Script::Crash]);
    let limits = Limits {
        restart_budget: 1,
        max_in_flight: 1,
        ..Limits::default()
    };
    let supervisor = supervisor(&control, limits);
    let files = [input("a.py", "python", b"a")];
    let first = supervisor.resolve(COMPONENT, "ty", &files);
    assert_eq!(failure(&first.items[0]), Some("unavailable"));
    assert_eq!(control.opens(), 2);

    let second = supervisor.resolve(COMPONENT, "ty", &files);
    assert_eq!(failure(&second.items[0]), Some("unavailable"));
    assert_eq!(control.opens(), 2, "a spent budget must not spawn again");
}

#[test]
fn an_idle_helper_is_stopped_after_its_idle_exit() {
    let control = control();
    let limits = Limits {
        idle_exit: Duration::from_secs(60),
        ..Limits::default()
    };
    let supervisor = supervisor(&control, limits);
    let files = [input("a.py", "python", b"a")];
    assert!(facts(&supervisor.resolve(COMPONENT, "ty", &files).items[0]));
    assert_eq!(control.alive(), 1);
    assert_eq!(supervisor.reap_idle(Instant::now()), 0);
    assert_eq!(supervisor.reap_idle(Instant::now() + Duration::from_secs(61)), 1);
    assert_eq!(control.alive(), 0);
}

#[test]
fn the_idle_monitor_stops_a_helper_without_a_caller() {
    let control = control();
    let limits = Limits {
        idle_exit: Duration::from_millis(40),
        ..Limits::default()
    };
    let supervisor = supervisor(&control, limits);
    assert!(facts(
        &supervisor
            .resolve(COMPONENT, "ty", &[input("a.py", "python", b"a")])
            .items[0]
    ));
    let deadline = Instant::now() + Duration::from_secs(3);
    while control.alive() > 0 && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(10));
    }
    assert_eq!(control.alive(), 0, "the idle monitor did not stop the helper");
}

#[test]
fn dropping_the_supervisor_reaps_every_helper() {
    let control = control();
    let opener = Arc::new(FakeOpener {
        control: Arc::clone(&control),
    });
    let supervisor = Supervisor::for_test(
        options("/repo", Limits::default()),
        opener,
        vec![install(COMPONENT), install("resolver-go")],
    );
    let files = [input("a.py", "python", b"a")];
    assert!(facts(&supervisor.resolve(COMPONENT, "ty", &files).items[0]));
    assert!(facts(&supervisor.resolve("resolver-go", "gopls", &files).items[0]));
    assert_eq!(control.alive(), 2);
    drop(supervisor);
    assert_eq!(control.alive(), 0);
}

#[test]
fn stopping_the_supervisor_reaps_every_helper_and_a_later_call_respawns() {
    let control = control();
    let supervisor = supervisor(&control, Limits::default());
    let files = [input("a.py", "python", b"a")];
    assert!(facts(&supervisor.resolve(COMPONENT, "ty", &files).items[0]));
    supervisor.stop_all();
    assert_eq!(control.alive(), 0);
    assert!(facts(&supervisor.resolve(COMPONENT, "ty", &files).items[0]));
    assert_eq!(control.opens(), 2);
}

#[test]
fn reads_from_a_reply_are_reported_for_the_host_to_fold() {
    let control = control();
    control.set_reads(vec![ProbeRecord {
        path: "pkg/tsconfig.json".to_owned(),
        absolute: false,
        class: ProbeClass::File,
        seen: ProbeSeen::Hashed,
        digest: Some(vec![7; 16]),
    }]);
    let supervisor = supervisor(&control, Limits::default());
    let reply = supervisor.resolve(COMPONENT, "ty", &[input("a.py", "python", b"a")]);
    assert_eq!(reply.reads.len(), 1);
    assert_eq!(reply.reads[0].path, "pkg/tsconfig.json");
}

#[test]
fn the_proxy_maps_wire_facts_onto_the_engine_record() {
    let control = control();
    let supervisor = supervisor(&control, Limits::default());
    let proxy = HelperProxy::new(Arc::clone(&supervisor), COMPONENT, "ty");
    let facts = proxy.resolve(ResolveRequest {
        path: std::path::Path::new("/repo/pkg/mod.py"),
        language: "python",
        source: b"def f(): pass",
        precise: true,
    });
    assert_eq!(facts.language, "python");
    assert!(facts.precise);
    assert_eq!(facts.engine, Some(ResolveEngine::Stackgraph));
    assert_eq!(facts.exports.len(), 1);
    assert!(facts.degraded_reason.is_none());
}

#[test]
fn the_proxy_maps_every_batch_outcome_in_request_order() {
    let control = control();
    let supervisor = supervisor(&control, Limits::default());
    let proxy = HelperProxy::new(Arc::clone(&supervisor), COMPONENT, "ty");
    let requests = [
        ResolveRequest {
            path: std::path::Path::new("/repo/a.py"),
            language: "python",
            source: b"a",
            precise: true,
        },
        ResolveRequest {
            path: std::path::Path::new("/repo/b.py"),
            language: "python",
            source: b"b",
            precise: true,
        },
    ];
    let resolved = proxy.resolve_many(&requests);
    assert_eq!(resolved.len(), 2);
    assert_eq!(control.batch_sizes(), vec![2]);
    // The fake echoes its request path into `dialect`, so each answer is proven to be its own.
    assert_eq!(resolved[0].dialect, "a.py", "{:?}", resolved[0].dialect);
    assert_eq!(resolved[1].dialect, "b.py", "{:?}", resolved[1].dialect);
    assert!(
        resolved
            .iter()
            .all(|facts| facts.engine == Some(ResolveEngine::Stackgraph))
    );
}

#[test]
fn a_memory_kill_degrades_the_proxy_record_with_memory() {
    let control = control();
    control.set_rss_mb(Some(4096));
    let limits = Limits {
        memory_mb: Some(1024),
        ..Limits::default()
    };
    let supervisor = supervisor(&control, limits);
    let proxy = HelperProxy::new(Arc::clone(&supervisor), COMPONENT, "ty");
    let facts = proxy.resolve(ResolveRequest {
        path: std::path::Path::new("/repo/a.py"),
        language: "python",
        source: b"a",
        precise: true,
    });
    assert_eq!(facts.degraded_reason, Some(DegradedReason::Memory));
    assert!(facts.intra.is_empty());
}

#[test]
fn an_unknown_component_reports_unavailable_without_spawning() {
    let control = control();
    let supervisor = supervisor(&control, Limits::default());
    let reply = supervisor.resolve("resolver-absent", "ty", &[input("a.py", "python", b"a")]);
    assert_eq!(failure(&reply.items[0]), Some("unavailable"));
    assert_eq!(control.opens(), 0);
    // The failed install is remembered: the next file is refused with the same vocabulary, not
    // re-attempted and reported as an error.
    let again = supervisor.resolve("resolver-absent", "ty", &[input("b.py", "python", b"b")]);
    assert_eq!(failure(&again.items[0]), Some("unavailable"), "{:?}", again.items[0]);
    assert_eq!(control.opens(), 0);
}

#[test]
fn a_component_override_keeps_the_other_limits() {
    let base = Limits::default();
    let limits = ComponentLimits {
        memory_mb: Some(512),
        idle_exit: Some(Duration::from_secs(5)),
        max_in_flight: Some(1),
        request_timeout: None,
    }
    .resolve(&base);
    assert_eq!(limits.memory_mb, Some(512));
    assert_eq!(limits.idle_exit, Duration::from_secs(5));
    assert_eq!(limits.max_in_flight, 1);
    assert_eq!(limits.request_timeout, base.request_timeout);
    assert_eq!(limits.max_batch_files, base.max_batch_files);
}

#[test]
fn a_budget_spent_error_names_the_component() {
    let error = HostError::RestartBudget {
        component: COMPONENT.to_owned(),
        restarts: 3,
    };
    assert_eq!(error.degrade(), "unavailable");
    assert!(error.to_string().contains(COMPONENT));
}

#[test]
fn a_crash_in_one_component_leaves_another_serving() {
    let control = control();
    control.script([Script::Crash, Script::Crash]);
    let opener = Arc::new(FakeOpener {
        control: Arc::clone(&control),
    });
    let limits = Limits {
        max_in_flight: 1,
        ..Limits::default()
    };
    let supervisor = Supervisor::for_test(
        options("/repo", limits),
        opener,
        vec![install(COMPONENT), install("resolver-go")],
    );
    let files = [input("a.py", "python", b"a")];
    let crashed = supervisor.resolve(COMPONENT, "ty", &files);
    assert_eq!(failure(&crashed.items[0]), Some("error"));
    let served = supervisor.resolve("resolver-go", "gopls", &files);
    assert!(facts(&served.items[0]), "the second helper must keep serving");
    assert_eq!(control.alive(), 1);
}

/// A fallback reason names the component and ends with the fix that cures it: the install command
/// for a missing, corrupt or crashing helper, the limit to raise for a spent budget.
#[test]
fn should_word_every_fallback_with_its_component_and_its_fix() {
    let memory = HostError::MemoryCeiling {
        component: COMPONENT.to_owned(),
        used_mb: 900,
        limit_mb: 512,
    };
    let deadline = HostError::Timeout {
        component: COMPONENT.to_owned(),
        timeout: Duration::from_secs(30),
    };
    let crash = HostError::Transport {
        component: COMPONENT.to_owned(),
        detail: "broken pipe".to_owned(),
    };
    let cases = [
        (memory.notice(), "memory_mb"),
        (deadline.notice(), "deadline_secs"),
        (crash.notice(), "basemind component install"),
        (HostError::Refused("no helper".to_owned()).notice(), "no helper"),
    ];
    for (reason, fix) in cases {
        let notice = super::proxy::fallback_notice(COMPONENT, reason);
        assert!(
            notice.contains(&format!("`{COMPONENT}`")),
            "names the component: {notice}"
        );
        assert!(notice.contains(fix), "names the fix `{fix}`: {notice}");
    }
}

/// A spent budget is not cured by installing, so its notice must not carry the install command:
/// the daemon reads that command as the cue to install in the background.
#[test]
fn should_not_name_the_install_command_for_a_spent_budget() {
    let memory = HostError::MemoryCeiling {
        component: COMPONENT.to_owned(),
        used_mb: 900,
        limit_mb: 512,
    };
    let notice = super::proxy::fallback_notice(COMPONENT, memory.notice());
    assert!(notice.contains("[components.limits]"), "{notice}");
    assert!(!notice.contains("basemind component install"), "{notice}");
    assert_eq!(super::proxy::component_in_reason(&notice), None);
}

/// A reason that does not name the component is prefixed with it, and one that already names the
/// install command is left alone.
#[test]
fn should_name_the_component_once_and_keep_an_existing_install_command() {
    let bare = super::proxy::fallback_notice(COMPONENT, "helper returned 1 targets for 2 lookups".to_owned());
    assert!(bare.starts_with(&format!("component `{COMPONENT}`: ")), "{bare}");
    assert_eq!(super::proxy::component_in_reason(&bare).as_deref(), Some(COMPONENT));

    let named = format!("component `{COMPONENT}` is not installed; run `basemind component install {COMPONENT}`");
    assert_eq!(super::proxy::fallback_notice(COMPONENT, named.clone()), named);
}
