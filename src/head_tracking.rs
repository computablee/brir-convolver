//! Owns the head-tracking toggle, camera, the forward reference and the mapping from head pose to directional
//! BRIRs, and asks the running convolver to swap each speaker's BRIR as the head turns. Main thread only.

use crate::brir::{file_name, join, open_directional, DirectionalFolder, Direction, Speaker};
use crate::camera::{self, uptime, Camera, HeadTracker};
use crate::convolver::Convolver;
use crate::defaults;
use crate::head::{relative, DirectionIndex, DirectionRounding, HeadCalibration, HeadPose, RawPose, Steady};
use crate::log::{self, Channel};
use crate::main_queue::{on_main, on_main_after};
use crate::state::{act, every};
use crate::wav::resample_all;
use dispatch2::{DispatchQoS, DispatchQueue, DispatchQueueAttr, DispatchRetained};
use objc2::rc::Retained;
use objc2_app_kit::NSSound;
use objc2_av_foundation::AVAuthorizationStatus;
use objc2_foundation::{NSNumber, NSString, NSTimer};
use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

const ENABLED: &str = "headTracking";
const CAMERA: &str = "headTrackingCamera";
const CALIBRATION: &str = "headCalibration";
const REVERSE_YAW: &str = "headTrackingReverseYaw";
const REVERSE_PITCH: &str = "headTrackingReversePitch";
const ROUNDING: &str = "headTrackingRounding";

/// Seconds without a face before the pose eases back to forward.
const HOLD_WHEN_LOST: f64 = 2.0;
/// Seconds without a frame before the camera counts as gone. It delivers 15 to 30 a second.
const CAMERA_STALLED: f64 = 1.0;
/// Time constant (s) of easing back to the front after losing the face.
const RETURN_TAU: f64 = 0.5;
/// A speaker only moves to a new file when that file is this many degrees closer than the current one.
const HYSTERESIS: f64 = 2.0;
const COUNTDOWN_SECONDS: f64 = 3.0;
const CAPTURE_SECONDS: f64 = 1.2;
/// For moving to one side and then the other.
const SLIDE_SECONDS: f64 = 7.0;
/// Face readings needed for the forward capture (about a third of the capture window).
const MINIMUM_SAMPLES: usize = 6;
const RECENTER_WINDOW: f64 = 0.5;

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum CalibrationPhase {
    /// "Face forward" and a Start button.
    Ready,
    Countdown,
    Capturing,
    /// Moving sideways without turning, to measure what that does to Vision's yaw.
    Sliding,
    Failed,
    Done,
}

struct Tracked {
    source: usize,
    speaker: Speaker,
    /// Where the speaker sits in the room (the user's speaker position).
    world: Direction,
    /// Direction the convolver was built with (head facing forward).
    base: Direction,
    applied: Direction,
    in_flight: bool,
}

/// A running convolver and the files its BRIRs can come from.
struct Attached {
    conv: Arc<Convolver>,
    files: BTreeMap<Direction, PathBuf>,
    index: DirectionIndex,
    tracked: Vec<Tracked>,
    failed: BTreeSet<Direction>,
}

pub struct HeadTracking {
    /// The user's toggle (persisted). Only ever on with camera access granted.
    pub enabled: bool,
    /// Chosen camera's unique ID; "" = the default camera.
    pub camera_id: String,
    calibration: Option<HeadCalibration>,
    pub cameras: Vec<Camera>,
    /// A directional BRIR folder is loaded.
    pub available: bool,
    pub face_visible: bool,
    /// Latest raw reading from Vision.
    pub raw: Option<RawPose>,
    /// Smoothed, calibrated head pose used for the BRIRs.
    pub pose: HeadPose,
    smooth: (Steady, Steady),
    /// Exported direction currently playing for each speaker.
    pub tracked_summary: String,
    pub message: Option<String>,
    /// Vision reports the opposite signs from the default assumption (persisted).
    pub reverse_yaw: bool,
    pub reverse_pitch: bool,
    /// How a head-relative direction picks an exported one (persisted).
    pub rounding: DirectionRounding,

