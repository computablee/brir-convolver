//! Uniformly-partitioned overlap-save convolver: any number of mono sources (each a weighted sum of input
//! channels) convolved with their left-/right-ear BRIRs and summed to two outputs. Double precision throughout.
//!
//! Also handles the dry path (latency-matched; bit-exact for stereo input), the adaptive preamp, bypass
//! crossfade and metering. The render path performs no allocation, locking or Objective-C messaging.
//!
//! **Adaptive preamp.** Each partition's wet output is computed one block before it is played, so the
//! convolver knows the block's peak in advance. If the current gain would push that peak above `ceiling`,
//! the gain is lowered to exactly `ceiling / peak`, ramping down over the samples that precede the first one
//! that would clip. The gain never rises again on its own (only `request_gain_reset()` raises it). The result:
//! no sample ever exceeds the ceiling, and the gain is the highest value that has kept the audio played so far
//! below it.
//!
//! **BRIR swaps (head tracking).** Each source has two filter slots. `swap_ir` writes a new BRIR into the slot
//! that isn't playing, off the audio thread; the audio thread then crossfades from the old filter to the new
//! one over about `FADE_SECONDS`, applied to the same input history, so the change is click-free. Once the
//! fade completes the output is exactly the input convolved with the new BRIR. The two threads hand each slot
//! over through one atomic per source, so the audio thread never waits.
//!
//! **Spectrum layout.** Spectra are stored by groups of four bins, with a group's partitions next to each
//! other: multiplying the delay line with the filters then reads memory in order, keeps its running sums in
//! registers, and does both ears in one pass.
//!
//! **Silent sources.** A source whose input has been digital silence for as long as its filter is adds exactly
//! nothing, so it is left out: no transform, no multiplication. That is the everyday case for a surround device playing
//! stereo, where nine of eleven speakers have nothing to do. It lowers the average load, not the worst case, which is
//! still every speaker playing at once.

use crate::brir::{Feed, Routing, Speaker};
use crate::vdsp::RealFft;
use std::cell::UnsafeCell;
use std::sync::atomic::{AtomicU64, AtomicU8, AtomicUsize, Ordering::*};

/// −0.01 dBFS
pub fn default_ceiling() -> f64 {
    10f64.powf(-0.01 / 20.0)
}
pub const FADE_SECONDS: f64 = 0.02;

/// A plain f64 shared between the UI and the audio thread.
#[derive(Default)]
pub struct Shared(AtomicU64);
impl Shared {
    fn new(v: f64) -> Self {
        Shared(AtomicU64::new(v.to_bits()))
    }
    #[inline]
    pub fn get(&self) -> f64 {
        f64::from_bits(self.0.load(Relaxed))
    }
    #[inline]
    pub fn set(&self, v: f64) {
        self.0.store(v.to_bits(), Relaxed)
    }
    /// Read and reset to 0 (meters).
    pub fn take(&self) -> f64 {
        f64::from_bits(self.0.swap(0, Relaxed))
    }
}

/// Shared parameters and meters (written by the UI or the audio thread).
#[derive(Default)]
pub struct Params {
    /// Current preamp (linear). Written by the audio thread; read by the UI.
    pub gain: Shared,
    mix_target: Shared,
    /// UI → audio: non-zero asks the audio thread to raise the preamp back to 0 dB.
    reset_gain: Shared,
    pub peak_in: [Shared; 2],
    pub peak_out: [Shared; 2],
    pub clips: Shared,
    /// A/B hold: crossfade to the dry signal *with the preamp applied*, for level-matched comparison.
    ab_hold: Shared,
    /// Number of times the preamp has been lowered.
    pub reductions: Shared,
    /// Frames of the surround-test clip played so far.
    test_pos: Shared,
    /// Input samples that were NaN or infinite (replaced by silence).
    pub non_finite_input: Shared,
    /// Solo: index of the only input channel to play, or −1 for all.
    solo: Shared,
}

/// Surround-test states.
const TEST_IDLE: u8 = 0;
const TEST_START: u8 = 1; // requested by the UI
const TEST_PLAYING: u8 = 2;
const TEST_FINISHED: u8 = 3;
const TEST_STOP: u8 = 4; // requested by the UI

/// BRIR-swap states, per source.
const SWAP_IDLE: u8 = 0; // the inactive slot belongs to the loader
const SWAP_READY: u8 = 1; // new BRIR written to the inactive slot (loader → audio)
const SWAP_FADING: u8 = 2; // the audio thread uses both slots

const LANES: usize = 4;
/// Four bins of a mono spectrum: re, im.
type Bins = [[f64; LANES]; 2];
/// Four bins of both ears' filters: left re, left im, right re, right im.
type EarBins = [[f64; LANES]; 4];

