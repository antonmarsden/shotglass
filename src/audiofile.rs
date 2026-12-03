//! Audio files for sound shaders (#32): decoding and resampling, CPU side.
//!
//! Patent-free / royalty-free codecs only: WAV (PCM and float), FLAC, MP3 (patents
//! expired in 2017), Ogg Vorbis, and Ogg Opus (through libopus, with the `webm`
//! feature). Pure-Rust decoders (`hound`, `claxon`, `nanomp3`, `lewton`, `ogg`). No AAC. Every file becomes interleaved stereo f32 at its own rate
//! (`Pcm`) when the film loads; the soundtrack resamples it to its rate once
//! (`resample`, a windowed sinc in f64: deterministic) and uploads it once.

use anyhow::{Context, Result, anyhow, bail};
use std::io::{Read, Seek};
use std::ops::Range;

mod streamed;
use std::path::Path;
use std::sync::Arc;
pub use streamed::Streamed;

/// The most decoded sample frames all of a film's audio files may hold together
/// (about 11.6 minutes at 48 kHz, 256 MB of stereo f32), checked at load.
pub const MAX_FRAMES: usize = 32 << 20;

/// The most audio files a film may name. They share one texture, so the real limit
/// is `MAX_FRAMES`; this keeps the uniforms (two ints per file a pass reads) well
/// inside GL's guaranteed minimum.
pub const MAX_FILES: usize = 256;

/// The decoders linked into this build for `[audio]`, with their licences
/// (`shotglass licenses` lists them for films that have audio files). All
/// royalty-free formats: no AAC or other patent-encumbered codecs.
pub const DECODER_LICENCES: &[(&str, &str)] = &[
    ("hound (WAV)", "Apache-2.0"),
    ("claxon (FLAC)", "Apache-2.0"),
    ("lewton (Vorbis)", "MIT OR Apache-2.0"),
    ("nanomp3 (MP3)", "MIT OR Apache-2.0"),
    ("ogg", "BSD-3-Clause"),
    #[cfg(feature = "webm")]
    ("libopus (Opus)", "BSD-3-Clause"),
];

/// A decoded audio file: interleaved stereo at `rate`.
#[derive(Clone)]
pub struct Pcm {
    pub rate: u32,
    pub data: Arc<Vec<f32>>,
    /// The channel count of the file (1 or 2).
    pub channels: u16,
    /// sha256 of the file's bytes, first 16 hex digits: what caches key on.
    pub hash: String,
}

impl std::fmt::Debug for Pcm {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "Pcm({} frames at {} Hz, {} ch, {})",
            self.frames(),
            self.rate,
            self.channels,
            self.hash
        )
    }
}

impl Pcm {
    pub fn frames(&self) -> usize {
        self.data.len() / 2
    }
}

/// Decode an audio file (format by its contents, not its name). The player reloads
/// the film on every edit, so decodes are cached by (path, size, mtime), one entry per
/// path: an edit elsewhere doesn't decode the film's audio again.
pub fn load(path: &Path) -> Result<Pcm> {
    let stamp = |m: &std::fs::Metadata| (m.len(), m.modified().ok());
    let meta = std::fs::metadata(path).with_context(|| format!("reading {}", path.display()))?;
    let key = stamp(&meta);
    if let Some((k, p, _)) = cache().lock().unwrap().get(path)
        && *k == key
    {
        DECODES_SKIPPED.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        return Ok(p.clone());
    }
    let bytes = std::fs::read(path).with_context(|| format!("reading {}", path.display()))?;
    let pcm = decode(&bytes).with_context(|| format!("decoding {}", path.display()))?;
    // Stamped before reading: a write in between makes the next load decode again.
    cache_insert(
        &mut cache().lock().unwrap(),
        path,
        (key, pcm.clone()),
        CACHE_FRAMES,
    );
    Ok(pcm)
}

type Stamp = (u64, Option<std::time::SystemTime>);

/// path → (stamp, decoded file, insertion number).
type Cache = std::collections::HashMap<std::path::PathBuf, (Stamp, Pcm, u64)>;

fn cache() -> &'static std::sync::Mutex<Cache> {
    static C: std::sync::OnceLock<std::sync::Mutex<Cache>> = std::sync::OnceLock::new();
    C.get_or_init(Default::default)
}

/// The decode cache holds at most this many frames (twice what one film may use):
/// files a session stopped using don't stay in memory for ever.
const CACHE_FRAMES: usize = 2 * MAX_FRAMES;

