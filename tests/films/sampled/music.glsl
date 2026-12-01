// The pluck at 0.1 s: sample k of the file is sample k of the soundtrack (resampled).
vec2 mainSound(int samp, float time) {
  return audio_pluck(samp - int(0.1 * iSampleRate)) * vec2(1.0, 0.6);
}
