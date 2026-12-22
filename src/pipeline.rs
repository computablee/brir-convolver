//! Captures audio, convolves it, and plays it to the chosen output device. Capture is either the system mix
//! via a Core Audio process tap (stereo, originals muted) or a multichannel input device such as a loopback
//! driver set as the macOS output. Capture + output live in one private aggregate device, so a single IOProc
//! reads the input and writes the output on the same clock.

use crate::ca::{self, buffers, check, Listener, ObjectId, GLOBAL, INPUT, OUTPUT, UNKNOWN};
use crate::convolver::{Convolver, Shared};
use crate::log::{self, Channel};
use objc2::rc::{Allocated, Retained};
use objc2::{class, msg_send};
use objc2_core_audio::*;
use objc2_core_audio_types::*;
use objc2_foundation::{NSArray, NSMutableDictionary, NSNumber, NSObject, NSString, NSUUID};
use std::cell::UnsafeCell;
use std::ffi::{c_void, CStr};
use std::ptr::NonNull;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering::Relaxed};
use std::sync::Arc;

pub const AGGREGATE_UID_PREFIX: &str = "com.phil.brirconvolver.aggregate";

pub struct Config {
    pub output_uid: String,
    /// None = system-wide stereo process tap; otherwise capture this device's input channels.
    pub input_uid: Option<String>,
    pub excluded_processes: Vec<ObjectId>,
    pub drift_compensation: bool,
}

/// A Core Audio description dictionary.
pub type Description = NSMutableDictionary<NSString, NSObject>;
pub fn describe(entries: &[(&CStr, &NSObject)]) -> Retained<Description> {
    let d = Description::new();
    for (k, v) in entries {
        d.insert(&*NSString::from_str(k.to_str().unwrap()), *v);
    }
    d
}

/// Create an aggregate device from its description.
pub fn create_aggregate(d: &Description) -> Result<ObjectId, i32> {
    let mut id = UNKNOWN;
    // SAFETY: NSDictionary is toll-free bridged to CFDictionary.
    let st = unsafe {
        AudioHardwareCreateAggregateDevice(&*(&raw const *d).cast(), NonNull::from(&mut id))
    };
    if st == 0 {
        Ok(id)
    } else {
        Err(st)
    }
}

pub struct Pipeline {
    tap: ObjectId,
    aggregate: ObjectId,
    proc_id: AudioDeviceIOProcID,
    context: Option<Arc<RenderContext>>,
    listeners: Vec<Listener>,
    overloads: Arc<AtomicUsize>,
    /// Number of captured channels (2 for the system tap).
    pub input_channels: usize,
    /// Short description of the capture side, e.g. "tap 48000 Hz/2 ch".
    pub input_description: String,
    pub sample_rate: f64,
    pub io_buffer_frames: usize,
    pub output_name: String,
    /// Output device's own presentation latency (device + stream latency), in frames.
    pub output_latency_frames: usize,
    /// Aggregate device's input + output safety offsets and latencies (frames) — what Core Audio adds between
    /// capture and output.
    pub aggregate_overhead_frames: usize,
}

// SAFETY: a pipeline is prepared on one thread and then handed to the main thread, which is the only one to use it
// from then on (and the one its listeners run on). The realtime side goes through `RenderContext`.
unsafe impl Send for Pipeline {}

