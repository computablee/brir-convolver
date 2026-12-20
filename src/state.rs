//! The app's settings and live state, and the lifecycle of the audio pipeline. Main thread only: reach it through
//! [`with`] (read) and [`act`] (change, then refresh the windows).

use crate::analysis::IrAnalysis;
use crate::brir::{self, *};
use crate::ca::{self, DeviceInfo, Listener, ObjectId};
use crate::camera;
use crate::convolver::{default_ceiling, Convolver};
use crate::defaults;
use crate::head::RawPose;
use crate::head_tracking::HeadTracking;
use crate::log::{self, Channel};
use crate::main_queue::{in_background, on_main, on_main_after};
use crate::pipeline::{ticks_to_seconds, Config, Pipeline, RenderContext};
use crate::surround_test;
use crate::virtual_device;
use crate::wav::WavFile;
use block2::RcBlock;
use dispatch2::{DispatchQoS, DispatchQueue, DispatchQueueAttr, DispatchRetained};
use objc2::rc::Retained;
use objc2_av_foundation::AVAuthorizationStatus;
use objc2_core_audio::*;
use objc2_foundation::{NSRunLoop, NSRunLoopCommonModes, NSTimer};
use objc2_service_management::{SMAppService, SMAppServiceStatus};
use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering::Relaxed;
use std::sync::Arc;
use std::time::{Duration, Instant};

thread_local! {
    static STATE: RefCell<Option<AppState>> = const { RefCell::new(None) };
}

/// Read the state. Must not be called from inside `act`.
pub fn with<R>(f: impl FnOnce(&AppState) -> R) -> R {
    STATE.with_borrow(|s| f(s.as_ref().expect("state not loaded")))
}

/// Change the state now, or as soon as the change being made at the moment is finished; then refresh the windows.
pub fn act(f: impl FnOnce(&mut AppState) + Send + 'static) {
    act_then(f, crate::ui::changed)
}
fn act_then(f: impl FnOnce(&mut AppState) + Send + 'static, then: fn()) {
    STATE.with(|cell| match cell.try_borrow_mut() {
        Ok(mut s) => {
            if let Some(s) = s.as_mut() {
                f(s);
                then();
            }
        }
        Err(_) => on_main(move || act_then(f, then)),
    })
}

/// Load the saved settings and BRIR, and start convolving if it was on.
pub fn launch() {
    STATE.with_borrow_mut(|s| s.insert(AppState::load()).begin());
    crate::ui::changed();
}

/// Tear down the tap so other apps are unmuted immediately, and put the macOS output back.
pub fn quit() {
    STATE.with(|cell| {
        if let Ok(mut s) = cell.try_borrow_mut() {
            if let Some(s) = s.as_mut() {
                s.stop(true);
                s.restore_default_output();
            }
        }
    })
}

pub fn pose_received(r: Option<RawPose>) {
    act_then(move |s| s.head.ingest(r), crate::ui::readings_changed)
}

/// Run `f` on the main thread every `interval` seconds until the timer is invalidated. Registered for the common
/// run-loop modes, not just the default one: while a button is held (hold-to-solo, A/B), AppKit tracks the mouse in
/// its own mode, and a default-mode timer would stop firing, freezing the meters and latency readout.
pub fn every(interval: f64, tolerance: f64, f: fn()) -> Retained<NSTimer> {
    let block = RcBlock::new(move |_| f());
    // SAFETY: scheduled on, and so called on, the main thread.
    unsafe {
        let t = NSTimer::timerWithTimeInterval_repeats_block(interval, true, &block);
        t.setTolerance(tolerance);
        NSRunLoop::mainRunLoop().addTimer_forMode(&t, NSRunLoopCommonModes);
        t
    }
}

const LFE_OFF: f64 = -1000.0;
pub const LFE_CHOICES: [Option<f64>; 8] =
    [None, Some(-10.0), Some(-6.0), Some(-3.0), Some(0.0), Some(3.0), Some(6.0), Some(10.0)];
pub const BLOCK_SIZES: [usize; 6] = [64, 128, 256, 512, 1024, 2048];
/// `output_uid` for "whatever the macOS output is".
pub const SYSTEM_DEFAULT: &str = "";

const RESTORE_OUTPUT: &str = "restoreOutputUID";
const PREAMP: &str = "adaptivePreampDB";

const ACTIVITY_THRESHOLD_DB: f64 = -70.0;
const METER_RATE: f64 = 15.0;
/// 20 s.
const ACTIVITY_HOLD_TICKS: i64 = 300;
const NEVER: i64 = i64::MIN / 2;

#[derive(Clone, PartialEq, Default)]
pub struct Meters {
    pub out: [f64; 2],
    /// Level of each captured channel (dBFS, peak hold), in capture order.
    pub inputs: Vec<f64>,
    pub clips: usize,
    pub non_finite_input: usize,
    pub callbacks: u64,
    pub starved: u64,
    pub cpu: f64,
    /// What this app adds: Core Audio capture→output plus the convolver partition.
    pub added_delay_ms: f64,
    pub io_ms: f64,
    pub partition_ms: f64,
    /// Output device's self-reported latency (not added by this app).
    pub downstream_ms: f64,
    /// DSP time per audio callback (average).
    pub compute_avg_ms: f64,
    /// Worst callback, decaying peak hold.
    pub compute_max_ms: f64,
    /// Time available per callback (callback frames / sample rate).
    pub budget_ms: f64,
    pub callback_frames: usize,
}
impl Meters {
    fn new() -> Self {
        Meters { out: [-120.0; 2], ..Default::default() }
    }
}

/// The realtime side's counters at a health check.
struct Health {
    input: (f64, u64),
    output: (f64, u64),
    callbacks: u64,
    starved: u64,
    overruns: u64,
    jumps: (u64, u64),
    no_output: u64,
}
impl Health {
    fn read(r: &RenderContext) -> Self {
        Health {
            input: (r.input.sample_now.get(), r.input.host_now.load(Relaxed)),
            output: (r.output.sample_now.get(), r.output.host_now.load(Relaxed)),
            callbacks: r.callbacks.load(Relaxed),
            starved: r.starved_callbacks.load(Relaxed),
            overruns: r.overruns.load(Relaxed),
            jumps: (r.input.jumps.load(Relaxed), r.output.jumps.load(Relaxed)),
            no_output: r.no_output_callbacks.load(Relaxed),
        }
    }
}

/// Processes the system tap leaves out.
#[derive(Default)]
struct Exclusions {
    ids: BTreeSet<ObjectId>,
    names: Vec<String>,
}

