use super::*;

fn site(path: &str, line: u32, column: u32) -> Site {
    Site {
        path: path.to_string(),
        line,
        column,
    }
}

const SWIFT_DUMP: &str = "\
/repo/Sources/Lib.swift:
3:8 | struct/Swift | Foo | s:3Lib3FooV | <no-ir-name> | Def | rel: 0
4:9 | instance-method/Swift | bar() | s:3Lib3FooV3baryyF | <no-ir-name> | Def,RelChild | rel: 1
/repo/Sources/main.swift:
1:8 | module/Swift | Lib | s:Lib | <no-ir-name> | Ref | rel: 0
2:5 | struct/Swift | Foo | s:3Lib3FooV | <no-ir-name> | Ref | rel: 0
3:7 | instance-method/Swift | bar() | s:3Lib3FooV3baryyF | <no-ir-name> | Ref,Call | rel: 0
4:1 | struct/Swift | String | s:SS | <no-ir-name> | Ref | rel: 0
";

#[test]
fn a_reference_binds_to_the_definition_of_its_usr_in_another_file() {
    let dump = parse_dump(SWIFT_DUMP);
    assert_eq!(dump.malformed, 0);
    assert_eq!(
        dump.edges,
        [
            SiteEdge {
                use_site: site("/repo/Sources/main.swift", 2, 5),
                def_site: site("/repo/Sources/Lib.swift", 3, 8),
            },
            SiteEdge {
                use_site: site("/repo/Sources/main.swift", 3, 7),
                def_site: site("/repo/Sources/Lib.swift", 4, 9),
            },
        ]
    );
}

#[test]
fn a_usr_with_no_site_in_the_store_yields_no_edge() {
    let dump = parse_dump(SWIFT_DUMP);
    assert!(
        dump.edges
            .iter()
            .all(|edge| edge.use_site.line != 4 && edge.use_site.line != 1)
    );
}

#[test]
fn an_objective_c_interface_declaration_serves_as_definition_when_none_is_indexed() {
    let dump = parse_dump(
        "/repo/Foo.h:\n\
         1:12 | class/ObjC | Foo | c:objc(cs)Foo | _OBJC_CLASS_$_Foo | Decl | rel: 0\n\
         /repo/main.m:\n\
         5:3 | class/ObjC | Foo | c:objc(cs)Foo | _OBJC_CLASS_$_Foo | Ref | rel: 0\n",
    );
    assert_eq!(
        dump.edges,
        [SiteEdge {
            use_site: site("/repo/main.m", 5, 3),
            def_site: site("/repo/Foo.h", 1, 12),
        }]
    );
}

#[test]
fn a_definition_wins_over_declarations_and_each_site_is_kept() {
    let dump = parse_dump(
        "/repo/Foo.h:\n\
         1:12 | class/ObjC | Foo | c:objc(cs)Foo | _OBJC_CLASS_$_Foo | Decl | rel: 0\n\
         /repo/Foo.m:\n\
         2:17 | class/ObjC | Foo | c:objc(cs)Foo | _OBJC_CLASS_$_Foo | Def | rel: 0\n\
         /repo/main.m:\n\
         5:3 | class/ObjC | Foo | c:objc(cs)Foo | _OBJC_CLASS_$_Foo | Ref | rel: 0\n",
    );
    assert_eq!(
        dump.edges,
        [SiteEdge {
            use_site: site("/repo/main.m", 5, 3),
            def_site: site("/repo/Foo.m", 2, 17),
        }]
    );
}

#[test]
fn an_implicit_reference_is_not_an_edge() {
    let dump = parse_dump(
        "/repo/a.swift:\n\
         1:8 | struct/Swift | Foo | s:3FooV | <no-ir-name> | Def | rel: 0\n\
         2:1 | struct/Swift | Foo | s:3FooV | <no-ir-name> | Ref,Impl | rel: 0\n",
    );
    assert!(dump.edges.is_empty());
    assert_eq!(dump.malformed, 0);
}

