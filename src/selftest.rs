//! `BRIRConvolver --selftest [file.wav]` — verifies the DSP against a direct double-precision
//! time-domain convolution (stereo and 7.1 routing), checks the file-layout loaders, the adaptive preamp,
//! bit-exact bypass and A/B, and benchmarks realtime headroom.
//! Without a file it uses synthetic BRIRs, so no impulse response needs to ship with the repo.

use crate::analysis::{IrAnalysis, SHORT_NAMES};
use crate::brir::{Speaker::*, *};
use crate::convolver::{default_ceiling, Convolver};
use crate::head::{self, DirectionIndex, DirectionRounding, HeadCalibration, HeadPose, RawPose};
use crate::surround_test;
use crate::wav::WavFile;
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::sync::Arc;
use std::time::Instant;

struct Tests {
    ok: bool,
    rng: Rng,
}

/// xorshift64*
struct Rng(u64);
impl Rng {
    fn seeded() -> Self {
        use std::hash::{BuildHasher, Hasher};
        Rng(std::collections::hash_map::RandomState::new().build_hasher().finish() | 1)
    }
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 >> 12;
        self.0 ^= self.0 << 25;
        self.0 ^= self.0 >> 27;
        self.0.wrapping_mul(0x2545_F491_4F6C_DD1D)
    }
    /// Uniform in [−1, 1)
    fn unit(&mut self) -> f64 {
        (self.next() >> 11) as f64 / (1u64 << 52) as f64 - 1.0
    }
}

/// C's `%.<digits>e` (Rust writes the exponent without padding).
pub fn sci(v: f64, digits: usize) -> String {
    let s = format!("{v:.digits$e}");
    match s.split_once('e') {
        Some((m, e)) => {
            let e: i32 = e.parse().unwrap();
            format!("{m}e{}{:02}", if e < 0 { '-' } else { '+' }, e.abs())
        }
        None => s,
    }
}
fn db(x: f64) -> f64 {
    20.0 * x.log10()
}
fn roles(n: usize) -> Vec<InputRole> {
    Routing::default_roles(n)
}
fn detail(bad: &[String], sep: &str) -> String {
    if bad.is_empty() {
        String::new()
    } else {
        format!(": {}", bad.join(sep))
    }
}

pub fn run(wav_path: &str) -> bool {
    let set = if wav_path.is_empty() {
        let set = synthetic_set(&[FL, FR], 36000);
        println!(
            "Using synthetic true-stereo BRIR: 48000 Hz, {} frames (pass a WAV path to test a real one)",
            set.len()
        );
        set
    } else {
        let load = || {
            let wav = WavFile::open(Path::new(wav_path))?;
            println!(
                "Loaded {wav_path}: {} ch, {} Hz, {}-bit, {} frames",
                wav.channel_count(),
                wav.sample_rate as i64,
                wav.bits_per_sample,
                wav.frame_count()
            );
            let set =
                BrirSet::from_channels(wav.channels, wav.sample_rate, ChannelOrder::InputMajor, SpeakerOrder::Standard)?;
            println!("  layout: {}, speakers {}", set.format, set.speaker_list());
            Ok::<_, String>(set)
        };
        match load() {
            Ok(s) => s,
            Err(e) => {
                println!("FAIL: {e}");
                return false;
            }
        }
    };
    for s in &set.speakers {
        let e = |h: &[f64]| 10.0 * h.iter().map(|v| v * v).sum::<f64>().log10();
        println!("  {} energy: left ear {:.2} dB, right ear {:.2} dB", s.speaker.id(), e(&s.left), e(&s.right));
    }

    let mut t = Tests { ok: true, rng: Rng::seeded() };
    t.loaders();
    t.routing_rules();
    t.directional_folder();
    t.height_routing();
    t.head_tracking_math();
    t.live_spectrum();

    // ---------- Accuracy: stereo routing on the loaded/synthetic set, 7.1 routing on a synthetic set ----------
    let stereo = Routing::make(&set, &roles(2), 1.0);
    for b in [64, 256, 1024] {
        t.accuracy(&stereo, set.sample_rate, b, "stereo");
    }
    let surround_set = synthetic_set(&[FL, FR, FC, SL, SR, BL, BR], 9000);
    let surround = Routing::make(&surround_set, &roles(8), 10f64.powf(-3.0 / 20.0));
    println!("  7.1 routing: {}", surround.summary);
    for b in [64, 256] {
        t.accuracy(&surround, surround_set.sample_rate, b, "7.1");
    }

    t.adaptive_preamp(&stereo, set.sample_rate);
    t.bypass_and_ab(&stereo, set.sample_rate);
    t.multichannel_bypass(&surround, surround_set.sample_rate);
    t.surround_test_playback(&stereo, set.sample_rate);
    t.channel_activity(&surround, surround_set.sample_rate);
    t.solo(&surround, surround_set.sample_rate);
    t.ir_swap();
    t.surround_test_render();

    // ---------- Performance ----------
    t.benchmark(&stereo, set.sample_rate, "stereo");
    let full = synthetic_set(&[FL, FR, FC, SL, SR, BL, BR], set.len());
    t.benchmark(&Routing::make(&full, &roles(8), 1.0), full.sample_rate, "7.1");

    // ---------- Analysis ----------
    if let Some(ir) = set.pair(SpeakerPair::Front) {
        t.analysis(&ir);
    }
    println!("{}", if t.ok { "ALL TESTS PASSED" } else { "SOME TESTS FAILED" });
    t.ok
}

/// A convolver with the preamp disabled (ceiling at infinity, 0 dB).
fn plain(routing: &Routing, rate: f64, b: usize) -> Convolver {
    Convolver::new(routing, rate, b, 0.0, false, f64::INFINITY)
}

