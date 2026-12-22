//! WAV reading and impulse-response resampling.

use crate::parallel::in_parallel;
use objc2_foundation::{NSData, NSDataReadingOptions, NSString};
use std::path::Path;

/// Minimal, exact WAV reader. Decodes integer PCM (8/16/24/32-bit) and IEEE float (32/64-bit),
/// including WAVE_FORMAT_EXTENSIBLE, straight to f64 with no dithering, resampling or gain.
pub struct WavFile {
    pub channels: Vec<Vec<f64>>,
    pub sample_rate: f64,
    pub bits_per_sample: usize,
    pub is_float: bool,
}

const NOT_WAV: &str = "Not a RIFF/WAVE file.";
const NO_FORMAT: &str = "WAV file has no 'fmt ' chunk.";
const TOO_LONG: &str = "This file is too long to be a BRIR (the limit is 20 seconds).";
const NO_DATA: &str = "WAV file has no 'data' chunk.";

/// Sample rates accepted. The rate decides how much memory resampling needs, so a damaged header mustn't choose it.
const RATES: std::ops::RangeInclusive<usize> = 8_000..=768_000;
/// Longest BRIR accepted. The audio thread's work grows with the length: a song dropped on the window by mistake
/// would need several cores' worth of work in the time one has. Real rooms, cathedrals included, ring for under 15 s.
const MAX_SECONDS: usize = 20;
/// Checked before reading: more than 16 channels × 20 s of 32-bit audio at 192 kHz.
const MAX_BYTES: u64 = 512 << 20;

impl WavFile {
    pub fn channel_count(&self) -> usize {
        self.channels.len()
    }
    pub fn frame_count(&self) -> usize {
        self.channels.first().map_or(0, Vec::len)
    }

    pub fn open(path: &Path) -> Result<Self, String> {
        // A failure here is reported by the read below. Reading (rather than mapping) the file means that it can be
        // replaced or its disk unplugged meanwhile without a crash.
        if std::fs::metadata(path).is_ok_and(|m| m.len() > MAX_BYTES) {
            return Err(TOO_LONG.into());
        }
        // NSData so that a failure reads as macOS words it.
        let data = NSData::dataWithContentsOfFile_options_error(
            &NSString::from_str(&path.to_string_lossy()),
            NSDataReadingOptions::empty(),
        )
        .map_err(|e| e.localizedDescription().to_string())?;
        // SAFETY: the data is immutable and outlives the borrow.
        Self::parse(unsafe { data.as_bytes_unchecked() })
    }