/// State only the audio thread touches.
struct Render {
    fdl: Vec<Vec<Bins>>,     // per source: [H/4][P] frequency-domain delay line
    src_in: Vec<Vec<f64>>,   // per source: 2B sliding input window
    quiet: Vec<usize>,       // per source: latest blocks in a row whose spectrum is zero (P = the whole delay line)
    dry: [Vec<f64>; 2],      // 2B: dry delay line (read at pos, written at B + pos)
    out: [Vec<f64>; 2],      // B wet output of the previous block (pre-gain)
    chan: Vec<Vec<f64>>,     // per input channel: B samples of the current run
    channel_gain: Vec<f64>,  // ramped toward 1 (playing) or 0 (muted by a solo)
    acc: [[Vec<f64>; 2]; 2], // [ear][re, im]
    time: Vec<f64>,          // 2B
    spec: [Vec<f64>; 2],
    fade_old: [Vec<f64>; 2],
    fade_new: [Vec<f64>; 2],
    /// Sources in the current crossfade batch. All fades in a batch start and end together.
    fade_list: Vec<usize>,
    fade_step: usize,
    all_sources: Vec<usize>,
    fdl_pos: usize,
    pos: usize,
    // Gain ramp for the block currently being played: ramp_from → ramp_to over the first ramp_len samples.
    ramp_from: f64,
    ramp_to: f64,
    ramp_len: usize,
    mix: f64,
    /// 1 = untouched dry (bit-exact bypass); preamp gain while A/B is held
    dry_gain: f64,
    test_play_pos: usize,
}

pub struct Convolver {
    pub block_size: usize,
    pub partitions: usize,
    pub sample_rate: f64,
    pub input_channels: usize,
    pub source_count: usize,
    pub ceiling: f64,
    /// Speaker of each source, in source order.
    pub source_speakers: Vec<Speaker>,
    /// Blocks a crossfade lasts (≥ 1).
    pub fade_blocks: usize,
    pub params: Params,
    /// Peak |sample| per input channel since the UI last read it.
    pub input_peaks: Vec<Shared>,

    fft: RealFft,
    filter_scale: f64,
    routes: Vec<Vec<Feed>>,
    dry_routes: [Vec<Feed>; 2],
    /// [source][slot]: [H/4][P]. The second slot's memory isn't used until the source's first swap.
    filters: Vec<[UnsafeCell<Vec<EarBins>>; 2]>,
    /// Slot each source plays from. Changed only by the audio thread, while that source is `SWAP_FADING`.
    active_slot: Vec<AtomicUsize>,
    swap_state: Vec<AtomicU8>,
    test_state: AtomicU8,
    /// Binaural surround-test clip. Written by the UI only while the test is idle or finished.
    clip: UnsafeCell<[Vec<f64>; 2]>,
    render: UnsafeCell<Render>,
}

// SAFETY: one audio thread calls `process` (the only user of `render`); `clip` and the filter slots change hands
// through `test_state` and `swap_state` with release/acquire ordering; everything else is atomic or immutable.
unsafe impl Send for Convolver {}
unsafe impl Sync for Convolver {}

impl Convolver {
    pub fn new(
        routing: &Routing,
        sample_rate: f64,
        block_size: usize,
        gain_db: f64,
        bypass: bool,
        ceiling: f64,
    ) -> Self {
        assert!(block_size.is_power_of_two() && block_size >= LANES);
        let (b, h, n) = (block_size, block_size, 2 * block_size);
        let channels = routing.input_channels.max(1);
        let s = routing.sources.len();
        let len = routing.sources.iter().map(|x| x.left.len().max(x.right.len())).max().unwrap_or(0);
        let p = len.div_ceil(b).max(1);
        let g = 10f64.powf(gain_db / 20.0).min(1.0);
        let mix = if bypass { 0.0 } else { 1.0 };
        let zeros = |n: usize| vec![0.0f64; n];
        let pair = |n: usize| [zeros(n), zeros(n)];
        let conv = Convolver {
            block_size: b,
            partitions: p,
            sample_rate,
            input_channels: channels,
            source_count: s,
            ceiling,
            source_speakers: routing.sources.iter().map(|x| x.speaker).collect(),
            fade_blocks: ((FADE_SECONDS * sample_rate / b as f64).ceil() as usize).max(1),
            params: Params {
                gain: Shared::new(g),
                mix_target: Shared::new(mix),
                solo: Shared::new(-1.0),
                ..Default::default()
            },
            input_peaks: (0..channels).map(|_| Shared::default()).collect(),
            fft: RealFft::new(n),
            // vDSP's packed real FFT: forward scales by 2, inverse by N → product needs 1/(4N).
            filter_scale: 1.0 / (4.0 * n as f64),
            routes: routing.sources.iter().map(|x| x.inputs.clone()).collect(),
            dry_routes: [routing.dry_l.clone(), routing.dry_r.clone()],
            filters: (0..s)
                .map(|_| [(); 2].map(|_| UnsafeCell::new(vec![[[0.0; LANES]; 4]; h / LANES * p])))
                .collect(),
            active_slot: (0..s).map(|_| AtomicUsize::new(0)).collect(),
            swap_state: (0..s).map(|_| AtomicU8::new(SWAP_IDLE)).collect(),
            test_state: AtomicU8::new(TEST_IDLE),
            clip: UnsafeCell::new([vec![], vec![]]),
            render: UnsafeCell::new(Render {
                fdl: vec![vec![[[0.0; LANES]; 2]; h / LANES * p]; s],
                src_in: vec![zeros(n); s],
                quiet: vec![p; s],
                dry: pair(n),
                out: pair(b),
                chan: vec![zeros(b); channels],
                channel_gain: vec![1.0; channels],
                acc: [pair(h), pair(h)],
                time: zeros(n),
                spec: pair(h),
                fade_old: pair(b),
                fade_new: pair(b),
                fade_list: Vec::with_capacity(s),
                fade_step: 0,
                all_sources: (0..s).collect(),
                fdl_pos: 0,
                pos: 0,
                ramp_from: g,
                ramp_to: g,
                ramp_len: 0,
                mix,
                dry_gain: 1.0,
                test_play_pos: 0,
            }),
        };
        for (i, src) in routing.sources.iter().enumerate() {
            conv.load_filter(i, 0, [&src.left, &src.right]);
        }
        conv
    }