pub struct AppState {
    // Persisted settings
    pub ir_path: String,
    pub channel_order: ChannelOrder,
    /// Speaker order of 16-channel BRIR files.
    pub multichannel_mapping: SpeakerOrder,
    pub output_uid: String,
    /// Capture device UID; "" = system audio via the stereo process tap.
    pub input_uid: String,
    /// Channel order of the capture device; None = automatic (the device's speaker configuration).
    pub input_layout: Option<SpeakerOrder>,
    /// Level of LFE input channels in dB; None = LFE discarded.
    pub lfe_gain_db: Option<f64>,
    /// Adaptive preamp (dB, ≤ 0): starts at 0 dB and only ever drops, by the least needed to avoid clipping.
    /// Follows the audio thread's value; persisted so a restart doesn't jump back up in level.
    pub preamp_db: f64,
    pub preamp_reductions: usize,
    pub enabled: bool,
    /// Use the bundled BRIR Convolver Surround device automatically while a multichannel BRIR is loaded.
    pub use_virtual_device: bool,
    /// Speaker positions used with directional BRIR folders.
    speaker_positions: BTreeMap<Speaker, Direction>,
    /// Stock sound used by the surround test.
    pub test_sound: String,
    pub bypass: bool,
    pub block_size: usize,
    pub drift_compensation: bool,
    pub extra_exclusions: String,

    // Momentary controls
    /// While set, only this captured channel is played.
    pub solo_channel: Option<usize>,
    /// While true, output is the dry signal with the preamp applied.
    pub ab_held: bool,

    // Live state
    pub ir_info: String,
    pub ir_error: Option<String>,
    pub ir_channels: usize,
    pub available_pairs: Vec<SpeakerPair>,
    pub devices: Vec<DeviceInfo>,
    pub input_devices: Vec<DeviceInfo>,
    pub status: String,
    pub running: bool,
    pub last_error: Option<String>,
    pub excluded_names: Vec<String>,
    pub detail: String,
    pub routing_info: String,
    /// Short label for each captured channel (FL, FR, FC, … or the channel number if unused).
    pub input_labels: Vec<String>,
    /// Which channels carried signal recently, and the format that implies, e.g. "FL FR FC LFE SL SR → 5.1".
    pub receiving_summary: String,
    /// Explanation shown when the system tap hears nothing although Apple Music is playing.
    pub capture_hint: Option<String>,
    silent_while_music_plays: usize,
    pub meters: Meters,
    /// Set when switching to the surround device had to stop (a loop or an output tug-of-war).
    pub surround_suspended: bool,
    /// True while the surround device is the macOS output and the convolver captures from it.
    surround_active: bool,
    pub test_playing: bool,
    pub test_speaker: Option<Speaker>,
    /// Directions chosen for each speaker of a directional folder (for display).
    pub chosen_directions: Vec<String>,
    pub launch_at_login: bool,
    pub head: HeadTracking,

    // Analysis window
    /// Which speaker pair it shows.
    pub analysis_pair: SpeakerPair,
    pub analysis: Option<Arc<IrAnalysis>>,
    pub analysis_id: usize,
    pub analyzing: bool,
    /// The window is open. The analysis is only worked out, and kept, while it is.
    analysis_wanted: bool,

    virtual_device: Option<ObjectId>,
    source_ir: Option<Arc<BrirSet>>,
    /// The loaded directional folder (head tracking swaps BRIRs from it).
    directional_folder: Option<DirectionalFolder>,
    /// The BRIR at each sample rate needed so far, by the rate's bits.
    ir_cache: HashMap<u64, Arc<BrirSet>>,
    /// Counts position changes, so that only the last of a quick series reloads the folder.
    positions_change: usize,

    pipeline: Option<Pipeline>,
    /// Where capture paths are prepared (Core Audio calls that can block), one at a time.
    pipeline_queue: DispatchRetained<DispatchQueue>,
    current_exclusions: BTreeSet<ObjectId>,
    observed_device: ObjectId,
    rate_listener: Option<Listener>,
    _system_listeners: Vec<Listener>,
    /// Counts restart requests; only the latest one is carried out.
    restart_request: usize,
    /// Bumped by every stop (and so every start): a capture path still being prepared for an older one is discarded.
    start_generation: usize,
    /// Consecutive failed starts, for retry back-off (reset on success).
    failed_starts: usize,
    /// When the watchdog last rebuilt the capture path (the last minute's worth), for backing off.
    watchdog_restarts: Vec<Instant>,
    reclaims: Vec<Instant>,
    health: Option<Health>,

    meter_timer: Option<Retained<NSTimer>>,
    meter_ticks: i64,
    input_roles: Vec<InputRole>,
    /// Meter tick at which each captured channel last exceeded the activity threshold.
    last_active_tick: Vec<i64>,
    test_segments: Vec<(Speaker, usize)>,
}

/// Keep the times within the last `seconds`, and add now.
fn note_time(times: &mut Vec<Instant>, seconds: u64) -> usize {
    times.retain(|t| t.elapsed() < Duration::from_secs(seconds));
    times.push(Instant::now());
    times.len()
}

impl AppState {
    fn load() -> Self {
        let text = |key| defaults::string(key).unwrap_or_default();
        let lfe = defaults::f64("lfeGainDB").unwrap_or(0.0);
        let mut speaker_positions = BTreeMap::new();
        if let Some(d) = defaults::json("speakerPositions") {
            for sp in Speaker::ALL {
                let dir = d.objectForKey(&objc2_foundation::NSString::from_str(sp.id()));
                let Some(dir) = dir.and_then(|v| defaults::as_json(&v)) else { continue };
                let angle = |key| defaults::json_f64(&dir, key).map(|v| v as i64);
                if let (Some(e), Some(a)) = (angle("elevation"), angle("azimuth")) {
                    speaker_positions.insert(sp, Direction::new(e, a));
                }
            }
        }
        let attr = DispatchQueueAttr::with_qos_class(None, DispatchQoS::UserInitiated, 0);
        AppState {
            ir_path: text("irPath"),
            channel_order: ChannelOrder::from_id(&text("channelOrder")).unwrap_or(ChannelOrder::InputMajor),
            multichannel_mapping: SpeakerOrder::from_id(&text("multichannelMapping"))
                .unwrap_or(SpeakerOrder::ALL[0]),
            output_uid: text("outputUID"),
            input_uid: text("inputUID"),
            input_layout: SpeakerOrder::from_id(&text("inputLayout")),
            lfe_gain_db: (lfe > LFE_OFF).then_some(lfe),
            preamp_db: defaults::f64(PREAMP).unwrap_or(0.0).min(0.0),
            preamp_reductions: 0,
            enabled: defaults::bool("enabled").unwrap_or(false),
            use_virtual_device: defaults::bool("useVirtualDevice").unwrap_or(true),
            speaker_positions,
            test_sound: defaults::string("testSound").unwrap_or("Funk".into()),
            bypass: defaults::bool("bypass").unwrap_or(false),
            block_size: defaults::usize("blockSize").unwrap_or(256),
            drift_compensation: defaults::bool("driftCompensation").unwrap_or(true),
            extra_exclusions: text("extraExclusions"),
            solo_channel: None,
            ab_held: false,
            ir_info: "No BRIR loaded".into(),
            ir_error: None,
            ir_channels: 0,
            available_pairs: vec![],
            devices: vec![],
            input_devices: vec![],
            status: "Stopped".into(),
            running: false,
            last_error: None,
            excluded_names: vec![],
            detail: String::new(),
            routing_info: String::new(),
            input_labels: vec![],
            receiving_summary: String::new(),
            capture_hint: None,
            silent_while_music_plays: 0,
            meters: Meters::new(),
            surround_suspended: false,
            surround_active: false,
            test_playing: false,
            test_speaker: None,
            chosen_directions: vec![],
            launch_at_login: false,
            head: HeadTracking::new(),
            analysis_pair: SpeakerPair::ALL[0],
            analysis: None,
            analysis_id: 0,
            analyzing: false,
            analysis_wanted: false,
            virtual_device: None,
            source_ir: None,
            directional_folder: None,
            ir_cache: HashMap::new(),
            positions_change: 0,
            pipeline: None,
            pipeline_queue: DispatchQueue::new("com.phil.brirconvolver.pipeline", Some(&attr)),
            current_exclusions: BTreeSet::new(),
            observed_device: 0,
            rate_listener: None,
            _system_listeners: vec![],
            restart_request: 0,
            start_generation: 0,
            failed_starts: 0,
            watchdog_restarts: vec![],
            reclaims: vec![],
            health: None,
            meter_timer: None,
            meter_ticks: 0,
            input_roles: vec![],
            last_active_tick: vec![],
            test_segments: vec![],
        }
    }

