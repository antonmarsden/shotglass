//! Sub-frame sample sets (#187): the 2-D lens and pixel points behind
//! `iSubframeLens` and `iSubframePixel`.
//!
//! - Lens: the N-point Hammersley set, near-optimal for a known 2-D count, with point
//!   k·p mod N for sub-frame k (a rank-1 lattice with shutter time) and a toroidal shift per frame. (An Owen-scrambled Sobol set
//!   was tried first: its progressive and high-dimensional strengths don't apply to a
//!   fixed 2-D count, and the `dof` film had 7–15% more error with it.)
//! - Pixel: a 2-D Sobol set with hash-based Owen scrambling (Burley, "Practical
//!   Hash-based Owen Scrambling", JCGT 2020) under its own seed: index shuffled with a
//!   nested uniform scramble, then each dimension scrambled. Sub-frame k takes shuffled
//!   index k; the shuffle is nested, so any aligned run of 2^j sub-frames (a stretch of
//!   the shutter) is stratified on its own. Independent of the lens set.
//!
//! Everything is a function of (seed, k, N) with `seed = frame_seed(film, n)`:
//! deterministic per frame, different between frames and films.
//!
//! Only the properties are contract (docs/motion-blur.md, checked by `properties`):
//! values in [0, 1), centred with one sub-frame, stratified per dimension and in 2-D,
//! decorrelated, stable per (film, frame). The exact values may change.

/// A nested uniform (Owen) scramble of the bits of `x`: reverse the bits, apply the
/// Laine–Karras style hash permutation (Burley 2020, with its improved constants),
/// reverse back. Each output bit depends only on the input bits above it.
fn nested_uniform_scramble(x: u32, seed: u32) -> u32 {
    let mut x = x.reverse_bits();
    x ^= x.wrapping_mul(0x3d20_adea);
    x = x.wrapping_add(seed);
    x = x.wrapping_mul((seed >> 16) | 1);
    x ^= x.wrapping_mul(0x0552_6c56);
    x ^= x.wrapping_mul(0x53a2_2864);
    x.reverse_bits()
}

/// The first two Sobol dimensions of point `i` as 32-bit fractions: van der Corput, and
/// the dimension with primitive polynomial x + 1 (v_0 = 2^31, v_k = v_{k−1} ^ (v_{k−1} >> 1)).
/// A (0, 2)-sequence: every aligned block of 2^m points has one point in each
/// elementary interval of area 2^−m.
fn sobol2(i: u32) -> [u32; 2] {
    let (mut y, mut v, mut b) = (0u32, 1u32 << 31, i);
    while b != 0 {
        if b & 1 != 0 {
            y ^= v;
        }
        b >>= 1;
        v ^= v >> 1;
    }
    [i.reverse_bits(), y]
}

/// A 32-bit integer mix (lowbias32, Wellons).
fn mix(mut x: u32) -> u32 {
    x ^= x >> 16;
    x = x.wrapping_mul(0x7feb_352d);
    x ^= x >> 15;
    x = x.wrapping_mul(0x846c_a68b);
    x ^= x >> 16;
    x
}

fn combine(seed: u32, v: u32) -> u32 {
    mix(seed ^ mix(v.wrapping_add(0x9e37_79b9)))
}

/// The seed for film frame `n` of the film titled `film` (FNV-1a of the title, mixed
/// with the frame number).
pub fn frame_seed(film: &str, n: i64) -> u32 {
    let mut h: u32 = 0x811c_9dc5;
    for b in film.bytes() {
        h = (h ^ b as u32).wrapping_mul(0x0100_0193);
    }
    combine(combine(h, n as u32), (n >> 32) as u32)
}

/// Stream ids: one independent 2-D set each.
const LENS: u32 = 1;
const PIXEL: u32 = 2;

