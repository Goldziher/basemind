;; section: locals
;;
;; Intra-file scope resolution for Dart, the fallback until a stack-graph ruleset resolves it.
;; Standard tree-sitter `locals` capture convention: `@local.scope` marks a lexical scope,
;; `@local.definition[.*]` a binding, `@local.reference` a use. A definition captured as `...outer`
;; binds in the scope around the node it is captured in (a function's name lies inside its own
;; scope). `@local.scope.start` with `@local.scope.end` is one scope from the first node to the
;; second: the grammar makes a function's signature and its body siblings. `@local.ignore` marks an
;; identifier that is no lexical reference. Consumed by `crate::extract::locals`.
;;
;; Written for basemind against the grammar pinned in grammar_pins.json; every node type and field
;; was checked against that grammar's node-types.json. The binding layout follows nvim-treesitter's
;; `queries/dart/locals.scm` (Apache-2.0; see ATTRIBUTIONS.md).
;;
;; Limits of nearest-enclosing binding: a name is visible in the whole of its scope, overloads and
;; named constructors are not distinguished, and a bodiless signature inside a `class` binds its
;; parameters in a scope of its own.

;; scopes: a block, a closure, a loop, a `switch` case, the signature with the body that
;; follows it and the `catch` clause with its block
(block) @local.scope
(function_expression) @local.scope
(lambda_expression) @local.scope
(for_statement) @local.scope
(switch_statement_case) @local.scope
(if_statement) @local.scope
(class_definition) @local.scope
(enum_declaration) @local.scope
(mixin_declaration) @local.scope
(extension_declaration) @local.scope
(try_statement (catch_clause) @local.scope.start . (block) @local.scope.end)
(program (function_signature) @local.scope.start . (function_body) @local.scope.end)
(class_body (method_signature) @local.scope.start . (function_body) @local.scope.end)
(extension_body (method_signature) @local.scope.start . (function_body) @local.scope.end)
(declaration (function_signature) @local.scope)
(declaration (constructor_signature) @local.scope .)
(declaration (constructor_signature) @local.scope.start . (initializers) @local.scope.end)

;; declarations, bound in the scope they are written in
(function_signature name: (identifier) @local.definition.function.outer)
(getter_signature name: (identifier) @local.definition.method.outer)
(setter_signature name: (identifier) @local.definition.method.outer)
(class_definition name: (identifier) @local.definition.type.outer)
(enum_declaration name: (identifier) @local.definition.type.outer)
(mixin_declaration (identifier) @local.definition.type.outer)
(extension_declaration name: (identifier) @local.definition.type.outer)
(type_alias . (type_identifier) @local.definition.type)
(type_parameter (type_identifier) @local.definition.type)
(enum_constant name: (identifier) @local.definition.constant)

;; parameters
(formal_parameter (identifier) @local.definition.parameter)

;; variables: locals, fields, top-level variables, `for` and `catch` variables, patterns
(initialized_variable_definition name: (identifier) @local.definition.var)
(initialized_identifier . (identifier) @local.definition.var)
(static_final_declaration . (identifier) @local.definition.var)
(for_loop_parts name: (identifier) @local.definition.var)
(catch_parameters (identifier) @local.definition.var)
(variable_pattern (identifier) @local.definition.var)

;; imports with a prefix
(import_specification (identifier) @local.definition.import)

;; references
(identifier) @local.reference
(type_identifier) @local.reference
(unconditional_assignable_selector (identifier) @local.ignore)
(conditional_assignable_selector (identifier) @local.ignore)
(label (identifier) @local.ignore)
