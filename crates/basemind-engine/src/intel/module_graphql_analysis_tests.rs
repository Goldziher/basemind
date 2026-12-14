use super::*;

const QUERY: &str = "type Query {\n  user(id: ID!): User\n  search(term: String): [SearchResult!]!\n}\n";
const USER: &str = "interface Node { id: ID! }\n\
type User implements Node @owned(by: \"team\") {\n  id: ID!\n  name: String\n  friends(first: Int, kind: FriendKind): [User!]!\n}\n\
union SearchResult = User | Group\n\
enum FriendKind { CLOSE }\n\
directive @owned(by: String) on OBJECT\n";
const GROUP: &str = "type Group { title: String }\nextend type User @owned { nickname: String }\n";
const DOCUMENT: &str = "query Find($id: ID!, $kind: FriendKind) {\n  user(id: $id) {\n    name\n    friends(first: 3, kind: $kind) {\n      ...Brief\n    }\n    ... on User { nickname }\n  }\n  search(term: \"a\") { ... on Group { title } }\n  user(id: $id) { missing }\n}\n";
const FRAGMENTS: &str = "fragment Brief on User {\n  id\n  name\n}\n";

fn at(text: &str, needle: &str) -> u32 {
    u32::try_from(text.find(needle).unwrap_or_else(|| panic!("{needle:?} is in the text"))).unwrap()
}

fn analysis(files: &[(&str, &str)]) -> Analysis {
    Analysis::build(
        files
            .iter()
            .map(|(path, text)| (path.to_string(), text.to_string()))
            .collect(),
    )
}

fn edge(use_start: u32, def: &str, def_start: u32) -> JoinedEdge {
    JoinedEdge {
        use_start,
        def: def.to_string(),
        def_start,
    }
}

fn schema() -> Analysis {
    analysis(&[
        ("s/query.graphqls", QUERY),
        ("s/user.graphqls", USER),
        ("s/group.graphqls", GROUP),
    ])
}

#[test]
fn a_field_type_binds_to_its_definition_in_another_file() {
    let edges = schema().edges_for("s/query.graphqls");
    assert_eq!(
        edges,
        [
            edge(at(QUERY, "User\n"), "s/user.graphqls", at(USER, "User implements")),
            edge(at(QUERY, "SearchResult"), "s/user.graphqls", at(USER, "SearchResult =")),
        ]
    );
}

#[test]
fn interfaces_unions_directives_and_argument_types_bind_across_files() {
    let edges = schema().edges_for("s/user.graphqls");
    assert_eq!(
        edges,
        [edge(at(USER, "Group\n"), "s/group.graphqls", at(GROUP, "Group {"))]
    );
}

#[test]
fn an_extension_binds_its_name_and_its_directives() {
    let edges = schema().edges_for("s/group.graphqls");
    assert_eq!(
        edges,
        [
            edge(at(GROUP, "User @owned"), "s/user.graphqls", at(USER, "User implements")),
            edge(at(GROUP, "owned"), "s/user.graphqls", at(USER, "owned(by: String)")),
        ]
    );
}

