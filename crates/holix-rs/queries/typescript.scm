(function_declaration
  name: (identifier) @fold.name) @fold.symbol

(class_declaration
  name: (type_identifier) @fold.name) @fold.symbol

(interface_declaration
  name: (type_identifier) @fold.name) @fold.symbol

(export_statement
  declaration: (function_declaration
    name: (identifier) @fold.name)) @fold.symbol @fold.export

(export_statement
  declaration: (class_declaration
    name: (type_identifier) @fold.name)) @fold.symbol @fold.export

(export_statement
  declaration: (lexical_declaration
    (variable_declarator
      name: (identifier) @fold.name))) @fold.symbol @fold.export

(comment) @fold.doc

(call_expression
  function: (identifier) @fold.call)
