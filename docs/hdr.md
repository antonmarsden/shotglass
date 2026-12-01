# Linear HDR

[README](../README.md) · [Movies](movies.md) · [Channels](channels.md) · [Layers and blends](layers.md) · [Feedback buffers](buffers.md) · [Linear HDR](hdr.md) · [Motion blur](motion-blur.md) · [Sound](sound.md) · [Audio files](audio-files.md) · [Loop films](loop-films.md) · [The player](player.md) · [Player control channel](control.md) · [Projects and libraries](libraries.md) · [Testing GLSL and quality metrics](testing-and-quality.md) · [Command line and export](cli.md) · [Testing shotglass](testing.md)

By default a film works the way it always has: every scene, layer and comp draws
into 8-bit targets, and what a shader writes is the display value (sRGB-encoded,
clipped to 0..1). Opt in to a floating-point working space in `movie.toml`:

```toml
working = "linear-hdr"          # default "display": the old path, unchanged
output = "kit/tonemap/agx"      # optional: the output transform (a library pass or a film file)
```

With `working = "linear-hdr"`:

- Scenes, layers, comps, buffers' `@picture`/`@input` and motion blur's sub-frames
  draw into RGBA16F targets. What a shader writes is **linear light, unclamped**
  (premultiplied, as layers always are): 4.0 is four times as bright as white.
- The over pass, blend passes and transitions mix those linear values, as light does.
- Motion blur adds the float sub-frames straight up (no decode), so a highlight
  brighter than white streaks bright instead of grey.
- At the end, **one output transform** maps the linear picture to display sRGB. It
  has the transition interface: `vec4 transition(vec2 uv)` reading the linear picture
  with `getFromColor(uv)` and returning the display-referred (sRGB-encoded) colour;
  the output is opaque. Name a library's (`"<library>/<name>"`) or a film file
  (`"fx/out.glsl"`). Without `output` the engine clamps to 0..1 and sRGB-encodes. The
  engine has no built-in tonemaps: looks (AgX, filmic, ACES-like) live in the kit.
- The player, `still`, `strip`, `quality` and `export` all show the transformed
  output, so the preview matches the export.

Textures and footage are not converted: they arrive as stored (sRGB-encoded 8-bit),
so decode them in the shader, or give a texture or footage channel `srgb = true` to have the GPU decode
it. Buffers keep their own `format` (`rgba16f` or `rgba32f` hold HDR state).

Needs shotglass 0.1.13. Desktop GL renders to RGBA16F everywhere it runs; on WebGL 2
(the web player, #2) it needs `EXT_color_buffer_float`. Design notes:
[design/hdr.md](design/hdr.md).
