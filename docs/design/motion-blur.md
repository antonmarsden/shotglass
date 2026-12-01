# Motion blur (#170)

Status: engine part implemented (film/shot `subframes` and `shutter`, headless renders). User
docs: [docs/motion-blur.md](../motion-blur.md).

## The split

Motion blur is a PARITY gap (shotglass-hq PARITY.md). Two options:

- **Kit:** analytic blur inside shaders (velocity-aware SDF smearing, per-object time
  jitter and averaging). No engine change, but per-shader work, and it can't blur what
  the shader doesn't draw: footage, layers, comps, transitions, values the engine
  computes per frame (keyframes, spans, opacity).
- **Engine:** temporal supersampling. Each output frame is the average of the whole
  frame rendered at several sub-frame times inside a shutter interval. Any film blurs
  with no shader change; costs N× a frame.

**Decision: both, split by what they can see.** The engine does temporal
supersampling of the whole frame (this note). Shader-level blur (cheap, analytic,
per object) stays kit work and composes with it.

Rejected alternative: **averaging the last N rendered frames** (frame blending). On fast
motion it shows strobing copies, not streaks, since the in-between times are never
rendered. It's a separate effect (#75 lists frame blending for footage).

## The player's preview (#176)

The player draws sub-frames only with its preview on (B), and then at an adaptive
count: frame n's count halved until it is at most a cap (`Movie::blur_samples_capped`:
same window, offset, curve and resampling; the sample sets of the count drawn), the cap
a power of two chosen from GPU time like the render scale. Order: **fewer sub-frames
first, then lower resolution**, and back in the reverse order (sub-frames are a
nicety, resolution is the picture). Hysteresis: halve above 90% of the budget to fit
80%, double only when predicted under 60%. A blurred frame is timed as one
`GL_TIME_ELAPSED` query around all its sub-frames (the auto scale's budget covers the
whole frame); strip counts use the time per sub-frame. Paused and idle, the full
count. Rejected: a fixed preview count (wastes the 3060's headroom on light films,
stalls on heavy ones), and lowering resolution first (the whole picture goes soft to
keep a nicety; with fewer sub-frames everything but the streak stays as exported).

## Answers to the open questions

### The field

`subframes = <n>` and `shutter = <degrees>` in `movie.toml` at film level, and either
on a `[[shot]]` (shutter 0..=360, 0 = no motion blur; #174 split the original
`motion_blur = { shutter, samples }` into these two so lens-only sampling reads right) to
override the shutter for that shot. Blur is normally on for a whole film (a camera's
180° shutter); a per-shot shutter covers the stylistic exceptions (a narrow shutter for
a crisp action scene, a wide one for a dreamy one).

Per shot, the shutter applies to the whole frame while the shot is on screen (layers
included): one frame has one set of sample times. Over a transition it interpolates
from the outgoing shot's shutter to the incoming one's with the progress, so the streak
length never jumps; a shot's `subframes` overrides the film's (over a transition, the larger of the two), so sample times stay a pure function of
(film, n). Rejected: blurring each shot separately and transitioning the blurred
pictures (the transition's own motion wouldn't blur, and it needs a float target per
shot), and taking the larger shutter during transitions (a jump at the start). A shot
whose shutter is 0 still renders its sub-frames, all at the frame's time (#174):
no motion blur, but per-sample lens jitter still averages; a shader that ignores the
jitter gets exactly the unblurred frame. Comp shots can't set it.
Per-layer blur (a title or HUD that stays sharp over a blurred scene) would need its own
accumulation per layer; it's left for later.

