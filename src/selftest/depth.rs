//! Depth and velocity outputs (#177): what layers, buffers and comps read, at
//! transitions and with sub-frames, and the old path for films without readers.

use super::*;

/// The fixture shaders. `w.glsl` writes depth `uD` and velocity `uV` (shot uniforms);
/// `n.glsl` writes neither; `pix.glsl` writes per-pixel values (`pix_want` below).
/// `pair.glsl` is a layer reading `@depth`/`@velocity` (iChannel0/1): red where they
/// match (`uD`, `uV`), green where they match (`uD2`, `uV2`). Depth must match as
/// R32F (relative 1e-6), velocity within half-float precision.
const MATCH: &str = "\
bool sgMatch(float z, vec2 v, float d, vec2 want) {
  float zw = d > 0.0 ? 1.0 / d : 0.0;
  return abs(z - zw) <= 1e-6 * abs(zw)
      && all(lessThanEqual(abs(v - want), abs(want) * 1e-3 + 1e-6));
}
";

const PIX_WANT: &str = "\
float pixD(vec2 fc) { return 1.0 + floor(fc.x) + 7.0 * floor(fc.y); }
vec2 pixV(vec2 fc) { return vec2(fc.x / 1024.0 - 0.07, -fc.y / 2048.0); }
";

fn write_fixtures(dir: &Path) -> Result<()> {
    let pair = format!(
        "{MATCH}void mainImage(out vec4 c, in vec2 fc) {{\n  ivec2 p = ivec2(fc);\n  \
         float z = texelFetch(iChannel0, p, 0).r;\n  vec2 v = texelFetch(iChannel1, p, 0).rg;\n  \
         c = vec4(sgMatch(z, v, uD, uV) ? 1.0 : 0.0, sgMatch(z, v, uD2, uV2) ? 1.0 : 0.0, 0.0, 1.0);\n}}\n"
    );
    let pix_check = format!(
        "{MATCH}{PIX_WANT}void mainImage(out vec4 c, in vec2 fc) {{\n  ivec2 p = ivec2(fc);\n  \
         bool ok = sgMatch(texelFetch(iChannel0, p, 0).r, texelFetch(iChannel1, p, 0).rg, pixD(fc), pixV(fc));\n  \
         c = vec4(ok ? 1.0 : 0.0, 0.0, 0.0, 1.0);\n}}\n"
    );
    // The layer: red = its own reading, green = the buffer's (iChannel2).
    let pix_layer = format!(
        "{MATCH}{PIX_WANT}void mainImage(out vec4 c, in vec2 fc) {{\n  ivec2 p = ivec2(fc);\n  \
         bool ok = sgMatch(texelFetch(iChannel0, p, 0).r, texelFetch(iChannel1, p, 0).rg, pixD(fc), pixV(fc));\n  \
         c = vec4(ok ? 1.0 : 0.0, texelFetch(iChannel2, p, 0).r, 0.0, 1.0);\n}}\n"
    );
    // Sub-frames: every sample's layer reads the outputs of the sample at the frame's
    // own time (iFrame / iFrameRate: all samples render frame n).
    let sub_layer = format!(
        "{MATCH}void mainImage(out vec4 c, in vec2 fc) {{\n  ivec2 p = ivec2(fc);\n  \
         float t = float(iFrame) / iFrameRate;\n  \
         float z = texelFetch(iChannel0, p, 0).r;\n  float zw = 1.0 / (1.0 + t);\n  \
         vec2 v = texelFetch(iChannel1, p, 0).rg;\n  \
         bool ok = abs(z - zw) <= 1e-5 * zw && abs(v.x - 0.1 * t) <= 1e-3 * t + 1e-5;\n  \
         c = vec4(ok ? 1.0 : 0.0, 0.0, 0.0, 1.0);\n}}\n"
    );
    write(
        dir,
        &[
            (
                "w.glsl",
                "void mainImage(out vec4 c, in vec2 fc) {\n  SG_DEPTH(uD);\n  SG_VELOCITY(uV);\n  c = vec4(0.3, 0.3, 0.3, 1.0);\n}\n",
            ),
            (
                "n.glsl",
                "void mainImage(out vec4 c, in vec2 fc) {\n  c = vec4(0.3, 0.3, 0.3, 1.0);\n}\n",
            ),
            (
                "pix.glsl",
                &format!(
                    "{PIX_WANT}void mainImage(out vec4 c, in vec2 fc) {{\n  SG_DEPTH(pixD(fc));\n  SG_VELOCITY(pixV(fc));\n  c = vec4(0.3, 0.3, 0.3, 1.0);\n}}\n"
                ),
            ),
            (
                "moving.glsl",
                "void mainImage(out vec4 c, in vec2 fc) {\n  SG_DEPTH(1.0 + iTime);\n  SG_VELOCITY(vec2(0.1 * iTime, 0.0));\n  c = vec4(0.3, 0.3, 0.3, 1.0);\n}\n",
            ),
            ("pair.glsl", &pair),
            ("pixcheck.glsl", &pix_check),
            ("pixlayer.glsl", &pix_layer),
            ("sub.glsl", &sub_layer),
            (
                "mix.glsl",
                "vec4 transition(vec2 uv) { return mix(getFromColor(uv), getToColor(uv), progress); }\n",
            ),
        ],
    )
}

