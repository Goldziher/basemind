//! The sqlparser pass over SQL: normalized relation names, the relations tree-sitter misses, the
//! tree-sitter fallback for a statement sqlparser rejects, and the statement kinds.

use super::l2::extract_l2;
use super::sql_ast::{Options, StatementKind, analyze};

fn callees(source: &str) -> Vec<String> {
    extract_l2("sql", source.as_bytes())
        .expect("l2")
        .calls
        .into_iter()
        .map(|call| call.callee)
        .collect()
}

fn whole(source: &str) -> Vec<(usize, usize)> {
    vec![(0, source.len())]
}

#[test]
fn quoting_and_case_variants_of_a_relation_are_one_name() {
    let source = "SELECT * FROM \"auth\".Users;\nSELECT * FROM AUTH.users;\n";
    assert_eq!(callees(source), ["auth.users", "auth.users"]);
}

#[test]
fn a_quoted_postgres_name_keeps_its_case() {
    let source = "SELECT * FROM \"Auth\".\"Users\";\n";
    let options = Options {
        dialect: Some("postgres".into()),
        ..Options::default()
    };
    let analysis = analyze(source, &whole(source), &options);
    assert_eq!(analysis.statements[0].relations[0].name, "Auth.Users");
}

#[test]
fn a_quoted_mysql_name_folds_to_lower_case() {
    let source = "SELECT * FROM `Auth`.`Users`;\n";
    let analysis = analyze(source, &whole(source), &Options::default());
    assert_eq!(analysis.statements[0].relations[0].name, "auth.users");
}

#[test]
fn create_index_names_its_table() {
    let source = "CREATE INDEX idx_users_id ON Public.Users (id);\n";
    assert_eq!(callees(source), ["public.users"]);
}

#[test]
fn foreign_keys_name_the_table_they_reference() {
    let source = "CREATE TABLE orders (\n  id int,\n  user_id int REFERENCES Public.Users (id),\n  \
                  org_id int,\n  FOREIGN KEY (org_id) REFERENCES public.orgs (id)\n);\n";
    assert_eq!(callees(source), ["public.users", "public.orgs"]);
}

#[test]
fn a_created_table_is_a_definition_not_a_use() {
    assert!(callees("CREATE TABLE a.users (id int);\n").is_empty());
}

#[test]
fn a_cte_name_is_not_a_relation() {
    let source = "WITH recent AS (SELECT * FROM a.events) SELECT * FROM recent;\n";
    assert_eq!(callees(source), ["a.events"]);
}

#[test]
fn a_statement_sqlparser_rejects_keeps_its_tree_sitter_calls() {
    let source = "SELECT * FROM a.users;\nSELEC * FRM b.accounts;\nSELECT * FROM Public.Orders;\n";
    let calls = callees(source);
    assert!(calls.contains(&"a.users".to_string()), "{calls:?}");
    assert!(calls.contains(&"public.orders".to_string()), "{calls:?}");
}

#[test]
fn a_rejected_statement_is_counted() {
    let source = "SELECT 1;\nSELEC * FRM b.accounts;\n";
    let ranges = [(0, 9), (10, source.len() - 1)];
    let analysis = analyze(source, &ranges, &Options::default());
    assert_eq!(analysis.statements.len(), 1);
    assert_eq!(analysis.parse_failures, 1);
}

#[test]
fn a_statement_over_the_size_guard_is_left_to_tree_sitter() {
    let source = "SELECT * FROM a.users;\n";
    let options = Options {
        max_statement_bytes: 4,
        ..Options::default()
    };
    let analysis = analyze(source, &whole(source), &options);
    assert!(analysis.statements.is_empty());
    assert_eq!(analysis.parse_failures, 1);
}

#[test]
fn statement_kinds_are_reported() {
    let source = "SELECT 1;\nINSERT INTO t VALUES (1);\nDROP TABLE t;\nCREATE INDEX i ON t (a);\n";
    let ranges = [(0, 9), (10, 34), (36, 48), (50, source.len() - 1)];
    let kinds: Vec<_> = analyze(source, &ranges, &Options::default())
        .statements
        .into_iter()
        .map(|statement| statement.kind)
        .collect();
    assert_eq!(
        kinds,
        [
            StatementKind::Select,
            StatementKind::Insert,
            StatementKind::Drop,
            StatementKind::CreateIndex
        ]
    );
}
