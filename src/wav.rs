//! WAV reading and impulse-response resampling.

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
const NO_DATA: &str = "WAV file has no 'data' chunk.";

impl WavFile {
    pub fn channel_count(&self) -> usize {
        self.channels.len()
    }
    pub fn frame_count(&self) -> usize {
        self.channels.first().map_or(0, Vec::len)
    }

    pub fn open(path: &Path) -> Result<Self, String> {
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
        let frames = data.len() / frame;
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
        let channels = (0..nch)
            .map(|c| {
                (0..frames)
                    .map(|f| data.get(f * frame + c * bytes..).and_then(|p| p.get(..bytes)).map_or(0.0, decode))
                    .collect()
            })
            .collect();
        Ok(WavFile { channels, sample_rate: rate as f64, bits_per_sample: bits, is_float })
    }
}

/// High-quality offline band-limited resampler (Kaiser-windowed sinc, 64 zero crossings, double precision).
/// Only ever applied to the impulse response, never to the live audio stream.
pub fn resample(x: &[f64], src: f64, dst: f64) -> Vec<f64> {
    if src == dst || x.is_empty() {
        return x.to_vec();
    }
    let ratio = dst / src;
    let out = (x.len() as f64 * ratio).ceil() as usize;
    let fc = ratio.min(1.0) * 0.995; // cutoff relative to source Nyquist
    let half_width = 64.0 / fc; // 64 zero crossings, in source samples
    let beta = 12.0;
    let i0b = bessel_i0(beta);
    (0..out)
        .map(|n| {
            let t = n as f64 / ratio;
            let k0 = (t - half_width).ceil().max(0.0) as usize;
            let k1 = ((t + half_width).floor() as usize).min(x.len() - 1);
            let mut acc = 0.0;
            for k in k0..=k1 {
                let d = t - k as f64;
                let r = d / half_width;
                let w = bessel_i0(beta * (1.0 - r * r).sqrt()) / i0b;
                let a = std::f64::consts::PI * fc * d;
                let s = if a.abs() < 1e-12 { 1.0 } else { a.sin() / a };
                acc += x[k] * fc * s * w;
            }
            acc
        })
        .collect()
}

/// Resample several independent impulse responses in parallel.
pub fn resample_all(paths: &[&[f64]], src: f64, dst: f64) -> Vec<Vec<f64>> {
    std::thread::scope(|s| {
        let jobs: Vec<_> = paths.iter().map(|p| s.spawn(move || resample(p, src, dst))).collect();
        jobs.into_iter().map(|j| j.join().unwrap()).collect()
    })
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
