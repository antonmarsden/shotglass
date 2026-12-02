//! Renderer basics: transitions, scale, strips, readback, YUV, errors, program cache, GL objects.

use super::*;

/// What the driver actually compiled: pictures and sound report `__VERSION__`, which
/// the driver sets from the `#version` line the harness emitted.
pub(super) fn version_line(gl: &Gl, dir: &Path) -> Result<String> {
    write(
        dir,
        &[
            (
                "v.glsl",
                &scene("fragColor = vec4(float(__VERSION__) / 1000.0, 0.0, 0.0, 1.0);"),
            ),
            (
                "music.glsl",
                "vec2 mainSound(int samp, float time) {\n  return vec2(float(__VERSION__) / 1000.0);\n}\n",
            ),
        ],
    )?;
    let film = |glsl: Option<u32>| -> Result<Movie> {
        let line = glsl.map_or(String::new(), |v| format!("glsl = \"{v}\"\n"));
        movie(
            dir,
            &format!(
                "{line}[sound]\nmusic = \"music.glsl\"\n[[shot]]\nid=\"v\"\nscene=\"v.glsl\"\nduration=0.1\n"
            ),
        )
    };
    // What the driver compiled each part as (picture, sound), or why it refused the film.
    let compiled = |m: &Movie| -> Result<std::result::Result<(u32, u32), String>> {
        let mut r = Renderer::new(gl.clone())?;
        r.set_cache_dir(None);
        if let Err(e) = r.load_all(m) {
            return Ok(Err(e.iter().map(|e| e.to_string()).collect()));
        }
        let f = shot(
            &mut r,
            m,
            At::Shot {
                shot: 0,
                local: 0.0,
            },
            1.0,
        )?;
        let picture = (px(&f, W as usize / 2, H as usize / 2)[0] as f32 / 255.0 * 1000.0).round();
        let mut st = Soundtrack::new();
        if let Err(e) = st.set_movie(&mut r, m, 48000) {
            return Ok(Err(e.iter().map(|e| e.to_string()).collect()));
        }
        let mut first = None;
        st.render_all(&mut r, |d| {
            first.get_or_insert(d[0]);
        })
        .map_err(|e| anyhow!(e))?;
        let sound = (first.ok_or_else(|| anyhow!("no sound"))? * 1000.0).round();
        Ok(Ok((picture as u32, sound as u32)))
    };
    // 8-bit colour carries the version to within ±2 (4 per step); sound is exact.
    let near = |got: u32, want: u32| got.abs_diff(want) <= 2;
    let probe = Renderer::new(gl.clone())?;
    let driver = probe.driver;
    drop(probe);

    let baseline = if driver.es { 300 } else { 330 };
    let (p, snd) = compiled(&film(None)?)?.map_err(|e| anyhow!("baseline film refused: {e}"))?;
    if !near(p, baseline) || snd != baseline {
        bail!(
            "a film without `glsl` compiled as {p} (picture) / {snd} (sound), want {baseline} \
             on this GLSL {} driver",
            driver.max
        );
    }
    let mut notes = vec![format!("baseline {baseline}")];
    for v in [410, 430] {
        let got = compiled(&film(Some(v))?)?;
        let possible = !driver.es && driver.max >= v;
        match (possible, got) {
            (true, Ok((p, snd))) if near(p, v) && snd == v => notes.push(format!("{v} ok")),
            (true, Ok((p, snd))) => {
                bail!("glsl = \"{v}\" compiled as {p} (picture) / {snd} (sound)")
            }
            (true, Err(e)) => bail!(
                "glsl = \"{v}\" refused on a GLSL {} driver: {e}",
                driver.max
            ),
            (false, Ok(_)) => bail!("glsl = \"{v}\" accepted on a GLSL {} driver", driver.max),
            (false, Err(e)) if e.contains("glsl") => notes.push(format!("{v} refused")),
            (false, Err(e)) => bail!("glsl = \"{v}\" refused without saying why: {e}"),
        }
    }
    Ok(notes.join(", "))
}

pub(super) fn transition_endpoints(gl: &Gl, dir: &Path) -> Result<String> {
    write(
        dir,
        &[
            ("a.glsl", &scene("fragColor = vec4(uv.x, uv.y, 0.25, 1.0);")),
            (
                "b.glsl",
                &scene("fragColor = vec4(0.9 - uv.y, 0.3, uv.x * 0.8, 1.0);"),
            ),
        ],
    )?;
    let kinds = [
        ("fx/crossfade.glsl", ""),
        ("fx/wipe.glsl", ""),
        ("fx/wipe.glsl", "params = { direction = [-0.4, 1.0] }, "),
        (
            "fx/wipe.glsl",
            "params = { direction = [0.0, -1.0], softness = 0.2 }, ",
        ),
    ];
    for (kind, params) in kinds {
        let m = movie(
            dir,
            &format!(
                "[[shot]]\nid=\"a\"\nscene=\"a.glsl\"\nduration=3\n[[shot]]\nid=\"b\"\nscene=\"b.glsl\"\nduration=3\n\
                 transition = {{ type = \"{kind}\", {params}duration = 1 }}\n"
            ),
        )?;
        let mut r = renderer(gl, &m)?;
        let a = shot(
            &mut r,
            &m,
            At::Shot {
                shot: 0,
                local: 2.0,
            },
            1.0,
        )?;
        let b = shot(
            &mut r,
            &m,
            At::Shot {
                shot: 1,
                local: 0.0,
            },
            1.0,
        )?;
        let tr = |p| At::Transition {
            from: 0,
            to: 1,
            from_local: 2.0,
            to_local: 0.0,
            progress: p,
        };
        let p0 = shot(&mut r, &m, tr(0.0), 1.0)?;
        let p1 = shot(&mut r, &m, tr(1.0), 1.0)?;
        // A pixel can sit exactly on a wipe's edge: allow a handful.
        expect_same(&format!("{kind} {params}at progress 0"), &p0, &a, 2, 0.002)?;
        expect_same(&format!("{kind} {params}at progress 1"), &p1, &b, 2, 0.002)?;
    }
    Ok(format!("{} variants", kinds.len()))
}

pub(super) fn crossfade_and_freeze(gl: &Gl, dir: &Path) -> Result<String> {
    write(
        dir,
        &[
            (
                "a.glsl",
                &scene("fragColor = vec4(fract(iTime * 0.37), 0.5 * uv.x, 0.2, 1.0);"),
            ),
            (
                "b.glsl",
                &scene("fragColor = vec4(0.1, fract(iTime * 0.23), 0.7 * uv.y, 1.0);"),
            ),
        ],
    )?;
    for freeze in [false, true] {
        let m = movie(
            dir,
            &format!(
                "[[shot]]\nid=\"a\"\nscene=\"a.glsl\"\nduration=3\n[[shot]]\nid=\"b\"\nscene=\"b.glsl\"\nduration=3\n\
                 transition = {{ type = \"fx/crossfade.glsl\", duration = 1, ease = \"linear\", freeze = {freeze} }}\n"
            ),
        )?;
        let mut r = renderer(gl, &m)?;
        // B starts at 2.0; at 2.5 the crossfade is half way.
        let a_local = if freeze { 2.0 } else { 2.5 };
        let a = shot(
            &mut r,
            &m,
            At::Shot {
                shot: 0,
                local: a_local,
            },
            1.0,
        )?;
        let b = shot(
            &mut r,
            &m,
            At::Shot {
                shot: 1,
                local: 0.5,
            },
            1.0,
        )?;
        let got = shot(&mut r, &m, m.at(2.5), 1.0)?;
        let mut expected = a.clone();
        for (e, y) in expected.cells_mut().zip(b.cells()) {
            for c in 0..4 {
                e[c] = ((e[c] as f32 + y[c] as f32) * 0.5).round() as u8;
            }
        }
        expect_same(
            if freeze {
                "frozen crossfade"
            } else {
                "live crossfade"
            },
            &got,
            &expected,
            2,
            0.0,
        )?;
    }
    Ok(String::new())
}

pub(super) fn render_scale_edges(gl: &Gl, dir: &Path) -> Result<String> {
    write(
        dir,
        &[
            ("a.glsl", &scene("fragColor = vec4(0.8, 0.2, 0.4, 1.0);")),
            ("b.glsl", &scene("fragColor = vec4(0.1, 0.6, 0.3, 1.0);")),
        ],
    )?;
    let m = movie(
        dir,
        "[[shot]]\nid=\"a\"\nscene=\"a.glsl\"\nduration=3\n[[shot]]\nid=\"b\"\nscene=\"b.glsl\"\nduration=3\n\
         transition = { type = \"fx/crossfade.glsl\", duration = 1, ease = \"linear\" }\n",
    )?;
    let mut r = renderer(gl, &m)?;
    let solid = |c: [f32; 3]| -> Frame {
        let q = |x: f32| (x * 255.0).round() as u8;
        Frame::init(W as usize, H as usize, [q(c[0]), q(c[1]), q(c[2]), 255])
    };
    for scale in [0.77, 0.5, 0.35] {
        let a = shot(
            &mut r,
            &m,
            At::Shot {
                shot: 0,
                local: 1.0,
            },
            scale,
        )?;
        expect_same(
            &format!("shot at scale {scale}"),
            &a,
            &solid([0.8, 0.2, 0.4]),
            2,
            0.0,
        )?;
        let mid = shot(&mut r, &m, m.at(2.5), scale)?;
        expect_same(
            &format!("transition at scale {scale}"),
            &mid,
            &solid([0.45, 0.4, 0.35]),
            2,
            0.0,
        )?;
    }
    Ok(String::new())
}

pub(super) fn tiled_drawing(gl: &Gl, dir: &Path) -> Result<String> {
    // The strip count is pinned (otherwise the GPU timer puts it back to 1 on the
    // next frame and nothing is tested), the picture changes with time, and every
    // tiled frame is drawn over a different one: a strip the driver skips shows up as
    // stale pixels instead of hiding behind an identical previous frame. (The Apple
    // Software Renderer dropped parts of scissored strips at 320x180 with 40 and 64
    // strips: the demo's golden strip showed rows from the frame before.)
    write(
        dir,
        &[(
            "s.glsl",
            // Derivatives too: odd strip origins regroup 2×2 quads (dFdy changes on
            // the Apple Software Renderer), so strips must start on even rows.
            &scene(
                "float s = sin(uv.y * 40.0 + iTime) * 0.5 + 0.5; \
                 float d = clamp(abs(dFdy(s * s)) * 20.0 + fwidth(uv.x * uv.y) * 10.0, 0.0, 1.0); \
                 fragColor = vec4(uv.x, d, fract(uv.x * 7.0 + uv.y * 3.0 + iTime), 1.0);",
            ),
        )],
    )?;
    let m = movie(
        dir,
        "[[shot]]
id=\"a\"
scene=\"s.glsl\"
duration=2
",
    )?;
    let mut r = renderer(gl, &m)?;
    let draw = |r: &mut Renderer, (w, h): (i32, i32), tiles: u32, local: f32, scale: f32| {
        r.set_tiles(Some(tiles));
        let t = m.shots[0].start + local;
        r.render_at(&m, w, h, &info(t, scale), At::Shot { shot: 0, local }, true)
            .ok_or_else(|| anyhow!("nothing rendered"))?;
        r.read_output().ok_or_else(|| anyhow!("no output"))
    };
    for size in [(W, H), (320, 180)] {
        for scale in [1.0, 0.6] {
            let want = draw(&mut r, size, 1, 0.5, scale)?;
            for tiles in [2, 7, 40, 64] {
                draw(&mut r, size, 1, 1.25, scale)?;
                let got = draw(&mut r, size, tiles, 0.5, scale)?;
                expect_same(
                    &format!("{tiles} strips at {}x{} scale {scale}", size.0, size.1),
                    &got,
                    &want,
                    0,
                    0.0,
                )?;
            }
        }
    }
    r.set_tiles(None);
    Ok(String::new())
}