impl Tests {
    fn report(&mut self, pass: bool, msg: &str) {
        self.ok &= pass;
        println!("[{}] {msg}", if pass { "PASS" } else { "FAIL" });
    }

    /// Each channel holds its own index as a marker, so we can check exactly which channel lands where.
    fn loaders(&mut self) {
        let load = |n: usize, order, mapping| {
            BrirSet::from_channels((0..n).map(|i| vec![i as f64]).collect(), 48000.0, order, mapping)
        };
        use {ChannelOrder::*, SpeakerOrder::*};
        type Expect<'a> = &'a [(Speaker, usize, usize)];
        let cases: [(usize, ChannelOrder, SpeakerOrder, Expect, &str); 6] = [
            (4, InputMajor, Standard, &[(FL, 0, 1), (FR, 2, 3)], "true stereo LL LR RL RR"),
            (4, OutputMajor, Standard, &[(FL, 0, 2), (FR, 1, 3)], "true stereo LL RL LR RR"),
            (2, InputMajor, Standard, &[(FL, 0, 1), (FR, 1, 0)], "symmetric pair"),
            // HeSuVi: FL-L FL-R SL-L SL-R BL-L BL-R FC-L FR-R FR-L SR-R SR-L BR-R BR-L FC-R
            (
                14,
                InputMajor,
                Standard,
                &[(FL, 0, 1), (SL, 2, 3), (BL, 4, 5), (FC, 6, 13), (FR, 8, 7), (SR, 10, 9), (BR, 12, 11)],
                "HeSuVi 14-ch",
            ),
            (
                16,
                InputMajor,
                Standard,
                &[
                    (FL, 0, 1),
                    (FR, 2, 3),
                    (FC, 4, 5),
                    (LFE, 6, 7),
                    (SL, 8, 9),
                    (SR, 10, 11),
                    (BL, 12, 13),
                    (BR, 14, 15),
                ],
                "16-ch standard",
            ),
            (
                16,
                InputMajor,
                Cinema,
                &[
                    (FC, 0, 1),
                    (LFE, 2, 3),
                    (FL, 4, 5),
                    (FR, 6, 7),
                    (SL, 8, 9),
                    (SR, 10, 11),
                    (BL, 12, 13),
                    (BR, 14, 15),
                ],
                "16-ch cinema order",
            ),
        ];
        for (n, order, mapping, expect, name) in cases {
            let set = match load(n, order, mapping) {
                Ok(s) => s,
                Err(e) => {
                    self.report(false, &format!("loader threw: {e}"));
                    break;
                }
            };
            let mut bad = vec![];
            for &(s, l, r) in expect {
                match set.ir(s) {
                    None => bad.push(format!("{} missing", s.id())),
                    Some(ir) if *ir.left != [l as f64] || *ir.right != [r as f64] => {
                        bad.push(format!("{}=({},{}) expected ({l},{r})", s.id(), ir.left[0], ir.right[0]))
                    }
                    _ => {}
                }
            }
            if set.speakers.len() != expect.len() {
                bad.push(format!("{} speakers, expected {}", set.speakers.len(), expect.len()));
            }
            self.report(bad.is_empty(), &format!("loader {name}{}", detail(&bad, ", ")));
        }
        self.report(load(6, InputMajor, Standard).is_err(), "loader rejects a 6-channel file");
    }

    fn routing_rules(&mut self) {
        // LFE identical to FC (ASH copies it) folds into the FC source; stereo dry downmix is exact.
        let mut s16 = synthetic_set(&[FL, FR, FC, SL, SR, BL, BR], 64);
        let fc = s16.ir(FC).unwrap().clone();
        s16.speakers.push(SpeakerIr { speaker: LFE, ..fc });
        let r = Routing::make(&s16, &roles(8), 0.5);
        let fc_inputs = r.sources.iter().find(|s| s.speaker == FC).map(|s| s.inputs.clone()).unwrap_or_default();
        let folded =
            r.sources.len() == 7 && fc_inputs.len() == 2 && fc_inputs.contains(&Feed { channel: 3, gain: 0.5 });
        self.report(folded, &format!("LFE identical to FC is folded into the FC source: {}", r.summary));
        // Stereo BRIR with 7.1 input: everything lands on FL/FR.
        let st = synthetic_set(&[FL, FR], 64);
        let r2 = Routing::make(&st, &roles(8), 0.0);
        let speakers: Vec<_> = r2.sources.iter().map(|s| s.speaker).collect();
        self.report(
            speakers == [FL, FR] && r2.sources[0].inputs.len() == 4,
            &format!("7.1 input on a stereo BRIR folds onto FL/FR (LFE off): {}", r2.summary),
        );
    }

    /// Run `x` (one array per input channel) through a convolver in irregular callback sizes.
    fn run(&mut self, conv: &Convolver, x: &[Vec<f32>]) -> [Vec<f32>; 2] {
        let total = x[0].len();
        let (mut yl, mut yr) = (vec![0f32; total], vec![0f32; total]);
        let mut done = 0;
        while done < total {
            let end = total.min(done + 1 + (self.rng.next() % 700) as usize);
            let part: Vec<&[f32]> = x.iter().map(|c| &c[done..end]).collect();
            conv.process_planar(&part, &mut yl[done..end], &mut yr[done..end]);
            done = end;
        }
        [yl, yr]
    }

    fn noise(&mut self, channels: usize, count: usize, active: usize, amp: f32) -> Vec<Vec<f32>> {
        (0..channels)
            .map(|_| (0..count).map(|i| if i < active { self.rng.unit() as f32 * amp } else { 0.0 }).collect())
            .collect()
    }

