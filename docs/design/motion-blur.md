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

Film level: `shutter` in [0, 360] (0 since #174: sub-frames for the lens only), `subframes` 1..=64 (default 1), shutter default 0; one sub-frame everywhere
resolves to no blur, so such a film takes exactly the old path. Comp files can't set
it: comps are sampled with the film. Engine contract 0.1.13.

### Sample times: a trailing shutter

`Movie::blur_offsets(n)`, a pure function of (film, n), gives the offsets from the
time rendered; `blur_times(n)` adds them to `frame_time(n)`:

    t_k = frame_time(n) − (1 − (k + ½)/N) · shutter/360 · frame,   k = 0..N−1

so the interval is `[frame_time(n) − shutter/360 · frame, frame_time(n)]`, cut into N
equal slices with a sample in the middle of each. At first the samples sat at each
slice's end (the last at the frame's own time), which put the mean sample time half a
slice (shutter/2N) after the interval's middle: the blur trailed the motion by that
much more than the shutter does. Midpoints make the samples an unbiased box filter
over the interval at any N; at low N the streak is still N discrete copies (a
per-frame jitter would trade them for flicker, and the times must stay a function of
(film, n)).

The brief suggested a shutter **centred** on `frame_time(n)`. Trailing is chosen
instead (input from the owner's planning session):

- Feedback buffer state exists only up to frame n. A centred shutter reaches into
  (n, n+1], where the fold hasn't stepped; stepping ahead would break the fold's
  causality (sliced catch-up, checkpoints, the cursor only ever moving to n). Any later
  interpolation of buffer state between n−1 and n (below) needs states on both sides
  of each sample, which only a trailing shutter has.
- Mixing a centred scene with trailing buffers would put blurred scene and buffer
  elements out of step.
- It matches a film camera: the streak ends at the object's current position.

The cost: moving objects appear about half a shutter later than a centred shutter
would show them. No sample is at the sharp frame's own time: the latest is half a
slice before it, so a blurred frame is the trail leading up to the sharp frame rather
than "the sharp frame plus its trail". A `still` at a time between frames keeps that
time as the shutter's end (as an unblurred still keeps it for iTime); the clamp
distances are still frame n's.

Edges: the interval never reaches back over a hard cut into the shot on screen (a
shot with no `transition_in`), or before 0: those samples are clamped to the shot's
start, so the first frame after a cut is sharp, never a mix of two shots that are
never on screen together. Over a transition the motion is continuous, so it isn't
clamped. Loop films wrap the time as usual (in f64): frame 0 reaches back over the
seam into the end of the period, since a loop is designed to be seamless.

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

- `int iSubframe` (0 … N − 1), `int iSubframeCount` (N), `vec4 iSubframeJitter`
  (each component in [0, 1)), and `#define SG_HAS_SUBFRAME`.
- **Jitter:** a function of (k, N) only (`gfx::subframe_jitter`): the same values every
  frame and every run, so no frame-to-frame flicker.
  - `.xy` is a stratified 2-D set for the frame's N sub-frames: the Hammersley set,
    point i = ((i + ½)/N, radical inverse of i in base 2 + ½/N). Each of N columns gets
    exactly one point, and each of N rows does too when N is a power of two. A lens
    or area light sampled with them has no gaps or clumps, so edges converge faster
    than with a sequence that doesn't know N. (The first version used a 4-D Kronecker
    sequence for all four; at 64 sub-frames the Hammersley set leaves about 40% less
    grain on the `dof` film's defocused edges.)
  - Sub-frame k takes point `(k · p) mod N`, with p coprime to N and near N/φ, so the
    lens position isn't a ramp in k. Sample times are an even ramp in k
    (`blur_offsets`), and a ramp in both would sweep the lens across the aperture as
    the shutter runs, so moving and defocused edges would line up into patterns.
  - `.zw` is a 2-D Kronecker (R2) sequence in k, started at 0.5, for anything else per
    sample (soft shadows, AA).
  - With one sub-frame all four are 0.5. All four belong to the shader; the engine uses
    none of them.
  - **Only the properties are contract:** values in [0, 1), deterministic per (k, N),
    stratified `.xy`, 0.5 with one sub-frame. The exact values (Hammersley, R2) are not,
    so a better sequence (e.g. Owen-scrambled Sobol) is a minor change, with re-blessed
    goldens for films that read it. Per-pixel scrambling, the bigger remaining gain,
    belongs in the kit and needs only `iSubframe` and `iSubframeCount`.
  - Shaders should still decorrelate per pixel when using it for a lens (see the user
    page): the set is the same for every pixel of a frame.
- **Everything else follows the sample's time** as above: keyframes, cue-driven values,
  `iTime`, transition progress, so focus or aperture pulls during the shutter just work.
- **Which passes:** everything built on the scene header: shot scenes, layers and comp
  shots, layers and channels (a comp is drawn per sample, so it sees the sample it is
  drawn for). Transitions and blend passes (the transition header) don't get them: they
  mix pictures already drawn for the sample. **Buffers** step once per frame and always
  see `iSubframe = 0`, `iSubframeCount = 1`, jitter 0.5 (`advance_to` sets the neutral
  values around the step, also a `@picture` drawn for a buffer), so their state can't
  depend on output settings; `fold_key` doesn't involve them.
- **One sample** (`subframes = 1`, the player): `iSubframe = 0`, `iSubframeCount = 1`,
  jitter (0.5, 0.5, 0.5, 0.5), so a lens shader degrades to a pinhole. Sub-frame 0 of N
  is also centred.
- **A closed shutter keeps the samples:** `shutter = 0` (film or shot) gives `subframes`
  sub-frames at the frame's own time, so depth of field works with a moving camera and
  no motion blur, as in offline renderers where the sample count, the shutter interval
  and the lens are separate settings. Before #174 a closed shutter meant one sample.
  Films that don't read them render exactly as before: the uniforms
  are inactive and the passes are unchanged (same goldens).
- **Reserved names:** `iSubframe`, `iSubframeCount`, `iSubframeJitter` and
  `SG_HAS_SUBFRAME` are the engine's; a film's `uniforms.*` entry of one of these names
  (or any other scene-header name, `movie::HEADER_UNIFORMS`) is refused at load, and a
  shader declaring one itself no longer compiles. Contract addition in shotglass 0.1.13 (with motion blur).
  Kit code that wants to run on older engines tests `#ifdef SG_HAS_SUBFRAME` and keeps
  its own sample loop otherwise.

## Invariant passes (#185)

With `subframes = N` every pass would draw N times. A film layer whose scene can't
change within the frame is drawn at the first sample and reused by the rest: its
linked program reads no clock (`iTime`, `iMovieTime`, `iShotTime`, `iShotProgress`,
`iSubframe`, `iSubframeJitter`, `iDate`, `iChannelTime`, `iMouse`; the driver drops
unused uniforms), none of its animated uniforms, and no other pass (`@input`,
`@picture`, a layer, a comp, a buffer). Cue defines and textures are in the program
and texture keys the reuse is matched on. Its opacity is still applied per sample by
the composite. The decision depends on the film, the frame and the program, never on
timing, and the cache lives for one frame, so frames are the same with it off
(`Renderer::set_blur_cache(false)`). Not yet: shots, comps held over the window, and
layers inside comps.

## Tests

- Selftest "sub-frame uniforms…": a blurred frame is the mean of what each sub-frame
  wrote (k, N, `subframe_jitter(k)`), and a layer's too; identical run to run; the same
  with `shutter = 0`; neutral without blur; a buffer sees one sample. Golden
  `tests/films/dof`: a thin lens with a moving camera, blurred and with a closed shutter.
- Unit tests: parsing, validation, `subframes = 1` → the old path, per-shot counts, `blur_times` (trailing,
  hard cuts, transitions, loop seam).
- Selftest "motion blur averages the whole frame over the shutter": a blurred frame
  equals the mean of the frames rendered at `blur_times(n)` with frame n's iFrame
  (within 1/255), and differs from the sharp frame; the first frame after a cut is
  sharp; blur off renders a blur film exactly as without the field; a counter buffer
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