    fn begin(&mut self) {
        self.refresh_devices();
        self.install_system_listeners();
        if !self.ir_path.is_empty() {
            self.load_ir(Path::new(&self.ir_path.clone()), true);
        }
        if self.enabled {
            self.start();
        }
    }

    // MARK: Settings

    pub fn set_channel_order(&mut self, v: ChannelOrder) {
        self.channel_order = v;
        defaults::set_string("channelOrder", v.id());
        self.reload_ir();
    }
    pub fn set_multichannel_mapping(&mut self, v: SpeakerOrder) {
        self.multichannel_mapping = v;
        defaults::set_string("multichannelMapping", v.id());
        self.reload_ir();
    }
    pub fn set_output(&mut self, uid: String) {
        defaults::set_string("outputUID", &uid);
        self.output_uid = uid;
        self.restart_if_running();
    }
    pub fn set_input(&mut self, uid: String) {
        defaults::set_string("inputUID", &uid);
        self.input_uid = uid;
        self.restart_if_running();
    }
    pub fn set_input_layout(&mut self, v: Option<SpeakerOrder>) {
        self.input_layout = v;
        defaults::set_string("inputLayout", v.map_or("", SpeakerOrder::id));
        self.restart_if_running();
    }
    pub fn set_lfe_gain(&mut self, v: Option<f64>) {
        self.lfe_gain_db = v;
        defaults::set_f64("lfeGainDB", v.unwrap_or(LFE_OFF));
        self.restart_if_running();
    }
    pub fn set_enabled(&mut self, on: bool) {
        self.enabled = on;
        defaults::set_bool("enabled", on);
        if on {
            self.start()
        } else {
            self.stop(false);
            self.restore_default_output()
        }
    }
    pub fn set_use_virtual_device(&mut self, on: bool) {
        self.use_virtual_device = on;
        defaults::set_bool("useVirtualDevice", on);
        self.surround_suspended = false;
        self.restart_if_running();
    }
    pub fn set_test_sound(&mut self, v: String) {
        defaults::set_string("testSound", &v);
        self.test_sound = v;
    }
    pub fn set_bypass(&mut self, on: bool) {
        self.bypass = on;
        defaults::set_bool("bypass", on);
        if let Some(c) = self.convolver() {
            c.set_bypass(on)
        }
    }
    pub fn set_solo(&mut self, ch: Option<usize>) {
        self.solo_channel = ch;
        if let Some(c) = self.convolver() {
            c.set_solo(ch)
        }
    }
    pub fn set_ab_held(&mut self, held: bool) {
        self.ab_held = held;
        if let Some(c) = self.convolver() {
            c.set_ab_hold(held)
        }
    }
    pub fn set_block_size(&mut self, v: usize) {
        self.block_size = v;
        defaults::set_usize("blockSize", v);
        self.restart_if_running();
    }
    pub fn set_drift_compensation(&mut self, on: bool) {
        self.drift_compensation = on;
        defaults::set_bool("driftCompensation", on);
        self.restart_if_running();
    }
    pub fn set_extra_exclusions(&mut self, v: String) {
        defaults::set_string("extraExclusions", &v);
        self.extra_exclusions = v;
    }
    pub fn set_analysis_pair(&mut self, v: SpeakerPair) {
        self.analysis_pair = v;
        self.analyze();
    }
    fn set_preamp(&mut self, v: f64) {
        self.preamp_db = v;
        defaults::set_f64(PREAMP, v);
    }

    // MARK: What's in use

    /// Whether the next start should use the surround device.
    pub fn wants_surround(&self) -> bool {
        self.enabled
            && self.use_virtual_device
            && !self.surround_suspended
            && self.virtual_device.is_some()
            && self.source_ir.as_ref().is_some_and(|ir| ir.speakers.len() > 2)
    }
    /// Capture device actually used: the surround device in surround mode, else the chosen one (None = system tap).
    fn effective_input(&self) -> Option<&str> {
        if self.wants_surround() {
            Some(virtual_device::UID)
        } else {
            Some(self.input_uid.as_str()).filter(|u| !u.is_empty())
        }
    }
    pub fn using_system_tap(&self) -> bool {
        self.effective_input().is_none()
    }
    pub fn virtual_device_installed(&self) -> bool {
        self.virtual_device.is_some()
    }
    pub fn is_directional_folder(&self) -> bool {
        self.directional_folder.is_some()
    }
    fn convolver(&self) -> Option<&Arc<Convolver>> {
        self.pipeline.as_ref()?.convolver()
    }

    // MARK: IR

    /// Load a BRIR file. A different file starts the adaptive preamp again from 0 dB.
    pub fn load_ir(&mut self, path: &Path, keep_preamp: bool) {
        if let Err(e) = self.try_load_ir(path, keep_preamp) {
            self.ir_error = Some(e);
            self.source_ir = None;
            self.ir_channels = 0;
            self.available_pairs.clear();
            self.directional_folder = None;
            self.head.set_available(false);
            self.chosen_directions.clear();
            self.ir_info = "No BRIR loaded".into();
            self.stop(true);
        }
    }

