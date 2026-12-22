//! Everything the analysis window shows, computed from the source IR.

use crate::brir::TrueStereoIr;
use crate::vdsp::RealFft;
use std::f64::consts::{PI, SQRT_2};

type Spectrum = (Vec<f64>, Vec<f64>);

/// Double-precision real FFT returning/accepting the true (unscaled) DFT, bins 0...n/2.
struct TrueFft(RealFft);

impl TrueFft {
    fn new(n: usize) -> Self {
        TrueFft(RealFft::new(n))
    }
    /// `x` must hold exactly n samples.
    fn forward(&self, x: &[f64]) -> Spectrum {
        let half = self.0.n / 2;
        let mut s = (vec![0.0; half + 1], vec![0.0; half + 1]);
        self.forward_into(x, &mut s);
        s
    }
    /// The same, into a spectrum that is used again.
    fn forward_into(&self, x: &[f64], (re, im): &mut Spectrum) {
        let half = self.0.n / 2;
        self.0.forward(x, &mut re[..half], &mut im[..half]);
        re.iter_mut().chain(im.iter_mut()).for_each(|v| *v /= 2.0);
        re[half] = im[0];
        im[0] = 0.0;
        im[half] = 0.0;
    }
    fn inverse(&self, (mut re, mut im): Spectrum) -> Vec<f64> {
        let half = self.0.n / 2;
        im[0] = re[half];
        let mut out = vec![0.0; self.0.n];
        self.0.inverse(&mut re[..half], &mut im[..half], &mut out);
        let scale = 1.0 / self.0.n as f64;
        out.iter_mut().for_each(|v| *v *= scale);
        out
    }
}

pub struct IrAnalysis {
    pub sample_rate: f64,
    pub length: usize,

    // Frequency response: 6 series (4 paths + left-ear sum + right-ear sum), cumulative power per bin.
    bin_hz: f64,
    cum_power: Vec<Vec<f64>>,
    power: Vec<Vec<f64>>,

    // Decay
    pub edc_times: Vec<f64>,
    /// 4 paths, Schroeder backward-integrated, dB re total
    pub edc_db: Vec<Vec<f64>>,
    pub env_times: Vec<f64>,
    /// 4 paths, 1 ms peak envelope, dB re global peak
    pub env_db: Vec<Vec<f64>>,
    pub band_centers: Vec<f64>,
    /// seconds, summed energy of all paths
    pub band_rt60: Vec<Option<f64>>,
    pub band_method: Vec<&'static str>,

    // Headline numbers
    /// mean of 500 Hz & 1 kHz bands
    pub rt60_mid: Option<f64>,
    pub edt: Option<f64>,
    pub drr: f64,
    pub c50: f64,
    pub ild_direct: f64,
    pub itd_micros: f64,

    // Spectrograms
    pub spec_frames: usize,
    /// Samples from one frame to the next.
    pub spec_hop: usize,
    pub spec_rows: usize,
    pub spec_f_min: f64,
    pub spec_f_max: f64,
    /// 4 × (rows × frames), row 0 = highest frequency; dB re global max
    pub spec_db: Vec<Vec<f32>>,

    /// First 100 ms
    pub impulse: Vec<Vec<f64>>,
}

pub const PATH_NAMES: [&str; 4] = ["L spk → L ear", "L spk → R ear", "R spk → L ear", "R spk → R ear"];
pub const SHORT_NAMES: [&str; 4] = ["L→L", "L→R", "R→L", "R→R"];
pub const EAR_NAMES: [&str; 2] = ["Left ear", "Right ear"];
pub const SPEC_RANGE: f32 = 96.0;

/// Samples between spectrogram frames, and the most frames there can be. Longer BRIRs (over 5 s at 48 kHz) get a
/// longer hop: without a limit the picture grows past what a layer can show, and takes memory for detail that has no
/// pixels to go on.
const SPEC_HOP: usize = 64;
const SPEC_MAX_FRAMES: usize = 4096;

/// `f` of each item, on a thread of its own each. For a handful of items that take milliseconds.
fn in_parallel<T: Sync, R: Send>(items: &[T], f: impl Fn(&T) -> R + Sync) -> Vec<R> {
    let f = &f;
    std::thread::scope(|s| {
        let jobs: Vec<_> = items.iter().map(|x| s.spawn(move || f(x))).collect();
        jobs.into_iter().map(|j| j.join().unwrap()).collect()
    })
}

