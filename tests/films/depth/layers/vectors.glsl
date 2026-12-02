// @velocity in an inset at the bottom left: x in red, y in green, around grey.
void mainImage(out vec4 fragColor, in vec2 fragCoord) {
  vec2 uv = fragCoord / iResolution.xy;
  vec2 box = vec2(0.3, 0.3);
  if (uv.x > box.x || uv.y > box.y) {
    fragColor = vec4(0.0);
    return;
  }
  vec2 v = texture(iChannel0, uv / box).rg;
  fragColor = vec4(0.5 + 20.0 * v, 0.5, 1.0);
}