    fn try_load_ir(&mut self, path: &Path, keep_preamp: bool) -> Result<(), String> {
        let ir;
        let mut bits = String::new();
        if path.is_dir() {
            let folder = DirectionalFolder::open(path)?;
            ir = BrirSet::from_folder(&folder, &self.speaker_positions)?;
            self.directional_folder = Some(folder);
            self.ir_channels = 0;
        } else {
            let wav = WavFile::open(path)?;
            bits = format!("{}-bit {}, ", wav.bits_per_sample, if wav.is_float { "float" } else { "PCM" });
            let channels = wav.channel_count();
            let rate = wav.sample_rate;
            ir = BrirSet::from_channels(wav.channels, rate, self.channel_order, self.multichannel_mapping)?;
            self.directional_folder = None;
            self.ir_channels = channels;
        }
        self.head.set_available(self.is_directional_folder());
        self.ir_info = format!(
            "{} — {} ({}), {} Hz, {bits}{} samples ({:.0} ms)",
            file_name(path),
            ir.format,
            ir.speaker_list(),
            ir.sample_rate as i64,
            ir.len(),
            ir.len() as f64 / ir.sample_rate * 1000.0
        );
        self.chosen_directions = ir.chosen.clone();
        self.available_pairs = ir.available_pairs();
        if !self.available_pairs.contains(&self.analysis_pair) {
            self.analysis_pair = SpeakerPair::ALL[0];
        }
        let ir = Arc::new(ir);
        self.ir_cache = HashMap::from([(ir.sample_rate.to_bits(), ir.clone())]);
        self.source_ir = Some(ir);
        self.analyze();
        self.ir_error = None;
        let path = path.to_string_lossy();
        let is_new_file = path != self.ir_path;
        self.ir_path = path.into_owned();
        defaults::set_string("irPath", &self.ir_path);
        if !keep_preamp || is_new_file {
            self.reset_preamp();
        }
        self.restart_if_running();
        Ok(())
    }

    fn reload_ir(&mut self) {
        if !self.ir_path.is_empty() {
            self.load_ir(&PathBuf::from(&self.ir_path), true);
        }
    }

    /// The analysis window was opened or closed.
    pub fn want_analysis(&mut self, wanted: bool) {
        if wanted != self.analysis_wanted {
            self.analysis_wanted = wanted;
            self.analyze();
        }
    }

    fn analyze(&mut self) {
        if !self.analysis_wanted {
            self.analysis = None;
            self.analysis_id += 1;
            self.analyzing = false;
            return;
        }
        let Some(set) = &self.source_ir else { return };
        let Some(ir) = set.pair(self.analysis_pair).or_else(|| set.pair(SpeakerPair::ALL[0])) else { return };
        self.analysis_id += 1;
        self.analyzing = true;
        let id = self.analysis_id;
        in_background(move || {
            let a = Arc::new(IrAnalysis::compute(&ir));
            on_main(move || {
                act(move |s| {
                    if id == s.analysis_id {
                        s.analysis = Some(a);
                        s.analyzing = false;
                    }
                })
            });
        });
    }

    fn ir_at(&mut self, rate: f64) -> Option<Arc<BrirSet>> {
        let src = self.source_ir.as_ref()?;
        Some(self.ir_cache.entry(rate.to_bits()).or_insert_with(|| Arc::new(src.resampled(rate))).clone())
    }

    pub fn position(&self, s: Speaker) -> Direction {
        self.speaker_positions.get(&s).copied().unwrap_or(s.default_direction())
    }
    /// Move a speaker of a directional folder; the folder is re-read shortly after the last change.
    pub fn set_position(&mut self, s: Speaker, d: Direction) {
        self.speaker_positions.insert(s, d);
        self.positions_changed();
    }
    pub fn reset_positions(&mut self) {
        self.speaker_positions.clear();
        self.positions_changed();
    }

    fn positions_changed(&mut self) {
        use objc2_foundation::NSNumber;
        let entries: Vec<_> = self
            .speaker_positions
            .iter()
            .map(|(s, d)| {
                let (e, a) = (NSNumber::new_i64(d.elevation), NSNumber::new_i64(d.azimuth));
                (s.id(), defaults::json_object(&[("elevation", &e), ("azimuth", &a)]))
            })
            .collect();
        let entries: Vec<_> = entries.iter().map(|(k, v)| (*k, &***v as &objc2_foundation::NSObject)).collect();
        defaults::set_json("speakerPositions", &defaults::json_object(&entries));
        if !self.is_directional_folder() {
            return;
        }
        self.positions_change += 1;
        let change = self.positions_change;
        on_main_after(0.4, move || {
            act(move |s| {
                if change == s.positions_change {
                    s.reload_ir()
                }
            })
        });
    }

    /// Raise the adaptive preamp back to 0 dB; it drops again only as far as the audio requires.
    pub fn reset_preamp(&mut self) {
        self.set_preamp(0.0);
        self.preamp_reductions = 0;
        if let Some(c) = self.convolver() {
            c.request_gain_reset();
            c.params.reductions.set(0.0);
        }
    }
    pub fn reset_clips(&mut self) {
        if let Some(c) = self.convolver() {
            c.params.clips.set(0.0);
        }
    }

    /// Role of each captured channel.
    fn roles(&self, channels: usize) -> Vec<InputRole> {
        let Some(uid) = self.effective_input() else { return Routing::default_roles(channels) };
        // The layout may describe fewer or more channels than the device has.
        let pad = |mut roles: Vec<InputRole>| {
            roles.resize(channels, InputRole::Unused);
            roles
        };
        if let Some(manual) = self.input_layout {
            return pad(manual.speakers().into_iter().map(InputRole::Speaker).collect());
        }
        ca::device_for_uid(uid)
            .and_then(ca::speaker_labels)
            .and_then(|labels| ca::roles_for_labels(&labels))
            .map_or_else(|| Routing::default_roles(channels), pad)
    }

    // MARK: Devices & processes

    fn refresh_devices(&mut self) {
        self.devices = ca::output_devices();
        self.devices.retain(|d| d.uid != virtual_device::UID);
        self.input_devices = ca::input_devices();
        self.virtual_device = virtual_device::device_id();
    }

    /// Where convolved audio goes: the chosen device, else the macOS output — or, while the surround device
    /// is the macOS output, the device it replaced (e.g. GraphWorks EQ).
    fn resolved_output(&self) -> Option<(String, ObjectId)> {
        let connected = |uid: String| ca::device_for_uid(&uid).map(|d| (uid, d));
        if self.output_uid != SYSTEM_DEFAULT && self.output_uid != virtual_device::UID {
            if let Some(found) = connected(self.output_uid.clone()) {
                return Some(found);
            }
        }
        let uid = ca::default_output_device().and_then(ca::device_uid)?;
        if uid == virtual_device::UID {
            return defaults::string(RESTORE_OUTPUT).and_then(connected);
        }
        connected(uid)
    }

