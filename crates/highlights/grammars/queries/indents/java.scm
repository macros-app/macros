; Java structural indentation.
[
  (block)
  (class_body)
  (interface_body)
  (enum_body)
  (annotation_type_body)
  (constructor_body)
  (switch_block)
  (array_initializer)
  (argument_list)
  (formal_parameters)
] @indent

["}" ")" "]"] @outdent

; `case x:` / `default:` bodies (@extend: see javascript.scm).
(switch_block_statement_group) @extend
