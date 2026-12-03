;; Test module (#200, selftest "sound stages: a failed block…"): passes its input
;; through, but traps when the first input sample of a block is 6 (the counter's sixth
;; block). trap.wasm is this file assembled.
(module
  (memory (export "memory") 1)
  (func (export "getNumInputs") (param i32) (result i32) i32.const 2)
  (func (export "getNumOutputs") (param i32) (result i32) i32.const 2)
  (func (export "init") (param i32 i32))
  (func (export "setParamValue") (param i32 i32 f32))
  (func (export "compute") (param $dsp i32) (param $n i32) (param $ins i32) (param $outs i32)
    (if (f32.eq (f32.load (i32.load (local.get $ins))) (f32.const 6)) (then unreachable))
    (memory.copy (i32.load (local.get $outs)) (i32.load (local.get $ins))
      (i32.shl (local.get $n) (i32.const 2)))
    (memory.copy (i32.load offset=4 (local.get $outs)) (i32.load offset=4 (local.get $ins))
      (i32.shl (local.get $n) (i32.const 2))))
)
