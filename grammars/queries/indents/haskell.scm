; Haskell structural indentation. Layout blocks (do / case-of / where / let)
; have no closing token, so they use @extend; bracketed literals use @indent.
(do) @extend

; A definition's right-hand side, a `case`'s alternatives and a data type's
; constructors/record continue one step in when they wrap.
[
  (function)
  (bind)
  (case)
  (data_type)
  (newtype)
] @indent

[
  (list)
  (tuple)
] @indent

[")" "]"] @outdent