    fn exclusion_patterns(&self) -> Vec<String> {
        let extra = self.extra_exclusions.split([',', '\n']).map(|s| s.trim().to_lowercase());
        ["graphworks", "gweq"].map(String::from).into_iter().chain(extra.filter(|s| !s.is_empty())).collect()
    }

    /// Other apps whose audio must be left alone.
    fn excluded_apps(&self) -> Vec<ca::ProcessInfo> {
        let patterns = self.exclusion_patterns();
        let me = std::process::id() as i32;
        let mut apps = ca::process_objects();
        apps.retain(|p| {
            let hay = format!("{} {}", p.bundle_id, p.path).to_lowercase();
            p.pid != me && patterns.iter().any(|x| hay.contains(x))
        });
        apps
    }

    fn compute_exclusions(&self) -> Exclusions {
        let apps = self.excluded_apps();
        Exclusions {
            ids: apps.iter().map(|p| p.object_id).chain(ca::own_process_object()).collect(),
            names: apps.iter().map(|p| p.display_name()).collect(),
        }
    }
    pub fn apply_exclusion_changes(&mut self) {
        self.restart_if_running()
    }

    fn install_system_listeners(&mut self) {
        let listen = |selector, f: fn(&mut AppState)| Listener::new(ca::SYSTEM, selector, move || act(f));
        self._system_listeners = vec![
            listen(kAudioHardwarePropertyDefaultOutputDevice, AppState::default_output_changed),
            listen(kAudioHardwarePropertyDevices, AppState::device_list_changed),
            listen(kAudioHardwarePropertyProcessObjectList, AppState::process_list_changed),
        ];
    }

    fn default_output_changed(&mut self) {
        let current = ca::default_output_device();
        if self.surround_active {
            if let Some(cur) = current.filter(|_| current != self.virtual_device) {
                self.reclaim_default_output(cur);
            }
            return;
        }
        let name = current.and_then(ca::device_name).unwrap_or("none".into());
        log::notice(Channel::System, &format!("default output → {name}"));
        if self.output_uid == SYSTEM_DEFAULT {
            self.schedule_restart("default output changed", 0.25);
        }
    }

    fn device_list_changed(&mut self) {
        let had_surround_device = self.virtual_device.is_some();
        self.refresh_devices();
        log::notice(Channel::System, "device list changed");
        if had_surround_device != self.virtual_device.is_some() {
            return self.schedule_restart("surround device appeared/disappeared", 0.25);
        }
        if self.running && self.resolved_output().is_some_and(|(_, dev)| dev != self.observed_device) {
            self.schedule_restart("output device changed in the device list", 0.25);
        }
    }

    fn process_list_changed(&mut self) {
        if !self.running {
            return;
        }
        self.check_for_feedback_loop();
        if !self.using_system_tap() {
            return;
        }
        log::info(Channel::System, "audio process list changed");
        if self.compute_exclusions().ids != self.current_exclusions {
            self.schedule_restart("excluded processes changed", 0.25);
        }
    }

    // MARK: Surround device

    /// Make the surround device the macOS output, remembering what it replaces (e.g. GraphWorks EQ).
    fn claim_default_output(&self) {
        let Some(v) = self.virtual_device else { return };
        let current = ca::default_output_device();
        if current == Some(v) {
            return;
        }
        if let Some(uid) = current.and_then(ca::device_uid) {
            defaults::set_string(RESTORE_OUTPUT, &uid);
        }
        ca::set_default_output_device(v);
    }

    /// Put back the macOS output the surround device replaced.
    fn restore_default_output(&self) {
        let surround = self.virtual_device.or_else(virtual_device::device_id);
        if surround.is_some() && ca::default_output_device() == surround {
            if let Some(d) = defaults::string(RESTORE_OUTPUT).and_then(|u| ca::device_for_uid(&u)) {
                ca::set_default_output_device(d);
            }
        }
        defaults::remove(RESTORE_OUTPUT);
    }

    /// The macOS output changed away from the surround device while it was in use: treat the new device
    /// as where the convolved audio should go, and take the default back. If this keeps happening
    /// (another app insists on being the default), give up rather than fight.
    fn reclaim_default_output(&mut self, new_device: ObjectId) {
        if note_time(&mut self.reclaims, 5) > 4 {
            return self.suspend_surround(
                "Another app keeps changing the macOS output, so the surround device was turned off. Re-enable it under \
                 Input once that app leaves the output alone."
                    .into(),
            );
        }
        if let Some(uid) = ca::device_uid(new_device) {
            defaults::set_string(RESTORE_OUTPUT, &uid);
        }
        self.schedule_restart("macOS output changed away from the surround device", 0.25);
    }

    /// Feedback guard: an EQ app (GraphWorks EQ or anything on the exclusion list) playing *into* the surround
    /// device means its output follows the system default, which would loop our output back to our input.
    fn check_for_feedback_loop(&mut self) {
        let Some(v) = self.virtual_device.filter(|_| self.surround_active) else { return };
        let looping =
            self.excluded_apps().into_iter().find(|p| ca::process_output_devices(p.object_id).contains(&v));
        if let Some(p) = looping {
            self.suspend_surround(format!(
                "{} is sending its output to the system default, which is now the surround device; that would feed the \
                 convolved audio back into itself. Set its output to your DAC (not System Default), then re-enable the \
                 surround device under Input.",
                p.display_name()
            ));
        }
    }

    fn suspend_surround(&mut self, message: String) {
        self.surround_suspended = true;
        self.surround_active = false;
        self.reclaims.clear();
        log::error(Channel::Pipeline, &format!("surround suspended: {message}"));
        self.last_error = Some(message);
        self.restore_default_output();
        self.schedule_restart("surround suspended", 0.25);
    }

    pub fn resume_surround(&mut self) {
        self.surround_suspended = false;
        self.last_error = None;
        self.restart_if_running();
    }

    // MARK: Surround test

    /// Play the test sound from each virtual speaker in turn, through the convolver (live input is muted meanwhile).
    pub fn run_surround_test(&mut self) {
        let Some(rate) = self.convolver().filter(|_| self.running).map(|c| c.sample_rate) else { return };
        let Some(ir) = self.ir_at(rate) else { return };
        let sound = self.test_sound.clone();
        self.test_playing = true;
        self.test_speaker = None;
        in_background(move || {
            let result = surround_test::make(&sound, &ir);
            on_main(move || {
                act(move |s| match result {
                    Ok(plan) => {
                        s.test_playing = s.convolver().is_some_and(|c| c.start_test(plan.left, plan.right));
                        if s.test_playing {
                            s.test_segments = plan.segments;
                        }
                    }
                    Err(e) => {
                        s.test_playing = false;
                        s.last_error = Some(format!("Surround test: {e}"));
                    }
                })
            });
        });
    }
    pub fn stop_surround_test(&mut self) {
        if let Some(c) = self.convolver() {
            c.stop_test()
        }
    }

    // MARK: Lifecycle

    fn restart_if_running(&mut self) {
        self.schedule_restart("setting changed", 0.25)
    }

