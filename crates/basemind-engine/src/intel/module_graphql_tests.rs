//! Tests of schema-root discovery and of the join over files on disk.

use std::fs;
use std::path::Path;

use ahash::AHashSet;

use super::*;
use crate::intel::module_terraform::directory_join::JoinedEdge;
use crate::intel::resolver::ProbeSet;

fn names(files: &[&str]) -> Arc<Vec<Entry>> {
    Arc::new(
        files
            .iter()
            .map(|name| Entry {
                name: (*name).to_string(),
                dir: false,
            })
            .collect(),
    )
}

fn infer(listings: &[(&str, &[&str])], dir: &str) -> String {
    infer_root(dir, &mut |candidate| {
        names(
            listings
                .iter()
                .find(|(listed, _)| *listed == candidate)
                .map_or(&[][..], |(_, files)| files),
        )
    })
}

#[test]
fn a_config_file_names_the_nearest_root() {
    let listings: [(&str, &[&str]); 2] = [("apps/web", &["graphql.config.ts"]), ("", &[".graphqlrc"])];
    assert_eq!(infer(&listings, "apps/web/src/queries"), "apps/web");
}

#[test]
fn a_config_file_wins_over_a_nearer_schema_file() {
    let listings: [(&str, &[&str]); 2] = [("api/schema", &["schema.graphqls"]), ("api", &["codegen.yml"])];
    assert_eq!(infer(&listings, "api/schema"), "api");
}

#[test]
fn a_schema_file_names_the_root_without_a_config() {
    let listings: [(&str, &[&str]); 1] = [("api", &["schema.graphql", "user.graphql"])];
    assert_eq!(infer(&listings, "api/ops"), "api");
}

#[test]
fn a_file_with_no_marker_is_its_own_root() {
    assert_eq!(infer(&[], "api/ops"), "api/ops");
}

#[test]
fn the_deepest_configured_root_containing_the_directory_wins() {
    let roots = ["./api/".to_string(), "api/admin".to_string(), "other".to_string()];
    assert_eq!(configured_root(&roots, "api/admin/ops").as_deref(), Some("api/admin"));
    assert_eq!(configured_root(&roots, "api/admin").as_deref(), Some("api/admin"));
    assert_eq!(configured_root(&roots, "api/users").as_deref(), Some("api"));
    assert_eq!(configured_root(&roots, "apiary"), None);
}

#[test]
fn only_graphql_extensions_are_graphql_files() {
    let verdicts: Vec<bool> = ["a.graphql", "a.graphqls", "a.gql", "a.graphqlx", "graphql", "a.rs"]
        .into_iter()
        .map(is_graphql_file)
        .collect();
    assert_eq!(verdicts, [true, true, true, false, false, false]);
}

fn write(root: &Path, rel: &str, text: &str) {
    let path = root.join(rel);
    fs::create_dir_all(path.parent().expect("parent")).expect("mkdir");
    fs::write(path, text).expect("write");
}

fn join_in(root: &Path, files: &[&str], intel: &CodeIntelConfig, importer: &str) -> (Vec<JoinedEdge>, ProbeSet) {
    let indexed: AHashSet<String> = files.iter().map(|file| (*file).to_string()).collect();
    let lookup = |rel: &str| indexed.contains(rel);
    let mut probes = ProbeSet::default();
    let join = GraphqlSchemas::default().join(
        &mut Probe {
            root,
            indexed: &lookup,
            probes: &mut probes,
        },
        intel,
        importer,
    );
    (join.edges, probes)
}

const SCHEMA: &str = "type Query { user: User }\n";
const USER: &str = "type User { id: ID! }\n";
const OPERATION: &str = "query { user { id } }\n";

fn project() -> tempfile::TempDir {
    let dir = tempfile::tempdir().expect("tempdir");
    write(dir.path(), "api/schema.graphqls", SCHEMA);
    write(dir.path(), "api/types/user.graphqls", USER);
    write(dir.path(), "api/ops/user.graphql", OPERATION);
    write(
        dir.path(),
        "api/node_modules/dep/schema.graphqls",
        "type Query { user: Nope }\n",
    );
    write(dir.path(), "other/schema.graphqls", "type User { other: Int }\n");
    dir
}

const FILES: [&str; 5] = [
    "api/schema.graphqls",
    "api/types/user.graphqls",
    "api/ops/user.graphql",
    "api/node_modules/dep/schema.graphqls",
    "other/schema.graphqls",
];

#[test]
fn the_files_of_a_root_are_read_from_disk_and_bound() {
    let dir = project();
    let (edges, probes) = join_in(dir.path(), &FILES, &CodeIntelConfig::default(), "api/schema.graphqls");
    let at = |text: &str, needle: &str| u32::try_from(text.find(needle).expect("needle")).unwrap();
    assert_eq!(
        edges,
        [JoinedEdge {
            use_start: at(SCHEMA, "User }"),
            def: "api/types/user.graphqls".to_string(),
            def_start: at(USER, "User {"),
        }]
    );
    assert!(probes.contains("api/types"));
    assert!(probes.contains("api/types/user.graphqls"));
}

#[test]
fn an_operation_binds_to_the_schema_of_its_root_and_not_to_another_root() {
    let dir = project();
    let (edges, _) = join_in(dir.path(), &FILES, &CodeIntelConfig::default(), "api/ops/user.graphql");
    let at = |text: &str, needle: &str| u32::try_from(text.find(needle).expect("needle")).unwrap();
    assert_eq!(
        edges,
        [
            JoinedEdge {
                use_start: at(OPERATION, "user {"),
                def: "api/schema.graphqls".to_string(),
                def_start: at(SCHEMA, "user:"),
            },
            JoinedEdge {
                use_start: at(OPERATION, "id }"),
                def: "api/types/user.graphqls".to_string(),
                def_start: at(USER, "id:"),
            },
        ]
    );
}

#[test]
fn a_configured_root_overrides_inference() {
    let dir = project();
    let mut intel = CodeIntelConfig::default();
    intel.graphql.schema_roots = vec!["api/ops".to_string()];
    let (edges, _) = join_in(dir.path(), &FILES, &intel, "api/ops/user.graphql");
    assert_eq!(edges, []);
}

#[test]
fn the_switch_turns_the_join_off() {
    let dir = project();
    let intel = CodeIntelConfig {
        graphql_resolver: false,
        ..CodeIntelConfig::default()
    };
    let (edges, probes) = join_in(dir.path(), &FILES, &intel, "api/schema.graphqls");
    assert_eq!((edges, probes.contains("api")), (Vec::new(), false));
}

#[test]
fn a_file_that_is_not_graphql_joins_nothing() {
    let dir = project();
    let (edges, _) = join_in(dir.path(), &FILES, &CodeIntelConfig::default(), "api/readme.md");
    assert_eq!(edges, []);
}