    pub fn parse(d: &[u8]) -> Result<Self, String> {
        // Reads past the end (a truncated header) give 0 rather than crashing.
        let byte = |o: usize| d.get(o).copied().unwrap_or(0) as usize;
        let u16 = |o: usize| byte(o) | byte(o + 1) << 8;
        let u32 = |o: usize| u16(o) | u16(o + 2) << 16;
        let tag = |o: usize| d.get(o..o + 4).unwrap_or(b"");

        if d.len() < 12 || !(tag(0) == b"RIFF" || tag(0) == b"RF64") || tag(8) != b"WAVE" {
            return Err(NOT_WAV.into());
        }
        let (mut fmt, mut nch, mut rate, mut bits, mut align) = (0, 0, 0, 0, 0);
        let mut data: Option<&[u8]> = None;
        let mut ds64_size = None;
        let mut off = 12usize;
        while off + 8 <= d.len() {
            let mut size = u32(off + 4);
            let body = off + 8;
            match tag(off) {
                b"ds64" => ds64_size = Some(u32(body + 8) | u32(body + 12) << 32), // RF64: the 64-bit data size
                b"fmt " => {
                    fmt = u16(body);
                    nch = u16(body + 2);
                    rate = u32(body + 4);
                    align = u16(body + 12);
                    bits = u16(body + 14);
                    if fmt == 0xFFFE && size >= 40 {
                        fmt = u16(body + 24); // SubFormat GUID's first two bytes
                    }
                }
                b"data" => {
                    if let (0xFFFF_FFFF, Some(s)) = (size, ds64_size) {
                        size = s;
                    }
                    data = Some(&d[body..body.saturating_add(size).min(d.len())]);
                }
                _ => {}
            }
            off = body.saturating_add(size).saturating_add(size & 1);
            if data.is_some() && nch > 0 {
                break;
            }
        }
        if nch == 0 {
            return Err(NO_FORMAT.into());
        }
        let data = data.ok_or(NO_DATA)?;
        let is_float = match (fmt, bits) {
            (1, 8 | 16 | 24 | 32) => false,
            (3, 32 | 64) => true,
            _ => return Err(format!("Unsupported WAV format: format tag {fmt}, {bits}-bit")),
        };
        let bytes = bits / 8;
        let frame = if align > 0 { align } else { bytes * nch };
        // The header can say anything. These three numbers decide how much is allocated here and when resampling.
        if frame < bytes * nch {
            return Err(format!("Damaged WAV header: {nch} channels of {bits} bits don't fit in {frame} bytes."));
        }
        if !RATES.contains(&rate) {
            return Err(format!("Unsupported sample rate: {rate} Hz"));
        }
        let frames = data.len() / frame;
        if frames == 0 {
            return Err("WAV file contains no audio.".into());
        }
        if frames > MAX_SECONDS * rate {
            return Err(TOO_LONG.into());
        }
        let decode = |p: &[u8]| -> f64 {
            match (is_float, p.len()) {
                (true, 4) => f32::from_le_bytes(p.try_into().unwrap()) as f64,
                (true, _) => f64::from_le_bytes(p.try_into().unwrap()),
                (false, 1) => (p[0] as f64 - 128.0) / 128.0,
                (false, 2) => i16::from_le_bytes(p.try_into().unwrap()) as f64 / 32768.0,
                // Sign-extend by placing the 24 bits at the top of an i32.
                (false, 3) => (i32::from_le_bytes([0, p[0], p[1], p[2]]) >> 8) as f64 / 8_388_608.0,
                _ => i32::from_le_bytes(p.try_into().unwrap()) as f64 / 2_147_483_648.0,
            }
        };
        let channels: Vec<Vec<f64>> = (0..nch)
            .map(|c| {
                (0..frames)
                    .map(|f| data.get(f * frame + c * bytes..).and_then(|p| p.get(..bytes)).map_or(0.0, decode))
                    .collect()
            })
            .collect();
        // One NaN in a filter makes everything played through it NaN. A 64-bit float can also hold numbers whose square
        // is infinite, which does the same, and leaves the analysis with nothing it can draw. No audio needs more than a
        // 32-bit float can hold.
        if is_float && channels.iter().flatten().any(|v| v.is_nan() || v.abs() > f32::MAX as f64) {
            return Err("WAV file contains samples that aren't usable numbers (NaN, infinite or absurdly large).".into());
        }
        Ok(WavFile { channels, sample_rate: rate as f64, bits_per_sample: bits, is_float })
    }
}

/// High-quality offline band-limited resampler (Kaiser-windowed sinc, 64 zero crossings, double precision).
/// Only ever applied to impulse responses and test sounds, never to the live audio stream.
struct Resampler {
    ratio: f64,
    /// Cutoff relative to the source's Nyquist frequency.
    cutoff: f64,
    /// 64 zero crossings, in source samples.
    half_width: f64,
    window_scale: f64,
    phases: Option<Phases>,
}

/// The filter at each position an output sample can have between two input samples.
///
/// Between 44.1 and 48 kHz there are only 160 of those (the ratio is 160/147), and at most 640 between any of the
/// usual rates. Working them out once, instead of a Bessel function and a sine for every tap of every sample, is what
/// makes resampling fast; `--bench` has the figures.
struct Phases {
    /// The ratio in lowest terms.
    up: usize,
    down: usize,
    /// Input samples on each side of an output sample.
    reach: usize,
    /// `up` rows of `2 × reach + 1` taps.
    taps: Vec<f64>,
}

const BETA: f64 = 12.0;

impl Resampler {
    /// `longest` is the length of the longest input it will be used on.
    fn new(src: f64, dst: f64, longest: usize) -> Resampler {
        let ratio = dst / src;
        let cutoff = ratio.min(1.0) * 0.995;
        let half_width = 64.0 / cutoff;
        let mut r = Resampler { ratio, cutoff, half_width, window_scale: 1.0 / bessel_i0(BETA), phases: None };
        // The table pays off only if its rows are used again and again, which odd ratios don't do.
        if let Some((up, down)) = lowest_terms(dst, src).filter(|(up, _)| 2 * up <= r.output_length(longest)) {
            let reach = half_width as usize + 1;
            let taps = (0..up)
                .flat_map(|p| (0..=2 * reach).map(move |j| p as f64 / up as f64 + reach as f64 - j as f64))
                .map(|d| if d.abs() <= half_width { r.kernel(d) } else { 0.0 })
                .collect();
            r.phases = Some(Phases { up, down, reach, taps });
        }
        r
    }

