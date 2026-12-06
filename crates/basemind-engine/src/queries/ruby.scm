;; Ruby. An override replaces the TSLP `tags.scm` fallback for every section, so the symbols
;; section keeps every declaration the fallback extracted, and the implementations section adds
;; the superclass rows the fallback never had (it had no `@reference.implementation` patterns).
;;
;; Calls: a method call's callee is the method's name. Ruby constructs through `Class.new`, so a
;; constructor call is the `new` method on the class, and the class definition is not named by it;
;; the query cannot compare the method's text to report the receiver name instead. Mixins
;; (`include SomeModule`) are not captured as implementations either: no query predicate runs, so
;; `include` cannot be told apart from any other call.

;; section: symbols

(method name: (_) @symbol.name) @symbol.method

(singleton_method name: (_) @symbol.name) @symbol.method

(alias name: (_) @symbol.name) @symbol.method

(class name: (constant) @symbol.name) @symbol.class

(class name: (scope_resolution name: (constant) @symbol.name)) @symbol.class

(singleton_class value: (constant) @symbol.name) @symbol.class

(module name: (constant) @symbol.name) @symbol.module

(module name: (scope_resolution name: (constant) @symbol.name)) @symbol.module

;; section: calls

(call method: (identifier) @call.callee) @call.range

;; section: implementations

(class
  name: (constant) @impl.implementor
  superclass: (superclass (constant) @impl.trait_name)) @impl.range

(class
  name: (constant) @impl.implementor
  superclass: (superclass
    (scope_resolution name: (constant) @impl.trait_name))) @impl.range

;; A singleton class (`class << self`) has no named implementor.
