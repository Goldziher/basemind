use std::fs;

use basemind::config::ConfigV1;
use basemind::extract::SymbolKind;
use basemind::scanner::{
    CollectObserver, FileStatus, ScanCancel, scan, scan_paths, scan_paths_with_observer, scan_with_cancel,
    scan_with_observer,
};
use basemind::store::Store;
use tempfile::TempDir;

fn fresh_repo() -> (TempDir, ConfigV1) {
    basemind::store::init_isolated_cache();
    let dir = tempfile::tempdir().expect("tempdir");
    let cfg = ConfigV1::with_defaults();
    (dir, cfg)
}

#[test]
fn scan_extracts_rust_symbols() {
    let (dir, cfg) = fresh_repo();
    let root = dir.path();

    fs::write(root.join("a.rs"), b"pub fn alpha() {}\npub struct Beta { x: i32 }\n").unwrap();

    let mut store = Store::open(root, basemind::store::VIEW_WORKING).unwrap();
    let report = scan(
        root,
        &mut store,
        &cfg,
        basemind::scanner::ScanSource::WorkingTree,
        basemind::scanner::EmbedMode::Inline,
        basemind::retrieval_wiring::backend(),
    )
    .unwrap();
    assert_eq!(report.stats.updated, 1);
    assert_eq!(report.stats.skipped_unchanged, 0);

    let entry = store.lookup("a.rs").expect("a.rs indexed");
    assert_eq!(entry.language, "rust");

    let hits = basemind::query::search_symbols(&store, "alpha", None).unwrap();
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0].symbol.kind, SymbolKind::Function);
    assert_eq!(hits[0].path.as_str(), Some("a.rs"));

    let hits = basemind::query::search_symbols(&store, "Beta", Some(SymbolKind::Struct)).unwrap();
    assert_eq!(hits.len(), 1);
}

#[cfg(all(feature = "documents", feature = "intelligence"))]
#[test]
fn scan_preserves_notebook_code_cell_text_in_document_index() {
    let (dir, mut cfg) = fresh_repo();
    let root = dir.path();
    cfg.documents.embed = false;
    let path = "analysis.ipynb";
    fs::write(
        root.join(path),
        r#"{
            "cells": [{"cell_type": "code", "execution_count": null, "metadata": {},
                       "outputs": [], "source": ["host = 'service-dev.example'"]}],
            "metadata": {"language_info": {"name": "python"}},
            "nbformat": 4, "nbformat_minor": 4
        }"#,
    )
    .unwrap();

    let mut store = Store::open(root, basemind::store::VIEW_WORKING).unwrap();
    scan(
        root,
        &mut store,
        &cfg,
        basemind::scanner::ScanSource::WorkingTree,
        basemind::scanner::EmbedMode::Inline,
        basemind::retrieval_wiring::backend(),
    )
    .unwrap();

    use basemind::extract::doc::DocBlobs;
    let entry = store.lookup_doc(path).expect("notebook indexed as a document");
    let doc = store.read_doc_by_hex(&entry.hash_hex).unwrap().expect("notebook blob");
    assert_eq!(doc.mime_type, "application/x-ipynb+json");
    assert!(doc.content.contains("host = 'service-dev.example'"));
    assert!(
        doc.chunks
            .iter()
            .any(|chunk| chunk.text.contains("service-dev.example"))
    );
}

#[test]
fn scan_reuses_extraction_across_views_sharing_blobs() {
    let (dir, cfg) = fresh_repo();
    let root = dir.path();
    fs::write(
        root.join("a.rs"),
        b"pub fn reuse_across_views_alpha() {}\npub struct ReuseAcrossViewsBeta { x: i32 }\n",
    )
    .unwrap();

    let mut working = Store::open(root, basemind::store::VIEW_WORKING).unwrap();
    let first = scan(
        root,
        &mut working,
        &cfg,
        basemind::scanner::ScanSource::WorkingTree,
        basemind::scanner::EmbedMode::Inline,
        basemind::retrieval_wiring::backend(),
    )
    .unwrap();
    assert_eq!(first.stats.updated, 1);
    assert_eq!(
        first.stats.reused_extraction, 0,
        "first scan parses; nothing to reuse yet"
    );
    drop(working);

    let mut sibling = Store::open(root, "sibling").unwrap();
    let second = scan(
        root,
        &mut sibling,
        &cfg,
        basemind::scanner::ScanSource::WorkingTree,
        basemind::scanner::EmbedMode::Inline,
        basemind::retrieval_wiring::backend(),
    )
    .unwrap();
    assert_eq!(second.stats.updated, 1, "file is new to this view's index");
    assert_eq!(
        second.stats.skipped_unchanged, 0,
        "empty index → cannot be classified unchanged"
    );
    assert_eq!(
        second.stats.reused_extraction, 1,
        "extraction reused from the shared content-addressed blob instead of re-parsed"
    );

    let hits =
        basemind::query::search_symbols(&sibling, "reuse_across_views_alpha", Some(SymbolKind::Function)).unwrap();
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0].path.as_str(), Some("a.rs"));
}

#[test]
fn store_open_writes_nothing_under_repo_root() {
    let (dir, _cfg) = fresh_repo();
    let root = dir.path();

    let _store = Store::open(root, basemind::store::VIEW_WORKING).unwrap();

    assert!(
        !root.join(".basemind").exists(),
        "no in-repo .basemind/ should be created on store open"
    );
    assert!(
        basemind::store::workspace_cache_dir(root)
            .join("views")
            .join(basemind::store::VIEW_WORKING)
            .exists(),
        "the working view dir is created under the global workspace cache"
    );
}

#[test]
fn scan_indexes_dynamic_language_without_override_queries() {
    let (dir, cfg) = fresh_repo();
    let root = dir.path();

    fs::write(root.join("style.css"), b".alpha { color: red; }\n").unwrap();

    let mut store = Store::open(root, basemind::store::VIEW_WORKING).unwrap();
    let report = scan(
        root,
        &mut store,
        &cfg,
        basemind::scanner::ScanSource::WorkingTree,
        basemind::scanner::EmbedMode::Inline,
        basemind::retrieval_wiring::backend(),
    )
    .unwrap();
    assert_eq!(report.stats.updated, 1, "css file should be processed");
    assert_eq!(report.stats.skipped_no_lang, 0, "css must not be skipped");

    let entry = store.lookup("style.css").expect("style.css indexed");
    assert_eq!(entry.language, "css", "language stored as TSLP pack name");

    let hits = basemind::query::search_symbols(&store, "alpha", None).unwrap();
    assert!(hits.is_empty(), "css has no tags.scm; symbols stay empty");
}

