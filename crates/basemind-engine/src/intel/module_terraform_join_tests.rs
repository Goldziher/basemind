//! Tests of the module-directory join.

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

fn unbound(path: &[&str], start: u32) -> UnboundRef {
    UnboundRef {
        path: path.iter().map(|segment| (*segment).to_string()).collect(),
        start,
        end: start + 1,
    }
}

fn edge(use_start: u32, def: &str, def_start: u32) -> JoinedEdge {
    JoinedEdge {
        use_start,
        def: def.to_string(),
        def_start,
    }
}

fn no_directories(_: &str) -> Arc<Vec<DeclaringFile>> {
    Arc::default()
}

#[test]
fn a_reference_binds_to_the_declaration_of_a_sibling() {
    let siblings = [
        file("m/main.tf", &[("aws_vpc.main", 5)]),
        file("m/variables.tf", &[("var.cidr", 11), ("var.name", 40)]),
        file("m/locals.tf", &[("local.tags", 9)]),
    ];
    let edges = bind(
        "m/main.tf",
        &[
            unbound(&["var", "cidr"], 100),
            unbound(&["local", "tags"], 120),
            unbound(&["aws_vpc", "main"], 130),
            unbound(&["var", "gone"], 140),
        ],
        &siblings,
        &[],
        &mut no_directories,
    );
    assert_eq!(
        edges,
        [edge(100, "m/variables.tf", 11), edge(120, "m/locals.tf", 9)],
        "the importer's own declaration is bound in the file, and an undeclared name binds nothing"
    );
}

#[test]
fn a_name_declared_in_two_siblings_binds_to_both() {
    let siblings = [
        file("m/a.tf", &[("var.x", 3)]),
        file("m/b.tf", &[("var.x", 8)]),
        file("m/c.tf", &[]),
    ];
    let edges = bind(
        "m/c.tf",
        &[unbound(&["var", "x"], 50)],
        &siblings,
        &[],
        &mut no_directories,
    );
    assert_eq!(edges, [edge(50, "m/a.tf", 3), edge(50, "m/b.tf", 8)]);
}

#[test]
fn a_data_source_binds_by_its_type_and_name() {
    let siblings = [file(
        "m/data.tf",
        &[("data.aws_ami.ubuntu", 20), ("aws_ami.ubuntu", 90)],
    )];
    let edges = bind(
        "m/main.tf",
        &[unbound(&["data", "aws_ami", "ubuntu"], 7)],
        &siblings,
        &[],
        &mut no_directories,
    );
    assert_eq!(edges, [edge(7, "m/data.tf", 20)]);
}

#[test]
fn a_module_output_binds_through_the_source_directory_of_the_module_block() {
    let sources = [
        ModuleSource {
            name: "net".to_string(),
            dir: "m/net".to_string(),
        },
        ModuleSource {
            name: "db".to_string(),
            dir: "m/db".to_string(),
        },
    ];
    let mut listed = Vec::new();
    let mut files_of = |dir: &str| {
        listed.push(dir.to_string());
        Arc::new(match dir {
            "m/net" => vec![file("m/net/outputs.tf", &[("output.vpc_id", 9), ("var.vpc_id", 70)])],
            _ => vec![file("m/db/outputs.tf", &[("output.vpc_id", 4)])],
        })
    };
    let edges = bind(
        "m/outputs.tf",
        &[unbound(&["module", "net", "vpc_id"], 30)],
        &[],
        &sources,
        &mut files_of,
    );
    assert_eq!(edges, [edge(30, "m/net/outputs.tf", 9)]);
    assert_eq!(listed, ["m/net"], "only the module the reference names is listed");
}

#[test]
fn a_module_output_of_an_unknown_module_binds_nothing() {
    let edges = bind(
        "m/outputs.tf",
        &[unbound(&["module", "gone", "vpc_id"], 30)],
        &[file("m/other.tf", &[("module.gone", 1), ("output.vpc_id", 2)])],
        &[],
        &mut no_directories,
    );
    assert!(edges.is_empty());
}

#[test]
fn a_module_block_of_a_sibling_file_binds_the_module_name_itself() {
    let siblings = [file("m/main.tf", &[("module.net", 8)])];
    let edges = bind(
        "m/outputs.tf",
        &[unbound(&["module", "net"], 60)],
        &siblings,
        &[],
        &mut no_directories,
    );
    assert_eq!(edges, [edge(60, "m/main.tf", 8)]);
}