fn energy(x: &[f64]) -> f64 {
    x.iter().fold(0.0, |a, v| a + v * v)
}
fn max_abs(x: &[f64]) -> f64 {
    x.iter().fold(0.0, |m: f64, v| m.max(v.abs()))
}
fn schroeder_db(e: &[f64]) -> Vec<f64> {
    let mut acc = 0.0;
    let mut back: Vec<f64> = e
        .iter()
        .rev()
        .map(|v| {
            acc += v;
            acc
        })
        .collect();
    back.reverse();
    let total = back.first().copied().unwrap_or(0.0).max(1e-30);
    back.iter_mut().for_each(|v| *v = 10.0 * (*v / total).max(1e-30).log10());
    back
}

impl IrAnalysis {
    /// Magnitude (dB) of `series` at `points` log-spaced frequencies with fractional-octave smoothing
    /// (power average over ±width/2 octaves). Width 0 → interpolated raw bins.
    pub fn curve(&self, series: usize, width_oct: f64, f_min: f64, f_max: f64, points: usize) -> Vec<f64> {
        let (c, p) = (&self.cum_power[series], &self.power[series]);
        let nb = p.len();
        let cum = |x: f64| {
            let x = x.clamp(0.0, (nb - 1) as f64);
            let k = x as usize;
            c[k] + (x - k as f64) * p[k]
        };
        let interp = |x: f64| {
            let x = x.clamp(0.0, (nb - 1) as f64);
            let k = (x as usize).min(nb - 2);
            let t = x - k as f64;
            p[k] * (1.0 - t) + p[k + 1] * t
        };
        let ratio = (f_max / f_min).ln();
        (0..points)
            .map(|i| {
                let f = f_min * (ratio * i as f64 / (points - 1) as f64).exp();
                let k1 = f * 2f64.powf(-width_oct / 2.0) / self.bin_hz;
                let k2 = f * 2f64.powf(width_oct / 2.0) / self.bin_hz;
                let pw = if width_oct > 0.0 && k2 - k1 >= 1.0 {
                    (cum(k2 + 0.5) - cum(k1 + 0.5)) / (k2 - k1)
                } else {
                    interp(f / self.bin_hz)
                };
                10.0 * pw.max(1e-30).log10()
            })
            .collect()
    }