    fn schedule_restart(&mut self, reason: &str, delay: f64) {
        if !self.enabled {
            return;
        }
        let when = if delay > 0.25 { format!(" (in {delay:.0} s)") } else { String::new() };
        log::notice(Channel::Pipeline, &format!("restart requested: {reason}{when}"));
        self.restart_request += 1;
        let request = self.restart_request;
        on_main_after(delay, move || {
            act(move |s| {
                if request == s.restart_request {
                    s.start()
                }
            })
        });
    }

    /// Rebuild after the watchdog finds the capture path broken, waiting longer each time it keeps happening
    /// (0.25 s, then 2, 5 and 15 s within a minute) so a persistent problem doesn't become a rebuild loop.
    fn watchdog_restart(&mut self, reason: &str) {
        let times = note_time(&mut self.watchdog_restarts, 60);
        self.schedule_restart(reason, [0.25, 2.0, 5.0, 15.0][times.min(4) - 1]);
    }

    fn start(&mut self) {
        let format = self.source_ir.as_ref().map_or("none", |ir| &ir.format);
        log::notice(Channel::Pipeline, &format!("start (BRIR {format}, partition {})", self.block_size));
        self.stop(true);
        if !self.enabled {
            return;
        }
        if self.source_ir.is_none() {
            self.status = "Load a BRIR file to start".into();
            return;
        }
        let surround = self.wants_surround();
        if surround {
            self.claim_default_output()
        } else {
            self.restore_default_output()
        }
        self.surround_active = surround;
        let Some((output_uid, dev)) = self.resolved_output() else {
            self.status = if surround {
                format!("Choose an output under Output (the macOS output is now {})", virtual_device::NAME)
            } else {
                "No output device".into()
            };
            return;
        };
        // Never tap ourselves: that would feed our own output back into the convolver.
        if ca::own_process_object().is_none() {
            self.status = "Waiting for Core Audio…".into();
            return self.schedule_restart("own process object not available yet", 0.25);
        }
        // Reading an input device (the surround device or another loopback) counts as microphone access.
        // Without it macOS delivers silence rather than an error, so ask first.
        if !self.using_system_tap() {
            match camera::authorization(camera::audio()) {
                AVAuthorizationStatus::Authorized => {}
                AVAuthorizationStatus::NotDetermined => {
                    self.status = "Waiting for microphone permission…".into();
                    camera::request_access(camera::audio(), |_| {
                        act(|s| s.schedule_restart("microphone permission answered", 0.25))
                    });
                    return;
                }
                _ => {
                    self.status = "Microphone permission needed".into();
                    self.last_error = Some(
                        "macOS is withholding audio from the capture device. Allow BRIR Convolver under System Settings \
                         → Privacy & Security → Microphone (reading the surround device counts as microphone access), \
                         then turn convolution off and on. After a rebuild you may need to allow it again."
                            .into(),
                    );
                    return;
                }
            }
        }
        let exclusions =
            if self.using_system_tap() { self.compute_exclusions() } else { Exclusions::default() };
        let config = Config {
            output_uid,
            input_uid: self.effective_input().map(String::from),
            excluded_processes: exclusions.ids.iter().copied().collect(),
            drift_compensation: self.drift_compensation,
        };
        // Creating the tap and aggregate can take seconds when Core Audio is unhappy (the tap is retried in place),
        // so it runs off the main thread; the UI stays responsive and a newer start or stop supersedes it.
        let generation = self.start_generation;
        self.status = "Starting…".into();
        self.pipeline_queue.exec_async(move || {
            let prepared = Pipeline::prepare(&config);
            on_main(move || act(move |s| s.finish_start(generation, prepared, dev, exclusions)));
        });
    }

    /// Second half of `start()`, back on the main thread once the capture path exists.
    fn finish_start(
        &mut self,
        generation: usize,
        prepared: Result<Pipeline, String>,
        dev: ObjectId,
        exclusions: Exclusions,
    ) {
        if generation != self.start_generation || !self.enabled {
            return; // superseded by a later start or stop; dropping the pipeline tears it down
        }
        let Err(e) = prepared.and_then(|p| self.run(p, dev, exclusions)) else { return };
        self.running = false;
        log::error(Channel::Pipeline, &format!("start failed: {e}"));
        self.last_error = Some(e);
        // Often transient (a permission prompt still open, Core Audio reconfiguring after a device change):
        // retry after 1, 2, 4 … up to 15 s rather than staying silent until something else changes.
        self.failed_starts += 1;
        let delay = 2f64.powi(self.failed_starts as i32 - 1).min(15.0);
        self.status = format!("Error — retrying in {delay:.0} s");
        on_main_after(delay, move || {
            act(move |s| {
                if s.enabled && !s.running && generation == s.start_generation {
                    let attempt = s.failed_starts + 1;
                    s.schedule_restart(&format!("retry after a failed start (attempt {attempt})"), 0.25);
                }
            })
        });
    }

    /// Put a convolver into a prepared pipeline and start it.
    fn run(&mut self, mut p: Pipeline, dev: ObjectId, exclusions: Exclusions) -> Result<(), String> {
        let rate = p.sample_rate;
        let Some(ir) = self.ir_at(rate) else { return Ok(()) };
        let roles = self.roles(p.input_channels);
        let routing = Routing::make(&ir, &roles, self.lfe_gain_db.map_or(0.0, |db| 10f64.powf(db / 20.0)));
        let conv =
            Convolver::new(&routing, rate, self.block_size, self.preamp_db, self.bypass, default_ceiling());
        conv.set_ab_hold(self.ab_held);
        conv.set_solo(self.solo_channel);
        conv.params.reductions.set(self.preamp_reductions as f64);
        let conv = Arc::new(conv);
        self.routing_info = routing.summary;
        self.input_labels = roles
            .iter()
            .enumerate()
            .map(|(i, r)| if *r == InputRole::Unused { (i + 1).to_string() } else { r.short().into() })
            .collect();
        self.last_active_tick = vec![NEVER; roles.len()];
        self.input_roles = roles;
        self.receiving_summary.clear();
        p.start(conv.clone())?;
        if let Some(folder) = &self.directional_folder {
            self.head.attach(conv.clone(), folder, &ir.directions, &self.speaker_positions);
        }
        self.current_exclusions = exclusions.ids;
        self.excluded_names = exclusions.names;
        self.observed_device = dev;
        self.rate_listener = Some(Listener::new(dev, kAudioDevicePropertyNominalSampleRate, move || {
            let r = ca::rate_text(Some(dev), "?");
            log::notice(Channel::System, &format!("output device sample rate changed → {r} Hz"));
            act(move |s| s.schedule_restart(&format!("output sample rate changed to {r} Hz"), 0.25))
        }));
        self.running = true;
        // Keep a watchdog's explanation up while it is still rebuilding (it would otherwise flash and vanish).
        let watchdog_busy = self.watchdog_restarts.iter().any(|t| t.elapsed() < Duration::from_secs(60));
        if !self.surround_suspended && !watchdog_busy {
            self.last_error = None;
        }
        self.status = format!("Running → {}", p.output_name);
        self.failed_starts = 0;
        self.health = None;
        let (sources, partitions) = (conv.source_count, conv.partitions);
        log::notice(
            Channel::Pipeline,
            &format!("running at {} Hz, {sources} sources × {partitions} partitions", rate as i64),
        );
        let source_rate = self.source_ir.as_ref().map_or(rate, |ir| ir.sample_rate);
        self.detail = format!(
            "{} Hz · {} · {sources} virtual speakers · {partitions} partitions × {} · +{:.1} ms · IO {} frames · {}",
            rate as i64,
            p.input_description,
            self.block_size,
            self.block_size as f64 / rate * 1000.0,
            p.io_buffer_frames,
            if source_rate != rate {
                format!("IR resampled from {} Hz", source_rate as i64)
            } else {
                "IR native rate".into()
            }
        );
        self.pipeline = Some(p);
        self.meter_timer = Some(every(1.0 / METER_RATE, 0.01, poll_meters));
        Ok(())
    }

