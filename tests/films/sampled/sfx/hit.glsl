// The pluck an octave down (each sample held for two), 0.2 s into the shot. Positions
// are whole samples from samp, rounded once: deriving them from float time puts a
// read one sample off on some renderers (macOS's software GL), and a fast attack
// turns that into a big difference.
vec2 mainSound(int samp, float time) {
  int k = samp - int(floor((iShotStart + 0.2) * iSampleRate + 0.5));
  return k < 0 ? vec2(0.0) : 0.8 * audio_pluck(k / 2).yx * vec2(0.5, 1.0);
}