    pub fn gain_db(&self) -> f64 {
        20.0 * self.params.gain.get().max(1e-12).log10()
    }
    pub fn set_bypass(&self, b: bool) {
        self.params.mix_target.set(if b { 0.0 } else { 1.0 })
    }
    pub fn set_ab_hold(&self, held: bool) {
        self.params.ab_hold.set(if held { 1.0 } else { 0.0 })
    }
    /// Play only input channel `ch` (None = all). Switches with a 5 ms ramp.
    pub fn set_solo(&self, ch: Option<usize>) {
        self.params.solo.set(ch.map_or(-1.0, |c| c as f64))
    }
    /// Raise the preamp back to 0 dB (it will drop again as needed). Takes effect at the next block.
    pub fn request_gain_reset(&self) {
        self.params.reset_gain.set(1.0)
    }

    /// Play a binaural clip through the wet path, ahead of the preamp; live input is muted while it plays.
    /// Returns false if a clip is still playing.
    pub fn start_test(&self, left: Vec<f64>, right: Vec<f64>) -> bool {
        if self.test_active() {
            return false;
        }
        // SAFETY: the audio thread doesn't read the clip while the test is idle or finished.
        unsafe { *self.clip.get() = [left, right] };
        self.params.test_pos.set(0.0);
        self.test_state.store(TEST_START, Release);
        true
    }
    pub fn stop_test(&self) {
        // Only a test that is still going can be stopped: one that finishes meanwhile must stay finished.
        for going in [TEST_START, TEST_PLAYING] {
            if self.test_state.compare_exchange(going, TEST_STOP, AcqRel, Relaxed).is_ok() {
                return;
            }
        }
    }
    pub fn test_active(&self) -> bool {
        matches!(self.test_state.load(Acquire), TEST_START | TEST_PLAYING | TEST_STOP)
    }
    pub fn test_finished(&self) -> bool {
        self.test_state.load(Acquire) == TEST_FINISHED
    }
    pub fn test_position(&self) -> usize {
        self.params.test_pos.get() as usize
    }

    /// Partition both ears' impulse responses into the frequency domain, into `slot` of `source`.
    fn load_filter(&self, source: usize, slot: usize, ears: [&[f64]; 2]) {
        let (b, p) = (self.block_size, self.partitions);
        // SAFETY: callers only pass a slot that the audio thread isn't using.
        let dst = unsafe { &mut *self.filters[source][slot].get() };
        let mut time = vec![0.0; 2 * b];
        let mut spec = [vec![0.0; b], vec![0.0; b]];
        for (ear, h) in ears.into_iter().enumerate() {
            for part in 0..p {
                time.fill(0.0);
                let start = (part * b).min(h.len());
                let end = (start + b).min(h.len());
                for (t, x) in time.iter_mut().zip(&h[start..end]) {
                    *t = x * self.filter_scale;
                }
                let [re, im] = &mut spec;
                self.fft.forward(&time, re, im);
                for (k, (r, i)) in re.chunks_exact(LANES).zip(im.chunks_exact(LANES)).enumerate() {
                    dst[k * p + part][ear * 2].copy_from_slice(r);
                    dst[k * p + part][ear * 2 + 1].copy_from_slice(i);
                }
            }
        }
    }

    /// Replace a source's BRIR (at this convolver's sample rate; anything past `partitions × block_size`
    /// samples is dropped), crossfading over about `FADE_SECONDS`. Call from one background thread at a time —
    /// never the audio thread. Returns false, changing nothing, while that source's previous swap is still
    /// being applied; try again shortly.
    pub fn swap_ir(&self, source: usize, left: &[f64], right: &[f64]) -> bool {
        if source >= self.source_count || self.swap_state[source].load(Acquire) != SWAP_IDLE {
            return false;
        }
        // The inactive slot isn't read by the audio thread while the state is idle.
        let slot = 1 - self.active_slot[source].load(Relaxed);
        self.load_filter(source, slot, [left, right]);
        self.swap_state[source].store(SWAP_READY, Release); // publishes the filter
        true
    }