/// Point k of the Owen-scrambled 2-D Sobol set of stream `stream` under `seed`.
fn owen_sobol2(seed: u32, stream: u32, k: u32) -> [f32; 2] {
    let s = combine(seed, stream);
    let [x, y] = sobol2(nested_uniform_scramble(k, s));
    // 24 bits: exact in an f32, and < 1.
    let to_f = |v: u32| (v >> 8) as f32 * (1.0 / 16_777_216.0);
    [
        to_f(nested_uniform_scramble(x, combine(s, 0x10))),
        to_f(nested_uniform_scramble(y, combine(s, 0x11))),
    ]
}

/// The stride that shuffles which Hammersley point a sub-frame gets: coprime to `n`
/// (so every point is used once), the nearest such to n/φ (well spread in time).
fn hammersley_stride(n: u32) -> u32 {
    fn gcd(a: u32, b: u32) -> u32 {
        if b == 0 { a } else { gcd(b, a % b) }
    }
    let target = (n as f64 / std::f64::consts::GOLDEN_RATIO).round().max(1.0) as u32;
    (0..n)
        .flat_map(|d| [target + d, target.saturating_sub(d)])
        .find(|&p| p >= 1 && p < n.max(2) && gcd(p, n) == 1)
        .unwrap_or(1)
}

/// Lens point of sub-frame k of n: the n-point Hammersley set (x = (i + ½)/n, y = the
/// radical inverse of i + ½/n), point i = k·p mod n with p coprime to n near n/φ, so the lens isn't a ramp in shutter time: (k/n, x) is a rank-1
/// lattice. Randomised per frame without losing its strata: a toroidal shift of x
/// (keeps the columns of 1/n and the lattice in time; an XOR shift would scramble the
/// lattice, measurably worse on the `dof` film's blurred frames) and of y (rows of
/// 2^−m stay occupied: the first 2^m radical inverses are evenly spaced).
fn hammersley_lens(seed: u32, k: u32, n: u32) -> [f32; 2] {
    let s = combine(seed, LENS);
    let (sx, sy) = (combine(s, 0x20), combine(s, 0x21));
    let i = (k as u64 * hammersley_stride(n) as u64 % n as u64) as u32;
    let half = (1u64 << 31) / n as u64; // ½/n as a 32-bit fraction (exact for 2^m)
    let y = i.reverse_bits().wrapping_add(half as u32).wrapping_add(sy);
    // x = (i + ½)/n as a 32-bit fraction.
    let x = (((i as u64 * 2 + 1) << 31) / n as u64) as u32;
    let x = x.wrapping_add(sx);
    let to_f = |v: u32| (v >> 8) as f32 * (1.0 / 16_777_216.0);
    [to_f(x), to_f(y)]
}

/// `iSubframeLens` and `iSubframePixel` for sub-frame `k` of `n` under `seed`
/// (`frame_seed`): each in [0, 1)², (0.5, 0.5) with one sub-frame.
pub fn subframe_samples(seed: u32, k: i32, n: i32) -> ([f32; 2], [f32; 2]) {
    if n <= 1 {
        return ([0.5; 2], [0.5; 2]);
    }
    let k = k.rem_euclid(n) as u32;
    (
        hammersley_lens(seed, k, n as u32),
        owen_sobol2(seed, PIXEL, k),
    )
}

