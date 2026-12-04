;; C++. An override replaces the TSLP `tags.scm` fallback for every section. The symbols section
;; keeps the fallback's definition patterns and adds namespaces, aliases, destructors, operators,
;; macros, union definitions and methods of nested scopes; the calls, implementations and imports
;; sections are new, as the fallback has no references. The parity test in
;; `src/extract/c_family_parity_tests.rs` holds the override to everything the fallback extracted.

;; section: symbols

(struct_specifier name: (type_identifier) @symbol.name body: (_)) @symbol.class

(declaration type: (union_specifier name: (type_identifier) @symbol.name)) @symbol.class

;; A `union U { .. }` defined where it is not the type of a declaration.
(union_specifier name: (type_identifier) @symbol.name body: (_)) @symbol.class

(class_specifier name: (type_identifier) @symbol.name) @symbol.class

(function_declarator declarator: (identifier) @symbol.name) @symbol.function

(function_declarator declarator: (field_identifier) @symbol.name) @symbol.function

;; `void Widget::draw()` and `void a::b::draw()`: the method is named by the last segment.
(function_declarator
  declarator: (qualified_identifier name: (identifier) @symbol.name)) @symbol.method

(function_declarator
  declarator: (qualified_identifier
    name: (qualified_identifier name: (identifier) @symbol.name))) @symbol.method

;; `~Widget()` and `operator==`, declared in the class or defined outside it.
(function_declarator declarator: (destructor_name) @symbol.name) @symbol.method

(function_declarator declarator: (operator_name) @symbol.name) @symbol.method

(function_declarator
  declarator: (qualified_identifier name: (destructor_name) @symbol.name)) @symbol.method

(function_declarator
  declarator: (qualified_identifier name: (operator_name) @symbol.name)) @symbol.method

(type_definition declarator: (type_identifier) @symbol.name) @symbol.type

(enum_specifier name: (type_identifier) @symbol.name) @symbol.type

;; `using Id = int;`
(alias_declaration name: (type_identifier) @symbol.name) @symbol.type

(namespace_definition name: (namespace_identifier) @symbol.name) @symbol.namespace

(preproc_def name: (identifier) @symbol.name) @symbol.macro

(preproc_function_def name: (identifier) @symbol.name) @symbol.macro

;; section: imports
;;
;; `#include "util.h"` and `#include <vector>`. The module keeps its delimiters, so a quoted include
;; (searched from the including file) and an angle include (searched on the include path) differ.

(preproc_include
  path: [(string_literal) (system_lib_string)] @import.module) @import.range

;; section: calls
;;
;; `f(x)`, `obj.m(x)`, `p->m(x)`, `ns::f(x)`, `a::b::f(x)`, and the template forms `f<T>(x)`,
;; `obj.m<T>(x)` and `ns::f<T>(x)`; `new Widget(1)` constructs `Widget`.

(call_expression function: (identifier) @call.callee) @call.range

(call_expression
  function: (field_expression field: (field_identifier) @call.callee)) @call.range

(call_expression
  function: (qualified_identifier name: (identifier) @call.callee)) @call.range

(call_expression
  function: (qualified_identifier
    name: (qualified_identifier name: (identifier) @call.callee))) @call.range

(call_expression
  function: (template_function name: (identifier) @call.callee)) @call.range

(call_expression
  function: (qualified_identifier
    name: (template_function name: (identifier) @call.callee))) @call.range

(call_expression
  function: (field_expression
    field: (template_method name: (field_identifier) @call.callee))) @call.range

(new_expression type: (type_identifier) @call.callee) @call.range

;; section: implementations
;;
;; `class D : public B, private ns::C, E<T> {}`: one match per base class. The implementor is the
;; class the clause belongs to, found from the enclosing `name` field. A qualified or template base is
;; also the range, so the walk to the class starts above it, not at the base's own `name`.

(base_class_clause (type_identifier) @impl.trait_name)

(base_class_clause (qualified_identifier name: (_) @impl.trait_name) @impl.range)

(base_class_clause (template_type name: (_) @impl.trait_name) @impl.range)
