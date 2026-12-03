;; A small sound-stage module for the tests (#200): a one-pole lowpass into a feedback
;; echo, stereo, with FAUST's interface. tests/films/stages/fx/echo.wasm is this file
;; assembled (`wat::parse_str`); a unit test keeps the two in step.
;;
;; State at dsp = 0:  0 rate (i32)   4 cutoff (Hz)   8 feedback   12 mix
;;                    16 low-pass L  20 low-pass R   24 write position (i32)
;;                    32 delay line L (6000 f32), then R: 48032 bytes in all.
(module
  (import "env" "_expf" (func $expf (param f32) (result f32)))
  (memory (export "memory") 1)

  (func (export "getNumInputs") (param i32) (result i32) i32.const 2)
  (func (export "getNumOutputs") (param i32) (result i32) i32.const 2)

  (func (export "init") (param $dsp i32) (param $rate i32)
    (memory.fill (i32.add (local.get $dsp) (i32.const 16)) (i32.const 0) (i32.const 48016))
    (i32.store (local.get $dsp) (local.get $rate))
    (f32.store offset=4 (local.get $dsp) (f32.const 2000))
    (f32.store offset=8 (local.get $dsp) (f32.const 0.5))
    (f32.store offset=12 (local.get $dsp) (f32.const 0.5)))

  (func (export "setParamValue") (param $dsp i32) (param $index i32) (param $v f32)
    (f32.store (i32.add (local.get $dsp) (local.get $index)) (local.get $v)))

  ;; One sample of one channel: low-pass state at $lp, delay line at $line.
  (func $chan (param $dsp i32) (param $x f32) (param $a f32) (param $lp i32) (param $line i32)
              (result f32)
    (local $y f32) (local $d f32) (local $at i32)
    (local.set $y
      (f32.add (f32.load (local.get $lp))
        (f32.mul (local.get $a) (f32.sub (local.get $x) (f32.load (local.get $lp))))))
    (f32.store (local.get $lp) (local.get $y))
    (local.set $at
      (i32.add (local.get $line) (i32.shl (i32.load offset=24 (local.get $dsp)) (i32.const 2))))
    (local.set $d (f32.load (local.get $at)))
    (f32.store (local.get $at)
      (f32.add (local.get $y) (f32.mul (f32.load offset=8 (local.get $dsp)) (local.get $d))))
    (f32.add (local.get $y) (f32.mul (f32.load offset=12 (local.get $dsp)) (local.get $d))))

  (func (export "compute") (param $dsp i32) (param $n i32) (param $ins i32) (param $outs i32)
    (local $i i32) (local $a f32) (local $o i32) (local $pos i32)
    ;; a = 1 - exp(-2π fc / rate), once per block
    (local.set $a
      (f32.sub (f32.const 1)
        (call $expf
          (f32.div
            (f32.mul (f32.const -6.2831855) (f32.load offset=4 (local.get $dsp)))
            (f32.convert_i32_s (i32.load (local.get $dsp)))))))
    (block $done
      (loop $next
        (br_if $done (i32.ge_s (local.get $i) (local.get $n)))
        (local.set $o (i32.shl (local.get $i) (i32.const 2)))
        (f32.store (i32.add (i32.load (local.get $outs)) (local.get $o))
          (call $chan (local.get $dsp)
            (f32.load (i32.add (i32.load (local.get $ins)) (local.get $o)))
            (local.get $a)
            (i32.add (local.get $dsp) (i32.const 16))
            (i32.add (local.get $dsp) (i32.const 32))))
        (f32.store (i32.add (i32.load offset=4 (local.get $outs)) (local.get $o))
          (call $chan (local.get $dsp)
            (f32.load (i32.add (i32.load offset=4 (local.get $ins)) (local.get $o)))
            (local.get $a)
            (i32.add (local.get $dsp) (i32.const 20))
            (i32.add (local.get $dsp) (i32.const 24032))))
        (local.set $pos (i32.add (i32.load offset=24 (local.get $dsp)) (i32.const 1)))
        (i32.store offset=24 (local.get $dsp)
          (select (i32.const 0) (local.get $pos) (i32.ge_s (local.get $pos) (i32.const 6000))))
        (local.set $i (i32.add (local.get $i) (i32.const 1)))
        (br $next))))
)
