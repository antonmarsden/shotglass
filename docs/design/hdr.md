# Linear HDR working space (#184)

Part of the motion-blur quality epic (#183). #179 averages sub-frames in linear
light, but each sample was first written to an 8-bit sRGB target, so a highlight
clipped to 1.0 before it was averaged: a moving light streaks grey. This note fixes
the scope of the float pipeline.

## Opt-in, old path when unused

`working = "linear-hdr"` in `movie.toml` (film level; a comp is drawn in its film's
space, so comp files don't set it). Without it the renderer takes exactly the old
path: same targets, same passes (`to_linear`/`from_linear` for sub-frames), same
goldens. `Movie::linear_hdr` → `Renderer::hdr`.

## Targets

`ensure_target` takes a `float` flag: the scratch set of every sequence (`a`, `b`,
`freeze`, `work`, `layer`, `picture`, `held`, `input`) and comp instances are RGBA16F
when `hdr`; a format change reallocates (`Target::float`). The output target `out`
stays RGBA8: it is what the player draws, `read_output` reads and export's YUV pass
reads. A linear-hdr frame draws the film into `final_pic` (`Which::Linear`, RGBA16F),
then the output transform composites it into `out`. Motion blur's samples stop at
`final_pic` (`skip_output`); they are summed into `accum` (RGBA32F) with the plain
copy pass, and the output transform is the resolve. Buffers' ring targets keep their
`BufferFormat`; their `@picture` scratch is float in this mode.

Half floats: 11 bits of mantissa (≈ 3 decimal digits) and a range to 65504. Enough
for a picture: 8-bit sRGB has less precision in the shadows. Accumulation stays
RGBA32F, since a sum of many samples needs the headroom.

## Output transform

A pass with the transition interface (`getFromColor`, `transition(uv)`, opaque output),
so library resolution, `#include`, cue defines and `check --web` need nothing new.
The film names it (`output = "kit/tonemap/agx"` or a film file); the engine's default
is `from_linear.glsl` (clamp + exact sRGB encode). That is contract, not a look:
no built-in tonemaps (#183, kit helpers in shotglass-kit#39). It is compiled at
`set_movie` with the copy/over passes and kept from GC; a frame is not shown until it
is ready (never the linear picture shown as if it were display values).

## Texture decode

Not changed. Textures and footage arrive as stored; a shader decodes them, or a
texture opts in to `srgb = true` (`SRGB8_ALPHA8`, decoded by the GPU on sampling,
which already exists). Decoding every texture implicitly would change what existing
shaders see when a film flips the switch, and footage frames would need a second
upload path. The kit can carry `sg_srgb_to_linear` helpers (shotglass-kit#39).

## Memory

Scratch targets double (8 bytes per pixel instead of 4). They are not in a budget
today (only textures, footage and buffer rings/checkpoints are): a 4K film with a
handful of layers holds tens of MB more, well inside what a GPU that renders it has.
The buffer cache budget covers ring and checkpoint targets, which already follow
`BufferFormat`, so it is unchanged. If scratch memory ever matters, `frame_bytes`
style accounting for `SeqTargets` should count `float` targets at 2×.

## Web (#2)

GLSL is unchanged (`check --web` passes: the passes are ordinary transitions). WebGL 2
can sample RGBA16F but rendering to it needs `EXT_color_buffer_float` (near
universal on desktop browsers, patchy on mobile). The web player should refuse a
linear-hdr film without it rather than fall back to 8 bits.

## Later

Invariant-pass caching (#185), shutter curves (#186) and sampling (#187) build on
this. Clipping before the output for non-HDR films stays as it is (#75).