/// The export's YUV pass (#116) against the CPU reference (`yuv::reference`, itself
/// pinned to BT.709 limited-range values by unit tests), at 10 and 8 bits, flipped and
/// plain outputs, through the pipelined loop the export uses: frames come out in
/// order, and the loop waits on the GPU only when its ring is full (on a fast driver,
/// never before the final drain).
pub(super) fn yuv_pass(gl: &Gl, dir: &Path) -> Result<String> {
    use crate::yuv::{YuvReader, reference, samples};
    // Hard colours in the corners (red, blue, white, black), gradients elsewhere, a
    // one-pixel red column at x = 0 for chroma siting, and a different picture each
    // frame, so a stale or reordered frame can't pass.
    write(
        dir,
        &[(
            "a.glsl",
            &scene(
                "vec2 p = floor(fragCoord);\n  \
                 fragColor = vec4(fract(uv.x * 3.0 + float(iFrame) * 0.1), uv.y, fract(p.x * 0.37 + p.y * 0.11), 1.0);\n  \
                 if (p.x < 8.0 && p.y < 8.0) fragColor = vec4(1.0, 0.0, 0.0, 1.0);\n  \
                 if (p.x >= iResolution.x - 8.0 && p.y < 8.0) fragColor = vec4(0.0, 0.0, 1.0, 1.0);\n  \
                 if (p.x < 8.0 && p.y >= iResolution.y - 8.0) fragColor = vec4(1.0);\n  \
                 if (p.x >= iResolution.x - 8.0 && p.y >= iResolution.y - 8.0) fragColor = vec4(0.0, 0.0, 0.0, 1.0);\n  \
                 if (p.x == 0.0 && p.y > 20.0 && p.y < 40.0) fragColor = vec4(1.0, 0.0, 0.0, 1.0);",
            ),
        )],
    )?;
    let m = movie(dir, "[[shot]]\nid=\"a\"\nscene=\"a.glsl\"\nduration=1\n")?;
    let (w, h) = (W as usize, H as usize);
    let frames = 12u64;
    let cancel = std::sync::atomic::AtomicBool::new(false);
    let mut notes = vec![];
    for (depth, flipped) in [(10u8, true), (8, false)] {
        let mut r = renderer(gl, &m)?;
        r.set_readback(flipped);
        let mut want = vec![];
        for n in 0..frames {
            r.render(&m, W, H, &FrameInfo::frame(&m, n), true)
                .ok_or_else(|| anyhow!("frame {n} didn't render"))?;
            want.push(reference(&r.read_output().unwrap(), depth));
        }
        let mut reader = YuvReader::new(&r, w, h, depth, 4)?;
        let mut next = 0;
        let mut off_by_one = 0;
        crate::export::render_yuv(
            &mut r,
            &m,
            (w, h),
            0..frames,
            &mut reader,
            &cancel,
            |rd, f| {
                if f.n != next {
                    bail!("{depth}-bit: got frame {} when expecting {next}", f.n);
                }
                let got = samples(&f.data, depth);
                let want = &want[f.n as usize];
                if got.len() != want.len() {
                    bail!("{depth}-bit: {} samples, want {}", got.len(), want.len());
                }
                for (i, (g, e)) in got.iter().zip(want).enumerate() {
                    let d = g.abs_diff(*e);
                    if d > 1 {
                        let plane = if i < w * h { "Y" } else { "CbCr" };
                        bail!(
                            "{depth}-bit, {}: frame {}, {plane} sample {i}: {g}, want {e}",
                            if flipped {
                                "flipped output"
                            } else {
                                "plain output"
                            },
                            f.n
                        );
                    }
                    off_by_one += d as usize;
                }
                rd.recycle(f.data);
                next += 1;
                Ok(())
            },
        )?;
        if next != frames {
            bail!("{depth}-bit: {next} of {frames} frames came out");
        }
        // The corners are exact: no rounding ties there.
        let got = {
            let mut reader = YuvReader::new(&r, w, h, depth, 1)?;
            let tex = r
                .render(&m, W, H, &FrameInfo::frame(&m, 0), true)
                .ok_or_else(|| anyhow!("frame 0 didn't render"))?;
            reader.submit(&r, tex, 0)?;
            samples(&reader.collect(true)?.unwrap().data, depth)
        };
        let y = |x: usize, yy: usize| got[yy * w + x];
        let corners = [
            // fragCoord.y = 0 is the bottom row: red and blue are at the bottom.
            ("red", y(2, h - 3), if depth == 10 { 250 } else { 63 }),
            ("blue", y(w - 3, h - 3), if depth == 10 { 127 } else { 32 }),
            ("white", y(2, 2), if depth == 10 { 940 } else { 235 }),
            ("black", y(w - 3, 2), if depth == 10 { 64 } else { 16 }),
        ];
        for (what, g, e) in corners {
            if g != e {
                bail!("{depth}-bit {what} Y = {g}, want {e}");
            }
        }
        // The last chroma row (bottom), Cr, column 1 (centred on luma column 2).
        let cr_red = got[w * h + (h / 2 - 1) * w + w / 2 + 1];
        if cr_red != if depth == 10 { 960 } else { 240 } {
            bail!("{depth}-bit red Cr = {cr_red}");
        }
        notes.push(format!(
            "{depth}-bit: {} waits, {off_by_one} samples off by one",
            reader.waits
        ));
        if reader.waits > 4 {
            bail!(
                "{depth}-bit: the loop waited for the GPU {} times in {frames} frames (ring of 4)",
                reader.waits
            );
        }
    }
    Ok(notes.join("; "))
}

pub(super) fn readback_into(gl: &Gl, dir: &Path) -> Result<String> {
    // Top and bottom differ, so an upside-down readback can't pass.
    write(
        dir,
        &[
            (
                "a.glsl",
                &scene(
                    "fragColor = vec4(uv.x, uv.y * uv.y, fract(uv.x * 5.0 + uv.y * 11.0), 1.0);",
                ),
            ),
            (
                "b.glsl",
                &scene("fragColor = vec4(1.0 - uv.y, 0.3, uv.x * uv.y, 1.0);"),
            ),
        ],
    )?;
    let m = movie(
        dir,
        "[[shot]]\nid=\"a\"\nscene=\"a.glsl\"\nduration=2\n[[shot]]\nid=\"b\"\nscene=\"b.glsl\"\nduration=2\n\
         transition = { type = \"fx/wipe.glsl\", duration = 1 }\n",
    )?;
    let defaults = [4, 0, 0, 0, 0];
    let mut plain = renderer(gl, &m)?;
    let mut flipped = renderer(gl, &m)?;
    flipped.set_readback(true);
    if plain.pack_state() != defaults {
        bail!(
            "pack state isn't the default before any readback: {:?}",
            plain.pack_state()
        );
    }
    let (dw, dh) = (W as usize + 37, H as usize + 23);
    let bg = Frame::init(dw, dh, [7, 8, 9, 10]);
    let mut notes = 0;
    // A plain shot (copy pass) and a mid-wipe transition (transition pass).
    for (what, at) in [("shot", m.at(0.5)), ("transition", m.at(1.5))] {
        let want_frame = shot(&mut plain, &m, at, 1.0)?;
        for (x, y) in [(0, 0), (13, 11), (37, 23)] {
            let mut want = bg.clone();
            want.view_mut((x, y), (x + W as usize, y + H as usize))
                .copy_from_toodee(&want_frame);
            for (name, r) in [("plain", &mut plain), ("flipped composite", &mut flipped)] {
                r.render_at(&m, W, H, &info(at_time(&m, at), 1.0), at, true)
                    .ok_or_else(|| anyhow!("nothing rendered"))?;
                let mut dst = bg.clone();
                let junk = dirty_pack_state(gl)?;
                r.read_output_into(&mut dst, (x, y));
                let state = r.pack_state();
                unsafe { gl.free_buffer(junk) };
                let window = (x, y, x + W as usize, y + H as usize);
                if dst.view((window.0, window.1), (window.2, window.3)) != want_frame {
                    bail!("{what}, {name}, at ({x}, {y}): the window differs from read_output");
                }
                if dst != want {
                    bail!("{what}, {name}, at ({x}, {y}): pixels outside the window changed");
                }
                if state != defaults {
                    bail!("{what}, {name}: pack state left at {state:?}");
                }
                // read_output (used by `still`) agrees as well.
                expect_same(
                    &format!("{what}, {name}: read_output"),
                    &r.read_output().unwrap(),
                    &want_frame,
                    0,
                    0.0,
                )?;
                notes += 1;
            }
        }
    }
    // A window that doesn't fit must panic before GL writes anything. The first
    // probe overflows the right edge but stays inside the buffer's memory, so the
    // bounds check is the only thing that can catch it (and dropping it is safe to
    // try); toodee isn't involved, since the flipped renderer needs no row flip.
    let hook = std::panic::take_hook();
    std::panic::set_hook(Box::new(|_| {})); // the panics are expected: keep them quiet
    let mut accepted = vec![];
    for (size, at) in [((W + 1, H + 5), (2, 0)), ((W, H + 1), (0, 2))] {
        let mut small = Frame::init(size.0 as usize, size.1 as usize, [0; 4]);
        let res = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            flipped.read_output_into(&mut small, at)
        }));
        if res.is_ok() {
            accepted.push(format!("{W}x{H} at {at:?} in {}x{}", size.0, size.1));
        }
    }
    std::panic::set_hook(hook);
    if !accepted.is_empty() {
        bail!(
            "read_output_into accepted windows that don't fit: {}",
            accepted.join(", ")
        );
    }
    Ok(format!("{notes} readbacks"))
}

