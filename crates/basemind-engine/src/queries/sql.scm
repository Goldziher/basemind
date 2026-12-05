;; section: symbols
;;
;; Top-level `CREATE` statements are the declarations. The name is the unqualified object name
;; (`users` of `public.users`); the signature is the statement header, cut before the column list,
;; the `AS` clause or the body (`CREATE TABLE IF NOT EXISTS public.users`).

;; `CREATE TABLE`
(program
  (statement
    (create_table (object_reference name: (identifier) @symbol.name)) @symbol.struct))

;; `CREATE VIEW` and `CREATE MATERIALIZED VIEW`
(program
  (statement
    [(create_view (object_reference name: (identifier) @symbol.name))
     (create_materialized_view (object_reference name: (identifier) @symbol.name))] @symbol.type))

;; `CREATE TYPE`
(program
  (statement
    (create_type (object_reference name: (identifier) @symbol.name)) @symbol.type))

;; `CREATE FUNCTION` and `CREATE PROCEDURE`
(program
  (statement
    [(create_function (object_reference name: (identifier) @symbol.name))
     (create_procedure (object_reference name: (identifier) @symbol.name))] @symbol.function))

;; `CREATE INDEX <name> ON <table>`; an index without a name has nothing to find it by.
(program
  (statement
    (create_index column: (identifier) @symbol.name) @symbol.variable))

;; `CREATE TRIGGER`
(program
  (statement
    (create_trigger (keyword_trigger) . (object_reference name: (identifier) @symbol.name)) @symbol.function))

;; `CREATE SEQUENCE`
(program
  (statement
    (create_sequence (object_reference name: (identifier) @symbol.name)) @symbol.variable))

;; `CREATE SCHEMA`
(program
  (statement
    (create_schema (identifier) @symbol.name) @symbol.namespace))

;; section: calls
;;
;; A statement that names a table, view, sequence, type or function uses it: what a query reads or
;; writes (`FROM`, `JOIN`, `INSERT`, `UPDATE`, `DELETE`, `TRUNCATE`) and the object an `ALTER` or
;; `DROP` changes. The callee is the object reference as written, so a schema-qualified `a.users`
;; and `b.users` are uses of two objects, not one; an `ALTER` clause's replacement name is not a
;; use.

;; The relations a query reads, and the table `UPDATE` or `DELETE ... USING` names.
(relation (object_reference) @call.callee @call.range)

;; `DELETE FROM <table>`: the target is a direct child of the statement's `from`.
(from (object_reference) @call.callee @call.range)

;; `INSERT INTO <table>`.
(insert (object_reference) @call.callee @call.range)

;; `TRUNCATE [TABLE] <table>, ...`.
(statement
  (keyword_truncate)
  (object_reference) @call.callee @call.range)

;; `ALTER <object> <name>`.
(alter_table (object_reference) @call.callee @call.range)
(alter_view (object_reference) @call.callee @call.range)
(alter_materialized_view (object_reference) @call.callee @call.range)
(alter_sequence
  (keyword_sequence) . (object_reference) @call.callee @call.range)
(alter_sequence
  (keyword_sequence) (keyword_if) (keyword_exists) . (object_reference) @call.callee @call.range)
(alter_type
  (keyword_type) . (identifier) @call.callee @call.range)
(alter_index
  (keyword_index) . (identifier) @call.callee @call.range)
(alter_index
  (keyword_index) (keyword_if) (keyword_exists) . (identifier) @call.callee @call.range)
(alter_schema
  (keyword_schema) . (identifier) @call.callee @call.range)

;; `DROP <object> <name>`.
(drop_table (object_reference) @call.callee @call.range)
(drop_view (object_reference) @call.callee @call.range)
(drop_materialized_view (object_reference) @call.callee @call.range)
(drop_type (object_reference) @call.callee @call.range)
(drop_sequence (object_reference) @call.callee @call.range)
(drop_function (object_reference) @call.callee @call.range)
(drop_procedure (object_reference) @call.callee @call.range)
;; `DROP INDEX [schema.]<name>`: the callee is the qualified name, so `a.idx` and `b.idx` stay apart.
(drop_index schema: (identifier) @call.qualifier name: (identifier) @call.callee @call.range)
(drop_index !schema name: (identifier) @call.callee @call.range)
(drop_schema (identifier) @call.callee @call.range)
