//! Textures: decode queue, banded uploads in `pump`, readiness, LRU eviction.

use super::*;

impl Renderer {
    /// Resident texture bytes (images, text and footage), for tests.
    pub fn texture_bytes(&self) -> usize {
        self.textures
            .values()
            .filter_map(|e| match e.state {
                TexState::Ready { bytes, .. } => Some(bytes),
                _ => None,
            })
            .sum()
    }

    /// Textures fully uploaded and held on the GPU.
    pub fn textures_ready(&self) -> usize {
        self.textures
            .values()
            .filter(|e| matches!(e.state, TexState::Ready { .. }))
            .count()
    }

    /// (loaded, total) textures for the current version (failed ones count as loaded).
    pub fn texture_progress(&self) -> (usize, usize) {
        let keys: std::collections::HashSet<u64> = self
            .wanted
            .iter()
            .flat_map(|k| k.channels.iter().flatten().map(|c| c.tex))
            // Another pass's picture or a footage channel (loaded per frame): not a
            // texture to load.
            .filter(|k| !is_pass_key(*k) && !is_footage_marker(*k))
            .collect();
        let done = keys
            .iter()
            .filter(|k| {
                matches!(
                    self.textures.get(*k).map(|e| &e.state),
                    Some(TexState::Ready { .. } | TexState::Failed(_))
                )
            })
            .count();
        (done, keys.len())
    }

    /// Textures sorted by how soon the playhead needs them (seconds).
    pub(super) fn texture_order(
        &self,
        movie: &Movie,
        t: f32,
        comp_dist: &[f32],
    ) -> Vec<(u64, f32)> {
        let mut v: Vec<(u64, f32)> = vec![];
        for (i, shot) in movie.shots.iter().enumerate() {
            let Some(k) = self.wanted.get(i) else {
                continue;
            };
            let d = distance(movie, shot, t);
            v.extend(
                k.channels
                    .iter()
                    .flatten()
                    .filter(|c| !is_pass_key(c.tex) && c.footage.is_none())
                    .map(|c| (c.tex, d)),
            );
        }
        // Comps (#74): their textures are as near as the comp's nearest user.
        for (c, &d) in comp_dist.iter().enumerate() {
            if !d.is_finite() {
                continue;
            }
            for k in self.seq_items(movie, c + 1) {
                v.extend(
                    k.channels
                        .iter()
                        .flatten()
                        .filter(|c| !is_pass_key(c.tex) && c.footage.is_none())
                        .map(|c| (c.tex, d)),
                );
            }
        }
        let n = movie.shots.len();
        let spans = movie
            .layers
            .iter()
            .enumerate()
            .map(|(j, l)| (n + j, layer_distance(movie, l, t)))
            .chain(movie.buffers.iter().enumerate().map(|(b, x)| {
                (
                    self.buf_base[0] + b,
                    span_distance(movie, x.start, x.end, t),
                )
            }));
        for (i, d) in spans {
            let Some(k) = self.wanted.get(i) else {
                continue;
            };
            v.extend(
                k.channels
                    .iter()
                    .flatten()
                    .filter(|c| !is_pass_key(c.tex) && c.footage.is_none())
                    .map(|c| (c.tex, d)),
            );
        }
        v.sort_by(|a, b| a.1.total_cmp(&b.1));
        let mut seen = std::collections::HashSet::new();
        v.retain(|(k, _)| seen.insert(*k));
        v
    }

