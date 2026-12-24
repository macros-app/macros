; Rust structural indentation.
[
  (block)
  (declaration_list)
  (field_declaration_list)
  (enum_variant_list)
  (field_initializer_list)
  (ordered_field_declaration_list)
  (arguments)
  (parameters)
  (array_expression)
  (tuple_expression)
  (tuple_pattern)
  (struct_pattern)
  (use_list)
  (match_block)
  (token_tree)
  (where_clause)
  ; A method chain broken across lines (`x` ⏎ `.iter()` ⏎ `.map(…)`): the
  ; continuation lines sit one step past the line the chain starts on. Every
  ; link nests in the next, all starting on that first row, so the per-row
  ; dedupe counts the chain once.
  (field_expression)
  (await_expression)
] @indent

["}" ")" "]"] @outdent
