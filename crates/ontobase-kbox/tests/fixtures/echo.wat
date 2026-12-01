;; A deterministic test guest. Its input is a NodeId followed by an OBK1
;; envelope. Return the pointer and length of that envelope, without imports.
(module
  (memory (export "memory") 1)
  (func (export "onto_action") (param $length i32) (result i64)
    i64.const 34359738368
    local.get $length
    i32.const 8
    i32.sub
    i64.extend_i32_u
    i64.or))
