(function_definition
  name: (identifier) @fold.name) @fold.symbol

(class_definition
  name: (identifier) @fold.name) @fold.symbol

(block
  . (string) @fold.doc)

(call
  function: (identifier) @fold.call)