#[test]
fn scan_records_each_file_line_count() {
    let (dir, cfg) = fresh_repo();
    let root = dir.path();

    let files: [(&str, &[u8], u32); 5] = [
        ("empty.rs", b"", 0),
        ("terminated.rs", b"fn a() {}\nfn b() {}\n", 2),
        ("unterminated.rs", b"fn a() {}\nfn b() {}", 2),
        ("crlf.rs", b"fn a() {}\r\nfn b() {}\r\nfn c() {}\r\n", 3),
        ("blank_lines.rs", b"\n\nfn a() {}\n\n", 4),
    ];
    for (name, contents, _) in files {
        fs::write(root.join(name), contents).unwrap();
    }

    let mut store = Store::open(root, basemind::store::VIEW_WORKING).unwrap();
    let report = scan(
        root,
        &mut store,
        &cfg,
        basemind::scanner::ScanSource::WorkingTree,
        basemind::scanner::EmbedMode::Inline,
        basemind::retrieval_wiring::backend(),
    )
    .unwrap();
    assert_eq!(report.stats.updated, files.len());

    for (name, _, lines) in files {
        let entry = store.lookup(name).unwrap_or_else(|| panic!("{name} indexed"));
        assert_eq!(entry.lines, lines, "{name}");
    }
    drop(store);

    let store = Store::open(root, basemind::store::VIEW_WORKING).unwrap();
    assert_eq!(store.lookup("crlf.rs").expect("crlf.rs persisted").lines, 3);
}

#[test]
fn rescan_is_idempotent_and_uses_cache() {
    let (dir, cfg) = fresh_repo();
    let root = dir.path();

    fs::write(root.join("a.rs"), b"pub fn alpha() {}\n").unwrap();

    let mut store = Store::open(root, basemind::store::VIEW_WORKING).unwrap();
    let first = scan(
        root,
        &mut store,
        &cfg,
        basemind::scanner::ScanSource::WorkingTree,
        basemind::scanner::EmbedMode::Inline,
        basemind::retrieval_wiring::backend(),
    )
    .unwrap();
    assert_eq!(first.stats.updated, 1);
    drop(store);

    let mut store = Store::open(root, basemind::store::VIEW_WORKING).unwrap();
    let second = scan(
        root,
        &mut store,
        &cfg,
        basemind::scanner::ScanSource::WorkingTree,
        basemind::scanner::EmbedMode::Inline,
        basemind::retrieval_wiring::backend(),
    )
    .unwrap();
    assert_eq!(second.stats.updated, 0);
    assert_eq!(second.stats.skipped_unchanged, 1);
}

#[test]
fn modifying_a_file_triggers_reextract() {
    let (dir, cfg) = fresh_repo();
    let root = dir.path();

    fs::write(root.join("a.rs"), b"pub fn alpha() {}\n").unwrap();
    {
        let mut store = Store::open(root, basemind::store::VIEW_WORKING).unwrap();
        scan(
            root,
            &mut store,
            &cfg,
            basemind::scanner::ScanSource::WorkingTree,
            basemind::scanner::EmbedMode::Inline,
            basemind::retrieval_wiring::backend(),
        )
        .unwrap();
    }
    fs::write(root.join("a.rs"), b"pub fn gamma() {}\n").unwrap();
    {
        let mut store = Store::open(root, basemind::store::VIEW_WORKING).unwrap();
        let s = scan(
            root,
            &mut store,
            &cfg,
            basemind::scanner::ScanSource::WorkingTree,
            basemind::scanner::EmbedMode::Inline,
            basemind::retrieval_wiring::backend(),
        )
        .unwrap();
        assert_eq!(s.stats.updated, 1);
        let hits = basemind::query::search_symbols(&store, "gamma", None).unwrap();
        assert_eq!(hits.len(), 1);
        let hits = basemind::query::search_symbols(&store, "alpha", None).unwrap();
        assert!(hits.is_empty(), "old symbol should be gone");
    }
}

#[test]
fn removed_files_get_purged_from_index() {
    let (dir, cfg) = fresh_repo();
    let root = dir.path();

    fs::write(root.join("a.rs"), b"pub fn alpha() {}\n").unwrap();
    fs::write(root.join("b.rs"), b"pub fn beta() {}\n").unwrap();
    {
        let mut store = Store::open(root, basemind::store::VIEW_WORKING).unwrap();
        scan(
            root,
            &mut store,
            &cfg,
            basemind::scanner::ScanSource::WorkingTree,
            basemind::scanner::EmbedMode::Inline,
            basemind::retrieval_wiring::backend(),
        )
        .unwrap();
    }
    fs::remove_file(root.join("b.rs")).unwrap();
    {
        let mut store = Store::open(root, basemind::store::VIEW_WORKING).unwrap();
        let s = scan(
            root,
            &mut store,
            &cfg,
            basemind::scanner::ScanSource::WorkingTree,
            basemind::scanner::EmbedMode::Inline,
            basemind::retrieval_wiring::backend(),
        )
        .unwrap();
        assert_eq!(s.stats.removed, 1);
        assert!(store.lookup("b.rs").is_none());
        assert!(store.lookup("a.rs").is_some());
    }
}

#[test]
fn skips_large_files() {
    let (dir, mut cfg) = fresh_repo();
    cfg.scan.max_file_bytes = 1024;
    let root = dir.path();

    let big = vec![b'x'; 4096];
    fs::write(root.join("big.rs"), &big).unwrap();

    let mut store = Store::open(root, basemind::store::VIEW_WORKING).unwrap();
    let s = scan(
        root,
        &mut store,
        &cfg,
        basemind::scanner::ScanSource::WorkingTree,
        basemind::scanner::EmbedMode::Inline,
        basemind::retrieval_wiring::backend(),
    )
    .unwrap();
    assert_eq!(s.stats.skipped_too_large, 1);
    assert!(store.lookup("big.rs").is_none());
}

#[test]
fn ignores_unknown_languages() {
    let (dir, cfg) = fresh_repo();
    let root = dir.path();
    fs::write(root.join("weird.xyz"), b"data").unwrap();

    let mut store = Store::open(root, basemind::store::VIEW_WORKING).unwrap();
    let _report = scan(
        root,
        &mut store,
        &cfg,
        basemind::scanner::ScanSource::WorkingTree,
        basemind::scanner::EmbedMode::Inline,
        basemind::retrieval_wiring::backend(),
    )
    .unwrap();
    #[cfg(not(feature = "documents"))]
    assert_eq!(_report.stats.skipped_no_lang, 1);
    assert!(store.lookup("weird.xyz").is_none());
}

