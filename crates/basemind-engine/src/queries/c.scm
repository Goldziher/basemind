;; C. An override replaces the TSLP `tags.scm` fallback for every section. The symbols section keeps
;; the fallback's definitions and adds `#define` macros; the calls and
;; imports sections are new, as the fallback has no references. The parity test in
;; `src/extract/c_family_parity_tests.rs` holds the override to everything the fallback extracted.

;; section: symbols

(struct_specifier name: (type_identifier) @symbol.name body: (_)) @symbol.class

(declaration type: (union_specifier name: (type_identifier) @symbol.name)) @symbol.class

;; A `union U { .. }` defined where it is not the type of a declaration.
(union_specifier name: (type_identifier) @symbol.name body: (_)) @symbol.class

(function_declarator declarator: (identifier) @symbol.name) @symbol.function

(type_definition declarator: (type_identifier) @symbol.name) @symbol.type

(enum_specifier name: (type_identifier) @symbol.name) @symbol.type

(enumerator name: (identifier) @symbol.name) @symbol.enum_variant

;; Object-like and function-like macros: `#define MAX 3`, `#define SQ(x) ((x) * (x))`.
(preproc_def name: (identifier) @symbol.name) @symbol.macro

(preproc_function_def name: (identifier) @symbol.name) @symbol.macro

;; section: imports
;;
;; `#include "util.h"` and `#include <stdio.h>`. The module keeps its delimiters, so a quoted include
;; (searched from the including file) and an angle include (searched on the include path) differ.

(preproc_include
  path: [(string_literal) (system_lib_string)] @import.module) @import.range

;; section: calls
;;
;; `f(x)` and `s->cb(x)` / `s.cb(x)`: a call through a function pointer member is named by the member.

(call_expression function: (identifier) @call.callee) @call.range

(call_expression
  function: (field_expression field: (field_identifier) @call.callee)) @call.range
