# Motion blur

[README](../README.md) · [Movies](movies.md) · [Channels](channels.md) · [Layers and blends](layers.md) · [Feedback buffers](buffers.md) · [Linear HDR](hdr.md) · [Motion blur](motion-blur.md) · [Sound](sound.md) · [Audio files](audio-files.md) · [Loop films](loop-films.md) · [The player](player.md) · [Player control channel](control.md) · [Projects and libraries](libraries.md) · [Testing GLSL and quality metrics](testing-and-quality.md) · [Command line and export](cli.md) · [Testing shotglass](testing.md)

A film can render every frame as the average of several sub-frames (needs
`shotglass = "0.1.13"`); with a shutter, that is motion blur:

```toml
subframes = 8     # renders averaged per frame
shutter = 180     # spread over half a frame: motion blur
```

Each frame is then the **average of the whole frame rendered `subframes` times**
inside a shutter interval: scenes, layers, comps, transitions and keyframed values
all move during the shutter, so everything that moves blurs, with no change to any
shader. It is the engine's temporal supersampling; blur written inside a shader
(analytic smearing, velocity) is kit work and can be combined with it.

| field | meaning |
|---|---|
| `subframes` | renders averaged per frame, 1 to 64 (default 1: none). Cost is `subframes` × a frame. 8 is usually smooth; fast motion over a wide shutter may want 16–32. |
| `shutter` | how long the sub-frames spread in time, as a shutter angle in degrees, 0 to 360 (default 0). 180 = open for half a frame (the classic film look); 360 = the whole frame; 0 = all at the frame's own time: no motion blur, for [sub-frame](#sub-frames) effects such as depth of field. A shutter needs `subframes` of 2 or more. |
| `shutter_offset` | where the shutter sits relative to the frame's time, from -1 to 1 (as Houdini's Shutter Offset), or a word: `"trailing"` (-1: it closes at the frame's time, like a film camera's; the streak ends where the object is), `"centre"`/`"center"` (0, the default: **centred** on the frame, as in most renderers), `"leading"` (1: it opens at the frame's time). Values in between move it part of the way. |
| `shutter_curve` | how much each moment of the shutter counts: `"box"` (default: all equally), `"triangle"` (opening and closing gradually, which softens the steps between sub-frames in a streak), or a list of 2 to 64 weights from open to close, linear in between (`[0, 1, 1, 0]`: a soft open and close; `[0.2, 1]`: a streak that fades out behind the object). Weights are normalised. |

The two are separate settings, as in offline renderers: `subframes` is how many
renders, `shutter` is whether they move in time.

## Per shot

A shot can override any of them:

```toml
[[shot]]
id = "fight"
scene = "scenes/fight.glsl"
duration = 4
shutter = 45        # crisp, staccato; 0 = no motion blur

[[shot]]
id = "title"
scene = "scenes/title.glsl"
duration = 3
subframes = 1       # nothing moves: one render per frame

[[shot]]
id = "macro"
scene = "scenes/macro.glsl"
duration = 2
subframes = 32      # a shallow-focus close-up wants more lens samples
```

A film can also leave `subframes` at 1 and give it only to the shots that need it.
Over a transition the count is the larger of the two shots'. The shot's shutter applies to the whole frame while it is on screen, layers
included. Over a transition the shutter goes from the outgoing shot's to the incoming
shot's as the transition progresses, so the streak length never jumps (`shutter_offset`
too, and the two shots' `shutter_curve`s are mixed); at a hard cut the new shot's
shutter starts on its first frame. A comp's shots can't set any of them: a
comp is sampled with whatever shows it.

## What is sampled

- **Times.** The shutter is open for `shutter/360` of a frame, by default *centred*
  on the frame's own time `frame_time(n)` (`shutter_offset`): a moving thing's streak
  sits around where the sharp preview in the player shows it. The interval is cut into
  `subframes` equal slices and each sample is taken in the middle of one, weighted by
  `shutter_curve` there. The times and weights depend only on the film and the frame
  number, so the output stays deterministic.
- **Cuts.** The shutter never crosses a hard cut (a shot without a `transition`), on
  either side, nor the film's start or end: the part of it outside the shot is cut
  off and the same `subframes` are **spread over the part that's left** (each keeps
  its `shutter_curve` weight from where it now sits in the whole shutter). So the
  first frame after a cut blurs only forward from the cut, and no samples pile up on
  it. Over a transition, motion is continuous and the shutter crosses it. In a
  `loop = true` film the shutter crosses the seam.
- **iTime and the timeline** follow each sample's time. **iFrame** is the frame
  number in every sample.
- **Footage** (image sequences and video) shows frame n's source frame in every
  sample: footage already has its camera's blur, and blending neighbouring source
  frames would be frame blending, not motion blur.
- **Feedback buffers** step once per frame, as without blur, and every sample reads
  their state at frame n. A buffer reading `@picture` sees the sharp picture. So
  what moves *because of* buffer state (a particle simulation) stays sharp while the
  rest of the frame blurs.
- **Comps** are drawn at each sample's time (their footage and buffers at the comp
  frame of the frame's own time).
- **Sound** is not affected.