    /// True while any source has a swap requested or crossfading.
    pub fn swaps_pending(&self) -> bool {
        self.swap_state.iter().any(|s| s.load(Acquire) != SWAP_IDLE)
    }

    /// Sum the sources in `list` through both ears' filters (each source's active slot, or the other slot with
    /// `other_slot`) and write the block's valid output samples to `dst`.
    #[allow(clippy::too_many_arguments)]
    fn convolve(
        &self,
        fdl: &[Vec<Bins>],
        quiet: &[usize],
        fdl_pos: usize,
        list: &[usize],
        other_slot: bool,
        acc: &mut [[Vec<f64>; 2]; 2],
        time: &mut [f64],
        dst: &mut [Vec<f64>; 2],
    ) {
        let p = self.partitions;
        // A source with nothing but zeros in its delay line adds nothing.
        let sounding = |s: &&usize| quiet[**s] < p;
        if !list.iter().any(|s| sounding(&s)) {
            dst.iter_mut().for_each(|d| d.fill(0.0));
            return;
        }
        for x in acc.iter_mut().flatten() {
            x.fill(0.0);
        }
        // Packed bin 0 holds DC (real) and Nyquist (imaginary) — both purely real products.
        let mut edge = [[0.0f64; 2]; 2];
        for &s in list.iter().filter(sounding) {
            let slot = self.active_slot[s].load(Relaxed) ^ other_slot as usize;
            // SAFETY: the audio thread owns the active slot, and the other one while this source is fading.
            let filter: &[EarBins] = unsafe { &*self.filters[s][slot].get() };
            // Partition q of the filters goes with the block q blocks ago, at fdl_pos − q (mod P).
            for (k, (x, h)) in fdl[s].chunks_exact(p).zip(filter.chunks_exact(p)).enumerate() {
                let sum = multiply_accumulate(x, h, fdl_pos);
                for ear in 0..2 {
                    for part in 0..2 {
                        let a = &mut acc[ear][part][k * LANES..(k + 1) * LANES];
                        for (a, v) in a.iter_mut().zip(&sum[ear * 2 + part]) {
                            *a += v;
                        }
                    }
                }
            }
            for (q, h) in filter[..p].iter().enumerate() {
                let x = &fdl[s][if q <= fdl_pos { fdl_pos - q } else { fdl_pos + p - q }];
                for (ear, e) in edge.iter_mut().enumerate() {
                    e[0] += x[0][0] * h[ear * 2][0];
                    e[1] += x[1][0] * h[ear * 2 + 1][0];
                }
            }
        }
        for ear in 0..2 {
            let [re, im] = &mut acc[ear];
            [re[0], im[0]] = edge[ear];
            self.fft.inverse(re, im, time);
            // Overlap-save: the last B samples are the valid linear-convolution output.
            dst[ear].copy_from_slice(&time[self.block_size..]);
        }
    }

    fn process_block(&self, r: &mut Render) {
        let (b, p) = (self.block_size, self.partitions);
        for ((x, fdl), quiet) in r.src_in.iter_mut().zip(&mut r.fdl).zip(&mut r.quiet) {
            // Usually the first sample decides, so this costs nothing while there is sound.
            if x.iter().all(|v| *v == 0.0) {
                // The spectrum of silence is zero. Once the whole delay line is, there's nothing left to overwrite.
                // (The input window needn't be moved along: it's all zeros.)
                if *quiet < p {
                    fdl.chunks_exact_mut(p).for_each(|group| group[r.fdl_pos] = [[0.0; LANES]; 2]);
                    *quiet += 1;
                }
                continue;
            }
            *quiet = 0;
            let [re, im] = &mut r.spec;
            self.fft.forward(x, re, im);
            for (group, (re, im)) in fdl.chunks_exact_mut(p).zip(re.chunks_exact(LANES).zip(im.chunks_exact(LANES))) {
                group[r.fdl_pos][0].copy_from_slice(re);
                group[r.fdl_pos][1].copy_from_slice(im);
            }
            x.copy_within(b.., 0);
        }
        // Pick up newly requested swaps once the previous batch is done.
        if r.fade_list.is_empty() {
            for (s, state) in self.swap_state.iter().enumerate() {
                if state.load(Acquire) == SWAP_READY {
                    state.store(SWAP_FADING, Relaxed);
                    r.fade_list.push(s);
                }
            }
            r.fade_step = 0;
        }
        self.convolve(&r.fdl, &r.quiet, r.fdl_pos, &r.all_sources, false, &mut r.acc, &mut r.time, &mut r.out);
        if !r.fade_list.is_empty() {
            // out = all sources (old filters) + w · (fading sources' new − old), w rising linearly to 1.
            self.convolve(&r.fdl, &r.quiet, r.fdl_pos, &r.fade_list, false, &mut r.acc, &mut r.time, &mut r.fade_old);
            self.convolve(&r.fdl, &r.quiet, r.fdl_pos, &r.fade_list, true, &mut r.acc, &mut r.time, &mut r.fade_new);
            let (total, base) = ((self.fade_blocks * b) as f64, (r.fade_step * b) as f64);
            for ear in 0..2 {
                let news_olds = r.fade_new[ear].iter().zip(&r.fade_old[ear]);
                for (j, (y, (new, old))) in r.out[ear].iter_mut().zip(news_olds).enumerate() {
                    *y += (new - old) * ((base + (j + 1) as f64) / total);
                }
            }
            r.fade_step += 1;
            if r.fade_step == self.fade_blocks {
                for &s in &r.fade_list {
                    self.active_slot[s].fetch_xor(1, Relaxed);
                    self.swap_state[s].store(SWAP_IDLE, Release);
                }
                r.fade_list.clear();
            }
        }
        for d in &mut r.dry {
            d.copy_within(b.., 0);
        }
        r.fdl_pos = if r.fdl_pos + 1 == p { 0 } else { r.fdl_pos + 1 };
        self.mix_test(r);
        self.plan_gain(r);
    }

