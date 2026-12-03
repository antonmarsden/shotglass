;; A tail test module (#200): a plain delay of 6000 frames (0.125 s at 48 kHz) that
;; declares no latency (it's an effect, not a look-ahead) and promises a tail of exactly
;; its length (sg_tail_seconds = 6000 / rate), long enough for a seek's warm-up to be
;; interrupted part way. tests/films/stages/fx/longlag.wasm is this file assembled (a
;; unit test keeps the two in step).
;;
;; State at dsp = 0:  0 write position (i32)   4 line L (6000 f32)   24004 line R
;;                    48004 rate (i32): 48008 bytes.
(module
  (memory (export "memory") 1)

  (func (export "getNumInputs") (param i32) (result i32) i32.const 2)
  (func (export "getNumOutputs") (param i32) (result i32) i32.const 2)
  (func (export "sg_tail_seconds") (param $dsp i32) (result f32)
    (f32.div (f32.const 6000) (f32.convert_i32_s (i32.load offset=48004 (local.get $dsp)))))

  (func (export "init") (param $dsp i32) (param $rate i32)
    (memory.fill (local.get $dsp) (i32.const 0) (i32.const 48004))
    (i32.store offset=48004 (local.get $dsp) (local.get $rate)))

  (func (export "setParamValue") (param $dsp i32) (param $index i32) (param $v f32))

  (func (export "compute") (param $dsp i32) (param $n i32) (param $ins i32) (param $outs i32)
    (local $i i32) (local $o i32) (local $at i32) (local $pos i32) (local $ch i32)
    (block $done
      (loop $next
        (br_if $done (i32.ge_s (local.get $i) (local.get $n)))
        (local.set $o (i32.shl (local.get $i) (i32.const 2)))
        (local.set $pos (i32.load (local.get $dsp)))
        (local.set $ch (i32.const 0))
        (loop $chan
          ;; out = line[pos]; line[pos] = in
          (local.set $at
            (i32.add (i32.add (local.get $dsp) (i32.const 4))
              (i32.add (i32.mul (local.get $ch) (i32.const 24000))
                (i32.shl (local.get $pos) (i32.const 2)))))
          (f32.store
            (i32.add (i32.load (i32.add (local.get $outs) (i32.shl (local.get $ch) (i32.const 2))))
              (local.get $o))
            (f32.load (local.get $at)))
          (f32.store (local.get $at)
            (f32.load
              (i32.add (i32.load (i32.add (local.get $ins) (i32.shl (local.get $ch) (i32.const 2))))
                (local.get $o))))
          (local.set $ch (i32.add (local.get $ch) (i32.const 1)))
          (br_if $chan (i32.lt_s (local.get $ch) (i32.const 2))))
        (local.set $pos (i32.add (local.get $pos) (i32.const 1)))
        (i32.store (local.get $dsp)
          (select (i32.const 0) (local.get $pos) (i32.ge_s (local.get $pos) (i32.const 6000))))
        (local.set $i (i32.add (local.get $i) (i32.const 1)))
        (br $next))))
)
