//! `BRIRConvolver --bench [folder] [section]` — timings of the code whose speed matters, for comparing two builds.
//!
//! Each figure is the median of several runs, because a single run on a busy Mac can be off by a factor of two. Given a folder,
//! it also writes the numeric results there (raw little-endian f64), so that a change that makes something faster can
//! be shown not to have changed what it computes: `cmp` the files, or subtract them.
//!
//! It deliberately uses only the modules' long-standing entry points, so that this file can be dropped into an older
//! checkout to measure that one.

use crate::analysis::IrAnalysis;
use crate::brir::{Routing, Speaker, SpeakerPair};
use crate::convolver::{default_ceiling, Convolver};
use crate::selftest::synthetic_set;
use crate::{spectrum, wav};
use std::hint::black_box;
use std::path::Path;
use std::time::Instant;

const RATE: f64 = 48_000.0;
/// What there is to measure. Name one to run only that.
const SECTIONS: [&str; 6] = ["resampler", "convolver", "swaps", "analysis", "spectrum", "devices"];
/// Frames per simulated Core Audio callback.
const CALLBACK: usize = 512;

pub fn run(folder: &str, only: &str) -> bool {
    if !only.is_empty() && !SECTIONS.contains(&only) {
        println!("There is no {only:?}; the sections are {}", SECTIONS.join(", "));
        return false;
    }
    let folder = (!folder.is_empty()).then(|| Path::new(folder));
    let mut ok = true;
    let mut save = |name: &str, x: &[f64]| {
        if let Some(dir) = folder {
            let bytes: Vec<u8> = x.iter().flat_map(|v| v.to_le_bytes()).collect();
            if let Err(e) = std::fs::write(dir.join(name), bytes) {
                println!("Can't write {name}: {e}");
                ok = false;
            }
        }
    };
    for section in SECTIONS.into_iter().filter(|s| only.is_empty() || *s == only) {
        match section {
            "resampler" => resampler(&mut save),
            "convolver" => convolver(&mut save),
            "swaps" => swaps(),
            "analysis" => analysis(&mut save),
            "spectrum" => live_spectrum(&mut save),
            _ => device_lookup(),
        }
    }
    ok
}

/// The median time of `runs` calls, in seconds, and the last result.
fn time<R>(runs: usize, mut f: impl FnMut() -> R) -> (f64, R) {
    let mut result = None;
    let mut times: Vec<f64> = (0..runs)
        .map(|_| {
            let t0 = Instant::now();
            result = Some(black_box(f()));
            t0.elapsed().as_secs_f64()
        })
        .collect();
    times.sort_by(f64::total_cmp);
    (times[runs / 2], result.unwrap())
}

/// Repeatable noise in [−0.5, 0.5).
fn noise(n: usize) -> Vec<f64> {
    let mut s = 0x9E37_79B9_7F4A_7C15u64;
    (0..n)
        .map(|_| {
            s ^= s << 13;
            s ^= s >> 7;
            s ^= s << 17;
            (s >> 11) as f64 / (1u64 << 53) as f64 - 0.5
        })
        .collect()
}

fn resampler(save: &mut impl FnMut(&str, &[f64])) {
    // The last pair shares no useful common factor, so it exercises the path for arbitrary ratios.
    for (src, dst) in [(44_100.0, 48_000.0), (48_000.0, 44_100.0), (96_000.0, 48_000.0), (48_000.0, 192_000.0), (47_999.0, 44_101.0)] {
        let x = noise(src as usize);
        let (t, y) = time(3, || wav::resample(&x, src, dst));
        println!("[BENCH] resample 1 s, {src} → {dst} Hz: {:.2} ms", t * 1e3);
        save(&format!("resample-{src}-{dst}.f64"), &y);
    }
    let set = synthetic_set(&Speaker::DIRECTIONAL, 36_000);
    let (t, _) = time(3, || set.resampled(44_100.0));
    println!("[BENCH] resample a 7.1.4 BRIR (22 paths of 0.75 s) to 44100 Hz: {:.2} ms", t * 1e3);
}

