// A low knock every 0.25 s while the "hold" shot plays (shot-local samples, so the
// trig argument stays small): the sfx bus, and the music's side-chain.
vec2 mainSound(int samp, float time) {
  int period = int(iSampleRate * 0.25);
  float t = float(samp % period) / iSampleRate;
  float env = exp(-40.0 * t);
  float s = sin(6.2831853 * 110.0 * t);
  return 0.5 * env * s * vec2(0.8, 1.0);
}
