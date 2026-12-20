use super::*;

#[test]
fn an_empty_selection_fetches_nothing() {
    let mut seen = 0;
    let fetched = prefetch(&Selection::default(), |_| seen += 1).expect("nothing to fail");
    assert!(fetched.is_empty());
    assert_eq!(seen, 0);
}

fn policy(offline: bool, cache: &std::path::Path) -> ModelPolicy {
    ModelPolicy {
        offline,
        cache_dir: Some(cache.to_path_buf()),
    }
}

#[cfg(feature = "tokenizer")]
#[test]
fn prefetch_hands_every_selected_model_to_the_fetcher_in_order() {
    let dir = tempfile::tempdir().expect("tempdir");
    let selection = Selection {
        tokenizer: true,
        ..Selection::defaults()
    };
    let expected = resolve(&selection).expect("defaults resolve");
    let (mut announced, mut fetched) = (Vec::new(), Vec::new());

    let done = prefetch_with(
        &selection,
        &policy(false, dir.path()),
        |entry| announced.push(entry.name.clone()),
        |entry| {
            fetched.push(entry.name.clone());
            Ok(())
        },
    )
    .expect("a stub that succeeds");

    let names: Vec<String> = expected.iter().map(|e| e.name.clone()).collect();
    assert_eq!(done, expected);
    assert_eq!(fetched, names);
    assert_eq!(announced, names);
}

#[test]
fn prefetch_stops_at_the_first_failing_fetch_and_names_it() {
    let dir = tempfile::tempdir().expect("tempdir");
    let selection = Selection::defaults();
    let wanted = resolve(&selection).expect("defaults resolve");
    if wanted.len() < 2 {
        return;
    }
    let mut calls = 0;

    let error = prefetch_with(
        &selection,
        &policy(false, dir.path()),
        |_| {},
        |_| {
            calls += 1;
            Err("connection refused".to_string())
        },
    )
    .expect_err("the stub fails");

    assert_eq!(calls, 1, "no model after the failed one is fetched");
    assert!(
        matches!(&error, ModelError::Fetch { name, reason, .. } if name == &wanted[0].name && reason == "connection refused"),
        "{error}"
    );
}

#[cfg(feature = "intelligence")]
#[test]
fn prefetch_under_an_offline_policy_never_reaches_the_fetcher() {
    let dir = tempfile::tempdir().expect("tempdir");
    let preset = list()
        .into_iter()
        .find(|e| e.kind == ModelKind::Embedding)
        .expect("a preset");
    let selection = Selection {
        embeddings: vec![preset.name.clone()],
        ..Selection::default()
    };
    let calls = std::cell::Cell::new(0);

    let error = prefetch_with(
        &selection,
        &policy(true, dir.path()),
        |_| calls.set(calls.get() + 1),
        |_| {
            calls.set(calls.get() + 1);
            Ok(())
        },
    )
    .expect_err("offline");

    assert_eq!(calls.get(), 0, "no download starts under an offline policy");
    assert!(matches!(error, ModelError::Offline { .. }), "{error}");
    assert!(error.to_string().contains("--embedding"), "{error}");
}

#[test]
fn an_unknown_preset_is_refused_before_any_fetch() {
    let selection = Selection {
        embeddings: vec!["no-such-preset".to_string()],
        ..Selection::default()
    };
    let mut seen = 0;
    let error = prefetch(&selection, |_| seen += 1).expect_err("refused");
    assert_eq!(seen, 0, "no download starts for a name that is not a preset");
    assert!(
        matches!(error, ModelError::Unknown { .. } | ModelError::NotBuilt { .. }),
        "{error}"
    );
}