#[test]
fn extracts_python() {
    let (dir, cfg) = fresh_repo();
    let root = dir.path();
    fs::write(
        root.join("m.py"),
        b"import os\n\ndef foo(x):\n    return x\n\nclass Bar:\n    pass\n",
    )
    .unwrap();

    let mut store = Store::open(root, basemind::store::VIEW_WORKING).unwrap();
    scan(
        root,
        &mut store,
        &cfg,
        basemind::scanner::ScanSource::WorkingTree,
        basemind::scanner::EmbedMode::Inline,
        basemind::retrieval_wiring::backend(),
    )
    .unwrap();

    let outline = basemind::query::file_outline(&store, "m.py").unwrap();
    assert_eq!(outline.language, "python");
    let names: Vec<&str> = outline.symbols.iter().map(|s| s.name.as_str()).collect();
    assert!(names.contains(&"foo"));
    assert!(names.contains(&"Bar"));
    assert!(!outline.imports.is_empty());
}

#[test]
fn store_lock_prevents_concurrent_open() {
    let (dir, _cfg) = fresh_repo();
    let root = dir.path();
    let first = Store::open(root, basemind::store::VIEW_WORKING).unwrap();
    let err = Store::open(root, basemind::store::VIEW_WORKING)
        .err()
        .expect("second open must fail");
    assert!(matches!(err, basemind::store::StoreError::Locked { .. }));
    drop(first);
    Store::open(root, basemind::store::VIEW_WORKING).unwrap();
}

#[test]
fn scan_flags_files_with_syntax_errors() {
    let (dir, cfg) = fresh_repo();
    let root = dir.path();
    fs::write(
        root.join("broken.rs"),
        b"pub fn ok_one() {}\n\npub fn broken( {\n    let x = ;\n}\n",
    )
    .unwrap();

    let mut store = Store::open(root, basemind::store::VIEW_WORKING).unwrap();
    let mut observer = CollectObserver::new();
    let report = scan_with_observer(
        root,
        &mut store,
        &cfg,
        basemind::scanner::ScanSource::WorkingTree,
        basemind::scanner::EmbedMode::Inline,
        &ScanCancel::new(),
        &mut observer,
        basemind::retrieval_wiring::backend(),
    )
    .unwrap();
    assert_eq!(report.stats.updated, 1);
    assert_eq!(
        report.stats.updated_with_warnings, 1,
        "should flag the file as having parse errors"
    );

    let row = observer
        .results()
        .iter()
        .find(|r| r.path == "broken.rs")
        .expect("broken.rs in report");
    match &row.status {
        FileStatus::Updated {
            had_errors,
            error_count,
            ..
        } => {
            assert!(had_errors, "had_errors should be true");
            assert!(*error_count > 0, "error_count should be > 0");
        }
        other => panic!("expected Updated, got {other:?}"),
    }

    let outline = basemind::query::file_outline(&store, "broken.rs").unwrap();
    assert!(outline.had_errors);
    let names: Vec<&str> = outline.symbols.iter().map(|s| s.name.as_str()).collect();
    assert!(
        names.contains(&"ok_one"),
        "well-formed sibling should still be extracted; got {names:?}"
    );
}

#[test]
fn scan_paths_only_touches_listed_files() {
    let (dir, cfg) = fresh_repo();
    let root = dir.path();
    fs::write(root.join("a.rs"), b"pub fn a() {}\n").unwrap();
    fs::write(root.join("b.rs"), b"pub fn b() {}\n").unwrap();
    fs::write(root.join("c.rs"), b"pub fn c() {}\n").unwrap();

    let mut store = Store::open(root, basemind::store::VIEW_WORKING).unwrap();
    scan(
        root,
        &mut store,
        &cfg,
        basemind::scanner::ScanSource::WorkingTree,
        basemind::scanner::EmbedMode::Inline,
        basemind::retrieval_wiring::backend(),
    )
    .unwrap();

    let hash_b_before = store.lookup("b.rs").unwrap().hash_hex.clone();
    let hash_c_before = store.lookup("c.rs").unwrap().hash_hex.clone();

    fs::write(root.join("a.rs"), b"pub fn a_changed() {}\n").unwrap();

    let report = scan_paths(
        root,
        &mut store,
        &cfg,
        &[root.join("a.rs")],
        basemind::scanner::EmbedMode::Inline,
        basemind::retrieval_wiring::backend(),
    )
    .unwrap();
    assert_eq!(report.stats.scanned, 1, "scan_paths visited only one file");
    assert_eq!(report.stats.updated, 1);

    assert_eq!(store.lookup("b.rs").unwrap().hash_hex, hash_b_before);
    assert_eq!(store.lookup("c.rs").unwrap().hash_hex, hash_c_before);

    let hits = basemind::query::search_symbols(&store, "a_changed", None).unwrap();
    assert_eq!(hits.len(), 1);
}

/// `const Foo = () => { … }` should surface as kind `function`, not `const`. The dedupe
/// pass in `extract/l1.rs` promotes the generic-`@symbol.const` match to function when the
/// more specific arrow-function pattern also fires.
#[test]
fn ts_arrow_function_const_is_function_kind() {
    let (dir, cfg) = fresh_repo();
    let root = dir.path();
    fs::write(
        root.join("a.ts"),
        b"export const Greet = (name: string) => `hi ${name}`;\nexport const N: number = 1;\n",
    )
    .unwrap();
    let mut store = Store::open(root, basemind::store::VIEW_WORKING).unwrap();
    scan(
        root,
        &mut store,
        &cfg,
        basemind::scanner::ScanSource::WorkingTree,
        basemind::scanner::EmbedMode::Inline,
        basemind::retrieval_wiring::backend(),
    )
    .unwrap();

    let hits = basemind::query::search_symbols(&store, "Greet", None).unwrap();
    assert_eq!(hits.len(), 1, "arrow-fn const should produce one symbol");
    assert_eq!(
        hits[0].symbol.kind,
        SymbolKind::Function,
        "arrow-fn const should be kind=function"
    );

    let hits = basemind::query::search_symbols(&store, "N", None).unwrap();
    assert_eq!(hits.len(), 1, "non-function const stays as one symbol");
    assert_eq!(hits[0].symbol.kind, SymbolKind::Const, "regular const stays kind=const");
}

