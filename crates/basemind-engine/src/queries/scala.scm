;; Scala. An override replaces the TSLP `tags.scm` fallback for every section, so the symbols
;; section keeps every declaration the fallback extracted, and the calls and implementations
;; sections add what the fallback dropped: constructor invocations (its `@reference.interface`
;; patterns were not adapted) and the `extends` / `with` types (its `@reference.class` patterns
;; were not adapted either). The tests in `src/extract/override_parity_tests.rs` cover the
;; fixture's outline, calls and implementations.

;; section: symbols

(package_clause name: (package_identifier) @symbol.name) @symbol.module

(trait_definition name: (identifier) @symbol.name) @symbol.interface

(enum_definition name: (identifier) @symbol.name) @symbol.enum

(simple_enum_case name: (identifier) @symbol.name) @symbol.enum_variant

(full_enum_case name: (identifier) @symbol.name) @symbol.enum_variant

(class_definition name: (identifier) @symbol.name) @symbol.class

(object_definition name: (identifier) @symbol.name) @symbol.class

(function_definition name: (identifier) @symbol.name) @symbol.function

(function_declaration name: (identifier) @symbol.name) @symbol.function

(val_definition pattern: (identifier) @symbol.name) @symbol.variable

(var_definition pattern: (identifier) @symbol.name) @symbol.variable

(val_declaration name: (identifier) @symbol.name) @symbol.variable

(var_declaration name: (identifier) @symbol.name) @symbol.variable

(given_definition name: (identifier) @symbol.name) @symbol.variable

(type_definition name: (type_identifier) @symbol.name) @symbol.type

(class_parameter name: (identifier) @symbol.name) @symbol.field

;; section: calls

(call_expression function: (identifier) @call.callee) @call.range

;; `shape.area.toString()`: the member that is invoked is the callee.
(call_expression
  function: (field_expression field: (identifier) @call.callee)) @call.range

;; `foo[T](x)`: the type application wraps the invoked function.
(call_expression
  function: (generic_function (identifier) @call.callee)) @call.range

;; `new Circle(...)`: the constructed type is the callee, as `new` names it in Java and C#.
(instance_expression (type_identifier) @call.callee) @call.range

(instance_expression
  (generic_type (type_identifier) @call.callee)) @call.range

;; section: implementations
;;
;; `class C extends Base(0) with Shape` is one `extends_clause` carrying a `type` field per
;; entry; the implementor is the enclosing `class_definition` / `trait_definition` / `object_definition`
;; name, which `build_implementation` infers from the clause's ancestors.

(extends_clause (type_identifier) @impl.trait_name) @impl.range

(extends_clause
  (generic_type (type_identifier) @impl.trait_name)) @impl.range

(extends_clause
  (applied_constructor_type (type_identifier) @impl.trait_name)) @impl.range

;; A qualified type (`geometry.Base(0)`): its last segment names the parent.
(extends_clause
  (stable_type_identifier (type_identifier) @impl.trait_name)) @impl.range

(extends_clause
  (applied_constructor_type
    (stable_type_identifier (type_identifier) @impl.trait_name))) @impl.range

;; section: imports

;; One row per declaration; the several `path:` segments are not a single dotted node, so the
;; module path is left to the raw text rather than reported half-read.
(import_declaration) @import.range
