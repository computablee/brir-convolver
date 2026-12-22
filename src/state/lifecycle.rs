//! Starting, restarting and stopping the audio pipeline.

use super::*;
use super::loading::NO_BRIR;
use crate::log::{self, Channel};
use crate::pipeline::Config;

impl AppState {
    pub(super) fn restart_if_running(&mut self) {
        self.schedule_restart("setting changed", 0.25)
    }

    pub(super) fn schedule_restart(&mut self, reason: &str, delay: f64) {
        if !self.enabled {
            return;
        }
        let when = if delay > 0.25 { format!(" (in {delay:.0} s)") } else { String::new() };
        log::notice(Channel::Pipeline, &format!("restart requested: {reason}{when}"));
        self.restart_request += 1;
        self.restart_pending = true;
        let request = self.restart_request;
        on_main_after(delay, move || {
            act(move |s| {
                if request == s.restart_request {
                    s.restart_pending = false;
                    s.start()
                }
            })
        });
    }

    /// Rebuild after the watchdog finds the capture path broken, waiting longer each time it keeps happening
    /// (0.25 s, then 2, 5 and 15 s within a minute) so a persistent problem doesn't become a rebuild loop.
    pub(super) fn watchdog_restart(&mut self, reason: &str) {
        // The checks go on every 2 s while a restart is waiting, and a new request replaces the one before. Asking again
        // each time would put a wait of more than 2 s off for ever, and would make a setting that was just changed wait
        // as long as the watchdog does.
        if self.restart_pending {
            return;
        }
        let times = note_time(&mut self.watchdog_restarts, 60);
        self.schedule_restart(reason, [0.25, 2.0, 5.0, 15.0][times.min(4) - 1]);
        self.watchdog_request = Some(self.restart_request);
    }

    /// The capture path works. If it was broken and is about to be rebuilt, leave it alone instead: a rebuild
    /// interrupts the audio.
    pub(super) fn watchdog_satisfied(&mut self) {
        // Another reason to restart may have come up since; that one stands.
        if self.watchdog_request.take().is_some_and(|r| r == self.restart_request) {
            self.restart_request += 1;
            self.restart_pending = false;
            self.last_error = None;
            log::notice(Channel::Health, "audio came back by itself; not rebuilding the capture path");
        }
    }

    pub(super) fn start(&mut self) {
        let format = self.source_ir.as_ref().map_or("none", |ir| &ir.format);
        log::notice(Channel::Pipeline, &format!("start (BRIR {format}, partition {})", self.block_size));
        self.stop(true);
        if !self.enabled {
            return;
        }
        let Some(source) = self.source_ir.clone() else {
            if self.pending_load.is_some() {
                self.status = "Loading the BRIR…".into(); // and then this runs again
            } else {
                self.status = NO_BRIR.into();
                self.restore_default_output();
            }
            return;
        };
        // Reading an input device (the surround device or another loopback) counts as microphone access.
        // Without it macOS delivers silence rather than an error, so ask first. This comes before making the surround
        // device the macOS output: until we can read it, everything sent there would be lost and the Mac silent.
        if !self.using_system_tap() {
            match camera::authorization(camera::audio()) {
                AVAuthorizationStatus::Authorized => {}
                AVAuthorizationStatus::NotDetermined => {
                    self.restore_default_output();
                    self.status = "Waiting for microphone permission…".into();
                    camera::request_access(camera::audio(), |_| {
                        act(|s| s.schedule_restart("microphone permission answered", 0.25))
                    });
                    return;
                }
                _ => {
                    self.restore_default_output();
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
        // The BRIR is resampled there too, now that the rate is known.
        let generation = self.start_generation;
        self.status = "Starting…".into();
        let resampled = self.ir_cache.clone();
        self.pipeline_queue.exec_async(move || {
            let prepared = Pipeline::prepare(&config).map(|p| {
                let known = resampled.get(&p.sample_rate.to_bits()).cloned();
                let ir = known.unwrap_or_else(|| Arc::new(source.resampled(p.sample_rate)));
                (p, ir)
            });
            on_main(move || act(move |s| s.finish_start(generation, prepared, dev, exclusions)));
        });
    }

    /// Second half of `start()`, back on the main thread once the capture path exists.
    pub(super) fn finish_start(
        &mut self,
        generation: usize,
        prepared: Result<(Pipeline, Arc<BrirSet>), String>,
        dev: ObjectId,
        exclusions: Exclusions,
    ) {
        if generation != self.start_generation || !self.enabled {
            return; // superseded by a later start, stop or BRIR; dropping the pipeline tears it down
        }
        let Err(e) = prepared.and_then(|(p, ir)| self.run(p, ir, dev, exclusions)) else { return };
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
    pub(super) fn run(
        &mut self,
        mut p: Pipeline,
        ir: Arc<BrirSet>,
        dev: ObjectId,
        exclusions: Exclusions,
    ) -> Result<(), String> {
        let rate = p.sample_rate;
        self.ir_cache.insert(rate.to_bits(), ir.clone());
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
        self.last_active_tick = vec![meters::NEVER; roles.len()];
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
        self.meter_timer = Some(every(1.0 / meters::METER_RATE, 0.01, meters::poll_meters));
        Ok(())
    }

    pub fn stop(&mut self, keep_enabled: bool) {
        self.start_generation += 1;
        self.watchdog_request = None;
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
        self.test_request += 1;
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
}
