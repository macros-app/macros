; C structural indentation.
[
  (compound_statement)
  (field_declaration_list)
  (enumerator_list)
  (initializer_list)
  (argument_list)
  (parameter_list)
] @indent

["}" ")" "]"] @outdent

; `case x:` / `default:` bodies (@extend: see javascript.scm).
(case_statement) @extend
