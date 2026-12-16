use super::*;

#[test]
fn a_row_is_a_use_site_and_a_definition_site() {
    let rows = parse_rows("src/Main.hs\t7\t12\tsrc/Lib.hs\t3\t1\n");
    assert_eq!(
        rows,
        Rows {
            edges: vec![SiteEdge {
                use_site: Site {
                    path: "src/Main.hs".to_string(),
                    line: 7,
                    column: 12
                },
                def_site: Site {
                    path: "src/Lib.hs".to_string(),
                    line: 3,
                    column: 1
                },
            }],
            malformed: 0,
        }
    );
}

#[test]
fn rows_that_are_not_six_columns_of_path_and_numbers_are_counted_not_guessed() {
    let text = "a.hs\t1\t1\tb.hs\t2\t2\n\
                a.hs\t1\t1\tb.hs\t2\n\
                a.hs\tone\t1\tb.hs\t2\t2\n\
                \t1\t1\tb.hs\t2\t2\n\
                a.hs\t1\t1\tb.hs\t2\t2\textra\n\
                \n";
    let rows = parse_rows(text);
    assert_eq!(rows.edges.len(), 1);
    assert_eq!(rows.malformed, 4);
}

#[test]
fn the_query_reads_only_and_joins_the_three_hiedb_tables() {
    for fragment in [
        "FROM refs",
        "JOIN mods",
        "JOIN defs",
        "d.occ = r.occ",
        "is_real = 1",
        "r.is_generated = 0",
    ] {
        assert!(QUERY.contains(fragment), "{fragment}");
    }
    for forbidden in ["INSERT", "UPDATE", "DELETE", "DROP", "ATTACH"] {
        assert!(!QUERY.contains(forbidden), "{forbidden}");
    }
}

#[test]
fn an_unreadable_database_is_an_error_not_an_empty_result() {
    let dir = tempfile::tempdir().expect("tempdir");
    let missing = dir.path().join("none.hiedb");
    assert!(read_edges(&missing, Duration::from_secs(10)).is_err());
}

const HIEDB_SCHEMA: &str = "\
CREATE TABLE mods (hieFile TEXT NOT NULL PRIMARY KEY ON CONFLICT REPLACE, mod TEXT NOT NULL, \
unit TEXT NOT NULL, is_boot BOOL NOT NULL, hs_src TEXT UNIQUE ON CONFLICT REPLACE, is_real BOOL NOT NULL, \
hash TEXT NOT NULL UNIQUE ON CONFLICT REPLACE, CONSTRAINT modid UNIQUE (mod, unit, is_boot) ON CONFLICT REPLACE);\
CREATE TABLE refs (hieFile TEXT NOT NULL, occ TEXT NOT NULL, mod TEXT NOT NULL, unit TEXT NOT NULL, \
sl INTEGER NOT NULL, sc INTEGER NOT NULL, el INTEGER NOT NULL, ec INTEGER NOT NULL, is_generated BOOLEAN NOT NULL);\
CREATE TABLE defs (hieFile TEXT NOT NULL, occ TEXT NOT NULL, sl INTEGER NOT NULL, sc INTEGER NOT NULL, \
el INTEGER NOT NULL, ec INTEGER NOT NULL, PRIMARY KEY(hieFile, occ));";

/// Build a database with `hiedb`'s own table definitions (`HieDb.Create`) and run [`read_edges`] on it.
fn read_fixture(rows: &str) -> Rows {
    let dir = tempfile::tempdir().expect("tempdir");
    let db = dir.path().join("fixture.hiedb");
    let status = std::process::Command::new(SQLITE)
        .arg(&db)
        .arg(format!("{HIEDB_SCHEMA}{rows}"))
        .status()
        .expect("sqlite3 is on PATH");
    assert!(status.success(), "building the fixture database");
    read_edges(&db, Duration::from_secs(30)).expect("read")
}

const MODULES: &str = "\
INSERT INTO mods VALUES ('Lib.hie','Lib','main',0,'src/Lib.hs',1,'h1'),\
('Main.hie','Main','main',0,'src/Main.hs',1,'h2'),('Base.hie','Base','base',0,NULL,0,'h3');\
INSERT INTO defs VALUES ('Lib.hie','v:foo',3,1,3,4);";

#[test]
fn a_use_is_joined_to_its_definition_in_a_database_of_hiedbs_own_schema() {
    let rows = read_fixture(&format!(
        "{MODULES}INSERT INTO refs VALUES ('Main.hie','v:foo','Lib','main',7,12,7,15,0);"
    ));
    assert_eq!(rows.malformed, 0);
    assert_eq!(
        rows.edges,
        vec![SiteEdge {
            use_site: Site {
                path: "src/Main.hs".to_string(),
                line: 7,
                column: 12
            },
            def_site: Site {
                path: "src/Lib.hs".to_string(),
                line: 3,
                column: 1
            },
        }]
    );
}

#[test]
fn a_generated_use_and_a_use_of_a_name_defined_outside_the_database_yield_no_edge() {
    let rows = read_fixture(&format!(
        "{MODULES}INSERT INTO refs VALUES ('Main.hie','v:foo','Lib','main',8,3,8,6,1),\
         ('Main.hie','v:map','Base','base',9,3,9,6,0);"
    ));
    assert_eq!(rows, Rows::default());
}

#[test]
fn the_checked_in_project_database_yields_its_two_cross_module_edges() {
    let dir = tempfile::tempdir().expect("tempdir");
    let db = dir.path().join("project.hiedb");
    let sql = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../tests/fixtures/external_index/hiedb/project.sql"
    );
    let status = std::process::Command::new(SQLITE)
        .arg(&db)
        .arg(format!(".read {sql}"))
        .status()
        .expect("sqlite3 is on PATH");
    assert!(status.success(), "loading the fixture database");
    let mut edges = read_edges(&db, Duration::from_secs(30)).expect("read").edges;
    edges.sort_by_key(|edge| (edge.use_site.line, edge.use_site.column));
    let pair = |use_line, use_col, def_path: &str, def_line, def_col| SiteEdge {
        use_site: Site {
            path: "app/Main.hs".to_string(),
            line: use_line,
            column: use_col,
        },
        def_site: Site {
            path: def_path.to_string(),
            line: def_line,
            column: def_col,
        },
    };
    assert_eq!(
        edges,
        vec![pair(7, 12, "src/Lib.hs", 5, 1), pair(8, 20, "src/Lib.hs", 9, 6)]
    );
}
