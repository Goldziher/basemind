use super::*;

/// True when `lang`'s grammar cannot be loaded, reported through [`crate::testing::unavailable`],
/// which fails the test unless the environment allows a missing grammar.
pub(super) fn grammar_unavailable(lang: LangId) -> bool {
    let _ = crate::lang::ensure_grammars();
    if crate::lang::language(lang).is_ok() {
        return false;
    }
    crate::testing::unavailable(
        "BASEMIND_TEST_ALLOW_NO_GRAMMAR",
        &format!("the {lang} grammar is unavailable"),
    );
    true
}

/// Resolve `src` with the grammar present: a `None` is an engine or resolution failure, not a
/// missing precondition, so it fails the test.
fn resolved(lang: LangId, src: &str) -> FileResolvedRefs {
    resolve_stackgraph(lang, src.as_bytes())
        .unwrap_or_else(|| panic!("{lang} stack-graph resolution returned None for {src:?}"))
}

#[test]
fn crlf_tsg_source_is_adapted_like_lf() {
    let lf = "a\n  (except_group_clause)\nb\n(except_group_clause) {}\nc\n";
    let crlf = lf.replace('\n', "\r\n");
    assert_eq!(normalize_newlines(&crlf), lf);
    assert_eq!(adapt_python_tsg(&normalize_newlines(&crlf)), "a\nb\nc\n");
    assert_eq!(normalize_newlines("x\ny\n"), "x\ny\n");
}

#[test]
fn typed_splat_parameter_does_not_abort_resolution() {
    if grammar_unavailable("python") {
        return;
    }
    let src = "from m import f\n\n\ndef g(a: str, **kw: str) -> None:\n    return f(a)\n";
    let refs = resolved("python", src);
    let import_binding = src.find("from m import f").unwrap() as u32 + "from m import ".len() as u32;
    let use_site = src.find("return f(a)").unwrap() as u32 + "return ".len() as u32;
    assert_eq!(
        refs.intra.iter().find(|e| e.use_start == use_site).map(|e| e.def_start),
        Some(import_binding),
        "imported `f` must resolve even when the function has a typed **kwargs param; edges: {:?}",
        refs.intra
    );
}

/// Assert `f` (imported at `from m import f`) resolves to its import binding when used at the
/// `use_marker` site — i.e. the surrounding construct did not abort the whole-file build. These
/// lock the grammar-drift / upstream-rule fixes found by sweeping real Python (grantflow).
fn assert_import_resolves(src: &str, use_marker: &str) {
    let refs = resolved("python", src);
    let import_binding = src.find("from m import f").expect("import present") as u32 + "from m import ".len() as u32;
    let use_site = src.find(use_marker).expect("use present") as u32 + (use_marker.len() - 3) as u32;
    assert_eq!(
        refs.intra.iter().find(|e| e.use_start == use_site).map(|e| e.def_start),
        Some(import_binding),
        "imported `f` must resolve (construct must not abort the build); edges: {:?}",
        refs.intra
    );
}

#[test]
fn class_keyword_base_does_not_abort_resolution() {
    if grammar_unavailable("python") {
        return;
    }
    assert_import_resolves(
        "from m import f\n\n\nclass Cfg(dict, total=False):\n    pass\n\n\ndef g():\n    return f()\n",
        "return f()",
    );
}

#[test]
fn parameterless_lambda_does_not_abort_resolution() {
    if grammar_unavailable("python") {
        return;
    }
    assert_import_resolves(
        "from m import f\n\n\nnoop = lambda: 0\n\n\ndef g():\n    return f()\n",
        "return f()",
    );
}

#[test]
fn chained_assignment_does_not_abort_resolution() {
    if grammar_unavailable("python") {
        return;
    }
    assert_import_resolves(
        "from m import f\n\n\ndef g():\n    a = b = f()\n    return a\n",
        "b = f()",
    );
}

#[test]
fn yield_value_assignment_does_not_abort_resolution() {
    if grammar_unavailable("python") {
        return;
    }
    assert_import_resolves(
        "from m import f\n\n\ndef g():\n    received = yield 1\n    return f()\n",
        "return f()",
    );
}

#[test]
fn decorated_class_does_not_abort_resolution() {
    if grammar_unavailable("python") {
        return;
    }
    for src in [
        "from m import f\n\n\n@dec\nclass C:\n    pass\n\n\ndef g():\n    return f()\n",
        "from m import f\n\n\nclass O:\n    @dec\n    class C:\n        pass\n\n\ndef g():\n    return f()\n",
        "from m import f\n\n\ndef h():\n    @dec\n    class C:\n        pass\n\n\ndef g():\n    return f()\n",
    ] {
        assert_import_resolves(src, "return f()");
    }
}

