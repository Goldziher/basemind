;; section: locals
;;
;; Intra-file scope resolution for Kotlin, the fallback until a stack-graph ruleset resolves it.
;; Standard tree-sitter `locals` capture convention: `@local.scope` marks a lexical scope,
;; `@local.definition[.*]` a binding, `@local.reference` a use. A definition captured as `...outer`
;; binds in the scope around the node it is captured in (a declaration's name lies inside the
;; declaration's own range). `@local.ignore` marks an identifier that is no lexical reference.
;; Consumed by `crate::extract::locals`.
;;
;; Written for basemind against the grammar pinned in grammar_pins.json; every node type was
;; checked against that grammar's node-types.json. The binding layout (scopes, parameters,
;; variables, imports) follows nvim-treesitter's `queries/kotlin/locals.scm` (Apache-2.0; see
;; ATTRIBUTIONS.md).
;;
;; Limits of nearest-enclosing binding: the grammar has no field names, so a member reached through
;; a receiver is ignored by position (`a.b` binds `a` only), an implicit `it` is not bound, a name
;; is visible in the whole of its scope, and overloads are one name.

;; scopes
(function_declaration) @local.scope
(anonymous_function) @local.scope
(lambda_literal) @local.scope
(class_declaration) @local.scope
(object_declaration) @local.scope
(secondary_constructor) @local.scope
(control_structure_body) @local.scope
(catch_block) @local.scope
(for_statement) @local.scope
(when_expression) @local.scope

;; declarations, bound in the scope they are written in
(function_declaration (simple_identifier) @local.definition.function.outer)
(class_declaration (type_identifier) @local.definition.type.outer)
(object_declaration (type_identifier) @local.definition.type.outer)
(type_alias (type_identifier) @local.definition.type)
(enum_entry (simple_identifier) @local.definition.constant)
(type_parameter (type_identifier) @local.definition.type)

;; parameters
(parameter . (simple_identifier) @local.definition.parameter)
(class_parameter . (simple_identifier) @local.definition.parameter)
(class_parameter (binding_pattern_kind) . (simple_identifier) @local.definition.parameter)
(lambda_parameters (variable_declaration (simple_identifier) @local.definition.parameter))

;; variables: `val` and `var` properties, destructuring, `for` and `when` subjects, `catch`
(variable_declaration . (simple_identifier) @local.definition.var)
(catch_block . (simple_identifier) @local.definition.var)

;; imports: the last segment of the path, or its alias
(import_header (identifier (simple_identifier) @local.definition.import .) .)
(import_alias (type_identifier) @local.definition.import)

;; references
(simple_identifier) @local.reference
(type_identifier) @local.reference
(navigation_suffix (simple_identifier) @local.ignore)
