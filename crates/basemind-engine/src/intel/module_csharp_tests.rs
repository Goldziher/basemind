//! Tests of C# file-level module resolution.

use ahash::AHashSet;

use super::*;
use crate::intel::resolver::ProbeSet;

/// Resolve `usings` (raw directives) of `importer` against `files` (`(path, text)`) written to a
/// temporary repository.
fn resolve(files: &[(&str, &str)], importer: &str, usings: &[&str]) -> (Vec<ModuleImport>, ProbeSet) {
    let dir = tempfile::tempdir().unwrap();
    for (rel, text) in files {
        let path = dir.path().join(rel);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
    }
    let indexed: AHashSet<String> = files.iter().map(|(rel, _)| (*rel).to_string()).collect();
    let lookup = |rel: &str| indexed.contains(rel);
    let imports: Vec<Import> = usings
        .iter()
        .map(|raw| Import {
            module: None,
            raw: (*raw).to_string(),
            start_byte: 3,
            end_byte: 3,
        })
        .collect();
    let mut probes = ProbeSet::default();
    let resolved = CSharpNamespaces::default().resolve(
        &mut Probe {
            root: dir.path(),
            indexed: &lookup,
            probes: &mut probes,
        },
        importer,
        &imports,
    );
    (resolved, probes)
}

fn files(paths: &[&str]) -> ModuleTarget {
    ModuleTarget::Files(paths.iter().map(|path| (*path).to_string()).collect())
}

fn targets(resolved: &[ModuleImport]) -> Vec<ModuleTarget> {
    resolved.iter().map(|import| import.target.clone()).collect()
}

const APP: (&str, &str) = ("src/App/Program.cs", "namespace Acme.App;\nclass Program {}\n");

#[test]
fn a_using_targets_every_file_declaring_the_namespace() {
    let (resolved, probes) = resolve(
        &[
            APP,
            (
                "src/Billing/Invoice.cs",
                "namespace Acme.Billing\n{\n    class Invoice {}\n}\n",
            ),
            ("src/Billing/Payment.cs", "namespace Acme.Billing;\nclass Payment {}\n"),
            ("src/Billing/Other.cs", "namespace Acme.Other;\nclass Other {}\n"),
        ],
        "src/App/Program.cs",
        &["using Acme.Billing;"],
    );
    assert_eq!(
        targets(&resolved),
        [files(&["src/Billing/Invoice.cs", "src/Billing/Payment.cs"])]
    );
    assert_eq!(
        (resolved[0].anchor, resolved[0].specifier.as_str()),
        (3, "Acme.Billing")
    );
    assert!(probes.contains("src/Billing/Invoice.cs"));
}

#[test]
fn files_of_the_importers_own_namespace_are_targets_without_a_using() {
    let (resolved, _) = resolve(
        &[
            APP,
            ("src/App/Helper.cs", "namespace Acme.App;\nclass Helper {}\n"),
            ("src/App/Unrelated.cs", "namespace Acme.Unrelated;\n"),
        ],
        "src/App/Program.cs",
        &[],
    );
    assert_eq!(targets(&resolved), [files(&["src/App/Helper.cs"])]);
    assert_eq!(resolved[0].specifier, "namespace Acme.App");
}

#[test]
fn a_using_static_narrows_to_the_type_file_and_falls_back_to_the_namespace() {
    let (resolved, _) = resolve(
        &[
            APP,
            ("src/Util/Math.cs", "namespace Acme.Util;\n"),
            ("src/Util/Text.cs", "namespace Acme.Util;\n"),
            ("src/Util/Misc.cs", "namespace Acme.Util;\n"),
        ],
        "src/App/Program.cs",
        &["using static Acme.Util.Math;", "global using static Acme.Util.Missing;"],
    );
    assert_eq!(
        targets(&resolved),
        [
            files(&["src/Util/Math.cs"]),
            files(&["src/Util/Math.cs", "src/Util/Misc.cs", "src/Util/Text.cs"]),
        ]
    );
}

#[test]
fn an_alias_to_a_type_resolves_to_the_type_file() {
    let (resolved, _) = resolve(
        &[
            APP,
            ("src/Util/Math.cs", "namespace Acme.Util;\n"),
            ("src/Util/Text.cs", "namespace Acme.Util;\n"),
        ],
        "src/App/Program.cs",
        &["using M = Acme.Util.Math;"],
    );
    assert_eq!(targets(&resolved), [files(&["src/Util/Math.cs"])]);
    assert_eq!(resolved[0].specifier, "Acme.Util.Math");
}

#[test]
fn the_root_namespace_may_be_missing_from_the_directory_names() {
    let (resolved, _) = resolve(
        &[
            ("App/Program.cs", "namespace Acme.App;\n"),
            ("Core/Models/User.cs", "namespace Acme.Core.Models;\n"),
        ],
        "App/Program.cs",
        &["using Acme.Core.Models;"],
    );
    assert_eq!(targets(&resolved), [files(&["Core/Models/User.cs"])]);
}

#[test]
fn framework_and_foreign_namespaces_are_external_and_a_missing_own_one_is_unresolved() {
    let (resolved, _) = resolve(
        &[APP],
        "src/App/Program.cs",
        &["using System.Linq;", "using Newtonsoft.Json;", "using Acme.Gone;"],
    );
    assert_eq!(
        targets(&resolved),
        [ModuleTarget::External, ModuleTarget::External, ModuleTarget::Unresolved]
    );
}

#[test]
fn a_file_without_a_namespace_has_no_siblings_and_its_foreign_usings_are_external() {
    let (resolved, _) = resolve(
        &[("Program.cs", "class Program {}\n"), ("Other.cs", "class Other {}\n")],
        "Program.cs",
        &["using Acme.Billing;"],
    );
    assert_eq!(targets(&resolved), [ModuleTarget::External]);
}

#[test]
fn directive_text_parses_into_a_name_and_a_static_flag() {
    let using = |name: &str, is_static: bool| {
        Some(Using {
            name: name.to_string(),
            is_static,
        })
    };
    assert_eq!(parse_using("using A.B;"), using("A.B", false));
    assert_eq!(parse_using("global using A.B;"), using("A.B", false));
    assert_eq!(parse_using("using static A.B.T;"), using("A.B.T", true));
    assert_eq!(parse_using("global using static A.B.T;"), using("A.B.T", true));
    assert_eq!(parse_using("using X = A.B.T;"), using("A.B.T", false));
    assert_eq!(parse_using("using global::A.B;"), using("A.B", false));
    assert_eq!(parse_using("using (var x = y)"), None);
    assert_eq!(parse_using("using ;"), None);
    assert_eq!(parse_using("import A.B;"), None);
}

#[test]
fn the_declared_names_come_from_declaration_lines_only() {
    let text = "namespace A.B\n{\n    namespace C { }\n}\n// namespace D\nvar namespaced = 1;\nnamespace E;\n";
    assert_eq!(declared(text, "namespace"), ["A.B", "C", "E"]);
}