    /// Add the next block of the surround-test clip to the block that plays next.
    fn mix_test(&self, r: &mut Render) {
        match self.test_state.load(Acquire) {
            TEST_STOP => return self.test_state.store(TEST_FINISHED, Release),
            TEST_START => {
                r.test_play_pos = 0;
                // Not a plain store: the UI may have asked to stop since the load above, and that must win.
                if self.test_state.compare_exchange(TEST_START, TEST_PLAYING, AcqRel, Acquire).is_err() {
                    return self.test_state.store(TEST_FINISHED, Release);
                }
            }
            TEST_PLAYING => {}
            _ => return,
        }
        // SAFETY: the UI doesn't touch the clip until the state is finished.
        let clip = unsafe { &*self.clip.get() };
        let len = clip[0].len().min(clip[1].len());
        let n = self.block_size.min(len - r.test_play_pos);
        for (out, c) in r.out.iter_mut().zip(clip) {
            for (y, x) in out.iter_mut().zip(&c[r.test_play_pos..r.test_play_pos + n]) {
                *y += x;
            }
        }
        r.test_play_pos += n;
        self.params.test_pos.set(r.test_play_pos as f64);
        if r.test_play_pos >= len {
            self.test_state.store(TEST_FINISHED, Release);
        }
    }

    /// Choose the gain trajectory for the block that was just computed (it plays next), so that no
    /// sample of it exceeds the ceiling, lowering the gain as little as possible.
    fn plan_gain(&self, r: &mut Render) {
        let [l, rt] = &r.out;
        let pk = peak(l).max(peak(rt));
        let now = r.ramp_to;
        let mut target = now;
        if self.params.reset_gain.take() != 0.0 {
            target = 1.0;
        }
        if target * pk > self.ceiling {
            target = self.ceiling / pk;
            self.params.reductions.set(self.params.reductions.get() + 1.0);
        }
        r.ramp_from = now;
        r.ramp_to = target;
        r.ramp_len = if target < now {
            // Ramp down, arriving at `target` by the first sample the current gain would push over the ceiling.
            // Every earlier sample is safe at `now`, and the ramp never exceeds `now`.
            let over = |(a, b): (&f64, &f64)| a.abs().max(b.abs()) * now > self.ceiling;
            l.iter().zip(rt).position(over).unwrap_or(self.block_size)
        } else if target > now {
            self.block_size // only after a reset: `target` is safe for the whole block, so ramp up across it
        } else {
            0
        };
        self.params.gain.set(target);
    }

