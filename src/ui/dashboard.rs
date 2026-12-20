//! The main window: the controls used all the time across the top, the analysis of the BRIR with the levels beside
//! it, the audio's route below, and a line of status at the bottom. Everything else is in Settings.

use super::analysis::{self, AnalysisPane, Choices};
use super::form::{canvas, FormView};
use super::kit::*;
use super::settings::{self, Pane};
use crate::head_tracking::HeadTracking;
use crate::state::{act, AppState};
use objc2::rc::Retained;
use objc2_app_kit::*;
use objc2_foundation::*;
use std::collections::{HashMap, HashSet};
use std::path::Path;

const HEADER: f64 = 64.0;
const SIDE: f64 = 264.0;
const ROUTE: f64 = 52.0;
const STATUS: f64 = 30.0;
const PAD: f64 = 16.0;
/// Space at the window's left and right edges.
const EDGE: f64 = 20.0;

pub const MIN_SIZE: NSSize = NSSize { width: analysis::MIN_WIDTH + SIDE, height: 700.0 };

pub struct Dashboard {
    pub view: Retained<FormView>,
    pub analysis: AnalysisPane,
    widgets: HashMap<&'static str, Widget>,
    /// The widgets that are part of what is being shown.
    used: HashSet<&'static str>,
    /// Hairlines between the areas: below the header, beside and below the analysis, and above the status.
    lines: [Retained<NSBox>; 4],
}

/// Something to act on, shown under the header until it is dealt with.
struct Notice {
    key: &'static str,
    ink: Ink,
    text: String,
    /// A button that deals with it: its key, title and action.
    button: Option<(&'static str, &'static str, fn())>,
}

fn dropped(path: &Path) {
    let path = path.to_path_buf();
    act(move |s| s.load_ir(&path, false))
}

impl Dashboard {
    pub fn new(choices: Choices) -> Dashboard {
        let view = canvas(super::changed, dropped);
        let analysis = AnalysisPane::new(&view, choices);
        let lines = std::array::from_fn(|_| {
            let line = color_box(&NSColor::separatorColor(), 0.0);
            view.addSubview(&line);
            line
        });
        Dashboard { view, analysis, widgets: HashMap::new(), used: HashSet::new(), lines }
    }

    /// The widget showing `elem` under this name, made or changed as needed.
    fn put(&mut self, key: &'static str, elem: Elem) -> &Widget {
        self.used.insert(key);
        if self.widgets.get(key).is_some_and(|w| !w.fits(&elem)) {
            self.widgets.remove(key).iter().for_each(Widget::remove);
        }
        let view: &NSView = &self.view;
        let w = self.widgets.entry(key).or_insert_with(|| Widget::new(&elem, view));
        w.update(&elem);
        w
    }
    /// Show `elem` with its left edge at `x`, centred on `mid`, at most `room` wide; returns its width.
    fn after(&mut self, key: &'static str, elem: Elem, x: f64, mid: f64, room: f64) -> f64 {
        let w = self.put(key, elem);
        let s = w.size(room.max(20.0));
        w.place(rect(x, mid - s.height / 2.0, s.width, s.height));
        s.width
    }
    /// Show `elem` with its right edge at `right`, centred on `mid`; returns its width.
    fn before(&mut self, key: &'static str, elem: Elem, right: f64, mid: f64) -> f64 {
        let w = self.put(key, elem);
        let s = w.size(400.0);
        w.place(rect(right - s.width, mid - s.height / 2.0, s.width, s.height));
        s.width
    }
    /// Show `elem` below `y`, `width` wide; returns its height.
    fn below(&mut self, key: &'static str, elem: Elem, x: f64, y: f64, width: f64) -> f64 {
        let w = self.put(key, elem);
        let s = w.size(width);
        w.place(rect(x, y, s.width, s.height));
        s.height
    }

    pub fn update(&mut self, s: &AppState) {
        let NSSize { width, height } = self.view.bounds().size;
        set_scale(self.view.window().map_or(1.0, |w| w.backingScaleFactor()));
        self.used.clear();

        self.header(s, width);
        let top = self.notices(s, width);
        let bottom = height - STATUS - ROUTE;
        let chart = rect(0.0, top, width - SIDE, (bottom - top).max(100.0));
        self.analysis.set_frame(chart);
        self.analysis.update(s);
        self.levels(s, width - SIDE + PAD, top + PAD, SIDE - 2.0 * PAD);
        self.route(s, width, bottom + ROUTE / 2.0);
        self.status(s, width, height - STATUS / 2.0);

        let lines = [
            rect(0.0, top - 1.0, width, 1.0),
            rect(width - SIDE, top, 1.0, bottom - top),
            rect(0.0, bottom, width, 1.0),
            rect(0.0, height - STATUS, width, 1.0),
        ];
        for (line, frame) in self.lines.iter().zip(lines) {
            if line.frame() != frame {
                line.setFrame(frame);
            }
        }
        self.view.set_drop_area(rect(4.0, 4.0, width - 8.0, height - 8.0));
        let used = &self.used;
        self.widgets.retain(|key, w| {
            let keep = used.contains(key);
            if !keep {
                w.remove();
            }
            keep
        });
    }