    fn accuracy(&mut self, routing: &Routing, rate: f64, b: usize, label: &str) {
        let l = routing.sources.iter().map(|s| s.left.len().max(s.right.len())).max().unwrap_or(0);
        let excite = 4096;
        let total = excite + l + 2 * b;
        let x = self.noise(routing.input_channels, total, excite, 0.5);
        let y = self.run(&plain(routing, rate, b), &x);
        // Reference: y_o[n] = Σ_s Σ_k m_s[k] h_{s,o}[n-k], with m_s the weighted input mix, delayed by B.
        let mixes: Vec<Vec<f64>> = routing
            .sources
            .iter()
            .map(|s| {
                (0..excite).map(|k| s.inputs.iter().fold(0.0, |a, f| a + x[f.channel][k] as f64 * f.gain)).collect()
            })
            .collect();
        let (mut max_err, mut max_ref) = (0f64, 0f64);
        for n in (0..(total - b).min(excite + l - 1)).step_by(7) {
            for (o, y) in y.iter().enumerate() {
                let mut reference = 0.0;
                for (src, m) in routing.sources.iter().zip(&mixes) {
                    let h = if o == 0 { &src.left } else { &src.right };
                    for k in (n + 1).saturating_sub(h.len())..=n.min(excite - 1) {
                        reference += m[k] * h[n - k];
                    }
                }
                max_err = max_err.max((y[n + b] as f64 - reference).abs());
                max_ref = max_ref.max(reference.abs());
            }
        }
        let err_db = db(max_err / max_ref);
        self.report(
            err_db < -130.0,
            &format!(
                "accuracy {label} B={b:4} ({} sources): max error {} ({err_db:.1} dB re peak; Float32 output floor ≈ -144 dB)",
                routing.sources.len(),
                sci(max_err, 3)
            ),
        );
    }

    /// The preamp must never let a sample over the ceiling, and must settle on exactly the largest gain that
    /// keeps the loudest block under it (lowered only by what was needed).
    fn adaptive_preamp(&mut self, routing: &Routing, rate: f64) {
        let (b, total) = (256, 200_000);
        // Quiet start, then a loud section, then quiet again.
        let mut x = self.noise(routing.input_channels, total, total, 1.0);
        for c in &mut x {
            for (i, v) in c.iter_mut().enumerate() {
                if !(40_000..=120_000).contains(&i) {
                    *v *= 0.02;
                }
            }
        }
        let peak = |y: &[Vec<f32>; 2]| y.iter().flatten().fold(0f64, |m, v| m.max(v.abs() as f64));
        // Pre-gain wet output (ceiling disabled, 0 dB): its peak sets the minimum necessary reduction.
        let raw_peak = peak(&self.run(&plain(routing, rate, b), &x));
        let conv = Convolver::new(routing, rate, b, 0.0, false, default_ceiling());
        let y = self.run(&conv, &x);
        let pk = peak(&y);
        let limit = default_ceiling() * (1.0 + 1e-6);
        let over = y[0].iter().zip(&y[1]).filter(|(l, r)| l.abs() as f64 > limit || r.abs() as f64 > limit).count();
        self.report(
            over == 0 && pk <= 1.0,
            &format!(
                "adaptive preamp: output peak {:.4} dBFS, {over} samples over the −0.01 dBFS ceiling (raw peak {:+.2} dBFS)",
                db(pk),
                db(raw_peak)
            ),
        );
        let final_gain = conv.params.gain.get();
        let expected = (default_ceiling() / raw_peak).min(1.0);
        self.report(
            (final_gain - expected).abs() / expected < 1e-4,
            &format!(
                "adaptive preamp settles at the minimum reduction: {:.4} dB (expected {:.4} dB), lowered {}×",
                db(final_gain),
                db(expected),
                conv.params.reductions.get() as i64
            ),
        );
        // Reset: back to 0 dB while the input is quiet.
        conv.request_gain_reset();
        let quiet = self.noise(routing.input_channels, 20_000, 20_000, 0.001);
        self.run(&conv, &quiet);
        self.report(
            conv.params.gain.get() == 1.0,
            &format!("reset raises the preamp to 0 dB on quiet input (now {:.4} dB)", conv.gain_db()),
        );
    }

    fn bypass_and_ab(&mut self, routing: &Routing, rate: f64) {
        let (b, gain_db) = (256, -7.3);
        // Bypass is bit-exact for stereo input.
        {
            let total = 50_000;
            let conv = Convolver::new(routing, rate, b, gain_db, true, default_ceiling());
            let x = self.noise(2, total, total, 1.0);
            let y = self.run(&conv, &x);
            let mismatches = (0..total - b)
                .filter(|&i| (0..2).any(|c| y[c][i + b].to_bits() != x[c][i].to_bits()))
                .count();
            self.report(
                mismatches == 0,
                &format!("bypass bit-exact: {mismatches} mismatching frames of {}", total - b),
            );
        }
        // A/B hold = dry × preamp, exactly (preamp adaptation disabled so the gain stays put).
        {
            let total = 60_000;
            let conv = Convolver::new(routing, rate, b, gain_db, false, f64::INFINITY);
            conv.set_ab_hold(true);
            let g = 10f64.powf(gain_db / 20.0);
            let x = self.noise(2, total, total, 1.0);
            let y = self.run(&conv, &x);
            let settle = 20_000; // crossfade + gain smoothing fully settled
            let mismatches = (settle..total - b)
                .filter(|&i| (0..2).any(|c| y[c][i + b] != (x[c][i] as f64 * g) as f32))
                .count();
            self.report(
                mismatches == 0,
                &format!(
                    "A/B hold = dry × preamp ({gain_db} dB): {mismatches} mismatching frames of {}",
                    total - b - settle
                ),
            );
        }
    }

