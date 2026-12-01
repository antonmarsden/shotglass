// Linear light, unclamped (#184): a mid-grey sky, a disc at 4x white and one at 0.8, both
// crossing the frame every 2/3 s.
void mainImage(out vec4 fragColor, in vec2 fragCoord) {
  vec2 uv = fragCoord / iResolution.y;
  float aspect = iResolution.x / iResolution.y;
  // A mid-tone sky, not near black: half-float rounding differs between renderers,
  // and the sRGB encode magnifies it most near 0.
  vec3 c = vec3(0.10, 0.12, 0.18) * (1.0 + 0.5 * uv.y);
  float x = fract(iTime * 1.5) * (aspect + 0.4) - 0.2;
  // Wide soft edges (about 6 px at 180 rows): renderers place the disc a few
  // hundredths of a pixel apart, and a steep edge times an HDR value magnifies that.
  float e = 6.0 / iResolution.y;
  c += vec3(4.0, 3.0, 1.5) * (1.0 - smoothstep(0.07 - e, 0.07 + e, length(uv - vec2(x, 0.68))));
  c += vec3(0.8, 0.6, 0.3) * (1.0 - smoothstep(0.07 - e, 0.07 + e, length(uv - vec2(x, 0.32))));
  fragColor = vec4(c, 1.0);
}