/// A layer `pair.glsl` with its four expectations.
fn pair_layer(d: f32, v: [f32; 2], d2: f32, v2: [f32; 2]) -> String {
    format!(
        "[[layer]]\nid=\"chk\"\nscene=\"pair.glsl\"\nchannels=[\"@depth\", \"@velocity\"]\n\
         uniforms.uD = {d:?}\nuniforms.uV = [{:?}, {:?}]\nuniforms.uD2 = {d2:?}\n\
         uniforms.uV2 = [{:?}, {:?}]\n",
        v[0], v[1], v2[0], v2[1]
    )
}

/// Every pixel's colour is `want` (exactly: these are flags).
fn all_px(what: &str, f: &Frame, want: [u8; 3]) -> Result<()> {
    for row in 0..f.num_rows() {
        for col in 0..f.num_cols() {
            let got = px(f, col, row);
            if got[..3] != want {
                bail!(
                    "{what}: pixel ({col}, {row}) is {:?}, wanted {want:?} (red/green: the outputs \
                     matched the first/second expectation)",
                    &got[..3]
                );
            }
        }
    }
    Ok(())
}

fn sub(dir: &Path, name: &str) -> Result<PathBuf> {
    let d = dir.join(name);
    write_fixtures(&d)?;
    Ok(d)
}

/// A layer and a buffer read the scene's per-pixel depth and velocity exactly where it
/// wrote them (R32F depth stored as 1/d, RG16F velocity), in the same pixel; render
/// scale leaves velocity's value alone.
pub(super) fn depth_velocity_read(gl: &Gl, dir: &Path) -> Result<String> {
    let d = sub(dir, "exact")?;
    let m = movie(
        &d,
        "[[shot]]\nid=\"a\"\nscene=\"pix.glsl\"\nduration=1\n\
         [[buffer]]\nid=\"b\"\nscene=\"pixcheck.glsl\"\nscale=1\nformat=\"rgba32f\"\n\
         channels=[\"@depth\", \"@velocity\"]\n\
         [[layer]]\nid=\"chk\"\nscene=\"pixlayer.glsl\"\nchannels=[\"@depth\", \"@velocity\", \"@b\"]\n",
    )?;
    let mut r = renderer(gl, &m)?;
    r.set_readback(true);
    let f = shot(&mut r, &m, at_shot(0, 0.5), 1.0)?;
    all_px(
        "per-pixel outputs: layer (red), buffer (green)",
        &f,
        [255, 255, 0],
    )?;
    // Velocity is in picture heights whatever the render scale: a constant one reads
    // back unchanged at half scale.
    let d = sub(dir, "scale")?;
    let m = movie(
        &d,
        &format!(
            "[[shot]]\nid=\"a\"\nscene=\"w.glsl\"\nduration=1\nuniforms.uD = 5.0\n\
             uniforms.uV = [0.03, -0.04]\n{}",
            pair_layer(5.0, [0.03, -0.04], 5.0, [0.03, -0.04])
        ),
    )?;
    let mut r = renderer(gl, &m)?;
    r.set_readback(true);
    let f = shot(&mut r, &m, at_shot(0, 0.5), 0.5)?;
    all_px("constant outputs at render scale 0.5", &f, [255, 255, 0])?;
    Ok("a layer and a buffer read them exactly; render scale changes nothing".into())
}