#[test]
fn js_function_expression_const_is_function_kind() {
    let (dir, cfg) = fresh_repo();
    let root = dir.path();
    fs::write(
        root.join("a.js"),
        b"const Greet = function(name) { return 'hi ' + name; };\n",
    )
    .unwrap();
    let mut store = Store::open(root, basemind::store::VIEW_WORKING).unwrap();
    scan(
        root,
        &mut store,
        &cfg,
        basemind::scanner::ScanSource::WorkingTree,
        basemind::scanner::EmbedMode::Inline,
        basemind::retrieval_wiring::backend(),
    )
    .unwrap();

    let hits = basemind::query::search_symbols(&store, "Greet", None).unwrap();
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0].symbol.kind, SymbolKind::Function);
}

#[test]
fn rust_impl_block_is_impl_kind() {
    let (dir, cfg) = fresh_repo();
    let root = dir.path();
    fs::write(
        root.join("a.rs"),
        b"pub struct Foo;\nimpl Foo { pub fn bar(&self) {} }\n",
    )
    .unwrap();
    let mut store = Store::open(root, basemind::store::VIEW_WORKING).unwrap();
    scan(
        root,
        &mut store,
        &cfg,
        basemind::scanner::ScanSource::WorkingTree,
        basemind::scanner::EmbedMode::Inline,
        basemind::retrieval_wiring::backend(),
    )
    .unwrap();

    let impls = basemind::query::search_symbols(&store, "Foo", Some(SymbolKind::Impl)).unwrap();
    assert_eq!(impls.len(), 1, "expected an impl block for Foo");
    assert_eq!(impls[0].symbol.kind, SymbolKind::Impl);

    let structs = basemind::query::search_symbols(&store, "Foo", Some(SymbolKind::Struct)).unwrap();
    assert_eq!(structs.len(), 1);
}

/// A binary-shaped file masquerading as TypeScript via its extension should be skipped
/// before the parser is invoked, not turned into an empty-symbols entry.
#[test]
fn binary_file_with_source_extension_is_skipped() {
    let (dir, cfg) = fresh_repo();
    let root = dir.path();
    let mut payload = vec![0x89, b'P', b'N', b'G', 0x00, 0x01, 0x02, 0x03];
    payload.extend_from_slice(&[0u8; 64]);
    fs::write(root.join("not_really.ts"), &payload).unwrap();

    let mut store = Store::open(root, basemind::store::VIEW_WORKING).unwrap();
    let report = scan(
        root,
        &mut store,
        &cfg,
        basemind::scanner::ScanSource::WorkingTree,
        basemind::scanner::EmbedMode::Inline,
        basemind::retrieval_wiring::backend(),
    )
    .unwrap();

    assert_eq!(
        report.stats.skipped_binary, 1,
        "expected the .ts-named binary to be classified as binary"
    );
    assert!(store.lookup("not_really.ts").is_none(), "binary should not be indexed");
}

/// `.tsx` files route to the dedicated tsx query (which mirrors typescript today but lives
/// in its own file so future JSX-specific captures don't disturb plain-TS files).
#[test]
fn tsx_file_uses_tsx_query() {
    let (dir, cfg) = fresh_repo();
    let root = dir.path();
    fs::write(root.join("App.tsx"), b"export const App = () => (<div>hello</div>);\n").unwrap();
    let mut store = Store::open(root, basemind::store::VIEW_WORKING).unwrap();
    scan(
        root,
        &mut store,
        &cfg,
        basemind::scanner::ScanSource::WorkingTree,
        basemind::scanner::EmbedMode::Inline,
        basemind::retrieval_wiring::backend(),
    )
    .unwrap();

    let entry = store.lookup("App.tsx").expect("App.tsx indexed");
    assert_eq!(entry.language, "tsx");
    let hits = basemind::query::search_symbols(&store, "App", None).unwrap();
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0].symbol.kind, SymbolKind::Function);
}

#[test]
fn scan_paths_purges_removed_files() {
    let (dir, cfg) = fresh_repo();
    let root = dir.path();
    fs::write(root.join("a.rs"), b"pub fn a() {}\n").unwrap();

    let mut store = Store::open(root, basemind::store::VIEW_WORKING).unwrap();
    scan(
        root,
        &mut store,
        &cfg,
        basemind::scanner::ScanSource::WorkingTree,
        basemind::scanner::EmbedMode::Inline,
        basemind::retrieval_wiring::backend(),
    )
    .unwrap();
    assert!(store.lookup("a.rs").is_some());

    fs::remove_file(root.join("a.rs")).unwrap();
    let report = scan_paths(
        root,
        &mut store,
        &cfg,
        &[root.join("a.rs")],
        basemind::scanner::EmbedMode::Inline,
        basemind::retrieval_wiring::backend(),
    )
    .unwrap();
    assert_eq!(report.stats.removed, 1);
    assert!(store.lookup("a.rs").is_none());
}

#[test]
fn ts_namespace_is_namespace_kind() {
    let (dir, cfg) = fresh_repo();
    let root = dir.path();
    fs::write(
        root.join("ns.ts"),
        b"namespace Outer {\n  export const x: number = 1;\n}\n",
    )
    .unwrap();
    let mut store = Store::open(root, basemind::store::VIEW_WORKING).unwrap();
    scan(
        root,
        &mut store,
        &cfg,
        basemind::scanner::ScanSource::WorkingTree,
        basemind::scanner::EmbedMode::Inline,
        basemind::retrieval_wiring::backend(),
    )
    .unwrap();

    let hits = basemind::query::search_symbols(&store, "Outer", None).unwrap();
    assert_eq!(hits.len(), 1, "expected one Outer namespace hit");
    assert_eq!(
        hits[0].symbol.kind,
        SymbolKind::Namespace,
        "namespace Outer should be kind=namespace"
    );
}

