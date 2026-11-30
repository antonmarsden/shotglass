// A row of dots sliding right fast: blurred into streaks.
void mainImage(out vec4 fragColor, in vec2 fragCoord) {
  vec2 p = fragCoord / iResolution.y;
  float x = fract(p.x * 3.0 - iTime * 2.0) - 0.5;
  float y = fract(p.y * 3.0) - 0.5;
  // A one-pixel ramp (in cell units), not step(): robust to tiny maths differences.
  float px = 3.0 / iResolution.y;
  float dot_ = clamp((0.18 - length(vec2(x, y))) / px + 0.5, 0.0, 1.0);
  fragColor = vec4(mix(vec3(0.05, 0.2, 0.15), vec3(0.4, 1.0, 0.8), dot_), 1.0);
}
