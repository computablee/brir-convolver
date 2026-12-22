//! Builds the surround test: a stock macOS sound played from each virtual speaker in turn, rendered
//! binaurally (convolved with that speaker's BRIRs) offline, so the live convolver only has to mix it in.

use crate::brir::{file_name, BrirSet, Speaker, Speaker::*};
use crate::vdsp::RealFft;
use crate::wav::resample;
use objc2::AnyThread;
use objc2_avf_audio::{AVAudioFile, AVAudioPCMBuffer};
use objc2_foundation::{NSString, NSURL};
use std::f64::consts::PI;
use std::path::{Path, PathBuf};

const SOUNDS_DIRECTORY: &str = "/System/Library/Sounds";
/// Around the room clockwise from front left, then the heights.
pub const ORDER: [Speaker; 11] = [FL, FC, FR, SR, BR, BL, SL, TFL, TFR, TBR, TBL];
const GAP_SECONDS: f64 = 0.45;
/// Peak level of the rendered test (−6 dBFS), so it never makes the adaptive preamp drop.
pub const PEAK: f64 = 0.5;
/// Longer sounds are cut to this length, with a short fade-out, so a full sweep stays brief.
const MAX_CLIP_SECONDS: f64 = 1.2;
const FADE_SECONDS: f64 = 0.08;

pub struct Plan {
    pub left: Vec<f64>,
    pub right: Vec<f64>,
    /// Each speaker and the frame its turn starts at.
    pub segments: Vec<(Speaker, usize)>,
}

pub fn available_sounds() -> Vec<String> {
    let mut names: Vec<String> = std::fs::read_dir(SOUNDS_DIRECTORY)
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|e| Some(e.file_name().to_str()?.strip_suffix(".aiff")?.to_string()))
        .collect();
    names.sort();
    names
}

pub fn path_for(sound: &str) -> PathBuf {
    Path::new(SOUNDS_DIRECTORY).join(format!("{sound}.aiff"))
}

pub fn make(sound: &str, brir: &BrirSet) -> Result<Plan, String> {
    let mut clip = load_mono(&path_for(sound), brir.sample_rate)?;
    let max_len = (MAX_CLIP_SECONDS * brir.sample_rate) as usize;
    if clip.len() > max_len {
        clip.truncate(max_len);
        let fade = (FADE_SECONDS * brir.sample_rate) as usize;
        for (i, x) in clip[max_len - fade..].iter_mut().enumerate() {
            *x *= 0.5 * (1.0 + (PI * i as f64 / fade as f64).cos());
        }
    }
    Ok(render(&clip, brir))
}

pub fn render(clip: &[f64], brir: &BrirSet) -> Plan {
    let speakers: Vec<_> = ORDER.into_iter().filter_map(|s| brir.ir(s)).collect();
    let step = clip.len() + (GAP_SECONDS * brir.sample_rate) as usize;
    let total = (speakers.len().saturating_sub(1) * step + clip.len() + brir.len()).max(1);
    let mut ears = [vec![0.0f64; total], vec![0.0f64; total]];
    let mut segments = vec![];
    for (i, ir) in speakers.iter().enumerate() {
        let start = i * step;
        for (dst, h) in ears.iter_mut().zip([&ir.left, &ir.right]) {
            for (y, x) in dst[start..].iter_mut().zip(convolve(clip, h)) {
                *y += x;
            }
        }
        segments.push((ir.speaker, start));
    }
    let pk = ears.iter().flatten().fold(0.0f64, |m, v| m.max(v.abs()));
    if pk > 0.0 {
        let g = PEAK / pk;
        ears.iter_mut().flatten().for_each(|v| *v *= g);
    }
    let [left, right] = ears;
    Plan { left, right, segments }
}

/// Decode a sound file to mono f64 at `rate`.
pub fn load_mono(path: &Path, rate: f64) -> Result<Vec<f64>, String> {
    let name = file_name(path);
    let url = NSURL::fileURLWithPath(&NSString::from_str(&path.to_string_lossy()));
    let describe = |e: objc2::rc::Retained<objc2_foundation::NSError>| e.localizedDescription().to_string();
    // SAFETY: plain AVFAudio calls on objects created here; the sample pointers are read only within the
    // buffer's frame length and channel count, while the buffer is alive.
    unsafe {
        let file = AVAudioFile::initForReading_error(AVAudioFile::alloc(), &url).map_err(describe)?;
        let fmt = file.processingFormat();
        let buf =
            AVAudioPCMBuffer::initWithPCMFormat_frameCapacity(AVAudioPCMBuffer::alloc(), &fmt, file.length() as u32)
                .ok_or_else(|| format!("Couldn't allocate a buffer for {name}."))?;
        file.readIntoBuffer_error(&buf).map_err(describe)?;
        let (n, channels) = (buf.frameLength() as usize, fmt.channelCount() as usize);
        let data = buf.floatChannelData();
        // (A rate of 0 would make the resampled sound infinitely long.)
        if n == 0 || data.is_null() || fmt.sampleRate() < 1.0 {
            return Err(format!("{name} is empty."));
        }
        let mut mono = vec![0.0; n];
        for c in 0..channels {
            let samples = std::slice::from_raw_parts((*data.add(c)).as_ptr(), n);
            for (m, x) in mono.iter_mut().zip(samples) {
                *m += *x as f64 / channels as f64;
            }
        }
        Ok(resample(&mono, fmt.sampleRate(), rate))
    }
}

/// Linear convolution by FFT, double precision.
pub fn convolve(x: &[f64], h: &[f64]) -> Vec<f64> {
    if x.is_empty() || h.is_empty() {
        return vec![];
    }
    let out_n = x.len() + h.len() - 1;
    let n = out_n.next_power_of_two().max(2);
    let fft = RealFft::new(n);
    let half = n / 2;
    let forward = |v: &[f64]| {
        let mut padded = v.to_vec();
        padded.resize(n, 0.0);
        let (mut re, mut im) = (vec![0.0; half], vec![0.0; half]);
        fft.forward(&padded, &mut re, &mut im);
        (re, im)
    };
    let (mut xr, mut xi) = forward(x);
    let (hr, hi) = forward(h);
    // Packed bin 0: DC in the real part, Nyquist in the imaginary part.
    xr[0] *= hr[0];
    xi[0] *= hi[0];
    for k in 1..half {
        (xr[k], xi[k]) = (xr[k] * hr[k] - xi[k] * hi[k], xr[k] * hi[k] + xi[k] * hr[k]);
    }
    let mut out = vec![0.0; n];
    fft.inverse(&mut xr, &mut xi, &mut out);
    // Forward scales by 2 (each), inverse by n.
    let scale = 1.0 / (4.0 * n as f64);
    out.truncate(out_n);
    out.iter_mut().for_each(|v| *v *= scale);
    out
}
