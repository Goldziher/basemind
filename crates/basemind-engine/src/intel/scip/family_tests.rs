use super::*;

#[test]
fn the_scheme_names_the_indexer() {
    let cases = [
        ("scip-python python pkg 1.0 mod/Foo#", Some(Indexer::Python)),
        ("semanticdb maven g 1 com/acme/Foo#", Some(Indexer::Java)),
        ("cxx . . $ ns/Foo#", Some(Indexer::Clang)),
        ("scip-dotnet nuget pkg 1 Ns/Foo#", Some(Indexer::Dotnet)),
        ("scip-ruby gem pkg 1 Foo#", Some(Indexer::Ruby)),
        ("scip-dart pub pkg 1 lib/Foo#", Some(Indexer::Dart)),
        ("scip-go gomod m v1 a/Foo().", None),
        ("local 4", None),
        ("", None),
    ];
    for (symbol, expected) in cases {
        assert_eq!(Indexer::of_symbol(symbol), expected, "{symbol}");
    }
}

#[test]
fn implicit_calls_are_left_unspelled_at_uses_only() {
    // (symbol, language, name, definition, expected)
    let cases = [
        ("scip-ruby gem p 1 Foo#initialize().", "ruby", "initialize", false, true),
        ("scip-ruby gem p 1 Foo#initialize().", "ruby", "initialize", true, false),
        ("scip-ruby gem p 1 Foo#run().", "ruby", "run", false, false),
        (
            "scip-python python p 1 m/Foo#__init__().",
            "python",
            "__init__",
            false,
            true,
        ),
        (
            "scip-python python p 1 m/Foo#__init__().",
            "python",
            "__init__",
            true,
            false,
        ),
        ("scip-python python p 1 m/Foo#run().", "python", "run", false, false),
        ("scip-python python p 1 m/__x", "python", "____", false, false),
        ("semanticdb maven g 1 a/Foo.apply().", "Scala", "apply", false, true),
        ("semanticdb maven g 1 a/Foo.apply().", "Scala", "apply", true, false),
        ("semanticdb maven g 1 a/Foo.apply().", "Java", "apply", false, false),
        ("semanticdb maven g 1 a/Foo#invoke().", "Kotlin", "invoke", false, true),
        (
            "semanticdb maven g 1 a/Foo#component2().",
            "Kotlin",
            "component2",
            false,
            true,
        ),
        (
            "semanticdb maven g 1 a/Foo#component().",
            "Kotlin",
            "component",
            false,
            false,
        ),
        (
            "semanticdb maven g 1 a/Foo#componentX().",
            "Kotlin",
            "componentX",
            false,
            false,
        ),
        ("cxx . . $ ns/Foo#operator+().", "cpp", "operator+", false, true),
        ("cxx . . $ ns/Foo#operator+().", "cpp", "operator+", true, false),
        ("cxx . . $ ns/Foo#operator bool().", "cpp", "operator bool", false, true),
        ("cxx . . $ ns/Foo#operator().", "cpp", "operator()", false, true),
        (
            "cxx . . $ ns/operators_count().",
            "cpp",
            "operators_count",
            false,
            false,
        ),
        ("cxx . . $ ns/operator_x().", "cpp", "operator_x", false, false),
        ("cxx . . $ ns/operator().", "cpp", "operator", false, false),
        ("scip-dotnet nuget p 1 Ns/Foo#`.ctor`().", "csharp", ".ctor", true, true),
        (
            "scip-dotnet nuget p 1 Ns/Foo#`.ctor`().",
            "csharp",
            ".ctor",
            false,
            true,
        ),
        (
            "scip-dotnet nuget p 1 Ns/Foo#op_Addition().",
            "csharp",
            "op_Addition",
            false,
            true,
        ),
        ("scip-dotnet nuget p 1 Ns/Foo#Run().", "csharp", "Run", false, false),
        ("scip-dart pub p 1 lib/Foo#call().", "dart", "call", false, true),
        ("scip-go gomod m v1 a/Foo#invoke().", "go", "invoke", false, false),
        ("scip-go gomod m v1 a/init().", "go", "init", false, false),
    ];
    for (symbol, language, name, definition, expected) in cases {
        assert_eq!(
            leaves_unspelled(symbol, language, name, definition),
            expected,
            "{symbol} {language} {name} definition={definition}"
        );
    }
}