/// Insert, then drop other entries, oldest first, until the cache holds at most
/// `cap` frames (the new entry always stays).
fn cache_insert(c: &mut Cache, path: &Path, entry: (Stamp, Pcm), cap: usize) {
    let n = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    c.insert(path.to_path_buf(), (entry.0, entry.1, n));
    let mut total: usize = c.values().map(|e| e.1.frames()).sum();
    while total > cap {
        let Some(old) = c
            .iter()
            .filter(|(p, _)| p.as_path() != path)
            .min_by_key(|(_, e)| e.2)
            .map(|(p, _)| p.clone())
        else {
            break;
        };
        total -= c.remove(&old).unwrap().1.frames();
    }
}

static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// Loads answered from the decode cache (tests).
pub static DECODES_SKIPPED: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

/// Decode a file's bytes.
pub fn decode(bytes: &[u8]) -> Result<Pcm> {
    use sha2::Digest;
    let digest = sha2::Sha256::digest(bytes);
    let hash: String = digest[..8].iter().map(|b| format!("{b:02x}")).collect();
    check_format(bytes)?;
    let head = |m: &[u8]| bytes.starts_with(m);
    let (rate, channels, data) = if head(b"RIFF") {
        wav(bytes)?
    } else if head(b"fLaC") {
        flac(bytes)?
    } else if head(b"OggS") {
        ogg(bytes)?
    } else if nanomp3::detect(bytes) {
        mp3(bytes)?
    } else {
        bail!("{UNKNOWN_FORMAT}")
    };
    if rate == 0 {
        bail!("the file says its sample rate is 0");
    }
    let data = to_stereo(channels, data)?;
    if data.iter().any(|x| !x.is_finite()) {
        bail!("the file has non-finite samples (NaN or infinity)");
    }
    Ok(Pcm {
        rate,
        data: Arc::new(data),
        channels,
        hash,
    })
}

/// Mono is copied to both sides; stereo is kept; anything else is refused (for now:
/// a downmix is a choice the film should make).
fn to_stereo(channels: u16, d: Vec<f32>) -> Result<Vec<f32>> {
    match channels {
        1 => Ok(d.iter().flat_map(|&x| [x, x]).collect()),
        2 => Ok(d),
        n => bail!("{n} channels: only mono and stereo files are supported (downmix it first)"),
    }
}

/// Refuse a file longer than `MAX_FRAMES` before (or while) decoding it, so a long
/// file costs an error, not gigabytes of memory.
fn check_length(frames: u64) -> Result<()> {
    if frames > MAX_FRAMES as u64 {
        bail!(
            "{frames} sample frames or more, beyond the {MAX_FRAMES} a film's audio files may \
             hold in all (about 11 minutes at 48 kHz); shorten or split it"
        );
    }
    Ok(())
}

fn wav(bytes: &[u8]) -> Result<(u32, u16, Vec<f32>)> {
    let r = hound::WavReader::new(std::io::Cursor::new(bytes))?;
    let s = r.spec();
    check_length(r.duration() as u64)?;
    let data = match s.sample_format {
        hound::SampleFormat::Float => r.into_samples::<f32>().collect::<Result<Vec<_>, _>>()?,
        hound::SampleFormat::Int => {
            let scale = 1.0 / (1u64 << (s.bits_per_sample - 1)) as f64;
            r.into_samples::<i32>()
                .map(|x| x.map(|x| (x as f64 * scale) as f32))
                .collect::<Result<Vec<_>, _>>()?
        }
    };
    Ok((s.sample_rate, s.channels, data))
}

const UNKNOWN_FORMAT: &str = "not a WAV, FLAC, MP3, Ogg Vorbis or Ogg Opus file";

fn check_format(bytes: &[u8]) -> Result<()> {
    if [b"RIFX", b"RF64", b"BW64"]
        .iter()
        .any(|tag| bytes.starts_with(*tag))
    {
        bail!(
            "a big-endian (RIFX) or 64-bit (RF64/BW64) WAV, which shotglass doesn't read: save it as a plain WAV or FLAC"
        );
    }
    if is_adts(bytes) {
        bail!(
            "this looks like AAC, which shotglass doesn't read (it is still patent-licensed): convert it to FLAC, Ogg Opus or WAV"
        );
    }
    Ok(())
}

/// An AAC ADTS stream: MPEG sync with layer bits 00 (MPEG audio's are 01..11).
fn is_adts(b: &[u8]) -> bool {
    b.len() > 1 && b[0] == 0xFF && b[1] & 0xF6 == 0xF0
}

/// MP3 (and MP1/MP2): patents expired in 2017. Tags are skipped, and the encoder
/// delay and padding trimmed when the stream says them (LAME/Lavc tag).
fn mp3(bytes: &[u8]) -> Result<(u32, u16, Vec<f32>)> {
    // The length from a scan of the frame headers, before anything is decoded.
    if let Some(n) = mp3_frames(bytes) {
        check_length(n)?;
    }
    let d = nanomp3::decode_all::<f32>(bytes);
    if d.format_changed {
        bail!("the MP3 changes sample rate or channel count part way through");
    }
    let Some(ch) = d.channels else {
        bail!("no MP3 audio in the file");
    };
    Ok((d.sample_rate, ch.num() as u16, d.samples))
}

