//! Soundtrack: chunk and band equivalence, streaming, clicks, sound edits.

use super::*;

pub(super) const SOUND_MOVIE: &str = r#"
[sound]
music = "music.glsl"
mix = "mix.glsl"
mix_lookback = 0.5

[[shot]]
id = "a"
scene = "s.glsl"
duration = 1.03
uniforms.uPitch = 1.0
sound = "tone.glsl"
sound_tail = 0.2

[[shot]]
id = "b"
scene = "s.glsl"
duration = 0.937
sound = "tone.glsl"
sound_lead = 0.1
uniforms.uPitch = 1.5
transition = { type = "fx/crossfade.glsl", duration = 0.4 }

[[shot]]
id = "c"
scene = "s.glsl"
duration = 0.8
sound = "tone.glsl"
uniforms.uPitch = 2.0
"#;

pub(super) fn sound_fixture(dir: &Path) -> Result<Movie> {
    write(
        dir,
        &[
            ("s.glsl", &scene("fragColor = vec4(0.0, 0.0, 0.0, 1.0);")),
            (
                "music.glsl",
                "vec2 mainSound(int samp, float time) {\n  float s = 0.2 * sin(6.2831853 * 220.0 * time + 2.0 * sin(6.2831853 * 3.0 * time));\n  return vec2(s, s * 0.9);\n}\n",
            ),
            (
                "tone.glsl",
                "vec2 mainSound(int samp, float time) {\n  float s = 0.2 * sin(6.2831853 * 337.0 * uPitch * time + 0.7);\n  return vec2(s * 0.8, s);\n}\n",
            ),
            (
                "mix.glsl",
                "vec2 mainMix(int samp, float time) {\n  int ms = int(iSampleRate * 0.001);\n  vec2 echo = music(samp - 300 * ms) * 0.3;\n  float duck = 1.0 - 0.3 * smoothstep(0.05, 0.3, sfxLevel(samp));\n  return (music(samp) + echo) * duck + sfx(samp);\n}\n",
            ),
        ],
    )?;
    movie(dir, SOUND_MOVIE)
}

pub(super) fn render_sound(gl: &Gl, m: &Movie, chunk: usize) -> Result<Vec<f32>> {
    strict(m)?;
    let mut r = Renderer::new(gl.clone())?;
    let mut st = Soundtrack::with_chunk(chunk);
    st.set_movie(&mut r, m, 48000)
        .map_err(|e| anyhow!("{}", e.iter().map(|e| e.to_string()).collect::<String>()))?;
    let mut out = vec![];
    st.render_all(&mut r, |d| out.extend_from_slice(d))
        .map_err(|e| anyhow!(e))?;
    Ok(out)
}

pub(super) fn sound_chunk_equivalence(gl: &Gl, dir: &Path) -> Result<String> {
    let m = sound_fixture(dir)?;
    let whole = render_sound(gl, &m, crate::gfx::AUDIO_BLOCK)?; // the 2 s film fits one chunk
    let mut notes = vec![];
    let mut skipped = vec![];
    for chunk in [32768, 7919] {
        let parts = render_sound(gl, &m, chunk)?;
        if parts.len() != whole.len() {
            bail!(
                "chunk {chunk}: {} samples, expected {}",
                parts.len(),
                whole.len()
            );
        }
        let (i, d) = parts
            .iter()
            .zip(&whole)
            .map(|(a, b)| (a - b).abs())
            .enumerate()
            .fold(
                (0, 0f32),
                |acc, (i, d)| if d > acc.1 { (i, d) } else { acc },
            );
        notes.push(format!("{chunk}"));
        if d > 1e-5 {
            let msg = format!(
                "chunk {chunk}: differs by {d} at {:.4}s",
                (i / 2) as f32 / 48000.0
            );
            sound_mismatch(gl, &mut skipped, msg)?;
        }
    }
    if whole.iter().all(|x| x.abs() < 1e-4) {
        bail!("the fixture rendered silence");
    }
    skipped.insert(0, format!("chunks of {} samples", notes.join(" and ")));
    Ok(skipped.join("; "))
}

pub(super) fn sound_banding(gl: &Gl, dir: &Path) -> Result<String> {
    let m = sound_fixture(dir)?;
    let render = |banded: bool| -> Result<Vec<f32>> {
        let mut r = Renderer::new(gl.clone())?;
        let mut st = Soundtrack::with_chunk(32768);
        st.set_movie(&mut r, &m, 48000)
            .map_err(|e| anyhow!("{e:?}"))?;
        let mut out = vec![];
        r.set_audio_banded(banded);
        let n = st.total_chunks();
        for c in 0..n {
            r.set_audio_banded(banded); // the renderer adapts after each block; pin it
            out.extend_from_slice(&st.chunk(&mut r, c).map_err(|e| anyhow!(e))?);
        }
        Ok(out)
    };
    let plain = render(false)?;
    let banded = render(true)?;
    let d = plain
        .iter()
        .zip(&banded)
        .map(|(a, b)| (a - b).abs())
        .fold(0f32, f32::max);
    if plain.len() != banded.len() {
        bail!(
            "banded synthesis gave {} samples, not {}",
            banded.len(),
            plain.len()
        );
    }
    let mut notes = vec![];
    if d > 1e-6 {
        sound_mismatch(gl, &mut notes, format!("banded synthesis differs by {d}"))?;
    }
    Ok(notes.join("; "))
}