impl Pipeline {
    /// Phase 1: create the capture side + aggregate. Its sample rate is what the IR has to be prepared for.
    pub fn prepare(config: &Config) -> Result<Pipeline, String> {
        let out_dev = ca::device_for_uid(&config.output_uid);
        let mut p = Pipeline {
            tap: UNKNOWN,
            aggregate: UNKNOWN,
            proc_id: None,
            context: None,
            listeners: vec![],
            overloads: Arc::default(),
            input_channels: 0,
            input_description: String::new(),
            sample_rate: 0.0,
            io_buffer_frames: 0,
            output_name: out_dev.and_then(ca::device_name).unwrap_or(config.output_uid.clone()),
            output_latency_frames: 0,
            aggregate_overhead_frames: 0,
        };

        // A device held in exclusive (hog) mode by another process gives an aggregate no output buffers: Core Audio
        // runs the IOProc, but nothing can be played. Say who has it instead of starting a pipeline that's silent.
        let hog = out_dev.and_then(|d| ca::get(d, kAudioDevicePropertyHogMode, GLOBAL, -1i32)).unwrap_or(-1);
        if hog > 0 && hog != std::process::id() as i32 {
            let who = ca::process_objects()
                .into_iter()
                .find(|p| p.pid == hog)
                .map_or_else(|| format!("process {hog}"), |p| p.display_name());
            let device = out_dev.and_then(ca::device_name).unwrap_or("The output device".into());
            return Err(format!(
                "{device} is in exclusive (hog) mode, held by {who}, so BRIR Convolver can't play to it. Under Output, send \
                 the convolved audio to GraphWorks EQ (or the system default) instead, or turn off exclusive mode in {who}."
            ));
        }

        let output_uid = NSString::from_str(&config.output_uid);
        let drift = NSNumber::new_bool(config.drift_compensation);
        let (yes, no) = (NSNumber::new_bool(true), NSNumber::new_bool(false));
        let name = NSString::from_str("BRIR Convolver");
        let uid = NSString::from_str(&format!("{AGGREGATE_UID_PREFIX}.{}", NSUUID::new().UUIDString()));
        let dict = describe(&[
            (kAudioAggregateDeviceNameKey, &name),
            (kAudioAggregateDeviceUIDKey, &uid),
            (kAudioAggregateDeviceMainSubDeviceKey, &output_uid),
            (kAudioAggregateDeviceIsPrivateKey, &yes),
            (kAudioAggregateDeviceIsStackedKey, &no),
        ]);
        let add = |key: &CStr, v: &NSObject| dict.insert(&*NSString::from_str(&key.to_string_lossy()), v);
        let output_sub = describe(&[(kAudioSubDeviceUIDKey, &output_uid)]);
        let fallback_rate;

        if let Some(in_uid) = &config.input_uid {
            // Multichannel input device: output device first (clock master), then the input device, whose
            // input channels are therefore the last ones in the aggregate's input buffer list.
            if *in_uid == config.output_uid {
                return Err("The output is the capture device itself. Under Output, choose your DAC or GraphWorks EQ instead \
                            of the system default."
                    .into());
            }
            let in_dev = ca::device_for_uid(in_uid).ok_or("The capture device isn't connected.")?;
            let ch = ca::channel_count(in_dev, INPUT);
            if ch == 0 {
                return Err("The capture device has no input channels.".into());
            }
            // Sub-devices of an aggregate must share a nominal rate: follow the output device.
            if let Some(r) = out_dev.and_then(ca::nominal_sample_rate) {
                ca::set_nominal_sample_rate(in_dev, r);
            }
            p.input_channels = ch;
            fallback_rate = ca::nominal_sample_rate(in_dev).unwrap_or(0.0);
            let name = ca::device_name(in_dev).unwrap_or(in_uid.clone());
            p.input_description = format!("{name} {} Hz/{ch} ch", fallback_rate as i64);
            let in_uid = NSString::from_str(in_uid);
            let input_sub =
                describe(&[(kAudioSubDeviceUIDKey, &in_uid), (kAudioSubDeviceDriftCompensationKey, &drift)]);
            add(kAudioAggregateDeviceSubDeviceListKey, &NSArray::from_slice(&[&*output_sub, &*input_sub]));
        } else {
            let (tap, tap_uid, fmt) = create_tap(&config.excluded_processes)?;
            p.tap = tap;
            p.input_channels = fmt.mChannelsPerFrame.max(1) as usize;
            fallback_rate = fmt.mSampleRate;
            p.input_description = format!("tap {} Hz/{} ch", fmt.mSampleRate as i64, fmt.mChannelsPerFrame);
            let tap_uid = NSString::from_str(&tap_uid);
            let sub_tap = describe(&[(kAudioSubTapUIDKey, &tap_uid), (kAudioSubTapDriftCompensationKey, &drift)]);
            add(kAudioAggregateDeviceSubDeviceListKey, &NSArray::from_slice(&[&*output_sub]));
            add(kAudioAggregateDeviceTapAutoStartKey, &yes);
            add(kAudioAggregateDeviceTapListKey, &NSArray::from_slice(&[&*sub_tap]));
        }

        let agg = create_aggregate(&dict).or_else(|st| check(st, "Creating aggregate device").map(|_| UNKNOWN))?;
        p.aggregate = agg;
        // While Core Audio reconfigures devices, a rate can read as 0. Everything is worked out from this one (the
        // BRIR would be resampled to nothing), so fail, and let the caller try again.
        p.sample_rate = [ca::nominal_sample_rate(agg).unwrap_or(0.0), fallback_rate]
            .into_iter()
            .find(|r| r.is_finite() && *r > 0.0)
            .ok_or("Core Audio reports no sample rate for the output device yet.")?;
        const PAD: &str = "             ";
        log::notice(
            Channel::Pipeline,
            &format!(
                "prepared: capture {} → output {}{PAD}({} Hz),{PAD}aggregate {} Hz, buffer {} frames,{PAD}drift compensation {}",
                p.input_description,
                p.output_name,
                ca::rate_text(out_dev, "?"),
                p.sample_rate as i64,
                ca::buffer_frame_size(agg).unwrap_or(0),
                config.drift_compensation
            ),
        );
        p.watch(agg, out_dev);

        p.io_buffer_frames = ca::buffer_frame_size(agg).unwrap_or(0);
        let frames = |obj, sel, scope| ca::get_u32(obj, sel, scope).unwrap_or(0) as usize;
        p.aggregate_overhead_frames = frames(agg, kAudioDevicePropertySafetyOffset, INPUT)
            + frames(agg, kAudioDevicePropertySafetyOffset, OUTPUT)
            + frames(agg, kAudioDevicePropertyLatency, INPUT);
        if let Some(dev) = out_dev {
            let streams = ca::get_ids(dev, kAudioDevicePropertyStreams, OUTPUT);
            p.output_latency_frames = frames(dev, kAudioDevicePropertyLatency, OUTPUT)
                + streams.first().map_or(0, |s| frames(*s, kAudioStreamPropertyLatency, GLOBAL));
        }
        Ok(p)
    }

