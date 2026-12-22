//! Reading BRIR files and folders, speaker positions, and the analysis of what's loaded.

use super::*;
use crate::main_queue::in_background;

/// Shown while convolution is on but there's nothing to convolve with.
pub(super) const NO_BRIR: &str = "Load a BRIR file to start";

/// A BRIR file or folder, read and checked.
struct Loaded {
    set: BrirSet,
    folder: Option<DirectionalFolder>,
    /// Channels in the file; 0 for a folder.
    channels: usize,
    /// How the file stores its samples, e.g. "24-bit PCM, "; empty for a folder.
    encoding: String,
}

impl Loaded {
    fn read(
        path: &Path,
        order: ChannelOrder,
        mapping: SpeakerOrder,
        positions: &BTreeMap<Speaker, Direction>,
    ) -> Result<Loaded, String> {
        if path.is_dir() {
            let folder = DirectionalFolder::open(path)?;
            let set = BrirSet::from_folder(&folder, positions)?;
            return Ok(Loaded { set, folder: Some(folder), channels: 0, encoding: String::new() });
        }
        let wav = WavFile::open(path)?;
        let encoding = format!("{}-bit {}, ", wav.bits_per_sample, if wav.is_float { "float" } else { "PCM" });
        let channels = wav.channel_count();
        let set = BrirSet::from_channels(wav.channels, wav.sample_rate, order, mapping)?;
        Ok(Loaded { set, folder: None, channels, encoding })
    }
}

impl AppState {
    /// Load a BRIR file or folder. A different one starts the adaptive preamp again from 0 dB. What is playing goes on
    /// until the new BRIR has been read.
    pub fn load_ir(&mut self, path: &Path, keep_preamp: bool) {
        self.load_request += 1;
        let request = self.load_request;
        self.pending_load = Some((path.into(), keep_preamp));
        if self.source_ir.is_none() || path != Path::new(&self.ir_path) {
            self.ir_info = format!("{} — loading…", file_name(path));
        }
        let path = path.to_path_buf();
        let (order, mapping) = (self.channel_order, self.multichannel_mapping);
        let positions = self.speaker_positions.clone();
        // Not on the main thread: a file in iCloud that has to be downloaded first, or on a network volume that's gone
        // to sleep, would freeze the app, and at launch even before its window is there.
        in_background(move || {
            let loaded = Loaded::read(&path, order, mapping, &positions);
            on_main(move || {
                act(move |s| {
                    if request == s.load_request {
                        s.pending_load = None;
                        s.finish_load(&path, loaded, keep_preamp)
                    }
                })
            });
        });
    }

    fn finish_load(&mut self, path: &Path, loaded: Result<Loaded, String>, keep_preamp: bool) {
        let Loaded { set, folder, channels, encoding } = match loaded {
            Ok(l) => l,
            Err(e) => return self.unload_ir(e),
        };
        self.directional_folder = folder;
        self.ir_channels = channels;
        self.head.set_available(self.is_directional_folder());
        self.ir_info = format!(
            "{} — {} ({}), {} Hz, {encoding}{} samples ({:.0} ms)",
            file_name(path),
            set.format,
            set.speaker_list(),
            set.sample_rate as i64,
            set.len(),
            set.len() as f64 / set.sample_rate * 1000.0
        );
        self.chosen_directions = set.chosen.clone();
        self.available_pairs = set.available_pairs();
        if !self.available_pairs.contains(&self.analysis_pair) {
            self.analysis_pair = SpeakerPair::ALL[0];
        }
        let set = Arc::new(set);
        self.ir_cache = HashMap::from([(set.sample_rate.to_bits(), set.clone())]);
        self.source_ir = Some(set);
        self.analyze();
        self.ir_error = None;
        let path = path.to_string_lossy();
        let is_new_file = path != self.ir_path;
        self.ir_path = path.into_owned();
        defaults::set_string("irPath", &self.ir_path);
        if !keep_preamp || is_new_file {
            self.reset_preamp();
        }
        if self.running {
            self.restart_if_running();
        } else if self.enabled {
            // Nothing is playing (at launch, usually), so there's nothing to gain by waiting for more changes.
            self.start();
        }
    }

    /// A BRIR couldn't be loaded: say why, and stop.
    fn unload_ir(&mut self, error: String) {
        self.ir_error = Some(error);
        self.source_ir = None;
        self.ir_channels = 0;
        self.available_pairs.clear();
        self.directional_folder = None;
        self.head.set_available(false);
        self.chosen_directions.clear();
        self.ir_info = "No BRIR loaded".into();
        self.stop(true);
        if self.enabled {
            self.status = NO_BRIR.into();
        }
        // Without a BRIR nothing reads the surround device, so audio sent to it would never be heard.
        self.restore_default_output();
    }

    pub(super) fn reload_ir(&mut self) {
        // If one is being read just now, it was asked for before this change, and it's that one that's wanted.
        if let Some((path, keep_preamp)) = self.pending_load.clone() {
            self.load_ir(&path, keep_preamp);
        } else if !self.ir_path.is_empty() {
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

    pub(super) fn analyze(&mut self) {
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

    pub(super) fn positions_changed(&mut self) {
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
    pub(super) fn roles(&self, channels: usize) -> Vec<InputRole> {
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
}
