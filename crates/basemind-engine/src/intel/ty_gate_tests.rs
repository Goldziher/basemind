//! The precision gate (#772, #774): synthetic Python with golden edges, one case per class of
//! error the stack-graph rules make. A wrong or missing edge fails the test and prints the case and
//! the location. The attribute cases are graded per engine; the precision sample is
//! measured separately (see `docs/hardening.md`, "Python resolver gate").

use super::tests::locate;
use super::*;
use crate::config::PythonResolver;
use crate::intel::model::ResolveEngine;

/// A location: the one occurrence of `context` in the source, the `nth` occurrence of `token` inside it.
type Loc = (&'static str, &'static str, usize);

/// One golden case. `expect` edges must be present, `forbid` edges must be absent.
struct Case {
    name: &'static str,
    source: &'static str,
    expect: &'static [(Loc, Loc)],
    forbid: &'static [(Loc, Loc)],
}

const NAME_CASES: &[Case] = &[
    Case {
        name: "self is the parameter, never a base class",
        source: "from base import Base\n\nclass A(Base):\n    def f(self):\n        return self\n",
        expect: &[(("return self", "self", 0), ("def f(self)", "self", 0))],
        forbid: &[(("return self", "self", 0), ("import Base", "Base", 0))],
    },
    Case {
        name: "an import's own name is not a use",
        source: "import os\nos.getcwd()\n",
        expect: &[(("os.getcwd", "os", 0), ("import os", "os", 0))],
        forbid: &[(("import os", "os", 0), ("import os", "os", 0))],
    },
    Case {
        name: "same-named locals of sibling functions stay apart",
        source: "def a():\n    x = 1  # a\n    return x  # a\n\ndef b():\n    x = 2  # b\n    return x  # b\n",
        expect: &[
            (("return x  # a", "x", 0), ("x = 1  # a", "x", 0)),
            (("return x  # b", "x", 0), ("x = 2  # b", "x", 0)),
        ],
        forbid: &[
            (("return x  # a", "x", 0), ("x = 2  # b", "x", 0)),
            (("return x  # b", "x", 0), ("x = 1  # a", "x", 0)),
        ],
    },
    Case {
        name: "a keyword argument is not a use of the same-named constant",
        source: "TIMEOUT = 1\n\ndef f(timeout):\n    return timeout\n\nf(timeout=TIMEOUT)\n",
        expect: &[(("timeout=TIMEOUT", "TIMEOUT", 0), ("TIMEOUT = 1", "TIMEOUT", 0))],
        forbid: &[(("timeout=TIMEOUT", "timeout", 0), ("TIMEOUT = 1", "TIMEOUT", 0))],
    },
    Case {
        name: "a pytest fixture parameter shadows the fixture function",
        source: "import pytest\n\n@pytest.fixture\ndef conn():\n    return 1\n\ndef test_it(conn):\n    assert conn\n",
        expect: &[(("assert conn", "conn", 0), ("def test_it(conn)", "conn", 0))],
        forbid: &[(("assert conn", "conn", 0), ("def conn()", "conn", 0))],
    },
    Case {
        name: "a loop-carried name reaches both its initial and its reassigned definition",
        source: "def f(items):\n    total = 0  # init\n    for i in items:\n        use(total)  # use\n        total = total + i  # bump\n",
        expect: &[
            (("use(total)", "total", 0), ("total = 0  # init", "total", 0)),
            (("use(total)", "total", 0), ("total = total + i  # bump", "total", 0)),
        ],
        forbid: &[],
    },
    Case {
        name: "a comprehension variable is its own scope",
        source: "ys = [y for y in range(3)]\n",
        expect: &[(("[y for y in", "y", 0), ("for y in", "y", 0))],
        forbid: &[],
    },
    Case {
        name: "a class body is not visible in its methods",
        source: "class C:\n    attr = 1\n\n    def m(self):\n        return attr\n",
        expect: &[],
        forbid: &[(("return attr", "attr", 0), ("attr = 1", "attr", 0))],
    },
    Case {
        name: "global rebinds the module name",
        source: "counter = 0\n\ndef bump():\n    global counter\n    counter = counter + 1\n",
        expect: &[(("= counter + 1", "counter", 0), ("counter = 0", "counter", 0))],
        forbid: &[],
    },
    Case {
        name: "nonlocal reads the enclosing binding",
        source: "def outer():\n    n = 0  # outer\n\n    def inner():\n        nonlocal n\n        return n  # read\n\n    return inner\n",
        expect: &[(("return n  # read", "n", 1), ("n = 0  # outer", "n", 0))],
        forbid: &[],
    },
    Case {
        name: "with, except and for targets bind their names",
        source: "def f(path):\n    with open(path) as fh:\n        fh.read()  # with\n    try:\n        risky()\n    except ValueError as err:\n        raise err  # except\n    for k, v in {}.items():\n        print(k, v)  # for\n",
        expect: &[
            (("fh.read()", "fh", 0), ("as fh", "fh", 0)),
            (("raise err", "err", 0), ("as err", "err", 0)),
            (("print(k, v)", "k", 0), ("for k, v", "k", 0)),
            (("print(k, v)", "v", 0), ("for k, v", "v", 0)),
        ],
        forbid: &[],
    },
    Case {
        name: "walrus and match captures bind their names",
        source: "def f(data):\n    if (n := len(data)) > 3:\n        return n  # walrus\n    match data:\n        case [first, *rest]:\n            return first  # match\n",
        expect: &[
            (("return n  # walrus", "n", 1), ("(n := len", "n", 0)),
            (("return first", "first", 0), ("[first, *rest]", "first", 0)),
        ],
        forbid: &[],
    },
    Case {
        name: "a PEP 695 type parameter is visible in the signature",
        source: "def ident[T](x: T) -> T:\n    return x\n",
        expect: &[(("(x: T)", "T", 0), ("ident[T]", "T", 0))],
        forbid: &[],
    },
    Case {
        name: "both arms of a try/except ImportError reach the use",
        source: "try:\n    import ujson as json\nexcept ImportError:\n    import json\njson.dumps({})\n",
        expect: &[
            (("json.dumps", "json", 0), ("as json", "json", 0)),
            (("json.dumps", "json", 0), ("    import json\n", "json", 0)),
        ],
        forbid: &[],
    },
    Case {
        name: "augmented assignment reads the earlier binding",
        source: "x = 1\nx += 1\n",
        expect: &[(("x += 1", "x", 0), ("x = 1", "x", 0))],
        forbid: &[],
    },
    Case {
        name: "several import a.* lines: the last rebinding of a reaches the use",
        source: "import a.b\nimport a.c\na.b.run()\n",
        expect: &[(("a.b.run", "a", 0), ("import a.c", "a", 0))],
        forbid: &[],
    },
    Case {
        name: "a plain name binds to the def statement's own name",
        source: "def helper():\n    return 1\n\nresult = helper()  # call\n",
        expect: &[(("= helper()", "helper", 0), ("def helper", "helper", 0))],
        forbid: &[],
    },
    Case {
        name: "a plain name binds to the class statement's own name",
        source: "class Widget:\n    pass\n\nmade = Widget()  # call\n",
        expect: &[(("= Widget()", "Widget", 0), ("class Widget", "Widget", 0))],
        forbid: &[],
    },
];

