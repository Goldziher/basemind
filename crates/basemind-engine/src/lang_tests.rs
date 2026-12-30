use super::*;

use crate::scanner::ScanCancel;

#[test]
fn detect_known_extensions() {
    assert_eq!(detect(Path::new("foo.rs")), Some("rust"));
    assert_eq!(detect(Path::new("foo.py")), Some("python"));
    assert_eq!(detect(Path::new("foo.go")), Some("go"));
}

#[test]
fn detect_resolves_well_known_file_names_in_any_directory() {
    for (path, expected) in [
        ("Dockerfile", "dockerfile"),
        ("svc/Dockerfile", "dockerfile"),
        ("svc/Dockerfile.base", "dockerfile"),
        ("svc/dockerfile.dev", "dockerfile"),
        ("svc/api.Dockerfile", "dockerfile"),
        ("svc/Containerfile", "dockerfile"),
        ("svc/Containerfile.prod", "dockerfile"),
        ("svc/Makefile", "make"),
        ("svc/GNUmakefile", "make"),
        ("ci/Jenkinsfile", "groovy"),
        ("ci/Jenkinsfile.release", "groovy"),
        ("lib/CMakeLists.txt", "cmake"),
        ("Gemfile", "ruby"),
        ("a/Rakefile", "ruby"),
        ("a/Vagrantfile", "ruby"),
        ("pkg/BUILD", "starlark"),
        ("pkg/BUILD.bazel", "starlark"),
        ("WORKSPACE", "starlark"),
        ("MODULE.bazel", "starlark"),
    ] {
        assert_eq!(detect(Path::new(path)), Some(expected), "{path}");
    }
}

#[test]
fn detect_leaves_look_alike_names_unclaimed() {
    for path in [
        "svc/Dockerfiles",
        "svc/mydockerfile",
        "svc/notes.txt.bak",
        "svc/Buildfile",
    ] {
        assert_eq!(detect(Path::new(path)), None, "{path}");
    }
}

#[test]
fn detect_dynamic_extension_resolves() {
    assert_eq!(detect(Path::new("foo.cpp")), Some("cpp"));
}

#[test]
fn extract_section_basic() {
    let src = ";; section: a\n(foo)\n;; section: b\n(bar)\n";
    assert_eq!(extract_section(src, "a").unwrap().trim(), "(foo)");
    assert_eq!(extract_section(src, "b").unwrap().trim(), "(bar)");
    assert_eq!(extract_section(src, "c"), None);
}

#[test]
fn has_override_for_each_supported() {
    for &name in OVERRIDE_LANGUAGES.iter().chain(LAZY_OVERRIDE_LANGUAGES) {
        assert!(has_override(name), "missing override source for {name}");
    }
}

#[test]
fn intern_known_overrides_returns_static() {
    let owned = "rust".to_string();
    let id = intern(&owned).expect("rust must intern");
    assert_eq!(id, "rust");
    let again = intern("rust").expect("rust must intern");
    assert!(std::ptr::eq(id, again));
}

#[test]
fn intern_unknown_returns_none() {
    assert!(intern("this-is-not-a-real-grammar-name").is_none());
}

#[test]
fn try_get_query_returns_none_for_unsupported_lang() {
    let res = try_get_query("json", QueryKind::Symbols).expect("query lookup must not error");
    assert!(res.is_none());
}

#[test]
fn adapt_tslp_tags_emits_two_sections() {
    let src = "(function_item name: (identifier) @name) @definition.function\n\
               (call_expression function: (identifier) @name) @reference.call\n";
    let out = adapt_tslp_tags(src);
    assert!(out.contains(";; section: symbols"));
    assert!(out.contains(";; section: calls"));
    assert!(out.contains("@symbol.function"));
    assert!(out.contains("@symbol.name"));
    assert!(out.contains("@call.range"));
    assert!(out.contains("@call.callee"));
}

#[test]
fn adapt_tslp_tags_routes_reference_implementation() {
    let src = "(impl_item trait: (type_identifier) @name) @reference.implementation\n\
               (call_expression function: (identifier) @name) @reference.call\n";
    let out = adapt_tslp_tags(src);
    assert!(out.contains(";; section: implementations"));
    assert!(out.contains("@impl.trait_name"));
    assert!(out.contains("@impl.range"));
    assert!(out.contains("@call.range"));
    assert!(out.contains("@call.callee"));
    assert!(!out.contains("@reference.implementation"));
    assert!(!out.contains("@reference.call"));
}

#[test]
fn adapt_tslp_tags_drops_reference_class() {
    let src = "(object_creation_expression type: (identifier) @name) @reference.class\n\
               (call_expression function: (identifier) @name) @reference.call\n";
    let out = adapt_tslp_tags(src);
    assert!(!out.contains("@reference.class"));
    assert!(out.contains("@call.range"));
    assert!(out.contains("@call.callee"));
}

#[test]
fn adapt_tslp_tags_handles_multiline_patterns() {
    let src = "(struct_item\n    name: (type_identifier) @name) @definition.class\n";
    let out = adapt_tslp_tags(src);
    assert!(out.contains("@symbol.class"));
    assert!(out.contains("@symbol.name"));
}

