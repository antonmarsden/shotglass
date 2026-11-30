// The engine's sub-frame resolve pass (#179): the linear-light mean encoded back to
// sRGB (the exact IEC 61966-2-1 curve) for the RGBA8 output. Not a transition films
// can name. The output is opaque (the footer writes alpha 1).
vec3 sg_from_linear(vec3 c) {
  c = clamp(c, 0.0, 1.0);
  return mix(c * 12.92, 1.055 * pow(c, vec3(1.0 / 2.4)) - 0.055, step(vec3(0.0031308), c));
}
vec4 transition(vec2 uv) { return vec4(sg_from_linear(getFromColor(uv).rgb), 1.0); }