    /// Process `frames` frames. `inputs[c]` points at input channel c, advancing by `in_strides[c]` floats per
    /// frame (a stride of 0 reads a constant, e.g. silence). Outputs are strided Float32.
    /// Latency is exactly `block_size` frames for both wet and dry paths.
    ///
    /// # Safety
    /// Only one thread may call this at a time, and every pointer must be valid for `frames` frames at its stride.
    pub unsafe fn process(
        &self,
        inputs: &[*const f32],
        in_strides: &[usize],
        out: [*mut f32; 2],
        out_stride: usize,
        frames: usize,
    ) {
        // SAFETY: per the contract, this is the only user of the render state.
        let r = unsafe { &mut *self.render.get() };
        let b = self.block_size;
        let pr = &self.params;
        let ab_held = pr.ab_hold.get() != 0.0;
        let mute_input = self.test_active();
        let solo = pr.solo.get() as i64;
        let ch_coef = 1.0 - (-1.0 / (0.005 * self.sample_rate)).exp(); // 5 ms solo ramp
        let mix_target = if ab_held { 0.0 } else { pr.mix_target.get() };
        let g_coef = 1.0 - (-1.0 / (0.010 * self.sample_rate)).exp(); // 10 ms one-pole smoothing (A/B dry gain)
        let m_step = 1.0 / (0.030 * self.sample_rate); // 30 ms linear crossfade

        let mut i = 0;
        while i < frames {
            let n = (frames - i).min(b - r.pos);
            let pos = r.pos;
            for c in 0..self.input_channels {
                let target = if solo < 0 || solo == c as i64 { 1.0 } else { 0.0 };
                // SAFETY: within this call's buffers.
                let src = unsafe { inputs[c].add(i * in_strides[c]) };
                let (pk, bad) = unsafe { read_channel(src, in_strides[c], &mut r.chan[c][..n]) };
                // The meters show what arrives, solo or not.
                if pk > self.input_peaks[c].get() {
                    self.input_peaks[c].set(pk);
                }
                if bad > 0 {
                    pr.non_finite_input.set(pr.non_finite_input.get() + bad as f64);
                }
                let g = &mut r.channel_gain[c];
                if *g != target || *g != 1.0 {
                    for x in &mut r.chan[c][..n] {
                        if *g != target {
                            *g += (target - *g) * ch_coef;
                            if (*g - target).abs() < 1e-9 {
                                *g = target;
                            }
                        }
                        // Untouched at unity, so stereo bypass stays bit-exact.
                        *x = if *g == 1.0 { *x } else { *x * *g };
                    }
                }
            }
            // Wet inputs: one mixed signal per source.
            for (src, routes) in r.src_in.iter_mut().zip(&self.routes) {
                let dst = &mut src[b + pos..b + pos + n];
                dst.fill(0.0);
                if !mute_input {
                    for f in routes {
                        for (y, x) in dst.iter_mut().zip(&r.chan[f.channel][..n]) {
                            *y += x * f.gain;
                        }
                    }
                }
            }
            // Dry passthrough. A single unity term is copied as-is, so stereo bypass is bit-exact.
            for ear in 0..2 {
                let dst = &mut r.dry[ear][b + pos..b + pos + n];
                match self.dry_routes[ear].split_first() {
                    None => dst.fill(0.0),
                    Some((first, rest)) => {
                        dst.copy_from_slice(&r.chan[first.channel][..n]);
                        if first.gain != 1.0 {
                            dst.iter_mut().for_each(|y| *y *= first.gain);
                        }
                        for f in rest {
                            for (y, x) in dst.iter_mut().zip(&r.chan[f.channel][..n]) {
                                *y += x * f.gain;
                            }
                        }
                    }
                }
                raise(&pr.peak_in[ear], peak(dst));
            }

            // SAFETY: within this call's buffers.
            let dst = out.map(|p| unsafe { p.add(i * out_stride) });
            let run = pos..pos + n;
            let settled = !ab_held && r.dry_gain == 1.0 && r.mix == mix_target;
            if settled && r.mix == 0.0 {
                // Bypass: the dry signal, bit-exact, delayed exactly B frames.
                let [l, rt] = &r.dry;
                unsafe { self.write(&l[run.clone()], &rt[run], |_, x| x, dst, out_stride) };
            } else if settled && r.mix == 1.0 {
                let [l, rt] = &r.out;
                let (l, rt) = (&l[run.clone()], &rt[run]);
                let (from, to, len) = (r.ramp_from, r.ramp_to, r.ramp_len);
                if pos >= len {
                    unsafe { self.write(l, rt, |_, x| x * to, dst, out_stride) };
                } else {
                    let g = |j| if pos + j >= len { to } else { from + (to - from) * ((pos + j) as f64 / len as f64) };
                    unsafe { self.write(l, rt, |j, x| x * g(j), dst, out_stride) };
                }
            } else {
                let mut y = [0.0f64; 2];
                for j in 0..n {
                    let p = pos + j;
                    let g = if p >= r.ramp_len {
                        r.ramp_to
                    } else {
                        r.ramp_from + (r.ramp_to - r.ramp_from) * (p as f64 / r.ramp_len as f64)
                    };
                    if r.mix != mix_target {
                        r.mix = if r.mix < mix_target {
                            mix_target.min(r.mix + m_step)
                        } else {
                            mix_target.max(r.mix - m_step)
                        };
                    }
                    let dg_target = if ab_held { g } else { 1.0 };
                    if r.dry_gain != dg_target {
                        r.dry_gain += (dg_target - r.dry_gain) * g_coef;
                        if (r.dry_gain - dg_target).abs() < 1e-12 {
                            r.dry_gain = dg_target;
                        }
                    }
                    let m = r.mix;
                    for ear in 0..2 {
                        // dry_gain is exactly 1 outside A/B, so bypass stays bit-exact.
                        let dry = r.dry[ear][p] * r.dry_gain;
                        let wet = r.out[ear][p] * g;
                        y[ear] = if m == 0.0 {
                            dry
                        } else if m == 1.0 {
                            wet
                        } else {
                            dry + (wet - dry) * m
                        };
                    }
                    // SAFETY: j < n.
                    unsafe {
                        let dst = dst.map(|d| d.add(j * out_stride));
                        self.write(&y[..1], &y[1..], |_, x| x, dst, out_stride);
                    }
                }
            }
            r.pos += n;
            i += n;
            if r.pos == b {
                self.process_block(r);
                r.pos = 0;
            }
        }
        // SAFETY: the output buffers hold `frames` frames, per the contract.
        unsafe { crate::spectrum::TAP.write(out.map(|p| p.cast_const()), out_stride, frames, self.sample_rate) };
    }

