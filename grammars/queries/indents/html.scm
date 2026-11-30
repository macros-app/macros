; HTML structural indentation: the content between an element's tags indents,
; and the closing tag's line dedents. @extend, so an element whose end tag
; hasn't been typed yet already indents its content; one that has its end tag
; is closed (the engine treats a trailing @outdent child as the terminator).
; Void elements never get an end tag, so they open nothing.
((element
   (start_tag (tag_name) @_tag)) @extend
 (#not-any-of? @_tag
  "area" "base" "br" "col" "embed" "hr" "img" "input" "link" "meta"
  "param" "source" "track" "wbr"))

[
  (script_element)
  (style_element)
] @indent

(end_tag "</" @outdent)
(erroneous_end_tag "</" @outdent)