pub(super) fn error_check_rate(gl: &Gl, dir: &Path) -> Result<String> {
    // glGetError makes the CPU wait for threaded drivers (NVIDIA): the player must
    // not call it every frame. 120 frames (~2 s of 60 Hz playback) → at most a few.
    write(
        dir,
        &[("s.glsl", &scene("fragColor = vec4(uv, 0.3, 1.0);"))],
    )?;
    let m = movie(dir, "[[shot]]\nid=\"a\"\nscene=\"s.glsl\"\nduration=4\n")?;
    let mut r = renderer(gl, &m)?;
    // Playing: never, unless there's a sign of trouble (even a once-a-second check
    // shows as a regular hitch in the frame graph).
    for i in 0..120 {
        r.render(&m, W, H, &info(i as f32 / 60.0, 1.0), true);
        if r.context_lost(false, false) {
            bail!("reported a lost context on a healthy GPU");
        }
    }
    if r.error_checks != 0 {
        bail!(
            "{} driver error checks in 120 frames of playback; expected none",
            r.error_checks
        );
    }
    // A sign of trouble (a long frame gap) does ask, so a reset is still noticed.
    if r.context_lost(false, true) || r.error_checks != 1 {
        bail!("a suspicious frame didn't ask the driver (or got a lost context)");
    }
    // Paused: about once a second (so a reset while paused is still noticed).
    let start = Instant::now();
    let before = r.error_checks;
    let mut frames = 0;
    while start.elapsed().as_secs_f32() < 1.3 {
        r.render(&m, W, H, &info(frames as f32 / 60.0, 1.0), true);
        if r.context_lost(true, false) {
            bail!("reported a lost context on a healthy GPU");
        }
        frames += 1;
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    let secs = start.elapsed().as_secs_f32();
    let paused = r.error_checks - before;
    let allowed = 1 + secs.ceil() as usize;
    if paused == 0 || paused > allowed {
        bail!(
            "{paused} driver error checks in {frames} paused frames ({secs:.1} s); \
             expected 1 to {allowed}"
        );
    }
    Ok(format!(
        "none while playing, {paused} in {secs:.1} s paused"
    ))
}

pub(super) fn error_mapping(gl: &Gl, dir: &Path) -> Result<String> {
    write(
        dir,
        &[
            (
                "lib/bad.glsl",
                "// helper\n// line two\nfloat broken() { return undefinedThing; }\n",
            ),
            (
                "s.glsl",
                &format!(
                    "// scene\n#include \"lib/bad.glsl\"\n{}",
                    scene("fragColor = vec4(broken());")
                ),
            ),
            (
                "t.glsl",
                "// scene\nvoid mainImage(out vec4 fragColor, in vec2 fragCoord) {\n  vec2 uv = fragCoord / iResolution.xy;\n  // line four\n  fragColor = vec4(alsoUndefined);\n}\n",
            ),
        ],
    )?;
    let mut notes = vec![];
    for (scene_file, expect) in [("s.glsl", "lib/bad.glsl:3:"), ("t.glsl", "t.glsl:5:")] {
        let m = movie(
            dir,
            &format!("[[shot]]\nid=\"a\"\nscene=\"{scene_file}\"\nduration=1\n"),
        )?;
        let mut r = Renderer::new(gl.clone())?;
        r.set_cache_dir(None);
        let errors = match r.load_all(&m) {
            Ok(_) => bail!("{scene_file} compiled, but it has an error"),
            Err(e) => e,
        };
        let text: String = errors.iter().map(|e| e.to_string()).collect();
        if !text.contains(expect) {
            bail!("expected an error at {expect}, got:\n{text}");
        }
        notes.push(expect.trim_end_matches(':').to_string());
    }
    Ok(notes.join(", "))
}

/// A film-local library (`path = …`) under its local name `kit`: a working include
/// renders (and only compiles if each file is included once), `type = "kit/split"` runs
/// the library's `split.glsl` with the film's params, and an error inside the library is
/// reported as `kit/noise.glsl:3`, not by its folder on disk.
pub(super) fn library_errors(gl: &Gl, dir: &Path) -> Result<String> {
    write(
        dir,
        &[
            (
                "vendor/kit-core/library.toml",
                "name = \"shotglass-kit/core\"\nversion = \"0.4.0\"\nlicences = [\"MIT\"]\n",
            ),
            (
                "vendor/kit-core/hash.glsl",
                "float kit_level() { return 0.75; }\n",
            ),
            (
                "vendor/kit-core/fx.glsl",
                "#include \"hash.glsl\"\nvec3 kit_fx() { return vec3(kit_level(), 0.0, 0.25); }\n",
            ),
            (
                "vendor/kit-core/noise.glsl",
                "// kit noise\n// line two\nfloat kit_noise() { return notDeclaredAnywhere; }\n",
            ),
            (
                "vendor/kit-core/split.glsl",
                "#ifndef edge\n#define edge 0.5\n#endif\n\
                 vec4 transition(vec2 uv) { return uv.x < edge ? getFromColor(uv) : getToColor(uv); }\n",
            ),
            (
                "green.glsl",
                &scene("fragColor = vec4(0.0, 1.0, 0.0, 1.0);"),
            ),
            (
                "good.glsl",
                &format!(
                    "#include <kit/hash.glsl>\n#include <kit/fx.glsl>\n{}",
                    scene("fragColor = vec4(kit_fx(), 1.0);")
                ),
            ),
            (
                "bad.glsl",
                &format!(
                    "// scene\n#include <kit/noise.glsl>\n{}",
                    scene("fragColor = vec4(kit_noise());")
                ),
            ),
        ],
    )?;
    let toml = |scene_file: &str| {
        format!(
            "[libraries]\nkit = {{ path = \"vendor/kit-core\", version = \"0.4\" }}\n\
             [[shot]]\nid=\"a\"\nscene=\"{scene_file}\"\nduration=1\n"
        )
    };
    let m = movie(dir, &toml("good.glsl"))?;
    let mut r = renderer(gl, &m)?;
    let f = shot(
        &mut r,
        &m,
        At::Shot {
            shot: 0,
            local: 0.5,
        },
        1.0,
    )?;
    let p = px(&f, W as usize / 2, H as usize / 2);
    if p[0].abs_diff(191) > 2 || p[1] > 2 || p[2].abs_diff(64) > 2 {
        bail!("library include rendered {p:?}, expected about [191, 0, 64]");
    }

    // A library transition by name; `edge` comes from the film, overriding the default.
    let m = movie(
        dir,
        &format!(
            "{}[[shot]]\nid=\"b\"\nscene=\"green.glsl\"\nduration=1\n\
             transition = {{ type = \"kit/split\", duration = 0.5, params = {{ edge = 0.25 }} }}\n",
            toml("good.glsl")
        ),
    )?;
    let mut r = renderer(gl, &m)?;
    let f = shot(
        &mut r,
        &m,
        At::Transition {
            from: 0,
            to: 1,
            from_local: 0.75,
            to_local: 0.25,
            progress: 0.5,
        },
        1.0,
    )?;
    let (left, mid) = (
        px(&f, W as usize / 8, H as usize / 2),
        px(&f, W as usize / 2, H as usize / 2),
    );
    if left[0].abs_diff(191) > 2 || mid[1] < 253 || mid[0] > 2 {
        bail!(
            "kit/split at edge 0.25 rendered {left:?} at x = 1/8 and {mid:?} at x = 1/2, \
             expected the first shot then green"
        );
    }

    let m = movie(dir, &toml("bad.glsl"))?;
    let mut r = Renderer::new(gl.clone())?;
    r.set_cache_dir(None);
    let errors = match r.load_all(&m) {
        Ok(_) => bail!("bad.glsl compiled, but its library has an error"),
        Err(e) => e,
    };
    let text: String = errors.iter().map(|e| e.to_string()).collect();
    let expect = "kit/noise.glsl:3:";
    if !text.contains(expect) {
        bail!("expected an error at {expect}, got:\n{text}");
    }
    Ok("kit/split, kit/noise.glsl:3".into())
}

pub(super) fn keep_last_working(gl: &Gl, dir: &Path) -> Result<String> {
    write(
        dir,
        &[("s.glsl", &scene("fragColor = vec4(1.0, 0.0, 0.0, 1.0);"))],
    )?;
    let toml = "[[shot]]\nid=\"a\"\nscene=\"s.glsl\"\nduration=2\n";
    let m = movie(dir, toml)?;
    let mut r = renderer(gl, &m)?;
    let red = shot(
        &mut r,
        &m,
        At::Shot {
            shot: 0,
            local: 1.0,
        },
        1.0,
    )?;
    if px(&red, 0, 0)[0] < 250 || px(&red, 0, 0)[1] > 5 {
        bail!("first version didn't render red");
    }
    write(
        dir,
        &[("s.glsl", &scene("fragColor = vec4(oops, 1.0, 0.0, 1.0);"))],
    )?;
    let m2 = movie(dir, toml)?;
    r.set_movie(&m2)
        .map_err(|_| anyhow!("set_movie refused a compile error (should defer it)"))?;
    let still = shot(
        &mut r,
        &m2,
        At::Shot {
            shot: 0,
            local: 1.0,
        },
        1.0,
    )?;
    expect_same("after a broken edit", &still, &red, 1, 0.0)?;
    if r.errors().is_empty() {
        bail!("the broken edit didn't report an error");
    }
    write(
        dir,
        &[("s.glsl", &scene("fragColor = vec4(0.0, 1.0, 0.0, 1.0);"))],
    )?;
    let m3 = movie(dir, toml)?;
    r.set_movie(&m3).map_err(|e| anyhow!("{e:?}"))?;
    let green = shot(
        &mut r,
        &m3,
        At::Shot {
            shot: 0,
            local: 1.0,
        },
        1.0,
    )?;
    if px(&green, 0, 0)[1] < 250 || px(&green, 0, 0)[0] > 5 {
        bail!("the fixed version didn't replace the old one");
    }
    if !r.errors().is_empty() {
        bail!("errors remained after the fix");
    }
    Ok(String::new())
}

pub(super) fn program_cache(gl: &Gl, dir: &Path) -> Result<String> {
    write(
        dir,
        &[(
            "s.glsl",
            &scene("fragColor = vec4(uv, 0.5 + 0.5 * sin(uv.x * 20.0), 1.0);"),
        )],
    )?;
    let m = movie(dir, "[[shot]]\nid=\"a\"\nscene=\"s.glsl\"\nduration=2\n")?;
    let cache: PathBuf = dir.join("cache");
    let make = |cache_on: bool| -> Result<Renderer> {
        let mut r = Renderer::new(gl.clone())?;
        if cache_on {
            r.set_cache_dir(Some(cache.clone()));
            if r.shader_cache_dir().is_none() {
                return Ok(r);
            }
        }
        r.load_all(&m)
            .map_err(|e| anyhow!("{}", e.iter().map(|e| e.to_string()).collect::<String>()))?;
        Ok(r)
    };
    let mut r1 = make(true)?;
    if r1.shader_cache_dir().is_none() {
        return Ok("skipped: this driver offers no program binary formats".into());
    }
    let img1 = shot(
        &mut r1,
        &m,
        At::Shot {
            shot: 0,
            local: 0.5,
        },
        1.0,
    )?;
    let files: Vec<_> = std::fs::read_dir(&cache)?.flatten().collect();
    if files.is_empty() {
        bail!("nothing was written to the program cache");
    }
    drop(r1);
    let mut r2 = make(true)?;
    let img2 = shot(
        &mut r2,
        &m,
        At::Shot {
            shot: 0,
            local: 0.5,
        },
        1.0,
    )?;
    if r2.binary_hits == 0 {
        bail!("the second load didn't use the cache");
    }
    expect_same("cached program", &img2, &img1, 0, 0.0)?;
    drop(r2);
    for f in &files {
        std::fs::write(
            f.path(),
            b"\x01\x02\x03\x04 definitely not a program binary",
        )?;
    }
    let mut r3 = make(true)?;
    let img3 = shot(
        &mut r3,
        &m,
        At::Shot {
            shot: 0,
            local: 0.5,
        },
        1.0,
    )?;
    expect_same("after cache corruption", &img3, &img1, 0, 0.0)?;
    Ok(format!("{} cached program(s)", files.len()))
}

pub(super) fn eviction(gl: &Gl, dir: &Path) -> Result<String> {
    // 71 shots joined by 70 distinct transitions (one program each) — more than the
    // renderer keeps, so early ones get evicted and must come back correctly.
    write(
        dir,
        &[
            ("s.glsl", &scene("fragColor = vec4(0.0, 0.0, 0.0, 1.0);")),
            (
                "k.glsl",
                "vec4 transition(vec2 uv) { return vec4(k / 100.0, 0.5, 0.25, 1.0); }\n",
            ),
        ],
    )?;
    let n = 71;
    let mut toml = String::new();
    for i in 0..n {
        toml += &format!("[[shot]]\nid=\"s{i}\"\nscene=\"s.glsl\"\nduration=2\n");
        if i > 0 {
            toml += &format!(
                "transition = {{ type = \"k.glsl\", duration = 1, params = {{ k = {i} }} }}\n"
            );
        }
    }
    let m = movie(dir, &toml)?;
    let mut r = Renderer::new(gl.clone())?;
    r.set_cache_dir(None);
    r.set_movie(&m).map_err(|e| anyhow!("{e:?}"))?;
    let check = |r: &mut Renderer, i: usize| -> Result<()> {
        let at = m.at(m.shots[i].start + 0.5);
        let frame = shot(r, &m, at, 1.0)?;
        let want = (i as f32 / 100.0 * 255.0).round() as i32;
        let red = px(&frame, 0, 0)[0];
        if (red as i32 - want).abs() > 1 {
            bail!("transition into shot {i}: red {red} (wanted {want})");
        }
        Ok(())
    };
    let mut peak = 0;
    for i in 1..n {
        check(&mut r, i)?;
        for _ in 0..31 {
            r.pump(&m, m.shots[i].start, false);
        }
        peak = peak.max(r.ready_count());
    }
    for i in 1..6 {
        check(&mut r, i)?; // evicted by now; recompiled on demand
    }
    if peak > 64 + 8 {
        bail!("{peak} programs held at once; eviction isn't working");
    }
    Ok(format!("peak {peak} programs held for {} needed", n))
}

pub(super) fn lazy_compile(gl: &Gl, dir: &Path) -> Result<String> {
    write(
        dir,
        &[("s.glsl", &scene("fragColor = vec4(uv.y, 0.3, uv.x, 1.0);"))],
    )?;
    let m = movie(dir, "[[shot]]\nid=\"a\"\nscene=\"s.glsl\"\nduration=2\n")?;
    let mut r = Renderer::new(gl.clone())?;
    r.set_cache_dir(None);
    r.set_movie(&m).map_err(|e| anyhow!("{e:?}"))?;
    let mut frames = 0;
    let got = loop {
        if let Some(_t) = r.render(&m, W, H, &info(0.5, 1.0), false) {
            break r.read_output().unwrap();
        }
        frames += 1;
        if frames > 2000 {
            bail!("the shot never became ready without blocking");
        }
        r.pump(&m, 0.5, false);
        std::thread::sleep(std::time::Duration::from_millis(1));
    };
    let want = shot(
        &mut r,
        &m,
        At::Shot {
            shot: 0,
            local: 0.5,
        },
        1.0,
    )?;
    expect_same("non-blocking render", &got, &want, 0, 0.0)?;
    Ok(format!("ready after {frames} frame(s)"))
}

/// The GL object ledger (`gfx::ledger`) across a renderer's life. GL handles are plain
/// numbers, so a target dropped from a `Vec` leaks silently (#74, #138 review fixes).
/// One renderer cycles through edits that add and remove buffers, layers, a comp with
/// buffers and a texture, at several output sizes; the second cycle must end on the
/// same counts as the first (caches have filled by then), and dropping the renderer
/// must bring every kind back to where it started.
pub(super) fn gl_object_churn(gl: &Gl, dir: &Path) -> Result<String> {
    let base = GlObjects::live();
    // acc sized by `scale`: its checkpoints (and the spares they're evicted into)
    // follow the output size.
    let bufs = buffer_film_with(dir, "bufs", |t| t.replace("size=[40, 24]", "scale=0.25"))?;
    let cdir = dir.join("comp");
    buffer_film(&cdir, "\"@hist\"")?;
    write(
        &cdir,
        &[
            (
                "pat.glsl",
                &scene("fragColor = vec4(fract(uv.x + iTime * 0.9), uv.y, 0.5, 1.0);"),
            ),
            (
                "showacc.glsl",
                &scene("fragColor = vec4(texture(iChannel0, uv).rgb, 1.0);"),
            ),
            ("c.toml", COMP_BUF_BODY),
        ],
    )?;
    let comp = movie(
        &cdir,
        "shotglass = \"0.1.10\"
[comps]
c = \"c.toml\"
         [[shot]]
id=\"s\"
comp=\"c\"
duration=2
",
    )?;
    let pdir = dir.join("plain");
    write(
        &pdir,
        &[("s.glsl", &scene("fragColor = vec4(uv, 0.5, 1.0);"))],
    )?;
    let plain = movie(
        &pdir,
        "shotglass = \"0.1.9\"
[[shot]]
id=\"a\"
scene=\"s.glsl\"
duration=2
",
    )?;
    // #177: outputs on (a comp shot, a buffer and layers reading them, a comp channel),
    // then off again in the plain film.
    let ddir = dir.join("depth");
    write(
        &ddir,
        &[
            (
                "w.glsl",
                "void mainImage(out vec4 c, in vec2 fc) {\n  SG_DEPTH(2.0 + fc.x);\n  SG_VELOCITY(vec2(0.01));\n  c = vec4(0.3, 0.3, 0.3, 1.0);\n}\n",
            ),
            (
                "show.glsl",
                &scene(
                    "fragColor = vec4(texture(iChannel0, uv).r, texture(iChannel1, uv).rg, 1.0);",
                ),
            ),
            (
                "c.toml",
                "[[shot]]\nid=\"q\"\nscene=\"w.glsl\"\nduration=2\n",
            ),
        ],
    )?;
    let depth = movie(
        &ddir,
        "[comps]\nc = \"c.toml\"\n\
         [[shot]]\nid=\"a\"\nscene=\"w.glsl\"\nduration=1\n\
         [[shot]]\nid=\"b\"\ncomp=\"c\"\nduration=1\n\
         [[buffer]]\nid=\"bd\"\nscene=\"show.glsl\"\nscale=0.5\nchannels=[\"@depth\", \"@velocity\"]\n\
         [[layer]]\nid=\"l\"\nscene=\"show.glsl\"\nchannels=[\"@depth\", \"@velocity\"]\n\
         [[layer]]\nid=\"m\"\nscene=\"show.glsl\"\nchannels=[\"@c.depth\", \"@bd\"]\nopacity=0.5\n",
    )?;
    let mut r = renderer(gl, &bufs)?;
    let draw = |r: &mut Renderer, m: &Movie, w: i32, h: i32, what: &str| -> Result<()> {
        if let Err(e) = r.set_movie(m) {
            bail!(
                "{what}: {}",
                e.iter().map(|e| e.to_string()).collect::<String>()
            );
        }
        for n in [0, 10, 40] {
            r.render(m, w, h, &FrameInfo::frame(m, n), true)
                .ok_or_else(|| anyhow!("{what}, frame {n} at {w}x{h}: nothing rendered"))?;
        }
        Ok(())
    };
    // Framebuffers belong to render targets only (caches keep textures and programs),
    // so after each step the renderer holds exactly as many as a fresh renderer that
    // drew just that film at that size: nothing kept for what was removed or resized.
    // Checkpoints are left out: a budgeted cache that keeps stale-key entries until
    // eviction on purpose (the spares they're evicted into aren't budgeted, so count).
    let fbos = |o: &GlObjects| o.counts[1];
    let step = |r: &mut Renderer, m: &Movie, w: i32, h: i32, what: &str| -> Result<()> {
        draw(r, m, w, h, what)?;
        let held = fbos(&GlObjects::live()) - fbos(&base) - r.checkpoint_targets() as i64;
        let before = GlObjects::live();
        let mut f = renderer(gl, m)?;
        draw(&mut f, m, w, h, what)?;
        let fresh = fbos(&GlObjects::live()) - fbos(&before) - f.checkpoint_targets() as i64;
        drop(f);
        if held != fresh {
            bail!("{what} at {w}x{h}: {held} framebuffers held after the edits, {fresh} fresh");
        }
        Ok(())
    };
    let cycle = |r: &mut Renderer| -> Result<GlObjects> {
        r.set_buffer_cache_budget(1 << 30);
        step(r, &bufs, W, H, "buffers")?;
        // Lowering the budget evicts a checkpoint into the fold's spare pool; the next
        // step's output size can't reuse it, so it must go rather than wait there.
        r.set_buffer_cache_budget(20_000);
        r.set_buffer_cache_budget(1 << 30);
        step(r, &bufs, W / 2, H / 2, "buffers at half size")?;
        step(r, &comp, W, H, "comp with buffers")?;
        step(r, &depth, W, H, "depth and velocity read")?;
        step(r, &depth, W / 2, H, "depth and velocity at another size")?;
        step(r, &plain, W - 8, H, "plain film")?;
        step(r, &comp, W / 2, H, "comp at another size")?;
        step(r, &bufs, W, H, "buffers again")?;
        Ok(GlObjects::live())
    };
    let first = cycle(&mut r)?;
    let second = cycle(&mut r)?;
    if first != second {
        bail!(
            "a second cycle of edits and resizes ended on other GL object counts: {}",
            second.diff(&first)
        );
    }
    drop(r);
    let end = GlObjects::live();
    if end != base {
        bail!(
            "a dropped renderer left GL objects behind: {}",
            end.diff(&base)
        );
    }
    Ok(format!(
        "{} GL objects live mid-cycle, all freed",
        first.counts.iter().sum::<i64>() - base.counts.iter().sum::<i64>()
    ))
}

/// Motion blur (#170): a moving bar and a moving layer, iFrame in blue, a hard cut at
/// 0.5 s; a counter buffer shown by a layer in a second film.
const BLUR_MOVIE: &str = "fps = 30\nsubframes = 5\nshutter = 270\n\
     [[shot]]\nid=\"a\"\nscene=\"bar.glsl\"\nduration=0.5\n\
     [[shot]]\nid=\"b\"\nscene=\"flat.glsl\"\nduration=0.5\n\
     [[layer]]\nid=\"h\"\nscene=\"hbar.glsl\"\n";

const BLUR_BUFFER_MOVIE: &str = "fps = 30\nsubframes = 4\nshutter = 360\n\
     [[shot]]\nid=\"a\"\nscene=\"flat.glsl\"\nduration=1\n\
     [[buffer]]\nid=\"cnt\"\nscene=\"cnt.glsl\"\ninit=\"zero.glsl\"\nsize=[8, 8]\n\
     format=\"rgba32f\"\nchannels=[\"@prev\"]\n\
     [[layer]]\nid=\"show\"\nscene=\"show.glsl\"\nchannels=[\"@cnt\"]\n";

const INVARIANT_MOVIE: &str = "fps = 30
subframes = 4
shutter = 360
     [[shot]]
id=\"a\"
scene=\"bar.glsl\"
duration=1
     [[layer]]
id=\"still\"
scene=\"still.glsl\"
uniforms.uTint = [0.2, 0.9, 0.4]
     opacity = { keys = [[0.0, 0.2], [1.0, 1.0]] }
     [[layer]]
id=\"move\"
scene=\"hbar.glsl\"
     [[layer]]
id=\"reader\"
scene=\"reader.glsl\"
channels=[\"@still\"]
     [[layer]]
id=\"anim\"
scene=\"anim.glsl\"
uniforms.uAmp = { keys = [[0.0, 0.0], [1.0, 1.0]] }
     [[layer]]
id=\"half\"
scene=\"still.glsl\"
scale = 0.5
uniforms.uTint = [0.9, 0.1, 0.7]
     [[layer]]
id=\"late\"
scene=\"still.glsl\"
from = 0.395
uniforms.uTint = [0.1, 0.3, 0.9]
     [[layer]]
id=\"cut\"
scene=\"still.glsl\"
matte = { source = \"@move\" }
uniforms.uTint = [1.0, 1.0, 0.2]
";

/// Invariant passes (#185): with sub-frames, a layer whose scene can't change within
/// the frame (no clock, constant uniforms, no pass inputs) is drawn once and reused;
/// its opacity still follows each sample. Frames are identical with the cache off, in
/// both working spaces; forcing time-varying layers to count as invariant changes
/// them (the check sees a wrong decision).
pub(super) fn invariant_layers(gl: &Gl, dir: &Path) -> Result<String> {
    write(
        dir,
        &[
            (
                "bar.glsl",
                &scene(
                    "float x = fract(iTime * 1.7);
  float on = step(abs(uv.x - x), 0.08);
  fragColor = vec4(on, 0.2 + 0.6 * uv.y, 0.3, 1.0);",
                ),
            ),
            (
                "still.glsl",
                &scene(
                    "float a = 0.6 * step(0.5, fract(uv.x * 6.0));
  fragColor = vec4(uTint * a, a);",
                ),
            ),
            (
                "hbar.glsl",
                &scene(
                    "float y = fract(iTime * 1.3);
  float a = 0.5 * step(abs(uv.y - y), 0.1);
  fragColor = vec4(a, a * 0.5, 0.0, a);",
                ),
            ),
            (
                "reader.glsl",
                &scene(
                    "vec4 c = texture(iChannel0, uv.yx);
  fragColor = vec4(c.bgr * 0.5, c.a * 0.5);",
                ),
            ),
            (
                "anim.glsl",
                &scene(
                    "float a = 0.3 * step(uAmp, uv.x);
  fragColor = vec4(0.0, 0.0, a, a);",
                ),
            ),
        ],
    )?;
    let mut out = vec![];
    for working in [
        "",
        "working = \"linear-hdr\"
",
    ] {
        let m = movie(dir, &format!("{working}{INVARIANT_MOVIE}"))?;
        let mode = if working.is_empty() {
            "srgb"
        } else {
            "linear-hdr"
        };
        let mut r = renderer(gl, &m)?;
        r.set_readback(true);
        r.set_motion_blur(true);
        // One strip: the count follows the GPU timer, so cache on (faster) and off
        // could otherwise draw in different counts, and the Apple Software Renderer
        // gives 1/255 differences between strip counts (an engine matter, not #185's).
        r.set_tiles(Some(1));
        let samples = m.blur_offsets(12).len();
        let grab = |r: &mut Renderer, n: u64, scale: f32| -> Result<(Frame, usize)> {
            let before = r.scene_draws;
            let info = FrameInfo {
                scale,
                ..FrameInfo::frame(&m, n)
            };
            r.render(&m, W, H, &info, true)
                .ok_or_else(|| anyhow!("nothing rendered"))?;
            let f = r.read_output().ok_or_else(|| anyhow!("no output"))?;
            Ok((f, r.scene_draws - before))
        };
        // Warm up (compiles, uploads), then frames with the cache on and off, at full
        // and reduced render scale (the cached target is exact-size; the uncached one
        // is the full-size layer target).
        grab(&mut r, 12, 1.0)?;
        let mut draws = (0, 0);
        // Frame 12's (centred, #186) shutter is 0.3833..0.4167 s: "late" starts at 0.395 s, mid-shutter.
        for (n, scale) in [(12u64, 1.0), (13, 1.0), (20, 1.0), (12, 0.5), (20, 0.73)] {
            r.set_blur_cache(true);
            let (on, d_on) = grab(&mut r, n, scale)?;
            r.set_blur_cache(false);
            let (off, d_off) = grab(&mut r, n, scale)?;
            // Exact on real GPUs and llvmpipe. The Apple Software Renderer's sRGB
            // frames can differ by 1/255 here even with one strip (linear-hdr's don't;
            // cause not found, as for its buffer folds), so a mismatch is noted there.
            expect_fold(
                gl,
                &format!("{mode} frame {n} at scale {scale}: cache on vs off"),
                &on,
                &off,
                0,
                0.0,
            )?;
            // The shot and every active layer per sample without the cache; the four
            // still layers ("still", "half", "late", "cut") once each with it.
            let late = m
                .blur_offsets(n)
                .iter()
                .filter(|o| m.frame_time_precise(n) + **o >= 0.395)
                .count();
            let want_off = 7 * samples + late;
            let want_on = 4 * samples + 3 + usize::from(late > 0);
            if (d_on, d_off) != (want_on, want_off) {
                bail!(
                    "{mode} frame {n}: {d_on} scene draws with the cache, {d_off} without;                      want {want_on} and {want_off}"
                );
            }
            draws = (d_on, d_off);
        }
        // Mutation check: count the moving layers as invariant and the frame changes.
        r.set_blur_cache(true);
        r.set_blur_force_invariant(true);
        let (wrong, _) = grab(&mut r, 12, 1.0)?;
        r.set_blur_force_invariant(false);
        r.set_blur_cache(false);
        let (right, _) = grab(&mut r, 12, 1.0)?;
        if diff(&wrong, &right, 8).1 < 0.001 {
            bail!("{mode}: forcing time-varying layers invariant changed nothing");
        }
        out.push(format!("{mode}: {} vs {} draws", draws.0, draws.1));
    }
    Ok(out.join(", "))
}

/// Motion blur (#170): a blurred frame is the mean of the whole frame (scene, layer)
/// drawn at each of `blur_times(n)` with frame n's iFrame; the frame after a hard cut
/// is sharp; buffers step once per frame and every sample reads frame n's state; with
/// blur off (the player) a blur film renders exactly as without the field.
pub(super) fn motion_blur(gl: &Gl, dir: &Path) -> Result<String> {
    write(
        dir,
        &[
            (
                "bar.glsl",
                &scene(
                    "float x = fract(iTime * 1.7);\n  float on = step(abs(uv.x - x), 0.08);\n  fragColor = vec4(on, 0.2 + 0.6 * uv.y, fract(float(iFrame) * 0.13), 1.0);",
                ),
            ),
            (
                "flat.glsl",
                &scene("fragColor = vec4(0.3, uv.x, 0.6, 1.0);"),
            ),
            (
                "hbar.glsl",
                &scene(
                    "float y = fract(iTime * 1.3);\n  float a = 0.5 * step(abs(uv.y - y), 0.1);\n  fragColor = vec4(a, a * 0.5, 0.0, a);",
                ),
            ),
            (
                "cnt.glsl",
                &scene(
                    "fragColor = texelFetch(iChannel0, ivec2(fragCoord), 0) + vec4(1.0 / 64.0);",
                ),
            ),
            ("zero.glsl", &scene("fragColor = vec4(0.0);")),
            (
                "show.glsl",
                &scene("fragColor = vec4(texture(iChannel0, uv).rgb, 1.0);"),
            ),
        ],
    )?;
    let grab = |r: &mut Renderer,
                m: &Movie,
                blur: bool,
                info: FrameInfo,
                at: Option<At>|
     -> Result<Frame> {
        r.set_motion_blur(blur);
        match at {
            Some(at) => r.render_at(m, W, H, &info, at, true),
            None => r.render(m, W, H, &info, true),
        }
        .ok_or_else(|| anyhow!("nothing rendered"))?;
        r.read_output().ok_or_else(|| anyhow!("no output"))
    };
    // Film frames, a still between frames 7 and 8 (its shutter is placed around its
    // own time), and the first frame after the hard cut at 0.5 s (frame 15: resampled
    // over the part of the window in shot b, #186). The default centred box shutter,
    // and a leading weighted one.
    let dt = 1.0 / 30.0;
    for head in [
        "",
        "shutter_offset = \"leading\"
shutter_curve = [0.2, 1, 0.4]
",
    ] {
        let m = movie(dir, &format!("{head}{BLUR_MOVIE}"))?;
        let mut r = renderer(gl, &m)?;
        r.set_readback(true);
        for (n, frame) in [
            (3u64, FrameInfo::frame(&m, 3)),
            (10, FrameInfo::frame(&m, 10)),
            (7, FrameInfo::at(&m, m.frame_time(7) + 0.4 * dt)),
            (15, FrameInfo::frame(&m, 15)),
        ] {
            let samples: Vec<(f32, f64)> = m
                .blur_samples(n)
                .iter()
                .map(|&(o, w)| (m.wrap_precise(frame.t as f64 + o), w))
                .collect();
            if n == 15 && samples.iter().any(|&(t, _)| t < 0.5) {
                bail!("{head}frame 15 reaches back over the hard cut: {samples:?}");
            }
            let blurred = grab(&mut r, &m, true, frame, None)?;
            let sharp = grab(&mut r, &m, false, frame, None)?;
            // The weighted mean in linear light (#179, #186), encoded back to sRGB;
            // alpha stays opaque.
            let mut sum = vec![0f64; blurred.data().len() * 3];
            for &(t, w) in &samples {
                let f = grab(&mut r, &m, false, FrameInfo { t, ..frame }, Some(m.at(t)))?;
                for (s, p) in sum.chunks_mut(3).zip(f.data()) {
                    for c in 0..3 {
                        s[c] += w * srgb_to_linear(p[c]);
                    }
                }
            }
            let mut mean = blurred.clone();
            for (p, s) in mean.data_mut().iter_mut().zip(sum.chunks(3)) {
                for c in 0..3 {
                    p[c] = linear_to_srgb(s[c]);
                }
                p[3] = 255;
            }
            expect_same(
                &format!("{head}frame {n}: blurred vs the weighted mean of its samples"),
                &blurred,
                &mean,
                1,
                0.0,
            )?;
            if n != 15 && diff(&blurred, &sharp, 8).1 < 0.01 {
                bail!("{head}frame {n}: the blurred frame is (nearly) the sharp one");
            }
        }
    }
    let m = movie(dir, BLUR_MOVIE)?;
    let mut r = renderer(gl, &m)?;
    r.set_readback(true);
    // Blur off: the field changes nothing.
    let mut plain = m.clone();
    plain.subframes = None;
    let mut p = renderer(gl, &plain)?;
    p.set_readback(true);
    p.set_motion_blur(true);
    let f = FrameInfo::frame(&m, 10);
    p.render(&plain, W, H, &f, true)
        .ok_or_else(|| anyhow!("nothing rendered"))?;
    let want = p.read_output().ok_or_else(|| anyhow!("no output"))?;
    let got = grab(&mut r, &m, false, f, None)?;
    expect_same("blur off vs no subframes", &got, &want, 0, 0.0)?;

    // Buffers: one step per film frame, every sample reads frame n's state.
    let sub = dir.join("buf");
    std::fs::create_dir_all(&sub)?;
    for f in ["flat.glsl", "cnt.glsl", "zero.glsl", "show.glsl"] {
        std::fs::copy(dir.join(f), sub.join(f))?;
    }
    let bm = movie(&sub, BLUR_BUFFER_MOVIE)?;
    let mut br = renderer(gl, &bm)?;
    br.set_readback(true);
    let mut shot = |blur: bool, n: u64| -> Result<Frame> {
        br.set_motion_blur(blur);
        br.render(&bm, W, H, &FrameInfo::frame(&bm, n), true)
            .ok_or_else(|| anyhow!("nothing rendered"))?;
        br.read_output().ok_or_else(|| anyhow!("no output"))
    };
    for n in [5u64, 6, 12] {
        let blurred = shot(true, n)?;
        let sharp = shot(false, n)?;
        expect_same(
            &format!("buffer state in blurred frame {n}"),
            &blurred,
            &sharp,
            0,
            0.0,
        )?;
    }
    // A loop film's frame 0 reaches back over the seam; a comp in it (with a counter
    // buffer over comp-local frames) still shows frame 0's comp frame in every sample.
    let lp = dir.join("loop");
    std::fs::create_dir_all(&lp)?;
    for f in ["cnt.glsl", "zero.glsl", "show.glsl"] {
        std::fs::copy(dir.join(f), lp.join(f))?;
    }
    write(
        &lp,
        &[(
            "c.toml",
            "[[shot]]\nid=\"c\"\nscene=\"zero.glsl\"\nduration=1\n\
             [[layer]]\nid=\"l\"\nscene=\"show.glsl\"\nchannels=[\"@cnt\"]\n\
             [[buffer]]\nid=\"cnt\"\nscene=\"cnt.glsl\"\ninit=\"zero.glsl\"\nsize=[8, 8]\n\
             format=\"rgba32f\"\nchannels=[\"@prev\"]\n",
        )],
    )?;
    let lm = movie(
        &lp,
        "fps = 30\nloop = true\nsubframes = 4\nshutter = 360\n\
         [comps]\nc = \"c.toml\"\n[[shot]]\nid=\"s\"\ncomp=\"c\"\nduration=1\n",
    )?;
    if lm.blur_times(0)[0] < 0.5 {
        bail!("the loop fixture's frame 0 should reach back over the seam");
    }
    let mut lr = renderer(gl, &lm)?;
    lr.set_readback(true);
    for n in [0u64, 1, 9] {
        let mut get = |blur: bool| -> Result<Frame> {
            lr.set_motion_blur(blur);
            lr.render(&lm, W, H, &FrameInfo::frame(&lm, n), true)
                .ok_or_else(|| anyhow!("nothing rendered"))?;
            lr.read_output().ok_or_else(|| anyhow!("no output"))
        };
        let blurred = get(true)?;
        let sharp = get(false)?;
        expect_same(
            &format!("loop film frame {n}: a comp's buffer state under blur"),
            &blurred,
            &sharp,
            0,
            0.0,
        )?;
    }
    // Per-shot shutter: shot a at `shutter = 0` (all samples at the frame's time, #174)
    // is exactly the unblurred frame;
    // the same film with the override removed blurs it.
    let sharp_film = BLUR_MOVIE.replace(
        "duration=0.5\n[[shot]]\nid=\"b\"",
        "duration=0.5\nshutter = 0\n[[shot]]\nid=\"b\"",
    );
    if sharp_film == BLUR_MOVIE {
        bail!("the per-shot fixture didn't change the film");
    }
    let sd = dir.join("sharp");
    std::fs::create_dir_all(&sd)?;
    for f in ["bar.glsl", "flat.glsl", "hbar.glsl"] {
        std::fs::copy(dir.join(f), sd.join(f))?;
    }
    let sm = movie(&sd, &sharp_film)?;
    let mut sr = renderer(gl, &sm)?;
    sr.set_readback(true);
    let f = FrameInfo::frame(&sm, 10);
    sr.set_motion_blur(true);
    sr.render(&sm, W, H, &f, true)
        .ok_or_else(|| anyhow!("nothing rendered"))?;
    let blurred = sr.read_output().ok_or_else(|| anyhow!("no output"))?;
    sr.set_motion_blur(false);
    sr.render(&sm, W, H, &f, true)
        .ok_or_else(|| anyhow!("nothing rendered"))?;
    let sharp = sr.read_output().ok_or_else(|| anyhow!("no output"))?;
    expect_same("a shot with shutter = 0", &blurred, &sharp, 0, 0.0)?;
    let full = grab(&mut r, &m, true, f, None)?;
    if diff(&full, &sharp, 8).1 < 0.01 {
        bail!("without the shot override, frame 10 should blur");
    }
    // Linear light (#179): a pixel half black, half white over the sub-frames resolves
    // to about 188/255, not the sRGB-value average 128.
    let bw = dir.join("bw");
    write(
        &bw,
        &[(
            "bw.glsl",
            &scene("fragColor = vec4(vec3(float(iSubframe % 2)), 1.0);"),
        )],
    )?;
    let bm = movie(
        &bw,
        "fps = 30\nsubframes = 4\nshutter = 0\n[[shot]]\nid=\"a\"\nscene=\"bw.glsl\"\nduration=1\n",
    )?;
    let mut wr = renderer(gl, &bm)?;
    wr.set_readback(true);
    wr.set_motion_blur(true);
    wr.render(&bm, W, H, &FrameInfo::frame(&bm, 3), true)
        .ok_or_else(|| anyhow!("nothing rendered"))?;
    let f = wr.read_output().ok_or_else(|| anyhow!("no output"))?;
    let check_bw = |what: &str, f: &Frame| -> Result<()> {
        let p = f[(W as usize / 2, H as usize / 2)];
        if p[..3].iter().any(|&c| c.abs_diff(188) > 1) || p[3] != 255 {
            bail!(
                "{what}: black/white sub-frames resolved to {p:?}, want about (188, 188, 188, 255)"
            );
        }
        Ok(())
    };
    check_bw("a fresh renderer", &f)?;
    // An edit (garbage collection of programs) keeps the linear passes, and removing
    // the sub-frames and adding them back compiles them again.
    let mut plain = bm.clone();
    plain.subframes = None;
    for (what, film) in [
        ("an edit", &bm),
        ("sub-frames removed", &plain),
        ("sub-frames back", &bm),
    ] {
        wr.set_movie(film).map_err(|e| anyhow!("{what}: {e:?}"))?;
        wr.render(film, W, H, &FrameInfo::frame(film, 3), true)
            .ok_or_else(|| anyhow!("{what}: nothing rendered"))?;
        let f = wr.read_output().ok_or_else(|| anyhow!("no output"))?;
        if film.subframes.is_some() {
            check_bw(what, &f)?;
        } else if f[(W as usize / 2, H as usize / 2)][0] != 0 {
            bail!("{what}: want sub-frame 0 (black) alone");
        }
    }
    Ok(String::new())
}

/// Look-ahead sub-frames (#186): samples after the frame's time still plan frame n.
/// A loop comp on a layer that starts inside the shutter shows its first frame there
/// (never wraps back to its last); a comp at `time_scale = 2` shows the frame's comp
/// frame in every sample; a buffer reading a comp steps at the frame's own time, so
/// its state is the same blurred or not.
pub(super) fn motion_blur_look_ahead(gl: &Gl, dir: &Path) -> Result<String> {
    write(
        dir,
        &[
            (
                "frame.glsl",
                &scene(
                    "fragColor = vec4(fract(float(iFrame) * 0.13), fract(float(iFrame) * 0.29), 0.5, 1.0);",
                ),
            ),
            ("grey.glsl", &scene("fragColor = vec4(0.2, 0.2, 0.2, 1.0);")),
            (
                "show.glsl",
                &scene("fragColor = vec4(texture(iChannel0, uv).rgb, 1.0);"),
            ),
            (
                "c.toml",
                "[[shot]]\nid=\"c\"\nscene=\"frame.glsl\"\nduration=1\n",
            ),
        ],
    )?;
    let head = "fps = 30\nsubframes = 4\nshutter = 360\n";
    let shot = "[[shot]]\nid=\"s\"\nscene=\"grey.glsl\"\nduration=1\n";
    // A fresh renderer per frame, so a buffer steps inside the render being checked.
    let frame = |m: &Movie, blur: bool, n: u64| -> Result<Frame> {
        let mut r = renderer(gl, m)?;
        r.set_readback(true);
        r.set_motion_blur(blur);
        r.render(m, W, H, &FrameInfo::frame(m, n), true)
            .ok_or_else(|| anyhow!("nothing rendered"))?;
        r.read_output().ok_or_else(|| anyhow!("no output"))
    };
    // Frame 10 (0.333 s): the centred window is 0.317..0.35 s; the layer starts at
    // 0.34 s, so only the last sample (0.346 s) shows it, at its comp's frame 0.
    let late = |comp: &str| -> Result<Movie> {
        movie(
            dir,
            &format!(
                "{head}[comps]\nc = {comp}\n{shot}\
                 [[layer]]\nid=\"l\"\ncomp=\"c\"\nfrom=0.34\n"
            ),
        )
    };
    let looping = late("{ file = \"c.toml\", loop = true }")?;
    let held = late("\"c.toml\"")?;
    let (a, b) = (frame(&looping, true, 10)?, frame(&held, true, 10)?);
    expect_same(
        "a loop comp starting inside the shutter vs a held one",
        &a,
        &b,
        0,
        0.0,
    )?;
    if diff(&a, &frame(&held, false, 10)?, 8).1 < 0.001 {
        bail!("the late layer isn't in any sample of frame 10");
    }
    // A comp layer at time_scale = 2: every sample shows comp frame 20.
    let fast = movie(
        dir,
        &format!(
            "{head}[comps]\nc = \"c.toml\"\n{shot}\
             [[layer]]\nid=\"l\"\ncomp=\"c\"\ntime_scale=2\n"
        ),
    )?;
    expect_same(
        "a comp at time_scale = 2: blurred vs sharp",
        &frame(&fast, true, 10)?,
        &frame(&fast, false, 10)?,
        1,
        0.0,
    )?;
    // A buffer copying a comp, shown by a layer: its state is the frame's. Leading,
    // so every sample is after the frame's time (a step at a sample's offset would
    // read the comp a frame early).
    let buf = movie(
        dir,
        &format!(
            "{head}shutter_offset = \"leading\"
[comps]\nc = \"c.toml\"\n{shot}\
             [[buffer]]\nid=\"b\"\nscene=\"show.glsl\"\nsize=[8, 8]\nchannels=[\"@c\"]\n\
             [[layer]]\nid=\"l\"\nscene=\"show.glsl\"\nchannels=[\"@b\"]\n"
        ),
    )?;
    expect_same(
        "a buffer reading a comp: blurred vs sharp",
        &frame(&buf, true, 10)?,
        &frame(&buf, false, 10)?,
        1,
        0.0,
    )?;
    // Explicit clocks (#204): a retimed comp nested in a retimed comp (comp time
    // 2 × 1.5 = 3× film time, so the shutter spans several inner comp frames, and the
    // inner comp loops). Every sample shows the inner comp frame of the reference time:
    // at a film frame, at a still between frames, and across a loop film's seam.
    write(
        dir,
        &[(
            "outer.toml",
            "[[shot]]\nid=\"o\"\nscene=\"grey.glsl\"\nduration=1\n\
             [[layer]]\nid=\"i\"\ncomp=\"c\"\ntime_scale=2\n",
        )],
    )?;
    let nested = |extra: &str| -> Result<Movie> {
        movie(
            dir,
            &format!(
                "{head}{extra}[comps]\nouter = \"outer.toml\"\n\
                 c = {{ file = \"c.toml\", loop = true }}\n{shot}\
                 [[layer]]\nid=\"l\"\ncomp=\"outer\"\ntime_scale=1.5\n"
            ),
        )
    };
    let at = |m: &Movie, blur: bool, info: FrameInfo| -> Result<Frame> {
        let mut r = renderer(gl, m)?;
        r.set_readback(true);
        r.set_motion_blur(blur);
        r.render(m, W, H, &info, true)
            .ok_or_else(|| anyhow!("nothing rendered"))?;
        r.read_output().ok_or_else(|| anyhow!("no output"))
    };
    let nm = nested("")?;
    let lm = nested("loop = true\n")?;
    if lm.blur_times(0)[0] < 0.5 {
        bail!("the nested loop fixture's frame 0 should reach back over the seam");
    }
    let between = FrameInfo::at(&nm, nm.frame_time(10) + 0.4 / 30.0);
    for (what, m, info) in [
        ("frame 10", &nm, FrameInfo::frame(&nm, 10)),
        ("a still between frames 10 and 11", &nm, between),
        (
            "loop film frame 0 (over the seam)",
            &lm,
            FrameInfo::frame(&lm, 0),
        ),
    ] {
        let blurred = at(m, true, info)?;
        let sharp = at(m, false, info)?;
        expect_same(
            &format!("a nested retimed comp at {what}: blurred vs sharp"),
            &blurred,
            &sharp,
            1,
            0.0,
        )?;
    }
    // The still's own time (not frame 10's) picks the comp frame: 0.4 frame on at 3×
    // is another inner frame.
    if diff(
        &at(&nm, false, between)?,
        &at(&nm, false, FrameInfo::frame(&nm, 10))?,
        8,
    )
    .1 < 0.001
    {
        bail!("the between-frame still should show another inner comp frame than frame 10");
    }
    Ok(String::new())
}

/// `working = "linear-hdr"` (#184), against the old (display) path on the same scenes.
///
/// 1. A comp's layer writes 8.0 on odd sub-frames and 0 on even ones; the comp is the
///    film's shot; a film output transform scales by 1/8 and writes the value as is.
///    The mean 4.0 must reach the output as 0.5 (128): any 8-bit target on the way
///    clips 8 to 1 (16), and an sRGB decode/encode would move it.
/// 2. A shot writes 8.0 on one sub-frame of four, default output (clamp + sRGB
///    encode). linear-hdr: mean 2.0, clamped: white (255). Display: the sample clips to
///    1 before averaging, a linear mean of 0.25: 137. This is the bright streak tail.
/// 3. No sub-frames, a shot writes 0.5. linear-hdr: linear 0.5, encoded: 188.
///    Display: 0.5 is the display value: 128 (the old path, untouched).
pub(super) fn linear_hdr(gl: &Gl, dir: &Path) -> Result<String> {
    let centre = |m: &Movie, blur: bool| -> Result<[u8; 4]> {
        let mut r = renderer(gl, m)?;
        r.set_readback(true);
        r.set_motion_blur(blur);
        r.render(m, W, H, &FrameInfo::frame(m, 3), true)
            .ok_or_else(|| anyhow!("nothing rendered"))?;
        let f = r.read_output().ok_or_else(|| anyhow!("no output"))?;
        Ok(f[(W as usize / 2, H as usize / 2)])
    };
    let near = |p: [u8; 4], want: u8| p[..3].iter().all(|&c| c.abs_diff(want) <= 1) && p[3] == 255;
    let shot = "[[shot]]\nid = \"a\"\nscene = \"s.glsl\"\nduration = 1\n";
    let film = |sub: &str, scene_body: &str, head: &str| -> Result<Movie> {
        let d = dir.join(sub);
        write(&d, &[("s.glsl", &scene(scene_body))])?;
        movie(&d, &format!("fps = 30\n{head}{shot}"))
    };

    // 1. layer → comp → accumulation → a film output transform.
    let d = dir.join("comp");
    write(
        &d,
        &[
            (
                "black.glsl",
                &scene("fragColor = vec4(0.0, 0.0, 0.0, 1.0);"),
            ),
            (
                "hot.glsl",
                &scene("fragColor = vec4(vec3(8.0 * float(iSubframe % 2)), 1.0);"),
            ),
            (
                "out.glsl",
                "vec4 transition(vec2 uv) { return vec4(getFromColor(uv).rgb * 0.125, 1.0); }\n",
            ),
            (
                "comps/c.toml",
                "[[shot]]\nid = \"black\"\nscene = \"black.glsl\"\nduration = 1\n\
                 [[layer]]\nid = \"hot\"\nscene = \"hot.glsl\"\n",
            ),
        ],
    )?;
    let m = movie(
        &d,
        "fps = 30\nsubframes = 4\nshutter = 0\nworking = \"linear-hdr\"\noutput = \"out.glsl\"\n\
         [comps]\nc = \"comps/c.toml\"\n\
         [[shot]]\nid = \"a\"\ncomp = \"c\"\nduration = 1\n",
    )?;
    let p = centre(&m, true)?;
    if !near(p, 128) {
        bail!("8.0 on half the sub-frames, output × 1/8, came out {p:?}; want about 128");
    }

    // 2. A highlight on one sub-frame of four, default output, both working spaces.
    let hot = "fragColor = vec4(vec3(8.0 * float(iSubframe == 0)), 1.0);";
    let blur = "subframes = 4\nshutter = 0\n";
    let p = centre(
        &film(
            "tail-hdr",
            hot,
            &format!("{blur}working = \"linear-hdr\"\n"),
        )?,
        true,
    )?;
    if !near(p, 255) {
        bail!("linear-hdr: 8.0 on 1 of 4 sub-frames came out {p:?}; want white (mean 2.0)");
    }
    let p = centre(&film("tail-display", hot, blur)?, true)?;
    if !near(p, 137) {
        bail!("display: 8.0 on 1 of 4 sub-frames came out {p:?}; want 137 (clipped, then 0.25)");
    }

    // 3. No sub-frames: the default output encodes linear; display writes as is.
    let half = "fragColor = vec4(vec3(0.5), 1.0);";
    let p = centre(&film("mid-hdr", half, "working = \"linear-hdr\"\n")?, false)?;
    if !near(p, 188) {
        bail!("linear-hdr: 0.5 without blur came out {p:?}; want 188 (sRGB-encoded)");
    }
    let p = centre(&film("mid-display", half, "")?, false)?;
    if !near(p, 128) {
        bail!("display: 0.5 without blur came out {p:?}; want 128 (as written)");
    }
    Ok(String::new())
}

/// sRGB-encoded 8-bit value → linear light (IEC 61966-2-1), as the accumulate pass.
fn srgb_to_linear(v: u8) -> f64 {
    let c = v as f64 / 255.0;
    if c < 0.04045 {
        c / 12.92
    } else {
        ((c + 0.055) / 1.055).powf(2.4)
    }
}

/// Linear light → sRGB-encoded 8-bit value, as the resolve pass.
fn linear_to_srgb(l: f64) -> u8 {
    let l = l.clamp(0.0, 1.0);
    let c = if l < 0.0031308 {
        l * 12.92
    } else {
        1.055 * l.powf(1.0 / 2.4) - 0.055
    };
    (c * 255.0).round() as u8
}

/// Sub-frame uniforms (#174): 4 samples; the scene writes iSubframe, iSubframeCount
/// and (iSubframeLens, iSubframePixel) in thirds, a buffer stores what it saw and a
/// layer shows it on the right and writes (pixel.yx, count) bottom left.
const SUBFRAME_MOVIE: &str = "fps = 30\nsubframes = 4\nshutter = 180\n\
     [[shot]]\nid=\"a\"\nscene=\"sub.glsl\"\nduration=1\n\
     [[buffer]]\nid=\"seen\"\nscene=\"seen.glsl\"\nsize=[4, 4]\nformat=\"rgba32f\"\n\
     [[layer]]\nid=\"show\"\nscene=\"show.glsl\"\nchannels=[\"@seen\"]\n";

/// Sub-frame uniforms (#174): a blurred frame is the mean of what each sub-frame k of
/// N wrote (k, N and its `sampling::subframe_samples`), the same run to run; without blur the
/// values are neutral (0, 1, 0.5); buffers always see one sample.
pub(super) fn subframe_uniforms(gl: &Gl, dir: &Path) -> Result<String> {
    write(
        dir,
        &[
            (
                "sub.glsl",
                &scene(
                    "vec4 j = vec4(iSubframeLens, iSubframePixel);\n  fragColor = uv.x < 1.0 / 3.0\n    ? vec4(float(iSubframe) / 8.0, float(iSubframeCount) / 8.0, j.x, 1.0)\n    : vec4(j.yzw, 1.0);",
                ),
            ),
            (
                "seen.glsl",
                &scene(
                    "fragColor = vec4(float(iSubframe) / 8.0, float(iSubframeCount) / 8.0, iSubframeLens.x, 1.0);",
                ),
            ),
            (
                "show.glsl",
                &scene(
                    "fragColor = uv.x > 2.0 / 3.0 ? vec4(texture(iChannel0, vec2(0.5)).rgb, 1.0)\n    : uv.y < 0.5 && uv.x < 1.0 / 3.0 ? vec4(iSubframePixel.yx, float(iSubframeCount) / 8.0, 1.0)\n    : vec4(0.0);",
                ),
            ),
        ],
    )?;
    let m = movie(dir, SUBFRAME_MOVIE)?;
    let grab = |blur: bool, n: u64| -> Result<Frame> {
        let mut r = renderer(gl, &m)?;
        r.set_readback(true);
        r.set_motion_blur(blur);
        r.render(&m, W, H, &FrameInfo::frame(&m, n), true)
            .ok_or_else(|| anyhow!("nothing rendered"))?;
        r.read_output().ok_or_else(|| anyhow!("no output"))
    };
    let (y, xs) = (
        H as usize / 4,
        [W as usize / 6, W as usize / 2, W as usize * 5 / 6],
    );
    let layer_px = |f: &Frame| -> [f32; 3] {
        let p = f[(W as usize / 6, H as usize * 7 / 8)];
        [p[0] as f32, p[1] as f32, p[2] as f32]
    };
    let px = |f: &Frame| -> [[u8; 3]; 3] {
        xs.map(|x| {
            let p = f[(x, y)];
            [p[0], p[1], p[2]]
        })
    };
    let q = |v: f32| (v * 255.0).round();
    let n = 9;
    // The sample sets are per film and frame (#187).
    let seed = crate::sampling::frame_seed(&m.title, n as i64);
    // Per sub-frame: [left, middle] as written; right is the buffer's (one sample).
    let written = |k: i32, n: i32| -> [[f32; 3]; 2] {
        let (lens, pixel) = crate::sampling::subframe_samples(seed, k, n);
        let j = [lens[0], lens[1], pixel[0], pixel[1]];
        [
            [q(k as f32 / 8.0), q(n as f32 / 8.0), q(j[0])],
            [q(j[1]), q(j[2]), q(j[3])],
        ]
    };
    let neutral = [q(0.0), q(1.0 / 8.0), q(0.5)];
    let check = |what: &str, got: [[u8; 3]; 3], want: [[f32; 3]; 3]| -> Result<()> {
        for (g, w) in got.iter().flatten().zip(want.iter().flatten()) {
            if (*g as f32 - w).abs() > 1.0 {
                bail!("{what}: got {got:?}, want {want:?}");
            }
        }
        Ok(())
    };
    let samples = 4;
    // Sub-frames average in linear light (#179).
    let mut mean = [[0f32; 3]; 2];
    for k in 0..samples {
        for (a, b) in mean
            .iter_mut()
            .flatten()
            .zip(written(k, samples).iter().flatten())
        {
            *a += (srgb_to_linear(*b as u8) / samples as f64) as f32;
        }
    }
    let mean = mean.map(|v| v.map(|l| linear_to_srgb(l as f64) as f32));
    let blurred = grab(true, n)?;
    check(
        "blurred frame vs the mean of its sub-frames",
        px(&blurred),
        [mean[0].map(f32::round), mean[1].map(f32::round), neutral],
    )?;
    // The layer sees each sample's values too (an encoding the shot below doesn't use).
    let want = [mean[1][2], mean[1][1], q(samples as f32 / 8.0)].map(f32::round);
    let got = layer_px(&blurred);
    if got.iter().zip(&want).any(|(g, w)| (g - w).abs() > 1.0) {
        bail!("layer in the blurred frame: got {got:?}, want {want:?}");
    }
    let sharp_layer = layer_px(&grab(false, n)?);
    let neutral_layer = [q(0.5), q(0.5), q(1.0 / 8.0)];
    if sharp_layer
        .iter()
        .zip(&neutral_layer)
        .any(|(g, w)| (g - w).abs() > 1.0)
    {
        bail!("layer without blur: got {sharp_layer:?}, want neutral");
    }
    expect_same(
        "sub-frame values run to run",
        &blurred,
        &grab(true, n)?,
        0,
        0.0,
    )?;
    // A closed shutter keeps the sub-frames (#174): the same values (the fixture doesn't
    // depend on time), so lens effects work without motion blur.
    let closed = dir.join("closed");
    std::fs::create_dir_all(&closed)?;
    for f in ["sub.glsl", "seen.glsl", "show.glsl"] {
        std::fs::copy(dir.join(f), closed.join(f))?;
    }
    let cm = movie(
        &closed,
        &SUBFRAME_MOVIE.replace("shutter = 180", "shutter = 0"),
    )?;
    let mut cr = renderer(gl, &cm)?;
    cr.set_readback(true);
    cr.set_motion_blur(true);
    cr.render(&cm, W, H, &FrameInfo::frame(&cm, n), true)
        .ok_or_else(|| anyhow!("nothing rendered"))?;
    let c = cr.read_output().ok_or_else(|| anyhow!("no output"))?;
    expect_same("shutter = 0 vs a 180° shutter", &c, &blurred, 0, 0.0)?;
    // The count set on the shot instead of the film: the same frame.
    let per_shot = dir.join("per-shot");
    std::fs::create_dir_all(&per_shot)?;
    for f in ["sub.glsl", "seen.glsl", "show.glsl"] {
        std::fs::copy(dir.join(f), per_shot.join(f))?;
    }
    let shot_film = SUBFRAME_MOVIE
        .replace("subframes = 4\nshutter = 180\n", "")
        .replace("duration=1\n", "duration=1\nsubframes = 4\nshutter = 180\n");
    if !shot_film.contains("duration=1\nsubframes = 4")
        || shot_film.starts_with("fps = 30\nsubframes")
    {
        bail!("the per-shot fixture didn't move the count to the shot");
    }
    let pm = movie(&per_shot, &shot_film)?;
    let mut pr = renderer(gl, &pm)?;
    pr.set_readback(true);
    pr.set_motion_blur(true);
    pr.render(&pm, W, H, &FrameInfo::frame(&pm, n), true)
        .ok_or_else(|| anyhow!("nothing rendered"))?;
    let ps = pr.read_output().ok_or_else(|| anyhow!("no output"))?;
    expect_same(
        "subframes on the shot vs on the film",
        &ps,
        &blurred,
        0,
        0.0,
    )?;
    let sharp = grab(false, n)?;
    let one = written(0, 1);
    check("without blur", px(&sharp), [one[0], one[1], neutral])?;
    if one != [neutral, [q(0.5); 3]] {
        bail!("sub-frame 0 of 1 isn't neutral: {one:?}");
    }
    Ok(format!(
        "samples of sub-frame 1: {:?}",
        crate::sampling::subframe_samples(seed, 1, 4)
    ))
}

/// Sub-frame sample sets (#187): `sampling::subframe_samples` has the contract's
/// properties (stratified per dimension and in 2-D, also over stretches of the shutter;
/// lens, pixel and time decorrelated; deterministic, per film and frame); a blurred
/// frame is the mean of the `iSubframeLens` / `iSubframePixel` each sub-frame saw for
/// its film and frame (a layer reading only them too: never cached as invariant), the
/// same run to run and different the next frame; a buffer and one sample
/// sees (0.5, 0.5).
pub(super) fn subframe_samples(gl: &Gl, dir: &Path) -> Result<String> {
    crate::sampling::properties(crate::sampling::subframe_samples)
        .map_err(|e| anyhow!("sample-set property: {e}"))?;
    write(
        dir,
        &[
            (
                "s.glsl",
                &scene(
                    "fragColor = uv.x < 0.5 ? vec4(iSubframeLens, iSubframePixel.x, 1.0)\n    : vec4(iSubframePixel.y, 0.0, 0.0, 1.0);",
                ),
            ),
            // A layer reading only the sample sets (no clock, no pass): not invariant
            // (#185), so drawn per sample; bottom left, its own lens point.
            (
                "l.glsl",
                &scene(
                    "fragColor = uv.y > 0.25 || uv.x > 0.5 ? vec4(0.0)\n    : vec4(iSubframeLens.yx, iSubframePixel.y, 1.0);",
                ),
            ),
            // Bottom right: what the buffer saw (one sample: 0.5).
            (
                "m.glsl",
                &scene(
                    "fragColor = uv.y > 0.25 || uv.x < 0.5 ? vec4(0.0)\n    : vec4(texture(iChannel0, vec2(0.5)).rgb, 1.0);",
                ),
            ),
            (
                "b.glsl",
                &scene("fragColor = vec4(iSubframeLens, iSubframePixel.x, 1.0);"),
            ),
        ],
    )?;
    let samples = 8;
    let m = movie(
        dir,
        &format!(
            "title = \"samples\"\nfps = 30\nsubframes = {samples}\nshutter = 180\n\
             [[shot]]\nid=\"a\"\nscene=\"s.glsl\"\nduration=1\n\
             [[buffer]]\nid=\"seen\"\nscene=\"b.glsl\"\nsize=[4, 4]\nformat=\"rgba32f\"\n\
             [[layer]]\nid=\"lens\"\nscene=\"l.glsl\"\n\
             [[layer]]\nid=\"show\"\nscene=\"m.glsl\"\nchannels=[\"@seen\"]\n"
        ),
    )?;
    let grab = |blur: bool, n: u64| -> Result<Frame> {
        let mut r = renderer(gl, &m)?;
        r.set_readback(true);
        r.set_motion_blur(blur);
        r.render(&m, W, H, &FrameInfo::frame(&m, n), true)
            .ok_or_else(|| anyhow!("nothing rendered"))?;
        r.read_output().ok_or_else(|| anyhow!("no output"))
    };
    let px = |f: &Frame| -> [f32; 4] {
        let (a, b) = (
            f[(W as usize / 4, H as usize / 2)],
            f[(W as usize * 3 / 4, H as usize / 2)],
        );
        [a[0], a[1], a[2], b[0]].map(|v| v as f32)
    };
    let low = |f: &Frame, x: usize| -> [f32; 3] {
        let p = f[(x, H as usize * 7 / 8)];
        [p[0], p[1], p[2]].map(|v| v as f32)
    };
    let (layer_x, buf_x) = (W as usize / 4, W as usize * 3 / 4);
    let want = |n: u64| -> [f32; 4] {
        let seed = crate::sampling::frame_seed("samples", n as i64);
        let mut mean = [0f64; 4];
        for k in 0..samples {
            let (l, p) = crate::sampling::subframe_samples(seed, k, samples);
            for (a, v) in mean.iter_mut().zip([l[0], l[1], p[0], p[1]]) {
                let q = (v * 255.0).round() as u8;
                *a += srgb_to_linear(q) / samples as f64;
            }
        }
        mean.map(|l| linear_to_srgb(l) as f32)
    };
    let close = |g: [f32; 4], w: [f32; 4]| g.iter().zip(&w).all(|(g, w)| (g - w).abs() <= 1.0);
    let n = 7;
    let blurred = grab(true, n)?;
    if !close(px(&blurred), want(n)) {
        bail!(
            "frame {n}: got {:?}, want the mean of the sub-frames' samples {:?}",
            px(&blurred),
            want(n)
        );
    }
    // The layer sees each sample's points (lens.y, lens.x, pixel.y): its mean, not
    // sample 0's, so it wasn't cached as invariant.
    let w = want(n);
    let layer_want = [w[1], w[0], w[3]];
    let got = low(&blurred, layer_x);
    if got
        .iter()
        .zip(&layer_want)
        .any(|(g, w)| (g - w).abs() > 1.0)
    {
        bail!("layer in frame {n}: got {got:?}, want the mean {layer_want:?}");
    }
    // The buffer steps once per frame: one sample, (0.5, 0.5).
    let got = low(&blurred, buf_x);
    if got.iter().any(|g| (g - 128.0).abs() > 1.0) {
        bail!("buffer saw {got:?}, want (0.5, 0.5, 0.5)");
    }
    let next = grab(true, n + 1)?;
    if !close(px(&next), want(n + 1)) || want(n) == want(n + 1) {
        bail!(
            "frame {}: got {:?}, want {:?} (not frame {n}'s)",
            n + 1,
            px(&next),
            want(n + 1)
        );
    }
    expect_same("sample sets run to run", &blurred, &grab(true, n)?, 0, 0.0)?;
    let sharp = px(&grab(false, n)?);
    if !close(sharp, [128.0; 4]) {
        bail!("one sample: got {sharp:?}, want (0.5, 0.5)");
    }
    Ok(String::new())
}

/// The player's sub-frame preview (#176): the cap halves a frame's count (one sub-frame
/// is the unblurred frame), a cap at or over the count and no cap are the film's frame
/// bit for bit (headless renders never set one), caps never touch a buffer's fold, and
/// with the GPU budget forced low the player's controller brings the count down to one
/// while playing without blocking, then back up to the film's count with room.
pub(super) fn subframe_preview(gl: &Gl, dir: &Path) -> Result<String> {
    write(
        dir,
        &[
            (
                "bar.glsl",
                &scene(
                    "float x = fract(iTime * 1.7);\n  float on = step(abs(uv.x - x), 0.08);\n  fragColor = vec4(on, 0.2 + 0.6 * uv.y, fract(float(iFrame) * 0.13), 1.0);",
                ),
            ),
            (
                "flat.glsl",
                &scene("fragColor = vec4(0.3, uv.x, 0.6, 1.0);"),
            ),
            (
                "hbar.glsl",
                &scene(
                    "float y = fract(iTime * 1.3);\n  float a = 0.5 * step(abs(uv.y - y), 0.1);\n  fragColor = vec4(a, a * 0.5, 0.0, a);",
                ),
            ),
            (
                "cnt.glsl",
                &scene(
                    "fragColor = texelFetch(iChannel0, ivec2(fragCoord), 0) + vec4(1.0 / 64.0);",
                ),
            ),
            ("zero.glsl", &scene("fragColor = vec4(0.0);")),
            (
                "show.glsl",
                &scene("fragColor = vec4(texture(iChannel0, uv).rgb, 1.0);"),
            ),
        ],
    )?;
    let m = movie(dir, &BLUR_MOVIE.replace("subframes = 5", "subframes = 8"))?;
    let grab = |r: &mut Renderer, n: u64, cap: Option<u32>| -> Result<Frame> {
        r.set_subframe_cap(cap);
        r.render(&m, W, H, &FrameInfo::frame(&m, n), true)
            .ok_or_else(|| anyhow!("nothing rendered"))?;
        r.read_output().ok_or_else(|| anyhow!("no output"))
    };
    let fresh = |m: &Movie| -> Result<Renderer> {
        let mut r = renderer(gl, m)?;
        r.set_readback(true);
        r.set_motion_blur(true);
        Ok(r)
    };
    let mut reference = fresh(&m)?;
    let mut r = fresh(&m)?;
    for n in [3u64, 10] {
        let film = grab(&mut reference, n, None)?;
        for (cap, drawn) in [(Some(4), 4), (Some(3), 2), (Some(2), 2)] {
            grab(&mut r, n, cap)?;
            if r.last_subframes() != (drawn, 8) {
                bail!(
                    "frame {n}, cap {cap:?}: drew {:?}, not ({drawn}, 8)",
                    r.last_subframes()
                );
            }
        }
        let one = grab(&mut r, n, Some(1))?;
        if r.last_subframes() != (1, 8) {
            bail!("frame {n}, cap 1: drew {:?}", r.last_subframes());
        }
        r.set_motion_blur(false);
        let sharp = grab(&mut r, n, None)?;
        r.set_motion_blur(true);
        if one.data() != sharp.data() {
            bail!("frame {n}: one sub-frame isn't the unblurred frame");
        }
        for cap in [Some(8), Some(64), None] {
            if grab(&mut r, n, cap)?.data() != film.data() || r.last_subframes() != (8, 8) {
                bail!(
                    "frame {n}, cap {cap:?}: not the film's frame ({:?})",
                    r.last_subframes()
                );
            }
        }
    }
    // Caps never touch the fold: frames drawn with one sub-frame, then the film's count.
    let mb = movie(dir, BLUR_BUFFER_MOVIE)?;
    let mut a = fresh(&mb)?;
    let mut b = fresh(&mb)?;
    for n in 0..6u64 {
        b.set_subframe_cap(Some(1 + (n % 2) as u32));
        b.render(&mb, W, H, &FrameInfo::frame(&mb, n), true)
            .ok_or_else(|| anyhow!("nothing rendered"))?;
    }
    b.set_subframe_cap(None);
    let want = {
        a.render(&mb, W, H, &FrameInfo::frame(&mb, 6), true)
            .ok_or_else(|| anyhow!("nothing rendered"))?;
        a.read_output().ok_or_else(|| anyhow!("no output"))?
    };
    b.render(&mb, W, H, &FrameInfo::frame(&mb, 6), true)
        .ok_or_else(|| anyhow!("nothing rendered"))?;
    if b.read_output().ok_or_else(|| anyhow!("no output"))?.data() != want.data() {
        bail!("a buffer's state changed with the preview's cap");
    }
    // The controller, playing (never blocking) as the player does.
    let mut p = renderer(gl, &m)?;
    if !p.has_gpu_timer() {
        return Ok("no GPU timer: the preview draws one sub-frame while playing".into());
    }
    p.set_motion_blur(true);
    p.render(&m, W, H, &FrameInfo::frame(&m, 0), true)
        .ok_or_else(|| anyhow!("nothing rendered"))?;
    let (loads, catchups) = (p.blocking_texture_loads, p.blocking_catchups);
    let mut cap = crate::movie::MAX_SUBFRAMES;
    let mut path = vec![];
    for (budget, want) in [(0.001f32, 1u32), (1.0e6, 8)] {
        let mut recent: Vec<f32> = vec![];
        let mut reached = false;
        // Bounded by wall time, not a frame count: timer results arrive when the GPU
        // gets to them, and a busy driver (NVIDIA, late in a full selftest run) can
        // hold every query in flight for hundreds of quick iterations.
        let deadline = Instant::now() + std::time::Duration::from_secs(30);
        let mut i = 0u64;
        while Instant::now() < deadline {
            let n = i % m.frame_count();
            i += 1;
            let info = FrameInfo::frame(&m, n);
            p.pump(&m, info.t, false);
            p.set_subframe_cap(Some(cap));
            let _ = p.render(&m, W, H, &info, false);
            // The player presents every frame; flush as a swap would, so the queued
            // frame (and its timer query) reaches the GPU.
            unsafe { gl.flush() };
            if let Some(g) = p.gpu_ms() {
                recent.push(g);
            }
            if recent.len() >= 8 {
                let avg = recent.iter().rev().take(8).sum::<f32>() / 8.0;
                let (drawn, full) = p.last_subframes();
                if let Some(c) = crate::app::next_subframes(drawn, full, avg, budget, true) {
                    cap = c;
                    path.push(c);
                    recent.clear();
                }
            }
            if p.last_subframes().0 == want {
                reached = true;
                break;
            }
        }
        if !reached {
            bail!(
                "budget {budget} ms: the count never reached {want} (caps {path:?}, last {:?})",
                p.last_subframes()
            );
        }
    }
    if p.blocking_texture_loads != loads || p.blocking_catchups != catchups {
        bail!("the preview blocked while playing");
    }
    Ok(format!("caps while adapting: {path:?}"))
}

/// #202: a frozen outgoing shot's sample state (iSubframe, iSubframeLens/Pixel) is the
/// transition start's, so a frame drawn on its own matches one drawn after an earlier
/// frame of the transition filled the freeze cache.
pub(super) fn freeze_samples(gl: &Gl, dir: &Path) -> Result<String> {
    write(
        dir,
        &[
            (
                "a.glsl",
                &scene(
                    "fragColor = vec4(iSubframeLens, iSubframePixel.x * 0.5 + float(iSubframe) * 0.125, 1.0);",
                ),
            ),
            ("b.glsl", &scene("fragColor = vec4(0.0, 0.0, 1.0, 1.0);")),
            (
                "hold.glsl",
                "vec4 transition(vec2 uv) { return getFromColor(uv); }\n",
            ),
        ],
    )?;
    let m = movie(
        dir,
        "fps = 10\nsubframes = 4\nshutter = 0\n\
         [[shot]]\nid=\"a\"\nscene=\"a.glsl\"\nduration=1\n\
         [[shot]]\nid=\"b\"\nscene=\"b.glsl\"\nduration=1\n\
         transition = { type = \"hold.glsl\", duration = 0.8, freeze = true }\n",
    )?;
    let frame = |r: &mut crate::gfx::Renderer, n: u64| -> Result<Frame> {
        r.render(&m, W, H, &FrameInfo::frame(&m, n), true)
            .ok_or_else(|| anyhow!("nothing rendered at frame {n}"))?;
        r.read_output().ok_or_else(|| anyhow!("no output"))
    };
    let fresh = || -> Result<crate::gfx::Renderer> {
        let mut r = renderer(gl, &m)?;
        r.set_readback(true);
        r.set_motion_blur(true);
        Ok(r)
    };
    // The transition runs 0.2..1.0 s: frames 3 and 5 are both inside it.
    let mut warm = fresh()?;
    frame(&mut warm, 3)?;
    let after = frame(&mut warm, 5)?;
    let alone = frame(&mut fresh()?, 5)?;
    expect_same(
        "frame 5 after frame 3 vs on its own",
        &after,
        &alone,
        0,
        0.0,
    )?;
    let first = frame(&mut fresh()?, 3)?;
    expect_same("frame 3 vs frame 5 (frozen)", &first, &alone, 0, 0.0)?;
    Ok("frozen frames 3 and 5 match, cold and cached".into())
}
