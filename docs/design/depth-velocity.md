# Design: depth and velocity outputs (#177)

Status: **v1 implemented** (#177; v2, layers that write depth, is not). User docs:
[../depth-velocity.md](../depth-velocity.md). Where the code forced a change, the
section says so under "Implementation notes" at the end. Part of the motion blur and depth of field epic (#183). Builds
on layers ([layers-compositing.md](layers-compositing.md)), motion blur
([motion-blur.md](motion-blur.md)) and linear HDR ([hdr.md](hdr.md)). The renderer
work waits for #204 (explicit sample/reference clocks), which reshapes the same
planning and draw code.

## Why

Sub-frames (#170, #174) give exact motion blur and depth of field, but at N times the
scene. Real-time engines render once and blur afterwards from per-pixel **velocity**
(motion blur, e.g. a tile-max reconstruction filter) and **depth** (a per-pixel circle
of confusion, near and far fields gathered separately). shotglass scenes write only
colour, and the engine knows nothing about cameras or geometry, so neither effect can
be built today.

Depth also helps with more than blur. Once it's a channel, any layer can do fog and
atmosphere, depth-based grading, edge detection, or place a title behind geometry.

## Scope: contract only

The engine adds two optional **outputs** from the scene pass and two **channel
sources** that read them. Every effect that uses them (post DoF, post motion blur,
fog) is kit GLSL running as an ordinary layer pass. There are no built-in looks
(CLAUDE.md, "the engine provides a contract, not looks").

## Writing the outputs

The scene header always defines two macros:

```glsl
SG_DEPTH(d);      // view distance at this pixel, in scene units (stored as 1/d)
SG_VELOCITY(v);   // screen-space motion, see "Units"
```

When nothing in the film reads an output, its macro expands to nothing, so a scene
can call them unconditionally and old films compile as before. When something reads
it, the header also defines `SG_HAS_DEPTH` / `SG_HAS_VELOCITY` and declares a global
that the macro assigns. The scene footer initialises the globals to their defaults
before `mainImage` and writes them to extra colour attachments (`layout(location =
1)`, `= 2`) after it.

**Why macros rather than an extended entry point:** `mainImage` stays the only entry
point, Shadertoy-style scenes keep working, and a scene that doesn't know about the
outputs still compiles and contributes the defaults. **Why the reader decides rather
than a `movie.toml` flag:** there's nothing to keep in sync. Adding a fog layer that
reads `@depth` is all it takes.

"Something reads it" is decided at `Movie::load` from the channel specs (layers,
buffers, comps' own layers and buffers), as `reads_stack` already is for `@input`. It
is per sequence: a comp's scenes write depth only if something in the comp, or a
comp shot's user, reads it.

## Units and defaults

| output | meaning | format | default (not written, or nothing drawn) |
|---|---|---|---|
| depth | **inverse** distance from the camera along the view ray, `1/d` in the scene's own units (`SG_DEPTH(t)` stores `1/t`) | R32F | 0 (infinitely far) |
| velocity | where this pixel's surface was one **frame interval** ago, as an offset in units of picture height (`Δ(fragCoord) / iResolution.y`), current minus previous | RG16F | (0, 0) |

- **Depth is stored as inverse view distance, not NDC.** Scenes write the plain
  distance they already have (a raymarcher's `t`), and the macro stores `1/t`
  (`d ≤ 0` stores 0, a miss). Readers get the distance back with `1.0/z`, which is
  infinity for a miss, or use `z` directly. This is Nuke's convention (its renderer's
  depth is 1/z, background 0). Why inverse:
  - **A miss is just 0.** There's no magic "far" constant and no infinity in the
    texture. `exp(-k / z)` fog and circle-of-confusion formulas
    (`|1/focus − 1/d|`, which is linear in `1/d`) take it directly.
  - **Precision goes where focus needs it.** Floats are densest near 0 and 1/d is
    large for near things, so a close-up focus pull keeps fine steps, while the far
    background, where a blur filter can't tell 900 from 1000 anyway, gets coarse ones.
  - **The circle of confusion is linear in 1/d,** so a post DoF that interpolates
    between texels (for its own downsampled near and far fields) is interpolating the
    quantity that matters.
  - The engine never interprets it, so a 2D scene may write any monotone "distance".
    R32F rather than half floats: 11 bits of mantissa isn't enough for a focus pull.
- **Velocity is per frame interval, in picture heights.** That makes it independent
  of the render scale (#176's auto scale and layer scales), the output size and the
  shutter. The post blur multiplies by the shutter angle itself, so `shutter` and
  `shutter_curve` keep a single meaning. Kit cameras compute it analytically by
  projecting the hit point with the camera at `iTime - iTimeDelta`.
- Defaults are what a post pass must treat as "no information": infinitely far and
  still. A miss (sky) can call `SG_DEPTH(0.0)` or not call it at all.
- **Velocity: current minus previous.** That's what Unreal's and Unity's velocity
  buffers store and what reconstruction-filter blurs expect. Upscalers (DLSS,
  FSR 2) want the opposite sign but take a scale factor for exactly this, so a kit
  pass feeding one flips it. Offline tools (Nuke, Fusion) often carry both forward
  and backward vectors; one is enough for a centred shutter, and a backward channel
  can be added later if a kit effect needs it. Picture heights rather than pixels
  (offline tools) or UV/NDC (game engines) because the render scale changes from
  frame to frame (#176) and layers have their own scales.

## Reading them: `@depth` and `@velocity`

New channel sources, classified in `ChannelSource::of` like `@input`/`@picture`:

**Carried everywhere they're produced.** Like Nuke and Fusion, which carry depth
and vector channels through everything, precomps included, because channels are
data on the image (After Effects mostly loses them at a precomp boundary). Every
place a scene is drawn can have the outputs, under the one rule: attached only
when something reads them.

- **Layers** read the stack's outputs. In v1 layers don't write them, so the
  stack's outputs are the **picture track's** (the scene, or the transition rule
  below) all the way up. Passing them through costs nothing: no layer pass touches
  them, and every layer's `@depth` binds the picture's target. A particle layer can
  still occlude itself behind the scene and fade softly where it meets surfaces
  ("soft particles") by **reading** `@depth`. That's most of what particles need.
  Writing depth from a layer is v2 (below).
- **Buffers** read them like `@picture`: drawn at the buffer's size, scale 1, in the
  same pass as their `@picture` (a single MRT draw). A buffer with `after = <layer>`
  reads the stack's outputs up to its anchor, the same as its `@input`.
- **Comps:** a comp shot passes its comp's outputs through, so a film-level DoF
  layer works on a comp shot. A comp used as a channel or a layer exposes them as
  `@<comp>.depth` / `@<comp>.velocity` (the comp instance's own attachments, drawn
  only when a reader names them). A matte from a comp is unaffected.
- **Footage, text and images** have none. A shot whose scene is footage contributes
  the defaults.
- When nothing writes the output this frame (an inactive source, a scene that never
  calls the macro), the channel reads the defaults. With inverse depth those are
  zeros, the same as the black every other unbound pass reads, so no special case
  is needed (one more reason for 1/d: linear depth 0 would mean "at the camera").

Sampling: `@depth` must be read with `texelFetch` or `NEAREST` filtering. Linear
filtering across a silhouette invents depths that don't exist. The engine binds
both with a `NEAREST` sampler, mipmaps off, whatever the channel's `filter` says, and
`check` warns about a `filter` setting on them.

## v2 (opt-in): layers that write depth

For layers whose content should be blurred at its own distance by a later post DoF:
solid-ish particles (sparks, dust specks), a 3D title. A layer opts in by calling
`SG_DEPTH` / `SG_VELOCITY` with `writes = ["depth", "velocity"]` on the
`[[layer]]` (explicit, since merging costs a pass and changes what layers above
read). The merge, in a small engine pass after the layer's composite:

- where the layer's alpha × opacity ≥ 0.5 **and** its depth is nearer
  (`z_layer > z_below` with inverse depth), the layer's depth and velocity replace
  the stack's;
- elsewhere the stack's stay.

That's a z-test with an alpha threshold. It's exact for opaque content and gives
hard edges on soft content (a 40% smoke puff has no single depth). This is a
known limit, the same one real-time engines accept: Unreal's and Unity HDRP's
translucent materials write no depth or velocity unless switched on, and Unreal
can draw translucency "after DOF". Here that means ordering: soft particles go
above the DoF layer (sharp) or stay in the scene (blurred with it). Real layered
depth is Nuke's deep compositing (several samples per pixel), which this design
does not attempt.

Nothing in v1 blocks v2: the stack's outputs gain a ping-pong target pair only in
films with a writing layer, and films without one keep v1's zero-cost path.

## Transitions

A transition's colour is the transition pass's output, but depth and velocity can't
be blended (half-way between near and far is a surface that isn't there). Rule: the
outputs come from the **outgoing** shot until the transition's progress reaches 0.5,
then from the **incoming** one. It's a pure function of the frame, so playback,
`still` and export agree. A frozen outgoing shot (`freeze = true`) contributes the
outputs of its frozen frame, with velocity forced to zero (it isn't moving).

Later option, not v1: a `aux = "from" | "to" | "switch"` field on the transition,
or transition passes that also write the outputs (an iris could pick per pixel).

## Motion blur and sub-frames

They combine: a few sub-frames for overlap, then a post blur to smooth the rest.
With sub-frames on, colour is the weighted mean of the samples, but the outputs are
not averaged (a mean depth is wrong for the same reason a blended one is). The
outputs come from the **sample nearest the frame time**, earliest on a tie. That's a
pure function of `Movie::blur_samples(n)`, so it's deterministic, and it's the
sample a post filter expects. The player's sub-frame cap (#176) can change which
sample that is in the preview. Export never sets a cap, so preview-only, like the
rest of #176.

#204's explicit clocks matter here: the sample is chosen by its **sample time**, and
the velocity a scene writes is about the **reference** frame interval.

## Linear HDR

Independent. The outputs are data, not light, so `working = "linear-hdr"` doesn't
convert them, and the output transform never sees them.

## Targets and cost

- Only sequences whose outputs are read get the extra attachments: one R32F and/or
  one RG16F texture beside the scene target, at the same size and render scale. That
  is 4 + 4 bytes per pixel, about 16 MB at 1080p. Comp instances and buffers'
  `@picture` scratch get them under the same rule.
- They are allocated and freed through `gfx::Tracked` with the rest of the scratch
  set. The selftest "GL objects" cycle covers a film that turns `@depth` on and off.
- Transitions draw no outputs, so the extra cost is in the scene pass's MRT writes.
- Films where nothing reads `@depth`/`@velocity` take **exactly the old path**: no
  attachments, same programs apart from the macro lines, same passes, same goldens.

## Web (GLSL ES 3.00)

MRT and `layout(location = N)` are core in ES 3.00, so `check --web` passes. Rendering
into R32F/RG16F needs `EXT_color_buffer_float` in WebGL 2. It's widely supported but
the web player (#2) must check for it, and refuse films whose outputs are read
without it, the same way `glsl = "430"` is refused on a driver that can't.

## Kit side (shotglass-kit, separate work)

- A camera helper that writes `SG_DEPTH` and `SG_VELOCITY` from the ray and the
  previous-frame projection.
- Post passes as layers: `fog` (depth), `dof` (circle of confusion from depth with
  focus distance, aperture and focal length keyframable; near and far fields), and
  `motion-blur` (tile-max reconstruction scaled by `shutter`).
- Examples and `*.test.glsl` tests for each.

## Tests (engine)

- Selftest "depth/velocity: …": a fixture scene writing known depth and velocity;
  a layer and a buffer reading `@depth`/`@velocity` get them exactly (R32F
  round-trip, RG16F within half-float precision); an unwritten output and an
  inactive source read the defaults; a transition switches at 0.5; a frozen
  outgoing shot reads zero velocity; with sub-frames the outputs equal the nearest
  sample's; a comp shot passes them through and a comp channel or layer exposes
  them as `@<comp>.depth`; render scale doesn't change velocity's
  value.
- The "old path" check: a film without readers draws the same number of passes and
  allocates the same targets as before (the GL objects ledger), and the goldens are
  untouched.
- `check --web` on a fixture that writes and reads both.
- A golden: a small raymarched film with a depth-fog layer (film-local GLSL, no
  kit), avoiding magnified trig.

## Decisions and open questions

Settled, with what other tools do (from memory; check the details before quoting
them in user docs):

1. **Velocity sign: current minus previous.** Unreal and Unity store it this way;
   DLSS and FSR 2 want the reverse but take a scale factor; Nuke and Fusion often
   keep forward and backward vectors.
2. **A miss: inverse depth, 0 = infinitely far.** Nuke's renderer stores 1/z with
   0 for the background. Blender writes a huge finite value (about 1e10) for the
   background instead, and real-time depth buffers are non-linear (cleared to 1, or
   0 with reversed-Z). Inverse depth avoids both a magic constant and an infinity.

3. **Carried everywhere** they're produced, as in Nuke and Fusion: comp shots pass
   them through, comps as channels or layers expose `@<comp>.depth`/`.velocity`.
4. **Layers read depth in v1, write it in v2 (opt-in)** with an alpha-threshold
   z-test merge. Reading covers occlusion and soft particles; writing only matters
   for a post DoF blurring layer content at its own distance.

5. **The v2 alpha threshold is fixed at 0.5,** not a setting. It puts the depth edge
   on the visible silhouette (half coverage), as alpha-tested cutouts usually do.
   `> 0` would give faint fringes the layer's near depth, so a post DoF smears a
   halo of background around each particle. `≥ 1` would leave the antialiased rim
   at the background's depth (a sharp outline around a blurred spark) and never
   fire at all for soft particles that don't reach full alpha.

No open questions remain for v1.

## Implementation notes (v1)

What the code does where it differs from, or adds to, the design above:

- **The picture track's outputs get their own target and one copy pass.** The design
  said passing the outputs to layers costs nothing, binding "the picture's target".
  But the scene is drawn into a scratch target at the render scale (only its corner
  is used) and two transition sides, so there's no single texture layers can read
  with `fragCoord / iResolution`. The scene draws its outputs beside its colour
  (scratch targets `a`, `b`, `freeze`); an engine pass (the *output copy*, nearest
  texels) then copies the chosen side's into a full-size pair beside the picture
  track, which every layer and buffer binds. That's one extra pass per sequence draw
  while outputs are read, plus one per comp instance whose outputs are read (several
  instances of a comp share its scratch targets). The colour copy is unchanged, so
  colour is bit-identical to a film without readers. A sequence whose outputs are
  read always keeps its picture track in its picture target (even without layers).
- **Both attachments come together.** When either output is read, both textures are
  allocated (one framebuffer layout and one copy program); `SG_HAS_*` and the active
  macro still follow what is read, and the other output keeps its default.
- **Sub-frames: the nearest sample is drawn first.** Every sample's layers must read
  the nearest sample's outputs, so with outputs read that sample renders first and its
  outputs are copied aside for the rest. Accumulation order changes with it (float
  sums differ in the last bits) only in films that read outputs.
- **`@<comp>.depth` is a channel.** It reads a comp instance at the reader's time, as
  `@<comp>` does; a comp shown as a layer isn't exposed separately (a channel naming
  the same comp at the same time shares its instance).
- The scene header's colour output now has `layout(location = 0)` in every program
  (GLSL ES needs explicit locations once there are several outputs); harmless for the
  old path, whose output is the same.
