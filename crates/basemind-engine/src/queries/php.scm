;; PHP. An override replaces the TSLP `tags.scm` fallback for every section, so the symbols
;; section keeps every declaration the fallback extracted, and the calls and implementations
;; sections add the constructor invocations and trait uses it dropped, and the base-class rows its
;; `implements`-only implementation pattern missed. The tests in
;; `src/extract/override_parity_tests.rs` cover the fixture's outline, calls and implementations.

;; section: symbols

(namespace_definition name: (namespace_name) @symbol.name) @symbol.module

(interface_declaration name: (name) @symbol.name) @symbol.interface

(trait_declaration name: (name) @symbol.name) @symbol.trait

(class_declaration name: (name) @symbol.name) @symbol.class

(enum_declaration name: (name) @symbol.name) @symbol.enum

(enum_case name: (name) @symbol.name) @symbol.enum_variant

(method_declaration name: (name) @symbol.name) @symbol.method

(function_definition name: (name) @symbol.name) @symbol.function

(property_declaration (property_element (variable_name (name) @symbol.name))) @symbol.field

(const_declaration (const_element (name) @symbol.name)) @symbol.const

;; section: calls

(function_call_expression function: (name) @call.callee) @call.range

(function_call_expression
  function: (qualified_name (name) @call.callee)) @call.range

(scoped_call_expression name: (name) @call.callee) @call.range

(member_call_expression name: (name) @call.callee) @call.range

(nullsafe_member_call_expression name: (name) @call.callee) @call.range

(object_creation_expression (name) @call.callee) @call.range

(object_creation_expression
  (qualified_name (name) @call.callee)) @call.range

;; section: implementations
;;
;; `class Circle extends Base implements Shape` yields one row per base-clause and per
;; interface-clause entry; an interface may extend more than one interface.
;; `new class extends Base {}` has no implementor name and is not captured.

(class_declaration
  name: (name) @impl.implementor
  (base_clause (name) @impl.trait_name)) @impl.range

(class_declaration
  name: (name) @impl.implementor
  (base_clause (qualified_name (name) @impl.trait_name))) @impl.range

(class_declaration
  name: (name) @impl.implementor
  (class_interface_clause (name) @impl.trait_name)) @impl.range

(class_declaration
  name: (name) @impl.implementor
  (class_interface_clause (qualified_name (name) @impl.trait_name))) @impl.range

(interface_declaration
  name: (name) @impl.implementor
  (base_clause (name) @impl.trait_name)) @impl.range

(interface_declaration
  name: (name) @impl.implementor
  (base_clause (qualified_name (name) @impl.trait_name))) @impl.range

(enum_declaration
  name: (name) @impl.implementor
  (class_interface_clause (name) @impl.trait_name)) @impl.range

;; A class body's `use SomeTrait;` is the trait-use composition PHP calls inheritance; the
;; implementor is the enclosing declaration's `name`, found by walking up from the use.
(use_declaration (name) @impl.trait_name) @impl.range

;; section: imports

(namespace_use_declaration
  (namespace_use_clause . [(name) (qualified_name)] @import.module)) @import.range