/// The contract's properties, checked for `samples` (the selftest runs this on
/// `subframe_samples`; mutations of it must fail here):
/// - centred with one sub-frame, values in [0, 1), deterministic;
/// - stratified at the full count: the lens set has one point in each of N columns
///   and in each row of height 2^−m (2^m the largest power of two ≤ N; at least one
///   when N isn't 2^m); the pixel set one in every elementary interval of area 1/N the same for N = 2^m, also over every
///   aligned run of 2^j sub-frames (a stretch of the shutter), otherwise over the
///   first 2^m;
/// - decorrelated: averaged over frames, lens vs pixel, and each vs the sub-frame's
///   place in the shutter (k/N), have correlation near 0, and the lens and pixel
///   points of a sub-frame differ; on each axis, consecutive sub-frames' points are
///   far apart (a ramp in shutter time isn't, whatever the frame's shift);
/// - stable per frame: other frames and other films get other sets.
pub fn properties(samples: impl Fn(u32, i32, i32) -> ([f32; 2], [f32; 2])) -> Result<(), String> {
    let seeds: Vec<u32> = (0..96).map(|n| frame_seed("properties", n)).collect();
    for &s in &seeds[..4] {
        if samples(s, 0, 1) != ([0.5; 2], [0.5; 2]) {
            return Err("one sub-frame isn't (0.5, 0.5)".into());
        }
    }
    let cell = |v: f32, bits: u32| (v as f64 * (1u64 << bits) as f64).floor() as usize;
    for &s in &seeds[..8] {
        for n in 2..=70i32 {
            let pts: Vec<_> = (0..n).map(|k| samples(s, k, n)).collect();
            for (k, p) in pts.iter().enumerate() {
                if *p != samples(s, k as i32, n) {
                    return Err(format!("sub-frame {k} of {n} isn't deterministic"));
                }
                if p.0.iter().chain(&p.1).any(|v| !(0.0..1.0).contains(v)) {
                    return Err(format!("sub-frame {k} of {n} out of [0, 1): {p:?}"));
                }
            }
            let m = 31 - (n as u32).leading_zeros();
            let pow2 = 1usize << m == n as usize;
            let lens: Vec<[f32; 2]> = pts.iter().map(|p| p.0).collect();
            // Lens, the whole frame's set: one point per column of width 1/N; one per
            // row of height 2^−m (at least one when N isn't a power of two).
            let mut cols = vec![0; n as usize];
            let mut rows = vec![0; 1 << m];
            for p in &lens {
                cols[((p[0] as f64 * n as f64).floor() as usize).min(n as usize - 1)] += 1;
                rows[cell(p[1], m)] += 1;
            }
            if cols.iter().any(|&c| c != 1) {
                return Err(format!(
                    "lens.x of {n} sub-frames isn't one per 1/{n} column"
                ));
            }
            if rows.iter().any(|&c| c == 0 || (pow2 && c != 1)) {
                return Err(format!(
                    "lens.y of {n} sub-frames isn't stratified in {} rows",
                    1 << m
                ));
            }
            // Pixel: also every aligned run of 2^j sub-frames (a stretch of the shutter)
            // for N = 2^m; otherwise the first 2^m.
            let runs: Vec<(u32, usize)> = if pow2 {
                (0..=m)
                    .flat_map(|j| (0..n as usize >> j).map(move |b| (j, b << j)))
                    .collect()
            } else {
                vec![(m, 0)]
            };
            for (j, start) in runs {
                let run: Vec<[f32; 2]> = pts[start..start + (1 << j)].iter().map(|p| p.1).collect();
                stratified("pixel", &run, j, start, n)?;
            }
        }
    }
    // Decorrelation: mean correlation over frames, at N = 16 and 64.
    for n in [16i32, 64] {
        let mut acc = [0f64; 6];
        for &s in &seeds {
            let pts: Vec<_> = (0..n).map(|k| samples(s, k, n)).collect();
            let t: Vec<f64> = (0..n).map(|k| (k as f64 + 0.5) / n as f64).collect();
            // Columns: lens.x, lens.y, pixel.x, pixel.y.
            let col = |c: usize| -> Vec<f64> {
                pts.iter()
                    .map(|p| [p.0[0], p.0[1], p.1[0], p.1[1]][c] as f64)
                    .collect()
            };
            let (lx, ly, px, py) = (col(0), col(1), col(2), col(3));
            let pairs = [
                (&lx, &px),
                (&ly, &py),
                (&lx, &py),
                (&t, &lx),
                (&t, &ly),
                (&t, &px),
            ];
            for (a, (u, v)) in acc.iter_mut().zip(pairs) {
                *a += corr(u, v) / seeds.len() as f64;
            }
            // Shift-invariant: on each axis, consecutive sub-frames (neighbours in the
            // shutter) take points far apart on the torus (a ramp moves 1/N; independent
            // points average 1/4).
            for (name, axis) in [
                ("lens.x", &lx),
                ("lens.y", &ly),
                ("pixel.x", &px),
                ("pixel.y", &py),
            ] {
                let step = axis
                    .windows(2)
                    .map(|w| {
                        let d = (w[1] - w[0]).abs();
                        d.min(1.0 - d)
                    })
                    .sum::<f64>()
                    / (n - 1) as f64;
                if step < 0.15 {
                    return Err(format!(
                        "{name} follows the shutter: consecutive sub-frames move {step:.3} on average (N = {n})"
                    ));
                }
            }
            if pts.iter().filter(|p| p.0 == p.1).count() > 1 {
                return Err(format!("lens and pixel points coincide ({n} sub-frames)"));
            }
        }
        let names = [
            "lens.x~pixel.x",
            "lens.y~pixel.y",
            "lens.x~pixel.y",
            "time~lens.x",
            "time~lens.y",
            "time~pixel.x",
        ];
        for (name, a) in names.iter().zip(acc) {
            if a.abs() > 0.06 {
                return Err(format!(
                    "{name} correlate ({a:.3} averaged over frames, N = {n})"
                ));
            }
        }
    }
    // Per frame and per film.
    let set = |s: u32| (0..16).map(|k| samples(s, k, 16)).collect::<Vec<_>>();
    if set(frame_seed("a", 0)) == set(frame_seed("a", 1)) {
        return Err("frames 0 and 1 get the same set".into());
    }
    if set(frame_seed("a", 0)) == set(frame_seed("b", 0)) {
        return Err("two films get the same set".into());
    }
    Ok(())
}

