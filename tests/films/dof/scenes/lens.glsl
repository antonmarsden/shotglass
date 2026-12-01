// A thin lens on the engine's sub-frames (#174, #187): each sub-frame takes its aperture
// position from iSubframeLens, so the frame's average is depth of field. With
// one sample (the player, or an engine without sub-frames) it is a pinhole.
// Everything is analytic (ray-sphere, ray-plane) with soft edges: no marching, no
// big trig arguments, so llvmpipe and the Apple Software Renderer agree.

const float APERTURE = 0.08;  // lens radius, scene units

// Spheres: centre.xyz, radius.
const vec4 S0 = vec4(-0.9, 0.35, 2.2, 0.35);
const vec4 S1 = vec4(0.1, 0.45, 4.0, 0.45);
const vec4 S2 = vec4(1.4, 0.6, 7.5, 0.6);

float hitSphere(vec3 ro, vec3 rd, vec4 s) {
  vec3 oc = ro - s.xyz;
  float b = dot(oc, rd);
  float c = dot(oc, oc) - s.w * s.w;
  float h = b * b - c;
  return h < 0.0 ? -1.0 : -b - sqrt(h);
}

vec3 shade(vec3 ro, vec3 rd) {
  vec3 sky = mix(vec3(0.75, 0.8, 0.9), vec3(0.3, 0.4, 0.6), clamp(rd.y * 2.0, 0.0, 1.0));
  float t = 1e9;
  vec3 col = sky;
  vec3 n = vec3(0.0);
  vec3 alb = vec3(0.0);
  // Floor at y = 0: a soft grid that shows focus at every depth.
  if (rd.y < 0.0) {
    float tp = -ro.y / rd.y;
    if (tp < t) {
      t = tp;
      vec2 q = (ro + rd * tp).xz * 2.0;
      vec2 g = abs(fract(q) - 0.5);
      // Lines fade with distance, before they get thinner than a pixel and alias.
      float line = clamp((0.06 - min(g.x, g.y)) * 12.0, 0.0, 1.0) * clamp(1.5 - tp / 5.0, 0.0, 1.0);
      alb = mix(vec3(0.55, 0.5, 0.42), vec3(0.12, 0.1, 0.08), line);
      n = vec3(0.0, 1.0, 0.0);
    }
  }
  vec3 tints[3] = vec3[3](vec3(0.9, 0.25, 0.2), vec3(0.25, 0.8, 0.3), vec3(0.25, 0.4, 0.95));
  vec4 sph[3] = vec4[3](S0, S1, S2);
  for (int i = 0; i < 3; i++) {
    float ts = hitSphere(ro, rd, sph[i]);
    if (ts > 0.0 && ts < t) {
      t = ts;
      n = normalize(ro + rd * ts - sph[i].xyz);
      // Stripes so the blur reads on the spheres too.
      float stripe = clamp((abs(fract(n.y * 3.0) - 0.5) - 0.2) * 8.0, 0.0, 1.0);
      alb = tints[i] * mix(0.55, 1.0, stripe);
    }
  }
  if (t > 1e8) return sky;
  vec3 l = normalize(vec3(-0.5, 0.8, -0.4));
  float dif = max(dot(n, l), 0.0);
  col = alb * (0.3 + 0.8 * dif);
  // Fade to the sky in the distance.
  return mix(col, sky, clamp((t - 6.0) / 14.0, 0.0, 1.0));
}

// Two values in [0, 1) per pixel from integer maths (PCG-style; no sin hash, so every
// renderer agrees).
vec2 pixelHash(uvec2 q) {
  uint v = q.x * 1973u + q.y * 9277u + 26699u;
  v = v * 747796405u + 2891336453u;
  uint w = ((v >> ((v >> 28u) + 4u)) ^ v) * 277803737u;
  w = (w >> 22u) ^ w;
  uint w2 = w * 747796405u + 2891336453u;
  w2 = ((w2 >> ((w2 >> 28u) + 4u)) ^ w2) * 277803737u;
  w2 = (w2 >> 22u) ^ w2;
  return vec2(float(w >> 8u), float(w2 >> 8u)) / 16777216.0;
}

// [0, 1)^2 → the unit disc, area-preserving and low-distortion (Shirley–Chiu): evenly
// spread points stay evenly spread, so bokeh is round and smooth. (0.5, 0.5) → centre.
vec2 concentricDisc(vec2 u) {
  vec2 a = u * 2.0 - 1.0;
  if (a.x == 0.0 && a.y == 0.0) return vec2(0.0);
  const float QUARTER_PI = 0.78539816;
  float r, phi;
  if (abs(a.x) > abs(a.y)) {
    r = a.x;
    phi = QUARTER_PI * (a.y / a.x);
  } else {
    r = a.y;
    phi = 2.0 * QUARTER_PI - QUARTER_PI * (a.x / a.y);
  }
  return r * vec2(cos(phi), sin(phi));
}

void mainImage(out vec4 fragColor, in vec2 fragCoord) {
  vec2 p = (fragCoord - 0.5 * iResolution.xy) / iResolution.y;
  // Camera trucks sideways (motion blur across the shutter) and looks slightly down.
  float s = clamp(iTime / 2.0, 0.0, 1.0);
  vec3 ro = vec3(-1.2 + 2.4 * s, 0.75, -0.5);
  vec3 fw = normalize(vec3(0.0, -0.12, 1.0));
  vec3 rt = normalize(cross(vec3(0.0, 1.0, 0.0), fw));
  vec3 up = cross(fw, rt);
  vec3 rd = normalize(fw * 1.4 + rt * p.x + up * p.y);
  // Focus pulls from the near sphere to the far one (distance along the view axis).
  float focus = mix(2.6, 8.0, smoothstep(0.2, 1.8, iTime));
  vec2 lens = vec2(0.0);
#ifdef SG_HAS_SUBFRAME
  if (iSubframeCount > 1) {
    // Every pixel would otherwise look through the same N lens points, and out-of-focus
    // edges would show as N overlaid copies. Shift this pixel's points by a per-pixel
    // hash (a Cranley-Patterson rotation): each pixel still gets an evenly spread set,
    // but neighbours get different ones, so the copies become fine grain.
    vec2 j = fract(iSubframeLens + pixelHash(uvec2(fragCoord)));
    lens = concentricDisc(j) * APERTURE;
  }
  // One sample (iSubframeLens = 0.5): the lens centre, a pinhole.
#endif
  vec3 focal = ro + rd * (focus / dot(rd, fw));
  vec3 o = ro + rt * lens.x + up * lens.y;
  fragColor = vec4(pow(shade(o, normalize(focal - o)), vec3(1.0 / 2.2)), 1.0);
}
