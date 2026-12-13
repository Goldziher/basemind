;; Ruby. An override replaces the TSLP `tags.scm` fallback for every section, so the symbols
;; section keeps every declaration the fallback extracted, and the implementations section adds
;; the superclass rows the fallback never had (it had no `@reference.implementation` patterns).
;;
;; Calls: a method call's callee is the method's name. Ruby constructs through `Class.new`, so a
;; constructor call on a constant receiver (`Foo.new`, `Foo::Bar.new`) reports the class instead
;; of `new`; `new` on any other receiver, or none, stays the callee. A bare identifier in statement
;; position or as an assignment's value is a call (`helper`), and a constant read in an expression
;; position (`Foo`, `Foo::Bar`) is a reference to the class, reported at its last segment. Mixins
;; (`include`/`extend`/`prepend SomeModule` or `A::B`) are implementations, and
;; `require`/`require_relative` are imports, told apart by the text predicates the query engine
;; evaluates.
;;
;; Metaprogramming symbols: `attr_reader`/`attr_writer`/`attr_accessor` members are getters,
;; setters and fields, a `Struct.new`/`Data.define` assigned to a constant is a class with its
;; members as fields, and `define_method` with a literal name is a method. The name is the literal
;; as written (`:name` loses its colon in the extractor).

;; section: symbols

(method name: (_) @symbol.name) @symbol.method

(singleton_method name: (_) @symbol.name) @symbol.method

(alias name: (_) @symbol.name) @symbol.method

(class name: (constant) @symbol.name) @symbol.class

(class name: (scope_resolution name: (constant) @symbol.name)) @symbol.class

(singleton_class value: (constant) @symbol.name) @symbol.class

(singleton_class value: (scope_resolution name: (constant) @symbol.name)) @symbol.class

(module name: (constant) @symbol.name) @symbol.module

(module name: (scope_resolution name: (constant) @symbol.name)) @symbol.module