fn resolve_pairs(
    source: &str,
    ask: impl Fn(&[u8]) -> Result<Vec<ResolvedEdge>, DegradedReason>,
) -> Vec<((u32, u32), (u32, u32))> {
    ask(source.as_bytes())
        .expect("ty resolves the case")
        .iter()
        .map(|edge| ((edge.use_start, edge.use_end), (edge.def_start, edge.def_end)))
        .collect()
}

fn failures(cases: &[Case], ask: impl Fn(&[u8]) -> Result<Vec<ResolvedEdge>, DegradedReason> + Copy) -> Vec<String> {
    let at = |source: &str, (context, token, nth): Loc| locate(source, context, token, nth);
    let mut failed = Vec::new();
    for case in cases {
        let actual = resolve_pairs(case.source, ask);
        for (use_at, def_at) in case.expect {
            let want = (at(case.source, *use_at), at(case.source, *def_at));
            if !actual.contains(&want) {
                failed.push(format!(
                    "{}: missing {use_at:?} -> {def_at:?} at {want:?}; got {actual:?}",
                    case.name
                ));
            }
        }
        for (use_at, def_at) in case.forbid {
            let wrong = (at(case.source, *use_at), at(case.source, *def_at));
            if actual.contains(&wrong) {
                failed.push(format!(
                    "{}: wrong edge {use_at:?} -> {def_at:?} at {wrong:?}",
                    case.name
                ));
            }
        }
    }
    failed
}