    pub fn compute(ir: &TrueStereoIr) -> IrAnalysis {
        let sr = ir.sample_rate;
        let l = ir.paths.iter().map(|p| p.len()).max().unwrap_or(0).max(1);

        // --- Frequency response ---
        let mut n = 1 << 16;
        while n < 2 * l {
            n <<= 1;
        }
        // Zero-padded to the FFT length; `p[..l]` is the path itself.
        let padded: Vec<Vec<f64>> = ir
            .paths
            .iter()
            .map(|p| {
                let mut v = p.to_vec();
                v.resize(n, 0.0);
                v
            })
            .collect();
        let paths: Vec<&[f64]> = padded.iter().map(|p| &p[..l]).collect();
        let fft = TrueFft::new(n);
        let half = n / 2;
        let specs: Vec<Spectrum> = in_parallel(&padded, |p| fft.forward(p));
        let hz = |k: usize| k as f64 * sr / n as f64;
        let add = |a: &[f64], b: &[f64]| -> Vec<f64> { a.iter().zip(b).map(|(x, y)| x + y).collect() };
        let sums: Vec<Spectrum> = [(0, 2), (1, 3)]
            .map(|(a, b): (usize, usize)| (add(&specs[a].0, &specs[b].0), add(&specs[a].1, &specs[b].1)))
            .into();
        let power: Vec<Vec<f64>> = specs
            .iter()
            .chain(&sums)
            .map(|(re, im)| re.iter().zip(im).map(|(r, i)| r * r + i * i).collect())
            .collect();
        drop(sums);
        let cum_power = power
            .iter()
            .map(|p| {
                let mut acc = 0.0;
                std::iter::once(0.0)
                    .chain(p.iter().map(|v| {
                        acc += v;
                        acc
                    }))
                    .collect()
            })
            .collect();

        // --- Decay (broadband) ---
        let edc_step = (l / 1200).max(1);
        let squared = |p: &[f64]| -> Vec<f64> { p.iter().map(|v| v * v).collect() };
        let edc_db = paths.iter().map(|p| schroeder_db(&squared(p)).into_iter().step_by(edc_step).collect()).collect();
        let edc_times = (0..l).step_by(edc_step).map(|i| i as f64 / sr).collect();

        let global_peak = paths.iter().map(|p| max_abs(p)).fold(1e-12, f64::max);
        let env_win = ((sr / 1000.0) as usize).max(1);
        let env_db = paths
            .iter()
            .map(|p| p.chunks(env_win).map(|c| 20.0 * (max_abs(c) / global_peak).max(1e-12).log10()).collect())
            .collect();
        let env_times = (0..l).step_by(env_win).map(|i| i as f64 / sr).collect();

        let fit = |edc: &[f64], a: f64, b: f64| -> Option<f64> {
            let i0 = edc.iter().position(|v| *v <= a)?;
            let i1 = edc.iter().position(|v| *v <= b)?;
            if i1 <= i0 + 8 {
                return None;
            }
            let (mut sx, mut sy, mut sxx, mut sxy) = (0.0, 0.0, 0.0, 0.0);
            let cnt = (i1 - i0 + 1) as f64;
            for (i, y) in edc.iter().enumerate().take(i1 + 1).skip(i0) {
                let x = i as f64 / sr;
                sx += x;
                sy += y;
                sxx += x * x;
                sxy += x * y;
            }
            let slope = (cnt * sxy - sx * sy) / (cnt * sxx - sx * sx);
            (slope < 0.0).then(|| -60.0 / slope)
        };
        // Broadband EDT from summed energy of all paths
        let mut sum_e = vec![0.0; l];
        for p in &paths {
            for (e, v) in sum_e.iter_mut().zip(*p) {
                *e += v * v;
            }
        }
        let edt = fit(&schroeder_db(&sum_e), -0.0001, -10.0);

        // --- Octave-band RT60 (T20, falling back to T10) on summed band energy ---
        let band_centers: Vec<f64> = [63.0, 125.0, 250.0, 500.0, 1000.0, 2000.0, 4000.0, 8000.0, 16000.0]
            .into_iter()
            .filter(|c| c * 1.5 < sr / 2.0)
            .collect();
        let weighted = |s: &Spectrum, w: &[f64]| -> Vec<f64> {
            let mul = |a: &[f64]| a.iter().zip(w).map(|(x, y)| x * y).collect();
            fft.inverse((mul(&s.0), mul(&s.1)))
        };
        let bands = in_parallel(&band_centers, |fc| {
            let (lo, hi) = (fc / SQRT_2, fc * SQRT_2);
            let taper = 2f64.powf(1.0 / 6.0);
            let w: Vec<f64> = (0..=half)
                .map(|k| {
                    let f = hz(k);
                    if f >= lo && f <= hi {
                        1.0
                    } else if f > lo / taper && f < lo {
                        0.5 - 0.5 * (PI * (f * taper / lo).ln() / taper.ln()).cos()
                    } else if f > hi && f < hi * taper {
                        0.5 + 0.5 * (PI * (f / hi).ln() / taper.ln()).cos()
                    } else {
                        0.0
                    }
                })
                .collect();
            let mut e = vec![0.0; l];
            for s in &specs {
                for (e, y) in e.iter_mut().zip(weighted(s, &w)) {
                    *e += y * y;
                }
            }
            let edc = schroeder_db(&e);
            if let Some(t) = fit(&edc, -5.0, -25.0) {
                (Some(t), "T20")
            } else if let Some(t) = fit(&edc, -5.0, -15.0) {
                (Some(t), "T10")
            } else {
                (None, "—")
            }
        });
        let (band_rt60, band_method): (Vec<_>, Vec<_>) = bands.into_iter().unzip();
        let mids: Vec<f64> = band_centers
            .iter()
            .zip(&band_rt60)
            .filter(|(c, _)| **c == 500.0 || **c == 1000.0)
            .filter_map(|(_, t)| *t)
            .collect();
        let rt60_mid = (!mids.is_empty()).then(|| mids.iter().sum::<f64>() / mids.len() as f64);

        // --- Direct sound metrics (ipsilateral paths) ---
        let onset = |p: &[f64]| {
            let pk = max_abs(p);
            p.iter().position(|v| v.abs() >= 0.1 * pk).unwrap_or(0)
        };
        let ms = sr / 1000.0;
        let pairs = [(0usize, 1usize), (3, 2)];
        let (mut drr, mut c50, mut ild) = (0.0, 0.0, 0.0);
        for (ipsi, contra) in pairs {
            let (p, q) = (paths[ipsi], paths[contra]);
            let o = onset(p);
            let (d0, d1) = (o.saturating_sub((0.5 * ms) as usize), l.min(o + (2.5 * ms) as usize));
            let e_dir = energy(&p[d0..d1]);
            let e_tot = energy(p);
            drr += 10.0 * (e_dir / (e_tot - e_dir).max(1e-30)).log10() / 2.0;
            let e_early = energy(&p[d0..l.min(o + (50.0 * ms) as usize)]);
            c50 += 10.0 * (e_early / (e_tot - e_early).max(1e-30)).log10() / 2.0;
            ild += 10.0 * (e_dir / energy(&q[d0..d1]).max(1e-30)).log10() / 2.0;
        }
        // ITD: cross-correlation of <1.5 kHz content within the first 5 ms, lag search ±1 ms.
        let low: Vec<f64> = (0..=half)
            .map(|k| {
                let f = hz(k);
                if f <= 1200.0 {
                    1.0
                } else if f >= 1800.0 {
                    0.0
                } else {
                    0.5 + 0.5 * (PI * (f - 1200.0) / 600.0).cos()
                }
            })
            .collect();
        let lp: Vec<Vec<f64>> = specs.iter().map(|s| weighted(s, &low)).collect();
        let mut itd = 0.0;
        for (ipsi, contra) in pairs {
            let o = onset(paths[ipsi]);
            let (a0, a1) = (o.saturating_sub(ms as usize), l.min(o + (5.0 * ms) as usize));
            let max_lag = (1.2 * ms) as i64;
            let (mut best, mut best_v) = (0, f64::NEG_INFINITY);
            for lag in -max_lag..=max_lag {
                let mut acc = 0.0;
                for i in a0..a1 {
                    let j = i as i64 + lag;
                    if j >= 0 && j < l as i64 {
                        acc += lp[ipsi][i] * lp[contra][j as usize];
                    }
                }
                if acc > best_v {
                    best_v = acc;
                    best = lag;
                }
            }
            itd += (best as f64 / sr * 1e6).abs() / 2.0;
        }

        // --- Spectrograms ---
        let (w, nfft, rows) = (1024usize, 4096usize, 256usize);
        let hop = SPEC_HOP.max(l.div_ceil(SPEC_MAX_FRAMES));
        let sfft = TrueFft::new(nfft);
        let window: Vec<f64> = (0..w).map(|i| 0.5 - 0.5 * (2.0 * PI * i as f64 / w as f64).cos()).collect();
        let frames = l.div_ceil(hop);
        let (f_min, f_max) = (20.0, 20000f64.min(sr / 2.0));
        let s_bin = sr / nfft as f64;
        let edges: Vec<f64> =
            (0..=rows).map(|r| f_min * (f_max / f_min).powf(r as f64 / rows as f64) / s_bin).collect();
        let nb = nfft / 2 + 1;
        let mut spec_db: Vec<Vec<f32>> = in_parallel(&paths, |p| {
            let mut db = vec![-300f32; rows * frames];
            let mut frame = vec![0.0; nfft];
            let mut spectrum = (vec![0.0; nb], vec![0.0; nb]);
            let mut pw = vec![0.0; nb];
            for f in 0..frames {
                let c = f * hop;
                for i in 0..w {
                    frame[i] = match (c + i).checked_sub(w / 2) {
                        Some(t) if t < l => p[t] * window[i],
                        _ => 0.0,
                    };
                }
                sfft.forward_into(&frame, &mut spectrum);
                for (pw, (r, i)) in pw.iter_mut().zip(spectrum.0.iter().zip(&spectrum.1)) {
                    *pw = r * r + i * i;
                }
                for r in 0..rows {
                    let (k1, k2) = (edges[r], edges[r + 1]);
                    let v = if k2 - k1 < 1.0 {
                        let x = (k1 + k2) / 2.0;
                        let k = (x as usize).min(nb - 2);
                        let t = x - k as f64;
                        pw[k] * (1.0 - t) + pw[k + 1] * t
                    } else {
                        let bins = &pw[k1.ceil() as usize..=(k2 as usize).min(nb - 1)];
                        bins.iter().sum::<f64>() / bins.len() as f64
                    };
                    db[(rows - 1 - r) * frames + f] = (10.0 * v.max(1e-30).log10()) as f32;
                }
            }
            db
        });
        let gmax = spec_db.iter().flatten().fold(-300f32, |m, v| m.max(*v));
        spec_db.iter_mut().flatten().for_each(|v| *v -= gmax);

        let imp_len = l.min((0.1 * sr) as usize);
        IrAnalysis {
            sample_rate: sr,
            length: l,
            bin_hz: sr / n as f64,
            cum_power,
            power,
            edc_times,
            edc_db,
            env_times,
            env_db,
            band_centers,
            band_rt60,
            band_method,
            rt60_mid,
            edt,
            drr,
            c50,
            ild_direct: ild,
            itd_micros: itd,
            spec_frames: frames,
            spec_hop: hop,
            spec_rows: rows,
            spec_f_min: f_min,
            spec_f_max: f_max,
            spec_db,
            impulse: paths.iter().map(|p| p[..imp_len].to_vec()).collect(),
        }
    }