    pub fn stop(&mut self, keep_enabled: bool) {
        self.start_generation += 1;
        if self.pipeline.is_some() {
            log::notice(Channel::Pipeline, "stop");
        }
        if let Some(t) = self.meter_timer.take() {
            t.invalidate();
        }
        self.head.detach();
        self.pipeline = None;
        self.rate_listener = None;
        self.running = false;
        self.surround_active = false;
        self.test_playing = false;
        self.test_speaker = None;
        if !keep_enabled || !self.enabled {
            self.status = "Stopped".into();
            self.detail.clear();
            self.routing_info.clear();
        }
        self.receiving_summary.clear();
        self.meters = Meters::new();
    }

    // MARK: Meters

    /// Returns whether anything shown has changed.
    fn update_meters(&mut self) -> bool {
        let Some(p) = &self.pipeline else { return false };
        let Some(r) = p.context().cloned() else { return false };
        let c = &r.convolver;
        let db = |v: f64| if v > 0.0 { (20.0 * v.log10()).max(-120.0) } else { -120.0 };
        // Peak hold with ~20 dB/s fall
        let fall = 20.0 / METER_RATE;
        let mut m = self.meters.clone();
        for (held, peak) in m.out.iter_mut().zip(&c.params.peak_out) {
            *held = db(peak.take()).max(*held - fall);
        }
        c.params.peak_in.iter().for_each(|p| p.set(0.0));
        let n = c.input_channels;
        if m.inputs.len() != n {
            m.inputs = vec![-120.0; n];
        }
        self.last_active_tick.resize(n, NEVER);
        for k in 0..n {
            let v = db(c.input_peaks[k].take());
            m.inputs[k] = v.max(m.inputs[k] - fall).max(-120.0);
            if v > ACTIVITY_THRESHOLD_DB {
                self.last_active_tick[k] = self.meter_ticks;
            }
        }
        m.clips = c.params.clips.get() as usize;
        m.non_finite_input = c.params.non_finite_input.get() as usize;
        m.callbacks = r.callbacks.load(Relaxed);
        m.starved = r.starved_callbacks.load(Relaxed);
        m.cpu = r.cpu_load.get();
        // Delay this app adds, from Core Audio timestamps (output sample time − tap input sample time
        // inside one IOProc cycle) plus the convolver's partition. The output device's own reported latency
        // is downstream of us and exists with or without this app, so it is reported separately.
        let measured = r.io_frames.get();
        let expected = (p.io_buffer_frames + p.aggregate_overhead_frames) as f64;
        let ms = |frames: f64| frames / c.sample_rate * 1000.0;
        m.io_ms = ms(if measured > 0.0 { measured } else { expected });
        m.partition_ms = ms(c.block_size as f64);
        m.added_delay_ms = m.io_ms + m.partition_ms;
        m.downstream_ms = ms(p.output_latency_frames as f64);
        m.compute_avg_ms = r.compute_avg.get() * 1000.0;
        // Peak hold for ~2 s so short spikes stay readable
        m.compute_max_ms = (r.compute_max.take() * 1000.0).max(m.compute_max_ms * 0.97);
        m.budget_ms = r.compute_budget.get() * 1000.0;
        m.callback_frames = r.last_frames.load(Relaxed);

        let mut changed = m != self.meters;
        self.meters = m;
        if self.meter_ticks % 8 == 0 {
            changed |= self.update_receiving_summary();
        }
        changed |= self.update_test_state(c);
        self.meter_ticks += 1;
        if self.meter_ticks % (2 * METER_RATE as i64) == 0 {
            self.check_health(&r);
            self.check_for_feedback_loop();
            changed = true;
        }
        let gain = c.gain_db();
        if (gain - self.preamp_db).abs() > 0.001 {
            self.set_preamp(gain.min(0.0));
            changed = true;
        }
        let reductions = c.params.reductions.get() as usize;
        changed |= reductions != self.preamp_reductions;
        self.preamp_reductions = reductions;
        changed
    }

    /// Summarise which channels carried signal in the last few seconds, and what format that implies.
    fn update_receiving_summary(&mut self) -> bool {
        let active: Vec<usize> = (0..self.last_active_tick.len())
            .filter(|&k| self.meter_ticks - self.last_active_tick[k] <= ACTIVITY_HOLD_TICKS)
            .collect();
        let mut s = String::from("Receiving: no signal");
        if !active.is_empty() {
            let mut speakers = BTreeSet::new();
            let mut other_ear = 0;
            for &k in &active {
                match self.input_roles.get(k) {
                    Some(InputRole::Speaker(s)) => {
                        speakers.insert(*s);
                    }
                    Some(InputRole::CenterSurround) => other_ear += 1,
                    _ => {}
                }
            }
            let label = |k: &usize| self.input_labels.get(*k).cloned().unwrap_or((k + 1).to_string());
            let labels = join(active.iter().map(label), " ");
            s = format!("Receiving: {labels} → {}", brir::format_name(&speakers, other_ear));
        }
        let changed = s != self.receiving_summary;
        self.receiving_summary = s;
        changed
    }

    fn update_test_state(&mut self, c: &Convolver) -> bool {
        let playing = c.test_active();
        let pos = c.test_position();
        let speaker = self.test_segments.iter().rev().find(|s| playing && s.1 <= pos).map(|s| s.0);
        let mut changed = speaker != self.test_speaker;
        self.test_speaker = speaker;
        if !playing && self.test_playing && c.test_finished() {
            self.test_playing = false;
            self.test_segments.clear();
            changed = true;
        }
        changed
    }

