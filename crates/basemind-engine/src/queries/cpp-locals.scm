;; section: locals
;;
;; Intra-file scope resolution for C++: the additions to `c-locals.scm`, which is prepended to this
;; file when the query is compiled (the C++ grammar extends the C grammar's node types). Standard
;; tree-sitter `locals` capture convention; see `c-locals.scm` for the extra `.outer` suffix.
;; Consumed by `crate::extract::locals`.
;;
;; Adapted from nvim-treesitter's `queries/cpp/locals.scm` (Apache-2.0; see ATTRIBUTIONS.md). The
;; node and field names were checked against the pinned grammar's node-types.json.
;;
;; Limits of nearest-enclosing binding: a member function defined outside its class
;; (`T C::f()`) does not see the members of `C`, an overload set is one name, and a name is
;; visible in the whole of its scope.

;; scopes
(namespace_definition body: (_) @local.scope)
(class_specifier) @local.scope
(struct_specifier) @local.scope
(union_specifier) @local.scope
(template_declaration) @local.scope
(lambda_expression) @local.scope
(for_range_loop) @local.scope
(if_statement) @local.scope
(switch_statement) @local.scope
(while_statement) @local.scope
(catch_clause) @local.scope
(requires_expression) @local.scope

;; namespaces
(namespace_definition name: (namespace_identifier) @local.definition.namespace)
(nested_namespace_specifier (namespace_identifier) @local.definition.namespace)

;; classes, structs, unions and enums, bound in the scope around the declaration; a templated one
;; is bound outside its template
(class_specifier name: (type_identifier) @local.definition.type.outer body: (_))
(struct_specifier name: (type_identifier) @local.definition.type.outer body: (_))
(union_specifier name: (type_identifier) @local.definition.type.outer body: (_))
(template_declaration
  (class_specifier name: (type_identifier) @local.definition.type.outer.outer body: (_)))
(template_declaration
  (struct_specifier name: (type_identifier) @local.definition.type.outer.outer body: (_)))
(alias_declaration name: (type_identifier) @local.definition.type)
(concept_definition name: (identifier) @local.definition.type)

;; template parameters
(type_parameter_declaration (type_identifier) @local.definition.type)
(variadic_type_parameter_declaration (type_identifier) @local.definition.type)
(optional_type_parameter_declaration name: (type_identifier) @local.definition.type)

;; functions and methods; a templated function is bound outside its template, an inline method in
;; its class
(template_declaration
  (function_definition
    declarator: (function_declarator declarator: (identifier) @local.definition.function.outer.outer)))
(function_definition
  declarator: (function_declarator declarator: (field_identifier) @local.definition.method.outer))
(function_definition
  declarator: (reference_declarator
    (function_declarator declarator: (identifier) @local.definition.function.outer)))

;; parameters, variables and members
(optional_parameter_declaration declarator: (identifier) @local.definition.parameter)
(variadic_parameter_declaration
  declarator: (variadic_declarator (identifier) @local.definition.parameter))
(reference_declarator (identifier) @local.definition.var)
(variadic_declarator (identifier) @local.definition.var)
(structured_binding_declarator (identifier) @local.definition.var)
(for_range_loop declarator: (identifier) @local.definition.var)
(field_declaration declarator: (field_identifier) @local.definition.field)
(field_declaration
  declarator: (pointer_declarator declarator: (field_identifier) @local.definition.field))
(field_declaration
  declarator: (reference_declarator (field_identifier) @local.definition.field))
(field_declaration
  declarator: (array_declarator declarator: (field_identifier) @local.definition.field))

;; references
(namespace_identifier) @local.reference
(qualified_identifier name: (identifier) @local.ignore)
(qualified_identifier name: (type_identifier) @local.ignore)