    pub calibration_visible: bool,
    pub phase: CalibrationPhase,
    pub countdown: i64,
    pub calibration_problem: Option<String>,

    tracker: HeadTracker,
    /// When the camera last delivered a frame, with or without a face.
    last_frame_time: f64,
    last_pose_time: f64,
    last_face_time: f64,
    attached: Option<Attached>,
    loader: DispatchRetained<DispatchQueue>,
    cache: Arc<Mutex<IrCache>>,
    timer: Option<Retained<NSTimer>>,
    phase_deadline: f64,
    samples: Vec<RawPose>,
    /// Recent face readings (time, pose), for Recenter.
    recent: Vec<(f64, RawPose)>,
}

impl HeadTracking {
    pub fn new() -> Self {
        let attr = DispatchQueueAttr::with_qos_class(None, DispatchQoS::UserInitiated, 0);
        let mut h = HeadTracking {
            enabled: defaults::bool(ENABLED).unwrap_or(false),
            camera_id: defaults::string(CAMERA).unwrap_or_default(),
            calibration: load_calibration(),
            cameras: vec![],
            available: false,
            face_visible: false,
            raw: None,
            pose: HeadPose::FORWARD,
            smooth: Default::default(),
            tracked_summary: String::new(),
            message: None,
            reverse_yaw: defaults::bool(REVERSE_YAW).unwrap_or(false),
            reverse_pitch: defaults::bool(REVERSE_PITCH).unwrap_or(false),
            rounding: defaults::string(ROUNDING)
                .and_then(|s| DirectionRounding::from_id(&s))
                .unwrap_or(DirectionRounding::Nearest),
            calibration_visible: false,
            phase: CalibrationPhase::Ready,
            countdown: 0,
            calibration_problem: None,
            tracker: HeadTracker::new(),
            last_frame_time: 0.0,
            last_pose_time: 0.0,
            last_face_time: 0.0,
            attached: None,
            loader: DispatchQueue::new("com.phil.brirconvolver.headtracking.loader", Some(&attr)),
            cache: Arc::default(),
            timer: None,
            phase_deadline: 0.0,
            samples: vec![],
            recent: vec![],
        };
        // Never prompt at launch: if access was lost (e.g. after an ad-hoc rebuild), turn off and say so.
        if h.enabled && !camera::camera_allowed() {
            h.enabled = false;
            defaults::set_bool(ENABLED, false);
            h.message = Some(
                "Head tracking was turned off because BRIR Convolver doesn't have camera access any more (this can \
                 happen after rebuilding the app). Turn it on to allow access again."
                    .into(),
            );
        }
        if h.enabled {
            h.refresh_cameras();
        }
        h
    }

    /// Straight ahead has been set with the camera that's selected now (a reading from another camera's position
    /// would be off by however the cameras differ, so it isn't used).
    pub fn calibrated(&self) -> bool {
        self.calibration.as_ref().is_some_and(|c| c.camera_id == self.camera_id)
    }
    /// A running convolver with a directional folder is attached.
    pub fn attached(&self) -> bool {
        self.attached.is_some()
    }
    pub fn camera_running(&self) -> bool {
        self.tracker.is_running()
    }

    // MARK: Settings

    pub fn set_enabled(&mut self, on: bool) {
        self.message = None;
        if !on {
            return self.turn_off();
        }
        if !self.available {
            return;
        }
        match camera::camera_authorization() {
            AVAuthorizationStatus::Authorized => self.turn_on(),
            AVAuthorizationStatus::NotDetermined => {
                self.message = Some("Waiting for camera permission…".into());
                camera::request_camera_access(|granted| {
                    act(move |s| {
                        s.head.message = None;
                        if granted {
                            s.head.turn_on()
                        } else {
                            s.head.message =
                                Some("Camera access was declined, so head tracking stays off.".into());
                        }
                    })
                });
            }
            _ => {
                self.message = Some(
                    "BRIR Convolver doesn't have camera access. Allow it under System Settings → Privacy & Security → \
                     Camera, then turn head tracking on again."
                        .into(),
                )
            }
        }
    }