#[test]
fn ts_getter_and_setter_kinds() {
    let (dir, cfg) = fresh_repo();
    let root = dir.path();
    fs::write(
        root.join("c.ts"),
        b"class Box {\n  private _x: number = 0;\n  get x(): number { return this._x; }\n  set x(v: number) { this._x = v; }\n}\n",
    )
    .unwrap();
    let mut store = Store::open(root, basemind::store::VIEW_WORKING).unwrap();
    scan(
        root,
        &mut store,
        &cfg,
        basemind::scanner::ScanSource::WorkingTree,
        basemind::scanner::EmbedMode::Inline,
        basemind::retrieval_wiring::backend(),
    )
    .unwrap();

    let hits = basemind::query::search_symbols(&store, "x", None).unwrap();
    let getter = hits
        .iter()
        .find(|h| h.symbol.kind == SymbolKind::Getter)
        .expect("getter x should surface as kind=getter");
    let setter = hits
        .iter()
        .find(|h| h.symbol.kind == SymbolKind::Setter)
        .expect("setter x should surface as kind=setter");
    assert_eq!(getter.symbol.name, "x");
    assert_eq!(setter.symbol.name, "x");
}

#[test]
fn python_decorators_attach_to_symbol() {
    let (dir, cfg) = fresh_repo();
    let root = dir.path();
    fs::write(
        root.join("d.py"),
        b"@dataclass\n@total_ordering\nclass Point:\n    x: int\n    y: int\n\n@property\ndef name(self):\n    return self._name\n",
    )
    .unwrap();
    let mut store = Store::open(root, basemind::store::VIEW_WORKING).unwrap();
    scan(
        root,
        &mut store,
        &cfg,
        basemind::scanner::ScanSource::WorkingTree,
        basemind::scanner::EmbedMode::Inline,
        basemind::retrieval_wiring::backend(),
    )
    .unwrap();

    let hits = basemind::query::search_symbols(&store, "Point", None).unwrap();
    let point = hits
        .iter()
        .find(|h| h.symbol.kind == SymbolKind::Class)
        .expect("Point class should be present");
    assert!(
        point.symbol.decorators.contains(&"@dataclass".to_string()),
        "Point should carry @dataclass; got {:?}",
        point.symbol.decorators
    );
    assert!(
        point.symbol.decorators.contains(&"@total_ordering".to_string()),
        "Point should carry @total_ordering; got {:?}",
        point.symbol.decorators
    );

    let hits = basemind::query::search_symbols(&store, "name", None).unwrap();
    let name = hits
        .iter()
        .find(|h| h.symbol.kind == SymbolKind::Function)
        .expect("name function should be present");
    assert!(
        name.symbol.decorators.contains(&"@property".to_string()),
        "name should carry @property; got {:?}",
        name.symbol.decorators
    );
}

/// End-to-end check that xberg's `whatlang`-backed language detector is
/// wired through `DocConfig::to_xberg`. The fixture is a short French
/// paragraph; with `auto_detect = true` and the default 0.8 confidence floor,
/// `FileMapDoc.detected_languages` should carry the ISO 639-3 code `"fra"`.
/// (Xberg's `ExtractionResult.detected_languages` doc-comment mislabels
/// the codes as ISO 639-1, but the wrapper normalises every variant to its
/// three-letter ISO 639-3 form before populating the field.)
#[cfg(all(feature = "documents", feature = "intelligence"))]
#[test]
fn scan_detects_french_in_markdown_fixture() {
    use std::fs;

    use basemind::config::DocLanguageConfig;
    use basemind::extract::doc::{DocConfig, extract_doc};

    let dir = tempfile::tempdir().expect("tempdir");
    let dst = dir.path().join("sample.md");
    let src = std::path::Path::new("tests/fixtures/french_doc/sample.md");
    fs::copy(src, &dst).expect("copy french fixture");

    let cfg = DocConfig {
        embed: false,
        embedding_preset: None,
        language: DocLanguageConfig {
            auto_detect: true,
            ..DocLanguageConfig::default()
        },
        ..DocConfig::default()
    };

    let doc = extract_doc(&dst, Some("text/markdown"), &cfg).expect("extract french doc");
    assert!(
        doc.detected_languages.iter().any(|l| l == "fra"),
        "expected ISO 639-3 'fra' in detected_languages; got {:?}",
        doc.detected_languages
    );
}

/// YAKE keyword extraction runs entirely in-process — no model download — so
/// the test runs unconditionally. We assert at least one keyword surfaces from
/// a topical paragraph; we don't pin the exact string because YAKE's ranking
/// can shift slightly across versions, but presence is a stable lower bound.
#[cfg(all(feature = "documents", feature = "intelligence"))]
#[test]
fn extract_doc_surfaces_keywords_when_enabled() {
    use std::fs;
    use std::path::Path;

    use basemind::config::{KeywordAlgorithm, KeywordsConfig};
    use basemind::extract::doc::{DocConfig, extract_doc};

    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("article.txt");
    let body = "Climate change is reshaping global agriculture. Farmers in tropical regions \
                report shifting rainfall patterns and crop yields are declining year over year. \
                Climate adaptation strategies include drought-resistant seed varieties and \
                precision irrigation. Climate scientists warn that without aggressive emissions \
                reductions, food security will deteriorate further across vulnerable regions.";
    fs::write(&path, body).expect("write fixture");

    let cfg = DocConfig {
        embed: false,
        embedding_preset: None,
        keywords: KeywordsConfig {
            enabled: true,
            algorithm: KeywordAlgorithm::Yake,
            max_keywords: 10,
            ..KeywordsConfig::default()
        },
        ..DocConfig::default()
    };
    let doc = extract_doc(Path::new(&path), Some("text/plain"), &cfg).expect("extract");
    assert!(
        !doc.keywords.is_empty(),
        "YAKE should surface at least one keyword for topical text; got empty list"
    );
    assert!(
        doc.keywords.iter().all(|k| k.algorithm == "yake"),
        "every keyword should be tagged with the algorithm used to produce it"
    );
}