fn convolver(save: &mut impl FnMut(&str, &[f64])) {
    let set = synthetic_set(&Speaker::DIRECTIONAL, 36_000);
    let (stereo, full) = (Routing::make(&set, &Routing::default_roles(2), 1.0), Routing::make(&set, &Routing::default_roles(12), 1.0));
    // Which input channels carry sound. A 12-channel surround device playing plain stereo is the everyday case.
    let cases: [(&str, &Routing, usize); 4] = [
        ("stereo device, stereo content", &stereo, 2),
        ("7.1.4 device, 7.1.4 content", &full, 12),
        ("7.1.4 device, stereo content", &full, 2),
        ("7.1.4 device, silence", &full, 0),
    ];
    for b in [128, 256] {
        for (name, routing, active) in cases {
            let ch = routing.input_channels;
            let callbacks = (4.0 * RATE) as usize / CALLBACK;
            let source = noise(CALLBACK * callbacks);
            // Interleaved, as Core Audio delivers it.
            let mut input = vec![0f32; CALLBACK * callbacks * ch];
            for (f, frame) in input.chunks_exact_mut(ch).enumerate() {
                for (c, v) in frame.iter_mut().enumerate().take(active) {
                    *v = source[(f + c * 977) % source.len()] as f32;
                }
            }
            let mut out = vec![0f32; CALLBACK * callbacks * 2];
            let mut slowest = f64::INFINITY;
            let (t, ()) = time(5, || {
                let conv = Convolver::new(routing, RATE, b, -6.0, false, default_ceiling());
                let mut worst = 0f64;
                for k in 0..callbacks {
                    let at = &input[k * CALLBACK * ch..];
                    let ptrs: Vec<_> = (0..ch).map(|c| at[c..].as_ptr()).collect();
                    let o = out[k * CALLBACK * 2..].as_mut_ptr();
                    let t0 = Instant::now();
                    // SAFETY: interleaved buffers with `CALLBACK` frames left in them.
                    unsafe { conv.process(&ptrs, &vec![ch; ch], [o, o.add(1)], 2, CALLBACK) };
                    worst = worst.max(t0.elapsed().as_secs_f64());
                }
                // The best run's worst callback: what the code needs, without other processes' interruptions.
                slowest = slowest.min(worst);
            });
            println!(
                "[BENCH] {name}, B={b}: {:.2}% of one core, slowest callback {:.0} µs of {:.0}",
                t / 4.0 * 100.0,
                slowest * 1e6,
                CALLBACK as f64 / RATE * 1e6
            );
            let y: Vec<f64> = out.iter().map(|v| *v as f64).collect();
            save(&format!("convolver-{}ch-{active}-{b}.f64", ch), &y);
        }
    }
}

/// Preparing a new BRIR for one speaker, as head tracking does several times a second.
fn swaps() {
    let set = synthetic_set(&[Speaker::FL, Speaker::FR], 36_000);
    let routing = Routing::make(&set, &Routing::default_roles(2), 1.0);
    let ir = &set.speakers[0];
    let (t, _) = time(201, || {
        let conv = Convolver::new(&routing, RATE, 256, 0.0, false, default_ceiling());
        let t0 = Instant::now();
        conv.swap_ir(0, &ir.left, &ir.right);
        t0.elapsed()
    });
    println!("[BENCH] build a stereo convolver and swap one BRIR: {:.0} µs", t * 1e6);
}

fn analysis(save: &mut impl FnMut(&str, &[f64])) {
    for seconds in [0.75, 5.0] {
        let set = synthetic_set(&[Speaker::FL, Speaker::FR], (seconds * RATE) as usize);
        let ir = set.pair(SpeakerPair::Front).unwrap();
        let (t, a) = time(5, || IrAnalysis::compute(&ir));
        println!("[BENCH] analyse a {seconds} s true-stereo BRIR: {:.1} ms", t * 1e3);
        let mut all: Vec<f64> = vec![a.rt60_mid.unwrap_or(0.0), a.edt.unwrap_or(0.0), a.drr, a.c50, a.ild_direct, a.itd_micros];
        all.extend(a.band_rt60.iter().map(|t| t.unwrap_or(0.0)));
        all.extend(a.edc_db.iter().chain(&a.env_db).flatten());
        for k in 0..6 {
            all.extend(a.curve(k, 1.0 / 6.0, 20.0, 20_000.0, 500));
        }
        save(&format!("analysis-{seconds}.f64"), &all);
        let spec: Vec<f64> = a.spec_db.iter().flatten().map(|v| *v as f64).collect();
        save(&format!("spectrogram-{seconds}.f64"), &spec);
    }
}

fn live_spectrum(save: &mut impl FnMut(&str, &[f64])) {
    let x: Vec<f32> = noise(16_384).iter().map(|v| *v as f32).collect();
    spectrum::TAP.set_enabled(true);
    // SAFETY: one contiguous buffer, read for both ears.
    let write = || unsafe { spectrum::TAP.write([x.as_ptr(), x.as_ptr()], 1, CALLBACK, RATE) };
    for _ in 0..32 {
        write();
    }
    let mut analyzer = spectrum::Analyzer::new();
    let mut levels = vec![];
    let (t, _) = time(2001, || {
        write();
        analyzer.bands(20.0, 20_000.0, &mut levels)
    });
    spectrum::TAP.set_enabled(false);
    println!("[BENCH] one live-spectrum frame: {:.1} µs", t * 1e6);
    save("live-spectrum.f64", &levels);
}

/// Finding a device by its UID, which the app does several times whenever something about the devices changes.
fn device_lookup() {
    let Some(uid) = crate::ca::default_output_device().and_then(crate::ca::device_uid) else { return };
    let (t, found) = time(101, || crate::ca::device_for_uid(&uid));
    println!("[BENCH] look up the output device by UID: {:.1} µs{}", t * 1e6, if found.is_some() { "" } else { " (not found)" });
    let (t, _) = time(101, || crate::ca::device_for_uid("no such device"));
    println!("[BENCH] look up a device that isn't there: {:.1} µs", t * 1e6);
}
