;; Test module (#200, selftest "sound stages: a live reload that fails…"): starts only at
;; 48 kHz (init traps at any other rate), so it passes the load check (made at 48 kHz) and
;; fails when a soundtrack at another device rate starts it. Otherwise it passes its input
;; through. picky.wasm is this file assembled.
(module
  (memory (export "memory") 1)
  (func (export "getNumInputs") (param i32) (result i32) i32.const 2)
  (func (export "getNumOutputs") (param i32) (result i32) i32.const 2)
  (func (export "init") (param $dsp i32) (param $rate i32)
    (if (i32.ne (local.get $rate) (i32.const 48000)) (then unreachable)))
  (func (export "setParamValue") (param i32 i32 f32))
  (func (export "compute") (param $dsp i32) (param $n i32) (param $ins i32) (param $outs i32)
    (memory.copy (i32.load (local.get $outs)) (i32.load (local.get $ins))
      (i32.shl (local.get $n) (i32.const 2)))
    (memory.copy (i32.load offset=4 (local.get $outs)) (i32.load offset=4 (local.get $ins))
      (i32.shl (local.get $n) (i32.const 2))))
)
