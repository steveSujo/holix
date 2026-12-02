(function_item
  name: (identifier) @fold.name) @fold.symbol

(struct_item
  name: (type_identifier) @fold.name) @fold.symbol

(enum_item
  name: (type_identifier) @fold.name) @fold.symbol

(trait_item
  name: (type_identifier) @fold.name) @fold.symbol

(impl_item
  type: (type_identifier) @fold.name) @fold.symbol

(line_outer_doc_comment) @fold.doc
(block_outer_doc_comment) @fold.doc
(line_comment) @fold.doc
(block_comment) @fold.doc

(call_expression
  function: (identifier) @fold.call)