    /// Log (and count) what Core Audio reports about the running devices.
    fn watch(&mut self, agg: ObjectId, out_dev: Option<ObjectId>) {
        let overloads = self.overloads.clone();
        self.listeners.push(Listener::new(agg, kAudioDeviceProcessorOverload, move || {
            overloads.fetch_add(1, Relaxed);
            log::error(Channel::Health, "aggregate reported an IO overload (CPU or scheduling could not keep up)");
        }));
        self.listeners.push(Listener::new(agg, kAudioDevicePropertyDeviceIsAlive, || {
            log::error(Channel::Pipeline, "aggregate device died (IsAlive changed)")
        }));
        self.listeners.push(Listener::new(agg, kAudioDevicePropertyNominalSampleRate, move || {
            let rate = ca::rate_text(Some(agg), "?");
            log::notice(Channel::Pipeline, &format!("aggregate sample rate changed → {rate} Hz"))
        }));
        if let Some(dev) = out_dev {
            self.listeners.push(Listener::new(dev, kAudioDevicePropertyDeviceIsAlive, || {
                log::error(
                    Channel::Pipeline,
                    "output device IsAlive changed (unplugged or its driver restarted)",
                )
            }));
        }
        if self.tap != UNKNOWN {
            let tap = self.tap;
            self.listeners.push(Listener::new(tap, kAudioTapPropertyFormat, move || {
                let f = tap_format(tap).unwrap_or(ca::NO_FORMAT);
                let (rate, ch) = (f.mSampleRate as i64, f.mChannelsPerFrame);
                log::notice(Channel::Pipeline, &format!("tap format changed → {rate} Hz / {ch} ch"))
            }));
        }
    }