    /// Bypass with 7.1 input is the ITU-style stereo downmix (LFE omitted).
    fn multichannel_bypass(&mut self, routing: &Routing, rate: f64) {
        let (b, total) = (128, 20_000);
        let conv = Convolver::new(routing, rate, b, 0.0, true, default_ceiling());
        let x = self.noise(8, total, total, 0.3);
        let [yl, _] = self.run(&conv, &x);
        let h = 0.5f64.sqrt();
        let max_err = (0..total - b)
            .map(|i| {
                let s = |c: usize| x[c][i] as f64;
                (yl[i + b] as f64 - (s(0) + s(2) * h + s(4) * h + s(6) * h)).abs()
            })
            .fold(0.0, f64::max);
        self.report(max_err < 1e-6, &format!("7.1 bypass = stereo downmix: max error {}", sci(max_err, 2)));
    }

    fn benchmark(&mut self, routing: &Routing, rate: f64, label: &str) {
        let channels = routing.input_channels;
        for b in [64, 128, 256, 512] {
            let conv = Convolver::new(routing, rate, b, -6.0, false, default_ceiling());
            let cb = 512;
            let iters = (10.0 * rate) as usize / cb;
            let input: Vec<f32> = (0..cb * channels).map(|_| self.rng.unit() as f32 * 0.5).collect();
            let mut out = vec![0f32; cb * 2];
            let ptrs: Vec<_> = (0..channels).map(|c| input[c..].as_ptr()).collect();
            let strides = vec![channels; channels];
            let t0 = Instant::now();
            for _ in 0..iters {
                let o = out.as_mut_ptr();
                // SAFETY: interleaved buffers of `cb` frames.
                unsafe { conv.process(&ptrs, &strides, [o, o.add(1)], 2, cb) };
            }
            let dt = t0.elapsed().as_secs_f64();
            let audio = (iters * cb) as f64 / rate;
            println!(
                "[INFO] {label} ({} sources) B={b:4} ({:3} partitions, +{:.1} ms): {:.0}x realtime → {:.2}% of one core",
                conv.source_count,
                conv.partitions,
                b as f64 / rate * 1000.0,
                audio / dt,
                dt / audio * 100.0
            );
        }
    }

    fn analysis(&mut self, ir: &TrueStereoIr) {
        let t0 = Instant::now();
        let a = IrAnalysis::compute(ir);
        println!("[INFO] analysis computed in {:.0} ms", t0.elapsed().as_secs_f64() * 1e3);
        let ms = |t: Option<f64>| t.map_or("—".to_string(), |t| format!("{:.0}", t * 1000.0));
        println!(
            "  RT60 mid {} ms, EDT {} ms, DRR {:+.1} dB, C50 {:+.1} dB, ILD {:.1} dB, ITD {:.0} µs",
            ms(a.rt60_mid),
            ms(a.edt),
            a.drr,
            a.c50,
            a.ild_direct,
            a.itd_micros
        );
        let bands = a
            .band_centers
            .iter()
            .zip(a.band_rt60.iter().zip(&a.band_method))
            .map(|(c, (t, m))| format!("{}Hz={}({m})", *c as i64, ms(*t)));
        println!("  bands: {}", join(bands, " "));
        for (k, name) in SHORT_NAMES.iter().enumerate() {
            let c = a.curve(k, 1.0 / 3.0, 20.0, 20000.0, 11);
            println!("  {name} 1/3-oct dB @20Hz..20kHz: {}", join(c.iter().map(|v| format!("{v:+.1}")), " "));
        }
        // Cross-check: unsmoothed response at 1 kHz vs a direct DFT of the path
        let f = 1000.0;
        let (mut re, mut im) = (0.0, 0.0);
        for (i, v) in ir.paths[0].iter().enumerate() {
            let w = -2.0 * std::f64::consts::PI * f * i as f64 / ir.sample_rate;
            re += v * w.cos();
            im += v * w.sin();
        }
        let direct = 10.0 * (re * re + im * im).log10();
        let from_curve = a.curve(0, 0.0, 999.999, 1000.001, 3)[1];
        self.report(
            (direct - from_curve).abs() < 0.5,
            &format!("response cross-check @1 kHz: DFT {direct:.3} dB vs analysis {from_curve:.3} dB"),
        );
        println!("  spectrogram: {}×{}, images {}", a.spec_frames, a.spec_rows, a.spec_db.len());
    }

    // MARK: Directional folders, heights, surround test