    fn turn_on(&mut self) {
        self.enabled = true;
        defaults::set_bool(ENABLED, true);
        self.refresh_cameras();
        log::notice(Channel::System, "head tracking on");
        if self.calibrated() {
            self.update_camera()
        } else {
            self.begin_calibration()
        }
    }

    fn turn_off(&mut self) {
        self.enabled = false;
        defaults::set_bool(ENABLED, false);
        if self.calibration_visible {
            self.close_calibration();
        }
        self.face_forward(); // back to the directions the convolver was built with
        log::notice(Channel::System, "head tracking off");
    }

    /// Start again from facing forward, with the camera on or off as needed.
    fn face_forward(&mut self) {
        self.pose = HeadPose::FORWARD;
        self.smooth = Default::default();
        self.update_camera();
        self.retarget();
    }

    pub fn refresh_cameras(&mut self) {
        self.cameras = camera::cameras();
    }

    pub fn set_camera(&mut self, id: String) {
        if id == self.camera_id {
            return;
        }
        self.camera_id = id;
        defaults::set_string(CAMERA, &self.camera_id);
        self.tracker.stop();
        if self.calibration_visible {
            // Switched from inside the sheet: start over with the new camera (it restarts below).
            self.stop_timer();
            self.phase = CalibrationPhase::Ready;
            self.calibration_problem = None;
        } else if self.enabled && !self.calibrated() {
            // Straight ahead belongs to one camera position.
            return self.begin_calibration();
        }
        self.face_forward();
    }

    pub fn set_reverse_yaw(&mut self, v: bool) {
        self.reverse_yaw = v;
        defaults::set_bool(REVERSE_YAW, v);
    }
    pub fn set_reverse_pitch(&mut self, v: bool) {
        self.reverse_pitch = v;
        defaults::set_bool(REVERSE_PITCH, v);
    }
    pub fn set_rounding(&mut self, v: DirectionRounding) {
        self.rounding = v;
        defaults::set_string(ROUNDING, v.id());
        self.retarget();
    }

    // MARK: Convolver

    /// A directional folder was loaded (or something else replaced it).
    pub fn set_available(&mut self, a: bool) {
        self.available = a;
        if !a {
            self.detach();
        }
    }

    /// Called when a convolver built from a directional folder starts. `directions` is the exported direction each
    /// speaker's BRIR came from, `positions` where the user put each speaker.
    pub fn attach(
        &mut self,
        conv: Arc<Convolver>,
        folder: &DirectionalFolder,
        directions: &BTreeMap<Speaker, Direction>,
        positions: &BTreeMap<Speaker, Direction>,
    ) {
        let tracked = conv
            .source_speakers
            .iter()
            .enumerate()
            .filter_map(|(source, &speaker)| {
                let base = *directions.get(&speaker)?;
                let world = positions.get(&speaker).copied().unwrap_or(speaker.default_direction());
                Some(Tracked { source, speaker, world, base, applied: base, in_flight: false })
            })
            .collect();
        self.attached = Some(Attached {
            conv,
            files: folder.files.clone(),
            index: DirectionIndex::new(folder.files.keys().copied()),
            tracked,
            failed: BTreeSet::new(),
        });
        self.update_camera();
        self.retarget();
    }

    pub fn detach(&mut self) {
        self.attached = None;
        self.tracked_summary.clear();
        self.update_camera();
    }

