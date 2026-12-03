;; Test module (#200, selftest "sound stages: a failed block…"): counts its blocks in
;; memory and outputs the count on both channels. counter.wasm is this file assembled.
(module
  (memory (export "memory") 1)
  (func (export "getNumInputs") (param i32) (result i32) i32.const 2)
  (func (export "getNumOutputs") (param i32) (result i32) i32.const 2)
  (func (export "init") (param $dsp i32) (param $rate i32)
    (f32.store (local.get $dsp) (f32.const 0)))
  (func (export "setParamValue") (param i32 i32 f32))
  (func (export "compute") (param $dsp i32) (param $n i32) (param $ins i32) (param $outs i32)
    (local $i i32) (local $c f32)
    (local.set $c (f32.add (f32.load (local.get $dsp)) (f32.const 1)))
    (f32.store (local.get $dsp) (local.get $c))
    (block $done
      (loop $next
        (br_if $done (i32.ge_s (local.get $i) (local.get $n)))
        (f32.store (i32.add (i32.load (local.get $outs)) (i32.shl (local.get $i) (i32.const 2)))
          (local.get $c))
        (f32.store (i32.add (i32.load offset=4 (local.get $outs)) (i32.shl (local.get $i) (i32.const 2)))
          (local.get $c))
        (local.set $i (i32.add (local.get $i) (i32.const 1)))
        (br $next))))
)