#[test]
fn adapt_tslp_tags_real_rust_compiles() {
    let raw = tree_sitter_language_pack::get_tags_query("rust").expect("rust ships tags.scm");
    let adapted = adapt_tslp_tags(raw);
    let sym = extract_section(&adapted, "symbols").expect("symbols section");
    let calls = extract_section(&adapted, "calls").expect("calls section");
    let impls = extract_section(&adapted, "implementations").expect("implementations section");
    let ts_lang = language("rust").expect("rust language resolves");
    Query::new(&ts_lang, &sym).expect("adapted symbols query compiles");
    Query::new(&ts_lang, &calls).expect("adapted calls query compiles");
    Query::new(&ts_lang, &impls).expect("adapted implementations query compiles");
}

#[test]
fn a_timed_out_parse_does_not_leak_into_the_next_parse() {
    let big: String = (0..20_000).map(|i| format!("fn f{i}() {{ let x = {i}; }}\n")).collect();
    let small = b"struct Small;\n";
    let fresh = with_parser("rust", |p| match parse_timed(p, small, Duration::from_secs(30)) {
        ParseOutcome::Ok(t) => t.root_node().to_sexp(),
        other => panic!("fresh parse failed: {other:?}"),
    })
    .unwrap();
    let after = with_parser("rust", |p| {
        assert!(matches!(
            parse_timed(p, big.as_bytes(), Duration::ZERO),
            ParseOutcome::TimedOut
        ));
        match parse_timed(p, small, Duration::from_secs(30)) {
            ParseOutcome::Ok(t) => (t.root_node().to_sexp(), t.root_node().end_byte()),
            other => panic!("parse after a timeout failed: {other:?}"),
        }
    })
    .unwrap();
    assert_eq!(after, (fresh, small.len()), "the abandoned parse must not be resumed");
}

struct CancellationWitness {
    cancel: ScanCancel,
    source_len: usize,
    interior_byte: Option<usize>,
}

thread_local! {
    static CANCELLATION_WITNESS: RefCell<Option<CancellationWitness>> = const { RefCell::new(None) };
}

pub(crate) fn install_cancellation_witness(cancel: ScanCancel, source_len: usize) {
    CANCELLATION_WITNESS.set(Some(CancellationWitness {
        cancel,
        source_len,
        interior_byte: None,
    }));
}

pub(crate) fn take_cancellation_witness() -> Option<usize> {
    CANCELLATION_WITNESS.take().and_then(|witness| witness.interior_byte)
}

pub(super) fn observe_parse_progress(state: &tree_sitter::ParseState) {
    CANCELLATION_WITNESS.with_borrow_mut(|witness| {
        let Some(witness) = witness else { return };
        let byte = state.current_byte_offset();
        if witness.interior_byte.is_none() && (1..witness.source_len).contains(&byte) {
            witness.interior_byte = Some(byte);
            witness.cancel.cancel();
        }
    });
}

#[test]
fn a_parse_stops_at_observed_progress_when_cancelled() {
    let source: String = (0..20_000).map(|i| format!("fn f{i}() {{ let x = {i}; }}\n")).collect();
    let next = b"struct Small;\n";
    let timeout = Duration::from_secs(30);
    let cancel = ScanCancel::new();
    let control = CallControl::new().with_cancel(cancel.clone());

    with_parser("rust", |parser| {
        let ParseOutcome::Ok(before) = parse_timed(parser, next, timeout) else {
            panic!("the control file must parse");
        };
        install_cancellation_witness(cancel.clone(), source.len());
        let interrupted = parse_bounded(parser, source.as_bytes(), timeout, Some(&control));
        let byte = take_cancellation_witness().expect("the parser reached an interior byte");
        assert!((1..source.len()).contains(&byte));
        assert!(cancel.is_cancelled());
        assert!(
            matches!(interrupted, ControlFlow::Break(())),
            "the parser must stop at cancellation byte {byte}: {interrupted:?}"
        );

        let ParseOutcome::Ok(after) = parse_timed(parser, next, timeout) else {
            panic!("the pooled parser must accept a fresh file after cancellation");
        };
        assert!(!after.root_node().has_error());
        assert_eq!(after.root_node().end_byte(), next.len());
        assert_eq!(after.root_node().to_sexp(), before.root_node().to_sexp());
    })
    .expect("rust grammar loads");
}

#[test]
fn implementations_query_compiles_for_all_override_languages() {
    let langs_with_impls = &["rust", "python", "typescript", "tsx", "javascript"];
    for &lang in langs_with_impls {
        let q = try_get_query(lang, QueryKind::Implementations)
            .unwrap_or_else(|e| panic!("{lang} implementations query compile error: {e}"));
        assert!(
            q.is_some(),
            "{lang} implementations section must exist in override .scm"
        );
        let q = q.unwrap();
        let names = q.capture_names();
        assert!(
            names.contains(&"impl.trait_name"),
            "{lang} implementations query must capture @impl.trait_name; captures: {names:?}"
        );
        assert!(
            names.contains(&"impl.implementor"),
            "{lang} implementations query must capture @impl.implementor; captures: {names:?}"
        );
    }
}

#[test]
fn a_haskell_source_file_has_a_language_so_hiedb_edges_are_not_dropped() {
    assert_eq!(detect(Path::new("src/Main.hs")), Some("haskell"));
    assert_eq!(detect(Path::new("app/Lib/Types.hs")), Some("haskell"));
}
