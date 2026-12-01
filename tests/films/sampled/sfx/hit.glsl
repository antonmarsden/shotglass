// Shot time: the pluck an octave down (each sample held for two), 0.2 s into the shot.
vec2 mainSound(int samp, float time) {
  int k = int(floor((time - 0.2) * iSampleRate));
  return k < 0 ? vec2(0.0) : 0.8 * audio_pluck(k / 2).yx * vec2(0.5, 1.0);
}