#[test]
fn comprehension_as_iterable_does_not_abort_resolution() {
    if grammar_unavailable("python") {
        return;
    }
    for src in [
        "from m import f\n\n\ndef g(z):\n    for x in [y for y in z]:\n        pass\n    return f()\n",
        "from m import f\n\n\ndef g(z):\n    for x in (y for y in z):\n        pass\n    return f()\n",
        "from m import f\n\n\ndef g(z):\n    v = [x for x in [y for y in z]]\n    return f()\n",
        "from m import f\n\n\ndef g(z):\n    v = {x for x in {y for y in z}}\n    return f()\n",
    ] {
        assert_import_resolves(src, "return f()");
    }
}

/// Find the intra edge whose use starts at `use_start`; panics if absent.
fn edge_for_use(refs: &FileResolvedRefs, use_start: u32) -> &ResolvedEdge {
    refs.intra
        .iter()
        .find(|e| e.use_start == use_start)
        .unwrap_or_else(|| panic!("no intra edge for use at byte {use_start}; edges: {:?}", refs.intra))
}

#[test]
fn python_local_shadows_module_and_import() {
    if grammar_unavailable("python") {
        return;
    }
    let src = "from m import x\nX_MODULE = 1\ndef f():\n    x = 2\n    return x\n";
    let refs = resolved("python", src);
    let local_def = src.find("    x = 2").unwrap() as u32 + 4;
    let return_use = src.rfind("return x").unwrap() as u32 + "return ".len() as u32;
    let edge = edge_for_use(&refs, return_use);
    assert_eq!(
        edge.def_start, local_def,
        "the `return x` use must resolve to the local `x = 2` def, not the module/import x"
    );
    assert!(
        edge.use_end > edge.use_start && edge.def_end > edge.def_start,
        "spans non-empty"
    );
    assert_eq!(edge.def_end - edge.def_start, 1, "`x` def is one byte wide");
}

#[test]
fn python_per_function_params_are_distinct() {
    if grammar_unavailable("python") {
        return;
    }
    let src = "def first(x):\n    return x\ndef second(x):\n    return x * 2\n";
    let refs = resolved("python", src);
    let first_param = src.find("first(x)").unwrap() as u32 + "first(".len() as u32;
    let second_param = src.find("second(x)").unwrap() as u32 + "second(".len() as u32;
    let first_use = src.find("return x\n").unwrap() as u32 + "return ".len() as u32;
    let second_use = src.find("return x * 2").unwrap() as u32 + "return ".len() as u32;

    assert_eq!(
        edge_for_use(&refs, first_use).def_start,
        first_param,
        "first fn's `x` use resolves to first fn's param"
    );
    assert_eq!(
        edge_for_use(&refs, second_use).def_start,
        second_param,
        "second fn's `x` use resolves to second fn's param (distinct from first)"
    );
}

#[test]
fn python_comprehension_var_shadows_outer() {
    if grammar_unavailable("python") {
        return;
    }
    let src = "def g():\n    x = \"outer\"\n    values = [x for x in range(3)]\n    return x\n";
    let refs = resolved("python", src);
    let outer_def = src.find("    x = \"outer\"").unwrap() as u32 + 4;
    let comp_binding = src.find("for x in").unwrap() as u32 + "for ".len() as u32;
    let comp_use = src.find("[x for").unwrap() as u32 + 1;
    let comp_edge = edge_for_use(&refs, comp_use);
    assert_eq!(
        comp_edge.def_start, comp_binding,
        "comprehension element `x` must bind to the comprehension var, not outer `x` at {outer_def}"
    );
}

#[test]
fn java_field_vs_local_resolve_correctly() {
    if grammar_unavailable("java") {
        return;
    }
    let src = "class C {\n    private int value = 1;\n    public int m() {\n        int value = 2;\n        return value;\n    }\n}\n";
    let refs = resolved("java", src);
    let local_def = src.find("int value = 2").unwrap() as u32 + "int ".len() as u32;
    let return_use = src.find("return value;").unwrap() as u32 + "return ".len() as u32;
    let edge = edge_for_use(&refs, return_use);
    assert_eq!(
        edge.def_start, local_def,
        "`return value` inside m() must resolve to the local `value`, not the field"
    );
}

#[test]
fn java_imported_class_not_conflated_with_local_method() {
    if grammar_unavailable("java") {
        return;
    }
    let src = "import a.b.Foo;\nclass C {\n    String greet() { return \"local\"; }\n    String use() {\n        String s = Foo.greet();\n        return s;\n    }\n}\n";
    let refs = resolved("java", src);
    let local_s_def = src.find("String s =").unwrap() as u32 + "String ".len() as u32;
    let return_use = src.find("return s;").unwrap() as u32 + "return ".len() as u32;
    assert_eq!(
        edge_for_use(&refs, return_use).def_start,
        local_s_def,
        "the file resolved: `return s` binds to the local `s`"
    );
    let local_greet_def = src.find("String greet()").unwrap() as u32 + "String ".len() as u32;
    let foo_greet_use = src.find("Foo.greet()").unwrap() as u32 + "Foo.".len() as u32;
    if let Some(edge) = refs.intra.iter().find(|e| e.use_start == foo_greet_use) {
        assert_ne!(
            edge.def_start, local_greet_def,
            "`Foo.greet()` must not conflate with the local `greet` method"
        );
    }
}

