// A bar spinning at 1.5 turns a second over a gradient: blurred into a fan.
void mainImage(out vec4 fragColor, in vec2 fragCoord) {
  vec2 uv = fragCoord / iResolution.xy;
  vec2 p = (fragCoord - 0.5 * iResolution.xy) / iResolution.y;
  float a = iTime * 9.42477;
  vec2 d = vec2(cos(a), sin(a));
  float along = dot(p, d);
  float across = dot(p, vec2(-d.y, d.x));
  float bar = step(abs(across), 0.03) * step(abs(along), 0.4);
  vec3 bg = mix(vec3(0.1, 0.12, 0.2), vec3(0.25, 0.1, 0.15), uv.y);
  fragColor = vec4(mix(bg, vec3(1.0, 0.9, 0.6), bar), 1.0);
}