    /// One path's spectrogram as `spec_frames` × `spec_rows` RGBX pixels.
    pub fn spectrogram_pixels(&self, path: usize) -> Vec<u8> {
        self.spec_db[path]
            .iter()
            .flat_map(|db| {
                let [r, g, b] = ramp(((db + SPEC_RANGE) / SPEC_RANGE) as f64);
                [r, g, b, 255]
            })
            .collect()
    }
}

/// Spectrogram colours: a single-hue sequential ramp, dark → blue → pale.
pub const RAMP_STOPS: [(f64, [u8; 3]); 9] = [
    (0.00, [0x1a, 0x1a, 0x19]),
    (0.18, [0x0d, 0x36, 0x6b]),
    (0.36, [0x18, 0x4f, 0x95]),
    (0.52, [0x25, 0x6a, 0xbf]),
    (0.66, [0x39, 0x87, 0xe5]),
    (0.78, [0x6d, 0xa7, 0xec]),
    (0.88, [0x9e, 0xc5, 0xf4]),
    (0.95, [0xcd, 0xe2, 0xfb]),
    (1.00, [0xf4, 0xf8, 0xfe]),
];

pub fn ramp(t: f64) -> [u8; 3] {
    let x = t.clamp(0.0, 1.0);
    let mut i = 0;
    while i < RAMP_STOPS.len() - 2 && x > RAMP_STOPS[i + 1].0 {
        i += 1;
    }
    let ((t0, c0), (t1, c1)) = (RAMP_STOPS[i], RAMP_STOPS[i + 1]);
    let u = (x - t0) / (t1 - t0);
    std::array::from_fn(|k| {
        let (a, b) = (c0[k] as f64, c1[k] as f64);
        (a + (b - a) * u).round().clamp(0.0, 255.0) as u8
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::brir::{Speaker, SpeakerPair};
    use crate::selftest::synthetic_set;

    fn analyse(frames: usize) -> IrAnalysis {
        IrAnalysis::compute(&synthetic_set(&[Speaker::FL, Speaker::FR], frames).pair(SpeakerPair::Front).unwrap())
    }

    #[test]
    fn spectrograms_have_a_largest_size() {
        let a = analyse(48_000);
        assert_eq!((a.spec_hop, a.spec_frames), (64, 750));
        let a = analyse(400_000);
        assert!(a.spec_frames <= SPEC_MAX_FRAMES && a.spec_hop * a.spec_frames >= a.length);
        assert_eq!(a.spec_db[3].len(), a.spec_frames * a.spec_rows);
    }

    #[test]
    fn very_short_responses_are_analysed() {
        for frames in [1, 2, 50] {
            assert_eq!(analyse(frames).length, frames);
        }
    }
}