    /// The switch that turns convolution on, the BRIR, and the two ways of hearing the audio without it.
    fn header(&mut self, s: &AppState, width: f64) {
        let mid = HEADER / 2.0;
        let power = Elem::Switch {
            label: "Convolution".into(),
            on: s.enabled,
            enabled: true,
            big: true,
            action: Action::Flag(|on| act(move |s| s.set_enabled(on))),
        };
        let mut x = EDGE;
        x += self.after("power", power, x, mid, 80.0) + 10.0;
        let state = match (s.enabled, s.ab_held, s.bypass) {
            (false, ..) => "Off",
            (_, true, _) => "On · A/B: original",
            (_, _, true) => "On · bypassed",
            _ => "On",
        };
        self.below("power title", text(Font::Header, Ink::Primary, "Convolution"), x, mid - 17.0, 120.0);
        self.below("power state", text(Font::Callout, Ink::Secondary, state), x, mid + 1.0, 120.0);
        x += 120.0 + 12.0;

        let mut right = width - EDGE;
        let bypass = Elem::Toggle {
            title: "Bypass".into(),
            on: s.bypass,
            enabled: s.enabled,
            help: "Pass the audio through untouched, without the BRIR or the preamp. Multichannel input is mixed down to \
                   stereo.",
            action: Action::Flag(|on| act(move |s| s.set_bypass(on))),
        };
        right -= self.before("bypass", bypass, right, mid) + 10.0;
        let hold = Elem::HoldButton {
            title: if s.ab_held { "Original (dry)" } else { "Hold for A/B" },
            held: s.ab_held,
            enabled: s.running && !s.bypass,
            action: Action::Hold(|pressed| act(move |s| s.set_ab_held(pressed.is_some()))),
        };
        right -= self.before("ab", hold, right, mid) + 24.0;

        x += self.after("brir symbol", Elem::Symbol { name: "waveform.path.ecg", ink: Ink::Accent }, x, mid, 40.0) + 10.0;
        let choose = button("Choose…", true, super::choose_brir)
            .help("Choose a true-stereo, HeSuVi 14-channel or ASH 16-channel WAV, or a folder of ASH directional BRIRs.");
        let button_width = self.put("choose", choose).size(200.0).width;
        let room = right - x - button_width - 12.0;
        let (name, details) = s.ir_info.split_once(" — ").unwrap_or((&s.ir_info, "Drop a WAV or a folder anywhere in this window"));
        let one_line = |font, ink, s: &str| {
            Elem::Text(Text { text: s.into(), font, ink, selectable: false, max_lines: 1, help: s.into() })
        };
        let name_width = self.after("brir name", one_line(Font::Header, Ink::Primary, name), x, mid - 9.0, room);
        let details_width = self.after("brir details", one_line(Font::Callout, Ink::Secondary, details), x, mid + 9.0, room);
        let choose = &self.widgets["choose"];
        let size = choose.size(200.0);
        choose.place(rect(x + name_width.max(details_width) + 12.0, mid - size.height / 2.0, size.width, size.height));
    }

