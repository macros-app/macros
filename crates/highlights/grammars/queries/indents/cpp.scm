; C++ structural indentation.
[
  (compound_statement)
  (field_declaration_list)
  (enumerator_list)
  (initializer_list)
  (argument_list)
  (parameter_list)
  (declaration_list)
  (template_parameter_list)
  (template_argument_list)
] @indent

["}" ")" "]"] @outdent

; `case x:` / `default:` bodies (@extend: see javascript.scm).
(case_statement) @extend

; `public:` / `private:` sit at the class's own column.
(access_specifier ["public" "private" "protected"] @outdent)
