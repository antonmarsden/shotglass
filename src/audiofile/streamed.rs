//! Seekable PCM snapshots for placed tracks. Decode sequentially on load to
//! preserve codec state and validate the file before swapping a live soundtrack.

use super::*;
use std::io::{BufReader, BufWriter, SeekFrom, Write};
use std::{
    collections::HashMap,
    fs::File,
    path::PathBuf,
    sync::{Mutex, OnceLock, Weak},
};

#[derive(Clone, Debug)]
pub struct Streamed {
    pcm: Arc<Snapshot>,
}

#[derive(Debug)]
struct Snapshot {
    file: Mutex<File>,
    rate: u32,
    frames: u64,
}

impl Streamed {
    pub fn load(path: &Path) -> Result<Self> {
        type Cache = HashMap<PathBuf, (Stamp, Weak<Snapshot>)>;
        static CACHE: OnceLock<Mutex<Cache>> = OnceLock::new();
        let cache = CACHE.get_or_init(Default::default);
        let file = File::open(path)?;
        let meta = file.metadata()?;
        let stamp = (meta.len(), meta.modified().ok());
        if let Some((key, pcm)) = cache.lock().unwrap().get(path)
            && *key == stamp
            && let Some(pcm) = pcm.upgrade()
        {
            return Ok(Self { pcm });
        }
        let mut out = BufWriter::new(tempfile::tempfile()?);
        let (rate, frames) = decode_to_disk(BufReader::new(file), &mut out)?;
        let file = out.into_inner()?;
        file.set_len(frames.checked_mul(8).context("PCM snapshot is too large")?)?;
        let pcm = Arc::new(Snapshot {
            file: Mutex::new(file),
            rate,
            frames,
        });
        let mut cache = cache.lock().unwrap();
        cache.retain(|_, (_, pcm)| pcm.strong_count() > 0);
        cache.insert(path.to_owned(), (stamp, Arc::downgrade(&pcm)));
        Ok(Self { pcm })
    }

    pub fn identity(&self) -> usize {
        Arc::as_ptr(&self.pcm) as usize
    }

    pub fn frames_at(&self, rate: u32) -> u64 {
        (u128::from(self.pcm.frames) * u128::from(rate))
            .div_ceil(u128::from(self.pcm.rate))
            .min(u128::from(u64::MAX)) as u64
    }

    pub fn read(&self, rate: u32, output: Range<u64>) -> Result<Vec<f32>> {
        if rate == 0 || output.start > output.end || output.end > self.frames_at(rate) {
            bail!("invalid streamed audio range {output:?} at {rate} Hz");
        }
        if output.is_empty() {
            return Ok(vec![]);
        }
        let from = self.pcm.rate;
        let position = |frame| (u128::from(frame) * u128::from(from) / u128::from(rate)) as u64;
        let (start, end) = if from == rate {
            (output.start, output.end)
        } else {
            let half = (ZEROS / (0.97 * (rate as f64 / from as f64).min(1.0))).ceil() as u64;
            (
                position(output.start).saturating_sub(half - 1),
                position(output.end - 1)
                    .saturating_add(half + 1)
                    .min(self.pcm.frames),
            )
        };
        let byte_len = (end - start)
            .checked_mul(8)
            .and_then(|n| usize::try_from(n).ok())
            .context("streamed audio window is too large")?;
        let mut bytes = vec![0u8; byte_len];
        {
            let mut file = self.pcm.file.lock().unwrap();
            file.seek(SeekFrom::Start(start * 8))?;
            file.read_exact(&mut bytes)?;
        }
        let src: Vec<_> = bytes
            .as_chunks::<4>()
            .0
            .iter()
            .copied()
            .map(f32::from_le_bytes)
            .collect();
        Ok(resample_range(&src, start, from, rate, output))
    }
}

