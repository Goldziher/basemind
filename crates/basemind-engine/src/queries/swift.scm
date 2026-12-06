;; Swift. An override replaces the TSLP `tags.scm` fallback for every section, so the symbols
;; section keeps every declaration the fallback extracted, and the calls and implementations
;; sections add what it dropped: the fallback shipped no `@reference.call` and no
;; `@reference.implementation` patterns. The tests in
;; `src/extract/override_parity_tests.rs` cover the fixture's outline, calls and implementations.

;; section: symbols

(class_declaration declaration_kind: "class" name: (type_identifier) @symbol.name) @symbol.class

(class_declaration declaration_kind: "struct" name: (type_identifier) @symbol.name) @symbol.struct

(class_declaration declaration_kind: "enum" name: (type_identifier) @symbol.name) @symbol.enum

(class_declaration declaration_kind: "extension" name: (type_identifier) @symbol.name) @symbol.class

(class_declaration declaration_kind: "actor" name: (type_identifier) @symbol.name) @symbol.class

(protocol_declaration name: (type_identifier) @symbol.name) @symbol.interface

(class_body (function_declaration name: (simple_identifier) @symbol.name) @symbol.method)

(class_body (subscript_declaration (parameter (simple_identifier) @symbol.name)) @symbol.method)

(protocol_body
  (protocol_function_declaration name: (simple_identifier) @symbol.name) @symbol.method)

(protocol_body
  (subscript_declaration (parameter (simple_identifier) @symbol.name)) @symbol.method)

(protocol_body (init_declaration "init" @symbol.name) @symbol.constructor)

(class_body (init_declaration "init" @symbol.name) @symbol.constructor)

(class_body (deinit_declaration "deinit" @symbol.name) @symbol.constructor)

(function_declaration name: (simple_identifier) @symbol.name) @symbol.function

(property_declaration
  name: (pattern bound_identifier: (simple_identifier) @symbol.name)) @symbol.field

(protocol_property_declaration
  name: (pattern bound_identifier: (simple_identifier) @symbol.name)) @symbol.field

(enum_entry name: (simple_identifier) @symbol.name) @symbol.enum_variant

(typealias_declaration name: (type_identifier) @symbol.name) @symbol.type

;; section: calls

;; `Circle(radius:)`: Swift constructs with a plain call to the type's name.
(call_expression (simple_identifier) @call.callee) @call.range

;; `self.render()` and `super.init(id:)`: the invoked member is the last navigation suffix.
(call_expression
  (navigation_expression
    (navigation_suffix (simple_identifier) @call.callee))) @call.range

;; section: implementations
;;
;; `class Circle: Base, Shape` is one `inheritance_specifier` per entry; the implementor is the
;; enclosing declaration's `name`, which `build_implementation` infers from the specifier's
;; ancestors.

(inheritance_specifier
  inherits_from: (user_type (type_identifier) @impl.trait_name)) @impl.range

;; section: imports

(import_declaration (identifier) @import.module) @import.range
