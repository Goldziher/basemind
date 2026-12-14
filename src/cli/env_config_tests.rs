use std::collections::HashMap;

use super::*;
use crate::daemon_lock::MAX_LIVE_DAEMONS;
use crate::store_gc_budget::CacheBudget;

fn try_config_of(vars: &[(&str, &str)]) -> Result<EngineConfig, EngineError> {
    try_config_with(vars, &UserSettings::default())
}

fn try_config_with(vars: &[(&str, &str)], settings: &UserSettings) -> Result<EngineConfig, EngineError> {
    let vars: HashMap<String, OsString> = vars
        .iter()
        .map(|(name, value)| ((*name).to_string(), OsString::from(value)))
        .collect();
    engine_config_from(|name| vars.get(name).cloned(), settings)
}

fn config_of(vars: &[(&str, &str)]) -> EngineConfig {
    try_config_of(vars).expect("a valid environment")
}

fn config_with(vars: &[(&str, &str)], settings: &UserSettings) -> EngineConfig {
    try_config_with(vars, settings).expect("a valid environment")
}

/// Every boolean variable the environment configures, comms ones included.
fn boolean_variables() -> Vec<&'static str> {
    let engine = [
        ALLOW_REPO_CREDENTIALS_ENV,
        ALLOW_ANY_ROOT_ENV,
        ALLOW_FOLLOW_SYMLINKS_ENV,
        GRAMMAR_OFFLINE_ENV,
        OFFLINE_ENV,
        GREP_BLOOM_ENV,
        DISCOVER_PARENTS_ENV,
        HISTORY_INDEX_ENV,
    ];
    #[cfg(all(feature = "comms", any(unix, windows)))]
    let comms = [
        crate::comms::http_auth::ALLOW_HTTP_ENV,
        crate::comms::http_auth::ALLOW_HTTP_REMOTE_ENV,
        crate::comms::singleton::NO_AUTOSPAWN_ENV,
        super::super::embed_worker::EMBED_BACKGROUND_ENV,
    ];
    #[cfg(not(all(feature = "comms", any(unix, windows))))]
    let comms: [&'static str; 0] = [];
    engine.into_iter().chain(comms).collect()
}

#[test]
fn a_boolean_variable_set_to_a_non_boolean_is_an_error_naming_it() {
    for name in boolean_variables() {
        for value in ["maybe", "2", "enabled", "y"] {
            let refused = try_config_of(&[(name, value)]);
            assert_eq!(
                refused.map_err(|error| error.to_string()),
                Err(format!(
                    "{name}={value:?} is not a boolean: use 1, true, yes, on or 0, false, no, off"
                )),
                "{name}={value:?}"
            );
        }
        for value in ["1", "true", "YES", "on", "0", "false", "No", "OFF", "", " "] {
            assert!(try_config_of(&[(name, value)]).is_ok(), "{name}={value:?} is accepted");
        }
    }
}

#[test]
fn the_data_home_variable_sets_an_absolute_data_root() {
    // An absolute path is spelled differently on Windows. ~keep
    #[cfg(unix)]
    assert_eq!(
        config_of(&[(DATA_HOME_ENV, "/srv/basemind")]).data_root,
        DataRoot::new("/srv/basemind")
    );
    let cwd = std::env::current_dir().expect("cwd");
    assert_eq!(
        config_of(&[(DATA_HOME_ENV, "bm/data")]).data_root,
        DataRoot::new(cwd.join("bm/data")),
        "a relative value is resolved against the current directory once"
    );
    for blank in ["", "  "] {
        assert_eq!(
            config_of(&[(DATA_HOME_ENV, blank)]).data_root,
            DataRoot::platform_default(),
            "a blank value counts as unset: {blank:?}"
        );
    }
    assert_eq!(config_of(&[]).data_root, DataRoot::platform_default());
}

#[test]
fn an_entry_point_refuses_a_data_home_it_did_not_install() {
    let home = tempfile::tempdir().expect("tempdir");
    let installed = DataRoot::new(home.path());
    assert_eq!(check_data_home_installed(None, &installed), Ok(()));
    for blank in ["", "  "] {
        assert_eq!(check_data_home_installed(Some(blank.into()), &installed), Ok(()));
    }
    assert_eq!(
        check_data_home_installed(Some(home.path().as_os_str().to_owned()), &installed),
        Ok(())
    );
    let elsewhere = tempfile::tempdir().expect("tempdir");
    let refused = check_data_home_installed(Some(elsewhere.path().as_os_str().to_owned()), &installed);
    assert!(refused.is_err_and(|message| message.contains("install_from_env")));
}

