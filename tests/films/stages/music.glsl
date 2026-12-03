// A pluck every 0.5 s: a decaying 330 Hz tone (phase from the sample index, so the
// trig argument stays small).
vec2 mainSound(int samp, float time) {
  int period = int(iSampleRate * 0.5);
  float t = float(samp % period) / iSampleRate;
  float env = exp(-30.0 * t);
  float s = sin(6.2831853 * 330.0 * t) + 0.3 * sin(6.2831853 * 990.0 * t);
  return 0.35 * env * s * vec2(1.0, 0.85);
}