    /// Texture housekeeping, never blocking: collect finished decodes, upload at most
    /// `upload_budget` bytes of rows (nearest first), start decodes within the
    /// lookahead (everything with `background`), a couple at a time.
    pub(super) fn pump_textures(&mut self, order: &[(u64, f32)], background: bool) {
        if self.textures.is_empty() {
            return;
        }
        if let Some(d) = &self.decoder {
            while let Ok((k, r)) = d.results.try_recv() {
                if let Some(e) = self.textures.get_mut(&k)
                    && matches!(e.state, TexState::Decoding)
                {
                    e.state = match r {
                        Ok(img) => TexState::Decoded(img),
                        Err(m) => TexState::Failed(m),
                    };
                }
            }
        }
        let wanted = |d: f32| background || d <= LOOKAHEAD;
        // Images and text share one budget, footage has its own (#70), so a big still
        // texture never starves the frames under the playhead, nor they it.
        let mut budget = self.upload_budget;
        let mut footage_budget = self.footage_budget;
        for (k, d) in order {
            if (budget == 0 && footage_budget == 0) || !wanted(*d) {
                break;
            }
            let Some(footage) = self.textures.get(k).map(|e| e.footage) else {
                continue;
            };
            if footage {
                if footage_budget > 0 {
                    footage_budget = self.upload_some(*k, footage_budget);
                }
            } else if budget > 0 {
                budget = self.upload_some(*k, budget);
            }
        }
        // Decodes in flight, (images and text, footage frames and their CPU bytes).
        let in_flight = |r: &Renderer| {
            r.textures
                .values()
                .filter(|e| {
                    matches!(
                        e.state,
                        TexState::Decoding | TexState::Decoded(_) | TexState::Uploading { .. }
                    )
                })
                .fold((0, 0, 0), |(n, f, b), e| {
                    if e.footage {
                        let bytes = e.source.frame_bytes();
                        (n, f + 1, b + bytes)
                    } else {
                        (n + 1, f, b)
                    }
                })
        };
        let workers = self.decoder.as_ref().map_or(1, |d| d.workers);
        let footage_cap = (workers * FOOTAGE_IN_FLIGHT_PER_WORKER).max(FOOTAGE_MIN_IN_FLIGHT);
        let (mut stills, mut frames, mut frame_bytes) = in_flight(self);
        for (k, d) in order {
            if !wanted(*d) || (stills >= TEXTURES_IN_FLIGHT && frames >= footage_cap) {
                break;
            }
            let Some(e) = self.textures.get_mut(k) else {
                continue;
            };
            if !matches!(e.state, TexState::Idle) {
                continue;
            }
            if e.footage {
                let bytes = e.source.frame_bytes();
                let over_cpu =
                    frames >= FOOTAGE_MIN_IN_FLIGHT && frame_bytes + bytes > FOOTAGE_CPU_BYTES;
                if frames >= footage_cap || over_cpu {
                    continue;
                }
                frames += 1;
                frame_bytes += bytes;
            } else {
                if stills >= TEXTURES_IN_FLIGHT {
                    continue;
                }
                stills += 1;
            }
            {
                let job = (*k, e.source.clone(), e.label.clone(), e.vflip);
                e.state = TexState::Decoding;
                let d = self.decoder.get_or_insert_with(Decoder::new);
                if d.jobs.send(job).is_err() {
                    self.textures.get_mut(k).unwrap().state =
                        TexState::Failed("the texture decode thread stopped".into());
                }
            }
        }
    }