#[test]
fn each_trust_variable_grants_only_on_a_grant_word() {
    for name in [
        ALLOW_REPO_CREDENTIALS_ENV,
        ALLOW_ANY_ROOT_ENV,
        ALLOW_FOLLOW_SYMLINKS_ENV,
    ] {
        let read = |config: &EngineConfig| match name {
            ALLOW_REPO_CREDENTIALS_ENV => config.trust.allow_repo_credentials,
            ALLOW_ANY_ROOT_ENV => config.trust.allow_any_root,
            _ => config.trust.allow_follow_symlinks,
        };
        for word in ["1", "true", " TRUE ", "yes", "on", "On"] {
            assert!(read(&config_of(&[(name, word)])), "{name}={word:?} grants");
        }
        for word in ["0", "false", "no", "off", "OFF", ""] {
            assert!(!read(&config_of(&[(name, word)])), "{name}={word:?} does not grant");
        }
        assert!(!read(&config_of(&[])), "{name} unset does not grant");
    }
}

#[test]
fn the_parse_timeout_variable_takes_whole_milliseconds() {
    let timeout = |vars: &[(&str, &str)]| config_of(vars).parse_timeout;
    assert_eq!(timeout(&[]), crate::lang::DEFAULT_PARSE_TIMEOUT);
    assert_eq!(timeout(&[(PARSE_TIMEOUT_MS_ENV, "250")]), Duration::from_millis(250));
    assert_eq!(
        timeout(&[(PARSE_TIMEOUT_MS_ENV, " 250")]),
        crate::lang::DEFAULT_PARSE_TIMEOUT
    );
    assert_eq!(
        timeout(&[(PARSE_TIMEOUT_MS_ENV, "soon")]),
        crate::lang::DEFAULT_PARSE_TIMEOUT
    );
}

#[test]
fn the_grammar_offline_variable_is_a_boolean_off_by_default() {
    let offline = |vars: &[(&str, &str)]| config_of(vars).grammars.offline;
    assert!(!offline(&[]));
    assert!(!offline(&[(GRAMMAR_OFFLINE_ENV, "")]));
    for word in ["0", "false", "FALSE", "no", "off"] {
        assert!(!offline(&[(GRAMMAR_OFFLINE_ENV, word)]), "{word:?} is not offline");
    }
    for word in ["1", "true", "yes", "on"] {
        assert!(offline(&[(GRAMMAR_OFFLINE_ENV, word)]), "{word:?} is offline");
    }
}

#[test]
fn either_offline_variable_keeps_grammars_offline() {
    let offline = |vars: &[(&str, &str)]| config_of(vars).grammars.offline;
    for word in ["1", "true", " YES ", "on"] {
        assert!(offline(&[(OFFLINE_ENV, word)]), "{OFFLINE_ENV}={word:?} is offline");
    }
    for word in ["", "0", "false", "No", "off"] {
        assert!(!offline(&[(OFFLINE_ENV, word)]), "{OFFLINE_ENV}={word:?} is online");
    }
    assert!(
        offline(&[(OFFLINE_ENV, "1"), (GRAMMAR_OFFLINE_ENV, "false")]),
        "BASEMIND_OFFLINE wins over the grammar variable"
    );
}

#[test]
fn the_offline_variable_turns_the_model_hub_offline() {
    let export = |vars: &[(&str, &str)]| {
        let vars: HashMap<String, OsString> = vars
            .iter()
            .map(|(name, value)| ((*name).to_string(), OsString::from(value)))
            .collect();
        model_hub_offline(move |name| vars.get(name).cloned())
    };
    assert_eq!(export(&[(OFFLINE_ENV, "1")]), Some((HF_HUB_OFFLINE_ENV, "1")));
    assert_eq!(export(&[(OFFLINE_ENV, " ON ")]), Some((HF_HUB_OFFLINE_ENV, "1")));
    assert_eq!(
        export(&[(OFFLINE_ENV, "true"), (HF_HUB_OFFLINE_ENV, "0")]),
        Some((HF_HUB_OFFLINE_ENV, "1")),
        "BASEMIND_OFFLINE wins over the hub's own switch"
    );
    assert_eq!(
        export(&[(OFFLINE_ENV, "maybe")]),
        Some((HF_HUB_OFFLINE_ENV, "1")),
        "a non-boolean fails closed until install_from_env refuses it"
    );
    assert_eq!(export(&[]), None);
    assert_eq!(export(&[(OFFLINE_ENV, "off")]), None);
}