    /// Apply `f` to both ears' samples, store them as Float32, and update the output peaks and clip count.
    #[inline(always)]
    unsafe fn write(
        &self,
        l: &[f64],
        r: &[f64],
        f: impl Fn(usize, f64) -> f64 + Copy,
        dst: [*mut f32; 2],
        stride: usize,
    ) {
        #[inline(always)]
        unsafe fn run(
            l: &[f64],
            r: &[f64],
            f: impl Fn(usize, f64) -> f64,
            [dl, dr]: [*mut f32; 2],
            stride: usize,
        ) -> ([u64; 2], u64) {
            // For finite values, comparing |x| is comparing its bits as integers, which vectorizes.
            let (mut pl, mut pr, mut clips) = (0u64, 0u64, 0u64);
            for j in 0..l.len().min(r.len()) {
                let (yl, yr) = (f(j, l[j]), f(j, r[j]));
                let (al, ar) = (yl.abs().to_bits(), yr.abs().to_bits());
                pl = pl.max(al);
                pr = pr.max(ar);
                clips += (al.max(ar) > 1f64.to_bits()) as u64;
                // SAFETY: the caller's buffers hold this many frames at this stride.
                unsafe {
                    *dl.add(j * stride) = yl as f32;
                    *dr.add(j * stride) = yr as f32;
                }
            }
            ([pl, pr], clips)
        }
        // SAFETY: forwarded from the caller; the constants let the compiler specialise the usual strides.
        let (peaks, clips) = unsafe {
            match stride {
                1 => run(l, r, f, dst, 1),
                2 => run(l, r, f, dst, 2),
                s => run(l, r, f, dst, s),
            }
        };
        for (slot, p) in self.params.peak_out.iter().zip(peaks) {
            raise(slot, f64::from_bits(p));
        }
        if clips > 0 {
            self.params.clips.set(self.params.clips.get() + clips as f64);
        }
    }

    /// Convenience for two contiguous buffers per side (tests).
    pub fn process_planar(&self, x: &[&[f32]], yl: &mut [f32], yr: &mut [f32]) {
        let n = yl.len();
        assert!(x.len() == self.input_channels && yr.len() == n && x.iter().all(|c| c.len() == n));
        let ptrs: Vec<_> = x.iter().map(|c| c.as_ptr()).collect();
        // SAFETY: lengths checked; tests use one thread.
        unsafe { self.process(&ptrs, &vec![1; x.len()], [yl.as_mut_ptr(), yr.as_mut_ptr()], 1, n) }
    }
}

fn raise(slot: &Shared, v: f64) {
    if v > slot.get() {
        slot.set(v);
    }
}

/// Largest |x|.
fn peak(x: &[f64]) -> f64 {
    f64::from_bits(x.iter().fold(0, |m, v| m.max(v.abs().to_bits())))
}

/// Widen `dst.len()` strided samples to f64, replacing NaN and infinities by silence. Returns the peak and the
/// number of samples replaced.
unsafe fn read_channel(src: *const f32, stride: usize, dst: &mut [f64]) -> (f64, u32) {
    #[inline(always)]
    unsafe fn run(src: *const f32, stride: usize, dst: &mut [f64]) -> (f64, u32) {
        let (mut pk, mut bad) = (0u32, 0u32);
        for (j, y) in dst.iter_mut().enumerate() {
            // SAFETY: per the caller.
            let v = unsafe { *src.add(j * stride) };
            let finite = v.abs().to_bits() < f32::INFINITY.to_bits();
            let x = if finite { v } else { 0.0 };
            bad += !finite as u32;
            pk = pk.max(x.abs().to_bits());
            *y = x as f64;
        }
        (f32::from_bits(pk) as f64, bad)
    }
    // SAFETY: per the caller; the constants let the compiler specialise the usual strides.
    unsafe {
        match stride {
            1 => run(src, 1, dst),
            2 => run(src, 2, dst),
            s => run(src, s, dst),
        }
    }
}