    /// Upload up to `budget` bytes of texture `k` (at least one row, so a wide image
    /// still makes progress), starting its upload if it's decoded. Returns the budget left.
    pub(super) fn upload_some(&mut self, k: u64, budget: usize) -> usize {
        let Some(e) = self.textures.get_mut(&k) else {
            return budget;
        };
        if !matches!(e.state, TexState::Decoded(_) | TexState::Uploading { .. }) {
            return budget;
        }
        let (srgb, mipmap, label) = (e.srgb, e.mipmap, e.label.clone());
        let (tex, img, row, stage) = match std::mem::replace(&mut e.state, TexState::Idle) {
            TexState::Decoded(img) => {
                let begun = self
                    .begin_upload(&img, srgb, mipmap, &label)
                    .and_then(|tex| {
                        match img
                            .ycbcr
                            .as_deref()
                            .map(|y| self.begin_stage(&y.planes, &label))
                        {
                            None => Ok((tex, None)),
                            Some(Ok(s)) => Ok((tex, Some(s))),
                            Some(Err(m)) => {
                                unsafe { self.gl.free_texture(tex) };
                                Err(m)
                            }
                        }
                    });
                match begun {
                    Ok((tex, stage)) => (tex, img, 0, stage),
                    Err(m) => {
                        self.textures.get_mut(&k).unwrap().state = TexState::Failed(m);
                        return budget;
                    }
                }
            }
            TexState::Uploading {
                tex,
                img,
                row,
                stage,
            } => (tex, img, row, stage),
            other => {
                self.textures.get_mut(&k).unwrap().state = other;
                return budget;
            }
        };
        // A video frame (#215) uploads its planes' rows (Y', then Cb + Cr), then converts.
        let (total, row_bytes) = match (&img.ycbcr, stage) {
            (Some(y), Some(_)) => {
                let (w, cw, ch) = stage_dims(&y.planes);
                (y.planes.height + ch, w.max(2 * cw) * 2)
            }
            _ => (img.height, img.width * 4),
        };
        let rows = (budget / row_bytes).clamp(1, total - row);
        match (&img.ycbcr, stage) {
            (Some(y), Some(s)) => {
                self.upload_plane_rows(s, &y.planes, row, rows);
                if row + rows == total {
                    let done = self.convert_ycbcr(s, tex, y, mipmap);
                    self.recycle_stage(&y.planes, s);
                    if let Err(m) = done {
                        unsafe { self.gl.free_texture(tex) };
                        self.textures.get_mut(&k).unwrap().state =
                            TexState::Failed(format!("{label}: {m}"));
                        return budget.saturating_sub(rows * row_bytes);
                    }
                }
            }
            _ => self.upload_rows(tex, &img, row, rows, mipmap),
        }
        let row = row + rows;
        let state = if row == total {
            TexState::Ready {
                tex,
                w: img.width,
                h: img.height,
                bytes: crate::texture::frame_bytes(img.width, img.height, mipmap),
                meta: img.meta,
            }
        } else {
            TexState::Uploading {
                tex,
                img,
                row,
                stage,
            }
        };
        self.textures.get_mut(&k).unwrap().state = state;
        budget.saturating_sub(rows * row_bytes)
    }

    /// Make texture `k` ready (or failed) now: decode on this thread if needed and
    /// upload the rest at once. Only for paused/scrubbing and headless renders.
    pub(super) fn load_texture_now(&mut self, k: u64) {
        let Some(e) = self.textures.get_mut(&k) else {
            return;
        };
        match &e.state {
            TexState::Ready { .. } | TexState::Failed(_) => return,
            TexState::Idle | TexState::Decoding => {
                // A worker may be decoding it too; its result is ignored once this is done.
                e.state = match e.source.load(&e.label, e.vflip) {
                    Ok(img) => TexState::Decoded(img),
                    Err(m) => TexState::Failed(m),
                };
            }
            _ => {}
        }
        if e.footage {
            self.blocking_footage_loads += 1;
        } else {
            self.blocking_texture_loads += 1;
        }
        self.upload_some(k, usize::MAX);
    }

