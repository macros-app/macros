; Elixir structural indentation. `do … end` blocks indent their body (@indent
; with an `end` outdent); collection/call brackets indent too.
[
  (do_block)
  (list)
  (tuple)
  (map)
  (bitstring)
  (arguments)
] @indent

["}" ")" "]" "end"] @outdent

; `pattern ->` clause bodies (case / cond / fn / receive).
(stab_clause) @extend

; Block-continuation keywords sit at the block's own column.
["else" "rescue" "catch" "after"] @outdent
