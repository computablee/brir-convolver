//! Levels, delays and load for display, and the watchdog that rebuilds the capture path when Core Audio stops it.

use super::*;
use crate::log::{self, Channel};
use crate::pipeline::{ticks_to_seconds, RenderContext};
use std::sync::atomic::Ordering::Relaxed;

const ACTIVITY_THRESHOLD_DB: f64 = -70.0;
pub(super) const METER_RATE: f64 = 15.0;
/// 20 s.
const ACTIVITY_HOLD_TICKS: i64 = 300;
pub(super) const NEVER: i64 = i64::MIN / 2;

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
    pub(super) fn new() -> Self {
        Meters { out: [-120.0; 2], ..Default::default() }
    }
}


/// The realtime side's counters at a health check.
#[derive(Clone, Copy)]
pub(super) struct Health {
    input: (f64, u64),
    output: (f64, u64),
    callbacks: u64,
    starved: u64,
    overruns: u64,
    jumps: (u64, u64),
    no_output: u64,
}
impl Health {
    pub(super) fn read(r: &RenderContext) -> Self {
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

impl AppState {
    /// Returns whether anything shown has changed.
    pub(super) fn update_meters(&mut self) -> bool {
        let camera_stalled = self.head.check_camera();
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

        let mut changed = camera_stalled || m != self.meters;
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
    pub(super) fn update_receiving_summary(&mut self) -> bool {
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

    pub(super) fn update_test_state(&mut self, c: &Convolver) -> bool {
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
    pub(super) fn check_health(&mut self, r: &RenderContext) {
        let now = Health::read(r);
        let Some(prev) = self.health.replace(now) else { return };
        let Some(p) = &self.pipeline else { return };
        let ticks = ticks_to_seconds();
        let rate = |now: (f64, u64), prev: (f64, u64)| {
            // 0: there had been no callback yet at the previous check.
            if prev.1 != 0 && now.1 > prev.1 {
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
        } else {
            self.watchdog_satisfied();
        }
    }

    /// With AirPods, Apple Music plays Dolby Atmos tracks through head-tracked Spatial Audio, which bypasses the
    /// system tap: the tap then hears silence while Music is muted. Detect that and say what to do.
    pub(super) fn check_silent_tap(&mut self) {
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
}

pub(super) fn poll_meters() {
    let changed = STATE.with(|cell| match cell.try_borrow_mut() {
        Ok(mut s) => s.as_mut().is_some_and(AppState::update_meters),
        Err(_) => false,
    });
    if changed {
        crate::ui::readings_changed();
    }
}
