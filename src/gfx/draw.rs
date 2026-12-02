//! The render path: `render_at`, drawing a sequence, the scene pass, layer composites.

use super::*;

impl Renderer {
    /// Render the movie at `info.t` into the output texture (w × h).
    /// With `blocking = false` it returns None when a shot's program isn't compiled
    /// yet (keep showing the previous frame); with `true` it compiles on the spot.
    pub fn render(
        &mut self,
        movie: &Movie,
        w: i32,
        h: i32,
        info: &FrameInfo,
        blocking: bool,
    ) -> Option<glow::Texture> {
        if self.motion_blur && movie.subframes.is_some() {
            let n = film_frame(movie, info.t);
            let full = movie.blur_samples_at(n, info.t as f64);
            let count = full.len() as u32;
            let samples = match self.subframe_cap {
                Some(cap) if cap < count => movie.blur_samples_capped(n, info.t as f64, cap),
                _ => full,
            };
            let drawn = samples.len() as u32;
            if drawn > 1 {
                let gl = self.gl.clone();
                if let Some(t) = &mut self.timer {
                    t.begin_frame(&gl);
                }
                let r = self.render_blurred(movie, w, h, info, n, &samples, blocking);
                if let Some(t) = &mut self.timer {
                    t.end_frame(&gl, r.is_some().then_some(drawn));
                }
                if r.is_some() {
                    self.last_subframes = (drawn, count);
                }
                self.audit("render");
                return r;
            }
            // One sub-frame (the film's, or the preview's cap): drawn as a frame
            // without blur, at the frame's time.
            let r = self.render_plain(movie, w, h, info, blocking);
            if r.is_some() {
                self.last_subframes = (1, count);
            }
            return r;
        }
        let r = self.render_plain(movie, w, h, info, blocking);
        if r.is_some() {
            // The film's count even with blur off, for the player's stats.
            let full = match movie.subframes {
                Some(_) => movie
                    .blur_samples_at(film_frame(movie, info.t), info.t as f64)
                    .len() as u32,
                None => 1,
            };
            self.last_subframes = (1, full);
        }
        r
    }

    /// A frame drawn once (no sub-frames): frees motion blur's targets.
    fn render_plain(
        &mut self,
        movie: &Movie,
        w: i32,
        h: i32,
        info: &FrameInfo,
        blocking: bool,
    ) -> Option<glow::Texture> {
        if let Some(a) = self.accum.take() {
            unsafe {
                self.gl.free_framebuffer(a.fbo);
                self.gl.free_texture(a.tex);
            }
        }
        self.free_blur_layers(true);
        free_aux(&self.gl, &mut self.blur_aux);
        self.render_at(movie, w, h, info, movie.at(info.t), blocking)
    }

    /// Motion blur (#170): film frame n (the one on screen at `info.t`) as the mean of
    /// the whole frame drawn at `info.t` + each offset of `samples`
    /// (`Movie::blur_samples_at(n, info.t)`), decoded to
    /// linear light and summed with each sample's weight (#186) in an RGBA32F target (#179), then
    /// encoded back to sRGB into the output. None (never a single sample passed off as
    /// the mean) unless both linear passes are ready. Every sample
    /// renders frame n: iFrame, buffer state and footage frames are frame n's (comps:
    /// the comp frame at the frame's own time); iTime, the timeline, layers, comps and
    /// transitions follow the sample's time.
    #[allow(clippy::too_many_arguments)]
    fn render_blurred(
        &mut self,
        movie: &Movie,
        w: i32,
        h: i32,
        info: &FrameInfo,
        n: u64,
        samples: &[(f64, f64)],
        blocking: bool,
    ) -> Option<glow::Texture> {
        let (w, h) = (w.max(1), h.max(1));
        // Each frame starts clear; the first sample's footage failure is kept (#201).
        self.footage_failure = None;
        let mut failure: Option<String> = None;
        // `composite_into` skips a program that isn't ready: the output would be the last
        // sample. Both passes compile in `set_movie`, so this only fails with them.
        // linear-hdr (#184): samples are linear already (copied in from the float
        // `final_pic`) and the output transform is the resolve.
        let (to_linear, from_linear, sample) = if self.hdr {
            (self.copy?, self.output?, Which::Linear)
        } else {
            let (a, b) = self.linear?;
            (a, b, Which::Out)
        };
        if self.prog(to_linear).is_none() || self.prog(from_linear).is_none() {
            return None;
        }
        // Samples after the frame's time (#186: centred or leading) still render frame n.
        let seed = crate::sampling::frame_seed(&movie.title, n as i64);
        let flip = self.flip_output;
        let mut done = Some(());
        // #185: the cache lives for this frame only (its decisions are per frame).
        for b in &mut self.blur_layers {
            b.key = None;
            b.used = false;
        }
        // #177: the outputs come from the sample nearest the frame's time (earliest on a
        // tie), and every sample's layers read them: with outputs read, that sample is
        // drawn first and its picture track's outputs kept in `blur_aux`.
        let film_aux = movie.aux.any() && self.aux_copy.is_some();
        let nearest = (0..samples.len())
            .min_by(|&a, &b| {
                let (x, y) = (samples[a].0, samples[b].0);
                x.abs().total_cmp(&y.abs()).then(x.total_cmp(&y))
            })
            .unwrap_or(0);
        let order: Vec<usize> = if film_aux {
            std::iter::once(nearest)
                .chain((0..samples.len()).filter(|&k| k != nearest))
                .collect()
        } else {
            free_aux(&self.gl, &mut self.blur_aux);
            (0..samples.len()).collect()
        };
        for (step, &k) in order.iter().enumerate() {
            let (o, weight) = samples[k];
            let weight = weight as f32;
            let t = movie.wrap_precise(info.t as f64 + o);
            let sub = FrameInfo { t, ..*info };
            // Wrapped, as comp times are derived from the (wrapped) sample time: a comp
            // then finds the comp frame of the frame's own time, over a loop's seam too.
            let offset = t - info.t;
            self.subframe = SubSample::new(seed, k as i32, samples.len() as i32);
            // Samples are drawn upright and the resolve flips once, as a frame would.
            self.flip_output = false;
            self.skip_output = self.hdr;
            let r = self.render_at_inner(movie, w, h, &sub, movie.at(t), n, offset, blocking);
            self.skip_output = false;
            self.flip_output = flip;
            self.subframe = SubSample::NEUTRAL;
            // A later sample without footage must not clear an earlier one's failure.
            if failure.is_none() {
                failure = self.footage_failure.take();
            }
            if r.is_none() {
                done = None;
                break;
            }
            if film_aux
                && step == 0
                && let Some(a) = self.seqs[0].aux_picture.as_ref()
            {
                let size = a.depth.alloc;
                ensure_aux(&self.gl, &mut self.blur_aux, None, size);
                let fbo = self.blur_aux.as_ref().unwrap().velocity.fbo;
                self.cur = 0;
                self.aux_copy_into(Which::Picture, false, fbo, size);
                self.blur_aux_on = true;
            }
            let fresh = !self.accum.as_ref().is_some_and(|a| a.alloc == (w, h));
            if fresh {
                if let Some(a) = self.accum.take() {
                    unsafe {
                        self.gl.free_framebuffer(a.fbo);
                        self.gl.free_texture(a.tex);
                    }
                }
                self.accum = Some(super::fold::new_target(
                    &self.gl,
                    (w, h),
                    crate::movie::BufferFormat::Rgba32f,
                ));
            }
            unsafe {
                if step == 0 {
                    let a = self.accum.as_ref().unwrap();
                    self.gl.bind_framebuffer(glow::FRAMEBUFFER, Some(a.fbo));
                    self.gl.viewport(0, 0, w, h);
                    self.gl.clear_color(0.0, 0.0, 0.0, 0.0);
                    self.gl.clear(glow::COLOR_BUFFER_BIT);
                }
                self.gl.enable(glow::BLEND);
                self.gl.blend_equation(glow::FUNC_ADD);
                self.gl.blend_color(0.0, 0.0, 0.0, weight);
                self.gl.blend_func(glow::CONSTANT_ALPHA, glow::ONE);
            }
            self.composite_into(
                to_linear,
                sample,
                sample,
                0.0,
                (w, h),
                Some(Which::Accum),
                None,
            );
            unsafe {
                self.gl.disable(glow::BLEND);
                self.gl.blend_func(glow::ONE, glow::ZERO);
                self.gl.blend_color(0.0, 0.0, 0.0, 0.0);
            }
        }
        self.free_blur_layers(false);
        self.blur_aux_on = false;
        self.footage_failure = failure;
        done?;
        // The resolve: the linear mean, sRGB-encoded into the RGBA8 output (flipped for
        // readback if asked).
        self.composite_into(
            from_linear,
            Which::Accum,
            Which::Accum,
            0.0,
            (w, h),
            None,
            None,
        );
        unsafe {
            self.gl.bind_framebuffer(glow::FRAMEBUFFER, None);
            self.gl.use_program(None);
            self.gl.bind_vertex_array(None);
        }
        self.out.as_ref().map(|t| t.tex)
    }