/// An MP3's length in sample frames (after gapless trimming), from its headers.
fn mp3_frames(bytes: &[u8]) -> Option<u64> {
    nanomp3::SliceReader::<f32>::new(bytes).total_samples()
}

fn flac(bytes: &[u8]) -> Result<(u32, u16, Vec<f32>)> {
    let mut r = claxon::FlacReader::new(std::io::Cursor::new(bytes))?;
    let info = r.streaminfo();
    if let Some(n) = info.samples {
        check_length(n)?;
    }
    let scale = 1.0 / (1u64 << (info.bits_per_sample - 1)) as f64;
    let data = r
        .samples()
        .map(|x| x.map(|x| (x as f64 * scale) as f32))
        .collect::<Result<Vec<_>, _>>()?;
    Ok((info.sample_rate, info.channels as u16, data))
}

fn ogg(bytes: &[u8]) -> Result<(u32, u16, Vec<f32>)> {
    let mut pr = ogg::PacketReader::new(std::io::Cursor::new(bytes));
    let first = pr
        .read_packet()?
        .ok_or_else(|| anyhow!("an empty Ogg file"))?;
    if first.data.starts_with(b"\x01vorbis") {
        vorbis(bytes)
    } else if first.data.starts_with(b"OpusHead") {
        opus(bytes)
    } else {
        bail!("an Ogg file that is neither Vorbis nor Opus")
    }
}

fn vorbis(bytes: &[u8]) -> Result<(u32, u16, Vec<f32>)> {
    let mut data = vec![];
    let (rate, channels, end) = read_vorbis(std::io::Cursor::new(bytes), |p, c| {
        check_length(((data.len() + p.len()) / c) as u64)?;
        data.extend_from_slice(p);
        Ok(())
    })?;
    data.truncate(end as usize * channels as usize);
    Ok((rate, channels, data))
}

fn read_vorbis(
    input: impl Read + Seek,
    mut emit: impl FnMut(&[f32], usize) -> Result<()>,
) -> Result<(u32, u16, u64)> {
    use lewton::inside_ogg::OggStreamReader;
    use lewton::samples::InterleavedSamples;
    let mut r = OggStreamReader::new(input)?;
    let rate = r.ident_hdr.audio_sample_rate;
    let channels = r.ident_hdr.audio_channels as u16;
    let c = channels.max(1) as usize;
    let mut frames = 0;
    while let Some(p) = r.read_dec_packet_generic::<InterleavedSamples<f32>>()? {
        emit(&p.samples, c)?;
        frames += (p.samples.len() / c) as u64;
    }
    Ok((
        rate,
        channels,
        r.get_last_absgp().unwrap_or(frames).min(frames),
    ))
}

#[cfg(feature = "webm")]
fn opus(bytes: &[u8]) -> Result<(u32, u16, Vec<f32>)> {
    let mut data = vec![];
    let (channels, end) = read_opus(std::io::Cursor::new(bytes), true, |p, _| {
        data.extend_from_slice(p);
        Ok(())
    })?;
    data.truncate(end as usize * channels as usize);
    Ok((48000, channels, data))
}

#[cfg(feature = "webm")]
fn read_opus(
    input: impl Read + Seek,
    packed: bool,
    mut emit: impl FnMut(&[f32], usize) -> Result<()>,
) -> Result<(u16, u64)> {
    let mut pr = ogg::PacketReader::new(input);
    let head = pr
        .read_packet()?
        .ok_or_else(|| anyhow!("no OpusHead"))?
        .data;
    if head.len() < 19 {
        bail!("a short OpusHead");
    }
    let channels = head[9] as u16;
    let pre_skip = u16::from_le_bytes([head[10], head[11]]) as usize;
    let gain_db = i16::from_le_bytes([head[16], head[17]]) as f64 / 256.0;
    if !(1..=2).contains(&channels) {
        bail!("{channels} channels: only mono and stereo files are supported (downmix it first)");
    }
    if head[18] != 0 {
        bail!(
            "an Opus stream with channel mapping family {} (surround or ambisonics): only \
             plain mono and stereo (family 0) are supported",
            head[18]
        );
    }
    pr.read_packet()?.ok_or_else(|| anyhow!("no OpusTags"))?;
    let ch = if channels == 1 {
        opus::Channels::Mono
    } else {
        opus::Channels::Stereo
    };
    let mut dec = opus::Decoder::new(48000, ch)?;
    let mut buf = vec![0f32; 5760 * channels as usize];
    let mut frames = 0u64;
    let g = 10f64.powf(gain_db / 20.0);
    let c = channels as usize;
    let mut last_granule = 0u64;
    while let Some(p) = pr.read_packet()? {
        let n = dec.decode_float(&p.data, &mut buf, false)?;
        let skip = (pre_skip as u64).saturating_sub(frames).min(n as u64) as usize;
        let samples = &mut buf[skip * c..n * c];
        for x in samples.iter_mut() {
            *x = (*x as f64 * g) as f32;
        }
        emit(samples, c)?;
        frames += n as u64;
        if packed {
            check_length(frames)?;
        }
        if p.last_in_page() {
            last_granule = p.absgp_page();
        }
    }
    let end = last_granule.min(frames);
    if end < pre_skip as u64 {
        bail!("an Opus stream shorter than its pre-skip");
    }
    Ok((channels, end - pre_skip as u64))
}