/// End-to-end keywords + NER assertion. NER (gline-rs ONNX) downloads ~250 MB
/// of weights on first run, so the test is `#[ignore]`-gated. Pre-warm with:
/// `cargo test --features documents-ner scan_extracts_keywords_and_entities -- --ignored`.
#[cfg(feature = "documents-ner")]
#[test]
#[ignore = "downloads gline-rs ONNX weights (~250MB) on first run; pre-warm explicitly"]
fn scan_extracts_keywords_and_entities() {
    use std::fs;
    use std::path::Path;

    use basemind::config::{KeywordAlgorithm, KeywordsConfig, NerBackend, NerConfig};
    use basemind::extract::doc::{DocConfig, extract_doc};

    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("press_release.txt");
    let body = "Microsoft Corporation announced a new partnership with the city of Paris \
                on Tuesday. Contact alice@example.com for media inquiries. The collaboration \
                will focus on artificial intelligence research and sustainable computing \
                infrastructure across Europe.";
    fs::write(&path, body).expect("write fixture");

    let cfg = DocConfig {
        embed: false,
        embedding_preset: None,
        keywords: KeywordsConfig {
            enabled: true,
            algorithm: KeywordAlgorithm::Yake,
            max_keywords: 10,
            ..KeywordsConfig::default()
        },
        ner: NerConfig {
            enabled: true,
            backend: NerBackend::Onnx,
            ..NerConfig::default()
        },
        ..DocConfig::default()
    };

    let doc = extract_doc(Path::new(&path), Some("text/plain"), &cfg).expect("extract");
    assert!(
        !doc.keywords.is_empty(),
        "keywords pipeline should produce at least one hit on the fixture"
    );
    assert!(
        !doc.entities.is_empty(),
        "NER pipeline should produce at least one entity on the fixture"
    );
    assert!(
        doc.entities
            .iter()
            .any(|e| matches!(e.category.as_str(), "person" | "organization" | "location" | "email")),
        "expected at least one standard-category entity; got {:?}",
        doc.entities.iter().map(|e| &e.category).collect::<Vec<_>>()
    );
}

#[test]
fn ts_multiline_generic_signature_is_collapsed() {
    let (dir, cfg) = fresh_repo();
    let root = dir.path();
    fs::write(
        root.join("g.ts"),
        b"function foo<\n  T extends Bar,\n  U extends Baz,\n>(x: T): U {\n  return x as unknown as U;\n}\n",
    )
    .unwrap();
    let mut store = Store::open(root, basemind::store::VIEW_WORKING).unwrap();
    scan(
        root,
        &mut store,
        &cfg,
        basemind::scanner::ScanSource::WorkingTree,
        basemind::scanner::EmbedMode::Inline,
        basemind::retrieval_wiring::backend(),
    )
    .unwrap();

    let hits = basemind::query::search_symbols(&store, "foo", None).unwrap();
    assert_eq!(hits.len(), 1);
    let sig = hits[0]
        .symbol
        .signature
        .as_deref()
        .expect("signature should be present");
    assert!(
        sig.contains("T extends Bar") && sig.contains("U extends Baz"),
        "signature lost generic params: {sig}"
    );
    assert!(
        !sig.contains('{') && !sig.contains('\n'),
        "signature should be collapsed and stop at brace: {sig}"
    );
}

#[test]
fn scan_paths_noop_batch_does_no_work() {
    let (dir, cfg) = fresh_repo();
    let root = dir.path();
    fs::create_dir_all(root.join(".git")).unwrap();
    fs::write(root.join(".gitignore"), b"build/\n").unwrap();
    fs::create_dir_all(root.join("build")).unwrap();
    fs::write(root.join("build/out.o"), b"\x00").unwrap();
    fs::create_dir_all(root.join("node_modules/pkg")).unwrap();
    fs::write(root.join("node_modules/pkg/index.js"), b"module.exports={}\n").unwrap();
    fs::create_dir_all(root.join("child/.basemind")).unwrap();
    fs::write(root.join("child/.basemind/index.msgpack"), b"\x00").unwrap();

    let mut store = Store::open(root, basemind::store::VIEW_WORKING).unwrap();
    fs::write(root.join("a.rs"), b"pub fn alpha() {}\n").unwrap();
    scan(
        root,
        &mut store,
        &cfg,
        basemind::scanner::ScanSource::WorkingTree,
        basemind::scanner::EmbedMode::Inline,
        basemind::retrieval_wiring::backend(),
    )
    .unwrap();

    let touched = vec![
        root.join("build/out.o"),
        root.join("node_modules/pkg/index.js"),
        root.join("child/.basemind/index.msgpack"),
    ];
    let mut observer = CollectObserver::new();
    let report = scan_paths_with_observer(
        root,
        &mut store,
        &cfg,
        &touched,
        basemind::scanner::EmbedMode::Inline,
        &ScanCancel::new(),
        &mut observer,
        basemind::retrieval_wiring::backend(),
    )
    .unwrap();
    assert_eq!(report.stats.updated, 0, "no indexable file changed");
    assert_eq!(report.stats.removed, 0, "nothing removed");
    assert_eq!(observer.results().len(), 0, "short-circuit: no per-file work recorded");
    assert!(store.lookup("build/out.o").is_none());
    assert!(store.lookup("node_modules/pkg/index.js").is_none());
    assert!(store.lookup("child/.basemind/index.msgpack").is_none());
}

#[test]
fn scan_paths_prunes_deleted_indexed_file() {
    let (dir, cfg) = fresh_repo();
    let root = dir.path();
    fs::write(root.join("a.rs"), b"pub fn alpha() {}\n").unwrap();

    let mut store = Store::open(root, basemind::store::VIEW_WORKING).unwrap();
    scan(
        root,
        &mut store,
        &cfg,
        basemind::scanner::ScanSource::WorkingTree,
        basemind::scanner::EmbedMode::Inline,
        basemind::retrieval_wiring::backend(),
    )
    .unwrap();
    assert!(store.lookup("a.rs").is_some());

    fs::remove_file(root.join("a.rs")).unwrap();
    let report = scan_paths(
        root,
        &mut store,
        &cfg,
        &[root.join("a.rs")],
        basemind::scanner::EmbedMode::Inline,
        basemind::retrieval_wiring::backend(),
    )
    .unwrap();
    assert_eq!(report.stats.removed, 1, "deleted indexed file pruned");
    assert_eq!(report.stats.updated, 0);
    assert!(store.lookup("a.rs").is_none());
}