#[test]
fn the_grammar_cache_variable_moves_the_grammar_cache() {
    assert_eq!(config_of(&[]).grammars.cache_dir, None, "under the data home");
    assert_eq!(config_of(&[(GRAMMAR_CACHE_DIR_ENV, " ")]).grammars.cache_dir, None);
    let cwd = std::env::current_dir().expect("cwd");
    assert_eq!(
        config_of(&[(GRAMMAR_CACHE_DIR_ENV, "grammars")]).grammars.cache_dir,
        Some(cwd.join("grammars"))
    );
}

#[test]
fn the_model_cache_variable_moves_the_model_cache() {
    assert_eq!(config_of(&[]).models.cache_dir, None, "the Hugging Face default");
    assert_eq!(config_of(&[(MODEL_CACHE_DIR_ENV, " ")]).models.cache_dir, None);
    let cwd = std::env::current_dir().expect("cwd");
    assert_eq!(
        config_of(&[(MODEL_CACHE_DIR_ENV, "models")]).models.cache_dir,
        Some(cwd.join("models"))
    );
    let absolute = cwd.join("srv").join("models");
    assert_eq!(
        config_of(&[(MODEL_CACHE_DIR_ENV, absolute.to_str().expect("utf-8 path"))])
            .models
            .cache_dir,
        Some(absolute)
    );
}

#[test]
fn the_tokenizer_cache_variable_names_the_hub_cache() {
    let lookup = |value: Option<&'static str>| {
        move |name: &str| {
            (name == TOKENIZER_CACHE_DIR_ENV)
                .then(|| value.map(OsString::from))
                .flatten()
        }
    };
    assert_eq!(tokenizer_hub_cache(lookup(None)), None);
    assert_eq!(tokenizer_hub_cache(lookup(Some(" "))), None);
    let dir = std::env::current_dir().expect("cwd").join("srv").join("tokenizers");
    let value: &'static str = Box::leak(dir.to_str().expect("utf-8 path").to_owned().into_boxed_str());
    assert_eq!(tokenizer_hub_cache(lookup(Some(value))), Some((HF_HUB_CACHE_ENV, dir)));
}

#[test]
fn the_cache_and_disk_variables_reach_the_gc_policy() {
    let config = config_of(&[
        (CACHE_BUDGET_ENV, "512"),
        (CACHE_GRACE_ENV, "30"),
        (BLOB_GC_GRACE_ENV, "0"),
        (PRUNE_AFTER_DAYS_ENV, "3"),
        (MIN_FREE_ENV, "64"),
        (MAX_LIVE_DAEMONS_ENV, "3"),
    ]);
    assert_eq!(config.gc.budget, Some(CacheBudget::Fixed(512 << 20)));
    assert_eq!(config.gc.grace, Duration::from_secs(30 * 60));
    assert_eq!(config.gc.blob_grace, Duration::ZERO);
    assert_eq!(config.gc.superseded_hold, Duration::from_secs(3 * 24 * 60 * 60));
    assert_eq!(config.min_free_bytes, 64 << 20);
    assert_eq!(config.max_live_daemons, 3);

    let defaults = config_of(&[]);
    assert_eq!(defaults, EngineConfig::default());
    assert_eq!(config_of(&[(CACHE_BUDGET_ENV, "0")]).gc.budget, None);
    assert_eq!(defaults.gc.budget, Some(CacheBudget::DiskAware));
    assert_eq!(
        config_of(&[(MAX_LIVE_DAEMONS_ENV, "0")]).max_live_daemons,
        MAX_LIVE_DAEMONS
    );
}