/// Playback-style synthesis: `Soundtrack::stream` once per "frame", as the player
/// does, must never wait on a readback, and must produce the blocking render exactly.
pub(super) fn sound_streaming(gl: &Gl, dir: &Path) -> Result<String> {
    let m = sound_fixture(dir)?;
    let mut notes = vec![];
    for (chunk, persistent) in [(32768, true), (7919, true), (32768, false), (7919, false)] {
        let blocking = render_sound(gl, &m, chunk)?;
        let mut r = Renderer::new(gl.clone())?;
        if r.set_persistent_buffers(persistent) != persistent {
            notes.push("no persistent buffers on this driver".into());
            continue;
        }
        let mut st = Soundtrack::with_chunk(chunk);
        st.set_movie(&mut r, &m, 48000)
            .map_err(|e| anyhow!("{e:?}"))?;
        let n = st.total_chunks();
        let mut got: Vec<Option<Arc<Vec<f32>>>> = vec![None; n];
        let mut frames = 0;
        let mut max_in_flight = 0;
        let mut cancelled = false;
        let start = Instant::now();
        while got.iter().any(|c| c.is_none()) {
            if start.elapsed().as_secs() > 60 {
                bail!("chunk {chunk}: streaming didn't finish in 60 s ({frames} frames)");
            }
            let wanted: Vec<usize> = (0..n).filter(|&c| got[c].is_none()).collect();
            let deadline = Instant::now() + std::time::Duration::from_millis(4);
            for (c, d) in st
                .stream(&mut r, &wanted, 2, deadline)
                .map_err(|e| anyhow!(e))?
            {
                got[c] = Some(d);
            }
            max_in_flight = max_in_flight.max(r.audio_in_flight());
            if !cancelled && r.audio_in_flight() > 0 {
                st.cancel_all(&mut r);
                if st.in_flight() != 0 || r.audio_in_flight() != 0 {
                    bail!("chunk {chunk}: cancellation left blocks in flight");
                }
                cancelled = true;
            }
            frames += 1;
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
        if r.blocking_audio_reads != 0 {
            bail!(
                "chunk {chunk}: streaming waited for the GPU {} time(s)",
                r.blocking_audio_reads
            );
        }
        if st.in_flight() != 0 || r.audio_in_flight() != 0 {
            bail!("chunk {chunk}: blocks left in flight after the last chunk");
        }
        if max_in_flight == 0 {
            bail!("chunk {chunk}: nothing was ever queued asynchronously");
        }
        let streamed: Vec<f32> = got.into_iter().flat_map(|c| c.unwrap().to_vec()).collect();
        if streamed.len() != blocking.len() {
            bail!(
                "chunk {chunk}: {} samples streamed, {} blocking",
                streamed.len(),
                blocking.len()
            );
        }
        if let Some(i) = streamed
            .iter()
            .zip(&blocking)
            .position(|(a, b)| a.to_bits() != b.to_bits())
        {
            let msg = format!(
                "chunk {chunk}: streamed sound differs at {:.4}s ({} vs {})",
                (i / 2) as f32 / 48000.0,
                streamed[i],
                blocking[i]
            );
            sound_mismatch(gl, &mut notes, msg)?;
        }
        notes.push(format!(
            "{chunk}{}: {frames} frames, ≤{max_in_flight} queued",
            if persistent { " persistent" } else { "" }
        ));
    }
    // The blocking path does count its waits, so the zero above means something.
    let mut r = Renderer::new(gl.clone())?;
    let mut st = Soundtrack::new();
    st.set_movie(&mut r, &m, 48000)
        .map_err(|e| anyhow!("{e:?}"))?;
    st.chunk(&mut r, 0).map_err(|e| anyhow!(e))?;
    if r.blocking_audio_reads == 0 {
        bail!("a blocking chunk wasn't counted as a blocking readback");
    }
    Ok(notes.join("; "))
}

pub(super) fn sound_no_clicks(gl: &Gl, dir: &Path) -> Result<String> {
    let m = sound_fixture(dir)?;
    let s = render_sound(gl, &m, 7919)?;
    // Every source is a ≤0.25-amplitude sine below 700 Hz (phases chosen so no
    // window edge falls on a zero crossing): the steepest legal step is
    // about 2π·700·0.45/48000 ≈ 0.04 per sample. A click is a much bigger jump.
    let mut worst = (0f32, 0usize);
    for ch in 0..2 {
        for i in 1..s.len() / 2 {
            let d = (s[i * 2 + ch] - s[(i - 1) * 2 + ch]).abs();
            if d > worst.0 {
                worst = (d, i);
            }
        }
    }
    if worst.0 > 0.06 {
        bail!(
            "a jump of {:.3} at {:.4}s",
            worst.0,
            worst.1 as f32 / 48000.0
        );
    }
    Ok(format!("largest step {:.3}", worst.0))
}

pub(super) fn sound_errors(gl: &Gl, dir: &Path) -> Result<String> {
    let m = sound_fixture(dir)?;
    let mut r = Renderer::new(gl.clone())?;
    let mut st = Soundtrack::new();
    st.set_movie(&mut r, &m, 48000)
        .map_err(|e| anyhow!("{e:?}"))?;
    let version = st.version();
    let last = st.total_chunks() - 1;
    let samples = st.chunk(&mut r, last).map_err(|e| anyhow!(e))?;
    let music = dir.join("music.glsl");
    let working = std::fs::read(&music)?;
    std::fs::write(
        &music,
        "// music\n\nvec2 mainSound(int samp, float time) {\n  return vec2(nope);\n}\n",
    )?;
    match st.set_movie(&mut r, &m, 48000) {
        Ok(()) => bail!("a broken music shader was accepted"),
        Err(e) => {
            let text: String = e.iter().map(|e| e.to_string()).collect();
            if !text.contains("music.glsl:4:") {
                bail!("expected an error at music.glsl:4, got:\n{text}");
            }
        }
    }
    if st.version() != version
        || !std::sync::Arc::ptr_eq(&samples, &st.chunk(&mut r, last).map_err(|e| anyhow!(e))?)
    {
        bail!("a broken shader discarded timing-compatible fallback audio");
    }
    let changed = movie(
        dir,
        &SOUND_MOVIE.replace("duration = 1.03", "duration = 2.03"),
    )?;
    if changed.sound_samples(48000) <= m.sound_samples(48000) {
        bail!("the reload fixture did not extend the soundtrack");
    }
    if st.set_movie(&mut r, &changed, 48000).is_ok()
        || st.version().is_some()
        || st.total_chunks() != 0
        || st.in_flight() != 0
    {
        bail!("a broken reload with a longer film kept stale soundtrack timing");
    }
    std::fs::write(music, working)?;
    st.set_movie(&mut r, &changed, 48000)
        .map_err(|e| anyhow!("{e:?}"))?;
    if st.version().is_none() || st.total_samples() != changed.sound_samples(48000) {
        bail!("fixing the shader did not restore audio at the new film length");
    }
    Ok(String::new())
}

/// A 0.3 s mono test signal at 22050 Hz: a chirp with a hashed wobble, so a wrong
/// index or a wrong rate can't match by accident.
fn audio_signal(seed: u32) -> Vec<f32> {
    (0..6615u32)
        .map(|i| {
            let t = i as f64 / 22050.0;
            let h = i
                .wrapping_mul(2654435761)
                .wrapping_add(seed.wrapping_mul(0x9E37_79B9))
                >> 24;
            ((std::f64::consts::TAU * (300.0 + 900.0 * t) * t).sin() * (0.3 + 0.05 * seed as f64)
                + (h as f64 / 255.0 - 0.5) * 0.05) as f32
        })
        .collect()
}

/// `[audio]` (#32): `audio_<name>(k)` is sample k of the file resampled to the
/// soundtrack rate, exactly, wherever it is read (music, a shot sound, the mix);
/// chunk sizes and streaming agree bit for bit and never wait; an edited file is
/// heard at once, a broken one refuses the version and the old sound plays on; the
/// textures go when the film stops naming the files.
pub(super) fn sound_audio_files(gl: &Gl, dir: &Path) -> Result<String> {
    use crate::audiofile;
    let sr = 48000u32;
    let wav = |seed: u32| audiofile::wav_bytes(22050, 1, &audio_signal(seed));
    std::fs::create_dir_all(dir.join("audio"))?;
    std::fs::write(dir.join("audio/hit.wav"), wav(1))?;
    // A second file, packed after the first: the mix reads it at a non-zero offset.
    std::fs::write(dir.join("audio/tail.wav"), wav(7))?;
    write(
        dir,
        &[
            ("s.glsl", &scene("fragColor = vec4(0.0, 0.0, 0.0, 1.0);")),
            (
                "music.glsl",
                "vec2 mainSound(int samp, float time) {\n  return audio_hit(samp - 4800) * vec2(1.0, 0.5);\n}\n",
            ),
            (
                "hit.glsl",
                "vec2 mainSound(int samp, float time) {\n  return audio_hit(samp - int(floor(iShotStart * iSampleRate + 0.5))).yx * vec2(0.25, 0.75);\n}\n",
            ),
            (
                "mix.glsl",
                "vec2 mainMix(int samp, float time) {\n  return music(samp) + sfx(samp) + 0.5 * audio_tail(samp - 2 * audio_tail_frames());\n}\n",
            ),
        ],
    )?;
    let toml = r#"
[audio]
hit = "audio/hit.wav"
tail = "audio/tail.wav"

[sound]
music = "music.glsl"
mix = "mix.glsl"
mix_lookback = 0.2

[[shot]]
id = "a"
scene = "s.glsl"
duration = 0.7

[[shot]]
id = "b"
scene = "s.glsl"
duration = 0.6
sound = "hit.glsl"
"#;
    let m = movie(dir, toml)?;
    // What it must be: the file resampled on the CPU, read three times.
    let expect = |seed: u32| -> Vec<f32> {
        let pcm = audiofile::decode(&wav(seed)).unwrap();
        let a = audiofile::resample(&pcm.data, 22050, sr);
        let tail = audiofile::decode(&wav(7)).unwrap();
        let t = audiofile::resample(&tail.data, 22050, sr);
        let at_t = |k: i64, c: usize| -> f32 {
            if k < 0 || k as usize >= t.len() / 2 {
                0.0
            } else {
                t[k as usize * 2 + c]
            }
        };
        let n = m.sound_samples(sr);
        let at = |k: i64, c: usize| -> f32 {
            if k < 0 || k as usize >= a.len() / 2 {
                0.0
            } else {
                a[k as usize * 2 + c]
            }
        };
        let shot_b = (0.7 * sr as f64).round() as i64;
        (0..n as i64)
            .flat_map(|s| {
                let mut v = [at(s - 4800, 0), at(s - 4800, 1) * 0.5];
                // The shot sound, with the cut's de-click ramps.
                let g = m.sound_gain(1, s as f32 / sr as f32);
                if g != 0.0 {
                    v[0] += at(s - shot_b, 1) * 0.25 * g;
                    v[1] += at(s - shot_b, 0) * 0.75 * g;
                }
                let tf = (t.len() / 2) as i64;
                v[0] += 0.5 * at_t(s - 2 * tf, 0);
                v[1] += 0.5 * at_t(s - 2 * tf, 1);
                v.map(|x| x.clamp(-1.0, 1.0))
            })
            .collect()
    };
    let compare = |what: &str, got: &[f32], want: &[f32]| -> Result<()> {
        if got.len() != want.len() {
            bail!("{what}: {} samples, expected {}", got.len(), want.len());
        }
        let (i, d) = got
            .iter()
            .zip(want)
            .map(|(a, b)| (a - b).abs())
            .enumerate()
            .fold((0, 0f32), |acc, x| if x.1 > acc.1 { x } else { acc });
        if d > 2e-6 {
            bail!(
                "{what}: differs from the file by {d} at {:.4}s (channel {})",
                (i / 2) as f32 / sr as f32,
                i % 2
            );
        }
        Ok(())
    };
    let want = expect(1);
    if want.iter().all(|x| x.abs() < 1e-3) {
        bail!("the fixture is silent");
    }
    let mut notes = vec![];
    let whole = render_sound(gl, &m, crate::gfx::AUDIO_BLOCK)?;
    compare("one chunk", &whole, &want)?;
    for chunk in [32768, 7919] {
        let parts = render_sound(gl, &m, chunk)?;
        if parts
            .iter()
            .zip(&whole)
            .any(|(a, b)| a.to_bits() != b.to_bits())
        {
            sound_mismatch(
                gl,
                &mut notes,
                format!("chunk {chunk} differs from one chunk"),
            )?;
        }
    }

    // Streamed, as the player does: never waits, the same bits.
    let base = GlObjects::live();
    let mut r = Renderer::new(gl.clone())?;
    let mut st = Soundtrack::with_chunk(7919);
    st.set_movie(&mut r, &m, sr).map_err(|e| anyhow!("{e:?}"))?;
    let n = st.total_chunks();
    let mut got: Vec<Option<Arc<Vec<f32>>>> = vec![None; n];
    let start = Instant::now();
    while got.iter().any(|c| c.is_none()) {
        if start.elapsed().as_secs() > 60 {
            bail!("streaming didn't finish in 60 s");
        }
        let wanted: Vec<usize> = (0..n).filter(|&c| got[c].is_none()).collect();
        let deadline = Instant::now() + std::time::Duration::from_millis(4);
        for (c, d) in st
            .stream(&mut r, &wanted, 2, deadline)
            .map_err(|e| anyhow!(e))?
        {
            got[c] = Some(d);
        }
        std::thread::sleep(std::time::Duration::from_millis(1));
    }
    if r.blocking_audio_reads != 0 {
        bail!(
            "streaming waited for the GPU {} time(s)",
            r.blocking_audio_reads
        );
    }
    let streamed: Vec<f32> = got.into_iter().flat_map(|c| c.unwrap().to_vec()).collect();
    if streamed
        .iter()
        .zip(&whole)
        .any(|(a, b)| a.to_bits() != b.to_bits())
    {
        sound_mismatch(
            gl,
            &mut notes,
            "streamed audio files differ from blocking".into(),
        )?;
    }

    // An edited file: heard in the next version, with nothing stale from the cache.
    let render = |st: &mut Soundtrack, r: &mut Renderer| -> Result<Vec<f32>> {
        let mut out = vec![];
        st.render_all(r, |d| out.extend_from_slice(d))
            .map_err(|e| anyhow!(e))?;
        Ok(out)
    };
    std::fs::write(dir.join("audio/hit.wav"), wav(2))?;
    let m2 = Movie::load(dir)?;
    st.set_movie(&mut r, &m2, sr)
        .map_err(|e| anyhow!("{e:?}"))?;
    compare(
        "after editing the file",
        &render(&mut st, &mut r)?,
        &expect(2),
    )?;

    // A half-saved file refuses the version; the soundtrack keeps the last one.
    let good = wav(2);
    std::fs::write(dir.join("audio/hit.wav"), &good[..30])?;
    match Movie::load(dir) {
        Ok(_) => bail!("a broken audio file was accepted"),
        Err(e) if !format!("{e:#}").contains("[audio] hit") => {
            bail!("a broken audio file's error doesn't name it: {e:#}")
        }
        Err(_) => {}
    }
    compare("after a broken edit", &render(&mut st, &mut r)?, &expect(2))?;
    std::fs::write(dir.join("audio/hit.wav"), &good)?;

    // A film that stops naming files frees their textures; dropping frees the rest.
    // First with shaders still calling audio_hit: refused (no such function), and the
    // texture stays for the version that plays on.
    let textures = |g: &GlObjects| g.counts[0];
    let with = textures(&GlObjects::live());
    let no_audio = toml.replace(
        "[audio]\nhit = \"audio/hit.wav\"\ntail = \"audio/tail.wav\"\n",
        "",
    );
    let m3 = movie(dir, &no_audio)?;
    if st.set_movie(&mut r, &m3, sr).is_ok() {
        bail!("a shader calling audio_hit compiled in a film without [audio] hit");
    }
    if textures(&GlObjects::live()) != with {
        bail!("a refused edit changed the audio textures");
    }
    for f in ["music.glsl", "hit.glsl"] {
        write(
            dir,
            &[(
                f,
                "vec2 mainSound(int samp, float time) {\n  return vec2(0.0);\n}\n",
            )],
        )?;
    }
    write(
        dir,
        &[(
            "mix.glsl",
            "vec2 mainMix(int samp, float time) {\n  return music(samp) + sfx(samp);\n}\n",
        )],
    )?;
    let m3 = Movie::load(dir)?;
    st.set_movie(&mut r, &m3, sr)
        .map_err(|e| anyhow!("{e:?}"))?;
    let freed = with - textures(&GlObjects::live());
    if freed != 1 {
        bail!("dropping [audio] freed {freed} textures, expected 1");
    }
    // Releasing the soundtrack (the player does this for a film with no sound) frees
    // the audio texture too.
    st.set_movie(&mut r, &m2, sr)
        .map_err(|e| anyhow!("{e:?}"))?;
    let held = textures(&GlObjects::live());
    st.release(&mut r);
    let freed = held - textures(&GlObjects::live());
    if freed != 1 {
        bail!("releasing the soundtrack freed {freed} textures, expected 1 (the audio pack)");
    }
    drop(r);
    let left = GlObjects::live().diff(&base);
    if !left.is_empty() {
        bail!("a dropped renderer left {left}");
    }
    notes.insert(
        0,
        format!("{} samples at {sr} Hz from a 22050 Hz WAV", want.len() / 2),
    );
    Ok(notes.join("; "))
}

pub(super) fn sound_placed_files(gl: &Gl, dir: &Path) -> Result<String> {
    use crate::audiofile;
    let sr = 48000;
    let wav = audiofile::wav_bytes(22050, 1, &audio_signal(3));
    std::fs::write(dir.join("hit.wav"), &wav)?;
    write(
        dir,
        &[
            ("s.glsl", &scene("fragColor = vec4(0.0, 0.0, 0.0, 1.0);")),
            (
                "mix.glsl",
                "vec2 mainMix(int samp, float time) { return files(samp - 1200); }",
            ),
        ],
    )?;
    let toml = r#"
fps = 24
loop = true

[audio]
hit = { file = "hit.wav", at = 0.625, gain = 0.5 }
next = { file = "hit.wav", at = 0.125, gain = 0.25 }

[[shot]]
id = "a"
scene = "s.glsl"
duration = 0.75
"#;
    let decoded = audiofile::decode(&wav)?;
    let samples = audiofile::resample(&decoded.data, decoded.rate, sr);
    let compare = |got: &[f32], want: &[f32]| -> Result<()> {
        if got.len() != want.len() {
            bail!("placed audio length: {} vs {}", got.len(), want.len());
        }
        if let Some(i) = got
            .iter()
            .zip(want)
            .position(|(a, b)| a.to_bits() != b.to_bits())
        {
            bail!(
                "placed audio differs at sample {i}: {} vs {}",
                got[i],
                want[i]
            );
        }
        Ok(())
    };
    for mix in [false, true] {
        let spec = if mix {
            format!("{toml}\n[sound]\nmix = \"mix.glsl\"\nmix_lookback = 0.05\n")
        } else {
            toml.to_owned()
        };
        let m = movie(dir, &spec)?;
        let n = m.sound_samples(sr);
        let mut bus = vec![0.0f32; n * 2];
        for (at, gain) in [(30000, 0.5), (6000, 0.25)] {
            for (i, sample) in samples.iter().enumerate() {
                bus[(at * 2 + i) % (n * 2)] += sample * gain;
            }
        }
        if mix {
            bus.rotate_right(2400);
        }
        for chunk in [crate::gfx::AUDIO_BLOCK, 7919, 16384] {
            compare(&render_sound(gl, &m, chunk)?, &bus)?;
        }
        for persistent in [false, true] {
            let mut r = Renderer::new(gl.clone())?;
            if r.set_persistent_buffers(persistent) != persistent {
                continue;
            }
            let mut st = Soundtrack::with_chunk(7919);
            st.set_movie(&mut r, &m, sr).map_err(|e| anyhow!("{e:?}"))?;
            let mut chunks = vec![None; st.total_chunks()];
            let start = Instant::now();
            while chunks.iter().any(Option::is_none) {
                if start.elapsed().as_secs() > 15 {
                    bail!("placed audio streaming timed out");
                }
                let wanted: Vec<_> = (0..chunks.len()).filter(|&c| chunks[c].is_none()).collect();
                for (c, d) in st
                    .stream(
                        &mut r,
                        &wanted,
                        // A CPU-only soundtrack should advance without GPU slots.
                        if mix { 2 } else { 0 },
                        Instant::now() + std::time::Duration::from_millis(4),
                    )
                    .map_err(|e| anyhow!(e))?
                {
                    chunks[c] = Some(d);
                }
                std::thread::sleep(std::time::Duration::from_millis(1));
            }
            let got: Vec<_> = chunks
                .iter()
                .flat_map(|c| c.as_ref().unwrap().iter().copied())
                .collect();
            compare(&got, &bus)?;
            if r.blocking_audio_reads != 0 {
                bail!("placed audio streaming waited for the GPU");
            }
        }
    }
    Ok("CPU sum, GLSL bus and loop seam agree bit for bit with whole-file PCM".into())
}

/// The checked-in test module (#200): a lowpass into a feedback echo, FAUST's ABI.
const ECHO_WASM: &[u8] = include_bytes!("../../tests/films/stages/fx/echo.wasm");
const ECHO_META: &str = include_str!("../../tests/films/stages/fx/echo.json");

/// Two stages on the master: a lowpass whose cutoff moves (keyframes per block) and an
/// echo that resets when shot b starts (`reset_echo`).
fn stages_toml(reset_echo: bool) -> String {
    format!(
        r#"
[[sound.stage]]
id = "tone"
module = "fx/echo.wasm"
on = "master"
params = {{ mix = 0.0, feedback = 0.0, cutoff = {{ keys = [[0, 400], [2, 8000]], ease = "linear" }} }}

[[sound.stage]]
id = "echo"
module = "fx/echo.wasm"
on = "master"
params = {{ cutoff = 20000, feedback = 0.7, mix = 0.8 }}
{}
"#,
        if reset_echo {
            "reset = [\"CUE_B_START\"]"
        } else {
            ""
        }
    )
}

const COUNTER_WASM: &[u8] = include_bytes!("../../tests/films/stages/fx/counter.wasm");
const TRAP_WASM: &[u8] = include_bytes!("../../tests/films/stages/fx/trap.wasm");

fn write_echo(dir: &Path) -> Result<()> {
    std::fs::create_dir_all(dir.join("fx"))?;
    std::fs::write(dir.join("fx/echo.wasm"), ECHO_WASM)?;
    std::fs::write(dir.join("fx/echo.json"), ECHO_META)?;
    Ok(())
}

fn first_difference(a: &[f32], b: &[f32]) -> Option<usize> {
    a.iter()
        .zip(b)
        .position(|(x, y)| x.to_bits() != y.to_bits())
        .or((a.len() != b.len()).then_some(a.len().min(b.len())))
}

/// Sound stages (#200): the fold over fixed blocks gives the same samples whatever the
/// chunk size, the order chunks are asked for (seeks restore checkpoints or start over)
/// and streamed or blocking synthesis; stages change the sound; a reset cuts the echo
/// exactly at its sample and changes nothing before it.
pub(super) fn sound_stages(gl: &Gl, dir: &Path) -> Result<String> {
    if !cfg!(feature = "sound-stages") {
        return Ok("skipped: built without the sound-stages feature".into());
    }
    let mut notes = vec![];
    let plain = sound_fixture(dir)?;
    write_echo(dir)?;
    let m = movie(dir, &format!("{SOUND_MOVIE}{}", stages_toml(true)))?;
    let whole = render_sound(gl, &m, crate::gfx::AUDIO_BLOCK)?;
    let dry = render_sound(gl, &plain, crate::gfx::AUDIO_BLOCK)?;
    if whole.len() != dry.len() {
        bail!(
            "stages changed the length: {} vs {}",
            whole.len(),
            dry.len()
        );
    }
    let moved = whole
        .iter()
        .zip(&dry)
        .filter(|(a, b)| (*a - *b).abs() > 1e-3)
        .count();
    if moved < whole.len() / 4 {
        bail!(
            "the stages hardly changed the sound ({moved} of {} samples)",
            whole.len()
        );
    }
    for chunk in [32768, 7919, 128 * 3 + 1] {
        let parts = render_sound(gl, &m, chunk)?;
        if let Some(i) = first_difference(&parts, &whole) {
            let msg = format!(
                "chunk {chunk}: staged sound differs at {:.4}s",
                (i / 2) as f32 / 48000.0
            );
            sound_mismatch(gl, &mut notes, msg)?;
        }
    }

    // Seeks: ask for chunks out of order (a late one, back to an earlier one past a
    // checkpoint, the start, …) on one soundtrack; with the default checkpoint budget,
    // room for two checkpoints of both stages (one page of memory each), and none.
    let chunk = 7919;
    let one = 2 * 65536;
    for budget in [None, Some(2 * one + one / 2), Some(one - 1)] {
        let mut r = Renderer::new(gl.clone())?;
        let mut st = Soundtrack::with_chunk(chunk);
        if let Some(b) = budget {
            st.set_stage_checkpoint_budget(b);
        }
        st.set_movie(&mut r, &m, 48000)
            .map_err(|e| anyhow!("{e:?}"))?;
        let n = st.total_chunks();
        let mut order = vec![n - 1, 6, 0, n / 2, 1];
        order.extend((0..n).filter(|c| ![n - 1, 6, 0, n / 2, 1].contains(c)));
        for c in order {
            if let Some(b) = budget
                && st.stage_checkpoint_bytes() > b
            {
                bail!(
                    "stage checkpoints take {} bytes, over the {b}-byte budget",
                    st.stage_checkpoint_bytes()
                );
            }
            let d = st.chunk(&mut r, c).map_err(|e| anyhow!(e))?;
            let want = &whole[c * chunk * 2..(c * chunk * 2 + d.len())];
            if let Some(i) = first_difference(&d, want) {
                let msg = format!(
                    "seeking to chunk {c}: differs from the straight run at {:.4}s",
                    (c * chunk + i / 2) as f32 / 48000.0
                );
                sound_mismatch(gl, &mut notes, msg)?;
            }
            // The player drops chunks it has played; the fold must not need them.
            st.evict(c..c + 1);
        }
        if budget.is_none() && st.stage_checkpoint_bytes() == 0 {
            bail!("no stage checkpoints were kept: seeks were all cold starts");
        }
    }

    // Streaming: never waits for the GPU, same bits.
    let mut r = Renderer::new(gl.clone())?;
    let mut st = Soundtrack::with_chunk(chunk);
    st.set_movie(&mut r, &m, 48000)
        .map_err(|e| anyhow!("{e:?}"))?;
    let n = st.total_chunks();
    let mut got: Vec<Option<Arc<Vec<f32>>>> = vec![None; n];
    let start = Instant::now();
    let mut frames = 0;
    while got.iter().any(|c| c.is_none()) {
        if start.elapsed().as_secs() > 60 {
            bail!("streaming staged sound didn't finish in 60 s ({frames} frames)");
        }
        let wanted: Vec<usize> = (0..n).filter(|&c| got[c].is_none()).collect();
        let deadline = Instant::now() + std::time::Duration::from_millis(4);
        for (c, d) in st
            .stream(&mut r, &wanted, 2, deadline)
            .map_err(|e| anyhow!(e))?
        {
            got[c] = Some(d);
        }
        frames += 1;
        std::thread::sleep(std::time::Duration::from_millis(1));
    }
    // Streaming in order never makes the fold go back: a chunk that stops early (its
    // input still on the GPU) holds the fold until it's done.
    if st.stage_restarts() != 0 {
        bail!(
            "streaming in order made the stage fold go back {} time(s)",
            st.stage_restarts()
        );
    }
    if r.blocking_audio_reads != 0 {
        bail!(
            "streaming staged sound waited for the GPU {} time(s)",
            r.blocking_audio_reads
        );
    }
    let streamed: Vec<f32> = got.into_iter().flat_map(|c| c.unwrap().to_vec()).collect();
    if let Some(i) = first_difference(&streamed, &whole) {
        let msg = format!(
            "streamed staged sound differs at {:.4}s",
            (i / 2) as f32 / 48000.0
        );
        sound_mismatch(gl, &mut notes, msg)?;
    }

    // A reset: identical before its sample, the echo cut after it.
    let unreset = movie(dir, &format!("{SOUND_MOVIE}{}", stages_toml(false)))?;
    let free = render_sound(gl, &unreset, crate::gfx::AUDIO_BLOCK)?;
    let cue = m.shots[1].start as f64;
    let at = (cue * 48000.0).round() as usize;
    // Two renders of the GLSL input differ slightly on inexact renderers (the Apple
    // Software Renderer): there a difference before the reset is a note, not a failure.
    match first_difference(&free, &whole) {
        Some(i) if i / 2 == at => {}
        Some(i) if i / 2 < at => sound_mismatch(
            gl,
            &mut notes,
            format!(
                "the echo's reset at {cue} s (sample {at}) changed sample {} first",
                i / 2
            ),
        )?,
        Some(i) => bail!(
            "the echo's reset at {cue} s (sample {at}) changed nothing until sample {}",
            i / 2
        ),
        None => bail!("the echo's reset at {cue} s changed nothing"),
    }
    notes.push(format!("{frames} streaming frames"));
    Ok(notes.join("; "))
}

/// Sound stages in a loop film (#200): the fold is warm, like `loop = "warm"` buffers.
/// One period of a 0.5 s loop equals the second period of the same material played
/// twice without `loop`, so an echo rings over the seam into the first play too;
/// chunk sizes agree, and asking for chunk 0 after the last restores the seam.
pub(super) fn sound_stages_loop(gl: &Gl, dir: &Path) -> Result<String> {
    if !cfg!(feature = "sound-stages") {
        return Ok("skipped: built without the sound-stages feature".into());
    }
    let mut notes = vec![];
    write(
        dir,
        &[
            ("s.glsl", &scene("fragColor = vec4(0.0, 0.0, 0.0, 1.0);")),
            // Exactly periodic in samples (24000 = 0.5 s): a pluck at the start of each period.
            (
                "music.glsl",
                "vec2 mainSound(int samp, float time) {\n  float t = float(samp % 24000) / 48000.0;\n  float s = 0.3 * exp(-25.0 * t) * sin(6.2831853 * float(samp % 160) / 160.0);\n  return vec2(s, s * 0.8);\n}\n",
            ),
        ],
    )?;
    write_echo(dir)?;
    let stage = r#"
[[sound.stage]]
id = "echo"
module = "fx/echo.wasm"
on = "master"
params = { cutoff = 20000, feedback = 0.75, mix = 0.8 }
"#;
    let looped = movie(
        dir,
        &format!(
            "fps = 30\nloop = true\n[sound]\nmusic = \"music.glsl\"\n{stage}\n[[shot]]\nid = \"a\"\nscene = \"s.glsl\"\nduration = 0.5\n"
        ),
    )?;
    let twice = movie(
        dir,
        &format!(
            "fps = 30\n[sound]\nmusic = \"music.glsl\"\n{stage}\n[[shot]]\nid = \"a\"\nscene = \"s.glsl\"\nduration = 1.0\n"
        ),
    )?;
    let long = render_sound(gl, &twice, crate::gfx::AUDIO_BLOCK)?;
    let period = render_sound(gl, &looped, crate::gfx::AUDIO_BLOCK)?;
    if period.len() * 2 != long.len() {
        bail!("{} samples looped vs {} unlooped", period.len(), long.len());
    }
    if let Some(i) = first_difference(&period, &long[period.len()..]) {
        sound_mismatch(
            gl,
            &mut notes,
            format!(
                "the looped period differs from the second unlooped one at {:.4}s",
                (i / 2) as f32 / 48000.0
            ),
        )?;
    }
    // The first play already rings with the end's echo: it differs from a cold start.
    if first_difference(&period, &long[..period.len()]).is_none() {
        bail!("the loop's first period is the cold one: no echo over the seam");
    }
    for chunk in [7919, 4096] {
        let mut r = Renderer::new(gl.clone())?;
        let mut st = Soundtrack::with_chunk(chunk);
        st.set_movie(&mut r, &looped, 48000)
            .map_err(|e| anyhow!("{e:?}"))?;
        let n = st.total_chunks();
        // Play to the end, then wrap to the start (the seam checkpoint), then again.
        for c in (0..n).chain([0, 1, n - 1, 0]) {
            let d = st.chunk(&mut r, c).map_err(|e| anyhow!(e))?;
            let want = &period[c * chunk * 2..c * chunk * 2 + d.len()];
            if let Some(i) = first_difference(&d, want) {
                sound_mismatch(
                    gl,
                    &mut notes,
                    format!(
                        "chunk {chunk}, chunk {c}: differs at {:.4}s",
                        (c * chunk + i / 2) as f32 / 48000.0
                    ),
                )?;
            }
            st.evict(c..c + 1);
        }
    }
    Ok(notes.join("; "))
}

/// Live reload across the last stage (#200): a film at volume 0.6 without stages, then
/// with one, then without again, on one soundtrack (cached and queued chunks carried
/// over), equals a fresh soundtrack each time: raw and finished audio never share a key.
pub(super) fn sound_stages_reload(gl: &Gl, dir: &Path) -> Result<String> {
    if !cfg!(feature = "sound-stages") {
        return Ok("skipped: built without the sound-stages feature".into());
    }
    let mut notes = vec![];
    sound_fixture(dir)?;
    write_echo(dir)?;
    let quiet = SOUND_MOVIE.replacen(
        "[sound]
",
        "[sound]
volume = 0.6
",
        1,
    );
    let plain = movie(dir, &quiet)?;
    let staged = movie(dir, &format!("{quiet}{}", stages_toml(false)))?;
    let chunk = 7919;
    let fresh_plain = render_sound(gl, &plain, chunk)?;
    let fresh_staged = render_sound(gl, &staged, chunk)?;
    let mut r = Renderer::new(gl.clone())?;
    let mut st = Soundtrack::with_chunk(chunk);
    for (step, (m, want)) in [
        (&plain, &fresh_plain),
        (&staged, &fresh_staged),
        (&plain, &fresh_plain),
        (&staged, &fresh_staged),
    ]
    .into_iter()
    .enumerate()
    {
        st.set_movie(&mut r, m, 48000)
            .map_err(|e| anyhow!("{e:?}"))?;
        // Stream a little first, so blocks are in flight across the next edit too.
        let deadline = Instant::now() + std::time::Duration::from_millis(2);
        st.stream(&mut r, &[0, 1, 2], 4, deadline)
            .map_err(|e| anyhow!(e))?;
        let mut got = vec![];
        for c in 0..st.total_chunks() {
            got.extend_from_slice(&st.chunk(&mut r, c).map_err(|e| anyhow!(e))?);
        }
        if let Some(i) = first_difference(&got, want) {
            sound_mismatch(
                gl,
                &mut notes,
                format!(
                    "edit {step}: differs from a fresh soundtrack at {:.4}s",
                    (i / 2) as f32 / 48000.0
                ),
            )?;
        }
    }
    st.release(&mut r);
    Ok(notes.join("; "))
}

/// A block that fails (#200) leaves the fold safe to retry: a counter stage feeds a stage
/// that traps on its sixth block. Asking again must fail the same way (the counter
/// rebuilt, not stepped twice), and an earlier chunk afterwards is still exact.
pub(super) fn sound_stages_failure(gl: &Gl, dir: &Path) -> Result<String> {
    if !cfg!(feature = "sound-stages") {
        return Ok("skipped: built without the sound-stages feature".into());
    }
    std::fs::create_dir_all(dir.join("fx"))?;
    for (name, wasm) in [("counter", COUNTER_WASM), ("trap", TRAP_WASM)] {
        std::fs::write(dir.join(format!("fx/{name}.wasm")), wasm)?;
        std::fs::write(
            dir.join(format!("fx/{name}.json")),
            r#"{ "size": 16, "inputs": 2, "outputs": 2, "ui": [] }"#,
        )?;
    }
    write(
        dir,
        &[("s.glsl", &scene("fragColor = vec4(0.0, 0.0, 0.0, 1.0);"))],
    )?;
    let m = movie(
        dir,
        r#"
fps = 30
[[sound.stage]]
id = "count"
module = "fx/counter.wasm"
on = "master"
[[sound.stage]]
id = "trap"
module = "fx/trap.wasm"
on = "master"
[[shot]]
id = "a"
scene = "s.glsl"
duration = 0.1
"#,
    )?;
    let chunk = 256; // blocks 0-1 in chunk 0, block 5 (the trap) in chunk 2
    let mut r = Renderer::new(gl.clone())?;
    let mut st = Soundtrack::with_chunk(chunk);
    st.set_movie(&mut r, &m, 48000)
        .map_err(|e| anyhow!("{e:?}"))?;
    let first = st.chunk(&mut r, 0).map_err(|e| anyhow!(e))?;
    if first
        .iter()
        .step_by(2)
        .take(256)
        .any(|&x| !(1.0..=2.0).contains(&x))
    {
        bail!("the counter's first chunk isn't blocks 1 and 2");
    }
    st.chunk(&mut r, 1).map_err(|e| anyhow!(e))?;
    for attempt in 1..=3 {
        match st.chunk(&mut r, 2) {
            Err(e) if e.contains("unreachable") || e.contains("trap") => {}
            Err(e) => bail!("attempt {attempt}: an unexpected error: {e}"),
            Ok(_) => bail!(
                "attempt {attempt}: the trapping block went through (the counter stepped twice after the failure)"
            ),
        }
    }
    // Streaming starts no block once its deadline has passed (the input here is ready
    // at once: no sound shaders, so only the deadline can stop the fold).
    let solo = movie(
        dir,
        r#"
fps = 30
[[sound.stage]]
id = "count"
module = "fx/counter.wasm"
on = "master"
[[shot]]
id = "a"
scene = "s.glsl"
duration = 0.1
"#,
    )?;
    let mut r2 = Renderer::new(gl.clone())?;
    let mut fresh = Soundtrack::with_chunk(4096);
    fresh
        .set_movie(&mut r2, &solo, 48000)
        .map_err(|e| anyhow!("{e:?}"))?;
    let past = Instant::now() - std::time::Duration::from_millis(1);
    fresh
        .stream(&mut r2, &[0], 4, past)
        .map_err(|e| anyhow!(e))?;
    if fresh.stage_blocks() != 0 {
        bail!(
            "an expired deadline still ran {} stage block(s)",
            fresh.stage_blocks()
        );
    }
    // With time left the fold goes to the worker; the chunk comes back a pass later.
    let mut done = vec![];
    let start = Instant::now();
    while done.is_empty() && start.elapsed().as_secs() < 20 {
        let later = Instant::now() + std::time::Duration::from_secs(5);
        done = fresh
            .stream(&mut r2, &[0], 4, later)
            .map_err(|e| anyhow!(e))?;
    }
    if done.len() != 1 || fresh.stage_blocks() != 4096 / 128 {
        bail!(
            "with time left, streaming ran {} blocks and finished {} chunk(s)",
            fresh.stage_blocks(),
            done.len()
        );
    }
    // A seek with an expired deadline doesn't restore either (that copies every stage's
    // memory): the fold is past chunk 0, so asking for it again would go back.
    fresh.evict(0..0);
    let (blocks, restarts) = (fresh.stage_blocks(), fresh.stage_restarts());
    let past = Instant::now() - std::time::Duration::from_millis(1);
    fresh
        .stream(&mut r2, &[0], 4, past)
        .map_err(|e| anyhow!(e))?;
    if (fresh.stage_blocks(), fresh.stage_restarts()) != (blocks, restarts) {
        bail!(
            "an expired deadline still went back ({} restarts) or ran blocks ({})",
            fresh.stage_restarts() - restarts,
            fresh.stage_blocks() - blocks
        );
    }
    // Back before the failure: exact again.
    st.evict(0..0);
    let again = st.chunk(&mut r, 0).map_err(|e| anyhow!(e))?;
    if first_difference(&again, &first).is_some() {
        bail!("chunk 0 after the failure differs from before it");
    }
    Ok(String::new())
}

const DUCK_WASM: &[u8] = include_bytes!("../../tests/films/stages/fx/duck.wasm");
const DUCK_META: &str = include_str!("../../tests/films/stages/fx/duck.json");

const LAG_WASM: &[u8] = include_bytes!("../../tests/films/stages/fx/lag.wasm");
const LAG_META: &str = include_str!("../../tests/films/stages/fx/lag.json");
const LONGLAG_WASM: &[u8] = include_bytes!("../../tests/films/stages/fx/longlag.wasm");
const LONGLAG_META: &str = include_str!("../../tests/films/stages/fx/longlag.json");

fn write_lag(dir: &Path) -> Result<()> {
    std::fs::create_dir_all(dir.join("fx"))?;
    std::fs::write(dir.join("fx/lag.wasm"), LAG_WASM)?;
    std::fs::write(dir.join("fx/lag.json"), LAG_META)?;
    std::fs::write(dir.join("fx/longlag.wasm"), LONGLAG_WASM)?;
    std::fs::write(dir.join("fx/longlag.json"), LONGLAG_META)?;
    Ok(())
}

/// Latency (`sg_latency_frames`, #200): the lag module delays by 100 frames and says
/// so, so with compensation a chain of lags is no stage at all, bit for bit: on the
/// master (with a mix shader), on a shot, on a loop film's master (over the seam), and
/// on the sfx bus before a ducker whose side-chain (the music) must be delayed to match.
pub(super) fn sound_stages_latency(gl: &Gl, dir: &Path) -> Result<String> {
    if !cfg!(feature = "sound-stages") {
        return Ok("skipped: built without the sound-stages feature".into());
    }
    let mut notes = vec![];
    sound_fixture(dir)?;
    write_lag(dir)?;
    write_duck(dir)?;
    let lag = |id: &str, on: &str| {
        format!("\n[[sound.stage]]\nid = \"{id}\"\nmodule = \"fx/lag.wasm\"\non = {on}\n")
    };
    let duck = "\n[[sound.stage]]\nid = \"duck\"\nmodule = \"fx/duck.wasm\"\non = \"sfx\"\nsidechain = \"music\"\nparams = { depth = 0.9 }\n";
    let no_mix = SOUND_MOVIE.replace("mix = \"mix.glsl\"\n", "");
    let cases = [
        (
            "master",
            format!(
                "{SOUND_MOVIE}{}{}",
                lag("l1", "\"master\""),
                lag("l2", "\"master\"")
            ),
            SOUND_MOVIE.to_string(),
        ),
        (
            "shot",
            format!("{SOUND_MOVIE}{}", lag("l", "\"b\"")),
            SOUND_MOVIE.to_string(),
        ),
        (
            "sfx bus with a side-chain after it",
            format!(
                "{no_mix}{}{}{duck}",
                lag("l1", "\"sfx\""),
                lag("l2", "\"sfx\"")
            ),
            format!("{no_mix}{duck}"),
        ),
    ];
    let mut checked = 0;
    for (what, with, without) in &cases {
        let want = render_sound(gl, &movie(dir, without)?, crate::gfx::AUDIO_BLOCK)?;
        let m = movie(dir, with)?;
        for chunk in [crate::gfx::AUDIO_BLOCK, 7919] {
            let got = render_sound(gl, &m, chunk)?;
            if let Some(i) = first_unequal(&got, &want) {
                sound_mismatch(
                    gl,
                    &mut notes,
                    format!(
                        "{what}, chunk {chunk}: compensated lag differs from no stage at {:.4}s",
                        (i / 2) as f32 / 48000.0
                    ),
                )?;
            }
            checked += 1;
        }
        if want.iter().all(|x| x.abs() < 1e-4) {
            bail!("{what}: the reference is silence");
        }
    }
    // A stage after the lag takes its keyframes and resets at its (delayed) input's
    // time: lag + a keyed, reset echo = the echo alone, run on the CPU over the input
    // shifted by the latency, blocks on the fold's grid (0, the reset + 100, the end).
    write_echo(dir)?;
    let keys = "{ keys = [[0, 0.0], [2, 1.0]] }";
    let plain = movie(dir, SOUND_MOVIE)?;
    let x = render_sound(gl, &plain, crate::gfx::AUDIO_BLOCK)?;
    let keyed = movie(
        dir,
        &format!(
            "{SOUND_MOVIE}{}\n[[sound.stage]]\nid = \"e\"\nmodule = \"fx/echo.wasm\"\non = \"master\"\nparams = {{ mix = {keys} }}\nreset = [1.0]\n",
            lag("l", "\"master\"")
        ),
    )?;
    let mix =
        crate::anim::Anim::from_toml(&toml::from_str::<toml::Value>(&format!("v = {keys}"))?["v"])?;
    let (lat, n) = (100usize, x.len() / 2);
    let mut inst = stage_instance(ECHO_WASM, ECHO_META)?;
    let mut y = vec![0.0f32; (n + lat) * 2];
    let input = |u: usize, ch: usize| {
        if u >= lat && u - lat < n {
            x[(u - lat) * 2 + ch]
        } else {
            0.0
        }
    };
    let grid = [0, 48000 + lat, n + lat];
    for w in grid.windows(2) {
        let mut b = w[0];
        while b < w[1] {
            let e = (b + crate::stage::BLOCK).min(w[1]);
            if b == 48000 + lat {
                inst.reset();
            }
            let t = ((b as i64 - lat as i64) as f64 / 48000.0) as f32;
            inst.set_param(12, mix.eval(t)[0])?;
            let block: Vec<f32> = (b..e).flat_map(|u| [input(u, 0), input(u, 1)]).collect();
            inst.process_side(&block, None, &mut y[b * 2..e * 2])?;
            b = e;
        }
    }
    let want: Vec<f32> = y[lat * 2..].iter().map(|v| v.clamp(-1.0, 1.0)).collect();
    for chunk in [crate::gfx::AUDIO_BLOCK, 7919] {
        let got = render_sound(gl, &keyed, chunk)?;
        if let Some(i) = first_unequal(&got, &want) {
            sound_mismatch(
                gl,
                &mut notes,
                format!(
                    "a keyed, reset echo after the lag, chunk {chunk}: differs from the CPU reference at {:.4}s",
                    (i / 2) as f32 / 48000.0
                ),
            )?;
        }
        checked += 1;
    }
    // A loop film: the fold reads past the seam into the next period.
    write(
        dir,
        &[(
            "music.glsl",
            "vec2 mainSound(int samp, float time) {\n  float t = float(samp % 24000) / 48000.0;\n  float s = 0.3 * exp(-25.0 * t) * sin(6.2831853 * float(samp % 160) / 160.0);\n  return vec2(s, s * 0.8);\n}\n",
        )],
    )?;
    let looped = |stages: &str| {
        movie(
            dir,
            &format!(
                "fps = 30\nloop = true\n[sound]\nmusic = \"music.glsl\"\n{stages}\n[[shot]]\nid = \"a\"\nscene = \"s.glsl\"\nduration = 0.5\n"
            ),
        )
    };
    let want = render_sound(gl, &looped("")?, crate::gfx::AUDIO_BLOCK)?;
    let m = looped(&lag("l", "\"master\""))?;
    for chunk in [crate::gfx::AUDIO_BLOCK, 7919] {
        let got = render_sound(gl, &m, chunk)?;
        if let Some(i) = first_unequal(&got, &want) {
            sound_mismatch(
                gl,
                &mut notes,
                format!(
                    "loop film, chunk {chunk}: compensated lag differs at {:.4}s",
                    (i / 2) as f32 / 48000.0
                ),
            )?;
        }
        checked += 1;
    }
    notes.insert(
        0,
        format!("{checked} renders equal their film without the lag"),
    );
    Ok(notes.join("; "))
}

/// Tails (`sg_tail_seconds`, #200): the lag promises its output forgets all but the
/// last 100 frames. With every stage on the master promising, a seek with no checkpoint
/// (budget 0) starts from `init` a tail back: a few blocks per seek, not a replay from
/// the start, and the same samples as a straight run. Two lags need both tails (a chain
/// sums them). A stage without a promise (the echo) keeps the old path.
pub(super) fn sound_stages_tail(gl: &Gl, dir: &Path) -> Result<String> {
    if !cfg!(feature = "sound-stages") {
        return Ok("skipped: built without the sound-stages feature".into());
    }
    let mut notes = vec![];
    sound_fixture(dir)?;
    write_lag(dir)?;
    write_echo(dir)?;
    let lag = |id: &str| {
        format!("\n[[sound.stage]]\nid = \"{id}\"\nmodule = \"fx/lag.wasm\"\non = \"master\"\n")
    };
    let echo = "\n[[sound.stage]]\nid = \"e\"\nmodule = \"fx/echo.wasm\"\non = \"master\"\n";
    let chunk = 7919;
    let mut per_seek = 0;
    for (what, stages, promised) in [
        ("two lags", format!("{}{}", lag("l1"), lag("l2")), true),
        ("a lag and an echo", format!("{}{echo}", lag("l1")), false),
    ] {
        let m = movie(dir, &format!("{SOUND_MOVIE}{stages}"))?;
        let straight = render_sound(gl, &m, chunk)?;
        let mut r = Renderer::new(gl.clone())?;
        let mut st = Soundtrack::with_chunk(chunk);
        st.set_stage_checkpoint_budget(0);
        st.set_movie(&mut r, &m, 48000)
            .map_err(|e| anyhow!("{e:?}"))?;
        let n = st.total_chunks();
        for c in [n - 3, 3, n / 2, 0, n - 1, n - 2] {
            let before = st.stage_blocks();
            let got = st.chunk(&mut r, c).map_err(|e| anyhow!(e))?;
            let want = &straight[c * chunk * 2..(c * chunk * 2 + got.len()).min(straight.len())];
            if let Some(i) = first_unequal(&got, want) {
                sound_mismatch(
                    gl,
                    &mut notes,
                    format!(
                        "{what}: seeking to chunk {c} differs from the straight run at {:.4}s",
                        (c * chunk + i / 2) as f32 / 48000.0
                    ),
                )?;
            }
            let ran = st.stage_blocks() - before;
            if promised {
                // The chunk, the latency (2 × 100) and the tails (2 × ≤ 101), in blocks.
                let most = (chunk + 200 + 202).div_ceil(crate::stage::BLOCK) + 3;
                if ran > most {
                    bail!("{what}: seeking to chunk {c} ran {ran} blocks, more than {most}");
                }
                per_seek = per_seek.max(ran);
            }
        }
        let cold = st.stage_cold_starts();
        match (promised, cold) {
            (true, 0) => bail!("{what}: no seek started a tail back"),
            (false, k) if k > 0 => bail!("{what}: {k} cold starts without every stage's promise"),
            _ => {}
        }
        if st.stage_checkpoint_bytes() != 0 {
            bail!("{what}: checkpoints under a budget of 0");
        }
    }
    // A seek back into an interrupted warm-up: the 6000-frame delay starts cold at
    // the block 6000 before chunk 20, streaming stops 20 blocks in, then chunk 19
    // (inside that warm-up, before the state is exact) must not reuse it.
    let m = movie(
        dir,
        &format!(
            "{SOUND_MOVIE}\n[[sound.stage]]\nid = \"long\"\nmodule = \"fx/longlag.wasm\"\non = \"master\"\n"
        ),
    )?;
    let chunk = 4096;
    let straight = render_sound(gl, &m, chunk)?;
    let mut r = Renderer::new(gl.clone())?;
    let mut st = Soundtrack::with_chunk(chunk);
    st.set_stage_checkpoint_budget(0);
    st.set_movie(&mut r, &m, 48000)
        .map_err(|e| anyhow!("{e:?}"))?;
    st.set_stage_block_limit(Some(20));
    let start = Instant::now();
    // Stream until the first job is out (its input ready), then let it come back
    // without starting another: the fold stops 20 blocks into the warm-up.
    while st.stage_jobs_away() == 0 {
        if start.elapsed().as_secs() > 20 {
            bail!("streaming chunk 20 never sent the fold to the worker");
        }
        let deadline = Instant::now() + std::time::Duration::from_secs(1);
        st.stream(&mut r, &[20], 4, deadline)
            .map_err(|e| anyhow!(e))?;
    }
    st.finish_stage_jobs().map_err(|e| anyhow!(e))?;
    if st.stage_cold_starts() != 1 || st.stage_blocks() > 20 {
        bail!(
            "the interrupted seek: {} cold starts, {} blocks (want 1 and at most 20)",
            st.stage_cold_starts(),
            st.stage_blocks()
        );
    }
    st.set_stage_block_limit(None);
    for c in [19, 20] {
        let got = st.chunk(&mut r, c).map_err(|e| anyhow!(e))?;
        let want = &straight[c * chunk * 2..c * chunk * 2 + got.len()];
        if let Some(i) = first_unequal(&got, want) {
            sound_mismatch(
                gl,
                &mut notes,
                format!(
                    "chunk {c} after an interrupted warm-up differs from the straight run at {:.4}s",
                    (c * chunk + i / 2) as f32 / 48000.0
                ),
            )?;
        }
    }
    notes.insert(0, format!("at most {per_seek} blocks per seek"));
    Ok(notes.join("; "))
}

/// Streaming folds on a worker (#200): a stream pass sends the fold out and the main
/// thread runs no stage block; the chunk comes back a pass later, equal to the blocking
/// render. A reload while a job is out: to a changed stage, the returning fold is
/// dropped (its key is stale) and the new version renders as a fresh soundtrack does;
/// to the same film, the fold comes home and goes on.
pub(super) fn sound_stages_worker(gl: &Gl, dir: &Path) -> Result<String> {
    if !cfg!(feature = "sound-stages") {
        return Ok("skipped: built without the sound-stages feature".into());
    }
    let mut notes = vec![];
    sound_fixture(dir)?;
    write_echo(dir)?;
    let echo = |feedback: f32| {
        format!(
            "{SOUND_MOVIE}\n[[sound.stage]]\nid = \"e\"\nmodule = \"fx/echo.wasm\"\non = \"master\"\nparams = {{ feedback = {feedback} }}\n"
        )
    };
    let (m1, m2) = (movie(dir, &echo(0.5))?, movie(dir, &echo(0.9))?);
    let chunk = 7919;
    let want1 = render_sound(gl, &m1, chunk)?;
    let want2 = render_sound(gl, &m2, chunk)?;
    let mut r = Renderer::new(gl.clone())?;
    let mut st = Soundtrack::with_chunk(chunk);
    st.set_movie(&mut r, &m1, 48000)
        .map_err(|e| anyhow!("{e:?}"))?;
    // Out to the worker: the pass that sends it runs no block here.
    let send = |st: &mut Soundtrack, r: &mut Renderer, c: usize| -> Result<()> {
        let start = Instant::now();
        while st.stage_jobs_away() == 0 {
            if start.elapsed().as_secs() > 20 {
                bail!("chunk {c}'s fold never went to the worker");
            }
            let before = st.stage_main_blocks();
            let deadline = Instant::now() + std::time::Duration::from_secs(1);
            st.stream(r, &[c], 4, deadline).map_err(|e| anyhow!(e))?;
            if st.stage_main_blocks() != before {
                bail!("a stream pass ran stage blocks on the main thread");
            }
        }
        Ok(())
    };
    let compare =
        |what: &str, got: &[f32], want: &[f32], notes: &mut Vec<String>| match first_unequal(
            got, want,
        ) {
            Some(i) => sound_mismatch(
                gl,
                notes,
                format!("{what} differs at {:.4}s", (i / 2) as f32 / 48000.0),
            ),
            None => Ok(()),
        };
    send(&mut st, &mut r, 0)?;
    // Streamed to the end, equal to the blocking render.
    let mut got = vec![None; st.total_chunks()];
    let start = Instant::now();
    while got.iter().any(|g| g.is_none()) {
        if start.elapsed().as_secs() > 60 {
            bail!("streaming never finished");
        }
        let wanted: Vec<usize> = (0..got.len()).filter(|&c| got[c].is_none()).collect();
        let deadline = Instant::now() + std::time::Duration::from_millis(4);
        for (c, d) in st
            .stream(&mut r, &wanted, 4, deadline)
            .map_err(|e| anyhow!(e))?
        {
            got[c] = Some(d);
        }
        if st.stage_main_blocks() != 0 {
            bail!("streaming ran stage blocks on the main thread");
        }
    }
    let streamed: Vec<f32> = got.into_iter().flat_map(|d| d.unwrap().to_vec()).collect();
    compare("streamed on the worker", &streamed, &want1, &mut notes)?;
    // A reload to a changed stage while a job is out.
    st.evict(0..0);
    send(&mut st, &mut r, 3)?;
    st.set_movie(&mut r, &m2, 48000)
        .map_err(|e| anyhow!("{e:?}"))?;
    if st.stage_jobs_away() != 0 {
        bail!("a superseded job still holds its place after a reload");
    }
    st.finish_stage_jobs().map_err(|e| anyhow!(e))?;
    let mut after = vec![];
    st.render_all(&mut r, |d| after.extend_from_slice(d))
        .map_err(|e| anyhow!(e))?;
    compare(
        "after a reload while a job was out",
        &after,
        &want2,
        &mut notes,
    )?;
    // A reload to the same film while a job is out: the fold comes home and goes on.
    st.evict(0..0);
    send(&mut st, &mut r, 5)?;
    st.set_movie(&mut r, &m2, 48000)
        .map_err(|e| anyhow!("{e:?}"))?;
    st.finish_stage_jobs().map_err(|e| anyhow!(e))?;
    let blocks = st.stage_blocks();
    let d = st.chunk(&mut r, 5).map_err(|e| anyhow!(e))?;
    compare(
        "chunk 5 after a same-film reload",
        &d,
        &want2[5 * chunk * 2..5 * chunk * 2 + d.len()],
        &mut notes,
    )?;
    if blocks == 0 {
        bail!("the fold that was out didn't come home after a reload to the same film");
    }
    // A → B → A while A's fold is out: B's fold (another module) must not stand in
    // for A's.
    write_lag(dir)?;
    let lag = movie(
        dir,
        &format!(
            "{SOUND_MOVIE}\n[[sound.stage]]\nid = \"e\"\nmodule = \"fx/lag.wasm\"\non = \"master\"\n"
        ),
    )?;
    st.evict(0..0);
    send(&mut st, &mut r, 7)?;
    st.set_movie(&mut r, &lag, 48000)
        .map_err(|e| anyhow!("{e:?}"))?;
    st.set_movie(&mut r, &m2, 48000)
        .map_err(|e| anyhow!("{e:?}"))?;
    st.finish_stage_jobs().map_err(|e| anyhow!(e))?;
    let mut back = vec![];
    st.render_all(&mut r, |d| back.extend_from_slice(d))
        .map_err(|e| anyhow!(e))?;
    compare(
        "after reloads A → B → A while A's job was out",
        &back,
        &want2,
        &mut notes,
    )?;
    notes.insert(0, "the fold streams on the worker".into());
    Ok(notes.join("; "))
}

fn write_duck(dir: &Path) -> Result<()> {
    std::fs::create_dir_all(dir.join("fx"))?;
    std::fs::write(dir.join("fx/duck.wasm"), DUCK_WASM)?;
    std::fs::write(dir.join("fx/duck.json"), DUCK_META)?;
    Ok(())
}

/// One stage run on the CPU over `input` (and its side-chain), in blocks of
/// `stage::BLOCK` from the start, its parameters set before every block as the fold
/// does: the reference for bus stages. `inst` carries the state from call to call.
fn cpu_stage(
    inst: &mut crate::stage::Instance,
    params: &[(i32, f32)],
    input: &[f32],
    side: Option<&[f32]>,
) -> Result<Vec<f32>> {
    let b = crate::stage::BLOCK * 2;
    let mut out = vec![0.0; input.len()];
    for (k, (i, o)) in input.chunks(b).zip(out.chunks_mut(b)).enumerate() {
        for &(index, v) in params {
            inst.set_param(index, v)?;
        }
        inst.process_side(i, side.map(|s| &s[k * b..k * b + i.len()]), o)?;
    }
    Ok(out)
}

fn stage_instance(wasm: &[u8], meta: &str) -> Result<crate::stage::Instance> {
    let m = crate::stage::Module::load(wasm, crate::stage::Meta::parse(meta)?)?;
    crate::stage::Instance::new(&m, 48000)
}

/// Numerically equal (so -0 and +0 agree): references are rendered by other films,
/// whose sums can turn a -0 into +0.
fn first_unequal(a: &[f32], b: &[f32]) -> Option<usize> {
    a.iter()
        .zip(b)
        .position(|(x, y)| x != y)
        .or((a.len() != b.len()).then_some(a.len().min(b.len())))
}

/// Stages on the music and sfx buses (#200): a ducker on the music keyed by the sfx
/// bus as it is (its side-chain), an echo on the sfx. Without a mix shader the output
/// is the CPU reference: duck(music, sfx) + echo(sfx), each bus rendered by a film
/// without the other. With a mix shader (look-back, look-ahead, `sfxLevel`) and a
/// master stage keyed by the music, chunk sizes, seeks and streaming agree.
pub(super) fn sound_stages_buses(gl: &Gl, dir: &Path) -> Result<String> {
    if !cfg!(feature = "sound-stages") {
        return Ok("skipped: built without the sound-stages feature".into());
    }
    let mut notes = vec![];
    sound_fixture(dir)?;
    write_echo(dir)?;
    write_duck(dir)?;
    write(
        dir,
        &[(
            "silent.glsl",
            "vec2 mainSound(int samp, float time) { return vec2(0.0); }\n",
        )],
    )?;
    let bus_stages = r#"
[[sound.stage]]
id = "duck"
module = "fx/duck.wasm"
on = "music"
sidechain = "sfx"
params = { depth = 0.9 }

[[sound.stage]]
id = "ring"
module = "fx/echo.wasm"
on = "sfx"
params = { cutoff = 3000, feedback = 0.5, mix = 0.6 }
"#;
    let no_mix = SOUND_MOVIE.replace("mix = \"mix.glsl\"\n", "");
    let staged = movie(dir, &format!("{no_mix}{bus_stages}"))?;
    let music_only = movie(
        dir,
        &no_mix.replace("sound = \"tone.glsl\"", "sound = \"silent.glsl\""),
    )?;
    let sfx_only = movie(dir, &no_mix.replace("music = \"music.glsl\"\n", ""))?;
    let got = render_sound(gl, &staged, crate::gfx::AUDIO_BLOCK)?;
    let music = render_sound(gl, &music_only, crate::gfx::AUDIO_BLOCK)?;
    let sfx = render_sound(gl, &sfx_only, crate::gfx::AUDIO_BLOCK)?;
    let ducked = cpu_stage(
        &mut stage_instance(DUCK_WASM, DUCK_META)?,
        &[(4, 0.9)],
        &music,
        Some(&sfx),
    )?;
    let rung = cpu_stage(
        &mut stage_instance(ECHO_WASM, ECHO_META)?,
        &[(4, 3000.0), (8, 0.5), (12, 0.6)],
        &sfx,
        None,
    )?;
    let want: Vec<f32> = ducked
        .iter()
        .zip(&rung)
        .map(|(a, b)| (a + b).clamp(-1.0, 1.0))
        .collect();
    if let Some(i) = first_unequal(&got, &want) {
        sound_mismatch(
            gl,
            &mut notes,
            format!(
                "bus stages differ from duck(music, sfx) + echo(sfx) on the CPU at {:.4}s",
                (i / 2) as f32 / 48000.0
            ),
        )?;
    }
    // The side-chain does something: the ducked music is quieter than the music.
    let energy = |x: &[f32]| x.iter().map(|v| v * v).sum::<f32>();
    if energy(&ducked) > 0.8 * energy(&music) {
        bail!("the side-chain hardly ducked the music");
    }

    // With the mix shader and a master stage keyed by the music bus.
    let master = r#"
[[sound.stage]]
id = "pump"
module = "fx/duck.wasm"
on = "master"
sidechain = "music"
params = { depth = 0.5 }
"#;
    let m = movie(dir, &format!("{SOUND_MOVIE}{bus_stages}{master}"))?;
    let whole = render_sound(gl, &m, crate::gfx::AUDIO_BLOCK)?;
    let plain = render_sound(gl, &sound_fixture(dir)?, crate::gfx::AUDIO_BLOCK)?;
    if first_difference(&whole, &plain).is_none() {
        bail!("the bus and master stages changed nothing under a mix shader");
    }
    for chunk in [32768, 7919, 128 * 3 + 1] {
        if let Some(i) = first_difference(&render_sound(gl, &m, chunk)?, &whole) {
            let msg = format!(
                "chunk {chunk}: bus-staged sound differs at {:.4}s",
                (i / 2) as f32 / 48000.0
            );
            sound_mismatch(gl, &mut notes, msg)?;
        }
    }
    let chunk = 7919;
    {
        let mut r = Renderer::new(gl.clone())?;
        let mut st = Soundtrack::with_chunk(chunk);
        st.set_movie(&mut r, &m, 48000)
            .map_err(|e| anyhow!("{e:?}"))?;
        let n = st.total_chunks();
        let mut order = vec![n - 1, 6, 0, n / 2, 1];
        order.extend((0..n).filter(|c| ![n - 1, 6, 0, n / 2, 1].contains(c)));
        for c in order {
            let d = st.chunk(&mut r, c).map_err(|e| anyhow!(e))?;
            let want = &whole[c * chunk * 2..(c * chunk * 2 + d.len())];
            if let Some(i) = first_difference(&d, want) {
                let msg = format!(
                    "seeking to chunk {c}: bus-staged sound differs at {:.4}s",
                    (c * chunk + i / 2) as f32 / 48000.0
                );
                sound_mismatch(gl, &mut notes, msg)?;
            }
            st.evict(c..c + 1);
        }
        for on in [
            crate::movie::StageOn::Music,
            crate::movie::StageOn::Sfx,
            crate::movie::StageOn::Master,
        ] {
            if st.stage_blocks_on(on) == 0 {
                bail!("the stages on {} never ran", on.name());
            }
        }
    }
    let mut r = Renderer::new(gl.clone())?;
    let mut st = Soundtrack::with_chunk(chunk);
    st.set_movie(&mut r, &m, 48000)
        .map_err(|e| anyhow!("{e:?}"))?;
    let n = st.total_chunks();
    let mut got: Vec<Option<Arc<Vec<f32>>>> = vec![None; n];
    let start = Instant::now();
    let mut frames = 0;
    while got.iter().any(|c| c.is_none()) {
        if start.elapsed().as_secs() > 60 {
            bail!("streaming bus-staged sound didn't finish in 60 s ({frames} frames)");
        }
        let wanted: Vec<usize> = (0..n).filter(|&c| got[c].is_none()).collect();
        let deadline = Instant::now() + std::time::Duration::from_millis(4);
        for (c, d) in st
            .stream(&mut r, &wanted, 2, deadline)
            .map_err(|e| anyhow!(e))?
        {
            got[c] = Some(d);
        }
        frames += 1;
        std::thread::sleep(std::time::Duration::from_millis(1));
    }
    if r.blocking_audio_reads != 0 {
        bail!(
            "streaming bus-staged sound waited for the GPU {} time(s)",
            r.blocking_audio_reads
        );
    }
    let streamed: Vec<f32> = got.into_iter().flat_map(|c| c.unwrap().to_vec()).collect();
    if let Some(i) = first_difference(&streamed, &whole) {
        let msg = format!(
            "streamed bus-staged sound differs at {:.4}s",
            (i / 2) as f32 / 48000.0
        );
        sound_mismatch(gl, &mut notes, msg)?;
    }
    notes.push(format!("{frames} streaming frames"));
    Ok(notes.join("; "))
}

/// A stage on the files bus (#200) in a loop film: placed audio is CPU work, so the
/// output is exactly the CPU reference, the echo over the bus played twice from cold
/// (second period: warm over the seam), alone and read by a mix shader 25 ms back;
/// chunk sizes and streaming agree.
pub(super) fn sound_stages_files(gl: &Gl, dir: &Path) -> Result<String> {
    if !cfg!(feature = "sound-stages") {
        return Ok("skipped: built without the sound-stages feature".into());
    }
    use crate::audiofile;
    let sr = 48000;
    let wav = audiofile::wav_bytes(22050, 1, &audio_signal(5));
    std::fs::write(dir.join("hit.wav"), &wav)?;
    write_echo(dir)?;
    write(
        dir,
        &[
            ("s.glsl", &scene("fragColor = vec4(0.0, 0.0, 0.0, 1.0);")),
            (
                "mix.glsl",
                "vec2 mainMix(int samp, float time) { return files(samp - 1200); }",
            ),
        ],
    )?;
    let toml = r#"
fps = 24
loop = true

[audio]
hit = { file = "hit.wav", at = 0.625, gain = 0.5 }

[[sound.stage]]
id = "ring"
module = "fx/echo.wasm"
on = "files"
params = { cutoff = 5000, feedback = 0.6, mix = 0.7 }

[[shot]]
id = "a"
scene = "s.glsl"
duration = 0.75
"#;
    let decoded = audiofile::decode(&wav)?;
    let samples = audiofile::resample(&decoded.data, decoded.rate, sr);
    for mix in [false, true] {
        let spec = if mix {
            format!("{toml}\n[sound]\nmix = \"mix.glsl\"\nmix_lookback = 0.05\n")
        } else {
            toml.to_owned()
        };
        let m = movie(dir, &spec)?;
        let n = m.sound_samples(sr);
        let mut bus = vec![0.0f32; n * 2];
        for (i, sample) in samples.iter().enumerate() {
            bus[(30000 * 2 + i) % (n * 2)] += sample * 0.5;
        }
        // The warm fold: one cold period, then the one played (blocks restart there).
        let mut inst = stage_instance(ECHO_WASM, ECHO_META)?;
        let params = [(4, 5000.0), (8, 0.6), (12, 0.7)];
        cpu_stage(&mut inst, &params, &bus, None)?;
        let mut want: Vec<f32> = cpu_stage(&mut inst, &params, &bus, None)?
            .into_iter()
            .map(|x| x.clamp(-1.0, 1.0))
            .collect();
        if mix {
            want.rotate_right(2400);
        }
        for chunk in [crate::gfx::AUDIO_BLOCK, 7919] {
            let got = render_sound(gl, &m, chunk)?;
            if let Some(i) = first_difference(&got, &want) {
                bail!(
                    "files-bus stage (mix: {mix}, chunk {chunk}) differs from the CPU reference \
                     at sample {}: {} vs {}",
                    i / 2,
                    got[i],
                    want[i]
                );
            }
        }
        let mut r = Renderer::new(gl.clone())?;
        let mut st = Soundtrack::with_chunk(7919);
        st.set_movie(&mut r, &m, sr).map_err(|e| anyhow!("{e:?}"))?;
        let mut chunks = vec![None; st.total_chunks()];
        let start = Instant::now();
        while chunks.iter().any(Option::is_none) {
            if start.elapsed().as_secs() > 15 {
                bail!("files-bus stage streaming timed out");
            }
            let wanted: Vec<_> = (0..chunks.len()).filter(|&c| chunks[c].is_none()).collect();
            for (c, d) in st
                .stream(
                    &mut r,
                    &wanted,
                    if mix { 2 } else { 0 },
                    Instant::now() + std::time::Duration::from_millis(4),
                )
                .map_err(|e| anyhow!(e))?
            {
                chunks[c] = Some(d);
            }
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
        let got: Vec<f32> = chunks
            .iter()
            .flat_map(|c| c.as_ref().unwrap().iter().copied())
            .collect();
        if let Some(i) = first_difference(&got, &want) {
            bail!(
                "streamed files-bus stage (mix: {mix}) differs at sample {}",
                i / 2
            );
        }
    }
    Ok("CPU reference, chunk sizes and streaming agree bit for bit".into())
}

const PICKY_WASM: &[u8] = include_bytes!("../../tests/films/stages/fx/picky.wasm");

/// Live reload with several places (#200, review of #225): a new version whose master
/// module fails to start at the device rate (44.1 kHz; it passed the load check at 48)
/// leaves every fold of the previous version as it was, including the music fold it
/// would have replaced first. And a place gaining stages shrinks the other folds'
/// budget shares at once: a loop film's seam checkpoint that no longer fits goes.
pub(super) fn sound_stages_reload_places(gl: &Gl, dir: &Path) -> Result<String> {
    if !cfg!(feature = "sound-stages") {
        return Ok("skipped: built without the sound-stages feature".into());
    }
    use crate::movie::StageOn;
    sound_fixture(dir)?;
    write_echo(dir)?;
    std::fs::write(dir.join("fx/counter.wasm"), COUNTER_WASM)?;
    std::fs::write(
        dir.join("fx/counter.json"),
        r#"{ "name": "counter", "size": 16, "inputs": 2, "outputs": 2, "ui": [] }"#,
    )?;
    std::fs::write(dir.join("fx/picky.wasm"), PICKY_WASM)?;
    std::fs::write(
        dir.join("fx/picky.json"),
        r#"{ "name": "picky", "size": 0, "inputs": 2, "outputs": 2, "ui": [] }"#,
    )?;
    let stage = |id: &str, module: &str, on: &str| {
        format!("\n[[sound.stage]]\nid = \"{id}\"\nmodule = \"fx/{module}.wasm\"\non = \"{on}\"\n")
    };
    let sr = 44100;
    let before = movie(
        dir,
        &format!(
            "{SOUND_MOVIE}{}{}",
            stage("m", "echo", "music"),
            stage("x", "echo", "master")
        ),
    )?;
    let broken = movie(
        dir,
        &format!(
            "{SOUND_MOVIE}{}{}",
            stage("m", "counter", "music"),
            stage("x", "picky", "master")
        ),
    )?;
    let fresh = |m: &Movie| -> Result<Vec<f32>> {
        let mut r = Renderer::new(gl.clone())?;
        let mut st = Soundtrack::with_chunk(7919);
        st.set_movie(&mut r, m, sr).map_err(|e| anyhow!("{e:?}"))?;
        let mut out = vec![];
        st.render_all(&mut r, |d| out.extend_from_slice(d))
            .map_err(|e| anyhow!(e))?;
        Ok(out)
    };
    let want = fresh(&before)?;
    let mut r = Renderer::new(gl.clone())?;
    let mut st = Soundtrack::with_chunk(7919);
    st.set_movie(&mut r, &before, sr)
        .map_err(|e| anyhow!("{e:?}"))?;
    let first = st.chunk(&mut r, 0).map_err(|e| anyhow!(e))?;
    if st.set_movie(&mut r, &broken, sr).is_ok() {
        bail!("a master module that can't start at {sr} Hz was accepted");
    }
    // The old version goes on: the rest of it, uncached, from its own folds.
    let mut got = first.to_vec();
    st.evict(0..0);
    for c in 1..st.total_chunks() {
        got.extend_from_slice(&st.chunk(&mut r, c).map_err(|e| anyhow!(e))?);
    }
    let mut notes = vec![];
    if let Some(i) = first_difference(&got, &want) {
        let msg = format!(
            "after a failed reload the previous version differs at {:.4}s",
            (i / 2) as f32 / sr as f32
        );
        sound_mismatch(gl, &mut notes, msg)?;
    }

    // Budget shares: a loop film whose music fold's seam checkpoint fits the whole
    // budget but not half of it, then a master stage too (the music fold is reused).
    write(
        dir,
        &[(
            "music.glsl",
            "vec2 mainSound(int samp, float time) {\n  float t = float(samp % 24000) / 48000.0;\n  return vec2(0.3 * exp(-25.0 * t) * sin(6.2831853 * float(samp % 160) / 160.0));\n}\n",
        )],
    )?;
    let looped = |stages: &str| {
        movie(
            dir,
            &format!(
                "fps = 30\nloop = true\n[sound]\nmusic = \"music.glsl\"\n{stages}\n[[shot]]\nid = \"a\"\nscene = \"s.glsl\"\nduration = 0.5\n"
            ),
        )
    };
    let bus = stage("m", "echo", "music");
    let budget = 100_000;
    let mut r = Renderer::new(gl.clone())?;
    let mut st = Soundtrack::with_chunk(7919);
    st.set_stage_checkpoint_budget(budget);
    st.set_movie(&mut r, &looped(&bus)?, 48000)
        .map_err(|e| anyhow!("{e:?}"))?;
    for c in 0..st.total_chunks() {
        st.chunk(&mut r, c).map_err(|e| anyhow!(e))?;
    }
    let seam = st.stage_checkpoint_bytes_on(StageOn::Music);
    if seam == 0 || seam > budget || seam <= budget / 2 {
        bail!("the test needs a seam checkpoint between half the budget and all of it: {seam}");
    }
    st.set_movie(
        &mut r,
        &looped(&format!("{bus}{}", stage("x", "echo", "master")))?,
        48000,
    )
    .map_err(|e| anyhow!("{e:?}"))?;
    let kept = st.stage_checkpoint_bytes_on(StageOn::Music);
    if kept > budget / 2 {
        bail!(
            "the music fold (reused) keeps {kept} bytes of checkpoints over its new share ({})",
            budget / 2
        );
    }
    notes.insert(
        0,
        "a failed reload keeps the old folds; shares shrink at once".into(),
    );
    Ok(notes.join("; "))
}

/// Stages on shots (#200): each listed shot's own sound runs through its own copy, in
/// the shot's time, from the first sample of its sound. Retiming the edit (shot a
/// 0.25 s longer) moves shot b's processed sound unchanged; a reset in shot seconds
/// cuts at its sample; the fold runs only over the shot's sound; a side-chain from the
/// music changes the shot only; chunk sizes, seeks and streaming agree.
pub(super) fn sound_stages_shots(gl: &Gl, dir: &Path) -> Result<String> {
    if !cfg!(feature = "sound-stages") {
        return Ok("skipped: built without the sound-stages feature".into());
    }
    use crate::movie::StageOn;
    let mut notes = vec![];
    sound_fixture(dir)?;
    write_echo(dir)?;
    write_duck(dir)?;
    // Times exact in binary, so the shifted edit moves by exactly 12000 samples.
    let film = |a: f32, music: bool, stages: &str| {
        movie(
            dir,
            &format!(
                r#"
[sound]
{}

[[shot]]
id = "a"
scene = "s.glsl"
duration = {a}
uniforms.uPitch = 1.0
sound = "tone.glsl"

[[shot]]
id = "b"
scene = "s.glsl"
duration = 1.0
uniforms.uPitch = 1.5
sound = "tone.glsl"
sound_lead = 0.25
sound_tail = 0.25
transition = {{ type = "fx/crossfade.glsl", duration = 0.5 }}

[[shot]]
id = "c"
scene = "s.glsl"
duration = 0.5
{stages}
"#,
                if music { "music = \"music.glsl\"" } else { "" }
            ),
        )
    };
    let echo = |on: &str, reset: &str| {
        format!(
            "\n[[sound.stage]]\nid = \"e\"\nmodule = \"fx/echo.wasm\"\non = {on}\nparams = {{ feedback = 0.6, mix = 0.7, cutoff = {{ keys = [[0, 500], [1, 6000]] }} }}\n{reset}\n"
        )
    };
    let staged = echo("[\"b\"]", "reset = [0.5]");
    let m1 = film(1.0, false, &staged)?;
    let m2 = film(1.25, false, &staged)?;
    let s1 = render_sound(gl, &m1, crate::gfx::AUDIO_BLOCK)?;
    let s2 = render_sound(gl, &m2, crate::gfx::AUDIO_BLOCK)?;
    let plain = render_sound(gl, &film(1.0, false, "")?, crate::gfx::AUDIO_BLOCK)?;
    if first_difference(&s1, &plain).is_none() {
        bail!("the shot stage changed nothing");
    }
    // Shot b's processed sound moves with b. Its GLSL time at shifted samples rounds
    // differently (~1e-4 for this tone), so the staged shift may differ only about as
    // much as the unstaged one does.
    let shift = 12000 * 2;
    let from = 12000 * 2; // b's sound starts at 0.25 s
    let moved = |x: &[f32], y: &[f32]| {
        x.iter()
            .enumerate()
            .skip(from)
            .zip(&y[from + shift..])
            .filter(|((k, _), _)| m1.sound_gain(0, (*k / 2) as f32 / 48000.0) == 0.0)
            .map(|((_, a), b)| (a - b).abs())
            .fold(0.0f32, f32::max)
    };
    let plain2 = render_sound(gl, &film(1.25, false, "")?, crate::gfx::AUDIO_BLOCK)?;
    let (worst, raw) = (moved(&s1, &s2), moved(&plain, &plain2));
    if worst > 3.0 * raw + 1e-6 {
        sound_mismatch(
            gl,
            &mut notes,
            format!(
                "retiming the edit changed shot b's processed sound by up to {worst} (raw: {raw})"
            ),
        )?;
    }

    // The reset at b's 0.5 s cuts there, at film 0.5 + 0.5 s = sample 48000.
    let unreset = render_sound(
        gl,
        &film(1.0, false, &echo("\"b\"", ""))?,
        crate::gfx::AUDIO_BLOCK,
    )?;
    match first_difference(&unreset, &s1) {
        Some(i) if i / 2 == 48000 => {}
        Some(i) if i / 2 < 48000 => sound_mismatch(
            gl,
            &mut notes,
            format!(
                "the shot reset at sample 48000 changed sample {} first",
                i / 2
            ),
        )?,
        Some(i) => bail!(
            "the shot reset at sample 48000 changed nothing until sample {}",
            i / 2
        ),
        None => bail!("the shot reset changed nothing"),
    }

    // Only b's sound is folded: 1.5 s from 0.25 s, blocks restarting at the reset.
    {
        let mut r = Renderer::new(gl.clone())?;
        let mut st = Soundtrack::with_chunk(crate::gfx::AUDIO_BLOCK);
        st.set_movie(&mut r, &m1, 48000)
            .map_err(|e| anyhow!("{e:?}"))?;
        st.render_all(&mut r, |_| {}).map_err(|e| anyhow!(e))?;
        let blocks = st.stage_blocks_on(StageOn::Shot(1));
        let want = 2 * 36000usize.div_ceil(128); // 0.75 s each side of the reset
        if blocks != want {
            bail!("the shot fold ran {blocks} blocks; its sound is {want}");
        }
    }

    // A side-chain from the music ducks shot b only.
    let duck = |depth: f32| {
        format!(
            "\n[[sound.stage]]\nid = \"d\"\nmodule = \"fx/duck.wasm\"\non = \"b\"\nsidechain = \"music\"\nparams = {{ depth = {depth} }}\n"
        )
    };
    let keyed = render_sound(gl, &film(1.0, true, &duck(0.9))?, crate::gfx::AUDIO_BLOCK)?;
    let flat = render_sound(gl, &film(1.0, true, &duck(0.0))?, crate::gfx::AUDIO_BLOCK)?;
    let (lo, hi) = (12000, 84000); // b's sound window
    if first_difference(&keyed[lo * 2..hi * 2], &flat[lo * 2..hi * 2]).is_none() {
        bail!("the music side-chain didn't change shot b");
    }
    if let Some(i) = first_difference(&keyed[..lo * 2], &flat[..lo * 2]).or(first_difference(
        &keyed[hi * 2..],
        &flat[hi * 2..],
    )
    .map(|i| i + hi * 2))
    {
        sound_mismatch(
            gl,
            &mut notes,
            format!(
                "shot b's side-chain changed sample {} outside its sound",
                i / 2
            ),
        )?;
    }

    // Two shots, one copy each, plus chunk sizes, seeks and streaming.
    let m = film(
        1.0,
        true,
        &format!(
            "{}{}",
            echo("[\"a\", \"b\"]", "reset = [0.5]"),
            duck(0.7).replace("\"d\"", "\"d2\"")
        ),
    )?;
    let whole = render_sound(gl, &m, crate::gfx::AUDIO_BLOCK)?;
    for chunk in [7919, 128 * 3 + 1] {
        if let Some(i) = first_difference(&render_sound(gl, &m, chunk)?, &whole) {
            let msg = format!(
                "chunk {chunk}: shot-staged sound differs at {:.4}s",
                (i / 2) as f32 / 48000.0
            );
            sound_mismatch(gl, &mut notes, msg)?;
        }
    }
    let chunk = 7919;
    {
        let mut r = Renderer::new(gl.clone())?;
        let mut st = Soundtrack::with_chunk(chunk);
        st.set_movie(&mut r, &m, 48000)
            .map_err(|e| anyhow!("{e:?}"))?;
        let n = st.total_chunks();
        let mut order = vec![n - 1, 6, 0, n / 2, 1];
        order.extend((0..n).filter(|c| ![n - 1, 6, 0, n / 2, 1].contains(c)));
        for c in order {
            let d = st.chunk(&mut r, c).map_err(|e| anyhow!(e))?;
            let want = &whole[c * chunk * 2..(c * chunk * 2 + d.len())];
            if let Some(i) = first_difference(&d, want) {
                let msg = format!(
                    "seeking to chunk {c}: shot-staged sound differs at {:.4}s",
                    (c * chunk + i / 2) as f32 / 48000.0
                );
                sound_mismatch(gl, &mut notes, msg)?;
            }
            st.evict(c..c + 1);
        }
        for i in [0, 1] {
            if st.stage_blocks_on(StageOn::Shot(i)) == 0 {
                bail!("shot {i}'s copy of the stage never ran");
            }
        }
    }
    let mut r = Renderer::new(gl.clone())?;
    let mut st = Soundtrack::with_chunk(chunk);
    st.set_movie(&mut r, &m, 48000)
        .map_err(|e| anyhow!("{e:?}"))?;
    let n = st.total_chunks();
    let mut got: Vec<Option<Arc<Vec<f32>>>> = vec![None; n];
    let start = Instant::now();
    let mut frames = 0;
    while got.iter().any(|c| c.is_none()) {
        if start.elapsed().as_secs() > 60 {
            bail!("streaming shot-staged sound didn't finish in 60 s");
        }
        let wanted: Vec<usize> = (0..n).filter(|&c| got[c].is_none()).collect();
        let deadline = Instant::now() + std::time::Duration::from_millis(4);
        for (c, d) in st
            .stream(&mut r, &wanted, 2, deadline)
            .map_err(|e| anyhow!(e))?
        {
            got[c] = Some(d);
        }
        frames += 1;
        std::thread::sleep(std::time::Duration::from_millis(1));
    }
    if r.blocking_audio_reads != 0 {
        bail!("streaming shot-staged sound waited for the GPU");
    }
    if st.stage_restarts() != 0 {
        bail!(
            "streaming in order made a shot fold go back {} time(s)",
            st.stage_restarts()
        );
    }
    let streamed: Vec<f32> = got.into_iter().flat_map(|c| c.unwrap().to_vec()).collect();
    if let Some(i) = first_difference(&streamed, &whole) {
        let msg = format!(
            "streamed shot-staged sound differs at {:.4}s",
            (i / 2) as f32 / 48000.0
        );
        sound_mismatch(gl, &mut notes, msg)?;
    }
    notes.push(format!("{frames} streaming frames"));
    Ok(notes.join("; "))
}