/// Markdown is code-mapped only when the document tier is compiled out; with it, markdown is prose
/// and goes to the document tier (see `tests/non_code_routing.rs`).
#[cfg(not(feature = "documents"))]
#[test]
fn markdown_headings_and_obsidian_references_are_indexed() {
    let (dir, cfg) = fresh_repo();
    let root = dir.path();
    fs::write(
        root.join("note.md"),
        b"---\ntags: [project, wip]\n---\n# Title\n\n## Section A\n\nLink to [[Other Note]] and [[Other Note#H|alias]].\n\nAlso a [standard link](Other%20Note.md) and an #inline tag.\n\nEmbed ![[Diagram.png]]\n",
    )
    .unwrap();
    fs::write(root.join("Other Note.md"), b"# Other Note\n").unwrap();

    let mut store = Store::open(root, basemind::store::VIEW_WORKING).unwrap();
    let report = scan(
        root,
        &mut store,
        &cfg,
        basemind::scanner::ScanSource::WorkingTree,
        basemind::scanner::EmbedMode::Inline,
        basemind::retrieval_wiring::backend(),
    )
    .unwrap();
    assert_eq!(report.stats.updated, 2);

    let hits = basemind::query::search_symbols(&store, "Section A", Some(SymbolKind::Heading)).unwrap();
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0].path.as_str(), Some("note.md"));
    assert_eq!(hits[0].symbol.kind, SymbolKind::Heading);
    assert_eq!(
        basemind::query::search_symbols(&store, "Title", Some(SymbolKind::Heading))
            .unwrap()
            .len(),
        1
    );

    let entry = store.lookup("note.md").expect("note indexed");
    let l2 = store.read_l2_by_hex(&entry.hash_hex).unwrap().expect("l2 present");
    let callees: Vec<&str> = l2.calls.iter().map(|c| c.callee.as_str()).collect();
    assert_eq!(
        callees.iter().filter(|c| **c == "Other Note").count(),
        3,
        "both wikilink forms and the standard link resolve to the same note: {callees:?}"
    );
    assert!(callees.contains(&"Diagram.png"), "embed indexed: {callees:?}");
    for tag in ["#project", "#wip", "#inline"] {
        assert!(callees.contains(&tag), "tag {tag} indexed: {callees:?}");
    }
}

/// WS2: an unchanged document is skipped (not re-extracted / re-embedded) on rescan, its tracking
/// entry survives, and a deleted document is pruned from `doc_files`. Uses `embed = false` so the
/// test runs offline (no ONNX model download). SVG is chosen because it is xberg-extractable yet is
/// not a tree-sitter language (so it routes to the document tier, not the code tier).
#[cfg(all(feature = "documents", feature = "intelligence"))]
#[test]
fn documents_are_cached_unchanged_and_pruned() {
    let (dir, mut cfg) = fresh_repo();
    cfg.documents.embed = false;
    // `*.svg` is a default `[documents] exclude`; clearing the list opts the fixture back in.
    cfg.documents.exclude = Vec::new();
    let root = dir.path();
    let svg = br#"<svg xmlns="http://www.w3.org/2000/svg"><text>the quick brown fox jumps</text></svg>"#;

    fs::write(root.join("notes.svg"), svg).unwrap();

    let mut store = Store::open(root, basemind::store::VIEW_WORKING).unwrap();
    let report = scan(
        root,
        &mut store,
        &cfg,
        basemind::scanner::ScanSource::WorkingTree,
        basemind::scanner::EmbedMode::Inline,
        basemind::retrieval_wiring::backend(),
    )
    .unwrap();
    assert_eq!(report.stats.docs_indexed, 1, "doc extracted on first scan");
    assert!(store.lookup_doc("notes.svg").is_some(), "doc tracked in doc_files");
    drop(store);

    let mut store = Store::open(root, basemind::store::VIEW_WORKING).unwrap();
    let report = scan(
        root,
        &mut store,
        &cfg,
        basemind::scanner::ScanSource::WorkingTree,
        basemind::scanner::EmbedMode::Inline,
        basemind::retrieval_wiring::backend(),
    )
    .unwrap();
    assert_eq!(report.stats.docs_indexed, 0, "unchanged doc not re-indexed");
    assert!(report.stats.skipped_unchanged >= 1, "unchanged doc counted as skipped");
    assert!(
        store.lookup_doc("notes.svg").is_some(),
        "doc entry retained across rescan"
    );
    drop(store);

    fs::remove_file(root.join("notes.svg")).unwrap();
    let mut store = Store::open(root, basemind::store::VIEW_WORKING).unwrap();
    scan(
        root,
        &mut store,
        &cfg,
        basemind::scanner::ScanSource::WorkingTree,
        basemind::scanner::EmbedMode::Inline,
        basemind::retrieval_wiring::backend(),
    )
    .unwrap();
    assert!(
        store.lookup_doc("notes.svg").is_none(),
        "deleted doc pruned from doc_files"
    );
}

/// WS2: two byte-identical documents at different paths share one content-addressed blob (same
/// hash), so the copy reuses the cached extraction instead of recomputing it.
#[cfg(all(feature = "documents", feature = "intelligence"))]
#[test]
fn identical_documents_share_the_content_addressed_cache() {
    let (dir, mut cfg) = fresh_repo();
    cfg.documents.embed = false;
    // `*.svg` is a default `[documents] exclude`; clearing the list opts the fixture back in.
    cfg.documents.exclude = Vec::new();
    let root = dir.path();
    let body = br#"<svg xmlns="http://www.w3.org/2000/svg"><text>identical dedup content</text></svg>"#;

    fs::write(root.join("a.svg"), body).unwrap();
    let mut store = Store::open(root, basemind::store::VIEW_WORKING).unwrap();
    scan(
        root,
        &mut store,
        &cfg,
        basemind::scanner::ScanSource::WorkingTree,
        basemind::scanner::EmbedMode::Inline,
        basemind::retrieval_wiring::backend(),
    )
    .unwrap();
    let hash_a = store.lookup_doc("a.svg").expect("a.svg tracked").hash_hex.clone();
    drop(store);

    fs::write(root.join("b.svg"), body).unwrap();
    let mut store = Store::open(root, basemind::store::VIEW_WORKING).unwrap();
    scan(
        root,
        &mut store,
        &cfg,
        basemind::scanner::ScanSource::WorkingTree,
        basemind::scanner::EmbedMode::Inline,
        basemind::retrieval_wiring::backend(),
    )
    .unwrap();
    let hash_b = &store.lookup_doc("b.svg").expect("b.svg tracked").hash_hex;
    assert_eq!(
        &hash_a, hash_b,
        "identical docs share one content hash -> one blob, cache reused"
    );
}

