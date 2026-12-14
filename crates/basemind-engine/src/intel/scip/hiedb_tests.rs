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
    for fragment in ["FROM refs", "JOIN mods", "JOIN defs", "d.occ = r.occ", "is_real = 1"] {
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