fn decode_to_disk(mut input: BufReader<File>, out: &mut impl Write) -> Result<(u32, u64)> {
    let mut head = Vec::with_capacity(4);
    input.by_ref().take(4).read_to_end(&mut head)?;
    check_format(&head)?;
    input.rewind()?;
    let mut emit = |samples: &[f32], channels: usize| -> Result<()> {
        ensure_channels(channels)?;
        for frame in samples.chunks(channels) {
            let l = frame[0];
            let r = frame[channels - 1];
            if !l.is_finite() || !r.is_finite() {
                bail!("the file has non-finite samples (NaN or infinity)");
            }
            out.write_all(&l.to_le_bytes())?;
            out.write_all(&r.to_le_bytes())?;
        }
        Ok(())
    };
    let (rate, frames) = match head.as_slice() {
        b"RIFF" => {
            let r = hound::WavReader::new(input)?;
            let spec = r.spec();
            let c = usize::from(spec.channels);
            let len = u64::from(r.duration());
            let actual = match spec.sample_format {
                hound::SampleFormat::Float => emit_samples(r.into_samples::<f32>(), c, &mut emit)?,
                hound::SampleFormat::Int => {
                    let scale = 1.0 / (1u64 << (spec.bits_per_sample - 1)) as f64;
                    emit_samples(
                        r.into_samples::<i32>()
                            .map(|x| x.map(|x| (x as f64 * scale) as f32)),
                        c,
                        &mut emit,
                    )?
                }
            };
            if actual != len {
                bail!("WAV ended after {actual} frames, expected {len}");
            }
            (spec.sample_rate, len)
        }
        b"fLaC" => {
            let mut r = claxon::FlacReader::new(input)?;
            let info = r.streaminfo();
            let scale = 1.0 / (1u64 << (info.bits_per_sample - 1)) as f64;
            let n = emit_samples(
                r.samples().map(|x| x.map(|x| (x as f64 * scale) as f32)),
                info.channels as usize,
                &mut emit,
            )?;
            if let Some(expected) = info.samples
                && expected != n
            {
                bail!("FLAC decoded {n} frames but declares {expected}");
            }
            (info.sample_rate, n)
        }
        b"OggS" => {
            let mut packets = ogg::PacketReader::new(&mut input);
            let first = packets.read_packet()?.context("an empty Ogg file")?;
            let serial = first.stream_serial();
            let mut ended = first.last_in_stream();
            while let Some(packet) = packets.read_packet()? {
                if packet.stream_serial() == serial {
                    ended = packet.last_in_stream();
                }
            }
            if !ended {
                bail!("Ogg audio ended before its end-of-stream page");
            }
            let head = first.data;
            input.rewind()?;
            if head.starts_with(b"\x01vorbis") {
                let (rate, channels, frames) = read_vorbis(input, emit)?;
                ensure_channels(channels as usize)?;
                (rate, frames)
            } else if head.starts_with(b"OpusHead") {
                #[cfg(feature = "webm")]
                {
                    let (_, frames) = read_opus(input, false, emit)?;
                    (48000, frames)
                }
                #[cfg(not(feature = "webm"))]
                bail!("this build has no Opus decoder (it comes with the `webm` feature)");
            } else {
                bail!("an Ogg file that is neither Vorbis nor Opus");
            }
        }
        _ if nanomp3::detect_reader(&mut input)? => {
            input.rewind()?;
            let mut r = nanomp3::Reader::<_, f32>::new(input)?;
            let channels = r.channels().context("no MP3 audio in the file")?;
            let rate = r.sample_rate();
            let c = usize::from(channels.num());
            let mut n = 0;
            while let Some(samples) = r.read_frame()? {
                emit(samples, c)?;
                n += (samples.len() / c) as u64;
                if r.channels() != Some(channels) || r.sample_rate() != rate {
                    bail!("the MP3 changes sample rate or channel count part way through");
                }
            }
            (rate, n)
        }
        _ => bail!("{UNKNOWN_FORMAT}"),
    };
    if rate == 0 {
        bail!("the file says its sample rate is 0");
    }
    Ok((rate, frames))
}

fn ensure_channels(channels: usize) -> Result<()> {
    if !(1..=2).contains(&channels) {
        bail!("{channels} channels: only mono and stereo files are supported");
    }
    Ok(())
}

