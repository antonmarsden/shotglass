// Linear light, unclamped (#184): a dim sky, a disc at 8x white and one at 0.8, both
// crossing the frame every 2/3 s.
void mainImage(out vec4 fragColor, in vec2 fragCoord) {
  vec2 uv = fragCoord / iResolution.y;
  float aspect = iResolution.x / iResolution.y;
  vec3 c = vec3(0.01, 0.015, 0.03) * (1.0 + 2.0 * uv.y);
  float x = fract(iTime * 1.5) * (aspect + 0.4) - 0.2;
  c += vec3(8.0, 6.0, 3.0) * step(length(uv - vec2(x, 0.68)), 0.07);
  c += vec3(0.8, 0.6, 0.3) * step(length(uv - vec2(x, 0.32)), 0.07);
  fragColor = vec4(c, 1.0);
}
