;; section: locals
;;
;; Intra-file scope resolution for Elixir, the fallback until a stack-graph ruleset resolves it.
;; Standard tree-sitter `locals` capture convention: `@local.scope` marks a lexical scope,
;; `@local.definition[.*]` a binding, `@local.reference` a use. A definition captured as `...outer`
;; binds in the scope around the node it is captured in (a function's name lies inside the call
;; that defines it). `@local.ignore` marks an identifier that is no lexical reference. Consumed by
;; `crate::extract::locals`.
;;
;; Written for basemind against the grammar pinned in grammar_pins.json; every node type and field
;; was checked against that grammar's node-types.json. The `def` call layout follows
;; nvim-treesitter's `queries/elixir/locals.scm` (Apache-2.0; see ATTRIBUTIONS.md).
;;
;; Elixir has no declaration syntax: a variable is bound where a pattern is matched, so the
;; bindings are the identifiers in a pattern position: the left of `=` and `<-`, the head of a
;; `def`, and the left of a `->` clause, looking through tuples, lists, maps and operators two
;; levels deep. A pinned `^x` is a reference. A name is visible in the whole of its scope, and a
;; `def` clause binds its name in the module whether or not another clause does.

;; scopes
(do_block) @local.scope
(stab_clause) @local.scope
(anonymous_function) @local.scope
(call
  target: (identifier) @_scope
  (#match? @_scope "^(def|defp|defmacro|defmacrop|defguard|defguardp|for|with)$")) @local.scope

;; functions and macros, bound in the module that holds the clause
(call
  target: (identifier) @_def
  (#match? @_def "^(def|defp|defmacro|defmacrop|defguard|defguardp)$")
  (arguments
    [
      (call target: (identifier) @local.definition.function.outer)
      (binary_operator left: (call target: (identifier) @local.definition.function.outer))
    ]))
(call
  target: (identifier) @_def
  (#match? @_def "^(def|defp|defmacro|defmacrop|defguard|defguardp)$")
  (arguments . (identifier) @local.definition.function.outer))

;; the parameters of a clause
(call
  target: (identifier) @_def
  (#match? @_def "^(def|defp|defmacro|defmacrop|defguard|defguardp)$")
  (arguments
    [
      (call (arguments [
      (identifier) @local.definition.parameter
      (tuple [(identifier) @local.definition.parameter (tuple (identifier) @local.definition.parameter) (list (identifier) @local.definition.parameter) (binary_operator (identifier) @local.definition.parameter)])
      (list [(identifier) @local.definition.parameter (tuple (identifier) @local.definition.parameter) (binary_operator (identifier) @local.definition.parameter)])
      (binary_operator [(identifier) @local.definition.parameter (tuple (identifier) @local.definition.parameter) (list (identifier) @local.definition.parameter)
        (map (map_content (keywords (pair value: (identifier) @local.definition.parameter))))])
      (map (map_content (keywords (pair value: (identifier) @local.definition.parameter))))
    ]))
      (binary_operator left: (call (arguments [
      (identifier) @local.definition.parameter
      (tuple [(identifier) @local.definition.parameter (tuple (identifier) @local.definition.parameter) (list (identifier) @local.definition.parameter) (binary_operator (identifier) @local.definition.parameter)])
      (list [(identifier) @local.definition.parameter (tuple (identifier) @local.definition.parameter) (binary_operator (identifier) @local.definition.parameter)])
      (binary_operator [(identifier) @local.definition.parameter (tuple (identifier) @local.definition.parameter) (list (identifier) @local.definition.parameter)
        (map (map_content (keywords (pair value: (identifier) @local.definition.parameter))))])
      (map (map_content (keywords (pair value: (identifier) @local.definition.parameter))))
    ])))
    ]))

;; variables bound by a match, a `<-` generator and a `->` clause
(binary_operator
  left: [
      (identifier) @local.definition.var
      (tuple [(identifier) @local.definition.var (tuple (identifier) @local.definition.var) (list (identifier) @local.definition.var) (binary_operator (identifier) @local.definition.var)])
      (list [(identifier) @local.definition.var (tuple (identifier) @local.definition.var) (binary_operator (identifier) @local.definition.var)])
      (binary_operator [(identifier) @local.definition.var (tuple (identifier) @local.definition.var) (list (identifier) @local.definition.var)
        (map (map_content (keywords (pair value: (identifier) @local.definition.var))))])
      (map (map_content (keywords (pair value: (identifier) @local.definition.var))))
    ]
  operator: ["=" "<-"])
(stab_clause left: (arguments [
      (identifier) @local.definition.var
      (tuple [(identifier) @local.definition.var (tuple (identifier) @local.definition.var) (list (identifier) @local.definition.var) (binary_operator (identifier) @local.definition.var)])
      (list [(identifier) @local.definition.var (tuple (identifier) @local.definition.var) (binary_operator (identifier) @local.definition.var)])
      (binary_operator [(identifier) @local.definition.var (tuple (identifier) @local.definition.var) (list (identifier) @local.definition.var)
        (map (map_content (keywords (pair value: (identifier) @local.definition.var))))])
      (map (map_content (keywords (pair value: (identifier) @local.definition.var))))
    ]))

;; an alias with `as:`
(call
  target: (identifier) @_alias
  (#eq? @_alias "alias")
  (arguments (keywords (pair value: (alias) @local.definition.import))))

;; references
(identifier) @local.reference
(alias) @local.reference
(dot right: (identifier) @local.ignore)