    /// Allocate level 0 (`RGBA8`, or `SRGB8_ALPHA8` with `srgb`) for `img`, or reuse a
    /// spare texture of that size and format (footage frames turn over constantly:
    /// `tex_sub_image_2d` into a reused texture, no reallocation; GL orders the new
    /// upload after earlier draws that sampled the old contents, so no fence).
    pub(super) fn begin_upload(
        &mut self,
        img: &DecodedImage,
        srgb: bool,
        mipmap: bool,
        label: &str,
    ) -> std::result::Result<glow::Texture, String> {
        let max = self.max_texture_size;
        if img.width > max || img.height > max {
            return Err(format!(
                "{label}: {}×{} is larger than this GPU's limit of {max} (GL_MAX_TEXTURE_SIZE)",
                img.width, img.height
            ));
        }
        let slot = (img.width, img.height, srgb, mipmap);
        if let Some(i) = self.spare.iter().position(|(k, _)| *k == slot) {
            return Ok(self.spare.swap_remove(i).1);
        }
        self.texture_creates += 1;
        let gl = &self.gl;
        unsafe {
            let tex = gl.new_texture()?;
            gl.active_texture(glow::TEXTURE0);
            gl.bind_texture(glow::TEXTURE_2D, Some(tex));
            let internal = if srgb {
                glow::SRGB8_ALPHA8
            } else {
                glow::RGBA8
            };
            gl.tex_image_2d(
                glow::TEXTURE_2D,
                0,
                internal as i32,
                img.width as i32,
                img.height as i32,
                0,
                glow::RGBA,
                glow::UNSIGNED_BYTE,
                glow::PixelUnpackData::Slice(None),
            );
            // Sampling state comes from sampler objects; these only keep the texture
            // complete if one is ever sampled without.
            gl.tex_parameter_i32(
                glow::TEXTURE_2D,
                glow::TEXTURE_MIN_FILTER,
                if mipmap {
                    glow::LINEAR_MIPMAP_LINEAR
                } else {
                    glow::LINEAR
                } as i32,
            );
            gl.tex_parameter_i32(
                glow::TEXTURE_2D,
                glow::TEXTURE_MAG_FILTER,
                glow::LINEAR as i32,
            );
            gl.bind_texture(glow::TEXTURE_2D, None);
            Ok(tex)
        }
    }

    /// Submit rows `row .. row + rows` of level 0 from client memory (the driver copies
    /// them before returning: nothing to wait for), and the mipmaps after the last band.
    /// The unpack state is set for the band and put back to GL's defaults, and no
    /// unpack buffer is bound (with one bound, the slice would be read as an offset).
    pub(super) fn upload_rows(
        &mut self,
        tex: glow::Texture,
        img: &DecodedImage,
        row: usize,
        rows: usize,
        mipmap: bool,
    ) {
        let gl = &self.gl;
        let stride = img.width * 4;
        unsafe {
            gl.active_texture(glow::TEXTURE0);
            gl.bind_texture(glow::TEXTURE_2D, Some(tex));
            gl.bind_buffer(glow::PIXEL_UNPACK_BUFFER, None);
            gl.pixel_store_i32(glow::UNPACK_ALIGNMENT, 1);
            gl.pixel_store_i32(glow::UNPACK_ROW_LENGTH, 0);
            gl.pixel_store_i32(glow::UNPACK_SKIP_ROWS, 0);
            gl.pixel_store_i32(glow::UNPACK_SKIP_PIXELS, 0);
            gl.tex_sub_image_2d(
                glow::TEXTURE_2D,
                0,
                0,
                row as i32,
                img.width as i32,
                rows as i32,
                glow::RGBA,
                glow::UNSIGNED_BYTE,
                glow::PixelUnpackData::Slice(Some(&img.rgba[row * stride..(row + rows) * stride])),
            );
            gl.pixel_store_i32(glow::UNPACK_ALIGNMENT, 4);
            if mipmap && row + rows == img.height {
                gl.generate_mipmap(glow::TEXTURE_2D);
            }
            gl.bind_texture(glow::TEXTURE_2D, None);
        }
        self.texture_bands += 1;
    }

    pub(super) fn texture_ready(&self, k: u64) -> bool {
        is_pass_key(k)
            || is_footage_marker(k)
            || matches!(
                self.textures.get(&k).map(|e| &e.state),
                Some(TexState::Ready { .. })
            )
    }