#[test]
fn the_tessdata_directory_comes_from_the_variable_over_the_user_settings() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let (from_settings, from_env) = (tmp.path().join("from_settings"), tmp.path().join("from_env"));
    let env_value = from_env.to_str().expect("utf-8 path");
    let mut settings = UserSettings::default();
    settings.ocr.tessdata_dir = Some(from_settings.clone());
    let dir = |vars: &[(&str, &str)], settings: &UserSettings| config_with(vars, settings).ocr.tessdata_dir;
    assert_eq!(dir(&[], &UserSettings::default()), None, "xberg resolves and downloads");
    assert_eq!(dir(&[], &settings), Some(from_settings.clone()));
    assert_eq!(
        dir(&[(TESSDATA_DIR_ENV, env_value)], &settings),
        Some(from_env),
        "the variable wins over the file"
    );
    assert_eq!(
        dir(&[(TESSDATA_DIR_ENV, " ")], &settings),
        Some(from_settings),
        "a blank variable counts as unset"
    );
}

#[test]
fn the_user_settings_set_the_budget_and_the_variable_wins() {
    let settings = |budget_mb: u64| {
        let mut settings = UserSettings::default();
        settings.cache.budget_mb = Some(budget_mb);
        settings
    };
    let budget = |vars: &[(&str, &str)], settings: &UserSettings| config_with(vars, settings).gc.budget;
    assert_eq!(budget(&[], &settings(8192)), Some(CacheBudget::Fixed(8192 << 20)));
    assert_eq!(budget(&[], &settings(0)), None, "0 disables enforcement");
    assert_eq!(
        budget(&[(CACHE_BUDGET_ENV, "512")], &settings(8192)),
        Some(CacheBudget::Fixed(512 << 20)),
        "the variable wins over the file"
    );
    assert_eq!(budget(&[(CACHE_BUDGET_ENV, "0")], &settings(8192)), None);
    assert_eq!(
        budget(&[], &UserSettings::default()),
        Some(CacheBudget::DiskAware),
        "neither: the disk-aware default"
    );
}

#[test]
fn a_blank_budget_variable_counts_as_unset() {
    let mut settings = UserSettings::default();
    settings.cache.budget_mb = Some(8192);
    for blank in ["", "  "] {
        let vars = [(CACHE_BUDGET_ENV, blank)];
        assert_eq!(
            config_with(&vars, &UserSettings::default()).gc.budget,
            Some(CacheBudget::DiskAware)
        );
        assert_eq!(
            config_with(&vars, &settings).gc.budget,
            Some(CacheBudget::Fixed(8192 << 20))
        );
    }
}

#[test]
fn document_extraction_runs_on_a_thread_unless_the_operator_says_otherwise() {
    let policy = config_of(&[]).doc_isolation;
    assert_eq!(policy.mode, DocIsolation::Thread);
    assert_eq!(policy.workers, crate::config::engine::DEFAULT_DOC_WORKERS);
    assert_eq!(policy.program, None);
    assert_eq!(
        policy.worker_memory_mb,
        crate::config::engine::DEFAULT_DOC_WORKER_MEMORY_MB
    );
    assert_eq!(
        policy.worker_cpu_secs,
        crate::config::engine::DEFAULT_DOC_WORKER_CPU_SECS
    );
}

#[test]
fn the_worker_limit_variables_win_over_the_user_settings() {
    let mut settings = UserSettings::default();
    settings.documents.worker_memory_mb = Some(1024);
    settings.documents.worker_cpu_secs = Some(60);
    let from_settings = config_with(&[], &settings).doc_isolation;
    assert_eq!(
        (from_settings.worker_memory_mb, from_settings.worker_cpu_secs),
        (1024, 60)
    );

    let overridden = config_with(
        &[
            (DOCUMENT_WORKER_MEMORY_MB_ENV, "2048"),
            (DOCUMENT_WORKER_CPU_SECS_ENV, "120"),
        ],
        &settings,
    )
    .doc_isolation;
    assert_eq!((overridden.worker_memory_mb, overridden.worker_cpu_secs), (2048, 120));

    let disabled = config_with(
        &[
            (DOCUMENT_WORKER_MEMORY_MB_ENV, "0"),
            (DOCUMENT_WORKER_CPU_SECS_ENV, "0"),
        ],
        &settings,
    )
    .doc_isolation;
    assert_eq!((disabled.worker_memory_mb, disabled.worker_cpu_secs), (0, 0));
}

