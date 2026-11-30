; TypeScript structural indentation (JavaScript set plus type constructs).
[
  (statement_block)
  (object)
  (array)
  (arguments)
  (formal_parameters)
  (class_body)
  (switch_body)
  (object_pattern)
  (array_pattern)
  (named_imports)
  (template_substitution)
  (parenthesized_expression)
  ; Method chains (`promise` ⏎ `.then(…)` ⏎ `.catch(…)`): one step past the
  ; line the chain starts on.
  (member_expression)
  (object_type)
  (interface_body)
  (type_arguments)
  (type_parameters)
  (enum_body)
] @indent

["}" ")" "]"] @outdent

; `case x:` / `default:` bodies. @extend, not @indent: a label with no body yet
; has no delimiter to hold it open, and RET after a body statement should stay
; at the body's depth.
[
  (switch_case)
  (switch_default)
] @extend
