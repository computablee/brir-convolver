//! Audio devices and other apps' audio, and what happens when either change.

use super::*;
use crate::log::{self, Channel};

impl AppState {
    pub(super) fn refresh_devices(&mut self) {
        self.devices = ca::output_devices();
        self.devices.retain(|d| d.uid != virtual_device::UID);
        self.input_devices = ca::input_devices();
        self.virtual_device = virtual_device::device_id();
    }

    /// Where convolved audio goes: the chosen device, else the macOS output — or, while the surround device
    /// is the macOS output, the device it replaced (e.g. GraphWorks EQ).
    pub(super) fn resolved_output(&self) -> Option<(String, ObjectId)> {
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

    pub(super) fn exclusion_patterns(&self) -> Vec<String> {
        let extra = self.extra_exclusions.split([',', '\n']).map(|s| s.trim().to_lowercase());
        ["graphworks", "gweq"].map(String::from).into_iter().chain(extra.filter(|s| !s.is_empty())).collect()
    }

    /// Other apps whose audio must be left alone.
    pub(super) fn excluded_apps(&self) -> Vec<ca::ProcessInfo> {
        let patterns = self.exclusion_patterns();
        let me = std::process::id() as i32;
        let mut apps = ca::process_objects();
        apps.retain(|p| {
            let hay = format!("{} {}", p.bundle_id, p.path).to_lowercase();
            p.pid != me && patterns.iter().any(|x| hay.contains(x))
        });
        apps
    }

    pub(super) fn compute_exclusions(&self) -> Exclusions {
        let apps = self.excluded_apps();
        Exclusions {
            ids: apps.iter().map(|p| p.object_id).chain(ca::own_process_object()).collect(),
            names: apps.iter().map(|p| p.display_name()).collect(),
        }
    }
    pub fn apply_exclusion_changes(&mut self) {
        self.restart_if_running()
    }

    pub(super) fn install_system_listeners(&mut self) {
        let listen = |selector, f: fn(&mut AppState)| Listener::new(ca::SYSTEM, selector, move || act(f));
        self._system_listeners = vec![
            listen(kAudioHardwarePropertyDefaultOutputDevice, AppState::default_output_changed),
            listen(kAudioHardwarePropertyDevices, AppState::device_list_changed),
            listen(kAudioHardwarePropertyProcessObjectList, AppState::process_list_changed),
        ];
    }

    pub(super) fn default_output_changed(&mut self) {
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

    pub(super) fn device_list_changed(&mut self) {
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

    pub(super) fn process_list_changed(&mut self) {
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
}
