;; Fixed OBK1 receipt "ok" and one insert for tenant 7, fact 97, entity 1 -> 5, predicate 2, [10,11).
(module
  (memory (export "memory") 1)
  (func (export "onto_action") (param i32) (result i64)
    i64.const 1099511627837) ;; (256 << 32) | 61
  (data (i32.const 256) "\4f\42\4b\31\00\00\00\02\6f\6b\00\00\00\01\00\03\00\07\00\00\00\00\61\02\00\07\00\00\00\00\01\00\00\00\02\08\02\00\07\00\00\00\00\05\00\00\00\00\00\00\00\0a\01\00\00\00\00\00\00\00\0b"))