    fn directional_folder(&mut self) {
        let parse = DirectionalFolder::parse;
        self.report(
            parse("BRIR_E-15_A30.wav") == Some(Direction::new(-15, 30))
                && parse("BRIR_E0_A-180.wav") == Some(Direction::new(0, -180))
                && parse("BRIR_True_Stereo.wav").is_none()
                && parse("notes.txt").is_none(),
            "directional file names parse (and others are ignored)",
        );
        let dir = std::env::temp_dir().join(format!("brir-selftest-{:016x}", self.rng.next()));
        if let Err(e) = self.directional_folder_in(&dir) {
            self.report(false, &format!("directional folder test threw: {e}"));
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    fn directional_folder_in(&mut self, dir: &Path) -> Result<(), String> {
        let io = |e: std::io::Error| e.to_string();
        let ear = [-135, -90, -30, 0, 30, 90, 135].map(|a| Direction::new(0, a));
        let tops = [-45, 45, -135, 135].map(|a| Direction::new(45, a));
        let decoy = Direction::new(15, -30);
        let file = |d: Direction| dir.join(format!("BRIR_E{}_A{}.wav", d.elevation, d.azimuth));
        std::fs::create_dir_all(dir).map_err(io)?;
        let mut code = BTreeMap::new();
        for (i, d) in ear.into_iter().chain(tops).chain([decoy]).enumerate() {
            let v = (i + 1) as f64 / 100.0;
            code.insert(d, v);
            let wav = float_wav(&[&[v, 0.0, 0.0], &[v + 0.005, 0.0, 0.0]], 48000);
            std::fs::write(file(d), wav).map_err(io)?;
        }
        std::fs::write(dir.join("readme.txt"), "x").map_err(io)?;
        let set = BrirSet::from_folder(&DirectionalFolder::open(dir)?, &BTreeMap::new())?;
        let uses = |set: &BrirSet, s: Speaker, d: Direction| {
            set.ir(s).is_some_and(|ir| {
                (ir.left[0] - code[&d]).abs() < 1e-6 && (ir.right[0] - code[&d] - 0.005).abs() < 1e-6
            })
        };
        let expect = [(FL, 0, -30), (FR, 0, 30), (FC, 0, 0), (SL, 0, -90), (BR, 0, 135), (TFL, 45, -45), (TBR, 45, 135)];
        self.report(
            set.speakers.len() == 11 && expect.iter().all(|&(s, e, a)| uses(&set, s, Direction::new(e, a))),
            &format!("directional folder: 11 speakers at their default directions ({})", set.chosen.join(", ")),
        );
        let positions = BTreeMap::from([(FL, Direction::new(10, -35)), (TFL, Direction::new(30, -60))]);
        let moved = BrirSet::from_folder(&DirectionalFolder::open(dir)?, &positions)?;
        self.report(
            uses(&moved, FL, decoy) && uses(&moved, TFL, tops[0]),
            "directional folder: moved speakers snap to the nearest exported direction",
        );
        // Without anything ≥ 20° up, the heights are left out (they fold down at playback).
        for d in tops {
            std::fs::remove_file(file(d)).map_err(io)?;
        }
        let flat = BrirSet::from_folder(&DirectionalFolder::open(dir)?, &BTreeMap::new())?;
        self.report(
            flat.speakers.len() == 7 && !flat.speakers.iter().any(|s| s.speaker.is_height()),
            "directional folder without elevated directions: 7 ear-level speakers",
        );
        Ok(())
    }

    fn height_routing(&mut self) {
        let r7 = Routing::make(&synthetic_set(&[FL, FR, FC, SL, SR, BL, BR], 64), &roles(12), 1.0);
        let fed = |s: Speaker, channel: usize| {
            r7.sources.iter().any(|x| {
                x.speaker == s && x.inputs.iter().any(|f| f.channel == channel && (f.gain - MINUS_3DB).abs() < 1e-12)
            })
        };
        self.report(
            r7.sources.len() == 7 && fed(FL, 8) && fed(BL, 10),
            "7.1.4 input on a 7.1 BRIR: heights fold onto the speakers below at −3 dB",
        );
        let r11 = Routing::make(&synthetic_set(&Speaker::DIRECTIONAL, 64), &roles(12), 1.0);
        let tbr = r11.sources.iter().find(|s| s.speaker == TBR).and_then(|s| s.inputs.first());
        self.report(
            r11.sources.len() == 11 && tbr.is_some_and(|f| f.channel == 11),
            &format!("7.1.4 input on a 7.1.4 BRIR: 11 virtual speakers ({})", r11.summary),
        );
    }

    /// The test clip must come out exactly (added to silence, since live input is muted), delayed one block.
    fn surround_test_playback(&mut self, routing: &Routing, rate: f64) {
        let (b, len) = (128, 1000);
        let conv = plain(routing, rate, b);
        let cl: Vec<f64> = (0..len).map(|i| (i as f64 * 0.01).sin() * 0.3).collect();
        let cr: Vec<f64> = (0..len).map(|i| (i as f64 * 0.013).cos() * 0.2).collect();
        let started = conv.start_test(cl.clone(), cr.clone());
        let x = self.noise(2, len + 4 * b, len + 4 * b, 0.5);
        let [yl, yr] = self.run(&conv, &x);
        let mismatches = (0..len).filter(|&k| yl[b + k] != cl[k] as f32 || yr[b + k] != cr[k] as f32).count();
        self.report(
            started && mismatches == 0 && conv.test_finished() && conv.test_position() == len,
            &format!("surround test clip plays exactly, with live input muted: {mismatches} mismatches of {len}"),
        );
    }

    /// Per-channel input peaks, and the format names shown in Status.
    fn channel_activity(&mut self, routing: &Routing, rate: f64) {
        let conv = plain(routing, rate, 128);
        let mut x = vec![vec![0f32; 4000]; 8]; // FC and SR only
        x[2].iter_mut().enumerate().for_each(|(i, v)| *v = 0.25 * (i as f64 * 0.05).sin() as f32);
        x[5].fill(-0.5);
        self.run(&conv, &x);
        let peaks: Vec<f64> = conv.input_peaks.iter().map(|p| p.get()).collect();
        self.report(
            (peaks[2] - 0.25).abs() < 1e-3 && peaks[5] == 0.5 && [0, 1, 3, 4, 6, 7].iter().all(|&c| peaks[c] == 0.0),
            &format!("per-channel input peaks: {}", join(peaks.iter().map(|p| format!("{p:.2}")), " ")),
        );
        let name = |s: &[Speaker]| format_name(&BTreeSet::from_iter(s.iter().copied()), 0);
        let names =
            [name(&[FL, FR]), name(&[FL, FR, FC, LFE, SL, SR]), name(&Speaker::ALL), name(&[FL, FR, FC, SL, SR])];
        self.report(names == ["stereo", "5.1", "7.1.4", "5.0"], &format!("format names: {}", names.join(", ")));
    }

    /// Soloing a channel must sound exactly like feeding only that channel (once the ramp and the
    /// previous audio's reverb tail have passed), and the meters must still see every channel.
    fn solo(&mut self, routing: &Routing, rate: f64) {
        let (total, settle, ch) = (40_000, 20_000, 4);
        let x = self.noise(8, total, total, 0.3);
        let a = plain(routing, rate, 128);
        a.set_solo(Some(ch));
        let ya = self.run(&a, &x);
        let mut only = vec![vec![0f32; total]; 8];
        only[ch] = x[ch].clone();
        let yb = self.run(&plain(routing, rate, 128), &only);
        let max_err = (0..2)
            .flat_map(|o| ya[o][settle..].iter().zip(&yb[o][settle..]))
            .fold(0f32, |m, (a, b)| m.max((a - b).abs()));
        let meters_see_all = a.input_peaks.iter().all(|p| p.get() > 0.2);
        self.report(
            max_err < 1e-6 && meters_see_all,
            &format!(
                "solo channel {} = that channel alone (max difference {}); meters still see all 8",
                ch + 1,
                sci(max_err as f64, 1)
            ),
        );
    }

    /// Calibration mapping, head rotation, and nearest-direction choice with hysteresis.
    /// The live spectrum reads a sine at its level and frequency, and forgets an impulse within one window.
    fn live_spectrum(&mut self) {
        use crate::spectrum::{Analyzer, FLOOR_DB, TAP};
        let rate = 48000.0;
        let play = |x: &[f32]| unsafe { TAP.write([x.as_ptr(); 2], 1, x.len(), rate) };
        let mut analyzer = Analyzer::new();
        let mut levels = vec![];
        TAP.set_enabled(true);
        let sine: Vec<f32> = (0..8192).map(|i| (std::f64::consts::TAU * 1000.0 * i as f64 / rate).sin() as f32).collect();
        play(&sine);
        let fresh = analyzer.bands(20.0, 20000.0, &mut levels);
        let (band, level) = levels.iter().copied().enumerate().fold((0, f64::MIN), |a, b| if b.1 > a.1 { b } else { a });
        let centre = 20.0 * 1000f64.powf((band as f64 + 0.5) / levels.len().max(1) as f64);
        let far = levels.iter().enumerate().filter(|(i, _)| i.abs_diff(band) > 12).map(|(_, v)| *v).fold(f64::MIN, f64::max);
        self.report(
            fresh && (centre / 1000.0).log2().abs() < 0.1 && (-3.5..0.5).contains(&level) && far < -80.0,
            &format!("live spectrum: 0 dBFS 1 kHz sine reads {level:.1} dBFS at {centre:.0} Hz ({far:.0} dBFS an octave away)"),
        );
        let stale = !analyzer.bands(20.0, 20000.0, &mut levels);
        let mut click = vec![0.0f32; 4096 + 64];
        click[0] = 1.0;
        play(&click);
        analyzer.bands(20.0, 20000.0, &mut levels);
        let after = levels.iter().copied().fold(f64::MIN, f64::max);
        TAP.set_enabled(false);
        self.report(
            stale && after <= FLOOR_DB,
            &format!("live spectrum: nothing new without new audio; an impulse is gone 85 ms later ({after:.0} dBFS)"),
        );
    }

    fn head_tracking_math(&mut self) {
        let near = |a: f64, b: f64| (a - b).abs() < 1e-9;
        // Vision's conventions (yaw positive counterclockwise = turning left, pitch positive = nodding down),
        // relative to a forward reading that isn't zero.
        let raw = |yaw, pitch| RawPose { yaw, pitch, x: 0.5, y: 0.4 };
        let cal = HeadCalibration { camera_id: String::new(), forward: raw(2.0, -3.0), degrees_per_width: 50.0 };
        let f = cal.pose(raw(2.0, -3.0), false, false);
        let left = cal.pose(raw(32.0, -3.0), false, false);
        let down = cal.pose(raw(2.0, 17.0), false, false);
        let flipped = cal.pose(raw(32.0, 17.0), true, true);
        self.report(
            near(f.yaw, 0.0)
                && near(f.pitch, 0.0)
                && near(left.yaw, -30.0)
                && near(left.pitch, 0.0)
                && near(down.pitch, -20.0)
                && near(flipped.yaw, 30.0)
                && near(flipped.pitch, 20.0),
            "head pose: offsets from straight ahead, in ASH's signs (and reversible per axis)",
        );

        // (speaker, head yaw, head pitch) → (elevation, azimuth)
        let rotations = [
            ((0, -90), (-90.0, 0.0), (0.0, 0.0)), // head 90° left: side left is straight ahead
            ((0, -30), (-90.0, 0.0), (0.0, 60.0)), // … and front left is 60° to the right
            ((0, 30), (45.0, 0.0), (0.0, -15.0)),
            ((45, 0), (0.0, 45.0), (0.0, 0.0)), // looking up 45°: a 45° high speaker is ahead
            ((0, 0), (0.0, 45.0), (-45.0, 0.0)), // … and the centre is 45° below
        ];
        let rot_ok = rotations.iter().all(|&((e, a), (yaw, pitch), expect)| {
            let r = head::relative(Direction::new(e, a), HeadPose { yaw, pitch });
            (r.0 - expect.0).abs() < 1e-6 && (r.1 - expect.1).abs() < 1e-6
        });
        self.report(rot_ok, "head rotation: speakers stay fixed in the room (yaw, then pitch)");

        let d = Direction::new;
        let idx = DirectionIndex::new((-180..180).step_by(15).map(|a| d(0, a)).chain([d(30, 0)]));
        // (elevation, azimuth, current, hysteresis, expected). Cases sit well clear of the 2° margin itself,
        // where rounding in acos decides either way.
        let cases = [
            (0.0, 7.0, None, 2.0, d(0, 0), "7° → A0"),
            (0.0, 8.0, Some(d(0, 0)), 2.0, d(0, 0), "8° from A0: 7° vs 8°, stays"),
            (0.0, 9.5, Some(d(0, 0)), 2.0, d(0, 15), "9.5° from A0: 5.5° vs 9.5°, moves"),
            (0.0, 8.0, None, 2.0, d(0, 15), "8° with no current → A15"),
            (0.0, 179.0, None, 0.0, d(0, -180), "179° wraps to A-180"),
            (25.0, 2.0, Some(d(0, 0)), 2.0, d(30, 0), "E25 A2 → E30 A0"),
        ];
        let wrong: Vec<String> = cases
            .iter()
            .filter_map(|&(e, a, cur, hyst, expect, name)| {
                let got = idx.nearest(e, a, cur, hyst);
                (got != expect).then(|| format!("{name} (got {})", got.label()))
            })
            .collect();
        self.report(
            wrong.is_empty(),
            &format!(
                "nearest exported direction, with hysteresis at boundaries and wrap-around at ±180°{}",
                detail(&wrong, "; ")
            ),
        );

        // Rounding towards / away from front on a 5° grid at E0° and E30°.
        let fine = DirectionIndex::new((-180..180).step_by(5).flat_map(|a| [d(0, a), d(30, a)]));
        use DirectionRounding::{AwayFromFront as Away, Nearest, TowardFront as Toward};
        let rounding = [
            (Toward, 0.0, 4.99, None, d(0, 0), "towards: 4.99° → A0"),
            (Toward, 0.0, 5.0, None, d(0, 5), "towards: 5° → A5"),
            (Toward, 0.0, 9.99, None, d(0, 5), "towards: 9.99° → A5"),
            (Toward, 0.0, -4.99, None, d(0, 0), "towards: −4.99° → A0"),
            (Toward, 0.0, -7.0, None, d(0, -5), "towards: −7° → A−5"),
            (Toward, 0.0, 179.0, None, d(0, 175), "towards: 179° → A175 (not behind)"),
            (Toward, 20.0, 7.0, None, d(0, 5), "towards: E20 A7 → E0 A5"),
            (Toward, 0.0, -29.9, Some(d(0, -30)), d(0, -30), "towards + hysteresis: −29.9° stays on A−30"),
            (Toward, 0.0, -27.5, Some(d(0, -30)), d(0, -25), "towards + hysteresis: −27.5° moves to A−25"),
            (Away, 0.0, 0.0, None, d(0, 0), "away: 0° → A0"),
            (Away, 0.0, 0.1, None, d(0, 5), "away: 0.1° → A5"),
            (Away, 0.0, 5.0, None, d(0, 5), "away: 5° → A5"),
            (Away, 0.0, 5.01, None, d(0, 10), "away: 5.01° → A10"),
            (Away, 0.0, -0.1, None, d(0, -5), "away: −0.1° → A−5"),
            (Away, 0.0, 177.0, None, d(0, -180), "away: 177° → behind (A−180)"),
            (Away, 20.0, 7.0, None, d(30, 10), "away: E20 A7 → E30 A10"),
            (Nearest, 0.0, 3.0, None, d(0, 5), "nearest: 3° → A5"),
        ];
        let wrong: Vec<String> = rounding
            .iter()
            .filter_map(|&(mode, e, a, cur, expect, name)| {
                let got = fine.choose(e, a, mode, cur, if cur.is_some() { 2.0 } else { 0.0 });
                (got != expect).then(|| format!("{name} (got {})", got.label()))
            })
            .collect();
        self.report(
            wrong.is_empty(),
            &format!(
                "direction rounding towards and away from front (azimuth and elevation, with hysteresis){}",
                detail(&wrong, "; ")
            ),
        );
    }

    /// Swapping BRIRs live (head tracking): during the crossfade every sample lies between the old and new
    /// outputs, and afterwards the output is exactly the input convolved with the new BRIRs.
    fn ir_swap(&mut self) {
        let (b, rate, half) = (128, 48000.0, 30_000);
        let total = 2 * half;
        let set = synthetic_set(&[FL, FR, BL, BR], 3000);
        let routing = Routing::make(&set, &roles(2), 1.0); // sources FL, FR
        let conv = plain(&routing, rate, b);
        let x = self.noise(2, total, total, 0.3);
        let part = |r: std::ops::Range<usize>| -> Vec<Vec<f32>> { x.iter().map(|c| c[r.clone()].to_vec()).collect() };
        let mut y = self.run(&conv, &part(0..half));
        let new_ir = [set.ir(BL).unwrap(), set.ir(BR).unwrap()];
        let first = conv.swap_ir(0, &new_ir[0].left, &new_ir[0].right);
        let again = conv.swap_ir(0, &new_ir[0].left, &new_ir[0].right); // still pending: refused
        let second = conv.swap_ir(1, &new_ir[1].left, &new_ir[1].right);
        for (y, rest) in y.iter_mut().zip(self.run(&conv, &part(half..total))) {
            y.extend(rest);
        }

        // Direct references, delayed by B: y[n + B] = Σ_s Σ_k x_s[k] h_s[n − k].
        let reference = |n: usize, o: usize, new: bool| {
            let mut acc = 0.0;
            for (src, ir) in routing.sources.iter().zip(new_ir) {
                let h = match (new, o) {
                    (true, 0) => &ir.left,
                    (true, _) => &ir.right,
                    (false, 0) => &src.left,
                    (false, _) => &src.right,
                };
                let ch = &x[src.inputs[0].channel];
                for k in (n + 1).saturating_sub(h.len())..=n {
                    acc += ch[k] as f64 * h[n - k];
                }
            }
            acc
        };
        // The swap is picked up at the first block boundary after `half`, then fades for `fade_blocks` blocks.
        let pickup = half.div_ceil(b) * b;
        let fade_end = pickup + conv.fade_blocks * b;
        let (mut max_err, mut max_ref, mut outside) = (0f64, 0f64, 0f64);
        for n in (pickup - 4 * b..total - b).step_by(5) {
            for (o, y) in y.iter().enumerate() {
                let got = y[n + b] as f64;
                let (old, new) = (reference(n, o, false), reference(n, o, true));
                max_ref = max_ref.max(old.abs()).max(new.abs());
                if n + b < pickup {
                    max_err = max_err.max((got - old).abs());
                } else if n + b >= fade_end {
                    max_err = max_err.max((got - new).abs());
                } else {
                    outside = outside.max(old.min(new) - got).max(got - old.max(new));
                }
            }
        }
        let err_db = db(max_err.max(1e-300) / max_ref);
        self.report(
            first && !again && second && !conv.swaps_pending() && err_db < -130.0 && outside < 1e-6,
            &format!(
                "live BRIR swap: exact before and after the {}-block crossfade (max error {err_db:.1} dB re peak); \
                 the fade stays between the old and new outputs (overshoot {})",
                conv.fade_blocks,
                sci(outside, 1)
            ),
        );
    }

    fn surround_test_render(&mut self) {
        let x: Vec<f64> = (0..300).map(|_| self.rng.unit()).collect();
        let h: Vec<f64> = (0..200).map(|_| self.rng.unit()).collect();
        let y = surround_test::convolve(&x, &h);
        let err = y
            .iter()
            .enumerate()
            .map(|(n, y)| {
                let lo = (n + 1).saturating_sub(h.len());
                let direct: f64 = (lo..=n.min(x.len() - 1)).map(|k| x[k] * h[n - k]).sum();
                (direct - y).abs()
            })
            .fold(0.0, f64::max);
        self.report(
            y.len() == 499 && err < 1e-10,
            &format!("offline FFT convolution matches direct: max error {}", sci(err, 1)),
        );
        let plan = surround_test::render(&x[..200], &synthetic_set(&Speaker::DIRECTIONAL, 4800));
        let pk = plan.left.iter().chain(&plan.right).fold(0f64, |m, v| m.max(v.abs()));
        self.report(
            plan.segments.iter().map(|s| s.0).eq(surround_test::ORDER) && (pk - surround_test::PEAK).abs() < 1e-12,
            &format!("surround test plan: {} speakers in order, peak −6 dBFS", plan.segments.len()),
        );
        let path = surround_test::path_for("Funk");
        if path.exists() {
            let n = surround_test::load_mono(&path, 48000.0).map_or(0, |c| c.len());
            self.report(n > 1000, &format!("stock sound Funk.aiff decodes ({n} frames at 48 kHz)"));
        }
    }
}

/// An IEEE-float 32-bit WAV file.
fn float_wav(channels: &[&[f64]], rate: u32) -> Vec<u8> {
    let (nch, n) = (channels.len() as u32, channels[0].len());
    let bytes = n as u32 * nch * 4;
    let mut d = Vec::new();
    d.extend(b"RIFF");
    d.extend((36 + bytes).to_le_bytes());
    d.extend(b"WAVEfmt ");
    d.extend(16u32.to_le_bytes());
    d.extend(3u16.to_le_bytes());
    d.extend((nch as u16).to_le_bytes());
    d.extend(rate.to_le_bytes());
    d.extend((rate * nch * 4).to_le_bytes());
    d.extend((nch as u16 * 4).to_le_bytes());
    d.extend(32u16.to_le_bytes());
    d.extend(b"data");
    d.extend(bytes.to_le_bytes());
    for i in 0..n {
        for c in channels {
            d.extend((c[i] as f32).to_le_bytes());
        }
    }
    d
}

/// Deterministic stand-in BRIRs: per speaker, a direct impulse at each ear (opposite ear ~0.27 ms later and
/// ~9 dB lower; centre/back speakers get their own delays), followed by exponentially decaying noise
/// (RT60 ≈ 300 ms) at 48 kHz.
pub fn synthetic_set(speakers: &[Speaker], n: usize) -> BrirSet {
    let sr = 48000.0;
    let mut rng = Rng(0x9E37_79B9_7F4A_7C15);
    let decay = 1000f64.ln() / (0.3 * sr); // −60 dB in 300 ms
    let mut path = |onset: usize, amp: f64| -> Ir {
        let mut h = vec![0.0; n];
        if onset < n {
            h[onset] = amp;
            for i in onset + 96..n {
                h[i] = 0.04 * rng.unit() * (-decay * (i - onset) as f64).exp();
            }
        }
        Arc::new(h)
    };
    let irs = speakers
        .iter()
        .enumerate()
        .map(|(i, &speaker)| {
            let base = 48 + 3 * i;
            let (l, r) = if speaker.is_left() {
                ((base, 0.5), (base + 13, 0.18))
            } else if speaker.is_right() {
                ((base + 13, 0.18), (base, 0.5))
            } else {
                ((base, 0.4), (base + 1, 0.39))
            };
            SpeakerIr { speaker, left: path(l.0, l.1), right: path(r.0, r.1) }
        })
        .collect();
    BrirSet::new(irs, sr, "synthetic")
}
