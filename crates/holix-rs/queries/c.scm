(function_definition
  declarator: (function_declarator
    declarator: (identifier) @fold.name)) @fold.symbol

(struct_specifier
  name: (type_identifier) @fold.name
  body: (field_declaration_list)) @fold.symbol

(comment) @fold.doc

(call_expression
  function: (identifier) @fold.call)
