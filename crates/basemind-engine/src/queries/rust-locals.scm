;; section: locals
;;
;; Intra-file scope resolution for Rust, the fallback until a stack-graph ruleset resolves it.
;; Standard tree-sitter `locals` capture convention: `@local.scope` marks a lexical scope,
;; `@local.definition[.*]` a binding, `@local.reference` a use. A definition captured as `...outer`
;; binds in the scope around the node it is captured in (an item's name lies inside the item's own
;; range). `@local.ignore` marks an identifier that is no lexical reference. Consumed by
;; `crate::extract::locals`.
;;
;; Adapted from nvim-treesitter's `queries/rust/locals.scm` (Apache-2.0; see ATTRIBUTIONS.md). The
;; node and field names were checked against the pinned grammar's node-types.json.
;;
;; Limits of nearest-enclosing binding: methods are not in lexical scope and are not bound (a call
;; through a path or a receiver is no lexical use), a name is visible in the whole of its scope (a
;; use before a later `let` of the same name binds to it), a bare lowercase identifier in a pattern
;; is a binding and an uppercase one a constant, and macro bodies are opaque token trees.

;; scopes
(block) @local.scope
(function_item) @local.scope
(closure_expression) @local.scope
(match_arm) @local.scope
(if_expression) @local.scope
(while_expression) @local.scope
(for_expression) @local.scope
(loop_expression) @local.scope
(struct_item) @local.scope
(enum_item) @local.scope
(union_item) @local.scope
(trait_item) @local.scope
(impl_item) @local.scope
(mod_item body: (declaration_list) @local.scope)

;; functions, bound in the scope they are declared in; a method (a function of an `impl` or a
;; trait) is not
(source_file (function_item name: (identifier) @local.definition.function.outer))
(block (function_item name: (identifier) @local.definition.function.outer))
(mod_item
  body: (declaration_list (function_item name: (identifier) @local.definition.function.outer)))

;; constants and statics
(source_file (const_item name: (identifier) @local.definition.constant))
(source_file (static_item name: (identifier) @local.definition.constant))
(block (const_item name: (identifier) @local.definition.constant))
(block (static_item name: (identifier) @local.definition.constant))
(mod_item body: (declaration_list (const_item name: (identifier) @local.definition.constant)))
(mod_item body: (declaration_list (static_item name: (identifier) @local.definition.constant)))

;; types and modules
(struct_item name: (type_identifier) @local.definition.type.outer)
(enum_item name: (type_identifier) @local.definition.type.outer)
(union_item name: (type_identifier) @local.definition.type.outer)
(trait_item name: (type_identifier) @local.definition.type.outer)
(type_item name: (type_identifier) @local.definition.type)
(mod_item name: (identifier) @local.definition.namespace)
(macro_definition name: (identifier) @local.definition.macro)

;; generic parameters
(type_parameter name: (type_identifier) @local.definition.type)
(const_parameter name: (identifier) @local.definition.constant)

;; imports
(use_declaration argument: (identifier) @local.definition.import)
(use_declaration argument: (scoped_identifier name: (identifier) @local.definition.import))
(use_as_clause alias: (identifier) @local.definition.import)
(use_list (identifier) @local.definition.import)
(use_list (scoped_identifier name: (identifier) @local.definition.import))
(scoped_use_list
  path: (identifier) @local.definition.import
  list: (use_list (self)))
(scoped_use_list
  path: (scoped_identifier name: (identifier) @local.definition.import)
  list: (use_list (self)))

;; parameters
(parameter pattern: (identifier) @local.definition.parameter)
(closure_parameters (identifier) @local.definition.parameter)
(self_parameter (self) @local.definition.parameter)

;; variables bound by `let`, `for`, `if let`, `while let` and `match` patterns
(let_declaration pattern: (identifier) @local.definition.var)
(for_expression pattern: (identifier) @local.definition.var)
(let_condition pattern: (identifier) @local.definition.var)
((match_pattern (identifier) @local.definition.var)
  (#match? @local.definition.var "^[a-z_]"))
(tuple_pattern (identifier) @local.definition.var)
(slice_pattern (identifier) @local.definition.var)
(reference_pattern (identifier) @local.definition.var)
(mut_pattern (identifier) @local.definition.var)
(ref_pattern (identifier) @local.definition.var)
(or_pattern (identifier) @local.definition.var)
(captured_pattern . (identifier) @local.definition.var)
(tuple_struct_pattern type: (_) (identifier) @local.definition.var)
(field_pattern pattern: (identifier) @local.definition.var)
(field_pattern name: (shorthand_field_identifier) @local.definition.var)

;; references
(identifier) @local.reference
(type_identifier) @local.reference
(self) @local.reference
(scoped_identifier name: (identifier) @local.ignore)
(scoped_type_identifier name: (type_identifier) @local.ignore)