    /// Problems and warnings, one per line; returns where they end.
    fn notices(&mut self, s: &AppState, width: f64) -> f64 {
        let m = &s.meters;
        let mut notices = vec![];
        let mut notice = |key, ink, text: String, button| notices.push(Notice { key, ink, text, button });
        if let Some(e) = &s.ir_error {
            notice("ir error", Ink::Red, e.clone(), None);
        }
        if let Some(e) = &s.last_error {
            notice("error", Ink::Red, e.clone(), None);
        }
        if s.surround_suspended {
            let resume: fn() = || act(AppState::resume_surround);
            notice("suspended", Ink::Orange, "Surround device paused.".into(), Some(("resume", "Re-enable", resume)));
        }
        if let Some(m) = &s.head.message {
            notice("head", Ink::Orange, m.clone(), None);
        }
        if s.running {
            if let Some(hint) = &s.capture_hint {
                notice("hint", Ink::Orange, hint.clone(), None);
            }
            if m.non_finite_input > 0 {
                let text = format!("{} input samples were NaN or infinite and were replaced with silence.", m.non_finite_input);
                notice("nan", Ink::Orange, text, None);
            }
            if m.clips > 0 {
                let text = format!("{} samples over 0 dBFS (bypass or A/B passthrough).", m.clips);
                let reset: fn() = || act(AppState::reset_clips);
                notice("clips", Ink::Orange, text, Some(("reset clips", "Reset", reset)));
            }
        }
        let mut y = HEADER;
        if notices.is_empty() {
            return y + 1.0;
        }
        for n in notices {
            let mut right = width - EDGE;
            if let Some((key, title, action)) = n.button {
                right -= self.before(key, button(title, true, action).small(), right, y + 12.0) + 10.0;
            }
            // The words say what's wrong; the colour and the sign only draw the eye.
            let text = text(Font::Callout, n.ink, format!("⚠︎ {}", n.text)).selectable();
            y += self.below(n.key, text, EDGE, y + 4.0, right - EDGE).max(16.0) + 8.0;
        }
        y + 5.0
    }

    /// Levels in and out, and the preamp that keeps the output from clipping.
    fn levels(&mut self, s: &AppState, x: f64, mut y: f64, width: f64) {
        let m = &s.meters;
        if s.running {
            let input = MeterBars {
                title: "Input",
                labels: s.input_labels.clone(),
                levels: m.inputs.clone(),
                solo: s.solo_channel,
                action: Action::Hold(|ch| act(move |s| s.set_solo(ch))),
            };
            y += self.below("in", Elem::Meters(input), x, y, width) + 6.0;
            y += self.below("solo note", caption("Hold a channel to hear only that channel."), x, y, width) + 16.0;
            let output = MeterBars {
                title: "Output",
                labels: vec!["L".into(), "R".into()],
                levels: m.out.to_vec(),
                solo: None,
                action: Action::None,
            };
            y += self.below("out", Elem::Meters(output), x, y, width) + 20.0;
        } else {
            y += self.below("levels title", text(Font::Header, Ink::Primary, "Levels"), x, y, width) + 4.0;
            let idle = "Turn convolution on to see the input and output levels.";
            y += self.below("levels idle", text(Font::Callout, Ink::Secondary, idle), x, y, width) + 20.0;
        }
        y += self.below("preamp title", text(Font::Header, Ink::Primary, "Preamp"), x, y, width) + 2.0;
        let reset = button("Reset", s.preamp_db != 0.0, || act(AppState::reset_preamp))
            .help("Set the preamp back to 0 dB, for example after something loud has passed.");
        let reset_width = self.before("preamp reset", reset, x + width, y + 14.0);
        let value = text(Font::Figure, Ink::Primary, format!("{:.2} dB", s.preamp_db));
        y += self.below("preamp", value, x, y, width - reset_width - 8.0).max(28.0) + 4.0;
        let lowered = match s.preamp_reductions {
            0 => String::new(),
            n => format!(" Lowered {n}× since the last reset."),
        };
        let note = format!("Adaptive: it drops only as far as needed to keep the output below 0 dBFS, and never rises by itself.{lowered}");
        self.below("preamp note", caption(note), x, y, width);
    }