    /// Phase 2: install the IOProc and start.
    pub fn start(&mut self, convolver: Arc<Convolver>) -> Result<(), String> {
        let ctx = Arc::new(RenderContext::new(convolver, self.sample_rate));
        let client = Arc::as_ptr(&ctx).cast_mut().cast::<c_void>();
        self.context = Some(ctx);
        // SAFETY: the context stays alive in `self` until the IOProc has been destroyed.
        let result = unsafe {
            check(
                AudioDeviceCreateIOProcID(self.aggregate, Some(io_proc), client, NonNull::from(&mut self.proc_id)),
                "Creating IOProc",
            )
            .and_then(|_| check(AudioDeviceStart(self.aggregate, self.proc_id), "Starting audio device"))
        };
        match &result {
            Ok(()) => log::notice(Channel::Pipeline, "IO started"),
            Err(e) => {
                log::error(Channel::Pipeline, &format!("start failed: {e}"));
                self.stop();
            }
        }
        result
    }

    /// The running side: the convolver and its timing figures.
    pub fn context(&self) -> Option<&Arc<RenderContext>> {
        self.context.as_ref()
    }
    pub fn convolver(&self) -> Option<&Arc<Convolver>> {
        self.context.as_ref().map(|c| &c.convolver)
    }
    pub fn overloads(&self) -> usize {
        self.overloads.load(Relaxed)
    }

    /// False once Core Audio has torn down our process tap (it then no longer answers its format).
    pub fn tap_is_alive(&self) -> bool {
        self.tap == UNKNOWN || tap_format(self.tap).is_some()
    }

    pub fn stop(&mut self) {
        self.listeners.clear();
        // SAFETY: each object was created by this pipeline and is destroyed once.
        unsafe {
            if self.proc_id.is_some() {
                AudioDeviceStop(self.aggregate, self.proc_id);
                AudioDeviceDestroyIOProcID(self.aggregate, self.proc_id);
                self.proc_id = None;
            }
            if self.aggregate != UNKNOWN {
                AudioHardwareDestroyAggregateDevice(self.aggregate);
                self.aggregate = UNKNOWN;
            }
            if self.tap != UNKNOWN {
                AudioHardwareDestroyProcessTap(self.tap);
                self.tap = UNKNOWN;
            }
        }
        self.context = None; // the IOProc is stopped and destroyed, so nothing references it any more
    }
}

impl Drop for Pipeline {
    fn drop(&mut self) {
        self.stop()
    }
}

fn tap_format(tap: ObjectId) -> Option<AudioStreamBasicDescription> {
    ca::get(tap, kAudioTapPropertyFormat, GLOBAL, ca::NO_FORMAT)
}