/// WS6: the mtime+size fast-path must NOT skip a real change even when the edit keeps the byte size
/// identical (`alpha` → `gamma`). Nanosecond mtime resolution makes this safe: the rewrite advances
/// the mtime, so the fast-path falls through to the content hash and re-extracts.
#[test]
fn same_size_content_change_is_reextracted() {
    let (dir, cfg) = fresh_repo();
    let root = dir.path();
    fs::write(root.join("a.rs"), b"pub fn alpha() {}\n").unwrap();
    {
        let mut store = Store::open(root, basemind::store::VIEW_WORKING).unwrap();
        scan(
            root,
            &mut store,
            &cfg,
            basemind::scanner::ScanSource::WorkingTree,
            basemind::scanner::EmbedMode::Inline,
            basemind::retrieval_wiring::backend(),
        )
        .unwrap();
    }
    fs::write(root.join("a.rs"), b"pub fn gamma() {}\n").unwrap();
    let mut store = Store::open(root, basemind::store::VIEW_WORKING).unwrap();
    let report = scan(
        root,
        &mut store,
        &cfg,
        basemind::scanner::ScanSource::WorkingTree,
        basemind::scanner::EmbedMode::Inline,
        basemind::retrieval_wiring::backend(),
    )
    .unwrap();
    assert_eq!(
        report.stats.updated, 1,
        "same-size content change re-extracted, not skipped"
    );
    assert_eq!(report.stats.skipped_unchanged, 0);
    let hits = basemind::query::search_symbols(&store, "gamma", None).unwrap();
    assert_eq!(hits.len(), 1, "the new symbol is indexed");
}

/// A `Deferred` scan must produce a queryable code-map + BM25 keyword lane, but write NO semantic
/// vectors: serve boot uses it for a fast first pass, then fills embeddings in a background `Inline`
/// pass. `code_search.embed` is left at its default (`true`) so this proves `Deferred` overrides it.
/// Runs fully offline — no embedding means no model download.
#[cfg(feature = "code-search")]
#[test]
fn deferred_embed_mode_indexes_symbols_and_keyword_lane_but_writes_no_vectors() {
    use basemind::scanner::EmbedMode;

    let (dir, cfg) = fresh_repo();
    assert!(cfg.code_search.enabled, "fixture must chunk source");
    let root = dir.path();
    fs::write(
        root.join("lib.rs"),
        b"/// Parse a configuration file's text into a typed value.\n\
          pub fn parse_config(text: &str) -> u32 { text.len() as u32 }\n",
    )
    .unwrap();

    let mut store = Store::open(root, basemind::store::VIEW_WORKING).unwrap();
    let report = scan(
        root,
        &mut store,
        &cfg,
        basemind::scanner::ScanSource::WorkingTree,
        EmbedMode::Deferred,
        basemind::retrieval_wiring::backend(),
    )
    .unwrap();
    assert_eq!(report.stats.updated, 1);

    let hits = basemind::query::search_symbols(&store, "parse_config", None).unwrap();
    assert_eq!(hits.len(), 1, "deferred scan must still index symbols");

    let db = store.index_db.as_ref().expect("index db present");
    let keyword = basemind::search::bm25::bm25_search(&db.view(), "parse", 10);
    assert!(!keyword.is_empty(), "deferred scan must populate the BM25 keyword lane");

    // A build without the in-core store creates no `code-lance/` directory either; the lane it
    // would name is not linked, so the assertion is the in-core build's.
    #[cfg(feature = "intelligence")]
    assert!(
        !store.code_stores_exist(),
        "deferred scan must not write LanceDB vector rows"
    );
}

/// A cancelled full scan must return early with `cancelled == true` and — the landmine the early
/// return exists to defuse — must NOT run the stale purge: on a partial pass, every candidate the
/// cancellation skipped is absent from the outcomes, and the purge would treat all of them as
/// deleted and wipe their index entries.
#[test]
fn cancelled_scan_returns_partial_report_and_purges_nothing() {
    let (dir, cfg) = fresh_repo();
    let root = dir.path();
    for i in 0..10 {
        fs::write(
            root.join(format!("m{i}.rs")),
            format!("pub fn cancel_fixture_{i}() -> u32 {{ {i} }}\n"),
        )
        .unwrap();
    }

    let mut store = Store::open(root, basemind::store::VIEW_WORKING).unwrap();
    let full = scan(
        root,
        &mut store,
        &cfg,
        basemind::scanner::ScanSource::WorkingTree,
        basemind::scanner::EmbedMode::Inline,
        basemind::retrieval_wiring::backend(),
    )
    .unwrap();
    assert_eq!(full.stats.updated, 10, "baseline pass indexes every fixture file");
    assert!(!full.cancelled, "an untripped token never marks a report cancelled");

    let cancel = ScanCancel::new();
    cancel.cancel();
    let partial = scan_with_cancel(
        root,
        &mut store,
        &cfg,
        basemind::scanner::ScanSource::WorkingTree,
        basemind::scanner::EmbedMode::Inline,
        &cancel,
        basemind::retrieval_wiring::backend(),
    )
    .unwrap();
    assert!(partial.cancelled, "a tripped token must mark the report cancelled");
    assert_eq!(
        partial.stats.removed, 0,
        "a cancelled pass must not purge unscanned files as stale"
    );
    for i in 0..10 {
        assert!(
            store.lookup(format!("m{i}.rs")).is_some(),
            "m{i}.rs must survive the cancelled pass in the store"
        );
    }

    let followup = scan(
        root,
        &mut store,
        &cfg,
        basemind::scanner::ScanSource::WorkingTree,
        basemind::scanner::EmbedMode::Inline,
        basemind::retrieval_wiring::backend(),
    )
    .unwrap();
    assert!(!followup.cancelled);
    assert_eq!(followup.stats.removed, 0, "nothing was purged by the cancelled pass");
    assert_eq!(
        followup.stats.skipped_unchanged, 10,
        "every file is still indexed and unchanged after the cancelled pass"
    );
}

/// A token tripped before the scan starts skips every candidate at the per-file check: the report
/// carries zero per-file results, proving the fold does no extraction work once cancelled.
#[test]
fn cancel_flag_pretripped_skips_all_candidates_fast() {
    let (dir, cfg) = fresh_repo();
    let root = dir.path();
    for i in 0..10 {
        fs::write(
            root.join(format!("m{i}.rs")),
            format!("pub fn pretripped_fixture_{i}() -> u32 {{ {i} }}\n"),
        )
        .unwrap();
    }

    let cancel = ScanCancel::new();
    cancel.cancel();
    let mut store = Store::open(root, basemind::store::VIEW_WORKING).unwrap();
    let mut observer = CollectObserver::new();
    let report = scan_with_observer(
        root,
        &mut store,
        &cfg,
        basemind::scanner::ScanSource::WorkingTree,
        basemind::scanner::EmbedMode::Inline,
        &cancel,
        &mut observer,
        basemind::retrieval_wiring::backend(),
    )
    .unwrap();
    assert!(report.cancelled);
    assert!(
        observer.results().is_empty(),
        "a pre-tripped token must skip every candidate, got {} results",
        observer.results().len()
    );
    assert_eq!(report.stats.scanned, 0);
}