#[test]
fn ty_plain_names_match_every_golden_edge() {
    let failed = failures(NAME_CASES, |source| TyNameEngine.resolve_names(source));
    assert!(
        failed.is_empty(),
        "{} of {} cases failed:\n{}",
        failed.len(),
        NAME_CASES.len(),
        failed.join("\n")
    );
}

const ATTRIBUTE_CASES: &[Case] = &[
    Case {
        name: "self.x resolves to the assignment in __init__",
        source: "class A:\n    LIMIT = 3\n\n    def __init__(self):\n        self.x = 1  # init\n\n    def m(self):\n        return self.x  # read\n\n    def n(self):\n        return self.m()  # call\n\ndef g():\n    return A.LIMIT  # const\n",
        expect: &[
            (("self.x  # read", "x", 0), ("self.x = 1", "x", 0)),
            (("self.m()", "m", 0), ("def m(self)", "m", 0)),
            (("A.LIMIT", "LIMIT", 0), ("LIMIT = 3", "LIMIT", 0)),
        ],
        forbid: &[],
    },
    Case {
        name: "a private attribute resolves to its assignment and a store target is not its own use",
        source: "class A:\n    def __init__(self):\n        self._cache = {}\n\n    def get(self):\n        return self._cache  # read\n",
        expect: &[(("self._cache  # read", "_cache", 0), ("self._cache = {}", "_cache", 0))],
        forbid: &[(("self._cache = {}", "_cache", 0), ("self._cache = {}", "_cache", 0))],
    },
    Case {
        name: "module.attr outside the file yields no edge",
        source: "import os\nos.getcwd()\n",
        expect: &[],
        forbid: &[(("os.getcwd", "getcwd", 0), ("import os", "os", 0))],
    },
    Case {
        name: "a method called on a local instance resolves to its definition",
        source: "class A:\n    def run(self):\n        return 1\n\ndef g():\n    a = A()\n    return a.run()  # call\n",
        expect: &[(("a.run()  # call", "run", 0), ("def run(self)", "run", 0))],
        forbid: &[],
    },
    Case {
        name: "an inherited method resolves to the base class definition",
        source: "class Base:\n    def go(self):\n        return 1\n\nclass Child(Base):\n    pass\n\ndef g():\n    return Child().go()  # call\n",
        expect: &[(("Child().go()  # call", "go", 0), ("def go(self)", "go", 0))],
        forbid: &[],
    },
    Case {
        name: "a classmethod called on the class resolves to its definition",
        source: "class A:\n    @classmethod\n    def make(cls):\n        return cls()\n\ndef g():\n    return A.make()  # call\n",
        expect: &[(("A.make()  # call", "make", 0), ("def make(cls)", "make", 0))],
        forbid: &[],
    },
    Case {
        name: "a member of an annotated parameter resolves to the class definition",
        source: "class A:\n    size = 1\n\n    def area(self):\n        return self.size\n\ndef g(a: A):\n    return a.area()  # call\n",
        expect: &[(("a.area()  # call", "area", 0), ("def area(self)", "area", 0))],
        forbid: &[],
    },
    Case {
        // The database holds one module, so a definition in another file is out of reach: the
        // attribute chain after a package import gets no edge, and above all none onto the import.
        name: "pkg.mod.f() across files binds no edge in this file",
        source: "import pkg.mod\n\ndef g():\n    return pkg.mod.f()  # call\n",
        expect: &[],
        forbid: &[
            (("pkg.mod.f()  # call", "mod", 0), ("import pkg.mod", "pkg", 0)),
            (("pkg.mod.f()  # call", "f", 0), ("import pkg.mod", "pkg", 0)),
        ],
    },
    Case {
        name: "a member of an imported class across files binds no edge in this file",
        source: "from pkg.mod import Widget\n\ndef g():\n    return Widget().draw()  # call\n",
        expect: &[],
        forbid: &[(("Widget().draw()  # call", "draw", 0), ("import Widget", "Widget", 0))],
    },
];