    fn output_length(&self, input: usize) -> usize {
        (input as f64 * self.ratio).ceil() as usize
    }

    /// The windowed sinc at a distance of `d` source samples.
    fn kernel(&self, d: f64) -> f64 {
        let r = d / self.half_width;
        // `max`: rounding can take r just past 1, and the root of a negative number is NaN.
        let window = bessel_i0(BETA * (1.0 - r * r).max(0.0).sqrt()) * self.window_scale;
        let a = std::f64::consts::PI * self.cutoff * d;
        let sinc = if a.abs() < 1e-12 { 1.0 } else { a.sin() / a };
        self.cutoff * sinc * window
    }

    fn run(&self, x: &[f64]) -> Vec<f64> {
        if x.is_empty() {
            return vec![];
        }
        let out = 0..self.output_length(x.len());
        match &self.phases {
            Some(p) => {
                let width = 2 * p.reach + 1;
                out.map(|n| {
                    // Output sample n is at n × down / up, in input samples.
                    let (whole, phase) = (n * p.down / p.up, n * p.down % p.up);
                    // Tap j goes with input sample whole − reach + j; leave out those before or after the input.
                    let from = p.reach.saturating_sub(whole);
                    let to = width.min((x.len() + p.reach).saturating_sub(whole));
                    if from >= to {
                        return 0.0;
                    }
                    let start = whole + from - p.reach;
                    dot(&p.taps[phase * width + from..phase * width + to], &x[start..start + to - from])
                })
                .collect()
            }
            None => out
                .map(|n| {
                    let t = n as f64 / self.ratio;
                    let first = (t - self.half_width).ceil().max(0.0) as usize;
                    let last = ((t + self.half_width).floor() as usize).min(x.len() - 1);
                    (first..=last).map(|k| x[k] * self.kernel(t - k as f64)).sum()
                })
                .collect(),
        }
    }
}

/// `a / b` in lowest terms, if both are whole numbers.
fn lowest_terms(a: f64, b: f64) -> Option<(usize, usize)> {
    let whole = |v: f64| (v.fract() == 0.0 && (1.0..1e9).contains(&v)).then_some(v as usize);
    let (a, b) = (whole(a)?, whole(b)?);
    let (mut g, mut rest) = (a, b);
    while rest != 0 {
        (g, rest) = (rest, g % rest);
    }
    Some((a / g, b / g))
}

/// Σ a·b, with eight running sums: the compiler may not reorder floating-point additions by itself, and a single sum
/// would make each addition wait for the one before.
fn dot(a: &[f64], b: &[f64]) -> f64 {
    let (a8, b8) = (a.chunks_exact(8), b.chunks_exact(8));
    let rest: f64 = a8.remainder().iter().zip(b8.remainder()).map(|(x, y)| x * y).sum();
    let mut sums = [0.0f64; 8];
    for (x, y) in a8.zip(b8) {
        for ((s, x), y) in sums.iter_mut().zip(x).zip(y) {
            *s = x.mul_add(*y, *s);
        }
    }
    sums.iter().sum::<f64>() + rest
}

pub fn resample(x: &[f64], src: f64, dst: f64) -> Vec<f64> {
    if src == dst {
        return x.to_vec();
    }
    Resampler::new(src, dst, x.len()).run(x)
}

/// Resample several independent impulse responses in parallel, on no more threads than there are cores.
pub fn resample_all(paths: &[&[f64]], src: f64, dst: f64) -> Vec<Vec<f64>> {
    if src == dst {
        return paths.iter().map(|p| p.to_vec()).collect();
    }
    let resampler = Resampler::new(src, dst, paths.iter().map(|p| p.len()).max().unwrap_or(0));
    in_parallel(paths, |p| resampler.run(p))
}