The average is taken in linear light: each sample's output is decoded from sRGB, summed
in a 32-bit float target, and the mean is encoded back to sRGB into the normal 8-bit
output, once. So a pixel that is black in half the samples and white in the other half
comes out about 188/255 (half the light), not 128, and a bright edge or highlight
smears with the brightness it has. The output is opaque. What the samples clip (values
above 1 written by a shader, or clipped by compositing before the output) stays clipped:
the decode corrects the average, not the pipeline before it (linear compositing and HDR
working targets are #75). A frame of one sample takes the plain path, unchanged.

## Sub-frames

Each sample's shaders can tell which sample they are drawing, so depth of field, soft
shadows or antialiasing can use the same samples instead of looping in the shader:
`iSubframe` (0 … `iSubframeCount` − 1), `iSubframeCount`, and the sample sets below,
`iSubframeLens` and `iSubframePixel`. Code that needs a particular sequence can
compute its own from `iSubframe` and `iSubframeCount`. With `shutter = 0` the samples are all at the frame's time: depth of field with a
moving camera and no motion blur. With one sub-frame (`subframes = 1`, the player) they are
0, 1 and (0.5, 0.5), so a lens is a pinhole;
feedback buffers always see that. Library code that should also work on older engines:

**Sample sets (#187).** Two per-sub-frame points, each a `vec2` in [0, 1)²:
`iSubframeLens`, for a lens position (or a point on an area light), and
`iSubframePixel`, for a position inside the pixel. Their contract is these properties
(checked by the selftest), not the exact values:

- **Stratified** over the frame's N sub-frames: the lens set has one point in each of
  N columns and in each row of height 2^−m (2^m the largest power of two ≤ N); the
  pixel set, for N = 2^m, has one point in every elementary interval of area 1/N, and
  so does every aligned stretch of 2^j sub-frames.
- **Decorrelated:** from each other and from the sub-frame's place in the shutter, so a
  lens sample never lines up with a shutter time or a pixel offset. Consecutive
  sub-frames get points far apart.
- **Stable per frame:** a function of the film's title, the frame number, the sub-frame
  and the count. The same every run, different from frame to frame (so the remaining
  grain changes each frame rather than staying fixed) and between films with
  different titles (films without a `title` are all "Untitled" and share sets).
- (0.5, 0.5) with one sub-frame, and in feedback buffers.

Today the lens set is a randomly shifted Hammersley set, near-optimal for a known 2-D
count, and the pixel set an Owen-scrambled Sobol set; either may change. The pixel
sample isn't only for antialiasing: grain, dithering or anything else that wants a
well-spread point per sub-frame can use it. (`iSubframeJitter`, a `vec4` from #174, was
removed in #193: its `.xy` was the lens set and `.zw` a weaker pixel set. A shader that
still reads it fails `check` with a message naming its replacements.) **Pixel reconstruction is the shader's job:** the
engine never moves a sub-frame in screen space. Box filtering over one pixel is
`fragCoord + iSubframePixel - 0.5`; a wider or weighted filter maps the point through
its inverse CDF. Use the per-pixel shift below for these too, with a different hash
for each.

```glsl
#ifdef SG_HAS_SUBFRAME
  vec2 j = iSubframeLens;           // the engine's lens samples
  if (iSubframeCount > 1)
    j = fract(j + pixelHash(uvec2(fragCoord)));   // decorrelate per pixel (below)
  vec2 lens = concentricDisc(j) * aperture;       // round aperture; 0.5 → centre
#else
  /* its own loop over lens samples */
#endif
```

**Decorrelate per pixel.** These sets are the same for every pixel of a sub-frame, so
used as it is, the frame is N pinhole renders averaged: out-of-focus edges show as N
overlaid copies. Shifting it by a per-pixel hash and wrapping into [0, 1) (a
Cranley–Patterson rotation) keeps each pixel's set evenly spread but different from
its neighbours', so the copies become grain. The grain falls only as 1/√N: at 16
sub-frames a strongly defocused edge still looks speckled, 32 is acceptable and 64
looks like a lens. Depth of field needs far more samples than motion blur, where the
copies line up into a streak. (A structured pattern such as interleaved gradient noise
trades the speckle for visible hatching at these counts; plain per-pixel random offsets
look more natural.) Skip the shift with one sub-frame so a
pinhole stays a pinhole, use an integer hash (not `fract(sin(…))`, which differs
between GPUs), and map to a disc (e.g. Shirley–Chiu's concentric map) for round bokeh.
`tests/films/dof/scenes/lens.glsl` has both functions.

## Where it applies

`shotglass still`, `strip` and `export` (WebM, ffmpeg and PNG) render the blur with the
film's full sub-frame count. `shotglass quality` measures the unblurred picture for now.

**The player shows the film without blur unless you turn on the sub-frame preview**
(#176): press B or tick "sub-frames" in the Performance panel. It's a preview setting,
like muted layers: `still`, `strip` and `export` always use the film's count.

- **Paused** (and idle for a moment), the player draws the film's full count, so the
  frame matches `still`.
- **Playing or scrubbing**, the count adapts to the GPU budget (one film frame of GPU
  time, as for the render scale; GPU time only, compiles and sound don't count). If a
  frame's sub-frames take over 90% of the budget, the count is halved (several times at
  once if needed) to fit 80%. **Sub-frames go first:** the render scale drops only once
  the preview is down to one sub-frame, and it comes back first: the count doubles
  again only at full resolution, one step at a time, and only when the doubled count is
  predicted under 60% of the budget. Between 60% and 90% nothing moves, so the count
  doesn't flicker.
- A lower count halves frame n's (8 → 4 → 2 → 1; 6 → 3 → 1), keeping its shutter,
  offset, curve and cut resampling, and the sample sets (`iSubframeLens`,
  `iSubframePixel`) for that count. One sub-frame is the unblurred frame. So a preview
  frame can differ from the export's; while it does, the transport shows "sub-frames
  4/8".
- The stats show the count drawn and the film's (`subframes` on the control channel).
  Without a GPU timer the preview draws one sub-frame while playing.

Rough cost: a frame's GPU time × the count (layers that can't change within a frame
are drawn once, #185). The demo at 1920×1080 on an RTX 3060 fits 8 at 30 fps; heavy
shots and the `dof` film's 64 drop to fewer while playing.

See [the design note](design/motion-blur.md) for why it works this way.