;; `attr_*` members: one symbol per literal name.
(call
  method: (identifier) @_attr
  arguments: (argument_list
    [(simple_symbol) @symbol.name
     (string . (string_content) @symbol.name .)])
  (#eq? @_attr "attr_reader")) @symbol.getter

(call
  method: (identifier) @_attr
  arguments: (argument_list
    [(simple_symbol) @symbol.name
     (string . (string_content) @symbol.name .)])
  (#eq? @_attr "attr_writer")) @symbol.setter

(call
  method: (identifier) @_attr
  arguments: (argument_list
    [(simple_symbol) @symbol.name
     (string . (string_content) @symbol.name .)])
  (#eq? @_attr "attr_accessor")) @symbol.field

;; `Point = Struct.new(:x, :y)` and `Point = Data.define(:x, :y)`: the constant is the class and
;; each literal member a field; the same members are fields of an inline `class P < Struct.new(...)`.
(assignment
  left: (constant) @symbol.name
  right: (call
    receiver: (constant) @_type
    method: (identifier) @_factory
    (#eq? @_type "Struct")
    (#eq? @_factory "new"))) @symbol.class

(assignment
  left: (constant) @symbol.name
  right: (call
    receiver: (constant) @_type
    method: (identifier) @_factory
    (#eq? @_type "Data")
    (#eq? @_factory "define"))) @symbol.class

(call
  receiver: (constant) @_type
  method: (identifier) @_factory
  arguments: (argument_list
    [(simple_symbol) @symbol.name
     (string . (string_content) @symbol.name .)])
  (#eq? @_type "Struct")
  (#eq? @_factory "new")) @symbol.field

(call
  receiver: (constant) @_type
  method: (identifier) @_factory
  arguments: (argument_list
    [(simple_symbol) @symbol.name
     (string . (string_content) @symbol.name .)])
  (#eq? @_type "Data")
  (#eq? @_factory "define")) @symbol.field

;; `define_method(:name)` or `define_method("name")` with a literal name.
(call
  method: (identifier) @_define
  arguments: (argument_list
    .
    [(simple_symbol) @symbol.name
     (string . (string_content) @symbol.name .)])
  (#eq? @_define "define_method")) @symbol.method

;; section: calls

(call
  method: (identifier) @call.callee
  (#not-eq? @call.callee "new")) @call.range

;; `new` on a receiver that is not a constant is still the callee; on a constant it is the class
;; read below as a receiver.
(call
  receiver: [(identifier) (call) (self) (instance_variable) (element_reference)]
  method: (identifier) @call.callee
  (#eq? @call.callee "new")) @call.range

(call
  !receiver
  method: (identifier) @call.callee
  (#eq? @call.callee "new")) @call.range

;; A bare identifier is a call when it stands as a statement or an assignment's value.
[
  (program (identifier) @call.callee @call.range)
  (class (identifier) @call.callee @call.range)
  (module (identifier) @call.callee @call.range)
  (body_statement (identifier) @call.callee @call.range)
  (block_body (identifier) @call.callee @call.range)
  (then (identifier) @call.callee @call.range)
  (else (identifier) @call.callee @call.range)
  (begin (identifier) @call.callee @call.range)
  (parenthesized_statements (identifier) @call.callee @call.range)
  (assignment right: (identifier) @call.callee @call.range)
]

;; A constant read in an expression position references its class: `Foo`, and the last segment
;; of `Foo::Bar`. Definition names, superclasses and `include` targets are not expressions here.
[
  (program (constant) @call.callee @call.range)
  (body_statement (constant) @call.callee @call.range)
  (block_body (constant) @call.callee @call.range)
  (then (constant) @call.callee @call.range)
  (else (constant) @call.callee @call.range)
  (begin (constant) @call.callee @call.range)
  (parenthesized_statements (constant) @call.callee @call.range)
  (argument_list (constant) @call.callee @call.range)
  (assignment right: (constant) @call.callee @call.range)
  (binary (constant) @call.callee @call.range)
  (array (constant) @call.callee @call.range)
  (pair value: (constant) @call.callee @call.range)
  (call receiver: (constant) @call.callee @call.range)
]

[
  (program (scope_resolution name: (constant) @call.callee @call.range))
  (body_statement (scope_resolution name: (constant) @call.callee @call.range))
  (block_body (scope_resolution name: (constant) @call.callee @call.range))
  (then (scope_resolution name: (constant) @call.callee @call.range))
  (else (scope_resolution name: (constant) @call.callee @call.range))
  (begin (scope_resolution name: (constant) @call.callee @call.range))
  (parenthesized_statements (scope_resolution name: (constant) @call.callee @call.range))
  (argument_list (scope_resolution name: (constant) @call.callee @call.range))
  (assignment right: (scope_resolution name: (constant) @call.callee @call.range))
  (binary (scope_resolution name: (constant) @call.callee @call.range))
  (array (scope_resolution name: (constant) @call.callee @call.range))
  (pair value: (scope_resolution name: (constant) @call.callee @call.range))
  (call receiver: (scope_resolution name: (constant) @call.callee @call.range))
]

;; section: implementations

(class
  name: (constant) @impl.implementor
  superclass: (superclass (constant) @impl.trait_name)) @impl.range

(class
  name: (constant) @impl.implementor
  superclass: (superclass
    (scope_resolution name: (constant) @impl.trait_name))) @impl.range

;; `include`/`extend`/`prepend SomeModule` compose the module into the class.
(call
  method: (identifier) @_mixin
  arguments: (argument_list (constant) @impl.trait_name)
  (#any-of? @_mixin "include" "extend" "prepend")) @impl.range

(call
  method: (identifier) @_mixin
  arguments: (argument_list (scope_resolution name: (constant) @impl.trait_name))
  (#any-of? @_mixin "include" "extend" "prepend")) @impl.range

;; section: imports

(call
  method: (identifier) @_require
  arguments: (argument_list (string (string_content) @import.module))
  (#any-of? @_require "require" "require_relative")) @import.range

;; A singleton class (`class << self`) has no named implementor.