#[test]
fn the_defaults_name_only_models_this_build_lists() {
    let defaults = Selection::defaults();
    let listed = list();
    for name in &defaults.embeddings {
        assert!(
            listed.iter().any(|e| e.kind == ModelKind::Embedding && &e.name == name),
            "{name}"
        );
    }
    for name in &defaults.rerankers {
        assert!(
            listed.iter().any(|e| e.kind == ModelKind::Reranker && &e.name == name),
            "{name}"
        );
    }
    for name in &defaults.ocr {
        assert!(
            listed.iter().any(|e| e.kind == ModelKind::Ocr && &e.name == name),
            "{name}"
        );
    }
    assert_eq!(
        defaults.tokenizer,
        listed.iter().any(|e| e.kind == ModelKind::Tokenizer)
    );
}

#[test]
fn an_unpinned_ocr_language_is_refused_before_any_fetch() {
    let selection = Selection {
        ocr: vec!["no-such-language".to_string()],
        ..Selection::default()
    };
    let mut seen = 0;
    let error = prefetch(&selection, |_| seen += 1).expect_err("refused");
    assert_eq!(seen, 0, "no download starts for a language that is not pinned");
    assert!(
        matches!(error, ModelError::Unknown { .. } | ModelError::NotBuilt { .. }),
        "{error}"
    );
}

fn demo_entry() -> ModelEntry {
    ModelEntry {
        kind: ModelKind::Embedding,
        name: "demo".to_string(),
        repo: "acme/demo".to_string(),
        description: "a fixture".to_string(),
    }
}

#[test]
fn a_cached_model_reports_the_files_a_bundle_carries() {
    let root = tempfile::tempdir().unwrap();
    let snapshot = root.path().join("models--acme--demo").join("snapshots").join("abc123");
    std::fs::create_dir_all(&snapshot).unwrap();
    std::fs::write(snapshot.join("config.json"), b"{}").unwrap();
    std::fs::write(snapshot.join("model.onnx"), b"weights").unwrap();

    let files = cached_files(&[demo_entry()], root.path()).expect("a cached model");

    let relatives: Vec<String> = files
        .iter()
        .map(|file| file.relative.to_string_lossy().replace('\\', "/"))
        .collect();
    assert_eq!(
        relatives,
        [
            "models--acme--demo/snapshots/abc123/config.json",
            "models--acme--demo/snapshots/abc123/model.onnx"
        ]
    );
    assert_eq!(files[0].model, "demo");
    assert_eq!(files[0].kind, ModelKind::Embedding);
    assert_eq!(files[1].size, 7);
}

#[test]
fn a_model_that_was_never_prefetched_is_named_with_the_command_that_fetches_it() {
    let root = tempfile::tempdir().unwrap();
    let error = cached_files(&[demo_entry()], root.path()).expect_err("nothing is cached");
    let message = error.to_string();
    assert!(message.contains("demo"), "{message}");
    assert!(
        message.contains("basemind models prefetch --embedding demo"),
        "{message}"
    );
    assert!(message.contains("acme/demo"), "{message}");
}

#[test]
fn a_snapshot_directory_with_no_files_is_not_a_cached_model() {
    let root = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(root.path().join("models--acme--demo").join("snapshots")).unwrap();
    let error = cached_files(&[demo_entry()], root.path()).expect_err("no files");
    assert!(error.to_string().contains("holds no snapshot files"), "{error}");
}

#[cfg(feature = "documents-ocr")]
#[test]
fn english_trained_data_is_listed_with_its_repository() {
    let entry = list().into_iter().find(|e| e.kind == ModelKind::Ocr).expect("listed");
    assert_eq!(entry.name, "eng");
    assert_eq!(entry.repo, "tesseract-ocr/tessdata_fast");
}

#[cfg(feature = "tokenizer")]
#[test]
fn the_tokenizer_is_listed_by_its_repository() {
    let entry = list()
        .into_iter()
        .find(|e| e.kind == ModelKind::Tokenizer)
        .expect("listed");
    assert_eq!(entry.name, xberg::chunking::DEFAULT_COUNT_TOKENS_MODEL);
}
