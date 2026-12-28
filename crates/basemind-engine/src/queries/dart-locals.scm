;; section: locals
;;
;; Intra-file scope resolution for Dart, the fallback until a stack-graph ruleset resolves it.
;; Standard tree-sitter `locals` capture convention: `@local.scope` marks a lexical scope,
;; `@local.definition[.*]` a binding, `@local.reference` a use. A definition captured as `...outer`
;; binds in the scope around the node it is captured in (a function's name lies inside its own
;; scope). `@local.scope.start` with `@local.scope.end` is one scope from the first node to the
;; second, for sibling nodes such as a catch clause and its block. `@local.ignore` marks an
;; identifier that is no lexical reference. Consumed by `crate::extract::locals`.
;;
;; The binding layout follows nvim-treesitter's `queries/dart/locals.scm`
;; (Apache-2.0; see ATTRIBUTIONS.md).
;;
;; Limits of nearest-enclosing binding: a name is visible in the whole of its scope, overloads and
;; named constructors are not distinguished, and a bodiless signature inside a `class` binds its
;; parameters in a scope of its own.

;; scopes: blocks, function and method declarations, closures, loops, switch cases, and catch clauses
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
(function_declaration) @local.scope
(method_declaration) @local.scope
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
(unconditional_assignable_selector (assignable_operator) . (identifier) @local.ignore)
(conditional_assignable_selector (assignable_operator) . (identifier) @local.ignore)
(label (identifier) @local.ignore)
