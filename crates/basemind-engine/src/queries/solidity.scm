;; Solidity. An override replaces the TSLP `tags.scm` fallback for every section, so the symbols and
;; calls sections keep every pattern the fallback extracted and the imports section adds the
;; `import` directives it never had. An import's module is the quoted path as written; the module
;; resolver strips the quotes.

;; section: symbols

(contract_declaration (_
    (function_definition
        name: (identifier) @symbol.name) @symbol.method))

(source_file
    (function_definition
        name: (identifier) @symbol.name) @symbol.function)

(contract_declaration
  name: (identifier) @symbol.name) @symbol.class

(interface_declaration
  name: (identifier) @symbol.name) @symbol.interface

(library_declaration
  name: (identifier) @symbol.name) @symbol.interface

(struct_declaration name: (identifier) @symbol.name) @symbol.class
(enum_declaration name: (identifier) @symbol.name) @symbol.class
(event_definition name: (identifier) @symbol.name) @symbol.class

;; section: calls

(call_expression (expression (identifier)) @call.callee) @call.range

(call_expression
    (expression (member_expression
        property: (_) @call.callee))) @call.range

;; section: imports

(import_directive (string) @import.module) @import.range
