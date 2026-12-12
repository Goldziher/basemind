;; Lua. An override replaces the TSLP `tags.scm` fallback for every section, so the symbols and
;; calls sections repeat every pattern the fallback had (a function declaration, a method, a
;; function assigned to a name, a function in a table constructor, a call by its callee name) and
;; the imports section adds the `require` rows the fallback never had.

;; section: symbols

(function_declaration
  name: [
    (identifier) @symbol.name
    (dot_index_expression
      field: (identifier) @symbol.name)
  ]) @symbol.function

(function_declaration
  name: (method_index_expression
    method: (identifier) @symbol.name)) @symbol.method

(assignment_statement
  (variable_list .
    name: [
      (identifier) @symbol.name
      (dot_index_expression
        field: (identifier) @symbol.name)
    ])
  (expression_list .
    value: (function_definition))) @symbol.function

(table_constructor
  (field
    name: (identifier) @symbol.name
    value: (function_definition))) @symbol.function

;; section: calls

(function_call
  name: [
    (identifier) @call.callee
    (dot_index_expression
      field: (identifier) @call.callee)
    (method_index_expression
      method: (identifier) @call.callee)
  ]) @call.range

;; section: imports
;;
;; `require("a.b")`, `require "a.b"` and `require [[a.b]]` with a literal module name; the module is
;; the dotted name as written. A name built at run time has no literal to record.

(function_call
  name: (identifier) @_require
  arguments: (arguments . (string content: (string_content) @import.module) .)
  (#eq? @_require "require")) @import.range