    /// Keep resident texture memory under the budget: drop the least recently used
    /// textures that the playhead won't need soon and no fallback holds. They come
    /// back through the same decode and upload, identically.
    pub(super) fn evict_textures(&mut self, order: &[(u64, f32)]) {
        // Footage frames the playhead no longer wants (it moved on, or jumped) that
        // aren't uploaded yet leave the store, so they hold neither CPU memory nor an
        // in-flight slot; a decode still running for one is dropped when it returns.
        if self.textures.values().any(|e| e.footage) {
            let wanted: std::collections::HashSet<u64> = order.iter().map(|(k, _)| *k).collect();
            let stale: Vec<u64> = self
                .textures
                .iter()
                .filter(|(k, e)| {
                    e.footage
                        && !wanted.contains(k)
                        && matches!(
                            e.state,
                            TexState::Idle
                                | TexState::Decoding
                                | TexState::Decoded(_)
                                | TexState::Uploading { .. }
                        )
                })
                .map(|(k, _)| *k)
                .collect();
            for k in stale {
                if let Some(e) = self.textures.remove(&k) {
                    self.delete_texture_state(e.state);
                }
            }
        }
        let mut total: usize = self
            .textures
            .values()
            .map(|e| match e.state {
                TexState::Ready { bytes, .. } => bytes,
                _ => 0,
            })
            .sum();
        if total <= self.texture_budget {
            return;
        }
        let near: std::collections::HashSet<u64> = order
            .iter()
            .filter(|(_, d)| *d <= LOOKAHEAD * 1.5)
            .map(|(k, _)| *k)
            .collect();
        let held: std::collections::HashSet<u64> = self
            .fallback
            .values()
            .flat_map(|f| f.channels.iter().flatten().map(|c| c.tex))
            .collect();
        // Footage frames the playhead has passed go first (they turn over anyway),
        // then the least recently used.
        let mut candidates: Vec<(u64, (bool, u64), usize)> = self
            .textures
            .iter()
            .filter_map(|(k, e)| match e.state {
                TexState::Ready { bytes, .. } if !near.contains(k) && !held.contains(k) => {
                    Some((*k, (!e.footage, e.last_used), bytes))
                }
                _ => None,
            })
            .collect();
        candidates.sort_by_key(|(_, used, _)| *used);
        for (k, _, bytes) in candidates {
            if total <= self.texture_budget {
                break;
            }
            let e = self.textures.get_mut(&k).unwrap();
            let footage = e.footage;
            let slot = (e.srgb, e.mipmap);
            let old = std::mem::replace(&mut e.state, TexState::Idle);
            if footage {
                // Footage frames leave the store (their footage entry remembers the key
                // and re-adds them if needed again); their texture waits for the next
                // frame of the same size.
                self.textures.remove(&k);
                if let TexState::Ready { tex, w, h, .. } = old
                    && self.spare.len() < SPARE_TEXTURES
                {
                    self.spare.push(((w, h, slot.0, slot.1), tex));
                    total -= bytes;
                    continue;
                }
            }
            self.delete_texture_state(old);
            total -= bytes;
        }
    }

    pub(super) fn delete_texture_state(&self, s: TexState) {
        match s {
            TexState::Ready { tex, .. } => unsafe { self.gl.free_texture(tex) },
            TexState::Uploading { tex, stage, .. } => unsafe {
                self.gl.free_texture(tex);
                if let Some(s) = stage {
                    self.gl.free_texture(s);
                }
            },
            _ => {}
        }
    }