    /// Choose each speaker's file for the current pose and swap any that changed.
    fn retarget(&mut self) {
        let active = self.enabled && self.calibrated() && !self.calibration_visible;
        let Some(at) = &mut self.attached else { return };
        for (i, t) in at.tracked.iter_mut().enumerate() {
            let target = if active {
                let (e, a) = relative(t.world, self.pose);
                at.index.choose(e, a, self.rounding, Some(t.applied), HYSTERESIS)
            } else {
                t.base
            };
            if target == t.applied || t.in_flight || at.failed.contains(&target) {
                continue;
            }
            let Some(path) = at.files.get(&target).cloned() else { continue };
            t.in_flight = true;
            let (source, conv, cache) = (t.source, at.conv.clone(), self.cache.clone());
            self.loader.exec_async(move || {
                let length = conv.partitions * conv.block_size;
                let mut cache = cache.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
                let ir = cache.ir(target, &path, conv.sample_rate, length);
                drop(cache);
                let result = ir.map(|ir| conv.swap_ir(source, &ir[0], &ir[1]));
                on_main(move || act(move |s| s.head.loaded(&conv, i, target, &path, result)));
            });
        }
        self.tracked_summary = if self.enabled {
            join(at.tracked.iter().map(|t| format!("{} {}", t.speaker.id(), t.applied.label())), " · ")
        } else {
            String::new()
        };
    }

    fn loaded(&mut self, c: &Arc<Convolver>, i: usize, dir: Direction, path: &Path, result: Result<bool, String>) {
        let Some(at) = self.attached.as_mut().filter(|at| Arc::ptr_eq(&at.conv, c)) else { return };
        let Some(t) = at.tracked.get_mut(i) else { return };
        t.in_flight = false;
        match result {
            Ok(true) => t.applied = dir,
            // That speaker's previous swap is still crossfading (≈ 20 ms); try again shortly.
            Ok(false) => return on_main_after(0.03, || act(|s| s.head.retarget())),
            Err(e) => {
                at.failed.insert(dir);
                let file = file_name(path);
                log::error(Channel::System, &format!("head tracking: {file}: {e}"));
                self.message = Some(format!("Couldn't use {file}: {e}"));
            }
        }
        self.retarget();
    }

    // MARK: Camera

    fn update_camera(&mut self) {
        let want = self.calibration_visible || (self.enabled && self.calibrated() && self.attached());
        if want && !self.camera_running() {
            if !camera::camera_allowed() {
                self.message = Some(
                    "BRIR Convolver doesn't have camera access. Allow it under System Settings → Privacy & Security → \
                     Camera."
                        .into(),
                );
                return;
            }
            match self.tracker.start(&self.camera_id) {
                Ok(()) => {
                    self.last_face_time = uptime();
                    self.last_pose_time = self.last_face_time;
                    self.last_frame_time = self.last_face_time;
                }
                Err(e) => self.message = Some(format!("Camera: {e}")),
            }
        } else if !want && self.camera_running() {
            self.tracker.stop();
            self.face_visible = false;
            self.raw = None;
        }
    }

    /// A reading from the camera: Vision's angles for the largest face, or None when no face is seen.
    pub fn ingest(&mut self, r: Option<RawPose>) {
        if self.camera_running() {
            self.last_frame_time = uptime();
            // An angle that isn't a number would stay in the smoothed pose for good, and no direction is nearest to it.
            self.follow(r.filter(|r| r.yaw.is_finite() && r.pitch.is_finite()));
        }
    }

    /// Readings stop when the camera does (unplugged, taken by another app, the lid closed), and with them everything
    /// that depends on time passing. Called regularly while audio runs, this stands in for them, so that the speakers
    /// ease back to the front as they do when no face is seen. Returns whether it did anything.
    pub fn check_camera(&mut self) -> bool {
        let stalled = self.camera_running() && uptime() - self.last_frame_time > CAMERA_STALLED;
        if stalled {
            self.follow(None);
        }
        stalled
    }

