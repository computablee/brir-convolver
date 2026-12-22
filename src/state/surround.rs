//! The bundled surround device (being the macOS output, and giving that back), and the speaker test.

use super::*;
use crate::log::{self, Channel};
use crate::main_queue::in_background;
use crate::surround_test;
use objc2_foundation::NSException;
use std::ptr::NonNull;
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::sync::OnceLock;

impl AppState {
    /// Make the surround device the macOS output, remembering what it replaces (e.g. GraphWorks EQ).
    pub(super) fn claim_default_output(&self) {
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
    pub(super) fn restore_default_output(&self) {
        give_output_back(self.virtual_device.or_else(virtual_device::device_id));
        defaults::remove(RESTORE_OUTPUT);
    }

    /// The macOS output changed away from the surround device while it was in use: treat the new device
    /// as where the convolved audio should go, and take the default back. If this keeps happening
    /// (another app insists on being the default), give up rather than fight.
    pub(super) fn reclaim_default_output(&mut self, new_device: ObjectId) {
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
    pub(super) fn check_for_feedback_loop(&mut self) {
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

    pub(super) fn suspend_surround(&mut self, message: String) {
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
        // The menu item can be chosen at any time, also while a test is on.
        if self.test_playing || !self.running {
            return;
        }
        let rate = self.convolver().map(|c| c.sample_rate.to_bits());
        let Some(ir) = rate.and_then(|r| self.ir_cache.get(&r)).cloned() else { return };
        let sound = self.test_sound.clone();
        self.test_playing = true;
        self.test_speaker = None;
        self.test_request += 1;
        let request = self.test_request;
        in_background(move || {
            let result = surround_test::make(&sound, &ir);
            on_main(move || {
                act(move |s| {
                    // Stopped meanwhile, by the user or because the pipeline was rebuilt, perhaps at another rate.
                    if request != s.test_request {
                        return;
                    }
                    match result {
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
                    }
                })
            });
        });
    }
    pub fn stop_surround_test(&mut self) {
        self.test_request += 1;
        if let Some(c) = self.convolver().filter(|c| c.test_active()) {
            c.stop_test() // `update_test_state` sees it end
        } else {
            self.test_playing = false; // it was still being prepared
        }
    }
}

/// Returns the device that is the macOS output again, if the surround device was and what it replaced is connected.
fn give_output_back(surround: Option<ObjectId>) -> Option<ObjectId> {
    surround.filter(|s| ca::default_output_device() == Some(*s))?;
    let replaced = defaults::string(RESTORE_OUTPUT).and_then(|uid| ca::device_for_uid(&uid))?;
    ca::set_default_output_device(replaced).then_some(replaced)
}

/// If the app is ended by a panic, or by an exception from one of Apple's frameworks, put the macOS output back first.
/// Otherwise it stays on the surround device, which nobody listens to any more, and the Mac is silent until the output is
/// changed by hand.
///
/// Code that can recover should do so instead of getting here. (`quit` does this when the app ends as it should.)
///
/// Call it once NSApplication exists: that sets an exception handler of its own, which is kept and called afterwards.
pub fn put_output_back_on_failure() {
    let print = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        print(info);
        before_failing(&info.to_string());
    }));
    type Handler = extern "C" fn(NonNull<NSException>);
    extern "C" {
        fn NSGetUncaughtExceptionHandler() -> Option<Handler>;
        fn NSSetUncaughtExceptionHandler(handler: Option<Handler>);
    }
    static APPKIT: OnceLock<Option<Handler>> = OnceLock::new();
    extern "C" fn uncaught(exception: NonNull<NSException>) {
        // SAFETY: Foundation passes the exception, which outlives the call.
        let e = unsafe { exception.as_ref() };
        before_failing(&format!("{}: {}", e.name(), e.reason().map_or(String::new(), |r| r.to_string())));
        if let Some(handler) = APPKIT.get().copied().flatten() {
            handler(exception)
        }
    }
    // SAFETY: the handlers have the signature Foundation documents, and stay valid for the life of the app.
    unsafe {
        APPKIT.get_or_init(|| NSGetUncaughtExceptionHandler());
        NSSetUncaughtExceptionHandler(Some(uncaught));
    }
}

/// The app is about to end, in a state that can't be known; nothing of its own is used here. The setting is left as it
/// is: the next start of the pipeline replaces or removes it.
fn before_failing(why: &str) {
    static FAILED: AtomicBool = AtomicBool::new(false);
    if FAILED.swap(true, Relaxed) {
        return; // the first one is already seeing to it
    }
    log::error(Channel::System, &format!("closing after an error in the app: {why}"));
    // Core Audio may be waiting for this very thread (its own, say), so ask from another one, and not for long.
    let (tell, done) = std::sync::mpsc::channel();
    let ask = move || {
        if let Some(d) = give_output_back(virtual_device::device_id()) {
            let name = ca::device_name(d).unwrap_or("the previous device".into());
            log::notice(Channel::System, &format!("macOS output put back to {name}"));
        }
        let _ = tell.send(());
    };
    if std::thread::Builder::new().spawn(ask).is_ok() {
        let _ = done.recv_timeout(Duration::from_secs(1));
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
