; Scala structural indentation.
[
  (block)
  (template_body)
  (arguments)
  (parameters)
  (class_parameters)
  (case_block)
] @indent

["}" ")" "]"] @outdent

; `case x =>` bodies (@extend: nothing delimits them).
(case_clause) @extend