#[test]
fn a_clock_cancel_at_the_step_boundary_is_a_timeout_not_a_node_cap() {
    use std::sync::atomic::Ordering::Relaxed;
    let deadline = Deadline::start(std::time::Duration::ZERO);
    std::thread::sleep(std::time::Duration::from_millis(2));
    deadline.steps.store(MAX_STEPS, Relaxed);
    assert!(tree_sitter_stack_graphs::CancellationFlag::check(&deadline, "executing statement").is_err());
    assert_eq!(deadline.failure(String::new()).reason, DegradedReason::Timeout);

    let deadline = Deadline::start(std::time::Duration::ZERO);
    std::thread::sleep(std::time::Duration::from_millis(2));
    deadline.phases.store(MAX_STITCH_PHASES, Relaxed);
    assert!(stack_graphs::CancellationFlag::check(&deadline, STITCH_PHASE_CHECK).is_err());
    assert_eq!(deadline.failure(String::new()).reason, DegradedReason::Timeout);
}

#[test]
fn a_spent_step_count_is_a_node_cap_even_with_the_clock_spent() {
    use std::sync::atomic::Ordering::Relaxed;
    let deadline = Deadline::start(std::time::Duration::ZERO);
    std::thread::sleep(std::time::Duration::from_millis(2));
    deadline.steps.store(MAX_STEPS + 1, Relaxed);
    assert!(tree_sitter_stack_graphs::CancellationFlag::check(&deadline, "executing statement").is_err());
    assert_eq!(deadline.failure(String::new()).reason, DegradedReason::NodeCap);
}

#[test]
fn stitch_polls_are_counted_apart_from_builder_steps() {
    let deadline = Deadline::start(std::time::Duration::from_secs(3600));
    for _ in 0..MAX_STITCH_PHASES {
        assert!(
            stack_graphs::CancellationFlag::check(&deadline, STITCH_PHASE_CHECK).is_ok(),
            "phases within the budget must not cancel"
        );
    }
    assert_eq!(
        deadline.steps.load(std::sync::atomic::Ordering::Relaxed),
        0,
        "stitcher polls must not spend the graph-builder step budget"
    );
    assert!(
        tree_sitter_stack_graphs::CancellationFlag::check(&deadline, "executing statement").is_ok(),
        "the builder budget is untouched by stitching"
    );
    let mut cancelled = false;
    for _ in 0..8 {
        cancelled |= stack_graphs::CancellationFlag::check(&deadline, STITCH_PHASE_CHECK).is_err();
    }
    assert!(cancelled, "polling past MAX_STITCH_PHASES must cancel");
}

#[test]
fn stitcher_phases_are_work_bounded() {
    assert_eq!(stitcher_config().max_work_per_phase(), STITCH_PHASE_WORK);
    assert!(
        STITCH_PHASE_WORK.saturating_mul(MAX_STITCH_PHASES) < 4_000_000,
        "the per-file extension budget is the memory bound; keep it in the low millions"
    );
}

/// Enough references that the stitcher needs many bounded phases: the edges must still all be
/// found, because bounding a phase defers work and never drops it.
#[test]
fn many_references_still_resolve_across_bounded_phases() {
    if grammar_unavailable("python") {
        return;
    }
    let mut src = String::new();
    for i in 0..120 {
        src.push_str(&format!("def f{i}(a):\n    return a\n\n"));
    }
    src.push_str("def main():\n");
    for i in 0..120 {
        src.push_str(&format!("    v{i} = f{i}({i})\n"));
    }
    let refs = resolved("python", &src);
    for i in 0..120 {
        let def = src.find(&format!("def f{i}(")).unwrap() as u32 + "def ".len() as u32;
        let call = src.find(&format!("= f{i}(")).unwrap() as u32 + "= ".len() as u32;
        let edge = refs
            .intra
            .iter()
            .find(|e| e.use_start == call)
            .unwrap_or_else(|| panic!("the call to f{i} must resolve"));
        assert_eq!(edge.def_start, def, "f{i} must resolve to its own definition");
    }
}

