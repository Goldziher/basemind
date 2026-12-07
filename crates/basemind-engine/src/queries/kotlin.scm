;; Kotlin. An override replaces the TSLP `tags.scm` fallback for every section, so the symbols and
;; call patterns keep what the fallback extracted, and the sections add what it dropped:
;; `new`-style constructor invocations and the delegation specifiers of a class, object or
;; companion object. The tests in `src/extract/override_parity_tests.rs` cover the fixture's
;; outline, calls and implementations.

;; section: symbols

;; The package is the file's namespace row: its imports name declarations of other packages.
(package_header (identifier) @symbol.name) @symbol.module

;; `interface` and `enum class` are keyword choices of `class_declaration`, not their own node
;; kinds; the keyword-anchored patterns come first so their kind wins the dedupe.
(class_declaration "interface" (type_identifier) @symbol.name) @symbol.interface

(class_declaration "enum" "class" (type_identifier) @symbol.name) @symbol.enum

(class_declaration (type_identifier) @symbol.name) @symbol.class

(object_declaration (type_identifier) @symbol.name) @symbol.class

(companion_object (type_identifier) @symbol.name) @symbol.class

;; A member function of a class, interface or object body is a method; the general pattern below
;; keeps the top-level and local ones and loses the dedupe to this one at the same node.
(class_body (function_declaration (simple_identifier) @symbol.name) @symbol.method)

(function_declaration (simple_identifier) @symbol.name) @symbol.function

(property_declaration
  (variable_declaration (simple_identifier) @symbol.name)) @symbol.const

(enum_entry (simple_identifier) @symbol.name) @symbol.enum_variant

(type_alias (type_identifier) @symbol.name) @symbol.type

;; A `val`/`var` constructor parameter (`class Circle(val radius: Double)`) is a property; a plain
;; parameter is not, which `binding_pattern_kind` (`val` / `var`) distinguishes.
(class_parameter
  (binding_pattern_kind)
  (simple_identifier) @symbol.name) @symbol.field

;; section: calls

;; `foo(...)` and `foo<T>(...)`: the callee is the invoked function's name.
(call_expression (simple_identifier) @call.callee) @call.range

;; `shape.area()` and `this.render()`: the last navigation segment is the callee.
(call_expression
  (navigation_expression
    (navigation_suffix (simple_identifier) @call.callee))) @call.range

;; `Circle(...)` in a constructor delegation (`: Base(0)`) is a constructor invocation, not a
;; call expression; the class name is the callee the way `new` names it in other languages.
(constructor_invocation
  (user_type (type_identifier) @call.callee)) @call.range

;; section: implementations
;;
;; One match per entry of a class's delegation list. `class C : Base(), Shape` is two
;; `delegation_specifier`s, and `class C : Shape by holder` an explicit delegation; the class's
;; name is its first `type_identifier` child.

(class_declaration
  (type_identifier) @impl.implementor
  (delegation_specifier
    (constructor_invocation
      (user_type (type_identifier) @impl.trait_name)))) @impl.range

(class_declaration
  (type_identifier) @impl.implementor
  (delegation_specifier (user_type (type_identifier) @impl.trait_name))) @impl.range

(class_declaration
  (type_identifier) @impl.implementor
  (delegation_specifier
    (explicit_delegation
      (user_type (type_identifier) @impl.trait_name)))) @impl.range

(object_declaration
  (type_identifier) @impl.implementor
  (delegation_specifier
    (constructor_invocation
      (user_type (type_identifier) @impl.trait_name)))) @impl.range

(object_declaration
  (type_identifier) @impl.implementor
  (delegation_specifier (user_type (type_identifier) @impl.trait_name))) @impl.range

;; section: imports

(import_header (identifier) @import.module) @import.range