#[test]
fn a_misspelt_worker_limit_is_an_error_naming_the_variable() {
    for (name, value) in [
        (DOCUMENT_WORKER_MEMORY_MB_ENV, "big"),
        (DOCUMENT_WORKER_MEMORY_MB_ENV, "-1"),
        (DOCUMENT_WORKER_CPU_SECS_ENV, "many"),
    ] {
        let refused = try_config_of(&[(name, value)]);
        assert!(
            refused.is_err_and(|error| error.to_string().contains(name)),
            "{name}={value} must be refused by name"
        );
    }
}

#[test]
fn the_isolation_variables_win_over_the_user_settings() {
    let mut settings = UserSettings::default();
    settings.documents.isolate = Some(DocIsolation::Process);
    settings.documents.workers = Some(2);
    let from_settings = config_with(&[], &settings).doc_isolation;
    assert_eq!((from_settings.mode, from_settings.workers), (DocIsolation::Process, 2));

    let overridden = config_with(
        &[(DOCUMENTS_ISOLATE_ENV, " Thread "), (DOCUMENT_WORKERS_ENV, "6")],
        &settings,
    )
    .doc_isolation;
    assert_eq!((overridden.mode, overridden.workers), (DocIsolation::Thread, 6));

    let blank = config_with(&[(DOCUMENTS_ISOLATE_ENV, " ")], &settings).doc_isolation;
    assert_eq!(blank.mode, DocIsolation::Process, "a blank variable counts as unset");
}

#[test]
fn a_misspelt_isolation_setting_is_an_error_not_the_weaker_mode() {
    for (name, value) in [
        (DOCUMENTS_ISOLATE_ENV, "sandbox"),
        (DOCUMENTS_ISOLATE_ENV, "1"),
        (DOCUMENT_WORKERS_ENV, "0"),
        (DOCUMENT_WORKERS_ENV, "many"),
    ] {
        let refused = try_config_of(&[(name, value)]);
        assert!(
            refused.is_err_and(|error| error.to_string().contains(name)),
            "{name}={value} must be refused by name"
        );
    }
}

#[test]
fn the_git_index_and_grep_variables_reach_the_config() {
    let config = config_of(&[
        (GIT_DELTA_CACHE_BYTES_ENV, " 0 "),
        (BLAME_MAX_BYTES_ENV, "4096"),
        (BLAME_MAX_LINES_ENV, "10"),
        (GIT_CACHE_MAX_BYTES_ENV, "0"),
        (DISCOVER_PARENTS_ENV, "1"),
        (HISTORY_INDEX_ENV, "0"),
        (INDEX_CACHE_BYTES_ENV, "1048576"),
        (GREP_BLOOM_ENV, "0"),
    ]);
    assert_eq!(config.git.delta_cache_bytes, 0);
    assert_eq!(config.git.blame_max_bytes, 4096);
    assert_eq!(config.git.blame_max_lines, 10);
    assert_eq!(config.git.cache_max_bytes, 0);
    assert!(config.git.discover_parents);
    assert!(!config.git.history_index);
    assert_eq!(config.index_cache_bytes, Some(1 << 20));
    assert!(!config.grep_bloom);
    assert!(!config_of(&[(RESOLVE_WARM_ENV, "off")]).resolve_warm);
    assert!(config_of(&[(RESOLVE_WARM_ENV, "on")]).resolve_warm);
    assert!(config_of(&[]).resolve_warm);

    let defaults = config_of(&[
        (DISCOVER_PARENTS_ENV, "0"),
        (HISTORY_INDEX_ENV, ""),
        (GREP_BLOOM_ENV, "1"),
    ]);
    assert!(!defaults.git.discover_parents);
    assert!(defaults.git.history_index, "a blank value counts as unset");
    assert!(defaults.grep_bloom);
    assert_eq!(
        config_of(&[(BLAME_MAX_BYTES_ENV, " 4096")]).git.blame_max_bytes,
        1 << 20
    );
}

#[test]
fn the_daemon_cap_variables_reach_the_daemon_caps() {
    use crate::config::daemon::{MAX_FOOTPRINT_MB_ENV, MAX_SCAN_THREADS_ENV, MIN_DEBOUNCE_MS_ENV};
    let caps = config_of(&[
        (MAX_SCAN_THREADS_ENV, " 12 "),
        (MAX_FOOTPRINT_MB_ENV, "0"),
        (MIN_DEBOUNCE_MS_ENV, "500"),
    ])
    .daemon_caps;
    let defaults = DaemonCaps::default();
    assert_eq!(caps.scan_threads, 12);
    assert_eq!(caps.footprint_mb, defaults.footprint_mb, "zero keeps the default");
    assert_eq!(caps.min_debounce_ms, 500);
    assert_eq!(caps.embed_threads, defaults.embed_threads);
}

