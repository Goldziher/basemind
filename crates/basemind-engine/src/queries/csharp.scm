;; C#. An override replaces the TSLP `tags.scm` fallback for every section. The fallback kept only
;; classes, interfaces, methods and namespaces, and dropped every call and base-list entry; this file
;; keeps those declarations, adds the other C# declarations, and adds calls, implementations and
;; imports. The parity test in `src/extract/csharp_parity_tests.rs` holds the override to everything
;; the fallback extracted.

;; section: symbols

(class_declaration
  name: (identifier) @symbol.name) @symbol.class

(interface_declaration
  name: (identifier) @symbol.name) @symbol.interface

(method_declaration
  name: (identifier) @symbol.name) @symbol.method

;; A function declared in another function's body.
(local_function_statement
  name: (identifier) @symbol.name) @symbol.function

(namespace_declaration
  name: (identifier) @symbol.name) @symbol.module

(namespace_declaration
  name: (qualified_name) @symbol.name) @symbol.module

(file_scoped_namespace_declaration
  name: (identifier) @symbol.name) @symbol.module

(file_scoped_namespace_declaration
  name: (qualified_name) @symbol.name) @symbol.module

(struct_declaration
  name: (identifier) @symbol.name) @symbol.struct

(record_declaration
  name: (identifier) @symbol.name) @symbol.class

(enum_declaration
  name: (identifier) @symbol.name) @symbol.enum

(enum_member_declaration
  name: (identifier) @symbol.name) @symbol.enum_variant

(delegate_declaration
  name: (identifier) @symbol.name) @symbol.type

(constructor_declaration
  name: (identifier) @symbol.name) @symbol.constructor

(property_declaration
  name: (identifier) @symbol.name) @symbol.field

;; One symbol per declarator (`int a, b;` declares two).
(field_declaration
  (variable_declaration
    (variable_declarator . (identifier) @symbol.name))) @symbol.field

;; section: calls

;; `Pi()`, `Pi<T>()`, `Helper.Pi()` and `Helper.Pi<T>()`: the callee is the invoked method's name.
(invocation_expression
  function: (identifier) @call.callee
  arguments: (argument_list)) @call.range

(invocation_expression
  function: (generic_name . (identifier) @call.callee)
  arguments: (argument_list)) @call.range

(invocation_expression
  function: (member_access_expression name: (identifier) @call.callee)
  arguments: (argument_list)) @call.range

(invocation_expression
  function: (member_access_expression name: (generic_name . (identifier) @call.callee))
  arguments: (argument_list)) @call.range

;; `new Foo()`, `new Foo<T>()` and `new Ns.Foo()`: the class is used at the `new`.
(object_creation_expression type: (identifier) @call.callee) @call.range

(object_creation_expression
  type: (generic_name . (identifier) @call.callee)) @call.range

(object_creation_expression
  type: (qualified_name (identifier) @call.callee .)) @call.range

;; section: implementations

;; One match per base-list entry of a class, struct, record or interface; the implementor is the
;; declaration that owns the list. Which entry is a base class and which an interface is not
;; syntactic, so both are implementations.
(base_list (identifier) @impl.trait_name) @impl.range

(base_list (generic_name . (identifier) @impl.trait_name)) @impl.range

(base_list (qualified_name (identifier) @impl.trait_name .)) @impl.range

;; section: imports

(using_directive) @import.range