/// Global stereo tap of everything except `excluded`, muting the originals. Returns the tap, its UID and its format.
fn create_tap(excluded: &[ObjectId]) -> Result<(ObjectId, String, AudioStreamBasicDescription), String> {
    let excluded: Vec<_> = excluded.iter().map(|id| NSNumber::new_u32(*id)).collect();
    // SAFETY: CATapDescription's documented initialiser and properties (macOS 14.2+).
    let desc: Retained<CATapDescription> = unsafe {
        let d: Allocated<CATapDescription> = msg_send![class!(CATapDescription), alloc];
        let d: Retained<CATapDescription> =
            msg_send![d, initStereoGlobalTapButExcludeProcesses: &*NSArray::from_retained_slice(&excluded)];
        let _: () = msg_send![&d, setName: &*NSString::from_str("BRIR Convolver Tap")];
        let _: () = msg_send![&d, setPrivate: true];
        let _: () = msg_send![&d, setMuteBehavior: 2isize]; // CATapMutedWhenTapped
        d
    };
    // Right after the previous tap is destroyed, Core Audio often hands back a tap that isn't ready yet
    // (object 0 / no format). Retry briefly in place rather than failing the whole start.
    let mut last_status = 0;
    for attempt in 1..=6 {
        let uuid = NSUUID::new();
        let mut tap = UNKNOWN;
        // SAFETY: as above.
        unsafe {
            let _: () = msg_send![&desc, setUUID: &*uuid];
            last_status = AudioHardwareCreateProcessTap(Some(&desc), &mut tap);
        }
        if last_status == 0 && tap != UNKNOWN {
            if let Some(f) = tap_format(tap) {
                if attempt > 1 {
                    log::notice(Channel::Pipeline, &format!("tap ready on attempt {attempt}"));
                }
                return Ok((tap, uuid.UUIDString().to_string(), f));
            }
        }
        if tap != UNKNOWN {
            // SAFETY: just created.
            unsafe { AudioHardwareDestroyProcessTap(tap) };
        }
        log::notice(
            Channel::Pipeline,
            &format!("tap not ready (attempt {attempt}, status {last_status}); retrying in 0.2 s"),
        );
        std::thread::sleep(std::time::Duration::from_millis(200));
    }
    check(last_status, "Creating system audio tap")?;
    Err("Core Audio created the system audio tap but wouldn't report its format, so there's nothing to capture. This \
         usually means macOS isn't letting BRIR Convolver record system audio: check System Settings → Privacy & Security \
         → Screen & System Audio Recording (the System Audio Recording Only list). Rebuilding the app can reset this \
         permission; if it's listed, remove it and turn convolution off and on to be asked again."
        .into())
}

/// Everything the realtime thread touches, and the figures it reports. No locks, no allocation.
pub struct RenderContext {
    pub convolver: Arc<Convolver>,
    pub sample_rate: f64,
    ticks_to_seconds: f64,
    pub cpu_load: Shared,
    pub callbacks: AtomicU64,
    /// Callbacks with no output buffer (or no data in it): Core Audio ran us but there was nowhere to play.
    pub no_output_callbacks: AtomicU64,
    /// Frames between the input time and the output time inside our IOProc (measured from HAL timestamps).
    pub io_frames: Shared,
    /// Compute time per IOProc callback (seconds): smoothed average, worst since last read, and the deadline.
    pub compute_avg: Shared,
    pub compute_max: Shared,
    pub compute_budget: Shared,
    pub last_frames: AtomicUsize,
    /// Callbacks where the capture side delivered fewer frames than the output needed.
    pub starved_callbacks: AtomicU64,

    // Timing health, read (and the min/max reset) by the UI thread every couple of seconds.
    pub input: SideTiming,
    pub output: SideTiming,
    /// Callbacks whose processing took longer than the time available.
    pub overruns: AtomicU64,
    /// Worst callback compute time (s) since the health log last read it.
    pub compute_worst: Shared,
    /// Where each captured channel is in the current callback's buffers. Audio thread only.
    sources: UnsafeCell<(Vec<*const f32>, Vec<usize>)>,
}

/// Timestamps of the capture or the playback side.
pub struct SideTiming {
    /// Callbacks whose sample time didn't continue from the previous callback.
    pub jumps: AtomicU64,
    /// Rate scalars reported by Core Audio (actual ÷ nominal sample rate) since the last reset.
    pub rate_min: Shared,
    pub rate_max: Shared,
    /// Latest sample/host times, to measure the real rate of this side between two UI reads.
    pub sample_now: Shared,
    pub host_now: AtomicU64,
    last_sample: Shared,
}

impl SideTiming {
    fn new() -> Self {
        let t = SideTiming {
            jumps: AtomicU64::new(0),
            rate_min: Shared::default(),
            rate_max: Shared::default(),
            sample_now: Shared::default(),
            host_now: AtomicU64::new(0),
            last_sample: Shared::default(),
        };
        t.last_sample.set(-1.0);
        t.reset_rates();
        t
    }
    pub fn reset_rates(&self) {
        self.rate_min.set(10.0);
        self.rate_max.set(0.0);
    }
    fn update(&self, t: &AudioTimeStamp, last_frames: usize) {
        if !t.mFlags.contains(AudioTimeStampFlags::SampleTimeValid) {
            return;
        }
        let last = self.last_sample.get();
        if last >= 0.0 && (t.mSampleTime - (last + last_frames as f64)).abs() > 0.5 {
            self.jumps.fetch_add(1, Relaxed);
        }
        self.last_sample.set(t.mSampleTime);
        self.sample_now.set(t.mSampleTime);
        if t.mFlags.contains(AudioTimeStampFlags::HostTimeValid) {
            self.host_now.store(t.mHostTime, Relaxed);
        }
        if t.mFlags.contains(AudioTimeStampFlags::RateScalarValid) {
            self.rate_min.set(self.rate_min.get().min(t.mRateScalar));
            self.rate_max.set(self.rate_max.get().max(t.mRateScalar));
        }
    }
}

