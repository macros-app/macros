; Go structural indentation.
[
  (block)
  (literal_value)
  (field_declaration_list)
  (interface_type)
  (argument_list)
  (parameter_list)
  (const_declaration)
  (var_declaration)
  (import_spec_list)
] @indent

["}" ")" "]"] @outdent

; A switch/select has no block node of its own, so the statement carries the
; level for its `{ … }`. gofmt keeps `case` at the `switch`'s column: the case
; line dedents, and its body sits at the switch's one step.
[
  (expression_switch_statement)
  (type_switch_statement)
  (select_statement)
] @indent

(expression_case "case" @outdent)
(default_case "default" @outdent)
(type_case "case" @outdent)
(communication_case "case" @outdent)
