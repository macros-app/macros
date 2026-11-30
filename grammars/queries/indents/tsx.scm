; TSX structural indentation (TypeScript set plus JSX).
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

; JSX: children indent inside their element, attributes inside a multi-line
; opening tag; the closing tag (and a lone `>` / `/>`) dedents.
[
  (jsx_opening_element)
  (jsx_self_closing_element)
  (jsx_expression)
] @indent

; @extend: an element whose closing tag isn't typed yet already indents its
; children; the closing tag (a trailing @outdent child) ends it.
(jsx_element) @extend

(jsx_closing_element "</" @outdent)
(jsx_opening_element ">" @outdent)
(jsx_self_closing_element "/>" @outdent)