// SAFETY: `sources` is used only by the one thread Core Audio runs the IOProc on; everything else is atomic.
unsafe impl Send for RenderContext {}
unsafe impl Sync for RenderContext {}

#[repr(C)]
#[derive(Default)]
struct Timebase {
    numer: u32,
    denom: u32,
}
extern "C" {
    fn mach_absolute_time() -> u64;
    fn mach_timebase_info(info: *mut Timebase) -> i32;
}
pub fn ticks_to_seconds() -> f64 {
    let mut tb = Timebase::default();
    // SAFETY: fills in the struct.
    unsafe { mach_timebase_info(&mut tb) };
    tb.numer as f64 / tb.denom as f64 * 1e-9
}

static SILENCE: f32 = 0.0;

impl RenderContext {
    pub fn new(convolver: Arc<Convolver>, sample_rate: f64) -> Self {
        let channels = convolver.input_channels;
        RenderContext {
            convolver,
            sample_rate,
            ticks_to_seconds: ticks_to_seconds(),
            cpu_load: Shared::default(),
            callbacks: AtomicU64::new(0),
            no_output_callbacks: AtomicU64::new(0),
            io_frames: Shared::default(),
            compute_avg: Shared::default(),
            compute_max: Shared::default(),
            compute_budget: Shared::default(),
            last_frames: AtomicUsize::new(0),
            starved_callbacks: AtomicU64::new(0),
            input: SideTiming::new(),
            output: SideTiming::new(),
            overruns: AtomicU64::new(0),
            compute_worst: Shared::default(),
            sources: UnsafeCell::new((vec![&raw const SILENCE; channels], vec![0; channels])),
        }
    }

