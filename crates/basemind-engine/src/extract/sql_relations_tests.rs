//! SQL relations: the tables a query, view or function body reads or writes, and the objects
//! `ALTER`, `DROP` and `TRUNCATE` change. Each is a call site whose callee is the object reference
//! as written, so a schema-qualified `a.users` and `b.users` stay apart.

use super::l2::extract_l2;

fn callees(source: &str) -> Vec<String> {
    extract_l2("sql", source.as_bytes())
        .expect("l2")
        .calls
        .into_iter()
        .map(|call| call.callee)
        .collect()
}

#[test]
fn a_view_body_reads_the_schema_qualified_table_it_names() {
    let source = "\
CREATE TABLE a.users (id int);\n\
CREATE TABLE b.users (id int);\n\
\n\
CREATE VIEW a.active AS SELECT * FROM a.users;\n\
\n\
CREATE VIEW b.active AS SELECT * FROM b.users;\n";
    assert_eq!(callees(source), ["a.users", "b.users"]);
}

#[test]
fn joins_inserts_updates_deletes_and_truncates_are_table_uses() {
    let source = "\
CREATE VIEW joined AS\n\
  SELECT u.id FROM a.users u JOIN b.users o ON u.id = o.id;\n\
INSERT INTO a.users (id) VALUES (1);\n\
UPDATE b.users SET id = 2 WHERE id = 1;\n\
DELETE FROM a.users WHERE id = 1;\n\
TRUNCATE TABLE b.users;\n";
    assert_eq!(
        callees(source),
        ["a.users", "b.users", "a.users", "b.users", "a.users", "b.users"]
    );
}

#[test]
fn a_function_or_procedure_body_reads_the_tables_it_names() {
    let source = "\
CREATE OR REPLACE FUNCTION public.count_users() RETURNS int AS $$\n\
BEGIN\n\
  RETURN (SELECT count(*) FROM a.users);\n\
END;\n\
$$ LANGUAGE plpgsql;\n\
\n\
CREATE PROCEDURE purge() LANGUAGE sql AS $$ DELETE FROM b.users $$;\n";
    assert_eq!(callees(source), ["a.users", "b.users"]);
}

#[test]
fn alter_and_drop_statements_use_the_object_they_change() {
    let source = "\
ALTER TABLE a.users ADD COLUMN name text;\n\
ALTER VIEW b.active RENAME TO b.old;\n\
ALTER SEQUENCE public.seq RESTART WITH 10;\n\
ALTER TYPE mood ADD VALUE 'ok';\n\
ALTER INDEX idx_users RENAME TO idx_users_2;\n\
ALTER SCHEMA app RENAME TO app2;\n\
DROP TABLE IF EXISTS a.users;\n\
DROP VIEW b.active;\n\
DROP TYPE mood;\n\
DROP INDEX idx_users;\n\
DROP SEQUENCE public.seq;\n";
    assert_eq!(
        callees(source),
        [
            "a.users",
            "b.active",
            "public.seq",
            "mood",
            "idx_users",
            "app",
            "a.users",
            "b.active",
            "mood",
            "idx_users",
            "public.seq",
        ]
    );
}

#[test]
fn a_create_statement_is_a_declaration_not_a_use_of_its_own_name() {
    let source = "CREATE TABLE a.users (id int);\nCREATE SCHEMA app;\nCREATE SEQUENCE public.seq;\n";
    assert_eq!(callees(source), Vec::<String>::new());
}

#[test]
fn an_alter_rename_does_not_use_the_replacement_name() {
    let source = "ALTER TABLE a.users RENAME TO c.users;\nALTER VIEW b.active RENAME TO b.old;\n";
    assert_eq!(callees(source), ["a.users", "b.active"]);
}

#[test]
fn an_alter_clause_uses_one_object_not_the_names_it_configures() {
    let source = "ALTER SEQUENCE s OWNED BY t.c;\nALTER INDEX idx SET TABLESPACE ts;\n";
    assert_eq!(callees(source), ["s", "idx"]);
}

#[test]
fn a_drop_index_keeps_its_schema() {
    let source = "DROP INDEX a.idx;\nDROP INDEX b.idx;\nDROP INDEX idx;\n";
    assert_eq!(callees(source), ["a.idx", "b.idx", "idx"]);
}

#[test]
fn a_cte_reference_is_not_a_use_of_a_table_of_that_name() {
    let source = "\
WITH users AS (SELECT * FROM a.accounts)\n\
SELECT * FROM users;\n";
    assert_eq!(callees(source), ["a.accounts"]);
}

#[test]
fn a_non_recursive_cte_body_still_names_the_table_it_shadows() {
    let source = "WITH users AS (SELECT * FROM users) SELECT * FROM users;";
    assert_eq!(callees(source), ["users"]);
}

#[test]
fn a_recursive_cte_body_names_the_cte() {
    let source = "WITH RECURSIVE users AS (SELECT * FROM users) SELECT * FROM users;";
    assert_eq!(callees(source), Vec::<String>::new());
}

#[test]
fn a_reference_before_a_non_recursive_binding_is_a_table_use() {
    let source = "WITH x AS (SELECT * FROM users), users AS (SELECT * FROM a.accounts) SELECT * FROM x;";
    assert_eq!(callees(source), ["users", "a.accounts"]);
}

#[test]
fn an_unquoted_cte_name_matches_regardless_of_case() {
    let source = "WITH users AS (SELECT * FROM a.accounts) SELECT * FROM USERS;";
    assert_eq!(callees(source), ["a.accounts"]);
}

#[test]
fn a_quoted_cte_name_keeps_its_case() {
    let source = "WITH \"Users\" AS (SELECT * FROM a.accounts) SELECT * FROM \"Users\";";
    assert_eq!(callees(source), ["a.accounts"]);
}

#[test]
fn a_write_target_is_a_table_even_when_a_cte_has_its_name() {
    let source = "WITH users AS (SELECT 1 AS id) INSERT INTO users SELECT * FROM users;";
    assert_eq!(callees(source), ["users"]);
}

#[test]
fn update_delete_and_truncate_targets_are_tables() {
    let source = "\
WITH users AS (SELECT 1 AS id) UPDATE users SET id = 2;\n\
WITH users AS (SELECT 1 AS id) DELETE FROM users WHERE id = 1;\n\
WITH users AS (SELECT 1 AS id) TRUNCATE users;\n";
    assert_eq!(callees(source), ["users", "users", "users"]);
}