#[test]
fn occurrence_lines_that_cannot_be_read_are_counted() {
    let dump = parse_dump(
        "1:1 | struct/Swift | Foo | s:3FooV | <no-ir-name> | Def | rel: 0\n\
         /repo/a.swift:\n\
         x:1 | struct/Swift | Foo | s:3FooV | <no-ir-name> | Def | rel: 0\n\
         3:1 | struct/Swift | Foo |  | <no-ir-name> | Def | rel: 0\n\
         4:1 | struct/Swift | Foo | s:3FooV | <no-ir-name> | Unknown | rel: 0\n",
    );
    assert!(dump.edges.is_empty());
    assert_eq!(dump.malformed, 4);
}

#[test]
fn a_declaration_repeated_past_the_cap_keeps_the_first_sites() {
    let mut text = String::from("/repo/a.h:\n");
    for line in 1..=20 {
        text.push_str(&format!("{line}:1 | function/C | f | c:@F@f | _f | Decl | rel: 0\n"));
    }
    text.push_str("/repo/b.c:\n1:1 | function/C | f | c:@F@f | _f | Ref,Call | rel: 0\n");
    let dump = parse_dump(&text);
    assert_eq!(dump.edges.len(), MAX_SITES_PER_USR);
    assert_eq!(dump.edges[0].def_site, site("/repo/a.h", 1, 1));
}

#[test]
fn the_roles_clang_prints_are_all_read() {
    let dump = parse_dump(
        "/repo/a.c:\n\
         1:6 | function/C | foo | c:@F@foo | _foo | Def | rel: 0\n\
         5:3 | function/C | foo | c:@F@foo | _foo | Ref,Call,RelCall,RelCont | rel: 1\n\
         \x20   RelCall,RelCont | goo | c:@F@goo\n\
         6:3 | function/C | foo | c:@F@foo | _foo | Ref,Writ,Dyn,Addr,Read,RelCont | rel: 1\n\
         \x20   RelCont | goo | c:@F@goo\n",
    );
    assert_eq!(dump.malformed, 0);
    assert_eq!(dump.edges.len(), 2);
    assert_eq!(dump.edges[0].use_site, site("/repo/a.c", 5, 3));
    assert_eq!(dump.edges[1].use_site, site("/repo/a.c", 6, 3));
}

#[test]
fn the_relation_lines_under_an_occurrence_are_not_malformed_occurrences() {
    let dump = parse_dump(
        "/repo/a.m:\n\
         1:12 | class/ObjC | Base | c:objc(cs)Base | _OBJC_CLASS_$_Base | Def | rel: 0\n\
         3:12 | class/ObjC | Sub | c:objc(cs)Sub | _OBJC_CLASS_$_Sub | Def,RelBase | rel: 1\n\
         \x20   RelBase | Base | c:objc(cs)Base\n",
    );
    assert_eq!(dump.malformed, 0);
}

#[test]
fn the_checked_in_store_dump_yields_the_swift_and_objective_c_edges() {
    let dump = parse_dump(include_str!(
        "../../../../../tests/fixtures/external_index/indexstore/dump.txt"
    ));
    assert_eq!(dump.malformed, 0);
    assert_eq!(
        dump.edges,
        [
            SiteEdge {
                use_site: site("/repo/Sources/App/main.swift", 3, 9),
                def_site: site("/repo/Sources/Lib/Greeter.swift", 3, 8),
            },
            SiteEdge {
                use_site: site("/repo/Sources/App/main.swift", 4, 7),
                def_site: site("/repo/Sources/Lib/Greeter.swift", 4, 10),
            },
            SiteEdge {
                use_site: site("/repo/Sources/ObjC/use.m", 6, 3),
                def_site: site("/repo/Sources/ObjC/Widget.h", 2, 12),
            },
        ]
    );
}