fn bessel_i0(x: f64) -> f64 {
    let (mut sum, mut term) = (1.0, 1.0);
    let q = x * x / 4.0;
    for k in 1..64 {
        term *= q / (k * k) as f64;
        sum += term;
        if term < sum * 1e-17 {
            break;
        }
    }
    sum
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A WAV file of 32-bit floats, with the given header fields.
    fn wav(nch: u16, rate: u32, align: u16, samples: &[f32]) -> Vec<u8> {
        let mut d = b"RIFF\0\0\0\0WAVEfmt ".to_vec();
        d.extend(16u32.to_le_bytes());
        d.extend(3u16.to_le_bytes());
        d.extend(nch.to_le_bytes());
        d.extend(rate.to_le_bytes());
        d.extend(0u32.to_le_bytes());
        d.extend(align.to_le_bytes());
        d.extend(32u16.to_le_bytes());
        d.extend(b"data");
        d.extend((samples.len() as u32 * 4).to_le_bytes());
        d.extend(samples.iter().flat_map(|v| v.to_le_bytes()));
        d
    }

    #[test]
    fn reads_a_sound_file() {
        let w = WavFile::parse(&wav(2, 48_000, 8, &[0.25, -1.0, 0.5, 1.0])).unwrap();
        assert_eq!(w.channels, [[0.25, 0.5], [-1.0, 1.0]]);
        assert_eq!((w.sample_rate, w.bits_per_sample, w.is_float), (48_000.0, 32, true));
    }

    #[test]
    fn rejects_damaged_headers() {
        for rate in [0, 1, 7_999, 768_001, u32::MAX] {
            assert!(WavFile::parse(&wav(2, rate, 8, &[0.0; 8])).is_err(), "rate {rate}");
        }
        assert!(WavFile::parse(&wav(65_535, 48_000, 1, &[0.0; 8])).is_err(), "more channels than fit in a frame");
        assert!(WavFile::parse(&wav(2, 48_000, 8, &[])).is_err(), "no audio");
    }

    #[test]
    fn rejects_samples_that_are_not_numbers() {
        for v in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
            assert!(WavFile::parse(&wav(2, 48_000, 8, &[0.0, 0.0, v, 0.0])).is_err());
        }
    }

    /// A 64-bit float can hold numbers whose square is infinite.
    #[test]
    fn rejects_absurdly_large_samples() {
        let file = |v: f64| {
            let mut d = wav(1, 48_000, 8, &[]);
            d[34..36].copy_from_slice(&64u16.to_le_bytes()); // bits per sample
            d.truncate(40);
            d.extend(16u32.to_le_bytes());
            d.extend([0.5, v].iter().flat_map(|v| v.to_le_bytes()));
            WavFile::parse(&d)
        };
        assert_eq!(file(-1.5).unwrap().channels, [[0.5, -1.5]]);
        assert!(file(1e200).is_err() && file(-1e200).is_err());
    }

    #[test]
    fn limits_the_length() {
        let samples = vec![0.0; 2 * 8_000 * MAX_SECONDS + 2];
        assert!(WavFile::parse(&wav(2, 8_000, 8, &samples)).is_err());
        assert!(WavFile::parse(&wav(2, 8_000, 8, &samples[2..])).is_ok());
    }

    /// Any truncation of a file is an error or a shorter file, never a crash.
    #[test]
    fn survives_truncation() {
        let d = wav(2, 48_000, 8, &[0.5; 16]);
        for n in 0..d.len() {
            let _ = WavFile::parse(&d[..n]);
        }
    }

    /// The table of phases gives what evaluating the filter for every sample does.
    #[test]
    fn phases_match_the_formula() {
        let x: Vec<f64> = (0..3_000).map(|i| ((i * i) as f64 * 0.013).sin()).collect();
        for (src, dst) in [(44_100.0, 48_000.0), (48_000.0, 44_100.0), (96_000.0, 48_000.0), (44_100.0, 192_000.0)] {
            let fast = Resampler::new(src, dst, x.len());
            assert!(fast.phases.is_some());
            let slow = Resampler { phases: None, ..Resampler::new(src, dst, 0) };
            let (a, b) = (fast.run(&x), slow.run(&x));
            assert_eq!(a.len(), b.len());
            let error = a.iter().zip(&b).fold(0.0f64, |m, (a, b)| m.max((a - b).abs()));
            assert!(error < 1e-11, "{src} → {dst}: {error:e}");
        }
    }

    #[test]
    fn resampling_keeps_order_and_length() {
        let paths: Vec<Vec<f64>> = (0..40).map(|i| vec![i as f64; 400 + i]).collect();
        let out = resample_all(&paths.iter().map(|p| &p[..]).collect::<Vec<_>>(), 48_000.0, 96_000.0);
        for (i, y) in out.iter().enumerate() {
            assert_eq!(y.len(), 2 * (400 + i));
            assert!((y[400] - i as f64).abs() < 0.01 * (i as f64 + 1.0));
        }
        assert!(resample(&[], 48_000.0, 44_100.0).is_empty());
        assert_eq!(resample(&[1.0; 3], 44_101.0, 47_999.0).len(), 4);
    }
}