    /// A staging texture (R16UI) for a video frame's planes (#215): a spare one of
    /// that size, or a new one.
    fn begin_stage(
        &mut self,
        p: &crate::video::Planes,
        label: &str,
    ) -> std::result::Result<glow::Texture, String> {
        let (sw, sh) = stage_size(p);
        if sw > self.max_texture_size || sh > self.max_texture_size {
            return Err(format!(
                "{label}: its planes ({sw}×{sh}) are larger than this GPU's limit of {} \
                 (GL_MAX_TEXTURE_SIZE)",
                self.max_texture_size
            ));
        }
        if let Some(i) = self.stage_spare.iter().position(|(k, _)| *k == (sw, sh)) {
            return Ok(self.stage_spare.swap_remove(i).1);
        }
        let gl = &self.gl;
        unsafe {
            let tex = gl.new_texture()?;
            gl.active_texture(glow::TEXTURE0);
            gl.bind_texture(glow::TEXTURE_2D, Some(tex));
            gl.tex_image_2d(
                glow::TEXTURE_2D,
                0,
                glow::R16UI as i32,
                sw as i32,
                sh as i32,
                0,
                glow::RED_INTEGER,
                glow::UNSIGNED_SHORT,
                glow::PixelUnpackData::Slice(None),
            );
            for p in [glow::TEXTURE_MIN_FILTER, glow::TEXTURE_MAG_FILTER] {
                gl.tex_parameter_i32(glow::TEXTURE_2D, p, glow::NEAREST as i32);
            }
            gl.bind_texture(glow::TEXTURE_2D, None);
            Ok(tex)
        }
    }

    fn recycle_stage(&mut self, p: &crate::video::Planes, tex: glow::Texture) {
        if self.stage_spare.len() < STAGE_SPARES {
            self.stage_spare.push((stage_size(p), tex));
        } else {
            unsafe { self.gl.free_texture(tex) };
        }
    }

    /// Submit plane rows `row .. row + rows`: rows below the frame's height are Y'
    /// rows; after them, each row is a chroma row (Cb at x 0, Cr at x cw).
    fn upload_plane_rows(
        &mut self,
        tex: glow::Texture,
        p: &crate::video::Planes,
        row: usize,
        rows: usize,
    ) {
        let gl = &self.gl;
        let (w, h) = (p.width, p.height);
        let (_, cw, _) = stage_dims(p);
        let put = |x: usize, y: usize, width: usize, n: usize, data: &[u16]| unsafe {
            gl.tex_sub_image_2d(
                glow::TEXTURE_2D,
                0,
                x as i32,
                y as i32,
                width as i32,
                n as i32,
                glow::RED_INTEGER,
                glow::UNSIGNED_SHORT,
                glow::PixelUnpackData::Slice(Some(u16_bytes(data))),
            );
        };
        unsafe {
            gl.active_texture(glow::TEXTURE0);
            gl.bind_texture(glow::TEXTURE_2D, Some(tex));
            gl.bind_buffer(glow::PIXEL_UNPACK_BUFFER, None);
            gl.pixel_store_i32(glow::UNPACK_ALIGNMENT, 2);
            gl.pixel_store_i32(glow::UNPACK_ROW_LENGTH, 0);
            gl.pixel_store_i32(glow::UNPACK_SKIP_ROWS, 0);
            gl.pixel_store_i32(glow::UNPACK_SKIP_PIXELS, 0);
        }
        let end = row + rows;
        if row < h {
            let (a, b) = (row, end.min(h));
            put(0, a, w, b - a, &p.y[a * w..b * w]);
        }
        if end > h && !p.u.is_empty() {
            let (a, b) = (row.max(h) - h, end - h);
            put(0, h + a, cw, b - a, &p.u[a * cw..b * cw]);
            put(cw, h + a, cw, b - a, &p.v[a * cw..b * cw]);
        }
        unsafe {
            gl.pixel_store_i32(glow::UNPACK_ALIGNMENT, 4);
            gl.bind_texture(glow::TEXTURE_2D, None);
        }
        self.texture_bands += 1;
    }

