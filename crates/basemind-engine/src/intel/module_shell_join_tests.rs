//! Tests of the `source` join.

use super::*;

fn file(path: &str, exports: &[(&str, u32)]) -> DeclaringFile {
    DeclaringFile {
        path: path.to_string(),
        exports: exports
            .iter()
            .map(|(name, name_start)| ExportEdge {
                name: (*name).to_string(),
                name_start: *name_start,
            })
            .collect(),
    }
}

fn command(name: &str, start: u32) -> UnboundRef {
    UnboundRef {
        path: vec![name.to_string()],
        start,
        end: start + name.len() as u32,
    }
}

fn edge(use_start: u32, def: &str, def_start: u32) -> JoinedEdge {
    JoinedEdge {
        use_start,
        def: def.to_string(),
        def_start,
    }
}

#[test]
fn a_command_binds_to_the_function_of_a_sourced_script() {
    let levels = [vec![file("lib.sh", &[("build", 4), ("clean", 40)])]];
    assert_eq!(
        bind(&[command("clean", 100), command("deploy", 120)], &levels),
        [edge(100, "lib.sh", 40)]
    );
}

#[test]
fn a_nearer_script_wins_over_one_reached_through_another() {
    let levels = [
        vec![file("direct.sh", &[("log", 1)])],
        vec![file("deep.sh", &[("log", 2), ("only_deep", 3)])],
    ];
    assert_eq!(
        bind(&[command("log", 10), command("only_deep", 20)], &levels),
        [edge(10, "direct.sh", 1), edge(20, "deep.sh", 3)]
    );
}

#[test]
fn a_name_defined_in_several_scripts_of_one_level_binds_to_each() {
    let levels = [vec![file("a.sh", &[("f", 1)]), file("b.sh", &[("f", 2)])]];
    assert_eq!(
        bind(&[command("f", 10)], &levels),
        [edge(10, "a.sh", 1), edge(10, "b.sh", 2)]
    );
}

#[test]
fn nothing_sourced_binds_nothing() {
    assert!(bind(&[command("f", 10)], &[]).is_empty());
    assert!(bind(&[], &[vec![file("a.sh", &[("f", 1)])]]).is_empty());
}

#[test]
fn a_repeated_command_binds_once_per_use() {
    let levels = [vec![file("a.sh", &[("f", 1)])]];
    assert_eq!(
        bind(&[command("f", 10), command("f", 30)], &levels),
        [edge(10, "a.sh", 1), edge(30, "a.sh", 1)]
    );
}

#[cfg(feature = "code-intel-stack")]
mod scan {
    use crate::config::ConfigV1;
    use crate::index::view::IndexView;
    use crate::path::RelPath;
    use crate::scanner::{EmbedMode, ScanSource, scan};
    use crate::store::{Store, VIEW_WORKING};

    const MAIN: &str = "#!/usr/bin/env bash\nsource ./lib/util.sh\nbuild_all\nbase_log\nshadowed\nmissing\n\
                        shadowed() { :; }\n";
    const UTIL: &str = "source ./base.sh\nbuild_all() { base_log; }\nshadowed() { :; }\n";
    const BASE: &str = "base_log() { :; }\n";
    const CYCLE_A: &str = ". ./cycle_b.sh\nfrom_a() { from_b; }\n";
    const CYCLE_B: &str = ". ./cycle_a.sh\nfrom_b() { from_a; }\n";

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

    /// The byte of the `occurrence`-th (0-based) `needle` of `text`.
    fn offset(text: &str, needle: &str, occurrence: usize) -> u32 {
        text.match_indices(needle).nth(occurrence).expect("needle").0 as u32
    }

    fn definition(store: &Store, use_rel: &str, use_start: u32) -> Option<(String, u32)> {
        let db = store.index_db.clone().expect("index");
        db.view()
            .definition_of(&RelPath::from(use_rel), use_start)
            .map(|(def, at)| (def.to_string(), at))
    }

    fn defined_in(path: &str, text: &str, name: &str) -> Option<(String, u32)> {
        Some((path.to_string(), offset(text, &format!("{name}()"), 0)))
    }

    #[test]
    fn commands_bind_to_sourced_functions_directly_and_transitively_and_follow_a_rescan() {
        let dir = tempfile::tempdir().expect("tempdir");
        let root = dir.path();
        for (rel, text) in [
            ("run/main.sh", MAIN),
            ("run/lib/util.sh", UTIL),
            ("run/lib/base.sh", BASE),
            ("run/cycle_a.sh", CYCLE_A),
            ("run/cycle_b.sh", CYCLE_B),
        ] {
            write(root, rel, text);
        }
        let mut store = Store::open(root, VIEW_WORKING).expect("open store");
        scan_repo(root, &mut store);

        let build_all = offset(MAIN, "build_all", 0);
        let base_log = offset(MAIN, "base_log", 0);
        assert_eq!(
            definition(&store, "run/main.sh", build_all),
            defined_in("run/lib/util.sh", UTIL, "build_all"),
            "a function of a sourced script"
        );
        assert_eq!(
            definition(&store, "run/main.sh", base_log),
            defined_in("run/lib/base.sh", BASE, "base_log"),
            "a function of a script the sourced script sources"
        );
        assert_eq!(
            definition(&store, "run/lib/util.sh", offset(UTIL, "base_log", 0)),
            defined_in("run/lib/base.sh", BASE, "base_log")
        );
        assert_eq!(
            definition(&store, "run/main.sh", offset(MAIN, "shadowed", 0)),
            Some(("run/main.sh".to_string(), offset(MAIN, "shadowed", 1))),
            "a local definition shadows the sourced one"
        );
        assert_eq!(definition(&store, "run/main.sh", offset(MAIN, "missing", 0)), None);
        assert_eq!(
            definition(&store, "run/cycle_a.sh", offset(CYCLE_A, "from_b", 0)),
            defined_in("run/cycle_b.sh", CYCLE_B, "from_b"),
            "scripts that source each other terminate"
        );

        std::fs::remove_file(root.join("run/lib/base.sh")).expect("remove the library");
        scan_repo(root, &mut store);
        assert_eq!(definition(&store, "run/main.sh", base_log), None);
        assert!(definition(&store, "run/main.sh", build_all).is_some());

        write(root, "run/lib/base.sh", BASE);
        scan_repo(root, &mut store);
        assert_eq!(
            definition(&store, "run/main.sh", base_log),
            defined_in("run/lib/base.sh", BASE, "base_log")
        );

        write(root, "run/lib/base.sh", "other_name() { :; }\n");
        scan_repo(root, &mut store);
        assert_eq!(
            definition(&store, "run/main.sh", base_log),
            None,
            "a changed transitive script re-stitches the importer"
        );
    }
}