    /// Move the pose towards a reading, or back to the front without one.
    fn follow(&mut self, r: Option<RawPose>) {
        self.raw = r;
        self.face_visible = r.is_some();
        let now = uptime();
        self.recent.extend(r.map(|r| (now, r)));
        self.recent.retain(|(t, _)| now - t <= RECENTER_WINDOW);
        if self.calibration_visible {
            if matches!(self.phase, CalibrationPhase::Capturing | CalibrationPhase::Sliding) {
                self.samples.extend(r);
            }
            return;
        }
        if !self.enabled || !self.calibrated() {
            return;
        }
        let Some(cal) = &self.calibration else { return };
        let dt = (now - self.last_pose_time).clamp(0.0, 0.5);
        self.last_pose_time = now;
        let (yaw, pitch) = &mut self.smooth;
        if let Some(r) = r {
            self.last_face_time = now;
            let target = cal.pose(r, self.reverse_yaw, self.reverse_pitch);
            yaw.follow(target.yaw, dt);
            pitch.follow(target.pitch, dt);
        } else if now - self.last_face_time > HOLD_WHEN_LOST {
            let left = (-dt / RETURN_TAU).exp();
            (*yaw, *pitch) = (Steady::at(yaw.value * left), Steady::at(pitch.value * left));
        } else {
            return; // briefly lost: hold the last pose
        }
        let next = HeadPose { yaw: yaw.value, pitch: pitch.value };
        if (next.yaw - self.pose.yaw).abs() > 0.05 || (next.pitch - self.pose.pitch).abs() > 0.05 {
            self.pose = next;
        }
        self.retarget();
    }

    // MARK: Calibration

    /// Show the "face forward" sheet (first use, or after switching cameras).
    pub fn begin_calibration(&mut self) {
        self.message = None;
        self.refresh_cameras();
        self.calibration_visible = true;
        self.phase = CalibrationPhase::Ready;
        self.calibration_problem = None;
        self.update_camera();
        self.retarget(); // hold the speakers still (facing forward) while calibrating
    }

    /// Start (or Try again): count down, then capture.
    pub fn start_calibration(&mut self) {
        self.calibration_problem = None;
        self.phase = CalibrationPhase::Countdown;
        self.phase_deadline = uptime() + COUNTDOWN_SECONDS;
        self.countdown = COUNTDOWN_SECONDS as i64;
        if self.timer.is_none() {
            self.timer = Some(every(0.1, 0.0, || act(|s| s.head.calibration_tick())));
        }
    }

    fn calibration_tick(&mut self) {
        let now = uptime();
        match self.phase {
            CalibrationPhase::Countdown => {
                let left = self.phase_deadline - now;
                self.countdown = left.ceil().max(0.0) as i64;
                if left <= 0.0 {
                    self.phase = CalibrationPhase::Capturing;
                    self.samples.clear();
                    self.phase_deadline = now + CAPTURE_SECONDS;
                }
            }
            CalibrationPhase::Capturing if now >= self.phase_deadline => self.finish_capture(),
            CalibrationPhase::Capturing => {}
            CalibrationPhase::Sliding => {
                self.countdown = (self.phase_deadline - now).ceil().max(0.0) as i64;
                if now >= self.phase_deadline {
                    self.finish_slide()
                }
            }
            _ => self.stop_timer(),
        }
    }

    fn finish_capture(&mut self) {
        if self.samples.len() < MINIMUM_SAMPLES {
            self.stop_timer();
            self.phase = CalibrationPhase::Failed;
            self.calibration_problem =
                Some("The camera couldn't see your face. Make sure it can see you, then try again.".into());
            return play("Basso");
        }
        // Until the next step measures it, or if that fails or is cancelled: what was measured for this camera before.
        let known = self.calibration.as_ref().filter(|c| c.camera_id == self.camera_id).map(|c| c.degrees_per_width);
        self.set_forward(median(&self.samples), known.unwrap_or(HeadCalibration::TYPICAL_DEGREES_PER_WIDTH));
        play("Tink");
        self.phase = CalibrationPhase::Sliding;
        self.countdown = SLIDE_SECONDS as i64;
        self.phase_deadline = uptime() + SLIDE_SECONDS;
    }

