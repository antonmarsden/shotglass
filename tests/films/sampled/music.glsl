// The pluck at 0.1 s: sample k of the file is sample k of the soundtrack (resampled).
// The MP3 copy at 0.55 s, panned the other way (gapless: no encoder delay before it).
vec2 mainSound(int samp, float time) {
  vec2 wav = audio_pluck(samp - int(0.1 * iSampleRate)) * vec2(1.0, 0.6);
  vec2 mp3 = audio_pluck_mp3(samp - int(0.55 * iSampleRate)) * vec2(0.4, 0.8);
  return wav + mp3;
}