    /// Draw `tex` (the frame's RGBA8 texture) from the planes in `stage`, then its
    /// mipmaps. GL orders this after the plane uploads and before later draws.
    fn convert_ycbcr(
        &mut self,
        stage: glow::Texture,
        tex: glow::Texture,
        y: &crate::video::YcbcrImage,
        mipmap: bool,
    ) -> std::result::Result<(), String> {
        let Some(p) = self.ycbcr.and_then(|k| self.prog(k)) else {
            return Err("the video conversion pass isn't compiled".into());
        };
        let planes = &y.planes;
        let (w, cw, ch) = stage_dims(planes);
        let (range, k) = y.conversion.constants(planes.bits);
        let half = |s: crate::video::Siting| i32::from(s == crate::video::Siting::Half);
        let gl = &self.gl;
        unsafe {
            let fbo = gl.new_framebuffer()?;
            gl.bind_framebuffer(glow::FRAMEBUFFER, Some(fbo));
            gl.framebuffer_texture_2d(
                glow::FRAMEBUFFER,
                glow::COLOR_ATTACHMENT0,
                glow::TEXTURE_2D,
                Some(tex),
                0,
            );
            gl.viewport(0, 0, w as i32, planes.height as i32);
            gl.disable(glow::BLEND);
            gl.disable(glow::SCISSOR_TEST);
            gl.use_program(Some(p.prog));
            gl.bind_vertex_array(Some(self.vao));
            gl.active_texture(glow::TEXTURE0);
            gl.bind_texture(glow::TEXTURE_2D, Some(stage));
            gl.bind_sampler(0, None);
            let set_i2 = |n: &str, a: i32, b: i32| {
                if let Some(l) = p.loc(n) {
                    gl.uniform_2_i32(Some(l), a, b);
                }
            };
            if let Some(l) = p.loc("sg_planes") {
                gl.uniform_1_i32(Some(l), 0);
            }
            set_i2("sg_size", w as i32, planes.height as i32);
            set_i2("sg_csize", cw as i32, ch as i32);
            set_i2("sg_sub", planes.sub.0.into(), planes.sub.1.into());
            set_i2(
                "sg_half",
                half(y.conversion.siting.0),
                half(y.conversion.siting.1),
            );
            if let Some(l) = p.loc("sg_mono") {
                gl.uniform_1_i32(Some(l), planes.u.is_empty() as i32);
            }
            if let Some(l) = p.loc("sg_vflip") {
                gl.uniform_1_i32(Some(l), y.vflip as i32);
            }
            if let Some(l) = p.loc("sg_range") {
                gl.uniform_4_f32(Some(l), range[0], range[1], range[2], range[3]);
            }
            if let Some(l) = p.loc("sg_k") {
                gl.uniform_2_f32(Some(l), k[0], k[1]);
            }
            gl.draw_arrays(glow::TRIANGLES, 0, 3);
            gl.bind_texture(glow::TEXTURE_2D, None);
            gl.bind_vertex_array(None);
            gl.use_program(None);
            gl.bind_framebuffer(glow::FRAMEBUFFER, None);
            gl.free_framebuffer(fbo);
            if mipmap {
                gl.bind_texture(glow::TEXTURE_2D, Some(tex));
                gl.generate_mipmap(glow::TEXTURE_2D);
                gl.bind_texture(glow::TEXTURE_2D, None);
            }
        }
        Ok(())
    }
}

/// Spare staging textures kept for video frames (#215).
const STAGE_SPARES: usize = 2;

/// A frame's (width, chroma width, chroma rows); chroma is 0 × 0 for monochrome.
fn stage_dims(p: &crate::video::Planes) -> (usize, usize, usize) {
    if p.u.is_empty() {
        (p.width, 0, 0)
    } else {
        let (cw, ch) = p.chroma_size();
        (p.width, cw, ch)
    }
}

/// The staging texture's size: Y' rows, then rows of Cb + Cr side by side.
fn stage_size(p: &crate::video::Planes) -> (usize, usize) {
    let (w, cw, ch) = stage_dims(p);
    (w.max(2 * cw), p.height + ch)
}

fn u16_bytes(d: &[u16]) -> &[u8] {
    // SAFETY: u16 has no padding and every byte pattern is a valid u8; the slice
    // covers the same memory. GL reads the samples in native byte order.
    unsafe { std::slice::from_raw_parts(d.as_ptr().cast::<u8>(), std::mem::size_of_val(d)) }
}
