vec2 mainMix(int samp, float time) {
    return files(samp - int(iSampleRate * 0.025));
}