/// A scene that never calls the macros, and a comp channel whose comp writes nothing,
/// read the defaults (0: infinitely far, still).
pub(super) fn depth_velocity_defaults(gl: &Gl, dir: &Path) -> Result<String> {
    let d = sub(dir, "defaults")?;
    write(
        &d,
        &[(
            "c.toml",
            "[[shot]]\nid=\"q\"\nscene=\"n.glsl\"\nduration=1\n",
        )],
    )?;
    let m = movie(
        &d,
        &format!(
            "[comps]\nc = \"c.toml\"\n[[shot]]\nid=\"a\"\nscene=\"n.glsl\"\nduration=1\n{}\
             [[layer]]\nid=\"cc\"\nscene=\"pair.glsl\"\nchannels=[\"@c.depth\", \"@c.velocity\"]\n\
             uniforms.uD = 0.0\nuniforms.uV = [0.0, 0.0]\nuniforms.uD2 = 0.0\nuniforms.uV2 = [0.0, 0.0]\n",
            pair_layer(0.0, [0.0, 0.0], 0.0, [0.0, 0.0])
        ),
    )?;
    let mut r = renderer(gl, &m)?;
    r.set_readback(true);
    let f = shot(&mut r, &m, at_shot(0, 0.5), 1.0)?;
    all_px(
        "unwritten outputs (the scene's, then a comp's)",
        &f,
        [255, 255, 0],
    )?;
    Ok("unwritten outputs read zeros".into())
}

/// At a transition the outputs are the outgoing shot's until progress 0.5, then the
/// incoming one's; a frozen outgoing shot keeps its depth with zero velocity.
pub(super) fn depth_velocity_transitions(gl: &Gl, dir: &Path) -> Result<String> {
    let film = |name: &str, freeze: bool, layer: String| -> Result<Movie> {
        let d = sub(dir, name)?;
        movie(
            &d,
            &format!(
                "[[shot]]\nid=\"a\"\nscene=\"w.glsl\"\nduration=1\nuniforms.uD = 2.0\n\
                 uniforms.uV = [0.1, 0.0]\n\
                 [[shot]]\nid=\"b\"\nscene=\"w.glsl\"\nduration=1\nuniforms.uD = 4.0\n\
                 uniforms.uV = [0.0, -0.2]\n\
                 transition = {{ type = \"mix.glsl\", duration = 0.8, freeze = {freeze} }}\n{layer}"
            ),
        )
    };
    let at = |progress: f32| At::Transition {
        from: 0,
        to: 1,
        from_local: 0.2 + 0.8 * progress,
        to_local: 0.8 * progress,
        progress,
    };
    let m = film(
        "switch",
        false,
        pair_layer(2.0, [0.1, 0.0], 4.0, [0.0, -0.2]),
    )?;
    let mut r = renderer(gl, &m)?;
    r.set_readback(true);
    for (p, want) in [
        (0.1, [255, 0, 0]),
        (0.49, [255, 0, 0]),
        (0.5, [0, 255, 0]),
        (0.9, [0, 255, 0]),
    ] {
        let f = shot(&mut r, &m, at(p), 1.0)?;
        all_px(
            &format!("transition at progress {p} (red: outgoing, green: incoming)"),
            &f,
            want,
        )?;
    }
    let m = film("freeze", true, pair_layer(2.0, [0.0, 0.0], 2.0, [0.1, 0.0]))?;
    let mut r = renderer(gl, &m)?;
    r.set_readback(true);
    for p in [0.2, 0.4] {
        let f = shot(&mut r, &m, at(p), 1.0)?;
        all_px(
            &format!("frozen outgoing shot at progress {p} (red: still, green: moving)"),
            &f,
            [255, 0, 0],
        )?;
    }
    Ok("switch at 0.5; a frozen shot stands still".into())
}

