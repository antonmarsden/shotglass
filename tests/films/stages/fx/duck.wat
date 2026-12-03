;; A side-chain test module (#200): ducks its input by the level of the side-chain.
;; Four inputs (input L, R, then side-chain L, R), two outputs, FAUST's interface.
;; An envelope follows the side-chain's peak (instant attack, a slow release), and the
;; input is scaled by 1 - depth · min(envelope, 1). tests/films/stages/fx/duck.wasm is
;; this file assembled (a unit test keeps the two in step).
;;
;; State at dsp = 0:  0 rate (i32)   4 depth   8 envelope: 12 bytes in all.
(module
  (memory (export "memory") 1)

  (func (export "getNumInputs") (param i32) (result i32) i32.const 4)
  (func (export "getNumOutputs") (param i32) (result i32) i32.const 2)

  (func (export "init") (param $dsp i32) (param $rate i32)
    (i32.store (local.get $dsp) (local.get $rate))
    (f32.store offset=4 (local.get $dsp) (f32.const 0.8))
    (f32.store offset=8 (local.get $dsp) (f32.const 0)))

  (func (export "setParamValue") (param $dsp i32) (param $index i32) (param $v f32)
    (f32.store (i32.add (local.get $dsp) (local.get $index)) (local.get $v)))

  (func (export "compute") (param $dsp i32) (param $n i32) (param $ins i32) (param $outs i32)
    (local $i i32) (local $o i32) (local $env f32) (local $g f32)
    (local.set $env (f32.load offset=8 (local.get $dsp)))
    (block $done
      (loop $next
        (br_if $done (i32.ge_s (local.get $i) (local.get $n)))
        (local.set $o (i32.shl (local.get $i) (i32.const 2)))
        ;; env = max(|side L|, |side R|, env · 0.9995)
        (local.set $env
          (f32.max
            (f32.mul (local.get $env) (f32.const 0.9995))
            (f32.max
              (f32.abs (f32.load (i32.add (i32.load offset=8 (local.get $ins)) (local.get $o))))
              (f32.abs (f32.load (i32.add (i32.load offset=12 (local.get $ins)) (local.get $o)))))))
        (local.set $g
          (f32.sub (f32.const 1)
            (f32.mul (f32.load offset=4 (local.get $dsp))
              (f32.min (local.get $env) (f32.const 1)))))
        (f32.store (i32.add (i32.load (local.get $outs)) (local.get $o))
          (f32.mul (local.get $g)
            (f32.load (i32.add (i32.load (local.get $ins)) (local.get $o)))))
        (f32.store (i32.add (i32.load offset=4 (local.get $outs)) (local.get $o))
          (f32.mul (local.get $g)
            (f32.load (i32.add (i32.load offset=4 (local.get $ins)) (local.get $o)))))
        (local.set $i (i32.add (local.get $i) (i32.const 1)))
        (br $next)))
    (f32.store offset=8 (local.get $dsp) (local.get $env)))
)
