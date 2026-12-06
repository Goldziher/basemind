;; Java. An override replaces the TSLP `tags.scm` fallback for every section. The method-call and
;; bare-name implementations patterns below are the adapted upstream `tags.scm` patterns, unchanged;
;; the calls section adds constructor and method-reference uses, the implementations section adds
;; generic and qualified interface lists and every superclass shape, and the symbols section extends
;; them with the declarations the fallback missed. The parity test in
;; `src/extract/java_parity_tests.rs` holds the override to everything the fallback extracted.

;; section: symbols

(class_declaration
  name: (identifier) @symbol.name) @symbol.class

(method_declaration
  name: (identifier) @symbol.name) @symbol.method

(interface_declaration
  name: (identifier) @symbol.name) @symbol.interface

(enum_declaration
  name: (identifier) @symbol.name) @symbol.enum

(record_declaration
  name: (identifier) @symbol.name) @symbol.class

;; `@interface Marker {…}` is an interface; its elements (`String value() default "";`) are methods.
(annotation_type_declaration
  name: (identifier) @symbol.name) @symbol.interface

(annotation_type_element_declaration
  name: (identifier) @symbol.name) @symbol.method

(constructor_declaration
  name: (identifier) @symbol.name) @symbol.constructor

;; A record's compact canonical constructor: `Point { … }`.
(compact_constructor_declaration
  name: (identifier) @symbol.name) @symbol.constructor

;; One symbol per declarator (`int a, b;` declares two). A `static final` field is promoted to
;; `const` in `extract/l1.rs`; an interface's fields are constants by definition.
(field_declaration
  declarator: (variable_declarator name: (identifier) @symbol.name)) @symbol.field

(constant_declaration
  declarator: (variable_declarator name: (identifier) @symbol.name)) @symbol.const

;; section: imports
;;
;; One row per declaration: single-type (`import a.b.C;`), static (`import static a.b.C.m;`) and
;; wildcard (`import a.b.*;`, `import static a.b.C.*;`). `@import.module` is the dotted name without
;; the wildcard, `@import.range` the whole declaration, so the raw text says whether it is static.

(import_declaration (scoped_identifier) @import.module) @import.range
(import_declaration (identifier) @import.module) @import.range

;; section: calls

(method_invocation
  name: (identifier) @call.callee
  arguments: (argument_list) @call.range)

;; `new Foo()`, `new Foo<>()`, `new Outer.Inner()`: the class is used at the `new`.
(object_creation_expression type: (type_identifier) @call.callee) @call.range
(object_creation_expression
  type: (generic_type (type_identifier) @call.callee)) @call.range
(object_creation_expression
  type: (scoped_type_identifier (type_identifier) @call.callee .)) @call.range
(object_creation_expression
  type: (generic_type (scoped_type_identifier (type_identifier) @call.callee .))) @call.range

;; Method references `Widget::build` and `this::m` name the method; `Type::new` names `Type`.
(method_reference (identifier) @call.callee .) @call.range

;; section: implementations

(type_list
  (type_identifier) @impl.trait_name) @impl.range
;; A generic (`implements Handler<Event>`), a qualified (`implements pkg.Handler`) and a generic
;; qualified interface named by its last segment. The implementor is inferred from the declaration
;; the range belongs to, as for the bare name above.
(type_list
  (generic_type (type_identifier) @impl.trait_name)) @impl.range
(type_list
  (scoped_type_identifier (type_identifier) @impl.trait_name .)) @impl.range
(type_list
  (generic_type (scoped_type_identifier (type_identifier) @impl.trait_name .))) @impl.range

;; `class Child extends Base`, `extends Base<T>`, `extends pkg.Base` and `extends pkg.Base<T>`: the
;; superclass is an inheritance edge as an `implements` entry is, named by its last segment.
(class_declaration
  name: (identifier) @impl.implementor
  (superclass (type_identifier) @impl.trait_name)) @impl.range
(class_declaration
  name: (identifier) @impl.implementor
  (superclass (generic_type (type_identifier) @impl.trait_name))) @impl.range
(class_declaration
  name: (identifier) @impl.implementor
  (superclass (scoped_type_identifier (type_identifier) @impl.trait_name .))) @impl.range
(class_declaration
  name: (identifier) @impl.implementor
  (superclass (generic_type (scoped_type_identifier (type_identifier) @impl.trait_name .)))) @impl.range

;; section: routes
;;
;; HTTP routes (ADR-0048, `src/extract/http.rs`). Spring MVC: a `@GetMapping("/{id}")` (or
;; `@RequestMapping(path = .., method = ..)`) method is the handler; a class-level
;; `@RequestMapping("/owners")` prefixes every route in the class body.

(method_declaration
  (modifiers
    [
      (annotation name: (identifier) @route.method arguments: (annotation_argument_list) @route.args)
      (marker_annotation name: (identifier) @route.method)
    ])
  name: (identifier) @route.handler
  (#any-of? @route.method "GetMapping" "PostMapping" "PutMapping" "DeleteMapping" "PatchMapping" "RequestMapping"))
  @route.range

(class_declaration
  (modifiers
    (annotation name: (identifier) @_mapping arguments: (annotation_argument_list) @mount.args))
  body: (class_body) @mount.scope
  (#eq? @_mapping "RequestMapping"))
