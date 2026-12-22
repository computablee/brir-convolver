//! The app's settings and live state, and the lifecycle of the audio pipeline. Main thread only: reach it through
//! [`with`] (read) and [`act`] (change, then refresh the windows).
//!
//! This file has the state itself, access to it, and the settings. The rest of `AppState` is split by concern:
//! - `loading`: reading, resampling and analysing BRIRs
//! - `lifecycle`: starting, restarting and stopping the pipeline
//! - `devices`: audio devices, other apps, and reacting when either change
//! - `surround`: the bundled surround device, and the speaker test
//! - `meters`: levels and timing, and the watchdog
//!
//! Anything that can wait for a disk, the network or Core Audio runs on another queue and comes back through `act`. By
//! then something newer may have been asked for, so each such request carries a number and is dropped if it's stale.

mod devices;
mod lifecycle;
mod loading;
mod meters;
mod surround;

use crate::analysis::IrAnalysis;
use crate::brir::{self, *};
use crate::ca::{self, DeviceInfo, Listener, ObjectId};
use crate::camera;
use crate::convolver::{default_ceiling, Convolver};
use crate::defaults;
use crate::head::RawPose;
use crate::head_tracking::HeadTracking;
use crate::main_queue::{on_main, on_main_after};
use crate::pipeline::Pipeline;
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
use std::sync::Arc;
use std::time::{Duration, Instant};

use meters::Meters;
pub use surround::{install_virtual_device, put_output_back_on_failure, uninstall_virtual_device};

thread_local! {
    static STATE: RefCell<Option<AppState>> = const { RefCell::new(None) };
}

/// Read the state. None if it is being changed at this moment: some system calls run the event loop while they wait,
/// and what that delivers can end up here. Panicking would close the app, so callers try again later instead.
pub fn with<R>(f: impl FnOnce(&AppState) -> R) -> Option<R> {
    STATE.with(|cell| cell.try_borrow().ok()?.as_ref().map(f))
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
const MAX_LFE_DB: f64 = 10.0;
pub const LFE_CHOICES: [Option<f64>; 8] =
    [None, Some(-10.0), Some(-6.0), Some(-3.0), Some(0.0), Some(3.0), Some(6.0), Some(10.0)];
pub const BLOCK_SIZES: [usize; 6] = [64, 128, 256, 512, 1024, 2048];
/// `output_uid` for "whatever the macOS output is".
pub const SYSTEM_DEFAULT: &str = "";

const RESTORE_OUTPUT: &str = "restoreOutputUID";
const PREAMP: &str = "adaptivePreampDB";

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
    /// The BRIR being read at the moment, and whether to keep the preamp where it is for it.
    pending_load: Option<(PathBuf, bool)>,
    /// Counts loads; only the latest one is used.
    load_request: usize,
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
    /// Whether that restart is still to come.
    restart_pending: bool,
    /// Bumped by every stop (and so every start): a capture path still being prepared for an older one is discarded.
    start_generation: usize,
    /// Consecutive failed starts, for retry back-off (reset on success).
    failed_starts: usize,
    /// When the watchdog last rebuilt the capture path (the last minute's worth), for backing off.
    watchdog_restarts: Vec<Instant>,
    /// The restart request the watchdog is waiting for, if any.
    watchdog_request: Option<usize>,
    reclaims: Vec<Instant>,
    health: Option<meters::Health>,

    meter_timer: Option<Retained<NSTimer>>,
    meter_ticks: i64,
    input_roles: Vec<InputRole>,
    /// Meter tick at which each captured channel last exceeded the activity threshold.
    last_active_tick: Vec<i64>,
    test_segments: Vec<(Speaker, usize)>,
    /// Counts speaker tests started and stopped; a test still being prepared for an older one is discarded.
    test_request: usize,
}

/// Keep the times within the last `seconds`, and add now.
fn note_time(times: &mut Vec<Instant>, seconds: u64) -> usize {
    times.retain(|t| t.elapsed() < Duration::from_secs(seconds));
    times.push(Instant::now());
    times.len()
}

impl AppState {
    /// The saved settings. They can be anything (`defaults write`, another version, a damaged file), and are used right
    /// after launch: a value that crashes the app would do so every time, so each is checked here.
    fn load() -> Self {
        let text = |key| defaults::string(key).unwrap_or_default();
        let lfe = defaults::f64("lfeGainDB").unwrap_or(0.0).min(MAX_LFE_DB);
        let block_size = defaults::usize("blockSize").filter(|b| BLOCK_SIZES.contains(b)).unwrap_or(256);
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
            preamp_db: defaults::f64(PREAMP).unwrap_or(0.0).clamp(-120.0, 0.0),
            preamp_reductions: 0,
            enabled: defaults::bool("enabled").unwrap_or(false),
            use_virtual_device: defaults::bool("useVirtualDevice").unwrap_or(true),
            speaker_positions,
            test_sound: defaults::string("testSound").unwrap_or("Funk".into()),
            bypass: defaults::bool("bypass").unwrap_or(false),
            block_size,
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
            pending_load: None,
            load_request: 0,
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
            restart_pending: false,
            start_generation: 0,
            failed_starts: 0,
            watchdog_restarts: vec![],
            watchdog_request: None,
            reclaims: vec![],
            health: None,
            meter_timer: None,
            meter_ticks: 0,
            input_roles: vec![],
            last_active_tick: vec![],
            test_segments: vec![],
            test_request: 0,
        }
    }

    fn begin(&mut self) {
        self.refresh_devices();
        self.install_system_listeners();
        self.reload_ir(); // starts once it's loaded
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