#[test]
fn ty_attribute_cases_match_their_golden_edges() {
    let failed = failures(ATTRIBUTE_CASES, |source| TyNameEngine.resolve_attributes(source));
    assert!(failed.is_empty(), "{}", failed.join("\n"));
}

#[test]
fn hybrid_answers_a_name_from_ty_and_an_attribute_from_the_stack_graph_never_both() {
    let _ = crate::lang::ensure_grammars();
    crate::intel::python_hybrid::register_default_engine();
    let source = "class A:\n    def m(self):\n        return 1\n\n    def n(self):\n        return self.m()\n";
    let facts = crate::intel::python_hybrid::resolve(PythonResolver::Hybrid, source.as_bytes());
    if facts.engine != Some(ResolveEngine::TyStackgraph) {
        crate::testing::unavailable(
            "BASEMIND_TEST_ALLOW_NO_GRAMMAR",
            "the stack-graph rules or ty are unavailable",
        );
        return;
    }
    let name_use = locate(source, "self.m()", "self", 0);
    let attribute_use = locate(source, "self.m()", "m", 0);
    let uses_of = |span: (u32, u32)| {
        facts
            .intra
            .iter()
            .filter(|edge| (edge.use_start, edge.use_end) == span)
            .count()
    };
    assert!(uses_of(name_use) >= 1, "ty answers the plain name `self`");
    assert!(
        uses_of(attribute_use) >= 1,
        "the stack-graph rules answer the attribute `m`"
    );
    let mut seen = std::collections::BTreeSet::new();
    assert!(
        facts
            .intra
            .iter()
            .all(|edge| seen.insert((edge.use_start, edge.use_end, edge.def_start, edge.def_end))),
        "no edge is reported twice"
    );
}

/// What the stack-graph rules are held to on an attribute case, by case name. The mode is graded
/// apart from ty: it resolves the member of `self` and keeps off the import binding of a module it
/// cannot see into; a case not listed asserts nothing of it (the rules' attribute precision is
/// measured over a corpus, not pinned per case).
fn stackgraph_view(case: &Case) -> Case {
    match case.name {
        "self.x resolves to the assignment in __init__" => Case {
            name: case.name,
            source: case.source,
            expect: &[(("self.m()", "m", 0), ("def m(self)", "m", 0))],
            forbid: &[],
        },
        _ => Case {
            name: case.name,
            source: case.source,
            expect: &[],
            forbid: case.forbid,
        },
    }
}

fn stackgraph_edges(source: &[u8]) -> Result<Vec<ResolvedEdge>, DegradedReason> {
    let facts = crate::intel::python_hybrid::resolve(PythonResolver::Stackgraph, source);
    match (facts.engine, facts.degraded_reason) {
        (Some(ResolveEngine::Stackgraph), None) => Ok(facts.intra),
        (_, reason) => Err(reason.unwrap_or(DegradedReason::Unsupported)),
    }
}

#[test]
fn stackgraph_mode_attribute_cases_match_their_own_goldens() {
    let _ = crate::lang::ensure_grammars();
    if stackgraph_edges(b"x = 1\n").is_err() {
        crate::testing::unavailable(
            "BASEMIND_TEST_ALLOW_NO_GRAMMAR",
            "the stack-graph rules are unavailable",
        );
        return;
    }
    let cases: Vec<Case> = ATTRIBUTE_CASES.iter().map(stackgraph_view).collect();
    let failed = failures(&cases, stackgraph_edges);
    assert!(failed.is_empty(), "{}", failed.join("\n"));
}