#[test]
fn repeated_references_give_sorted_distinct_edges() {
    let siblings = [file("m/v.tf", &[("var.x", 3)])];
    let edges = bind(
        "m/main.tf",
        &[
            unbound(&["var", "x"], 90),
            unbound(&["var", "x"], 20),
            unbound(&["var", "x"], 20),
        ],
        &siblings,
        &[],
        &mut no_directories,
    );
    assert_eq!(edges, [edge(20, "m/v.tf", 3), edge(90, "m/v.tf", 3)]);
}

#[cfg(feature = "code-intel-stack")]
mod scan {
    use super::*;
    use crate::config::ConfigV1;
    use crate::index::view::IndexView;
    use crate::path::RelPath;
    use crate::scanner::{EmbedMode, ScanSource, scan};
    use crate::store::{Store, VIEW_WORKING};

    const MAIN: &str = "module \"net\" {\n  source = \"./net\"\n}\n\nresource \"aws_vpc\" \"main\" {\n  cidr_block = var.cidr\n  tags       = local.tags\n}\n";
    const VARIABLES: &str = "variable \"cidr\" {\n  type = string\n}\n";
    const LOCALS: &str = "locals {\n  tags = {}\n}\n";
    const OUTPUTS: &str =
        "output \"vpc\" {\n  value = aws_vpc.main.id\n}\n\noutput \"net_id\" {\n  value = module.net.vpc_id\n}\n";
    const NET_OUTPUTS: &str = "output \"vpc_id\" {\n  value = \"x\"\n}\n";
    const STRAY: &str = "variable \"cidr\" {\n  type = string\n}\n";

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

    /// The byte of `needle` inside the first `anchor` of `text`.
    fn offset(text: &str, anchor: &str, needle: &str) -> u32 {
        let at = text.find(anchor).expect("anchor");
        (at + anchor.find(needle).expect("needle")) as u32
    }

    fn definition(store: &Store, use_rel: &str, use_start: u32) -> Option<(String, u32)> {
        let db = store.index_db.clone().expect("index");
        db.view()
            .definition_of(&RelPath::from(use_rel), use_start)
            .map(|(def, at)| (def.to_string(), at))
    }

    #[test]
    fn references_bind_across_the_files_of_a_module_directory_and_follow_a_rescan() {
        let dir = tempfile::tempdir().expect("tempdir");
        let root = dir.path();
        for (rel, text) in [
            ("app/main.tf", MAIN),
            ("app/variables.tf", VARIABLES),
            ("app/locals.tf", LOCALS),
            ("app/outputs.tf", OUTPUTS),
            ("app/net/outputs.tf", NET_OUTPUTS),
            ("other/stray.tf", STRAY),
        ] {
            write(root, rel, text);
        }
        let mut store = Store::open(root, VIEW_WORKING).expect("open store");
        scan_repo(root, &mut store);

        let var_use = offset(MAIN, "var.cidr", "cidr");
        let local_use = offset(MAIN, "local.tags", "tags");
        let resource_use = offset(OUTPUTS, "aws_vpc.main", "main");
        let module_use = offset(OUTPUTS, "module.net.vpc_id", "vpc_id");
        assert_eq!(
            definition(&store, "app/main.tf", var_use),
            Some(("app/variables.tf".to_string(), offset(VARIABLES, "\"cidr\"", "cidr")))
        );
        assert_eq!(
            definition(&store, "app/main.tf", local_use),
            Some(("app/locals.tf".to_string(), offset(LOCALS, "tags", "tags")))
        );
        assert_eq!(
            definition(&store, "app/outputs.tf", resource_use),
            Some(("app/main.tf".to_string(), offset(MAIN, "\"main\"", "main")))
        );
        assert_eq!(
            definition(&store, "app/outputs.tf", module_use),
            Some((
                "app/net/outputs.tf".to_string(),
                offset(NET_OUTPUTS, "\"vpc_id\"", "vpc_id")
            ))
        );

        std::fs::remove_file(root.join("app/variables.tf")).expect("remove sibling");
        scan_repo(root, &mut store);
        assert_eq!(
            definition(&store, "app/main.tf", var_use),
            None,
            "the stray `cidr` of another directory is not bound"
        );
        assert!(definition(&store, "app/main.tf", local_use).is_some());

        write(root, "app/variables.tf", VARIABLES);
        scan_repo(root, &mut store);
        assert_eq!(
            definition(&store, "app/main.tf", var_use),
            Some(("app/variables.tf".to_string(), offset(VARIABLES, "\"cidr\"", "cidr")))
        );
    }
}