#[test]
fn an_operation_binds_selections_arguments_fragments_and_types() {
    let analysis = analysis(&[
        ("s/query.graphqls", QUERY),
        ("s/user.graphqls", USER),
        ("s/group.graphqls", GROUP),
        ("q/find.graphql", DOCUMENT),
        ("q/brief.graphql", FRAGMENTS),
    ]);
    let expected = [
        edge(at(DOCUMENT, "FriendKind)"), "s/user.graphqls", at(USER, "FriendKind {")),
        edge(
            at(DOCUMENT, "user(id: $id) {\n    name"),
            "s/query.graphqls",
            at(QUERY, "user(id"),
        ),
        edge(
            at(DOCUMENT, "id: $id) {\n    name"),
            "s/query.graphqls",
            at(QUERY, "id: ID!"),
        ),
        edge(at(DOCUMENT, "name\n"), "s/user.graphqls", at(USER, "name: String")),
        edge(at(DOCUMENT, "friends"), "s/user.graphqls", at(USER, "friends")),
        edge(at(DOCUMENT, "first: 3"), "s/user.graphqls", at(USER, "first: Int")),
        edge(
            at(DOCUMENT, "kind: $kind"),
            "s/user.graphqls",
            at(USER, "kind: FriendKind"),
        ),
        edge(at(DOCUMENT, "Brief"), "q/brief.graphql", at(FRAGMENTS, "Brief")),
        edge(
            at(DOCUMENT, "User { nickname"),
            "s/user.graphqls",
            at(USER, "User implements"),
        ),
        edge(at(DOCUMENT, "nickname"), "s/group.graphqls", at(GROUP, "nickname")),
        edge(at(DOCUMENT, "search"), "s/query.graphqls", at(QUERY, "search")),
        edge(at(DOCUMENT, "term:"), "s/query.graphqls", at(QUERY, "term:")),
        edge(at(DOCUMENT, "Group {"), "s/group.graphqls", at(GROUP, "Group {")),
        edge(at(DOCUMENT, "title"), "s/group.graphqls", at(GROUP, "title")),
        edge(
            at(DOCUMENT, "user(id: $id) { missing"),
            "s/query.graphqls",
            at(QUERY, "user(id"),
        ),
        edge(
            at(DOCUMENT, "id: $id) { missing"),
            "s/query.graphqls",
            at(QUERY, "id: ID!"),
        ),
    ];
    let mut expected = expected.to_vec();
    expected.sort_unstable();
    assert_eq!(analysis.edges_for("q/find.graphql"), expected);
}

#[test]
fn a_fragment_type_condition_selects_on_that_type() {
    let edges = schema_with_fragment().edges_for("q/brief.graphql");
    assert_eq!(
        edges,
        [
            edge(at(FRAGMENTS, "User {"), "s/user.graphqls", at(USER, "User implements")),
            edge(at(FRAGMENTS, "id\n"), "s/user.graphqls", at(USER, "id: ID!\n  name")),
            edge(at(FRAGMENTS, "name"), "s/user.graphqls", at(USER, "name: String")),
        ]
    );
}

fn schema_with_fragment() -> Analysis {
    analysis(&[
        ("s/query.graphqls", QUERY),
        ("s/user.graphqls", USER),
        ("s/group.graphqls", GROUP),
        ("q/brief.graphql", FRAGMENTS),
    ])
}

#[test]
fn a_reference_inside_its_own_file_makes_no_edge() {
    let one = "type Query { me: Me }\ntype Me { id: ID! }\n";
    assert_eq!(analysis(&[("a.graphqls", one)]).edges_for("a.graphqls"), []);
}

#[test]
fn an_unknown_field_or_type_binds_to_nothing() {
    let document = "query { nope { id } }\n";
    let analysis = analysis(&[("s/query.graphqls", QUERY), ("q.graphql", document)]);
    assert_eq!(analysis.edges_for("q.graphql"), []);
}

#[test]
fn a_file_with_a_syntax_error_still_contributes_the_definitions_before_it() {
    let broken = "type Thing { id: ID! }\ntype Broken {{{\n";
    let user = "type Holder { thing: Thing }\n";
    let analysis = analysis(&[("a.graphqls", broken), ("b.graphqls", user)]);
    assert_eq!(
        analysis.edges_for("b.graphqls"),
        [edge(at(user, "Thing }"), "a.graphqls", at(broken, "Thing {"))]
    );
}

#[test]
fn a_type_known_only_by_an_extension_binds_to_the_first_extension() {
    let first = "extend type Only { a: Int }\n";
    let second = "extend type Only { b: Int }\ntype Query { only: Only }\n";
    let analysis = analysis(&[("a.graphqls", first), ("b.graphqls", second)]);
    assert_eq!(
        analysis.edges_for("b.graphqls"),
        [
            edge(at(second, "Only {"), "a.graphqls", at(first, "Only")),
            edge(at(second, "Only }"), "a.graphqls", at(first, "Only")),
        ]
    );
}

#[test]
fn a_path_outside_the_root_has_no_edges() {
    assert_eq!(schema().edges_for("elsewhere.graphql"), []);
}

#[test]
fn the_parser_outcome_names_why_a_file_is_degraded() {
    assert_eq!(parse_outcome(b"type A { id: ID! }\n"), Ok(()));
    assert_eq!(parse_outcome(b"type A {{{\n"), Err(DegradedReason::Error));
    assert_eq!(parse_outcome(&[0xff, 0xfe]), Err(DegradedReason::NonUtf8));
}