fn emit_samples<E: Into<anyhow::Error>>(
    samples: impl Iterator<Item = std::result::Result<f32, E>>,
    channels: usize,
    emit: &mut impl FnMut(&[f32], usize) -> Result<()>,
) -> Result<u64> {
    ensure_channels(channels)?;
    let mut buf = Vec::with_capacity(8192);
    let mut count = 0u64;
    for sample in samples {
        buf.push(sample.map_err(Into::into)?);
        count += 1;
        if buf.len() == buf.capacity() {
            emit(&buf, channels)?;
            buf.clear();
        }
    }
    if !count.is_multiple_of(channels as u64) {
        bail!("partial stereo sample frame");
    }
    emit(&buf, channels)?;
    Ok(count / channels as u64)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn snapshots_survive_source_replacement_and_a_broken_edit() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("clip.wav");
        std::fs::write(&path, wav_bytes(8000, 1, &[0.25; 8])).unwrap();
        let original = Streamed::load(&path).unwrap();
        assert_eq!(
            original.identity(),
            Streamed::load(&path).unwrap().identity()
        );
        std::fs::write(&path, wav_bytes(8000, 1, &[0.5; 12])).unwrap();
        let edited = Streamed::load(&path).unwrap();
        assert_ne!(original.identity(), edited.identity());
        assert_eq!(edited.read(8000, 0..1).unwrap(), [0.5, 0.5]);
        std::fs::write(&path, b"RIFF").unwrap();
        assert!(Streamed::load(&path).is_err());
        assert_eq!(original.read(8000, 0..1).unwrap(), [0.25, 0.25]);
        assert_eq!(edited.read(8000, 0..1).unwrap(), [0.5, 0.5]);
    }

    #[test]
    fn refuses_a_page_aligned_truncated_ogg() {
        let bytes = include_bytes!("../../tests/audio/pluck.ogg");
        let last_page = bytes.windows(4).rposition(|w| w == b"OggS").unwrap();
        let mut input = tempfile::tempfile().unwrap();
        input.write_all(&bytes[..last_page]).unwrap();
        input.rewind().unwrap();
        let err = decode_to_disk(BufReader::new(input), &mut Vec::new()).unwrap_err();
        assert!(err.to_string().contains("end-of-stream page"), "{err:#}");
    }

    #[test]
    fn invalid_snapshot_ranges_return_errors() {
        let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/audio/pluck.wav");
        let stream = Streamed::load(&path).unwrap();
        for rate in [22050, 48000] {
            let end = stream.frames_at(rate);
            assert!(stream.read(rate, end..end + 1).is_err());
            assert!(stream.read(rate, end..end).unwrap().is_empty());
        }
        assert!(stream.read(0, 0..1).is_err());
    }

    #[test]
    fn placed_format_errors_match_random_access() {
        for bytes in [b"RIFX".as_slice(), b"RF64", b"BW64", b"\xff\xf1", b"?", b""] {
            let mut input = tempfile::tempfile().unwrap();
            input.write_all(bytes).unwrap();
            input.rewind().unwrap();
            let placed = decode_to_disk(BufReader::new(input), &mut Vec::new()).unwrap_err();
            assert_eq!(placed.to_string(), decode(bytes).unwrap_err().to_string());
        }
    }

    #[test]
    fn placed_flac_reports_both_directions_of_length_mismatch() {
        let source = include_bytes!("../../tests/audio/pluck.flac");
        for declared in [1u64, 10000] {
            let mut bytes = source.to_vec();
            // STREAMINFO packs the sample count into the low 36 bits.
            let format = u64::from_be_bytes(bytes[18..26].try_into().unwrap());
            let format = (format & !((1u64 << 36) - 1)) | declared;
            bytes[18..26].copy_from_slice(&format.to_be_bytes());
            let mut input = tempfile::tempfile().unwrap();
            input.write_all(&bytes).unwrap();
            input.rewind().unwrap();
            let error = decode_to_disk(BufReader::new(input), &mut Vec::new()).unwrap_err();
            assert_eq!(
                error.to_string(),
                format!("FLAC decoded 8820 frames but declares {declared}")
            );
        }
    }

    #[test]
    fn snapshots_match_whole_file_decodes() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/audio");
        let codecs = [
            "pluck.wav",
            "stereo24.wav",
            "pluck.flac",
            "stereo24.flac",
            "pluck.ogg",
            "pluck.mp3",
            "pluck.opus",
        ];
        for name in codecs {
            if name.ends_with(".opus") && !cfg!(feature = "webm") {
                continue;
            }
            let path = root.join(name);
            let stream = Streamed::load(&path).unwrap();
            let whole = load(&path).unwrap();
            for rate in [whole.rate, 8000, 48000] {
                let want = resample(&whole.data, whole.rate, rate);
                assert_eq!(stream.frames_at(rate) * 2, want.len() as u64, "{name}");
                for (i, expected) in want.chunks(1582).enumerate() {
                    let first = i as u64 * 791;
                    let got = stream
                        .read(rate, first..first + (expected.len() / 2) as u64)
                        .unwrap();
                    assert!(
                        got.iter()
                            .map(|x| x.to_bits())
                            .eq(expected.iter().map(|x| x.to_bits())),
                        "{name} at {rate} Hz, frame {first}"
                    );
                }
            }
        }
    }
}