/// The resolve pass reaches its first Java files on every worker at once: one `.tsg` compile,
/// one engine and one import / export query per language, shared, none leaked.
#[test]
fn concurrent_first_use_builds_one_engine_per_language() {
    if grammar_unavailable("java") {
        return;
    }
    const THREADS: usize = 8;
    let barrier = std::sync::Barrier::new(THREADS);
    type Built = (
        Option<Arc<LangEngine>>,
        Option<Arc<tree_sitter::Query>>,
        Option<Arc<tree_sitter::Query>>,
    );
    let built: Vec<Built> = std::thread::scope(|scope| {
        let handles: Vec<_> = (0..THREADS)
            .map(|_| {
                scope.spawn(|| {
                    barrier.wait();
                    (engine("java"), import_query("java"), export_query("java"))
                })
            })
            .collect();
        handles.into_iter().map(|h| h.join().expect("worker")).collect()
    });
    fn same<T>(a: &Option<Arc<T>>, b: &Option<Arc<T>>) -> bool {
        match (a, b) {
            (Some(a), Some(b)) => Arc::ptr_eq(a, b),
            (None, None) => true,
            _ => false,
        }
    }
    let (engine0, import0, export0) = &built[0];
    assert!(engine0.is_some() && import0.is_some() && export0.is_some());
    for (engine, import, export) in &built {
        assert!(same(engine, engine0) && same(import, import0) && same(export, export0));
    }
}

#[test]
fn java_for_lambda_and_constructor_calls_resolve() {
    if grammar_unavailable("java") {
        return;
    }
    let src = "class C {\n  int f(java.util.List<Integer> xs) {\n    int t = 0;\n    for (int i = 0; i < 3; i++) { t += i; }\n    Runnable r = () -> { t2(); };\n    Object o = new C(t, 1);\n    xs.forEach(x -> x + 1);\n    return t;\n  }\n  void t2() {}\n}\n";
    let refs = resolved("java", src);
    let use_t = src.rfind("return t;").unwrap() as u32 + "return ".len() as u32;
    let def_t = src.find("int t = 0").unwrap() as u32 + "int ".len() as u32;
    assert_eq!(edge_for_use(&refs, use_t).def_start, def_t);
}

#[test]
fn java_static_method_is_reached_through_its_class() {
    if grammar_unavailable("java") {
        return;
    }
    let src = "class C {\n  public static int s() { return 1; }\n  int i() { return 2; }\n  int u() { return C.s() + C.s(); }\n  int w(Object o) {\n    switch (o) { case String t -> { return 1; } default -> { return 0; } }\n  }\n}\n";
    let refs = resolved("java", src);
    let def_s = src.find("s() {").unwrap() as u32;
    let use_s = src.find("C.s()").unwrap() as u32 + "C.".len() as u32;
    assert_eq!(
        edge_for_use(&refs, use_s).def_start,
        def_s,
        "C.s() reaches the static method"
    );
}

/// One small source per language with a ruleset, each holding a reference that binds in-file.
const RULESET_PROBES: &[(&str, &str)] = &[
    ("python", "x = 1\nprint(x)\n"),
    ("java", "class C {\n  int f;\n  int g() { return f; }\n}\n"),
    ("bash", "foo() { :; }\nfoo\n"),
    ("csharp", "class C {\n  int f;\n  int G() { return f; }\n}\n"),
    ("hcl", "variable \"a\" {}\noutput \"o\" {\n  value = var.a\n}\n"),
    ("terraform", "variable \"a\" {}\noutput \"o\" {\n  value = var.a\n}\n"),
    ("go", "package p\n\nfunc f() {}\n\nfunc g() { f() }\n"),
    ("rust", "fn f() {}\n\nfn g() {\n    f();\n}\n"),
    ("c", "int f(void) { return 1; }\nint g(void) { return f(); }\n"),
    ("cpp", "int f() { return 1; }\nint g() { return f(); }\n"),
    ("starlark", "def f():\n    pass\n\nf()\n"),
    ("proto", "message A {}\nmessage B {\n  A a = 1;\n}\n"),
    ("kotlin", "fun f() {}\nfun g() { f() }\n"),
];

#[test]
fn every_ruleset_compiles_and_resolves_without_falling_back() {
    for (lang, src) in RULESET_PROBES {
        if grammar_unavailable(lang) {
            continue;
        }
        assert!(has_tsg_ruleset(lang), "{lang} has no ruleset registered");
        if let Err(error) = StackGraphLanguage::from_str(
            crate::lang::language(lang).expect("grammar"),
            &tsg_source(lang).expect("ruleset"),
        ) {
            panic!("the {lang} .tsg failed to compile: {error}");
        }
        assert!(engine(lang).is_some(), "the {lang} engine did not build");
        let refs = resolve_stackgraph_detailed(lang, src.as_bytes())
            .unwrap_or_else(|reason| panic!("{lang} fell back to locals: {reason:?}"));
        assert_eq!(refs.engine, Some(ResolveEngine::Stackgraph), "{lang}");
        assert!(!refs.intra.is_empty(), "{lang} resolved no edge in {src:?}");
    }
}
