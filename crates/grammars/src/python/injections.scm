((comment) @injection.content
  (#set! injection.language "comment"))

; SQL -----------------------------------------------------------------------------
([
  ; function calls
  (call
    [
      (attribute
        attribute: (identifier))
      (identifier)
    ]
    arguments: (argument_list
      (comment) @_comment
      (string
        (string_content) @injection.content) @injection.host))
  ; string variables
  ((comment) @_comment
    .
    (expression_statement
      (assignment
        right: (string
          (string_content) @injection.content) @injection.host)))
<<<<<<< HEAD
=======
  ; first string variable in a block
  ((comment) @_comment
    .
    (block
      .
      (expression_statement
        (assignment
          right: (string
            (string_content) @injection.content) @injection.host))))
>>>>>>> release/v1.17.2
]
  (#match? @_comment "^(#|#\\s+)(?i:sql)\\s*$")
  (#set! injection.language "sql"))
