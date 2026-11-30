// The engine's sub-frame accumulate pass (#179): a sample's sRGB-encoded colour decoded
// to linear light (the exact IEC 61966-2-1 curve), so sub-frames average as light does.
// Not a transition films can name. The output is opaque (the footer writes alpha 1).
vec3 sg_to_linear(vec3 c) {
  c = clamp(c, 0.0, 1.0);
  return mix(c / 12.92, pow((c + 0.055) / 1.055, vec3(2.4)), step(vec3(0.04045), c));
}
vec4 transition(vec2 uv) { return vec4(sg_to_linear(getFromColor(uv).rgb), 1.0); }