    /// Where the audio comes from and goes to, then head tracking and the speaker test.
    fn route(&mut self, s: &AppState, width: f64, mid: f64) {
        let mut right = width - EDGE;
        if s.test_playing {
            right -= self.before("test", button("Stop", true, || act(AppState::stop_surround_test)), right, mid) + 8.0;
            let speaker = s.test_speaker.map_or("Preparing…", |sp| sp.name());
            right -= self.before("test speaker", text(Font::BodyDigits, Ink::Secondary, speaker), right, mid);
        } else {
            let test = button("Test Speakers", s.running && !s.bypass, || act(AppState::run_surround_test))
                .help("Play a sound from each virtual speaker in turn, through the BRIR and preamp.");
            right -= self.before("test", test, right, mid);
        }
        right -= 12.0;
        let h = &s.head;
        let setup = button("Head Tracking…", true, || super::open_settings(Pane::HeadTracking));
        right -= self.before("head setup", setup, right, mid) + 8.0;
        if h.enabled {
            if h.calibrated() {
                let recenter = button("Recenter", h.face_visible, || act(|s| s.head.recenter()))
                    .help("Make the direction you're looking right now straight ahead.");
                right -= self.before("recenter", recenter, right, mid) + 10.0;
            }
            let (ink, words) = head_status(h);
            right -= self.before("head status", text(Font::BodyDigits, Ink::Secondary, words), right, mid) + 6.0;
            right -= self.before("head dot", Elem::Dot(ink), right, mid);
        }
        right -= 20.0;

        // The two devices share what is left.
        let mut x = EDGE;
        let label = |s: &str| text(Font::Body, Ink::Secondary, s);
        let labels = self.put("input label", label("Input")).size(80.0).width
            + self.put("output label", label("Output")).size(80.0).width;
        let menu = ((right - x - labels - 8.0 * 4.0 - 16.0) / 2.0).clamp(110.0, 250.0);
        let popup = |label: &str, options, selected: &str, help, action| Elem::PopUp {
            label: label.into(),
            options,
            selected: selected.into(),
            enabled: true,
            help,
            action: Action::Pick(action),
        };
        x += self.after("input label", label("Input"), x, mid, 80.0) + 8.0;
        let input = popup(
            "Input",
            settings::capture_options(s),
            &s.input_uid,
            "Where the audio is captured from. While a surround BRIR is loaded and the surround device is in use, \
             capture comes from that device whatever is chosen here.",
            settings::set_capture,
        );
        x += self.fixed("input", input, x, mid, menu) + 8.0;
        x += self.after("arrow", Elem::Symbol { name: "arrow.right", ink: Ink::Secondary }, x, mid, 20.0) + 8.0;
        x += self.after("output label", label("Output"), x, mid, 80.0) + 8.0;
        let output = popup(
            "Output",
            settings::output_options(s),
            &s.output_uid,
            "Where the convolved audio is played. With GraphWorks EQ, leave it as the macOS output or pick it here.",
            settings::set_output,
        );
        self.fixed("output", output, x, mid, menu);
    }
    /// Show `elem` exactly `width` wide.
    fn fixed(&mut self, key: &'static str, elem: Elem, x: f64, mid: f64, width: f64) -> f64 {
        let w = self.put(key, elem);
        let s = w.size(1e4);
        w.place(rect(x, mid - s.height / 2.0, width, s.height));
        width
    }

    fn status(&mut self, s: &AppState, width: f64, mid: f64) {
        let m = &s.meters;
        let ink = match (s.running, s.bypass || s.ab_held) {
            (false, _) => Ink::Gray,
            (_, true) => Ink::Yellow,
            _ => Ink::Green,
        };
        let mut right = width - EDGE;
        let details = button("Details…", true, || super::open_settings(Pane::Diagnostics)).small();
        right -= self.before("details", details, right, mid) + 14.0;
        if s.running {
            let figure = |s: String, help: &'static str| text(Font::CalloutDigits, Ink::Secondary, s).help(help);
            let load = figure(
                format!("Load {:.1}%", m.cpu * 100.0),
                "Average compute time as a share of the time available per callback. Dropouts start near 100%.",
            );
            right -= self.before("load", load, right, mid) + 14.0;
            let dsp = figure(
                format!("DSP {:.3} ms", m.compute_avg_ms),
                "Average time spent computing each audio callback. Diagnostics has the peak and the deadline.",
            );
            right -= self.before("dsp", dsp, right, mid) + 14.0;
            let delay = figure(
                format!("Added delay {:.1} ms", m.added_delay_ms),
                "Latency this app adds between an app's audio and the output device: Core Audio capture to output, plus \
                 the convolver partition.",
            );
            right -= self.before("delay", delay, right, mid) + 14.0;
        }
        let mut x = EDGE;
        x += self.after("status dot", Elem::Dot(ink), x, mid, 20.0) + 7.0;
        let status = Text {
            text: s.status.clone(),
            font: Font::Callout,
            ink: Ink::Primary,
            selectable: false,
            max_lines: 1,
            help: s.detail.clone(),
        };
        self.after("status", Elem::Text(status), x, mid, right - x);
    }
}

/// The colour of head tracking's dot, and the words beside it.
fn head_status(h: &HeadTracking) -> (Ink, String) {
    if !h.calibrated() {
        return (Ink::Gray, "Straight ahead isn't set".into());
    }
    if !h.camera_running() {
        return (Ink::Gray, "Camera off".into());
    }
    if !h.face_visible {
        return (Ink::Orange, "No face in view".into());
    }
    let yaw = h.pose.yaw;
    let words = if yaw.abs() < 0.5 {
        "Facing forward".into()
    } else {
        format!("Turned {:.0}° {}", yaw.abs(), if yaw < 0.0 { "left" } else { "right" })
    };
    (Ink::Green, words)
}