    /// Every 2 s: log the realtime path's timing — the measured rate of capture and output clocks (a slowing
    /// capture clock is what "sounds like a record being held"), timestamp jumps, overruns — and rebuild the
    /// capture path if Core Audio has stopped it.
    fn check_health(&mut self, r: &RenderContext) {
        let now = Health::read(r);
        let Some(prev) = self.health.replace(Health::read(r)) else { return };
        let Some(p) = &self.pipeline else { return };
        let ticks = ticks_to_seconds();
        let rate = |now: (f64, u64), prev: (f64, u64)| {
            if now.1 > prev.1 {
                format!("{:.1}", (now.0 - prev.0) / ((now.1 - prev.1) as f64 * ticks))
            } else {
                "n/a".into()
            }
        };
        let since = |f: fn(&Health) -> u64| f(&now).wrapping_sub(f(&prev));
        let callbacks = since(|h| h.callbacks);
        let no_output = since(|h| h.no_output);
        let (short, overruns) = (since(|h| h.starved), since(|h| h.overruns));
        let (jumps_in, jumps_out) = (since(|h| h.jumps.0), since(|h| h.jumps.1));
        let line = format!(
            "capture {} Hz, output {} Hz (nominal {}) · rate scalars in {:.4}–{:.4} out {:.4}–{:.4} · callbacks \
             +{callbacks} (without an output buffer +{no_output}), short input +{short}, overruns +{overruns}, time \
             jumps in +{jumps_in} out +{jumps_out}, overload events {} · load {:.0}%, worst callback {:.2} ms, IO {:.0} \
             frames",
            rate(now.input, prev.input),
            rate(now.output, prev.output),
            r.sample_rate as i64,
            r.input.rate_min.get(),
            r.input.rate_max.get(),
            r.output.rate_min.get(),
            r.output.rate_max.get(),
            p.overloads(),
            r.cpu_load.get() * 100.0,
            r.compute_worst.take() * 1000.0,
            r.io_frames.get()
        );
        r.input.reset_rates();
        r.output.reset_rates();
        let normal = short == 0 && overruns == 0 && jumps_in == 0 && jumps_out == 0 && no_output == 0;
        (if normal { log::notice } else { log::error })(Channel::Health, &line);

        // Watchdog: Core Audio can stop the capture tap (or the whole aggregate) underneath us, e.g. after a
        // burst of Bluetooth reconfigurations. Rebuild the capture path instead of staying silent.
        let tap_is_alive = p.tap_is_alive();
        let output_name = p.output_name.clone();
        self.check_silent_tap();
        let error = |msg: &str| log::error(Channel::Health, &format!("watchdog: {msg}"));
        if callbacks == 0 {
            error("no audio callbacks for 2 s; rebuilding the capture path");
            self.watchdog_restart("watchdog: IO callbacks stopped");
        } else if no_output > 0 && no_output == callbacks {
            // Core Audio is running us, but every callback came without an output buffer: nothing is being played.
            let msg = format!(
                "{output_name} gave BRIR Convolver no output buffers for 2 s, so nothing could be played. Another app may \
                 be using it exclusively. If GraphWorks EQ plays to the same DAC, send the convolved audio to GraphWorks \
                 EQ under Output instead."
            );
            error(&msg);
            self.last_error = Some(msg);
            self.watchdog_restart("watchdog: no output buffers");
        } else if !tap_is_alive {
            error("the system audio tap no longer exists; rebuilding the capture path");
            self.watchdog_restart("watchdog: tap disappeared");
        } else if now.input.1 != 0 && now.input.0 == prev.input.0 {
            error("capture time stopped advancing for 2 s; rebuilding the capture path");
            self.watchdog_restart("watchdog: capture stalled");
        }
    }

    /// With AirPods, Apple Music plays Dolby Atmos tracks through head-tracked Spatial Audio, which bypasses the
    /// system tap: the tap then hears silence while Music is muted. Detect that and say what to do.
    fn check_silent_tap(&mut self) {
        let loudest = self.meters.inputs.iter().copied().fold(-120.0, f64::max);
        let music_playing = self.using_system_tap()
            && loudest < -100.0
            && ca::process_objects()
                .iter()
                .any(|p| p.bundle_id == "com.apple.Music" && ca::process_is_playing(p.object_id));
        self.silent_while_music_plays = if music_playing { self.silent_while_music_plays + 1 } else { 0 };
        if !music_playing {
            self.capture_hint = None;
        } else if self.silent_while_music_plays >= 3 && self.capture_hint.is_none() {
            log::error(Channel::Health, "system tap silent for 6 s while Apple Music is playing");
            self.capture_hint = Some(
                "Apple Music is playing, but the system tap hears nothing. With AirPods, Dolby Atmos tracks play through \
                 head-tracked Spatial Audio, which bypasses the tap. Set Music → Settings → Playback → Dolby Atmos to \
                 Off while using a stereo BRIR."
                    .into(),
            );
        }
    }

    // MARK: Launch at login

    /// Asking SMAppService is a round trip to another process, so this is done when the window opens and after
    /// changes rather than whenever the switch is drawn.
    pub fn refresh_launch_at_login(&mut self) {
        // SAFETY: plain getters.
        self.launch_at_login = unsafe { SMAppService::mainAppService().status() } == SMAppServiceStatus::Enabled;
    }
    pub fn set_launch_at_login(&mut self, on: bool) {
        // SAFETY: (un)registers this app only.
        let result = unsafe {
            let app = SMAppService::mainAppService();
            if on {
                app.registerAndReturnError()
            } else {
                app.unregisterAndReturnError()
            }
        };
        if let Err(e) = result {
            self.last_error = Some(format!("Launch at login: {}", e.localizedDescription()));
        }
        self.refresh_launch_at_login();
    }
}

fn poll_meters() {
    let changed = STATE.with(|cell| match cell.try_borrow_mut() {
        Ok(mut s) => s.as_mut().is_some_and(AppState::update_meters),
        Err(_) => false,
    });
    if changed {
        crate::ui::readings_changed();
    }
}

/// Install (or reinstall) the surround device. macOS asks for an administrator's password, so the state isn't held
/// meanwhile.
pub fn install_virtual_device() {
    let result = virtual_device::install();
    act(move |s| match result {
        Ok(()) => {
            s.last_error = None;
            s.status = "Surround device installed — Core Audio is restarting…".into();
        }
        Err(e) => s.last_error = Some(format!("Installing the surround device: {e}")),
    });
    devices_changed_soon();
}

pub fn uninstall_virtual_device() {
    act(|s| {
        s.stop(true);
        s.restore_default_output();
    });
    let result = virtual_device::uninstall();
    act(move |s| s.last_error = result.err().map(|e| format!("Removing the surround device: {e}")));
    devices_changed_soon();
}

fn devices_changed_soon() {
    on_main_after(3.0, || {
        act(|s| {
            s.refresh_devices();
            s.restart_if_running();
        })
    });
}
