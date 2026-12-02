// Depth fog from @depth (inverse distance; 0 = a miss, fully fogged).
void mainImage(out vec4 fragColor, in vec2 fragCoord) {
  vec2 uv = fragCoord / iResolution.xy;
  vec3 base = texture(iChannel0, uv).rgb;
  float z = texture(iChannel1, uv).r;
  float fog = z > 0.0 ? 1.0 - exp(-0.09 / z) : 1.0;
  fragColor = vec4(mix(base, vec3(0.78, 0.84, 0.9), fog * 0.85), 1.0);
}
