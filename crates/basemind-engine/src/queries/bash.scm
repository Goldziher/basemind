;; section: symbols
;;
;; Shared by every shell the `bash` grammar parses (`*.sh`, `*.bash`, `*.zsh`). Functions are
;; declarations wherever they sit outside another function; variables are only those assigned at
;; the top level of the script (a `local` or an assignment inside a function is implementation).

;; `name() { ... }` and `function name { ... }`
(function_definition name: (word) @symbol.name) @symbol.function

;; `NAME=value`
(program
  (variable_assignment name: (variable_name) @symbol.name) @symbol.variable)

;; `A=1 B=2` on one line is a `variable_assignments` run.
(program
  (variable_assignments
    (variable_assignment name: (variable_name) @symbol.name) @symbol.variable))

;; `export NAME=value`, `readonly NAME=value`, `declare -x NAME=value`
(program
  (declaration_command
    (variable_assignment name: (variable_name) @symbol.name) @symbol.variable))

;; section: imports
;;
;; `source ./lib.sh` and `. ./lib.sh` with a literal path: bare or double-quoted with no expansion
;; in it. The module is the path as written, relative to the script's directory or the working
;; directory at run time; a path built from a variable has no literal to record.

(command
  name: (command_name (word) @_cmd)
  .
  argument: (word) @import.module
  (#any-of? @_cmd "source" ".")) @import.range

(command
  name: (command_name (word) @_cmd)
  .
  argument: (string . (string_content) @import.module .)
  (#any-of? @_cmd "source" ".")) @import.range

;; section: calls
;;
;; Every simple command names what it runs: a function, a builtin or a program. A call whose name is
;; a function of the file or of a sourced file resolves to it; the rest stay unresolved. `source`
;; and `.` are imports, not calls.

(command
  name: (command_name (word) @call.callee)
  (#not-any-of? @call.callee "source" ".")) @call.range