#[test]
fn the_admission_variables_reach_the_admission_limits() {
    use crate::config::daemon::{HEAVY_CONCURRENCY_ENV, MEDIUM_CONCURRENCY_ENV, QUEUE_WAIT_MS_ENV};
    let limits = config_of(&[
        (HEAVY_CONCURRENCY_ENV, "5"),
        (MEDIUM_CONCURRENCY_ENV, "9"),
        (QUEUE_WAIT_MS_ENV, "750"),
    ])
    .admission;
    assert_eq!(limits.heavy_concurrency, 5);
    assert_eq!(limits.medium_concurrency, 9);
    assert_eq!(limits.queue_wait, Duration::from_millis(750));
    assert_eq!(config_of(&[]).admission, AdmissionLimits::default());
}

#[test]
fn the_dependency_roots_variable_grants_every_workspace_or_a_list() {
    assert_eq!(config_of(&[]).trust.dependency_roots, ExtraRootsGrant::Denied);
    assert_eq!(
        config_of(&[(ALLOW_DEPENDENCY_ROOTS_ENV, "true")])
            .trust
            .dependency_roots,
        ExtraRootsGrant::Every
    );
    assert_eq!(
        config_of(&[(ALLOW_DEPENDENCY_ROOTS_ENV, "off")]).trust.dependency_roots,
        ExtraRootsGrant::Denied,
        "a false word grants no workspace"
    );
    // An absolute path is spelled differently on Windows. ~keep
    #[cfg(unix)]
    assert_eq!(
        config_of(&[(ALLOW_DEPENDENCY_ROOTS_ENV, "/work/a")])
            .trust
            .dependency_roots,
        ExtraRootsGrant::Workspaces(vec!["/work/a".into()])
    );
}

// The home variable and absolute paths are spelled differently on Windows. ~keep
#[cfg(unix)]
#[test]
fn the_package_cache_variables_reach_the_dependency_homes() {
    let homes = config_of(&[("HOME", "/home/op")]).dependency_homes;
    assert_eq!(homes.cargo_home, Some("/home/op/.cargo".into()));
    assert_eq!(homes.go_mod_cache, Some("/home/op/go/pkg/mod".into()));
    assert_eq!(homes.virtual_env, None);

    let homes = config_of(&[
        ("HOME", "/home/op"),
        (CARGO_HOME_ENV, "/opt/cargo"),
        (GOPATH_ENV, "/opt/go:/srv/go"),
        (VIRTUAL_ENV_ENV, "/srv/venv"),
    ])
    .dependency_homes;
    assert_eq!(homes.cargo_home, Some("/opt/cargo".into()));
    assert_eq!(
        homes.go_mod_cache,
        Some("/opt/go/pkg/mod".into()),
        "the first GOPATH entry"
    );
    assert_eq!(homes.virtual_env, Some("/srv/venv".into()));

    let homes = config_of(&[(GOMODCACHE_ENV, "/cache/mod"), (GOPATH_ENV, "/opt/go")]).dependency_homes;
    assert_eq!(
        homes.go_mod_cache,
        Some("/cache/mod".into()),
        "GOMODCACHE wins over GOPATH"
    );
    assert_eq!(homes.cargo_home, None, "no home and no CARGO_HOME: no cargo cache");
}

#[test]
fn the_extra_roots_variable_grants_every_workspace_or_a_list() {
    assert_eq!(config_of(&[]).trust.extra_roots, ExtraRootsGrant::Denied);
    assert_eq!(
        config_of(&[(ALLOW_EXTRA_ROOTS_ENV, "yes")]).trust.extra_roots,
        ExtraRootsGrant::Every
    );
    // An absolute path is spelled differently on Windows. ~keep
    #[cfg(unix)]
    assert_eq!(
        config_of(&[(ALLOW_EXTRA_ROOTS_ENV, "/work/a:relative:/work/b")])
            .trust
            .extra_roots,
        ExtraRootsGrant::Workspaces(vec!["/work/a".into(), "/work/b".into()])
    );
}
