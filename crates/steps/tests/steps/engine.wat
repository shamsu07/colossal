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

  ;; Keeps the script. One that begins with "!" throws, and one with "%" never ends. One with "p" is
  ;; JavaScript, as the probe of a release is, so the one before it stays, which is the adapter.
  (func (export "load") (param $ptr i32) (param $len i32)
    (if (i32.eq (i32.load8_u (local.get $ptr)) (i32.const 37)) (then (loop $on (br $on))))
    (if (i32.eq (i32.load8_u (local.get $ptr)) (i32.const 112)) (then (return)))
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

  ;; The end of the first place from $at to $end that has the same $len bytes as $key, or 0.
  (func $find (param $at i32) (param $end i32) (param $key i32) (param $len i32) (result i32)
    (local $same i32)
    (loop $on
      (if (i32.gt_u (i32.add (local.get $at) (local.get $len)) (local.get $end))
        (then (return (i32.const 0))))
      (local.set $same (i32.const 0))
      (block $other
        (loop $more
          (br_if $other (i32.ge_u (local.get $same) (local.get $len)))
          (if (i32.eq (i32.load8_u (i32.add (local.get $at) (local.get $same)))
              (i32.load8_u (i32.add (local.get $key) (local.get $same))))
            (then
              (local.set $same (i32.add (local.get $same) (i32.const 1)))
              (br $more)))))
      (if (i32.eq (local.get $same) (local.get $len))
        (then (return (i32.add (local.get $at) (local.get $len)))))
      (local.set $at (i32.add (local.get $at) (i32.const 1)))
      (br $on))
    unreachable)

  ;; The first place from $at to $end that has $byte, or $end.
  (func $until (param $at i32) (param $end i32) (param $byte i32) (result i32)
    (loop $on
      (if (i32.lt_u (local.get $at) (local.get $end))
        (then (if (i32.ne (i32.load8_u (local.get $at)) (local.get $byte))
          (then
            (local.set $at (i32.add (local.get $at) (i32.const 1)))
            (br $on))))))
    (local.get $at))

  ;; Writes behind what is allocated.
  (func $write (param $from i32) (param $end i32)
    (local $len i32)
    (if (i32.gt_u (local.get $end) (local.get $from))
      (then
        (local.set $len (i32.sub (local.get $end) (local.get $from)))
        (memory.copy (i32.load (i32.const 0)) (local.get $from) (local.get $len))
        (i32.store (i32.const 0) (i32.add (i32.load (i32.const 0)) (local.get $len))))))

  ;; The outcome from $at to $end with the words that begin at $from in the place of "$", the first of
  ;; them in the place of "^", and the others in the place of "|".
  (func $say (param $at i32) (param $end i32) (param $from i32) (result i64)
    (local $to i32)
    (local $space i32)
    (local $start i32)
    (local $byte i32)
    (if (i32.eq (i32.load8_u (local.get $at)) (i32.const 126)) (then unreachable))
    ;; They end with their string, in which a backslash goes before a quote.
    (local.set $to (local.get $from))
    (loop $on
      (if (i32.eq (i32.load8_u (local.get $to)) (i32.const 92))
        (then
          (local.set $to (i32.add (local.get $to) (i32.const 2)))
          (br $on)))
      (if (i32.ne (i32.load8_u (local.get $to)) (i32.const 34))
        (then
          (local.set $to (i32.add (local.get $to) (i32.const 1)))
          (br $on))))
    (local.set $space (call $until (local.get $from) (local.get $to) (i32.const 32)))
    (local.set $start (i32.load (i32.const 0)))
    (loop $on
      (local.set $byte (i32.load8_u (local.get $at)))
      (if (i32.eq (local.get $byte) (i32.const 36))
        (then (call $write (local.get $from) (local.get $to)))
        (else (if (i32.eq (local.get $byte) (i32.const 94))
          (then (call $write (local.get $from) (local.get $space)))
          (else (if (i32.eq (local.get $byte) (i32.const 124))
            (then (call $write (i32.add (local.get $space) (i32.const 1)) (local.get $to)))
            (else (call $write (local.get $at) (i32.add (local.get $at) (i32.const 1)))))))))
      (local.set $at (i32.add (local.get $at) (i32.const 1)))
      (br_if $on (i32.lt_u (local.get $at) (local.get $end))))
    (call $text (local.get $start) (i32.sub (i32.load (i32.const 0)) (local.get $start))))

  ;; What the first rule says that fits what came. Each is a line of two texts that it has to have, one
  ;; after the other, and an outcome, with tabs between them.
  (func $rules (param $at i32) (param $end i32) (param $input i32) (param $stop i32) (result i64)
    (local $second i32)
    (local $third i32)
    (local $line i32)
    (local $found i32)
    (loop $on
      (local.set $second (call $until (local.get $at) (local.get $end) (i32.const 9)))
      (local.set $third (call $until (i32.add (local.get $second) (i32.const 1)) (local.get $end) (i32.const 9)))
      (local.set $line (call $until (local.get $third) (local.get $end) (i32.const 10)))
      (local.set $found (call $find (local.get $input) (local.get $stop)
        (local.get $at) (i32.sub (local.get $second) (local.get $at))))
      (local.set $second (i32.add (local.get $second) (i32.const 1)))
      (if (local.get $found)
        (then (local.set $found (call $find (local.get $found) (local.get $stop)
          (local.get $second) (i32.sub (local.get $third) (local.get $second))))))
      (if (local.get $found)
        (then (return (call $say
          (i32.add (local.get $third) (i32.const 1)) (local.get $line) (local.get $found)))))
      (local.set $at (i32.add (local.get $line) (i32.const 1)))
      (br_if $on (i32.lt_u (local.get $at) (local.get $end))))
    unreachable)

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
    ;; =: has rules for what may come.
    (if (i32.eq (i32.load8_u (local.get $at)) (i32.const 61))
      (then (return (call $rules (i32.add (local.get $at) (i32.const 1)) (local.get $end)
        (local.get $input) (i32.add (local.get $input) (local.get $len))))))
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