Film level: `shutter` in [0, 360] (0 since #174: sub-frames for the lens only), `subframes` 1..=64 (default 1), shutter default 0, `shutter_offset` in [-1, 1] or `"trailing"`/`"centre"`/`"center"`/`"leading"` (default 0, #186), `shutter_curve` (`"box"` default, `"triangle"`, 2–64 weights); one sub-frame everywhere
resolves to no blur, so such a film takes exactly the old path. Comp files can't set
it: comps are sampled with the film. Engine contract 0.1.13.

### Sample times: a centred shutter (#186)

`Movie::blur_samples(n)`, a pure function of (film, n), is the one source of sample
times and weights: offsets from the time rendered and weights summing to 1;
`blur_offsets(n)` is its offsets, `blur_times(n)` adds them to `frame_time(n)`. With
`o = shutter_offset` (-1..=1, default 0; Houdini's convention, Blender's three named
positions as words) and `S = shutter/360 · frame`, the window is
`[frame_time(n) + (o − 1)/2·S, frame_time(n) + (o + 1)/2·S]`, clipped (below), cut into N
equal slices with a sample in the middle of each:

    t_k = a + (k + ½)/N · (z − a),   k = 0..N−1,   [a, z] = the clipped window

and sample k's weight is `shutter_curve` at its place in the whole window,
`u = (t_k − window start)/S`, normalised over the N samples (equal if they are all 0).
Midpoints make the samples an unbiased (box, or curve-weighted) filter over the window
at any N; at low N the streak is still N discrete copies, which a soft curve
(`"triangle"`, a key list) hides. Over a transition `shutter_offset` is interpolated
like the angle and the two curves' weights are mixed with progress.

**Why centred by default.** The first version (#170) was trailing, like a film camera,
mainly so that no sample would sit after frame n, where feedback buffers haven't
stepped. Centred is the common renderer default (Cycles, V-Ray; "center on frame" in
Maya/Arnold), and the player shows sharp frames at `frame_time(n)`: with a centred
shutter a blurred export's streak sits around where the preview shows the object,
instead of lagging by half a shutter. The buffer concern is met without stepping
ahead: every sample, including those after the frame's time, plans frame n (iFrame,
footage, buffer state, comp frames), so buffers still step once per frame and the
fold's causality is untouched; what moves because of buffer state stays sharp, as it
did with a trailing shutter. Trailing (`-1`) and leading (`1`) remain options.

Looking ahead needed care in three places (#186), each pinned by the selftest
"motion blur: look-ahead sub-frames plan frame n":

- An item that starts between the frame's time and a later sample (a layer from
  0.34 s on frame 10 at 0.333 s) is at its start at the frame's time, not at a
  negative local time: a loop comp there would otherwise wrap to its last frame.
- A comp's frame time is the user's local time at the frame's time mapped through its
  `time_scale` (the old `tc − offset` was only right at speed 1); nested comps get the
  offset in their own clock, and comp instances are memoised by both times.
- Buffers step during whichever sample first reaches `advance_to`; the step runs with
  the offset at 0, so a comp it reads is at the frame's comp frame. With a leading
  shutter a step at the sample's offset read the comp a frame early, and the buffer
  state then depended on blur, breaking the canonical fold.

A `still` at a time between frames places the window around that time (as an
unblurred still keeps it for iTime) and clips it to the shot on screen there
(`blur_samples_at`), so a look-ahead window never crosses the next cut; the settings
(count, angle, offset, curve) are frame n's.

Edges: the window never crosses a hard cut on either side of the shot on screen (its
start without `transition_in`, the next shot's start without one), the film's start or
(not looping) its end. It is **resampled**, not clamped: the same N samples spread over
the part inside the shot, so samples don't pile up on the cut (which weighted the
cut's instant N/k times) and the first frame after a cut blurs forward from it, never
mixing two shots that are never on screen together. Over a transition the motion is
continuous, so it isn't clipped. Loop films wrap the time as usual (in f64): frame 0's
window crosses the seam, since a loop is designed to be seamless.

### Footage: hold frame n's source frame

Every sample shows `source_frame(n)`, not the source frame of its own time. Footage
already carries its camera's motion blur; sub-sampling it would only blend
neighbouring source frames (frame blending, a separate #75 item), and it would multiply
the frames each output frame must have decoded and uploaded ("exact frame or stall"
then holds for N frames). Implementation: the renderer passes frame n, not
`film_frame(t_k)`, into the plan; comps compute their comp frame from the frame's own
time (`blur_offset`), so footage in comps holds too.

### Feedback buffers: step once per frame, read at n

Buffers step once per film frame, never per sample: extra steps would change the
canonical fold (a trail would decay N× faster), and blurred and unblurred renders must
fold to the same state. Every sample of frame n reads the state at n. Consequences:

- Buffers reading `@picture` see the **sharp** picture at `frame_time(n)`: blur is a
  final-output effect. `fold_key` ignores `subframes` and `shutter`, so a blur edit never
  invalidates checkpoints, fold steps never cost N×, and fold state never depends on
  an output setting.
- Content that moves *because of* buffer state (particle sims, reaction-diffusion) stays
  sharp while the scene around it blurs.

Follow-up, not in this change: sample k could read `mix(state[n−1], state[n], s_k)`
(s_k the sample's position in the shutter). Buffers with `history >= 1` already keep
frame n−1, so it needs no extra steps. It's right for smooth fields but ghosts on
discontinuous state (a particle that jumps shows twice); real streaks need velocity
written by the buffer shader, which is kit work.

### Sound

Unchanged. Blur is a picture effect; the soundtrack is synthesised as before.

### Accumulation

Each sample is drawn into the normal RGBA8 output, then decoded from sRGB to linear
light (exact IEC 61966-2-1 curve, `glsl/to_linear.glsl`) and added with weight 1/N
(constant-alpha blending) into an RGBA32F target the size of the output, cleared at
the first sample. A resolve pass (`glsl/from_linear.glsl`) encodes the linear mean back
to sRGB into the output, flipped for readback like any frame. The output is opaque
(alpha 1 throughout), so no alpha convention is needed (#179). RGBA32F rather than RGBA16F: half floats lose about a bit at N = 64,
and the target is only one frame. Sums run in a fixed order on one stack, so frames
stay deterministic (bit-identical run to run on one stack). Averaging in linear light
(#179) corrects the mean of display-referred samples; it can't recover what a sample
clipped. Scene-linear HDR working targets and tone mapping stay with #75.

### Transitions, layers and comps: the whole composite

The whole frame is rendered per sample (scene, layers, comps, mattes, transitions), then
averaged. Per-pass blur would need its own accumulation per pass and would get
interactions wrong (a layer whose `@input` is a blurred picture is not the same as a
blurred composite). Transition progress and layer opacity follow each sample's time, so
fades and dissolves are sampled too.

### Where it runs

`Renderer::set_motion_blur(true)` turns it on; `load_renderer` (used by `still`,
`strip` and `export`, both the ffmpeg/PNG and the built-in WebM paths) sets it. The
player leaves it off: playback renders once per film frame and never blocks, and N×
the GPU work would only fight the auto scale. A reduced-sample preview in the player is
possible later (it would go through the same `render`, with the auto scale's budget
covering N renders); `shotglass quality` measures the unblurred picture for now.

### Sub-frame uniforms (#174)

The scene header tells a shader which sub-frame it is drawing, so lens depth of field,
soft shadows and antialiasing jitter can share the motion-blur samples (N renders for
blur *and* DoF, not N × M):

- `int iSubframe` (0 … N − 1), `int iSubframeCount` (N), the sample sets
  `vec2 iSubframeLens` and `vec2 iSubframePixel` (#187, below), and
  `#define SG_HAS_SUBFRAME`.
- **`iSubframeJitter` (removed in #193).** #174 shipped one `vec4`: `.xy` the N-point
  Hammersley set, point k·p mod N (p coprime to N near N/φ, so the lens isn't a ramp
  in shutter time), a function of (k, N) only; `.zw` an R2 (Kronecker) sequence in k.
  (Its first version used a 4-D Kronecker sequence for all four; at 64 sub-frames the
  Hammersley set left about 40% less grain on the `dof` film's defocused edges.) #187's
  `iSubframeLens` is the same lattice with a per-frame shift, and `iSubframePixel`
  measured as well as `.zw` on `dof` and much better on sharp edges (#193, below), so
  the samples are named by what they are and the `vec4` went, with no shim (pre-1.0).
  A compile message that mentions it names the replacements (`shader::remap_log`).
- **Everything else follows the sample's time** as above: keyframes, cue-driven values,
  `iTime`, transition progress, so focus or aperture pulls during the shutter just work.
- **Which passes:** everything built on the scene header: shot scenes, layers and comp
  shots, layers and channels (a comp is drawn per sample, so it sees the sample it is
  drawn for). Transitions and blend passes (the transition header) don't get them: they
  mix pictures already drawn for the sample. **Buffers** step once per frame and always
  see `iSubframe = 0`, `iSubframeCount = 1`, samples (0.5, 0.5) (`advance_to` sets the neutral
  values around the step, also a `@picture` drawn for a buffer), so their state can't
  depend on output settings; `fold_key` doesn't involve them.
- **One sample** (`subframes = 1`, the player): `iSubframe = 0`, `iSubframeCount = 1`,
  samples (0.5, 0.5), so a lens shader degrades to a pinhole. Sub-frame 0 of N
  is also centred.
- **A closed shutter keeps the samples:** `shutter = 0` (film or shot) gives `subframes`
  sub-frames at the frame's own time, so depth of field works with a moving camera and
  no motion blur, as in offline renderers where the sample count, the shutter interval
  and the lens are separate settings. Before #174 a closed shutter meant one sample.
  Films that don't read them render exactly as before: the uniforms
  are inactive and the passes are unchanged (same goldens).
- **Reserved names:** `iSubframe`, `iSubframeCount`,
  `iSubframeLens`, `iSubframePixel` (#187) and `SG_HAS_SUBFRAME` are the engine's; a film's `uniforms.*` entry of one of these names
  (or any other scene-header name, `movie::HEADER_UNIFORMS`) is refused at load, and a
  shader declaring one itself no longer compiles. Contract addition in shotglass 0.1.13 (with motion blur).
  Kit code that wants to run on older engines tests `#ifdef SG_HAS_SUBFRAME` and keeps
  its own sample loop otherwise.

### Sample sets (#187)

`iSubframeLens` and `iSubframePixel` (`vec2`, `sampling::subframe_samples`) are seeded
by `sampling::frame_seed(title, n)` and keyed by (k, N): deterministic per frame,
different between frames and between films with different titles (an untitled film
is "Untitled"). The contract is the properties
`sampling::properties` checks (the selftest runs it, unit tests mutate it): values in
[0, 1), centred with one sub-frame, stratified, decorrelated (lens vs pixel and each
vs time, as mean correlations over frames, plus a shift-invariant check that
consecutive sub-frames take far-apart points on each axis), and stable per (film,
frame).

- **Lens:** the N-point Hammersley set, point k·p mod N for sub-frame k (as #174's
  `iSubframeJitter.xy`: a rank-1 lattice with shutter time), with a toroidal shift of
  both coordinates per frame. A toroidal shift keeps the N columns and the lattice; an
  XOR shift of x scrambles the lattice, and on the `dof` film's blurred frames that
  cost 3–7%.
- **Pixel:** a 2-D Sobol set with Burley's hash-based Owen scrambling, its index
  shuffled by a nested uniform scramble under its own seed. Sub-frame k takes shuffled
  index k, so every aligned stretch of 2^j sub-frames is a (0, j, 2)-net on its own.
- **Why not Owen-Sobol for the lens:** it was the first design. Its strengths
  (progressive prefixes, many dimensions) don't help a fixed 2-D count, and on `dof`
  it measured 7–15% more error than Hammersley. RMSE ×255 against a 512-sample
  reference (the linear mean of eight differently seeded 64-sample renders), over 11
  frames at 320×180, at 16 / 32 / 64 sub-frames, all with the same per-pixel shift:
  `iSubframeJitter.xy` 1.16 / 0.73 / 0.46, Owen-Sobol 1.37 / 0.81 / 0.53 (with
  per-pixel Owen or XOR scrambling instead of the shift, about 1.18 / 0.73 / 0.49),
  shifted Hammersley `iSubframeLens` 1.16 / 0.73 / 0.46. With a pixel jitter as well,
  `iSubframePixel` measured 1.41 / 0.94 / 0.68 against `iSubframeJitter.zw`'s (R2,
  which forms one lattice with the lens and time) 1.37 / 0.92 / 0.63, and a randomly
  permuted Hammersley pixel set 1.39 / 0.95 / 0.67.
- **R2 vs Owen-Sobol for the pixel set, re-measured (#193)** before `iSubframeJitter`
  went: the same method (RMSE ×255 against the linear-light mean of eight
  differently titled 64-sub-frame renders, 11 frames at 320×180, each figure the mean
  over four more titles), with box AA (`floor(fragCoord) + pixel`) on `dof` (lens +
  pixel) and on a film of hard edges (a spinning star, a moving checker, thin moving
  lines; pixel + shutter time). At 16 / 32 / 64 sub-frames: `dof` R2 1.30 / 0.83 /
  0.60, Owen-Sobol 1.28 / 0.86 / 0.60; hard edges R2 3.65 / 1.33 / 0.75, Owen-Sobol
  1.49 / 0.93 / 0.67. A tie on `dof`, and R2 is much worse on sharp edges (the same
  points in every pixel, and a lattice with time that lines up with moving edges), so
  the pixel set stays Owen-Sobol, independent of the lens.
- **Pixel reconstruction** is the shader's job: the engine never offsets a sub-frame
  in screen space, and every sub-frame has the same weight in the accumulation (or
  the shutter curve's weight, #186). A shader box-filters with
  `fragCoord + iSubframePixel - 0.5`, or warps the point through a filter's inverse
  CDF.
- Engine shutter times stay evenly spaced. A stratified-jitter option for them
  (`jitter = "stratified"`) is a follow-up on #187, now that #186 has rewritten the
  sample planning.

## Invariant passes (#185)

With `subframes = N` every pass would draw N times. A film layer whose scene can't
change within the frame is drawn at the first sample and reused by the rest: its
linked program reads no clock (`iTime`, `iMovieTime`, `iShotTime`, `iShotProgress`,
`iSubframe`, `iSubframeLens`, `iSubframePixel`, `iDate`,
`iChannelTime`, `iMouse`; the driver drops
unused uniforms), none of its animated uniforms, and no other pass (`@input`,
`@picture`, a layer, a comp, a buffer). Cue defines and textures are in the program
and texture keys the reuse is matched on. Its opacity is still applied per sample by
the composite. The decision depends on the film, the frame and the program, never on
timing, and the cache lives for one frame, so frames are the same with it off
(`Renderer::set_blur_cache(false)`). Not yet: shots, comps held over the window, and
layers inside comps.

## Tests

- Selftest "sub-frame uniforms…": a blurred frame is the mean of what each sub-frame
  wrote (k, N, its `iSubframeLens` / `iSubframePixel`), and a layer's too; identical run to run; the same
  with `shutter = 0`; neutral without blur; a buffer sees one sample. Golden
  `tests/films/dof`: a thin lens on `iSubframeLens` with a moving camera, blurred and
  with a closed shutter.
- Selftest "sub-frame sample sets…" (#187): `sampling::properties`, and a blurred frame
  is the mean of each sub-frame's `iSubframeLens` / `iSubframePixel` for its film and
  frame, the same run to run, different the next frame, (0.5, 0.5) without blur.
- Unit tests: parsing, validation, `subframes = 1` → the old path, per-shot counts, `blur_times` (trailing,
  hard cuts, transitions, loop seam); `blur_samples` (#186): offsets (centred default,
  trailing, leading, per shot and over a transition), curves (box, triangle, keys,
  normalised, per shot, mixed over a transition) and windows resampled at cuts (before
  and after a cut between frames, the film's start and end, weights kept).
- Selftest "motion blur averages the whole frame over the shutter": a blurred frame
  equals the weighted mean of the frames rendered at `blur_samples(n)` with frame n's
  iFrame (within 1/255), and differs from the sharp frame, for the default centred box
  shutter and a leading weighted one (#186); the first frame after a cut has no sample
  before it; blur off renders a blur film exactly as without the field; a counter buffer
  reads frame n's state in every sample; a still between frames is the mean over a
  shutter ending at its own time; in a loop film whose frame 0 reaches back over the
  seam, a comp's buffer state is frame 0's in every sample; a shot with `shutter = 0`
  (N samples at one time) is exactly the unblurred frame while the film without the override blurs. Unit tests
  pin the per-shot shutter, its interpolation over a transition and its validation. Mutation-checked (wrong weight, per-sample
  frame number, every sample at the frame time, no cut clamp, unwrapped comp offset,
  shutter ending at the frame time for a mid-frame still, the shot override ignored:
  each fails).
- Golden `tests/films/motion-blur`: a spinning bar, a dissolve into sliding dots, a
  hard cut into a shot with a 45° shutter, a ball layer. Films without blur take exactly the old path, so existing
  goldens don't move.
