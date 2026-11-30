// A bar spinning at 1.5 turns a second over a gradient: blurred into a fan.
void mainImage(out vec4 fragColor, in vec2 fragCoord) {
  vec2 uv = fragCoord / iResolution.xy;
  vec2 p = (fragCoord - 0.5 * iResolution.xy) / iResolution.y;
  float a = iTime * 9.42477;
  vec2 d = vec2(cos(a), sin(a));
  float along = dot(p, d);
  float across = dot(p, vec2(-d.y, d.x));
  // One-pixel ramps, not step(): a tiny position error (the Apple Software Renderer's
  // sin/cos are ~5e-4 off) then moves a pixel a little instead of flipping it.
  float px = 1.0 / iResolution.y;
  float bar = clamp((0.03 - abs(across)) / px + 0.5, 0.0, 1.0)
            * clamp((0.4 - abs(along)) / px + 0.5, 0.0, 1.0);
  vec3 bg = mix(vec3(0.1, 0.12, 0.2), vec3(0.25, 0.1, 0.15), uv.y);
  fragColor = vec4(mix(bg, vec3(1.0, 0.9, 0.6), bar), 1.0);
}