/// Σ_q x[pos − q (mod P)] · h[q] for four bins and both ears: left re, left im, right re, right im.
#[inline(always)]
fn multiply_accumulate(x: &[Bins], h: &[EarBins], pos: usize) -> EarBins {
    use std::arch::aarch64::*;
    let p = x.len();
    assert!(h.len() == p && pos < p);
    // SAFETY: NEON is part of the arm64 baseline; every index is below `p`, the length of both slices.
    unsafe {
        let zero = vdupq_n_f64(0.0);
        // Products are summed separately ([ear][rr, ii, ri, ir][low, high]) so that each register gets one
        // multiply-add per partition and none waits for another.
        let mut a = [[[zero; 2]; 4]; 2];
        let mut step = |x: *const Bins, h: *const EarBins| {
            let x = x.cast::<f64>();
            let h = h.cast::<f64>();
            for v in 0..2 {
                let (xr, xi) = (vld1q_f64(x.add(2 * v)), vld1q_f64(x.add(4 + 2 * v)));
                for (ear, a) in a.iter_mut().enumerate() {
                    let hr = vld1q_f64(h.add(8 * ear + 2 * v));
                    let hi = vld1q_f64(h.add(8 * ear + 4 + 2 * v));
                    a[0][v] = vfmaq_f64(a[0][v], xr, hr);
                    a[1][v] = vfmaq_f64(a[1][v], xi, hi);
                    a[2][v] = vfmaq_f64(a[2][v], xr, hi);
                    a[3][v] = vfmaq_f64(a[3][v], xi, hr);
                }
            }
        };
        for q in 0..=pos {
            step(x.as_ptr().add(pos - q), h.as_ptr().add(q));
        }
        for q in pos + 1..p {
            step(x.as_ptr().add(pos + p - q), h.as_ptr().add(q));
        }
        let mut out = [[0.0; LANES]; 4];
        for ear in 0..2 {
            for v in 0..2 {
                vst1q_f64(out[2 * ear].as_mut_ptr().add(2 * v), vsubq_f64(a[ear][0][v], a[ear][1][v]));
                vst1q_f64(out[2 * ear + 1].as_mut_ptr().add(2 * v), vaddq_f64(a[ear][2][v], a[ear][3][v]));
            }
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::brir::InputRole;
    use crate::selftest::synthetic_set;

    const B: usize = 64;

    fn convolver(speakers: &[Speaker], frames: usize) -> Convolver {
        let set = synthetic_set(speakers, frames);
        let roles: Vec<_> = speakers.iter().map(|s| InputRole::Speaker(*s)).collect();
        Convolver::new(&Routing::make(&set, &roles, 1.0), 48_000.0, B, 0.0, false, f64::INFINITY)
    }

    fn play(c: &Convolver, x: &[Vec<f32>]) -> [Vec<f32>; 2] {
        let mut out = [(); 2].map(|_| vec![0.0; x[0].len()]);
        let [l, r] = &mut out;
        c.process_planar(&x.iter().map(|c| &c[..]).collect::<Vec<_>>(), l, r);
        out
    }

    /// Two speakers that fall silent and start again at different times, compared with convolving directly. The gaps
    /// are shorter than, as long as, and longer than the filter (5 blocks), and the bursts don't start on a block.
    #[test]
    fn silence_is_skipped_exactly() {
        let speakers = [Speaker::FL, Speaker::FR];
        let set = synthetic_set(&speakers, 300);
        let c = convolver(&speakers, 300);
        let n = 60 * B;
        let burst = |i: usize, spans: &[(usize, usize)]| {
            let on = spans.iter().any(|(from, to)| (*from..*to).contains(&i));
            if on { ((i * 7919) % 1000) as f32 / 1000.0 - 0.5 } else { 0.0 }
        };
        let x = [
            (0..n).map(|i| burst(i, &[(10, 500), (700, 900), (1_300, 1_301), (2_500, 2_600)])).collect::<Vec<f32>>(),
            (0..n).map(|i| burst(i, &[(1_000, 1_100), (3_000, 3_003)])).collect(),
        ];
        let y = play(&c, &x);
        for ear in 0..2 {
            for i in 0..n - B {
                let direct: f64 = (0..2)
                    .map(|s| {
                        let ir = if ear == 0 { &set.speakers[s].left } else { &set.speakers[s].right };
                        (0..ir.len().min(i + 1)).map(|k| ir[k] * x[s][i - k] as f64).sum::<f64>()
                    })
                    .sum();
                assert!((y[ear][i + B] as f64 - direct).abs() < 1e-6, "ear {ear}, sample {i}");
            }
        }
        // SAFETY: nothing is playing.
        assert_eq!(unsafe { &*c.render.get() }.quiet, [c.partitions; 2]);
        assert!(y.iter().all(|y| y[n - B..].iter().all(|v| *v == 0.0)));
    }

    /// A BRIR swapped while its speaker is silent is the one heard when it starts to play.
    #[test]
    fn swapping_a_silent_speaker() {
        let c = convolver(&[Speaker::FL], 200);
        assert!(c.swap_ir(0, &[0.25], &[0.5]));
        play(&c, &[vec![0.0; B * (c.fade_blocks + 2)]]);
        assert!(!c.swaps_pending());
        let y = play(&c, &[vec![1.0; 4 * B]]);
        assert!((y[0][3 * B] - 0.25).abs() < 1e-6 && (y[1][3 * B] - 0.5).abs() < 1e-6);
    }

    #[test]
    fn a_test_stopped_before_it_starts_does_not_play() {
        let c = convolver(&[Speaker::FL], 200);
        assert!(c.start_test(vec![0.5; 1000], vec![0.5; 1000]));
        c.stop_test();
        let y = play(&c, &[vec![0.0; 10 * B]]);
        assert!(c.test_finished() && y[0].iter().all(|v| *v == 0.0));
        c.stop_test();
        assert!(c.test_finished(), "stopping a finished test leaves it finished");
    }
}