/// One point of `set` (2^j points, sub-frames `start`.. of `n`) in every elementary
/// interval 2^a × 2^(j−a).
fn stratified(name: &str, set: &[[f32; 2]], j: u32, start: usize, n: i32) -> Result<(), String> {
    let cell = |v: f32, bits: u32| (v as f64 * (1u64 << bits) as f64).floor() as usize;
    for a in 0..=j {
        let mut seen = vec![false; 1 << j];
        for p in set {
            let c = (cell(p[0], a) << (j - a)) | cell(p[1], j - a);
            if std::mem::replace(&mut seen[c], true) {
                return Err(format!(
                    "{name} points of sub-frames {start}..{} of {n} aren't stratified in {}×{} cells",
                    start + (1 << j),
                    1 << a,
                    1 << (j - a)
                ));
            }
        }
    }
    Ok(())
}

fn corr(u: &[f64], v: &[f64]) -> f64 {
    let n = u.len() as f64;
    let (mu, mv) = (u.iter().sum::<f64>() / n, v.iter().sum::<f64>() / n);
    let (mut c, mut su, mut sv) = (0.0, 0.0, 0.0);
    for (a, b) in u.iter().zip(v) {
        c += (a - mu) * (b - mv);
        su += (a - mu) * (a - mu);
        sv += (b - mv) * (b - mv);
    }
    c / (su * sv).sqrt().max(1e-12)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn subframe_samples_have_the_contract_properties() {
        properties(subframe_samples).unwrap();
    }

    #[test]
    fn mutations_fail_the_properties() {
        // Lens and pixel from one stream: correlated.
        assert!(
            properties(|s, k, n| {
                let (l, _) = subframe_samples(s, k, n);
                (l, l)
            })
            .is_err()
        );
        // Lens a ramp in time (the #174 concern).
        assert!(
            properties(|s, k, n| {
                let (l, p) = subframe_samples(s, k, n);
                if n > 1 {
                    ([(k as f32 + 0.5) / n as f32, l[1]], p)
                } else {
                    (l, p)
                }
            })
            .is_err()
        );
        // Independent random points: not stratified.
        assert!(
            properties(|s, k, n| {
                if n <= 1 {
                    return ([0.5; 2], [0.5; 2]);
                }
                let r = |d| (combine(combine(s, k as u32), d) >> 8) as f32 / 16_777_216.0;
                ([r(1), r(2)], [r(3), r(4)])
            })
            .is_err()
        );
        // The same set every frame.
        assert!(properties(|_, k, n| subframe_samples(1, k, n)).is_err());
    }
}