#[cfg(not(feature = "webm"))]
fn opus(_: &[u8]) -> Result<(u32, u16, Vec<f32>)> {
    bail!("this build has no Opus decoder (it comes with the `webm` feature): use FLAC or Vorbis")
}

/// Zero crossings of the resampling filter on each side of the centre.
const ZEROS: f64 = 32.0;

/// Resample interleaved stereo from `from` Hz to `to` Hz: a Blackman-windowed sinc
/// (32 zero crossings each side, cutoff 0.97 of the lower Nyquist), every output frame
/// an f64 dot product of exact rational positions, so the result depends only on the
/// input and the two rates. Frames past either end of the input read as silence.
/// `ceil(frames · to / from)` frames out.
pub fn resample(src: &[f32], from: u32, to: u32) -> Vec<f32> {
    if from == to {
        return src.to_vec();
    }
    let frames = src.len() as u64 / 2;
    let out = (frames * u64::from(to)).div_ceil(u64::from(from));
    resample_range(src, 0, from, to, 0..out)
}

/// Resample an absolute output range using a decoded window starting at
/// `src_start` in the original file. The window must include the filter's input
/// on both sides of the requested frames, clipped to the file's bounds.
fn resample_range(src: &[f32], src_start: u64, from: u32, to: u32, output: Range<u64>) -> Vec<f32> {
    if output.is_empty() {
        return Vec::new();
    }
    let out_n = (output.end - output.start) as usize;
    if from == to {
        let start = (output.start - src_start) as usize * 2;
        return src[start..start + out_n * 2].to_vec();
    }
    let n = src.len() / 2;
    let g = gcd(from as u64, to as u64);
    let (up, down) = (to as u64 / g, from as u64 / g);
    let out_start = output.start;
    // Cutoff relative to the input's Nyquist.
    let fc = 0.97 * (to as f64 / from as f64).min(1.0);
    let half = (ZEROS / fc).ceil() as i64;
    // Taps for one phase p (output position = idx + p / up input frames).
    let taps = |p: u64| -> Vec<f64> {
        let frac = p as f64 / up as f64;
        let mut t: Vec<f64> = (-half + 1..=half)
            .map(|k| {
                let x = k as f64 - frac;
                let u = x / half as f64;
                if u.abs() >= 1.0 {
                    return 0.0;
                }
                let w = 0.42
                    + 0.5 * (std::f64::consts::PI * u).cos()
                    + 0.08 * (2.0 * std::f64::consts::PI * u).cos();
                fc * sinc(fc * x) * w
            })
            .collect();
        let s: f64 = t.iter().sum();
        for v in &mut t {
            *v /= s;
        }
        t
    };
    let table: Option<Vec<Vec<f64>>> = (up <= 4096).then(|| (0..up).map(taps).collect());
    let mut out = vec![0f32; out_n * 2];
    let threads = std::thread::available_parallelism()
        .map_or(1, |n| n.get())
        .clamp(1, 16);
    let per = out_n.div_ceil(threads).max(4096);
    let render = |start: u64, part: &mut [f32]| {
        // Divide before narrowing to a window-relative index. Absolute sample
        // positions can exceed the range of a 64-bit product.
        let pos = u128::from(start) * u128::from(down);
        let mut idx = (pos / u128::from(up)) as i128 - i128::from(src_start);
        let mut phase = (pos % u128::from(up)) as u64;
        let (step, phase_step) = (i128::from(down / up), down % up);
        let mut own;
        for o in part.as_chunks_mut::<2>().0 {
            let t: &[f64] = match &table {
                Some(t) => &t[phase as usize],
                None => {
                    own = taps(phase);
                    &own
                }
            };
            let (mut l, mut r) = (0f64, 0f64);
            for (i, w) in t.iter().enumerate() {
                let x = idx - i128::from(half) + 1 + i as i128;
                if x >= 0 && x < n as i128 {
                    l += w * src[x as usize * 2] as f64;
                    r += w * src[x as usize * 2 + 1] as f64;
                }
            }
            o[0] = l as f32;
            o[1] = r as f32;
            idx += step;
            phase += phase_step;
            if phase >= up {
                phase -= up;
                idx += 1;
            }
        }
    };
    if out_n <= per {
        render(out_start, &mut out);
    } else {
        std::thread::scope(|s| {
            for (ci, part) in out.chunks_mut(per * 2).enumerate() {
                let render = &render;
                s.spawn(move || render(out_start + (ci * per) as u64, part));
            }
        });
    }
    out
}