    fn finish_slide(&mut self) {
        self.stop_timer();
        self.phase = CalibrationPhase::Done;
        let measured = HeadCalibration::measure_shift(&self.samples);
        if let (Some(k), Some(c)) = (measured, &self.calibration) {
            self.set_forward(c.forward, k);
            return play("Tink");
        }
        self.calibration_problem = Some(
            "Straight ahead is set, but the sideways movement couldn't be measured, so turns may read a little too large \
             or too small. For better results try again: move further to each side, and keep your nose pointing the same way."
                .into(),
        );
        play("Basso");
    }

    fn set_forward(&mut self, forward: RawPose, degrees_per_width: f64) {
        let RawPose { yaw, pitch, x, y } = forward;
        let number = NSNumber::new_f64;
        let place = defaults::json_object(&[
            ("yaw", &number(yaw)),
            ("pitch", &number(pitch)),
            ("x", &number(x)),
            ("y", &number(y)),
        ]);
        let (id, k) = (NSString::from_str(&self.camera_id), number(degrees_per_width));
        defaults::set_json(
            CALIBRATION,
            &defaults::json_object(&[("cameraID", &id), ("forward", &place), ("degreesPerWidth", &k)]),
        );
        log::notice(
            Channel::System,
            &format!(
                "head tracking forward set: yaw {yaw:.1}°, pitch {pitch:.1}°, face at {x:.2}, {y:.2}, \
                 {degrees_per_width:.0}° per picture width"
            ),
        );
        self.calibration = Some(HeadCalibration { camera_id: self.camera_id.clone(), forward, degrees_per_width });
    }

    /// Make the direction the listener is looking right now (the last half second) straight ahead.
    pub fn recenter(&mut self) {
        if self.recent.len() < 3 {
            self.message = Some("Can't recenter: the camera can't see your face right now.".into());
            return;
        }
        let Some(k) = self.calibration.as_ref().map(|c| c.degrees_per_width) else { return };
        self.message = None;
        self.set_forward(median(&self.recent.iter().map(|r| r.1).collect::<Vec<_>>()), k);
        self.retarget();
    }

    fn stop_timer(&mut self) {
        if let Some(t) = self.timer.take() {
            t.invalidate();
        }
    }

    /// Done button.
    pub fn finish_calibration(&mut self) {
        self.close_calibration();
        self.face_forward();
    }

    /// Cancel, or the sheet was dismissed. Head tracking stays on (so the camera can still be changed); without
    /// straight ahead for the selected camera it's paused with the speakers facing forward until it's set.
    pub fn cancel_calibration(&mut self) {
        if !self.calibration_visible {
            return;
        }
        self.close_calibration();
        if self.enabled && !self.calibrated() {
            self.message = Some(
                "Paused: straight ahead isn't set for this camera. Pick a camera that can see you, then press Set \
                 straight ahead…"
                    .into(),
            );
        }
        self.face_forward();
    }

    fn close_calibration(&mut self) {
        self.stop_timer();
        self.calibration_visible = false;
        self.phase = CalibrationPhase::Ready;
        self.samples.clear();
    }
}

/// None for a calibration from version 2.0 or earlier, which didn't note where the face was: it has to be made again.
fn load_calibration() -> Option<HeadCalibration> {
    let d = defaults::json(CALIBRATION)?;
    let camera = d.objectForKey(&NSString::from_str("cameraID"))?;
    let forward = defaults::as_json(&*d.objectForKey(&NSString::from_str("forward"))?)?;
    Some(HeadCalibration {
        camera_id: camera.downcast_ref::<NSString>()?.to_string(),
        forward: RawPose {
            yaw: defaults::json_f64(&forward, "yaw")?,
            pitch: defaults::json_f64(&forward, "pitch")?,
            x: defaults::json_f64(&forward, "x")?,
            y: defaults::json_f64(&forward, "y")?,
        },
        degrees_per_width: defaults::json_f64(&d, "degreesPerWidth")?,
    })
}

fn play(sound: &str) {
    if let Some(s) = NSSound::soundNamed(&NSString::from_str(sound)) {
        s.play();
    }
}