/// With sub-frames, every sample's layers read the outputs of the sample nearest the
/// frame's time (here the middle one of five, at the frame time itself).
pub(super) fn depth_velocity_subframes(gl: &Gl, dir: &Path) -> Result<String> {
    let d = sub(dir, "subframes")?;
    let m = movie(
        &d,
        "fps = 30\nsubframes = 5\nshutter = 270\n\
         [[shot]]\nid=\"a\"\nscene=\"moving.glsl\"\nduration=1\n\
         [[layer]]\nid=\"chk\"\nscene=\"sub.glsl\"\nchannels=[\"@depth\", \"@velocity\"]\n",
    )?;
    let mut r = renderer(gl, &m)?;
    r.set_readback(true);
    r.set_motion_blur(true);
    for n in [3, 17] {
        r.render(&m, W, H, &FrameInfo::frame(&m, n), true)
            .ok_or_else(|| anyhow!("nothing rendered at frame {n}"))?;
        let f = r.read_output().ok_or_else(|| anyhow!("no output"))?;
        all_px(
            &format!("frame {n}: every sample reads the nearest sample's outputs"),
            &f,
            [255, 0, 0],
        )?;
    }
    if r.aux_sets() == 0 {
        bail!("no output sets held for a blurred frame whose outputs are read");
    }
    Ok("five samples read the middle one's".into())
}

/// A comp shot passes its comp's outputs through to the film's layers; `@<comp>.depth`
/// on a layer reads a comp instance's.
pub(super) fn depth_velocity_comps(gl: &Gl, dir: &Path) -> Result<String> {
    let comp = "[[shot]]\nid=\"q\"\nscene=\"w.glsl\"\nduration=2\nuniforms.uD = 3.0\n\
                uniforms.uV = [0.05, 0.02]\n";
    let d = sub(dir, "shot")?;
    write(&d, &[("c.toml", comp)])?;
    let m = movie(
        &d,
        &format!(
            "[comps]\nc = \"c.toml\"\n[[shot]]\nid=\"a\"\ncomp=\"c\"\nduration=1\n\
             [[shot]]\nid=\"b\"\nscene=\"w.glsl\"\nduration=1\nuniforms.uD = 3.0\n\
             uniforms.uV = [0.05, 0.02]\n{}",
            pair_layer(3.0, [0.05, 0.02], 3.0, [0.05, 0.02])
        ),
    )?;
    let mut r = renderer(gl, &m)?;
    r.set_readback(true);
    let f = shot(&mut r, &m, at_shot(0, 0.5), 1.0)?;
    all_px("a comp shot's outputs", &f, [255, 255, 0])?;
    // Once the comp isn't shown, its instance's outputs go (its sequence's scratch
    // set stays, like its colour targets).
    let shown = r.aux_sets();
    shot(&mut r, &m, at_shot(1, 0.5), 1.0)?;
    if r.aux_sets() + 1 != shown {
        bail!(
            "after the comp shot: {} output sets held, wanted {} (the instance's freed)",
            r.aux_sets(),
            shown - 1
        );
    }
    let d = sub(dir, "channel")?;
    write(&d, &[("c.toml", comp)])?;
    let m = movie(
        &d,
        "[comps]\nc = \"c.toml\"\n[[shot]]\nid=\"a\"\nscene=\"n.glsl\"\nduration=1\n\
         [[layer]]\nid=\"chk\"\nscene=\"pair.glsl\"\nchannels=[\"@c.depth\", \"@c.velocity\"]\n\
         uniforms.uD = 3.0\nuniforms.uV = [0.05, 0.02]\nuniforms.uD2 = 3.0\n\
         uniforms.uV2 = [0.05, 0.02]\n",
    )?;
    if m.aux.any() || !m.comps[0].movie.aux.any() {
        bail!(
            "@c.depth should turn on the comp's outputs only (film {:?}, comp {:?})",
            m.aux,
            m.comps[0].movie.aux
        );
    }
    let mut r = renderer(gl, &m)?;
    r.set_readback(true);
    let f = shot(&mut r, &m, at_shot(0, 0.5), 1.0)?;
    all_px("@c.depth / @c.velocity on a layer", &f, [255, 255, 0])?;
    Ok("comp shots pass them through; @<comp>.depth reads the comp's".into())
}

