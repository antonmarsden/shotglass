# Depth and velocity

A scene can write two extra outputs besides its colour: **depth** (how far away each
pixel's surface is) and **velocity** (how it moved since the last frame). Layers and
buffers read them as channels, so fog, depth-based grading, soft particles, post depth
of field and post motion blur can all be built as ordinary [layer](layers.md) passes.
The engine only carries the data; the looks (fog, DoF, blur) are GLSL, for example in
shotglass-kit.

## Writing them

Two macros are always defined in a scene:

```glsl
SG_DEPTH(t);      // view distance of this pixel's surface, in scene units
SG_VELOCITY(v);   // screen-space motion: current position minus previous, in picture heights
```

A raymarcher calls them where it hits something:

```glsl
if (hit) {
  vec3 p = ro + rd * t;
  SG_DEPTH(t);
  // where p was one frame ago: project it with the camera at iTime - iTimeDelta
  SG_VELOCITY(project(p, camNow) - project(p, camPrev));
}
```

When nothing in the film reads an output, its macro expands to nothing, so a scene can
call them unconditionally at no cost, and scenes that never call them work as before.
When something reads them, `SG_HAS_DEPTH` / `SG_HAS_VELOCITY` are defined too.

| output | stored | default (not written) |
|---|---|---|
| depth | **inverse** distance, `1/t` (32-bit float); `t <= 0` stores 0 | 0: infinitely far |
| velocity | current minus previous position, in units of picture height, per frame interval (16-bit float × 2) | (0, 0): still |

- **Depth is stored inverted** (Nuke's convention): a miss (sky) is simply 0, with no
  magic "far" value. Get the distance back with `1.0 / z` (infinity for a miss), or use
  `z` directly: fog as `exp(-density / z)` and a circle of confusion as
  `abs(1.0 / focus - z)` both take it as it is.
- **Velocity is in picture heights per frame interval** (`Δ(fragCoord) / iResolution.y`),
  so it doesn't depend on the render scale, the output size or the shutter. A post blur
  multiplies it by the shutter itself.
- The engine never interprets the values: a 2D scene may write any increasing
  "distance".

## Reading them

| channel | where | reads |
|---|---|---|
| `"@depth"`, `"@velocity"` | a layer's or buffer's `channels` | the picture track's outputs |
| `"@<comp>.depth"`, `"@<comp>.velocity"` | any `channels` | that comp's outputs, at the reader's `iTime` (like `"@<comp>"`) |

```toml
[[layer]]
id = "fog"
scene = "fx/fog.glsl"
channels = ["@input", "@depth"]
```

```glsl
void mainImage(out vec4 fragColor, in vec2 fragCoord) {
  vec2 uv = fragCoord / iResolution.xy;
  vec3 base = texture(iChannel0, uv).rgb;
  float z = texture(iChannel1, uv).r;          // 1 / distance, 0 = sky
  float fog = z > 0.0 ? 1.0 - exp(-0.1 / z) : 1.0;
  fragColor = vec4(mix(base, vec3(0.8, 0.85, 0.9), fog), 1.0);
}
```

- Depth is in `.r`, velocity in `.rg`. They're always read with **nearest** texels,
  clamped: interpolating across a silhouette would invent depths that aren't there. A
  `filter` given for them is ignored (`check` warns). `texelFetch` works too.
- **Layers** read the picture track's outputs; in this version layers don't write them,
  so every layer sees the scene's (or the transition's, below).
- **Buffers** read them at the buffer's size, scale 1, like `@picture`.
- **Comps:** a comp shot passes its comp's outputs through, so a film-level fog layer
  works on a comp shot.
- Footage, images and text have no outputs: a shot showing them reads the defaults.
- At a **transition**, depth and velocity can't be blended: they're the outgoing shot's
  until half way (progress 0.5), then the incoming shot's. A frozen outgoing shot
  (`freeze = true`) keeps its depth with zero velocity.
- With **sub-frames** ([motion blur](motion-blur.md)), the outputs come from the sample
  nearest the frame's time (the earliest on a tie), never an average, and every
  sample's layers read those. The player's sub-frame preview can change which sample
  that is; export never does.
- They're data, not light: `working = "linear-hdr"` doesn't convert them.

## Cost

Only sequences (the film, each comp) whose outputs something reads get them: two extra
textures beside the scene target (8 bytes a pixel, about 16 MB at 1080p) and one small
copy pass per frame. Films where nothing reads `@depth` or `@velocity` render exactly as
before.

On the web (GLSL ES 3.00) the outputs need `EXT_color_buffer_float`; the web player will
refuse a film that reads them without it.

Design notes: [design/depth-velocity.md](design/depth-velocity.md).
