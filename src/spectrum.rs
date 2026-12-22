//! The live spectrum of what is being played: a tap on the audio thread's output, and the spectrum of its last few
//! milliseconds. Nothing is averaged over time, so the display follows the audio as fast as the window allows.

use crate::vdsp::RealFft;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicUsize, Ordering::Relaxed};

/// Twice the longest window, so that the audio thread doesn't write where a window is being read.
const RING: usize = 1 << 15;
/// The lowest level shown.
pub const FLOOR_DB: f64 = -90.0;
/// Bands per octave: each is a twelfth of an octave wide.
const BANDS_PER_OCTAVE: f64 = 12.0;

/// The most recent output, both ears mixed to mono. The audio thread writes and the main thread reads, without
/// locks: a read that overlaps a write gets a few samples of the wrong age, which a display doesn't show.
pub struct Tap {
    samples: [AtomicU32; RING],
    /// Samples written so far.
    written: AtomicUsize,
    sample_rate: AtomicU64,
    /// Whether anybody is watching; the audio thread does nothing otherwise.
    enabled: AtomicBool,
}

pub static TAP: Tap = Tap {
    samples: [const { AtomicU32::new(0) }; RING],
    written: AtomicUsize::new(0),
    sample_rate: AtomicU64::new(0),
    enabled: AtomicBool::new(false),
};

impl Tap {
    pub fn set_enabled(&self, on: bool) {
        self.enabled.store(on, Relaxed)
    }

    /// Record `frames` frames of the output just written. Called by the audio thread only.
    ///
    /// # Safety
    /// Both pointers must be valid for `frames` frames at `stride`.
    #[inline]
    pub unsafe fn write(&self, out: [*const f32; 2], stride: usize, frames: usize, sample_rate: f64) {
        if !self.enabled.load(Relaxed) {
            return;
        }
        let mut at = self.written.load(Relaxed);
        for j in 0..frames {
            // SAFETY: within the caller's buffers.
            let mono = unsafe { 0.5 * (*out[0].add(j * stride) + *out[1].add(j * stride)) };
            self.samples[at & (RING - 1)].store(mono.to_bits(), Relaxed);
            at = at.wrapping_add(1);
        }
        self.sample_rate.store(sample_rate.to_bits(), Relaxed);
        self.written.store(at, Relaxed);
    }

    /// Copy the latest samples into `into`, oldest first; returns how many have been written in all.
    fn latest(&self, into: &mut [f64]) -> usize {
        let end = self.written.load(Relaxed);
        let start = end.wrapping_sub(into.len());
        for (i, v) in into.iter_mut().enumerate() {
            *v = f32::from_bits(self.samples[start.wrapping_add(i) & (RING - 1)].load(Relaxed)) as f64;
        }
        end
    }
}

/// Turns the tap's latest samples into levels of bands spaced evenly on a logarithmic frequency axis.
pub struct Analyzer {
    fft: RealFft,
    window: Vec<f64>,
    x: Vec<f64>,
    re: Vec<f64>,
    im: Vec<f64>,
    /// The power below each bin's centre, for adding up a band of any width.
    sums: Vec<f64>,
    seen: usize,
}

/// About 85 ms of audio, whatever the rate: long enough to tell bass notes apart, short enough to look immediate.
fn length_for(sample_rate: f64) -> usize {
    match sample_rate {
        r if r > 140_000.0 => 16_384,
        r if r > 70_000.0 => 8192,
        _ => 4096,
    }
}

impl Analyzer {
    pub fn new() -> Analyzer {
        Analyzer::with_length(length_for(48_000.0))
    }
    fn with_length(n: usize) -> Analyzer {
        let hann = |i: usize| 0.5 - 0.5 * (std::f64::consts::TAU * i as f64 / n as f64).cos();
        Analyzer {
            fft: RealFft::new(n),
            window: (0..n).map(hann).collect(),
            x: vec![0.0; n],
            re: vec![0.0; n / 2],
            im: vec![0.0; n / 2],
            sums: vec![0.0; n / 2 + 1],
            seen: usize::MAX,
        }
    }

    /// The level in dBFS of each band between `f_min` and `f_max`, lowest first, where a full-scale sine reads
    /// 0 dBFS in its band. Returns false, leaving `levels` empty, when no new audio has arrived since the last call.
    pub fn bands(&mut self, f_min: f64, f_max: f64, levels: &mut Vec<f64>) -> bool {
        levels.clear();
        let rate = f64::from_bits(TAP.sample_rate.load(Relaxed));
        if rate <= 0.0 {
            return false;
        }
        if length_for(rate) != self.fft.n {
            *self = Analyzer::with_length(length_for(rate));
        }
        let n = self.fft.n;
        let written = TAP.latest(&mut self.x);
        if std::mem::replace(&mut self.seen, written) == written {
            return false;
        }
        for (x, w) in self.x.iter_mut().zip(&self.window) {
            *x *= w;
        }
        self.fft.forward(&self.x, &mut self.re, &mut self.im);
        // The transform is scaled by 2 and the window halves a sine's peak, so a sine of amplitude 1 peaks at n/2.
        // Its power is spread over the window's main lobe, 1.5 bins wide.
        let scale = (2.0 / n as f64).powi(2) / 1.5;
        // Each bin's power, then the power below each bin's centre. The power density runs in straight lines from
        // one bin to the next, so that bands narrower than a bin (the bass) change smoothly, not in steps.
        self.re[0] = 0.0;
        self.sums[0] = 0.0;
        for i in 1..n / 2 {
            self.re[i] = (self.re[i] * self.re[i] + self.im[i] * self.im[i]) * scale;
            self.sums[i] = self.sums[i - 1] + 0.5 * (self.re[i - 1] + self.re[i]);
        }
        let last = n / 2 - 1;
        let below = |bin: f64| {
            let t = bin.clamp(0.0, last as f64);
            let i = (t as usize).min(last - 1);
            let f = t - i as f64;
            self.sums[i] + f * (self.re[i] + 0.5 * f * (self.re[i + 1] - self.re[i]))
        };
        let count = ((f_max / f_min).log2() * BANDS_PER_OCTAVE).round() as usize;
        let edge = |i: usize| f_min * (f_max / f_min).powf(i as f64 / count as f64) / rate * n as f64;
        levels.extend((0..count).map(|i| {
            let power = below(edge(i + 1)) - below(edge(i));
            if power > 0.0 { (10.0 * power.log10()).max(FLOOR_DB) } else { FLOOR_DB }
        }));
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn windows_last_about_as_long_at_every_rate() {
        for rate in [44_100.0, 48_000.0, 88_200.0, 96_000.0, 176_400.0, 192_000.0] {
            let n = length_for(rate);
            assert!((0.08..0.1).contains(&(n as f64 / rate)), "{rate}");
            assert!(2 * n <= RING);
        }
    }
}
