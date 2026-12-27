;; An engine whose programs are the outcomes of their own steps. Speaks the interface in
;; engine/README.md, as QuickJS does.
(module
  (import "env" "memory" (memory 2))
  (import "rt" "read" (func $read (param i32 i32 i32 i32) (result i32)))
  (import "rt" "log" (func $log (param i32 i32)))
  (import "rt" "fail" (func $fail (param i32 i32)))
  (export "memory" (memory 0))

  ;; 0: the end of what is allocated. 4: the length of the script, which is at 1024. 8: whether a
  ;; step has run since the start.
  (data (i32.const 0) "\00\00\01\00\1e\00\00\00")
  (data (i32.const 512) "{\"status\":\"done\",\"effects\":[]}")
  (data (i32.const 600) "{\"status\":\"open\",\"effects\":[{\"set\":{\"name\":\"v\",\"value\":2}},{\"append\":{\"name\":\"l\",\"items\":[4]}},{\"timer\":{\"tag\":\"t\",\"at\":0}}]}")
  (data (i32.const 1024) "{\"status\":\"done\",\"effects\":[]}")

  (func (export "_initialize"))

  (func (export "alloc") (param $len i32) (result i32)
    (local $ptr i32)
    (local.set $ptr (i32.load (i32.const 0)))
    (i32.store (i32.const 0) (i32.add (local.get $ptr) (local.get $len)))
    (local.get $ptr))

  ;; Keeps the script. One that begins with "!" throws.
  (func (export "load") (param $ptr i32) (param $len i32)
    (if (i32.eq (i32.load8_u (local.get $ptr)) (i32.const 33))
      (then (call $fail (local.get $ptr) (local.get $len))))
    (memory.copy (i32.const 1024) (local.get $ptr) (local.get $len))
    (i32.store (i32.const 4) (local.get $len)))

  (func $text (param $ptr i32) (param $len i32) (result i64)
    (i64.or (i64.shl (i64.extend_i32_u (local.get $ptr)) (i64.const 32))
      (i64.extend_i32_u (local.get $len))))

  ;; Puts the six characters at $from in the place of each six in the script that are $mark.
  (func $fill (param $mark i32) (param $from i32)
    (local $at i32)
    (local.set $at (i32.const 1024))
    (loop $on
      (if (i32.eq (i32.load8_u (local.get $at)) (local.get $mark))
        (then (memory.copy (local.get $at) (local.get $from) (i32.const 6))))
      (local.set $at (i32.add (local.get $at) (i32.const 1)))
      (br_if $on (i32.lt_u (local.get $at) (i32.add (i32.const 1024) (i32.load (i32.const 4)))))))

  (func (export "step") (param $input i32) (param $len i32) (result i64)
    (local $at i32)
    (local $end i32)
    (local $break i32)
    (local.set $at (i32.const 1024))
    (local.set $end (i32.add (local.get $at) (i32.load (i32.const 4))))
    ;; &: writes and waits in the first step, and does what follows in the second.
    (if (i32.eq (i32.load8_u (local.get $at)) (i32.const 38))
      (then
        (if (i32.eqz (i32.load (i32.const 8)))
          (then
            (i32.store (i32.const 8) (i32.const 1))
            (return (call $text (i32.const 600) (i32.const 125)))))
        (local.set $at (i32.add (local.get $at) (i32.const 1)))))
    ;; *: comes to its first line in the first step, with the message, which has six digits, in the
    ;; place of "$$$$$$". It comes to its second line in the next step, with the last six characters
    ;; of how its call ended in the place of "%%%%%%".
    (if (i32.eq (i32.load8_u (local.get $at)) (i32.const 42))
      (then
        (local.set $at (i32.add (local.get $at) (i32.const 1)))
        (local.set $break (local.get $at))
        (loop $on
          (local.set $break (i32.add (local.get $break) (i32.const 1)))
          (br_if $on (i32.ne (i32.load8_u (local.get $break)) (i32.const 10))))
        (local.set $input (i32.add (local.get $input) (local.get $len)))
        (if (i32.load (i32.const 8))
          (then
            (call $fill (i32.const 37) (i32.sub (local.get $input) (i32.const 9)))
            (local.set $at (i32.add (local.get $break) (i32.const 1)))
            (return (call $text (local.get $at) (i32.sub (local.get $end) (local.get $at))))))
        (i32.store (i32.const 8) (i32.const 1))
        (call $fill (i32.const 36) (i32.sub (local.get $input) (i32.const 8)))
        (return (call $text (local.get $at) (i32.sub (local.get $break) (local.get $at))))))
    ;; ~: logs that, and breaks.
    (if (i32.eq (i32.load8_u (local.get $at)) (i32.const 126))
      (then (call $log (local.get $at) (i32.const 1)) unreachable))
    ;; @: never ends.
    (if (i32.eq (i32.load8_u (local.get $at)) (i32.const 64)) (then (loop $on (br $on))))
    ;; +: takes 80 MiB, and breaks if it doesn't get them.
    (if (i32.eq (i32.load8_u (local.get $at)) (i32.const 43))
      (then (if (i32.eq (memory.grow (i32.const 1280)) (i32.const -1)) (then unreachable))))
    ;; ?: logs what it reads.
    (if (i32.eq (i32.load8_u (local.get $at)) (i32.const 63))
      (then
        (local.set $at (i32.add (local.get $at) (i32.const 1)))
        (call $log (i32.const 8192) (call $read
          (local.get $at) (i32.sub (local.get $end) (local.get $at))
          (i32.const 8192) (i32.const 1000)))
        (return (call $text (i32.const 512) (i32.const 30)))))
    (call $text (local.get $at) (i32.sub (local.get $end) (local.get $at)))))
