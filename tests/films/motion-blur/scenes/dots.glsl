// A row of dots sliding right fast: blurred into streaks.
void mainImage(out vec4 fragColor, in vec2 fragCoord) {
  vec2 p = fragCoord / iResolution.y;
  float x = fract(p.x * 3.0 - iTime * 2.0) - 0.5;
  float y = fract(p.y * 3.0) - 0.5;
  float dot_ = step(length(vec2(x, y)), 0.18);
  fragColor = vec4(mix(vec3(0.05, 0.2, 0.15), vec3(0.4, 1.0, 0.8), dot_), 1.0);
}
