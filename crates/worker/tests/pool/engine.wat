;; An engine that does what an event says, by its first letter. An event that begins with "{" is
;; itself the outcome. Speaks the interface in engine/README.md, as QuickJS does.
(module
  (import "env" "memory" (memory 3))
  (import "rt" "now" (func $now (result i64)))
  (import "rt" "random" (func $random (param i32 i32)))
  (import "rt" "read" (func $read (param i32 i32 i32 i32) (result i32)))
  (import "rt" "log" (func $log (param i32 i32)))
  (import "rt" "fail" (func $fail (param i32 i32)))
  (export "memory" (memory 0))

  ;; 0: the end of what is allocated. 4: the length of the script, which is at 1024. 8: whether
  ;; `_initialize` has run.
  (data (i32.const 0) "\00\00\02\00")
  (data (i32.const 256) "{\"status\":\"open\",\"effects\":[{\"cancel\":{\"tag\":0}}]}")
  (data (i32.const 512) "the engine gave up")

  (func (export "_initialize") (i32.store (i32.const 8) (i32.const 1)))

  (func (export "alloc") (param $len i32) (result i32)
    (local $ptr i32)
    (local.set $ptr (i32.load (i32.const 0)))
    (i32.store (i32.const 0) (i32.add (local.get $ptr) (local.get $len)))
    (block $fits
      (br_if $fits (i32.le_u (i32.load (i32.const 0)) (i32.mul (memory.size) (i32.const 65536))))
      (br_if $fits (i32.ne (i32.const -1) (memory.grow
        (i32.add (i32.const 1) (i32.shr_u (local.get $len) (i32.const 16))))))
      unreachable)
    (local.get $ptr))

  ;; Keeps the script. One that begins with "!" throws, and one with "+" takes 256 MiB.
  (func (export "load") (param $ptr i32) (param $len i32)
    (if (i32.eqz (i32.load (i32.const 8))) (then unreachable))
    (if (i32.eq (i32.load8_u (local.get $ptr)) (i32.const 33))
      (then (call $fail (local.get $ptr) (local.get $len))))
    (if (i32.eq (i32.load8_u (local.get $ptr)) (i32.const 43))
      (then (drop (memory.grow (i32.const 4096)))))
    (memory.copy (i32.const 1024) (local.get $ptr) (local.get $len))
    (i32.store (i32.const 4) (local.get $len)))

  (func $recurse (param $depth i64) (result i64)
    (i64.add (local.get $depth) (call $recurse (i64.add (local.get $depth) (i64.const 1)))))

  (func $text (param $ptr i32) (param $len i32) (result i64)
    (i64.or (i64.shl (i64.extend_i32_u (local.get $ptr)) (i64.const 32))
      (i64.extend_i32_u (local.get $len))))

  (func $is (param $event i32) (param $letter i32) (result i32)
    (i32.eq (i32.load8_u (local.get $event)) (local.get $letter)))

  (func (export "step") (param $ptr i32) (param $len i32) (result i64)
    (local $at i32)
    ;; {: this outcome.
    (if (call $is (local.get $ptr) (i32.const 123))
      (then (return (call $text (local.get $ptr) (local.get $len)))))
    ;; c: counts the steps since the start, in the tag of a cancel.
    (if (call $is (local.get $ptr) (i32.const 99))
      (then
        (i32.store8 (i32.const 301) (i32.add (i32.load8_u (i32.const 301)) (i32.const 1)))
        (return (call $text (i32.const 256) (i32.const 50)))))
    ;; s: the script that was loaded.
    (if (call $is (local.get $ptr) (i32.const 115))
      (then (return (call $text (i32.const 1024) (i32.load (i32.const 4))))))
    ;; r: the state that the rest of the event names, or what "c" gives.
    (if (call $is (local.get $ptr) (i32.const 114))
      (then
        (local.set $at (call $read (i32.add (local.get $ptr) (i32.const 1))
          (i32.sub (local.get $len) (i32.const 1)) (i32.const 65536) (i32.const 10)))
        (if (i32.gt_s (local.get $at) (i32.const 10))
          (then (local.set $at (call $read (i32.add (local.get $ptr) (i32.const 1))
            (i32.sub (local.get $len) (i32.const 1)) (i32.const 65536) (i32.const 65536)))))
        (if (i32.lt_s (local.get $at) (i32.const 0))
          (then (return (call $text (i32.const 256) (i32.const 50)))))
        (return (call $text (i32.const 65536) (local.get $at)))))
    ;; n: the last digits of the time and of a random number, as tags.
    (if (call $is (local.get $ptr) (i32.const 110))
      (then
        (call $random (i32.const 16) (i32.const 4))
        (i32.store8 (i32.const 301) (i32.add (i32.const 48) (i32.rem_u (i32.add
          (i32.wrap_i64 (call $now)) (i32.load (i32.const 16))) (i32.const 10))))
        (return (call $text (i32.const 256) (i32.const 50)))))
    ;; w: writes the event to the log, and w and W for ever.
    (if (call $is (local.get $ptr) (i32.const 119))
      (then
        (call $log (local.get $ptr) (local.get $len))
        (return (call $text (i32.const 256) (i32.const 50)))))
    (if (call $is (local.get $ptr) (i32.const 87))
      (then (loop $again (call $log (local.get $ptr) (local.get $len)) (br $again))))
    ;; l: loops for ever.
    (if (call $is (local.get $ptr) (i32.const 108)) (then (loop $again (br $again))))
    ;; a: allocates and uses memory without end.
    (if (call $is (local.get $ptr) (i32.const 97))
      (then (loop $again
        (local.set $at (memory.grow (i32.const 16)))
        (if (i32.eq (local.get $at) (i32.const -1)) (then unreachable))
        (memory.fill (i32.mul (local.get $at) (i32.const 65536)) (i32.const 1)
          (i32.const 1048576))
        (br $again))))
    ;; m: tags with 1 if it gets another MiB, and otherwise with 0.
    (if (call $is (local.get $ptr) (i32.const 109))
      (then
        (i32.store8 (i32.const 301) (i32.add (i32.const 48)
          (i32.ne (memory.grow (i32.const 16)) (i32.const -1))))
        (return (call $text (i32.const 256) (i32.const 50)))))
    ;; N: tags with 1 if a NaN with extra bits comes out of a sum without them.
    (if (call $is (local.get $ptr) (i32.const 78))
      (then
        (i64.store (i32.const 768) (i64.const 0x7ff8000000000123))
        (i32.store8 (i32.const 301) (i32.add (i32.const 48) (i64.eq (i64.const 0x7ff8000000000000)
          (i64.reinterpret_f64 (f64.add (f64.load (i32.const 768)) (f64.const 1))))))
        (return (call $text (i32.const 256) (i32.const 50)))))
    ;; b: is busy for a while.
    (if (call $is (local.get $ptr) (i32.const 98))
      (then
        (loop $again
          (local.set $at (i32.add (local.get $at) (i32.const 1)))
          (br_if $again (i32.lt_u (local.get $at) (i32.const 200000000))))
        (return (call $text (i32.const 256) (i32.const 50)))))
    ;; d: recurses without end.
    (if (call $is (local.get $ptr) (i32.const 100))
      (then (return (call $recurse (i64.const 0)))))
    ;; g: returns garbage. G: returns too much. o: names a place outside of its memory.
    (if (call $is (local.get $ptr) (i32.const 103))
      (then (return (call $text (local.get $ptr) (local.get $len)))))
    (if (call $is (local.get $ptr) (i32.const 71))
      (then
        (drop (memory.grow (i32.const 320)))
        (return (call $text (i32.const 0) (i32.const 20971520)))))
    (if (call $is (local.get $ptr) (i32.const 111))
      (then (return (call $text (i32.const -16) (i32.const 1024)))))
    ;; f: the engine gives up. Anything else is a trap.
    (if (call $is (local.get $ptr) (i32.const 102))
      (then (call $fail (i32.const 512) (i32.const 18))))
    unreachable))