    /// # Safety
    /// Only Core Audio's IO thread may call this, with the arguments of an IOProc.
    unsafe fn render(
        &self,
        ins: &[AudioBuffer],
        outs: &[AudioBuffer],
        in_time: &AudioTimeStamp,
        out_time: &AudioTimeStamp,
    ) {
        // SAFETY: no preconditions.
        let t0 = unsafe { mach_absolute_time() };
        // Every callback counts, so the watchdog never mistakes "no output buffer" for "IO stopped".
        self.callbacks.fetch_add(1, Relaxed);
        let valid = AudioTimeStampFlags::SampleTimeValid;
        if in_time.mFlags.contains(valid) && out_time.mFlags.contains(valid) {
            let d = out_time.mSampleTime - in_time.mSampleTime;
            if d > 0.0 && d < self.sample_rate {
                smooth(&self.io_frames, d);
            }
        }
        let last_frames = self.last_frames.load(Relaxed);
        self.input.update(in_time, last_frames);
        self.output.update(out_time, last_frames);

        // Zero every output channel first; we then fill channels 1 & 2.
        for b in outs.iter().filter(|b| !b.mData.is_null()) {
            // SAFETY: Core Audio's buffer of this many bytes.
            unsafe { std::ptr::write_bytes(b.mData.cast::<u8>(), 0, b.mDataByteSize as usize) };
        }

        // Destination: first two channels of the output device.
        let Some(out0) = outs.first().filter(|b| !b.mData.is_null()) else {
            self.no_output_callbacks.fetch_add(1, Relaxed);
            return;
        };
        let o0 = out0.mData.cast::<f32>();
        let out_ch = out0.mNumberChannels.max(1) as usize;
        let frames = out0.mDataByteSize as usize / (4 * out_ch);
        let (o1, out_stride) = if out_ch >= 2 {
            (o0.wrapping_add(1), out_ch)
        } else {
            // The second channel must have room for as many frames as the first, which decides how many are written.
            match outs.get(1).filter(|b| !b.mData.is_null() && b.mDataByteSize >= out0.mDataByteSize) {
                Some(b) => (b.mData.cast(), 1),
                None => (o0, 1), // mono device: R overwrites L; acceptable edge case
            }
        };

        // Source: the captured channels (tap streams or the input device's streams) come after any input
        // streams of the output device, so take the last `channels` channels of the input buffer list.
        // SAFETY: only this thread uses `sources`.
        let (ptrs, strides) = unsafe { &mut *self.sources.get() };
        let channels = ptrs.len();
        let total: usize = ins.iter().map(|b| b.mNumberChannels as usize).sum();
        let mut in_frames = None;
        let mut g = channels as i64 - total as i64; // our index of the buffer's first channel
        // Channels that turn out to be missing read silence.
        ptrs.fill(&raw const SILENCE);
        strides.fill(0);
        for b in ins {
            let nch = b.mNumberChannels as usize;
            if nch > 0 && g + nch as i64 > 0 && !b.mData.is_null() {
                let n = b.mDataByteSize as usize / (4 * nch);
                in_frames = Some(in_frames.map_or(n, |m: usize| m.min(n)));
                for c in 0..nch {
                    if let Ok(k) = usize::try_from(g + c as i64) {
                        (ptrs[k], strides[k]) = (b.mData.cast::<f32>().cast_const().wrapping_add(c), nch);
                    }
                }
            }
            g += nch as i64;
        }
        // If the capture side delivered less than a full buffer, play this cycle on silent input rather than
        // skipping it, so the output (and the surround test) keeps running.
        if in_frames.is_some_and(|n| n < frames) {
            ptrs.fill(&raw const SILENCE);
            strides.fill(0);
            self.starved_callbacks.fetch_add(1, Relaxed);
        }
        if frames == 0 {
            return;
        }
        // SAFETY: every source holds at least `frames` frames (or is the silence constant), and so do the outputs.
        unsafe { self.convolver.process(ptrs, strides, [o0, o1], out_stride, frames) };

        // SAFETY: no preconditions.
        let elapsed = (unsafe { mach_absolute_time() } - t0) as f64 * self.ticks_to_seconds;
        let budget = frames as f64 / self.sample_rate;
        self.cpu_load.set(self.cpu_load.get() + (elapsed / budget - self.cpu_load.get()) * 0.05);
        smooth(&self.compute_avg, elapsed);
        if elapsed > self.compute_max.get() {
            self.compute_max.set(elapsed);
        }
        if elapsed > budget {
            self.overruns.fetch_add(1, Relaxed);
        }
        if elapsed > self.compute_worst.get() {
            self.compute_worst.set(elapsed);
        }
        self.compute_budget.set(budget);
        self.last_frames.store(frames, Relaxed);
    }
}

/// Exponential average that starts from its first value.
fn smooth(avg: &Shared, v: f64) {
    let a = avg.get();
    avg.set(if a == 0.0 { v } else { a + (v - a) * 0.05 });
}

unsafe extern "C-unwind" fn io_proc(
    _device: AudioObjectID,
    _now: NonNull<AudioTimeStamp>,
    input: NonNull<AudioBufferList>,
    input_time: NonNull<AudioTimeStamp>,
    output: NonNull<AudioBufferList>,
    output_time: NonNull<AudioTimeStamp>,
    client: *mut c_void,
) -> i32 {
    // SAFETY: `client` is the context of the pipeline that installed this IOProc; the rest is Core Audio's.
    unsafe {
        let ctx = &*client.cast::<RenderContext>();
        ctx.render(buffers(input.as_ptr()), buffers(output.as_ptr()), input_time.as_ref(), output_time.as_ref());
    }
    0
}
