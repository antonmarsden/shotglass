// Shot time: the Opus copy (48 kHz stereo, pre-skip dropped), channels swapped, from
// 0.3 s into the shot.
vec2 mainSound(int samp, float time) {
  int k = samp - int(floor((iShotStart + 0.3) * iSampleRate + 0.5));
  return 0.6 * audio_pluck_opus(k).yx;
}
