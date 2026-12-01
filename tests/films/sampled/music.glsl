// The pluck at 0.1 s: sample k of the file is sample k of the soundtrack (resampled).
// The MP3 copy at 0.55 s, panned the other way (gapless: no encoder delay before it).
// Start samples are rounded, never truncated (0.1 * rate may land just below).
int at(float t) { return int(floor(t * iSampleRate + 0.5)); }
vec2 mainSound(int samp, float time) {
  vec2 wav = audio_pluck(samp - at(0.1)) * vec2(1.0, 0.6);
  vec2 mp3 = audio_pluck_mp3(samp - at(0.55)) * vec2(0.4, 0.8);
  return wav + mp3;
}
