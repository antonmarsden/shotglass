// A ball flying across the frame on a sine path, premultiplied by the footer.
void mainImage(out vec4 fragColor, in vec2 fragCoord) {
  vec2 p = fragCoord / iResolution.y;
  float w = iResolution.x / iResolution.y;
  vec2 c = vec2(mod(iTime * 1.6, w + 0.4) - 0.2, 0.5 + 0.3 * sin(iTime * 7.0));
  float a = step(length(p - c), 0.08);
  fragColor = vec4(1.0, 0.4, 0.2, a);
}
