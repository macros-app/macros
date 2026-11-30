; YAML structural indentation (block + flow collections).
; A level per KEY whose value continues on later lines, and per `- ` item —
; not per block collection: the document's root mapping is a collection too,
; and counting it pushed every line after the first nested one a step too far.
[
  (block_mapping_pair)
  (block_sequence_item)
  (flow_mapping)
  (flow_sequence)
] @indent

["}" "]"] @outdent