fn sinc(x: f64) -> f64 {
    if x == 0.0 {
        1.0
    } else {
        let a = std::f64::consts::PI * x;
        a.sin() / a
    }
}

fn gcd(a: u64, b: u64) -> u64 {
    if b == 0 { a } else { gcd(b, a % b) }
}

/// Write a 16-bit PCM WAV (tests and selftest fixtures).
pub fn wav_bytes(rate: u32, channels: u16, samples: &[f32]) -> Vec<u8> {
    let spec = hound::WavSpec {
        channels,
        sample_rate: rate,
        bits_per_sample: 16,
        sample_format: hound::SampleFormat::Int,
    };
    let mut c = std::io::Cursor::new(vec![]);
    {
        let mut w = hound::WavWriter::new(&mut c, spec).unwrap();
        for &x in samples {
            w.write_sample((x.clamp(-1.0, 1.0) * 32767.0).round() as i16)
                .unwrap();
        }
        w.finalize().unwrap();
    }
    c.into_inner()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resampling_decoded_windows_matches_the_whole_file_bit_for_bit() {
        let src: Vec<f32> = (0..1400)
            .map(|i| ((i * 59 % 101) as f32 - 50.0) / 50.0)
            .collect();
        for (from, to) in [
            (44100, 48000),
            (48000, 8000),
            (44101, 48000),
            (48000, 48000),
        ] {
            let whole = resample(&src, from, to);
            let frames = whole.len() as u64 / 2;
            for chunk in [19, 127] {
                for start in (0..frames).step_by(chunk) {
                    let end = (start + chunk as u64).min(frames);
                    // Leave enough context for this test's largest filter (198 frames
                    // on either side for 48 kHz → 8 kHz).
                    let lo = (start * u64::from(from) / u64::from(to)).saturating_sub(200);
                    let hi = (end * u64::from(from)).div_ceil(u64::from(to)) + 200;
                    let hi = (hi as usize * 2).min(src.len());
                    let actual =
                        resample_range(&src[lo as usize * 2..hi], lo, from, to, start..end);
                    let expected = &whole[start as usize * 2..end as usize * 2];
                    assert!(
                        actual
                            .iter()
                            .map(|x| x.to_bits())
                            .eq(expected.iter().map(|x| x.to_bits())),
                        "{from} → {to} Hz, frames {start}..{end}"
                    );
                }
            }
        }
    }

    #[test]
    fn resampling_preserves_phase_when_the_absolute_position_product_overflows_u64() {
        let src: Vec<f32> = (0..600)
            .map(|i| ((i * 59 % 101) as f32 - 50.0) / 50.0)
            .collect();
        let (from, to) = (44100, 48000);
        // 147 input frames and 160 output frames make a complete phase cycle.
        let cycles = 1_u64 << 55;
        let output_offset = 160 * cycles;
        let input_offset = 147 * cycles;
        let whole = resample(&src, from, to);
        let actual = resample_range(
            &src,
            input_offset,
            from,
            to,
            output_offset + 19..output_offset + 220,
        );
        assert!(
            actual
                .iter()
                .map(|x| x.to_bits())
                .eq(whole[38..440].iter().map(|x| x.to_bits()))
        );
    }

    #[test]
    fn resampling_a_large_range_preserves_phase_at_worker_boundaries() {
        let src: Vec<f32> = (0..20_000)
            .map(|i| ((i * 59 % 101) as f32 - 50.0) / 50.0)
            .collect();
        let (from, to) = (48000, 44100);
        let whole = resample(&src, from, to);
        let actual = resample_range(&src, 0, from, to, 71..9071);
        assert!(
            actual
                .iter()
                .map(|x| x.to_bits())
                .eq(whole[142..18142].iter().map(|x| x.to_bits()))
        );
    }

    #[test]
    fn resampling_an_empty_window_returns_no_samples() {
        for (from, to) in [(44100, 48000), (48000, 48000)] {
            assert!(resample_range(&[], 0, from, to, 12..12).is_empty());
        }
    }

    #[test]
    fn wav_mono_becomes_stereo() {
        let b = wav_bytes(8000, 1, &[0.0, 0.5, -0.5]);
        let p = decode(&b).unwrap();
        assert_eq!((p.rate, p.channels, p.frames()), (8000, 1, 3));
        let q = 16384.0 / 32768.0;
        assert_eq!(*p.data, vec![0.0, 0.0, q, q, -q, -q]);
    }

    #[test]
    fn wav_float_and_stereo() {
        let spec = hound::WavSpec {
            channels: 2,
            sample_rate: 44100,
            bits_per_sample: 32,
            sample_format: hound::SampleFormat::Float,
        };
        let mut c = std::io::Cursor::new(vec![]);
        {
            let mut w = hound::WavWriter::new(&mut c, spec).unwrap();
            for x in [0.25f32, -0.75, 1.5, 0.0] {
                w.write_sample(x).unwrap();
            }
            w.finalize().unwrap();
        }
        let p = decode(&c.into_inner()).unwrap();
        assert_eq!((p.rate, p.channels), (44100, 2));
        assert_eq!(*p.data, vec![0.25, -0.75, 1.5, 0.0]);
    }

    #[test]
    fn refuses_what_it_cant_read() {
        let e = |b: &[u8]| format!("{:#}", decode(b).unwrap_err());
        assert!(e(b"\xFF\xF1\x50\x80rest").contains("AAC"));
        assert!(e(b"ID3\x04\x00\x00\x00\x00\x00\x00").contains("no MP3 audio"));
        assert!(e(b"hello").contains("not a WAV"));
        assert!(e(b"RF64\xff\xff\xff\xffWAVE").contains("RF64"));
        assert!(e(b"RIFX\x00\x00\x00\x24WAVE").contains("RIFX"));
        // Half a WAV (a header cut short).
        let b = wav_bytes(8000, 1, &[0.1; 100]);
        assert!(decode(&b[..20]).is_err());
        // Three channels.
        let spec = hound::WavSpec {
            channels: 3,
            sample_rate: 8000,
            bits_per_sample: 16,
            sample_format: hound::SampleFormat::Int,
        };
        let mut c = std::io::Cursor::new(vec![]);
        {
            let mut w = hound::WavWriter::new(&mut c, spec).unwrap();
            for _ in 0..6 {
                w.write_sample(0i16).unwrap();
            }
            w.finalize().unwrap();
        }
        assert!(e(&c.into_inner()).contains("3 channels"));
    }

    #[test]
    fn hash_follows_the_bytes() {
        let a = decode(&wav_bytes(8000, 1, &[0.1, 0.2])).unwrap();
        let b = decode(&wav_bytes(8000, 1, &[0.1, 0.3])).unwrap();
        assert_eq!(a.hash.len(), 16);
        assert_ne!(a.hash, b.hash);
    }

    fn fixture(name: &str) -> Pcm {
        load(
            &Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("tests/audio")
                .join(name),
        )
        .unwrap()
    }

    /// RMS of a over its length, and of a − b (b resampled to a's rate if needed).
    fn rms(a: &[f32]) -> f32 {
        (a.iter().map(|x| x * x).sum::<f32>() / a.len() as f32).sqrt()
    }

    #[test]
    fn fixture_files_decode_alike() {
        // The same 0.4 s pluck (22050 Hz mono, tests/audio, made by ffmpeg from the WAV).
        let wav = fixture("pluck.wav");
        assert_eq!((wav.rate, wav.channels, wav.frames()), (22050, 1, 8820));
        let flac = fixture("pluck.flac");
        assert_eq!(*flac.data, *wav.data, "FLAC is lossless");
        let ogg = fixture("pluck.ogg");
        assert_eq!((ogg.rate, ogg.channels), (22050, 1));
        // Trimmed to the last granule position: exactly the input's length.
        assert_eq!(ogg.frames(), 8820);
        let n = ogg.frames().min(8820) * 2;
        let diff: Vec<f32> = ogg.data[..n]
            .iter()
            .zip(&wav.data[..n])
            .map(|(a, b)| a - b)
            .collect();
        assert!(
            rms(&diff) < 0.1 * rms(&wav.data),
            "Vorbis: {} vs {}",
            rms(&diff),
            rms(&wav.data)
        );
    }

    #[test]
    fn stereo_24_bit_wav_and_flac_keep_their_channels() {
        // Left = the pluck, right = −0.5 × the pluck, 24-bit (ffmpeg from pluck.wav).
        let wav = fixture("stereo24.wav");
        let flac = fixture("stereo24.flac");
        assert_eq!((wav.rate, wav.channels, wav.frames()), (22050, 2, 8820));
        assert_eq!(
            *flac.data, *wav.data,
            "FLAC is lossless, channels interleaved alike"
        );
        let mono = fixture("pluck.wav");
        for k in (0..8820).step_by(97) {
            let (l, r, m) = (wav.data[2 * k], wav.data[2 * k + 1], mono.data[2 * k]);
            assert!((l - m).abs() < 1e-4, "left at {k}: {l} vs {m}");
            assert!(
                (r + 0.5 * m).abs() < 1e-4,
                "right at {k}: {r} vs {}",
                -0.5 * m
            );
        }
    }

    #[test]
    fn a_long_file_is_refused_before_it_is_decoded() {
        // A WAV header that says 2^31 bytes of 16-bit mono follow (2^30 frames), with
        // only a few bytes there: refused for its length, not for being cut short,
        // and without allocating gigabytes.
        let mut b = wav_bytes(48000, 1, &[0.0; 4]);
        let data = b.windows(4).position(|w| w == b"data").unwrap();
        b[data + 4..data + 8].copy_from_slice(&0x8000_0000u32.to_le_bytes());
        let e = format!("{:#}", decode(&b).unwrap_err());
        assert!(e.contains("sample frames or more"), "{e}");
        assert!(check_length(MAX_FRAMES as u64).is_ok());
        assert!(check_length(MAX_FRAMES as u64 + 1).is_err());
    }

    #[test]
    fn the_decode_cache_drops_the_oldest_files_over_its_cap() {
        let pcm = |n: usize| Pcm {
            rate: 8000,
            data: Arc::new(vec![0.0; n * 2]),
            channels: 1,
            hash: String::new(),
        };
        let stamp: Stamp = (0, None);
        let mut c = Cache::new();
        for (name, n) in [("a", 40), ("b", 40), ("c", 40)] {
            cache_insert(&mut c, Path::new(name), (stamp, pcm(n)), 100);
        }
        // a (the oldest) went; b and c fit in 100 frames.
        let mut left: Vec<_> = c.keys().map(|p| p.to_string_lossy().to_string()).collect();
        left.sort();
        assert_eq!(left, ["b", "c"]);
        // Reloading b makes it the newest: c goes next.
        cache_insert(&mut c, Path::new("b"), (stamp, pcm(40)), 100);
        cache_insert(&mut c, Path::new("d"), (stamp, pcm(40)), 100);
        let mut left: Vec<_> = c.keys().map(|p| p.to_string_lossy().to_string()).collect();
        left.sort();
        assert_eq!(left, ["b", "d"]);
        // A file bigger than the cap still stays (alone).
        cache_insert(&mut c, Path::new("e"), (stamp, pcm(500)), 100);
        assert_eq!(c.len(), 1);
        assert!(c.contains_key(Path::new("e")));
    }

    #[cfg(feature = "webm")]
    #[test]
    fn opus_surround_mappings_are_refused_by_name() {
        // An OpusHead for 2 channels with channel mapping family 1.
        let mut head = b"OpusHead\x01\x02\x38\x01\x80\xbb\x00\x00\x00\x00\x01".to_vec();
        head.extend_from_slice(&[1, 1, 0, 1]); // stream count, coupled, mapping
        let mut out = vec![];
        {
            let mut w = ogg::PacketWriter::new(&mut out);
            w.write_packet(head, 1, ogg::PacketWriteEndInfo::EndPage, 0)
                .unwrap();
            w.write_packet(
                b"OpusTags".to_vec(),
                1,
                ogg::PacketWriteEndInfo::EndStream,
                0,
            )
            .unwrap();
        }
        let e = format!("{:#}", decode(&out).unwrap_err());
        assert!(e.contains("mapping family 1"), "{e}");
    }

    #[test]
    fn empty_files_decode_and_resample_to_nothing() {
        let p = decode(&wav_bytes(44100, 2, &[])).unwrap();
        assert_eq!(p.frames(), 0);
        assert!(resample(&p.data, 44100, 48000).is_empty());
    }

    #[test]
    fn loads_are_cached_until_the_file_changes() {
        let dir = tempfile::tempdir().unwrap();
        let f = dir.path().join("a.wav");
        std::fs::write(&f, wav_bytes(8000, 1, &[0.5; 10])).unwrap();
        let a = load(&f).unwrap();
        let before = DECODES_SKIPPED.load(std::sync::atomic::Ordering::Relaxed);
        let b = load(&f).unwrap();
        assert!(DECODES_SKIPPED.load(std::sync::atomic::Ordering::Relaxed) > before);
        assert!(
            Arc::ptr_eq(&a.data, &b.data),
            "the second load decoded again"
        );
        // A different size is always a change, whatever the clock says.
        std::fs::write(&f, wav_bytes(8000, 1, &[0.25; 12])).unwrap();
        let c = load(&f).unwrap();
        assert_eq!(c.frames(), 12);
        assert_ne!(c.hash, a.hash);
        // A broken file is never served from the cache.
        std::fs::write(&f, b"RIFF....").unwrap();
        assert!(load(&f).is_err());
    }

    #[test]
    fn mp3_fixture_decodes_gapless() {
        let wav = fixture("pluck.wav");
        let mp3 = fixture("pluck.mp3");
        assert_eq!((mp3.rate, mp3.channels), (22050, 1));
        // The LAME tag's delay and padding are trimmed: the input's length exactly.
        assert_eq!(mp3.frames(), 8820);
        // The length the early check uses agrees with the decoded length.
        let bytes =
            std::fs::read(Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/audio/pluck.mp3"))
                .unwrap();
        assert_eq!(mp3_frames(&bytes), Some(8820));
        let diff: Vec<f32> = mp3
            .data
            .iter()
            .zip(wav.data.iter())
            .map(|(a, b)| a - b)
            .collect();
        assert!(
            rms(&diff) < 0.1 * rms(&wav.data),
            "MP3: {} vs {}",
            rms(&diff),
            rms(&wav.data)
        );
    }

    #[cfg(feature = "webm")]
    #[test]
    fn opus_fixture_decodes_with_pre_skip_and_end_trimmed() {
        let wav = fixture("pluck.wav");
        let opus = fixture("pluck.opus");
        assert_eq!((opus.rate, opus.channels), (48000, 2));
        // ffmpeg's granule positions give exactly the input length at 48 kHz.
        assert_eq!(opus.frames(), 8820 * 48000 / 22050);
        let want = resample(&wav.data, 22050, 48000);
        // The best alignment within ±1 ms.
        let best = (-48i64..=48)
            .map(|lag| {
                let d: Vec<f32> = (2000..17000)
                    .flat_map(|i| {
                        let j = (i as i64 + lag) as usize;
                        [
                            opus.data[j * 2] - want[i * 2],
                            opus.data[j * 2 + 1] - want[i * 2 + 1],
                        ]
                    })
                    .collect();
                (rms(&d), lag)
            })
            .fold((f32::MAX, 0), |a, b| if b.0 < a.0 { b } else { a });
        // Aligned as decoded (pre-skip dropped), and close at 48 kb/s.
        assert_eq!(best.1, 0, "Opus is off by {} samples", best.1);
        assert!(
            best.0 < 0.3 * rms(&want),
            "Opus: {best:?} vs {}",
            rms(&want)
        );
    }

    fn sine(rate: u32, hz: f64, n: usize) -> Vec<f32> {
        (0..n)
            .flat_map(|i| {
                let x = (std::f64::consts::TAU * hz * i as f64 / rate as f64).sin() as f32 * 0.5;
                [x, -x]
            })
            .collect()
    }

    #[test]
    fn resampling_keeps_a_sine() {
        for (from, to) in [
            (44100, 48000),
            (48000, 44100),
            (22050, 48000),
            (48000, 8000),
        ] {
            let hz = 440.0;
            let src = sine(from, hz, from as usize / 2);
            let out = resample(&src, from, to);
            assert_eq!(
                out.len() / 2,
                (src.len() as u64 / 2 * to as u64).div_ceil(from as u64) as usize
            );
            let want = sine(to, hz, out.len() / 2);
            // Away from the ends (the filter reads silence past them).
            let skip = to as usize / 20;
            let err = out[skip * 2..out.len() - skip * 2]
                .iter()
                .zip(&want[skip * 2..])
                .map(|(a, b)| (a - b).abs())
                .fold(0f32, f32::max);
            assert!(err < 2e-3, "{from} → {to}: max error {err}");
        }
    }

    #[test]
    fn resampling_removes_what_the_new_rate_cant_hold() {
        // 6 kHz into 8 kHz (Nyquist 4 kHz): gone.
        let src = sine(48000, 6000.0, 24000);
        let out = resample(&src, 48000, 8000);
        let peak = out[800..out.len() - 800]
            .iter()
            .fold(0f32, |m, x| m.max(x.abs()));
        assert!(peak < 1e-3, "{peak}");
    }

    #[test]
    fn resampling_is_deterministic_and_identity_at_the_same_rate() {
        let src = sine(44100, 1000.0, 10000);
        assert_eq!(resample(&src, 44100, 44100), src);
        let a = resample(&src, 44100, 48000);
        let b = resample(&src, 44100, 48000);
        assert_eq!(a, b);
        // Odd rates without a phase table agree with themselves too.
        let c = resample(&src[..2000], 44101, 48000);
        assert_eq!(c, resample(&src[..2000], 44101, 48000));
        assert!(c.iter().all(|x| x.is_finite()));
    }
}
