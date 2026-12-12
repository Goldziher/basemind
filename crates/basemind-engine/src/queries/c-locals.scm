;; section: locals
;;
;; Intra-file scope resolution for C, the fallback when the stack-graph ruleset (`tsg/c.tsg`) is
;; unavailable or gives up on a file. Standard tree-sitter `locals` capture convention:
;; `@local.scope` marks a lexical scope, `@local.definition[.*]` a binding, `@local.reference` a
;; use. A definition captured as `...outer` binds in the scope around the node it is captured in
;; (a function's name lies inside the function's own range). Consumed by `crate::extract::locals`.
;;
;; Adapted from nvim-treesitter's `queries/c/locals.scm` (Apache-2.0; see ATTRIBUTIONS.md). The
;; node and field names were checked against the pinned grammar's node-types.json.
;;
;; Limits of nearest-enclosing binding: the ordinary and tag namespaces share one name space (a
;; `struct s` tag and a variable `s` of the same scope bind each other), a name is visible in the
;; whole of its scope (a use before the declaration binds to it), and macro bodies are opaque.

;; scopes
(function_definition) @local.scope
(compound_statement) @local.scope
(for_statement) @local.scope
(preproc_function_def) @local.scope

;; the parameters of a prototype or a function pointer belong to the declaration, not the scope around it
(declaration declarator: (function_declarator parameters: (parameter_list) @local.scope))
(declaration
  declarator: (pointer_declarator
    declarator: (function_declarator parameters: (parameter_list) @local.scope)))
(parameter_declaration declarator: (function_declarator parameters: (parameter_list) @local.scope))
(type_definition declarator: (function_declarator parameters: (parameter_list) @local.scope))
(field_declaration declarator: (function_declarator parameters: (parameter_list) @local.scope))

;; functions, bound in the scope the definition is written in
(function_definition
  declarator: (function_declarator declarator: (identifier) @local.definition.function.outer))
(function_definition
  declarator: (pointer_declarator
    declarator: (function_declarator declarator: (identifier) @local.definition.function.outer)))
(function_definition
  declarator: (pointer_declarator
    declarator: (pointer_declarator
      declarator: (function_declarator declarator: (identifier) @local.definition.function.outer))))

;; parameters and variables, through any pointer, array or parenthesised declarator
(parameter_declaration declarator: (identifier) @local.definition.parameter)
(declaration declarator: (identifier) @local.definition.var)
(init_declarator declarator: (identifier) @local.definition.var)
(pointer_declarator declarator: (identifier) @local.definition.var)
(array_declarator declarator: (identifier) @local.definition.var)
(parenthesized_declarator (identifier) @local.definition.var)

;; types: typedef names, and struct, union and enum tags with a body
(type_definition declarator: (type_identifier) @local.definition.type)
(type_definition declarator: (pointer_declarator declarator: (type_identifier) @local.definition.type))
(type_definition
  declarator: (function_declarator
    declarator: (parenthesized_declarator
      (pointer_declarator declarator: (type_identifier) @local.definition.type))))
(struct_specifier name: (type_identifier) @local.definition.type body: (_))
(union_specifier name: (type_identifier) @local.definition.type body: (_))
(enum_specifier name: (type_identifier) @local.definition.type body: (_))
(enumerator name: (identifier) @local.definition.constant)

;; macros
(preproc_def name: (identifier) @local.definition.macro)
(preproc_function_def name: (identifier) @local.definition.macro.outer)
(preproc_params (identifier) @local.definition.parameter)

;; labels
(labeled_statement label: (statement_identifier) @local.definition.label)

;; references
(identifier) @local.reference
(type_identifier) @local.reference
(goto_statement label: (statement_identifier) @local.reference)
