(function_declaration
  name: (identifier) @fold.name) @fold.symbol

(class_declaration
  name: (type_identifier) @fold.name) @fold.symbol

(interface_declaration
  name: (type_identifier) @fold.name) @fold.symbol

(export_statement) @fold.export

(call_expression
  function: (identifier) @fold.call)