fn median(v: &[RawPose]) -> RawPose {
    let m = |f: fn(&RawPose) -> f64| {
        let mut s: Vec<f64> = v.iter().map(f).collect();
        s.sort_by(f64::total_cmp);
        let n = s.len();
        if n % 2 == 1 {
            s[n / 2]
        } else {
            (s[n / 2 - 1] + s[n / 2]) / 2.0
        }
    };
    RawPose { yaw: m(|p| p.yaw), pitch: m(|p| p.pitch), x: m(|p| p.x), y: m(|p| p.y) }
}

type EarPair = Arc<[Vec<f64>; 2]>;

/// Directional BRIRs loaded for head tracking, resampled to the convolver's rate. Holds the ones used last, up to a
/// size in memory: a number of entries alone says little when one can take 200 KB or 20 MB.
#[derive(Default)]
struct IrCache {
    rate: f64,
    max_length: usize,
    store: BTreeMap<Direction, EarPair>,
    /// Least recently used first.
    order: VecDeque<Direction>,
    bytes: usize,
}

impl IrCache {
    /// About 170 directions of 0.5 s at 48 kHz.
    const MAX_BYTES: usize = 64 << 20;

    fn ir(&mut self, d: Direction, path: &Path, rate: f64, max_length: usize) -> Result<EarPair, String> {
        if rate != self.rate || max_length != self.max_length {
            *self = IrCache { rate, max_length, ..Default::default() };
        }
        if let Some(hit) = self.get(d) {
            return Ok(hit);
        }
        let (mut ears, from) = open_directional(path)?;
        if from != rate {
            let resampled = resample_all(&[&ears[0], &ears[1]], from, rate);
            ears = resampled.try_into().map_err(|_| "It couldn't be resampled.")?;
        }
        for ear in &mut ears {
            ear.truncate(max_length);
            ear.shrink_to_fit();
        }
        let ir = Arc::new(ears);
        self.insert(d, ir.clone(), Self::MAX_BYTES);
        Ok(ir)
    }

    fn get(&mut self, d: Direction) -> Option<EarPair> {
        let hit = self.store.get(&d)?.clone();
        self.order.retain(|o| *o != d);
        self.order.push_back(d);
        Some(hit)
    }

    /// Add an entry that isn't there yet, making room for it. The newest one always stays, whatever its size.
    fn insert(&mut self, d: Direction, ir: EarPair, max_bytes: usize) {
        let size = |ir: &EarPair| ir.iter().map(|ear| size_of_val(&ear[..])).sum::<usize>();
        self.bytes += size(&ir);
        self.store.insert(d, ir);
        self.order.push_back(d);
        while self.bytes > max_bytes && self.order.len() > 1 {
            let oldest = self.order.pop_front().and_then(|d| self.store.remove(&d));
            self.bytes -= oldest.as_ref().map_or(0, size);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_cache_keeps_what_was_used_last_within_its_size() {
        let mut c = IrCache::default();
        let d = |a| Direction::new(0, a);
        let ir = |n| Arc::new([vec![0.0; n], vec![0.0; n]]); // 16 n bytes
        for a in 0..3 {
            c.insert(d(a), ir(100), 4800);
        }
        assert!(c.get(d(0)).is_some()); // so 1 is now the least recently used
        c.insert(d(3), ir(100), 4800);
        assert!(c.get(d(1)).is_none() && c.get(d(0)).is_some() && c.get(d(2)).is_some());
        assert_eq!((c.bytes, c.store.len(), c.order.len()), (4800, 3, 3));
        // One that is larger than the whole cache replaces everything, and is replaced in turn.
        c.insert(d(9), ir(1000), 4800);
        assert_eq!((c.bytes, c.store.len(), c.order.len()), (16_000, 1, 1));
        c.insert(d(1), ir(100), 4800);
        assert_eq!((c.bytes, c.store.len()), (1600, 1));
    }
}
