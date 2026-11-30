# Motion blur

A film can ask for motion blur on every frame (needs `shotglass = "0.1.13"`):

```toml
motion_blur = { shutter = 180, samples = 8 }
```

Each frame is then the **average of the whole frame rendered at `samples` times**
inside a shutter interval: scenes, layers, comps, transitions and keyframed values
all move during the shutter, so everything that moves blurs, with no change to any
shader. It is the engine's temporal supersampling; blur written inside a shader
(analytic smearing, velocity) is kit work and can be combined with it.

| field | meaning |
|---|---|
| `shutter` | shutter angle in degrees, 0 to 360. 180 = the shutter is open for half a frame (the classic film look); 360 = the whole frame; 0 = no motion blur, but the samples are still drawn (for [sub-frame](#sub-frames) effects such as depth of field). |
| `samples` | renders averaged per frame, 1 to 64. `samples = 1` is no blur. Cost is `samples` × a frame. 8 is usually smooth; fast motion over a wide shutter may want 16–32. |

## Per shot

A shot can override the film's shutter (the film's `motion_blur` sets `samples`):

```toml
[[shot]]
id = "fight"
scene = "scenes/fight.glsl"
duration = 4
motion_blur = { shutter = 45 }   # crisp, staccato; 0 = no motion blur
```

The shot's shutter applies to the whole frame while it is on screen, layers
included. Over a transition the shutter goes from the outgoing shot's to the incoming
shot's as the transition progresses, so the streak length never jumps; at a hard cut
the new shot's shutter starts on its first frame. A comp's shots can't set it: a comp
is blurred with whatever shows it.

## What is sampled

- **Times.** A *trailing* shutter, like a film camera's: the interval ends at the
  frame's own time `frame_time(n)` and reaches `shutter/360` of a frame back; the
  samples are spread evenly over it, the last at the frame's time. Moving things look
  as if they had a streak behind them that ends where they are. The times depend only
  on the film and the frame number, so the output stays deterministic.
- **Cuts.** The shutter never reaches back over a hard cut (a shot without a
  `transition`) or before the start of the film: the first frame of a shot after a cut
  is sharp. Over a transition, motion is continuous and the shutter crosses it. In a
  `loop = true` film, frame 0 reaches back over the seam into the end of the period.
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

The samples are summed in a 32-bit float target and the average is written to the
normal 8-bit output, once. The average is of the output's (sRGB-encoded) values.

## Sub-frames

Each sample's shaders can tell which sample they are drawing, so depth of field, soft
shadows or antialiasing can use the same samples instead of looping in the shader:
`iSubframe` (0 … `iSubframeCount` − 1), `iSubframeCount`, and `iSubframeJitter`, four
values in [0, 1), spread evenly over the samples and the same every run (`.xy` for a lens
position, `.zw` free). With `shutter = 0` the samples are all at the frame's time: depth of field with a
moving camera and no motion blur. Without blur (`samples = 1`, the player) they are
0, 1 and 0.5, so a lens is a pinhole;
feedback buffers always see that. Library code that should also work on older engines:

```glsl
#ifdef SG_HAS_SUBFRAME
  vec2 lens = iSubframeJitter.xy;   // the engine's samples
#else
  /* its own loop over lens samples */
#endif
```

## Where it applies

`shotglass still`, `strip` and `export` (WebM, ffmpeg and PNG) render the blur.
**The player shows the film without blur**: it renders once per film frame and never
waits, and `samples` × the work wouldn't fit. Use `shotglass still` or `strip` to look
at blurred frames. `shotglass quality` measures the unblurred picture for now.

See [the design note](design/motion-blur.md) for why it works this way.
