//! Tests of the names a `load()` binds across files.

use super::StarlarkLabels;
use crate::intel::model::ImportEdge;
use crate::intel::resolver::ProbeSet;

fn import(label: &str) -> ImportEdge {
    ImportEdge {
        local: "sym".to_string(),
        specifier: label.to_string(),
        imported: Some("sym".to_string()),
        is_type: false,
        local_start: 0,
        module_only: false,
    }
}

#[test]
fn a_label_names_the_file_of_the_loaded_symbol_and_records_it_as_a_probe() {
    let mut probes = ProbeSet::default();
    let resolved: Vec<Option<String>> = [
        "//tools:defs.bzl",
        ":local.bzl",
        "@//tools:defs.bzl",
        "@rules_python//python:defs.bzl",
        "//x:../y.bzl",
    ]
    .iter()
    .map(|label| {
        StarlarkLabels
            .resolve("pkg/BUILD", &import(label), &mut probes)
            .and_then(|rel| rel.as_str().map(str::to_string))
    })
    .collect();
    assert_eq!(
        resolved,
        [
            Some("tools/defs.bzl".to_string()),
            Some("pkg/local.bzl".to_string()),
            Some("tools/defs.bzl".to_string()),
            None,
            None
        ]
    );
    assert!(probes.contains("tools/defs.bzl"));
    assert!(probes.contains("pkg/local.bzl"));
}

mod scan {
    use crate::config::ConfigV1;
    use crate::index::view::IndexView;
    use crate::path::RelPath;
    use crate::scanner::{EmbedMode, ScanSource, scan};
    use crate::store::{Store, VIEW_WORKING};

    const DEFS: &str = "def my_macro(name):\n    native.cc_library(name = name)\n\ndef _hidden(name):\n    pass\n\n\
                        PUBLIC = 1\n_PRIVATE = 2\n";
    const BUILD_A: &str = "load(\"//tools:defs.bzl\", \"my_macro\", \"_hidden\", alias = \"PUBLIC\")\n\
                           my_macro(name = \"a\")\n_hidden(name = \"h\")\nx = alias\n";
    const BUILD_B: &str = "load(\"//tools:defs.bzl\", \"my_macro\")\nmy_macro(name = \"b\")\n";

    fn write(root: &std::path::Path, rel: &str, text: &str) {
        let path = root.join(rel);
        std::fs::create_dir_all(path.parent().expect("parent")).expect("mkdir");
        std::fs::write(path, text).expect("write");
    }

    fn scan_repo(root: &std::path::Path, store: &mut Store) {
        let mut config = ConfigV1::with_defaults();
        config.code_intel.precise_resolution = true;
        scan(
            root,
            store,
            &config,
            ScanSource::WorkingTree,
            EmbedMode::Inline,
            crate::scan_retrieval::Retrieval::none(),
        )
        .expect("scan");
    }

    fn offset(text: &str, needle: &str, occurrence: usize) -> u32 {
        text.match_indices(needle).nth(occurrence).expect("needle").0 as u32
    }

    fn definition(store: &Store, use_rel: &str, use_start: u32) -> Option<(String, u32)> {
        let db = store.index_db.clone().expect("index");
        db.view()
            .definition_of(&RelPath::from(use_rel), use_start)
            .map(|(def, at)| (def.to_string(), at))
    }

    #[test]
    fn loaded_names_bind_to_their_definitions_in_every_loading_file_and_follow_a_rescan() {
        let dir = tempfile::tempdir().expect("tempdir");
        let root = dir.path();
        for (rel, text) in [("tools/defs.bzl", DEFS), ("a/BUILD", BUILD_A), ("b/BUILD", BUILD_B)] {
            write(root, rel, text);
        }
        let mut store = Store::open(root, VIEW_WORKING).expect("open store");
        scan_repo(root, &mut store);

        let macro_def = Some(("tools/defs.bzl".to_string(), offset(DEFS, "my_macro", 0)));
        assert_eq!(definition(&store, "a/BUILD", offset(BUILD_A, "my_macro", 1)), macro_def);
        assert_eq!(definition(&store, "b/BUILD", offset(BUILD_B, "my_macro", 1)), macro_def);
        assert_eq!(
            definition(&store, "a/BUILD", offset(BUILD_A, "alias", 1)),
            Some(("tools/defs.bzl".to_string(), offset(DEFS, "PUBLIC", 0))),
            "an aliased load binds the loaded name, not the alias"
        );
        let private_use = definition(&store, "a/BUILD", offset(BUILD_A, "_hidden", 1));
        assert_ne!(
            private_use.as_ref().map(|(file, _)| file.as_str()),
            Some("tools/defs.bzl"),
            "a private name is no export"
        );

        std::fs::remove_file(root.join("tools/defs.bzl")).expect("remove the loaded file");
        scan_repo(root, &mut store);
        assert_ne!(definition(&store, "b/BUILD", offset(BUILD_B, "my_macro", 1)), macro_def);

        write(root, "tools/defs.bzl", DEFS);
        scan_repo(root, &mut store);
        assert_eq!(definition(&store, "b/BUILD", offset(BUILD_B, "my_macro", 1)), macro_def);
    }

    const HELPERS: &str = "def helper(x):\n    return x\n";
    const NEIGHBOUR: &str = "load(\":helpers.bzl\", \"helper\")\n\ndef run():\n    return helper(1)\n";
    const ABSOLUTE: &str = "load(\"//lib:helpers.bzl\", \"helper\")\n\ndef run():\n    return helper(2)\n";

    #[test]
    fn a_bzl_file_binds_a_called_loaded_function_through_a_package_and_a_workspace_label() {
        let dir = tempfile::tempdir().expect("tempdir");
        let root = dir.path();
        for (rel, text) in [
            ("lib/helpers.bzl", HELPERS),
            ("lib/neighbour.bzl", NEIGHBOUR),
            ("pkg/absolute.bzl", ABSOLUTE),
        ] {
            write(root, rel, text);
        }
        let mut store = Store::open(root, VIEW_WORKING).expect("open store");
        scan_repo(root, &mut store);

        let helper_def = Some(("lib/helpers.bzl".to_string(), offset(HELPERS, "helper", 0)));
        assert_eq!(
            definition(&store, "lib/neighbour.bzl", offset(NEIGHBOUR, "helper", 1)),
            helper_def,
            "`:helpers.bzl` is a file of the importer's package"
        );
        assert_eq!(
            definition(&store, "pkg/absolute.bzl", offset(ABSOLUTE, "helper", 1)),
            helper_def,
            "`//lib:helpers.bzl` is a file under the workspace root"
        );
    }
}