/// Films where nothing reads the outputs take the old path: the same passes, and no
/// output targets, also after an edit that read them and then stopped.
pub(super) fn depth_velocity_old_path(gl: &Gl, dir: &Path) -> Result<String> {
    let film = |name: &str, channels: &str| -> Result<Movie> {
        let d = sub(dir, name)?;
        movie(
            &d,
            &format!(
                "[[shot]]\nid=\"a\"\nscene=\"w.glsl\"\nduration=1\nuniforms.uD = 2.0\n\
                 uniforms.uV = [0.1, 0.0]\n\
                 [[layer]]\nid=\"chk\"\nscene=\"pair.glsl\"\nchannels={channels}\n\
                 uniforms.uD = 2.0\nuniforms.uV = [0.1, 0.0]\nuniforms.uD2 = 2.0\n\
                 uniforms.uV2 = [0.1, 0.0]\n"
            ),
        )
    };
    let plain = film("plain", "[]")?;
    let reads = film("reads", "[\"@depth\", \"@velocity\"]")?;
    let mut r = renderer(gl, &plain)?;
    r.set_readback(true);
    let frame = |r: &mut Renderer, m: &Movie| -> Result<(usize, usize)> {
        let (s0, c0) = (r.scene_draws, r.composite_passes);
        shot(r, m, at_shot(0, 0.5), 1.0)?;
        Ok((r.scene_draws - s0, r.composite_passes - c0))
    };
    // A shot and one layer: the scene and the layer; the picture copy, the over pass
    // and the final copy.
    let old = (2, 3);
    let got = frame(&mut r, &plain)?;
    if got != old || r.aux_sets() != 0 {
        bail!(
            "without readers: (scene draws, composite passes) {got:?}, wanted {old:?}; {} output \
             sets held, wanted 0",
            r.aux_sets()
        );
    }
    r.set_movie(&reads).map_err(|e| anyhow!("{e:?}"))?;
    let with = frame(&mut r, &reads)?;
    if with != (2, 4) || r.aux_sets() == 0 {
        bail!(
            "with @depth read: {with:?}, wanted (2, 4) (one output copy), and output sets ({} held)",
            r.aux_sets()
        );
    }
    r.set_movie(&plain).map_err(|e| anyhow!("{e:?}"))?;
    let back = frame(&mut r, &plain)?;
    if back != old || r.aux_sets() != 0 {
        bail!(
            "after the readers went: {back:?}, wanted {old:?}; {} output sets still held",
            r.aux_sets()
        );
    }
    // An edit that starts reading them: until the scene's new program (with outputs)
    // is ready, the previous one stands in, and its outputs read the defaults, never
    // undefined values.
    let reads0 = movie(
        &sub(dir, "reads0")?,
        &format!(
            "[[shot]]\nid=\"a\"\nscene=\"w.glsl\"\nduration=1\nuniforms.uD = 2.0\n\
             uniforms.uV = [0.1, 0.0]\n{}",
            pair_layer(2.0, [0.1, 0.0], 0.0, [0.0, 0.0])
        ),
    )?;
    let mut r = renderer(gl, &plain)?;
    r.set_readback(true);
    shot(&mut r, &plain, at_shot(0, 0.5), 1.0)?;
    r.set_movie(&reads0).map_err(|e| anyhow!("{e:?}"))?;
    let mut stood_in = 0;
    for _ in 0..200 {
        let before = r.aux_fallback_clears;
        if r.render(&reads0, W, H, &info(0.5, 1.0), false).is_some() {
            let f = r.read_output().ok_or_else(|| anyhow!("no output"))?;
            if r.aux_fallback_clears > before {
                stood_in += 1;
                all_px(
                    "outputs while the old scene stands in (green: defaults)",
                    &f,
                    [0, 255, 0],
                )?;
            } else {
                all_px("outputs once the new scene is ready (red)", &f, [255, 0, 0])?;
                break;
            }
        }
        r.pump(&reads0, 0.5, false);
        std::thread::sleep(std::time::Duration::from_millis(1));
    }
    Ok(format!(
        "same passes, no output targets without readers; {stood_in} frame(s) with the old scene \
         read the defaults"
    ))
}
