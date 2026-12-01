// A 250 ms echo of both buses, and the FLAC copy played backwards from 1.0 s.
int at(float t) { return int(floor(t * iSampleRate + 0.5)); }
vec2 mainMix(int samp, float time) {
  int d = at(0.25);
  vec2 dry = music(samp) + sfx(samp);
  vec2 wet = music(samp - d) + sfx(samp - d);
  int r = samp - at(1.0);
  vec2 rev = r < 0 ? vec2(0.0) : audio_pluck_flac(audio_pluck_flac_frames() - 1 - r);
  return dry + 0.35 * wet + 0.5 * rev;
}