    /// Free the invariant-layer cache's targets (#185): all of them, or those this
    /// frame didn't use (the GL object ledger: hold only what the film and size need).
    fn free_blur_layers(&mut self, all: bool) {
        for b in &mut self.blur_layers {
            if all || !b.used {
                b.key = None;
                if let Some(t) = b.target.take() {
                    unsafe {
                        self.gl.free_framebuffer(t.fbo);
                        self.gl.free_texture(t.tex);
                    }
                }
            }
        }
        if all {
            self.blur_layers.clear();
        }
    }

    /// Whether a film layer's scene can't change across this frame's sub-frames
    /// (#185), so it is drawn once and reused. Conservative, and a function of the
    /// film, the frame and the layer's linked program only, never of timing: the
    /// program reads no clock uniform (the driver drops unused ones), its animated
    /// uniforms aren't read, and its channels are textures, text or footage (frame n's
    /// on every sample), never another pass (`@input`, a layer, a comp, a buffer).
    /// Cue defines and the textures are in the keys the cached draw is matched on.
    fn layer_invariant(&self, k: &ShotKeys, uniforms: &[(String, crate::anim::Anim)]) -> bool {
        if self.blur_force_invariant {
            return true;
        }
        let Some(p) = self.prog(k.scene) else {
            return false;
        };
        const CLOCKS: [&str; 10] = [
            "iTime",
            "iMovieTime",
            "iShotTime",
            "iShotProgress",
            "iSubframe",
            "iSubframeLens",
            "iSubframePixel",
            "iDate",
            "iChannelTime",
            "iMouse",
        ];
        CLOCKS.iter().all(|u| p.loc(u).is_none())
            && uniforms
                .iter()
                .all(|(name, a)| matches!(a, crate::anim::Anim::Const(_)) || p.loc(name).is_none())
            && k.channels.iter().flatten().all(|c| !is_pass_key(c.tex))
    }

    /// Like `render`, but for an explicit timeline position (tests use this to
    /// render a transition at an exact progress).
    pub fn render_at(
        &mut self,
        movie: &Movie,
        w: i32,
        h: i32,
        info: &FrameInfo,
        at: At,
        blocking: bool,
    ) -> Option<glow::Texture> {
        let n = film_frame(movie, info.t);
        let r = self.render_at_inner(movie, w, h, info, at, n, 0.0, blocking);
        self.audit("render_at");
        r
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn render_at_inner(
        &mut self,
        movie: &Movie,
        w: i32,
        h: i32,
        info: &FrameInfo,
        at: At,
        n: u64,
        offset: f32,
        blocking: bool,
    ) -> Option<glow::Texture> {
        let copy = self.copy?;
        // #184: a linear-hdr frame shows only through its output transform.
        let output = if self.hdr {
            let o = self.output?;
            self.prog(o)?;
            Some(o)
        } else {
            if let Some(t) = self.final_pic.take() {
                unsafe {
                    self.gl.free_framebuffer(t.fbo);
                    self.gl.free_texture(t.tex);
                }
            }
            None
        };
        let (w, h) = (w.max(1), h.max(1));
        let sw = ((w as f32 * info.scale).round() as i32).clamp(1, w);
        let sh = ((h as f32 * info.scale).round() as i32).clamp(1, h);
        self.poll_timer();
        if invalid_at(movie, at) {
            return None;
        }
        // Decide everything first (#74): the film's needed shots and active layers, and,
        // depth first, every comp instance they show, each ready (or its fallback). A
        // frame shows only when all of it is, so playback never shows what `still`
        // wouldn't. Films without comps plan exactly the old frame.
        let mut insts: Vec<(InstKey, SeqPlan)> = vec![];
        self.comp_req.clear();
        // Buffers (#134) step to frame n first (catching up if needed): a frame shows
        // only once every active buffer holds its state at n.
        self.fold_out = (w, h);
        // A comp's catch-up (#138) is reported only while this frame still waits for
        // it: a comp no longer shown (a seek out of its span) mustn't hold the player.
        for f in self.folds.iter_mut().skip(1) {
            f.clear_progress();
        }
        if !self.advance_to(movie, 0, n, (w, h), blocking) {
            self.comp_seen = std::mem::take(&mut self.comp_req);
            self.unbind_after_steps();
            return None;
        }
        let root = self.plan_seq(
            movie,
            0,
            at,
            SeqClock {
                t: info.t,
                frame: info.frame,
                n,
                offset,
            },
            (w, h),
            (sw, sh),
            blocking,
            &mut insts,
        );
        self.comp_seen = std::mem::take(&mut self.comp_req);
        let Some(root) = root else {
            // A comp's buffers (#138) may have stepped while this frame was planned.
            self.unbind_after_steps();
            return None;
        };
        let plans: Vec<&SeqPlan> = insts.iter().map(|(_, p)| p).chain([&root]).collect();
        let all_keys: Vec<ShotKeys> = plans
            .iter()
            .flat_map(|p| {
                p.shots
                    .iter()
                    .map(|s| s.0)
                    .chain(p.layers.iter().map(|l| l.2))
            })
            .collect();
        // A footage frame that failed to decode reads black (a broken still texture
        // too); headless commands refuse such a frame (`footage_failure`).
        self.footage_failure = all_keys
            .iter()
            .flat_map(|k| k.channels.iter().flatten())
            .filter(|c| c.footage.is_some())
            .find_map(|c| match &self.textures.get(&c.tex)?.state {
                TexState::Failed(m) => Some(m.clone()),
                _ => None,
            });
        let frame_no = self.frame_no;
        for k in &all_keys {
            for x in [Some(k.scene), k.trans].into_iter().flatten() {
                if let Some(e) = self.programs.get_mut(&x) {
                    e.last_used = frame_no;
                }
            }
            for c in k.channels.iter().flatten() {
                if let Some(e) = self.textures.get_mut(&c.tex) {
                    e.last_used = frame_no;
                }
            }
        }
        if let Some(timer) = &mut self.timer {
            timer.begin(&self.gl);
        }
        ensure_target(&self.gl, &mut self.out, w, h, false);
        if self.inst.len() < insts.len() {
            self.inst.resize_with(insts.len(), || None);
        }
        // Comp instances first (each is complete before anything reads it), then the film.
        for (i, (k, p)) in insts.iter().enumerate() {
            ensure_target(&self.gl, &mut self.inst[i], k.dest.0, k.dest.1, self.hdr);
            self.draw_seq(movie, p, copy, Some(Which::Inst(i)), k.dest);
        }
        // #177: outputs only for this frame's instances of comps whose outputs are read.
        for i in 0..self.inst_aux.len() {
            let keep = insts
                .get(i)
                .is_some_and(|(_, p)| seq_movie(movie, p.seq).aux.any());
            if !keep {
                free_aux(&self.gl, &mut self.inst_aux[i]);
            }
        }
        match output {
            // #184: the finished picture stays linear in a float target; the output
            // transform maps it into `out` (motion blur's samples stop before it).
            Some(o) => {
                ensure_target(&self.gl, &mut self.final_pic, w, h, true);
                self.draw_seq(movie, &root, copy, Some(Which::Linear), (w, h));
                if !self.skip_output {
                    self.composite_into(o, Which::Linear, Which::Linear, 0.0, (w, h), None, None);
                }
            }
            None => {
                self.draw_seq(movie, &root, copy, None, (w, h));
            }
        }
        self.cur = 0;
        if let Some(timer) = &mut self.timer {
            timer.end(&self.gl);
        }
        unsafe {
            self.gl.bind_framebuffer(glow::FRAMEBUFFER, None);
            self.gl.use_program(None);
            self.gl.bind_vertex_array(None);
        }
        self.out.as_ref().map(|t| t.tex)
    }

    /// Leave GL as a finished frame does after buffer steps drew into their targets and
    /// the frame wasn't drawn, or the player's UI paints into the last ring's
    /// framebuffer (a flicker, and corrupt state).
    pub(super) fn unbind_after_steps(&self) {
        unsafe {
            self.gl.bind_framebuffer(glow::FRAMEBUFFER, None);
            self.gl.use_program(None);
            self.gl.bind_vertex_array(None);
        }
    }

    /// Draw a planned sequence (#74) into `dest` (None: the output, flipped for
    /// readback when asked) at `dsize`: the picture track, then its layers. Returns the
    /// held layers' outputs as passes (`LAYER_TEX - j`: a buffer step reads them, #138).
    #[allow(clippy::type_complexity)]
    pub(super) fn draw_seq(
        &mut self,
        film: &Movie,
        p: &SeqPlan,
        copy: u64,
        dest: Option<Which>,
        dsize: (i32, i32),
    ) -> Vec<(u64, (glow::Texture, usize, usize))> {
        let m = seq_movie(film, p.seq);
        self.cur = p.seq;
        let (w, h) = p.full;
        let (sw, sh) = p.scaled;
        let info = FrameInfo {
            t: p.t,
            dt: m.fps_den as f32 / m.fps_num as f32,
            frame: p.frame,
            scale: sw as f32 / w as f32,
        };
        let s = self.cur;
        ensure_target(&self.gl, &mut self.seqs[s].a, w, h, self.hdr);
        ensure_target(&self.gl, &mut self.seqs[s].b, w, h, self.hdr);
        // #177: a sequence whose outputs are read draws its scenes with them and keeps
        // the picture track's in `aux_picture` (so the picture goes into `picture`);
        // otherwise exactly the old path, holding none.
        let aux = m.aux.any() && self.aux_copy.is_some_and(|k| self.prog(k).is_some());
        if aux {
            let t = &mut self.seqs[s];
            ensure_target(&self.gl, &mut t.picture, w, h, self.hdr);
            let (ca, cb) = (t.a.as_ref().map(|t| t.tex), t.b.as_ref().map(|t| t.tex));
            ensure_aux(&self.gl, &mut t.aux_a, ca, (w, h));
            ensure_aux(&self.gl, &mut t.aux_b, cb, (w, h));
            ensure_aux(&self.gl, &mut t.aux_picture, None, (w, h));
        } else {
            let t = &mut self.seqs[s];
            for a in [
                &mut t.aux_a,
                &mut t.aux_b,
                &mut t.aux_freeze,
                &mut t.aux_picture,
            ] {
                free_aux(&self.gl, a);
            }
        }
        // With layers, the picture track goes into a working picture first.
        let over = p.over;
        let pic_dest = if over.is_some() || aux {
            Some(Which::Picture)
        } else {
            dest
        };
        let pic_size = if over.is_some() || aux { (w, h) } else { dsize };
        if over.is_some() {
            let t = &mut self.seqs[s];
            ensure_target(&self.gl, &mut t.picture, w, h, self.hdr);
            ensure_target(&self.gl, &mut t.work[0], w, h, self.hdr);
            ensure_target(&self.gl, &mut t.work[1], w, h, self.hdr);
            ensure_target(&self.gl, &mut t.layer, w, h, self.hdr);
            t.held.resize_with(m.layers.len(), || None);
        }
        match p.at {
            At::Shot { shot, local } => {
                let (k, inst) = p.shots[0];
                let from = match inst {
                    Some(i) => Which::Inst(i),
                    None => {
                        let mut item = Item::shot(&m.shots[shot], local);
                        item.passes = self.inst_passes(&p.chans[0]);
                        self.draw_scene(k, &item, local, Which::A, sw, sh, &info, m);
                        Which::A
                    }
                };
                self.composite_into(copy, from, from, 0.0, pic_size, pic_dest, None);
                if aux {
                    self.aux_pass(from, false, (w, h));
                }
            }
            At::Transition {
                from,
                to,
                from_local,
                to_local,
                progress,
            } => {
                // checked by invalid_at before any GL work
                let Some(tr) = m.shots[to].transition_in.as_ref() else {
                    unreachable!()
                };
                let (k0, inst0) = p.shots[0];
                let (k1, inst1) = p.shots[1];
                let from_target = if let Some(i) = inst0 {
                    Which::Inst(i)
                } else if tr.freeze {
                    let key = (to, self.generation, k0);
                    // #177: fresh outputs beside the freeze mean drawing it again.
                    let mut fresh = false;
                    if aux {
                        ensure_target(&self.gl, &mut self.seqs[s].freeze, w, h, self.hdr);
                        let t = &mut self.seqs[s];
                        let c = t.freeze.as_ref().map(|t| t.tex);
                        fresh = ensure_aux(&self.gl, &mut t.aux_freeze, c, (w, h));
                    }
                    if fresh
                        || self.seqs[s].freeze_key != Some(key)
                        || self.seqs[s]
                            .freeze
                            .as_ref()
                            .is_none_or(|f| f.alloc != (w, h))
                    {
                        ensure_target(&self.gl, &mut self.seqs[s].freeze, w, h, self.hdr);
                        let freeze_local = m.shots[to].start - m.shots[from].start;
                        let mut item = Item::shot(&m.shots[from], freeze_local);
                        item.passes = self.inst_passes(&p.chans[0]);
                        // The frame at the transition's start, iFrame and iMovieTime too,
                        // so a redrawn freeze (one that reads a comp) stays still.
                        let finfo = FrameInfo {
                            scale: info.scale,
                            ..FrameInfo::at(m, m.shots[to].start)
                        };
                        // Sample state too (#202): the transition start's seed and its first
                        // sub-frame, not the frame being drawn's, so a frozen picture doesn't
                        // depend on which frame filled the cache.
                        let saved = self.subframe;
                        if saved.n > 1 {
                            let seed = crate::sampling::frame_seed(
                                &m.title,
                                film_frame(m, m.shots[to].start) as i64,
                            );
                            self.subframe = SubSample::new(seed, 0, saved.n);
                        }
                        self.draw_scene(k0, &item, freeze_local, Which::Freeze, sw, sh, &finfo, m);
                        self.subframe = saved;
                        // A frame that reads a comp isn't kept: the comp may move.
                        self.seqs[s].freeze_key = p.chans[0].is_empty().then_some(key);
                    }
                    Which::Freeze
                } else {
                    let mut item = Item::shot(&m.shots[from], from_local);
                    item.passes = self.inst_passes(&p.chans[0]);
                    self.draw_scene(k0, &item, from_local, Which::A, sw, sh, &info, m);
                    Which::A
                };
                let to_target = match inst1 {
                    Some(i) => Which::Inst(i),
                    None => {
                        let mut item = Item::shot(&m.shots[to], to_local);
                        item.passes = self.inst_passes(&p.chans[1]);
                        self.draw_scene(k1, &item, to_local, Which::B, sw, sh, &info, m);
                        Which::B
                    }
                };
                let eased = tr.ease.apply(progress);
                let tp = k1.trans.filter(|k| self.prog(*k).is_some()).unwrap_or(copy);
                self.composite_into(tp, from_target, to_target, eased, pic_size, pic_dest, None);
                // #177: outputs can't be blended: the outgoing shot's until half way
                // (a frozen one standing still), then the incoming one's.
                if aux {
                    let (src, still) = if progress < 0.5 {
                        (from_target, matches!(from_target, Which::Freeze))
                    } else {
                        (to_target, false)
                    };
                    self.aux_pass(src, still, (w, h));
                }
            }
        }
        // #177: the picture track's outputs, for layers and buffer steps; a comp
        // instance keeps its own copy (instances of one comp share these targets).
        let mut aux_passes: Vec<(u64, (glow::Texture, usize, usize))> = vec![];
        if aux {
            if over.is_none() && dest != Some(Which::Picture) {
                self.composite_into(copy, Which::Picture, Which::Picture, 0.0, dsize, dest, None);
            }
            if let Some(Which::Inst(i)) = dest {
                if self.inst_aux.len() <= i {
                    self.inst_aux.resize_with(i + 1, || None);
                }
                ensure_aux(&self.gl, &mut self.inst_aux[i], None, dsize);
                let fbo = self.inst_aux[i].as_ref().unwrap().velocity.fbo;
                self.aux_copy_into(Which::Picture, false, fbo, dsize);
            }
            let a = self.seqs[s].aux_picture.as_ref().unwrap();
            let blur = self
                .blur_aux
                .as_ref()
                .filter(|_| self.blur_aux_on && p.seq == 0 && p.step.is_none());
            let a = blur.unwrap_or(a);
            aux_passes.push((DEPTH_TEX, (a.depth.tex, w as usize, h as usize)));
            aux_passes.push((VELOCITY_TEX, (a.velocity.tex, w as usize, h as usize)));
        }
        let Some(over) = over else { return aux_passes };
        // Each layer bottom to top: draw it at its scale (premultiplied), then
        // composite it over the picture so far (the engine's source-over, or its blend
        // pass; × opacity, × matte) into a working picture; the picture track stays in
        // its own target for `@picture`. A layer that later layers read (or use as a
        // matte) draws into a target of exactly its size and stays there for them. The
        // last working picture is copied to `dest`.
        // A buffer step's composite (#138) also holds the layers buffers read.
        let readers = m.layers.iter().map(|l| &l.channels).chain(
            m.buffers
                .iter()
                .filter(|_| p.step.is_some())
                .map(|b| &b.channels),
        );
        let read: std::collections::HashSet<usize> = readers
            .flat_map(|c| c.iter().flatten())
            .filter_map(|c| match c.source {
                crate::movie::Source::Layer { index, .. } => Some(index),
                _ => None,
            })
            .chain(m.layers.iter().filter_map(|l| match l.matte?.source {
                crate::movie::MatteSource::Layer(j) => Some(j),
                _ => None,
            }))
            .collect();
        let full = (w as usize, h as usize);
        let picture = self.seqs[s].picture.as_ref().unwrap().tex;
        let mut held: Vec<(u64, (glow::Texture, usize, usize))> = vec![];
        let mut cur = Which::Picture;
        let n_shots = p.shots.len();
        for (li, &(j, local, k, inst, matte_inst)) in p.layers.iter().enumerate() {
            let layer = &m.layers[j];
            let (lw, lh) = match layer.scale {
                None => (sw, sh),
                Some(sc) => (
                    ((w as f32 * sc).round() as i32).clamp(1, w),
                    ((h as f32 * sc).round() as i32).clamp(1, h),
                ),
            };
            let into = match inst {
                Some(i) => Which::Inst(i),
                None => {
                    let below = self.target(cur).tex;
                    let mut passes = vec![
                        (INPUT_TEX, (below, full.0, full.1)),
                        (PICTURE_TEX, (picture, full.0, full.1)),
                    ];
                    passes.extend(held.iter().copied());
                    passes.extend(aux_passes.iter().copied());
                    passes.extend(self.inst_passes(&p.chans[n_shots + li]));
                    let bn = p.step.unwrap_or(self.folds[p.seq].n);
                    passes.extend(self.buf_passes(m, p.seq, &layer.channels, bn));
                    let item = Item {
                        start: layer.start,
                        duration: layer.duration(),
                        itime: layer.scene_time(local),
                        uniforms: &layer.uniforms,
                        opacity: Some(layer.opacity_at(local)),
                        passes,
                    };
                    // #185: a film layer invariant over a blurred frame draws once.
                    let cache = self.blur_cache
                        && self.subframe.n > 1
                        && p.seq == 0
                        && p.step.is_none()
                        && self.layer_invariant(&k, &layer.uniforms);
                    if cache {
                        if self.blur_layers.len() < m.layers.len() {
                            self.blur_layers
                                .resize_with(m.layers.len(), Default::default);
                        }
                        let hdr = self.hdr;
                        // The layout of the target it replaces: exactly the layer's size
                        // when held, else full size with the layer in the corner (the
                        // composite then samples it the same way; the Apple Software
                        // Renderer differed by 1/255 at a render scale of 0.73).
                        let (aw, ah) = if read.contains(&j) { (lw, lh) } else { (w, h) };
                        let b = &mut self.blur_layers[j];
                        b.used = true;
                        let hit = b.key == Some((k, (lw, lh)));
                        if !hit {
                            ensure_target(&self.gl, &mut b.target, aw, ah, hdr);
                            b.key = Some((k, (lw, lh)));
                            self.draw_scene(k, &item, local, Which::Cached(j), lw, lh, &info, m);
                        }
                        Which::Cached(j)
                    } else {
                        let into = if read.contains(&j) {
                            ensure_target(&self.gl, &mut self.seqs[s].held[j], lw, lh, self.hdr);
                            Which::Held(j)
                        } else {
                            Which::Layer
                        };
                        self.draw_scene(k, &item, local, into, lw, lh, &info, m);
                        into
                    }
                }
            };
            if read.contains(&j) {
                let t = self.target(into);
                held.push((
                    LAYER_TEX - j as u64,
                    (t.tex, t.used.0 as usize, t.used.1 as usize),
                ));
            }
            // The matte (#74): an earlier layer's held output (black when it isn't
            // drawn this frame) or a comp instance.
            let matte = layer.matte.map(|mt| {
                let tex = match mt.source {
                    crate::movie::MatteSource::Layer(i) => held
                        .iter()
                        .find(|(key, _)| *key == LAYER_TEX - i as u64)
                        .map_or(self.clear, |(_, (t, _, _))| *t),
                    crate::movie::MatteSource::Comp(_) => {
                        self.inst[matte_inst.unwrap()].as_ref().unwrap().tex
                    }
                };
                (tex, mt.luma, mt.invert)
            });
            let next = match cur {
                Which::Work(0) => Which::Work(1),
                _ => Which::Work(0),
            };
            let base_over = match matte {
                Some(_) => self.over_matte.unwrap_or(over),
                None => over,
            };
            let prog = k
                .trans
                .filter(|b| self.prog(*b).is_some())
                .unwrap_or(base_over);
            self.composite_into(
                prog,
                cur,
                into,
                layer.opacity_at(local),
                (w, h),
                Some(next),
                matte,
            );
            cur = next;
        }
        self.composite_into(copy, cur, cur, 0.0, dsize, dest, None);
        held.extend(aux_passes);
        held
    }

    /// The outputs (#177) beside a scene target of the current sequence, if it has them.
    fn scene_aux(&self, w: Which) -> Option<&AuxSet> {
        let s = self.seqs.get(self.cur)?;
        match w {
            Which::A => s.aux_a.as_ref(),
            Which::B => s.aux_b.as_ref(),
            Which::Freeze => s.aux_freeze.as_ref(),
            _ => None,
        }
    }

    /// The outputs (#177) of a picture-track source: a scene target, the picture, or a
    /// comp instance. None: nothing wrote them (they read as zeros).
    fn aux_of(&self, w: Which) -> Option<&AuxSet> {
        match w {
            Which::Inst(i) => self.inst_aux.get(i)?.as_ref(),
            Which::Picture => self.seqs.get(self.cur)?.aux_picture.as_ref(),
            _ => self.scene_aux(w),
        }
    }

    /// The picture track's outputs (#177) from `src` into the current sequence's
    /// `aux_picture`, at the picture's size.
    fn aux_pass(&mut self, src: Which, still: bool, size: (i32, i32)) {
        let fbo = self.seqs[self.cur]
            .aux_picture
            .as_ref()
            .unwrap()
            .velocity
            .fbo;
        self.aux_copy_into(src, still, fbo, size);
    }

    /// The output copy (#177): `src`'s outputs into the output-only framebuffer `fbo`
    /// (`size`), nearest texels over `src`'s used rectangle; zeros if `src` has none.
    pub(super) fn aux_copy_into(
        &mut self,
        src: Which,
        still: bool,
        fbo: glow::Framebuffer,
        (w, h): (i32, i32),
    ) {
        let gl = self.gl.clone();
        let from = self.aux_of(src).map(|a| {
            // Scale by the colour target's used part (a scene drawn at render scale).
            let used = match src {
                Which::Picture | Which::Inst(_) | Which::A | Which::B | Which::Freeze => {
                    self.target(src).used
                }
                _ => a.depth.alloc,
            };
            let alloc = a.depth.alloc;
            (
                a.depth.tex,
                a.velocity.tex,
                (
                    used.0 as f32 / alloc.0 as f32,
                    used.1 as f32 / alloc.1 as f32,
                ),
                (
                    (used.0 as f32 - 0.5) / alloc.0 as f32,
                    (used.1 as f32 - 0.5) / alloc.1 as f32,
                ),
            )
        });
        self.composite_passes += 1;
        let p = self.aux_copy.and_then(|k| self.prog(k));
        unsafe {
            gl.bind_framebuffer(glow::FRAMEBUFFER, Some(fbo));
            gl.viewport(0, 0, w, h);
            let (Some((dt, vt, scale, maxv)), Some(p)) = (from, p) else {
                gl.clear_color(0.0, 0.0, 0.0, 0.0);
                gl.clear(glow::COLOR_BUFFER_BIT);
                return;
            };
            gl.bind_vertex_array(Some(self.vao));
            gl.use_program(Some(p.prog));
            gl.active_texture(glow::TEXTURE0);
            gl.bind_texture(glow::TEXTURE_2D, Some(dt));
            gl.active_texture(glow::TEXTURE1);
            gl.bind_texture(glow::TEXTURE_2D, Some(vt));
            if let Some(l) = p.loc("uFrom") {
                gl.uniform_1_i32(Some(l), 0);
            }
            if let Some(l) = p.loc("uTo") {
                gl.uniform_1_i32(Some(l), 1);
            }
            if let Some(l) = p.loc("uFromScale") {
                gl.uniform_2_f32(Some(l), scale.0, scale.1);
            }
            if let Some(l) = p.loc("uFromMax") {
                gl.uniform_2_f32(Some(l), maxv.0, maxv.1);
            }
            if let Some(l) = p.loc("uOutRes") {
                gl.uniform_2_f32(Some(l), w as f32, h as f32);
            }
            if let Some(l) = p.loc("sg_still") {
                gl.uniform_1_i32(Some(l), still as i32);
            }
            gl.draw_arrays(glow::TRIANGLES, 0, 3);
            gl.active_texture(glow::TEXTURE1);
            gl.bind_texture(glow::TEXTURE_2D, None);
            gl.active_texture(glow::TEXTURE0);
            gl.bind_texture(glow::TEXTURE_2D, None);
        }
    }

    pub(super) fn target(&self, w: Which) -> &Target {
        match w {
            Which::Inst(i) => self.inst[i].as_ref().unwrap(),
            Which::Ring(q, b, s) => self.folds[q].ring_target(b, s),
            Which::Out => self.out.as_ref().unwrap(),
            Which::Accum => self.accum.as_ref().unwrap(),
            Which::Cached(j) => self.blur_layers[j].target.as_ref().unwrap(),
            Which::Linear => self.final_pic.as_ref().unwrap(),
            _ => {
                let s = &self.seqs[self.cur];
                match w {
                    Which::A => s.a.as_ref().unwrap(),
                    Which::B => s.b.as_ref().unwrap(),
                    Which::Freeze => s.freeze.as_ref().unwrap(),
                    Which::Work(i) => s.work[i].as_ref().unwrap(),
                    Which::Layer => s.layer.as_ref().unwrap(),
                    Which::Picture => s.picture.as_ref().unwrap(),
                    Which::Held(j) => s.held[j].as_ref().unwrap(),
                    Which::Input => s.input.as_ref().unwrap(),
                    Which::Inst(_)
                    | Which::Ring(..)
                    | Which::Out
                    | Which::Accum
                    | Which::Linear
                    | Which::Cached(_) => {
                        unreachable!()
                    }
                }
            }
        }
    }

    pub(super) fn target_mut(&mut self, w: Which) -> &mut Target {
        match w {
            Which::Inst(i) => self.inst[i].as_mut().unwrap(),
            Which::Ring(q, b, s) => self.folds[q].ring_target_mut(b, s),
            Which::Out => self.out.as_mut().unwrap(),
            Which::Accum => self.accum.as_mut().unwrap(),
            Which::Cached(j) => self.blur_layers[j].target.as_mut().unwrap(),
            Which::Linear => self.final_pic.as_mut().unwrap(),
            _ => {
                let s = &mut self.seqs[self.cur];
                match w {
                    Which::A => s.a.as_mut().unwrap(),
                    Which::B => s.b.as_mut().unwrap(),
                    Which::Freeze => s.freeze.as_mut().unwrap(),
                    Which::Work(i) => s.work[i].as_mut().unwrap(),
                    Which::Layer => s.layer.as_mut().unwrap(),
                    Which::Picture => s.picture.as_mut().unwrap(),
                    Which::Held(j) => s.held[j].as_mut().unwrap(),
                    Which::Input => s.input.as_mut().unwrap(),
                    Which::Inst(_)
                    | Which::Ring(..)
                    | Which::Out
                    | Which::Accum
                    | Which::Linear
                    | Which::Cached(_) => {
                        unreachable!()
                    }
                }
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn draw_scene(
        &mut self,
        keys: ShotKeys,
        item: &Item<'_>,
        local: f32,
        into: Which,
        sw: i32,
        sh: i32,
        info: &FrameInfo,
        movie: &Movie,
    ) {
        let gl = self.gl.clone();
        self.scene_draws += 1;
        let t = self.target_mut(into);
        t.used = (sw, sh);
        let fbo = t.fbo;
        // #177: a scene whose outputs are read draws them beside its colour.
        // A program without them (a previous version still standing in while the new
        // one compiles) draws colour only, and its outputs are cleared to the defaults:
        // unwritten attachments would be undefined.
        let writes = self
            .programs
            .get(&keys.scene)
            .is_some_and(|e| e.src.text.contains("sg_depth_out"));
        let aux = self.scene_aux(into).map(|a| (a.depth.fbo, a.velocity.fbo));
        if let (Some((_, only)), false) = (aux, writes) {
            unsafe {
                gl.bind_framebuffer(glow::FRAMEBUFFER, Some(only));
                gl.viewport(0, 0, sw, sh);
                gl.clear_color(0.0, 0.0, 0.0, 0.0);
                gl.clear(glow::COLOR_BUFFER_BIT);
            }
            self.aux_fallback_clears += 1;
        }
        let fbo = match aux {
            Some((mrt, _)) if writes => mrt,
            _ => fbo,
        };
        let Some(p) = self.prog(keys.scene) else {
            // Failed with no working version: a shot shows black, a layer nothing.
            let a = if item.opacity.is_some() { 0.0 } else { 1.0 };
            unsafe {
                gl.bind_framebuffer(glow::FRAMEBUFFER, Some(fbo));
                gl.viewport(0, 0, sw, sh);
                gl.clear_color(0.0, 0.0, 0.0, a);
                gl.clear(glow::COLOR_BUFFER_BIT);
            }
            return;
        };
        unsafe {
            gl.bind_framebuffer(glow::FRAMEBUFFER, Some(fbo));
            gl.viewport(0, 0, sw, sh);
            gl.disable(glow::BLEND);
            gl.disable(glow::SCISSOR_TEST);
            gl.disable(glow::DEPTH_TEST);
            gl.disable(glow::CULL_FACE);
            gl.bind_vertex_array(Some(self.vao));
            gl.use_program(Some(p.prog));
            let f1 = |n: &str, v: f32| {
                if let Some(l) = p.loc(n) {
                    gl.uniform_1_f32(Some(l), v)
                }
            };
            if let Some(l) = p.loc("iResolution") {
                gl.uniform_3_f32(Some(l), sw as f32, sh as f32, 1.0);
            }
            f1("iTime", item.itime);
            f1("iTimeDelta", info.dt);
            f1("iFrameRate", movie.fps);
            f1("iSampleRate", 44100.0);
            f1("iMovieTime", item.start + local);
            f1("iShotTime", local);
            f1("iShotDuration", item.duration);
            f1("iShotProgress", (local / item.duration).clamp(0.0, 1.0));

            if let Some(l) = p.loc("iFrame") {
                gl.uniform_1_i32(Some(l), info.frame);
            }
            // Sub-frames (#174): neutral (0, 1, 0.5) outside motion blur and in buffers.
            let SubSample { k, n, lens, pixel } = self.subframe;
            if let Some(l) = p.loc("iSubframe") {
                gl.uniform_1_i32(Some(l), k);
            }
            if let Some(l) = p.loc("iSubframeCount") {
                gl.uniform_1_i32(Some(l), n);
            }
            // Sample sets (#187): (0.5, 0.5) with one sub-frame, as above.
            if let Some(l) = p.loc("iSubframeLens") {
                gl.uniform_2_f32(Some(l), lens[0], lens[1]);
            }
            if let Some(l) = p.loc("iSubframePixel") {
                gl.uniform_2_f32(Some(l), pixel[0], pixel[1]);
            }
            if let Some(l) = p.loc("iMouse") {
                gl.uniform_4_f32(Some(l), 0.0, 0.0, 0.0, 0.0);
            }
            if let Some(l) = p.loc("iDate") {
                gl.uniform_4_f32(Some(l), 2026.0, 0.0, 1.0, item.start + local);
            }
            // Channels: the texture and its sampler on unit n (the iChannelN uniforms
            // were set to n at link time), or black with resolution 0.
            let mut res = [0f32; 3 * N_CHANNELS];
            let mut meta = [0f32; 4 * N_CHANNELS];
            let mut times = [0f32; N_CHANNELS];
            let mut sampled = false;
            for (n, c) in keys.channels.iter().enumerate() {
                // Footage: the shown frame's source time; past the end with
                // `end = "black"`, black with the clip's resolution.
                if let Some(c) = c
                    && let Some(fk) = c.footage
                {
                    times[n] = c.time;
                    if c.tex == FOOTAGE_BLACK
                        && let Some((w, h)) = self.footage.get(&fk).and_then(|f| f.scan.size)
                    {
                        res[n * 3..n * 3 + 3].copy_from_slice(&[w as f32, h as f32, 1.0]);
                    }
                }
                let ready = c.and_then(|c| {
                    if is_pass_key(c.tex) {
                        // Another pass's picture, exactly its size; black (resolution 0)
                        // when it isn't drawn this frame (an inactive or hidden layer).
                        let &(_, (tex, w, h)) = item.passes.iter().find(|(k, _)| *k == c.tex)?;
                        return Some((tex, w, h, [0.0; 4], self.sampler(c)));
                    }
                    match self.textures.get(&c.tex)?.state {
                        TexState::Ready {
                            tex, w, h, meta, ..
                        } => Some((tex, w, h, meta, self.sampler(c))),
                        _ => None,
                    }
                });
                if ready.is_none() && p.loc(CHANNEL_UNIFORMS[n]).is_none() {
                    continue;
                }
                gl.active_texture(glow::TEXTURE0 + n as u32);
                match ready {
                    Some((tex, w, h, m, sampler)) => {
                        gl.bind_texture(glow::TEXTURE_2D, Some(tex));
                        gl.bind_sampler(n as u32, Some(sampler));
                        res[n * 3..n * 3 + 3].copy_from_slice(&[w as f32, h as f32, 1.0]);
                        meta[n * 4..n * 4 + 4].copy_from_slice(&m);
                        sampled = true;
                    }
                    None => {
                        gl.bind_texture(glow::TEXTURE_2D, Some(self.dummy));
                        gl.bind_sampler(n as u32, None);
                    }
                }
            }
            if let Some(l) = p.loc("iChannelResolution") {
                gl.uniform_3_f32_slice(Some(l), &res);
            }
            if let Some(l) = p.loc("iChannelMeta") {
                gl.uniform_4_f32_slice(Some(l), &meta);
            }
            if let Some(l) = p.loc("iChannelTime") {
                gl.uniform_1_f32_slice(Some(l), &times);
            }
            for (name, a) in item.uniforms {
                if let Some(l) = p.loc(name) {
                    set_anim(&gl, l, a, local);
                }
            }
            // A very slow frame is drawn in horizontal strips, flushed one by one, so
            // no single GPU job runs long enough to trip the driver's watchdog
            // (Windows resets the GPU after ~2 s). Each strip is its own viewport, as
            // for sound blocks: gl_FragCoord stays window-relative, so the picture is
            // the same. Not a scissor: the Apple Software Renderer left parts of
            // scissored strips undrawn (stale rows from the previous frame).
            // Strip edges sit on even rows: a renderer that pairs pixels into 2×2
            // quads from the viewport origin (the Apple Software Renderer) would
            // otherwise pair different rows, changing dFdy/fwidth and texture LOD,
            // so the picture would depend on the (timer-driven) strip count.
            let tiles = self.tiles.clamp(1, (sh / 2).max(1) as u32) as i32;
            if tiles == 1 {
                gl.draw_arrays(glow::TRIANGLES, 0, 3);
            } else {
                let edge = |i: i32| {
                    if i == tiles {
                        sh
                    } else {
                        (sh * i / tiles) & !1
                    }
                };
                for i in 0..tiles {
                    let y0 = edge(i);
                    let y1 = edge(i + 1);
                    gl.viewport(0, y0, sw, y1 - y0);
                    gl.draw_arrays(glow::TRIANGLES, 0, 3);
                    gl.flush();
                }
                gl.viewport(0, 0, sw, sh);
            }
            // Sampler objects override texture state on their unit: unbind them, or
            // the composite pass (and egui) would sample through them.
            if sampled {
                for n in 0..N_CHANNELS as u32 {
                    gl.bind_sampler(n, None);
                }
            }
            gl.active_texture(glow::TEXTURE0);
        }
    }

    pub(super) fn sampler(&self, c: ChanKey) -> glow::Sampler {
        self.samplers
            .iter()
            .find(|(k, _)| *k == (c.filter, c.wrap))
            .map(|(_, s)| *s)
            .expect("a sampler for every (filter, wrap)")
    }

    /// A composite pass (copy, transition, over, blend) into a working picture or
    /// comp instance (`dest`, never flipped) or, with None, into the output (flipped
    /// for readback when asked). `matte` (#74): (texture, luma, invert) for the matted
    /// over pass or a blend assembled with a matte.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn composite_into(
        &mut self,
        prog: u64,
        from: Which,
        to: Which,
        progress: f32,
        (w, h): (i32, i32),
        dest: Option<Which>,
        matte: Option<(glow::Texture, bool, bool)>,
    ) {
        let gl = self.gl.clone();
        let (ft, tt) = (self.target(from), self.target(to));
        let scale = |t: &Target| {
            (
                t.used.0 as f32 / t.alloc.0 as f32,
                t.used.1 as f32 / t.alloc.1 as f32,
            )
        };
        let maxv = |t: &Target| {
            (
                (t.used.0 as f32 - 0.5) / t.alloc.0 as f32,
                (t.used.1 as f32 - 0.5) / t.alloc.1 as f32,
            )
        };
        let (fs, fm, ftex) = (scale(ft), maxv(ft), ft.tex);
        let (ts, tm, ttex) = (scale(tt), maxv(tt), tt.tex);
        let flip = dest.is_none() && self.flip_output;
        let out = match dest {
            None => {
                self.out_flipped = self.flip_output;
                self.out.as_ref().unwrap().fbo
            }
            Some(d) => {
                let t = self.target_mut(d);
                t.used = (w, h);
                t.fbo
            }
        };
        if self.prog(prog).is_none() {
            return;
        }
        self.composite_passes += 1;
        let p = self.prog(prog).unwrap();
        unsafe {
            gl.bind_framebuffer(glow::FRAMEBUFFER, Some(out));
            gl.viewport(0, 0, w, h);
            gl.bind_vertex_array(Some(self.vao));
            gl.use_program(Some(p.prog));
            gl.active_texture(glow::TEXTURE0);
            gl.bind_texture(glow::TEXTURE_2D, Some(ftex));
            gl.active_texture(glow::TEXTURE1);
            gl.bind_texture(glow::TEXTURE_2D, Some(ttex));
            if let Some(l) = p.loc("uFrom") {
                gl.uniform_1_i32(Some(l), 0);
            }
            if let Some(l) = p.loc("uTo") {
                gl.uniform_1_i32(Some(l), 1);
            }
            let v2 = |n: &str, v: (f32, f32)| {
                if let Some(l) = p.loc(n) {
                    gl.uniform_2_f32(Some(l), v.0, v.1)
                }
            };
            v2("uFromScale", fs);
            v2("uToScale", ts);
            v2("uFromMax", fm);
            v2("uToMax", tm);
            v2("uOutRes", (w as f32, h as f32));
            if let Some(l) = p.loc("progress") {
                gl.uniform_1_f32(Some(l), progress);
            }
            if let Some(l) = p.loc("ratio") {
                gl.uniform_1_f32(Some(l), w as f32 / h as f32);
            }
            if let Some(l) = p.loc("sg_flip") {
                gl.uniform_1_i32(Some(l), flip as i32);
            }
            if let Some((tex, luma, invert)) = matte {
                gl.active_texture(glow::TEXTURE2);
                gl.bind_texture(glow::TEXTURE_2D, Some(tex));
                if let Some(l) = p.loc("sg_matte") {
                    gl.uniform_1_i32(Some(l), 2);
                }
                if let Some(l) = p.loc("sg_matte_luma") {
                    gl.uniform_1_f32(Some(l), luma as i32 as f32);
                }
                if let Some(l) = p.loc("sg_matte_invert") {
                    gl.uniform_1_f32(Some(l), invert as i32 as f32);
                }
            }
            gl.draw_arrays(glow::TRIANGLES, 0, 3);
            if matte.is_some() {
                gl.active_texture(glow::TEXTURE2);
                gl.bind_texture(glow::TEXTURE_2D, None);
            }
            gl.active_texture(glow::TEXTURE1);
            gl.bind_texture(glow::TEXTURE_2D, None);
            gl.active_texture(glow::TEXTURE0);
            gl.bind_texture(glow::TEXTURE_2D, None);
        }
    }
}
