//! What the main window shows, as a description of rows built from the state.

use super::form::{Form, Line, Row, Section};
use super::kit::*;
use crate::brir::{join, ChannelOrder, Direction, Speaker, SpeakerOrder};
use crate::ca::DeviceInfo;
use crate::head::DirectionRounding;
use crate::head_tracking::HeadTracking;
use crate::state::{self, act, AppState, BLOCK_SIZES, LFE_CHOICES, SYSTEM_DEFAULT};
use crate::surround_test;
use crate::virtual_device;
use std::path::Path;

pub fn new_form(resized: fn()) -> Form {
    Form::new(resized, dropped)
}
fn dropped(path: &Path) {
    let path = path.to_path_buf();
    act(move |s| s.load_ir(&path, false))
}

/// Things only the window knows.
pub struct Local {
    pub positions_open: bool,
    pub sounds: Vec<String>,
    pub driver_bundled: bool,
}
impl Local {
    pub fn new() -> Local {
        Local {
            positions_open: false,
            sounds: surround_test::available_sounds(),
            driver_bundled: virtual_device::is_bundled(),
        }
    }
}

fn note(key: &str, s: impl Into<String>) -> Row {
    Row::new(key, vec![Line::One(caption(s))])
}
fn warning(key: &str, s: impl Into<String>) -> Row {
    Row::new(key, vec![Line::One(text(Font::Caption, Ink::Orange, s))])
}
fn switch_line(label: &str, on: bool, enabled: bool, f: fn(bool)) -> Line {
    Line::Split(body(label), Elem::Switch { label: label.into(), on, enabled, action: Action::Flag(f) })
}
fn switch(label: &'static str, on: bool, enabled: bool, f: fn(bool)) -> Row {
    Row::new(label, vec![switch_line(label, on, enabled, f)])
}
pub fn picker(label: &str, options: Options, selected: &str, enabled: bool, f: fn(&str)) -> Line {
    let menu = Elem::PopUp {
        label: label.into(),
        options,
        selected: selected.into(),
        enabled,
        help: "",
        action: Action::Pick(f),
        bordered: false,
    };
    Line::Split(body(label), menu)
}
pub fn option(title: impl Into<String>, value: impl Into<String>) -> (String, String) {
    (title.into(), value.into())
}
fn choose(label: &'static str, options: Options, selected: &str, enabled: bool, f: fn(&str)) -> Row {
    Row::new(label, vec![picker(label, options, selected, enabled, f)])
}

pub fn sections(s: &AppState, local: &Local) -> Vec<Section> {
    vec![
        Section {
            title: "Impulse response (drop a true-stereo, HeSuVi 14-channel or ASH 16-channel WAV, or a folder of ASH \
                    directional BRIRs)",
            rows: impulse_response(s, local),
        },
        Section { title: "Head tracking", rows: head_tracking(&s.head) },
        Section { title: "Input", rows: input(s, local) },
        Section { title: "Processing", rows: processing(s) },
        Section { title: "Surround test", rows: test(s, local) },
        Section { title: "Output", rows: output(s) },
        Section { title: "Status", rows: status(s) },
        Section { title: "Advanced", rows: advanced(s) },
    ]
}

fn impulse_response(s: &AppState, local: &Local) -> Vec<Row> {
    let mut info = text(Font::Callout, Ink::Primary, &s.ir_info);
    if let Elem::Text(t) = &mut info {
        t.max_lines = 2;
    }
    let mut lines = vec![Line::One(info)];
    lines.extend(s.ir_error.iter().map(|e| Line::One(text(Font::Caption, Ink::Red, e))));
    let ink = if s.ir_error.is_none() { Ink::Accent } else { Ink::Red };
    let mut rows = vec![
        Row::new("ir", lines)
            .lead(vec![Elem::Symbol { name: "waveform.path.ecg", ink }])
            .trail(vec![
                button("Analysis…", true, super::open_analysis),
                button("Choose WAV or folder…", true, super::choose_brir),
            ])
            .drop_area(8.0, 12.0)
            .margin(20.0),
        choose(
            "4-channel order",
            ChannelOrder::ALL.map(|o| option(o.label(), o.id())).into(),
            s.channel_order.id(),
            s.ir_channels == 4,
            |id| {
                if let Some(o) = ChannelOrder::from_id(id) {
                    act(move |s| s.set_channel_order(o))
                }
            },
        ),
        choose(
            "16-channel speaker order",
            SpeakerOrder::ALL.map(|o| option(o.label(), o.id())).into(),
            s.multichannel_mapping.id(),
            s.ir_channels == 16,
            |id| {
                if let Some(o) = SpeakerOrder::from_id(id) {
                    act(move |s| s.set_multichannel_mapping(o))
                }
            },
        ),
    ];
    if s.is_directional_folder() {
        rows.push(
            Row::new("positions", vec![Line::One(Elem::Disclosure {
                title: "Speaker positions (nearest exported direction is used)",
                open: local.positions_open,
                action: Action::Click(super::toggle_positions),
            })]),
        );
        if local.positions_open {
            rows.extend(Speaker::DIRECTIONAL.map(|sp| position_row(sp, s.position(sp))));
            let directions = join(&s.chosen_directions, " · ");
            rows.push(
                Row::new("directions", vec![Line::One(caption(directions).selectable())])
                    .trail(vec![button("Defaults", true, || act(AppState::reset_positions)).small()])
                    .joined(),
            );
        }
    }
    rows
}

/// Elevation/azimuth steppers for one speaker of a directional BRIR folder.
fn position_row(sp: Speaker, d: Direction) -> Row {
    let label = |name, v| text(Font::CalloutDigits, Ink::Primary, format!("{name} {v}°"));
    let stepper = |name: &str, value, limit, f| Elem::Stepper {
        label: format!("{} {name}", sp.name()),
        value,
        limit,
        action: Action::Angle(sp, f),
    };
    Row::new(format!("position {}", sp.id()), vec![Line::One(text(Font::Callout, Ink::Primary, sp.name()))])
        .trail(vec![
            label("Elevation", d.elevation),
            stepper("elevation", d.elevation, 90, |sp, v| {
                act(move |s| s.set_position(sp, Direction::new(v, s.position(sp).azimuth)))
            }),
            label("Azimuth", d.azimuth),
            stepper("azimuth", d.azimuth, 180, |sp, v| {
                act(move |s| s.set_position(sp, Direction::new(s.position(sp).elevation, v)))
            }),
        ])
        .steppers()
}

pub fn camera_picker(h: &HeadTracking, enabled: bool) -> Line {
    let mut options = vec![option("Default camera", "")];
    options.extend(h.cameras.iter().map(|c| option(&c.name, &c.id)));
    picker("Camera", options, &h.camera_id, enabled, |id| {
        let id = id.to_string();
        act(move |s| s.head.set_camera(id))
    })
}

fn head_tracking(h: &HeadTracking) -> Vec<Row> {
    let explanation = if !h.available {
        "Available with a folder of ASH Toolset directional BRIRs. Uses Apple's Vision face tracking with a webcam; camera \
         access is asked for only when you turn this on."
    } else if h.enabled && !h.attached() {
        "On. Tracking starts while convolution is running."
    } else {
        "Each speaker stays put in the room as you turn: it uses the exported direction nearest to where it is relative to \
         your head."
    };
    let toggle = switch_line("Head tracking (webcam)", h.enabled, h.available || h.enabled, |on| {
        act(move |s| s.head.set_enabled(on))
    });
    let mut first = Row::new("enabled", vec![toggle, Line::One(caption(explanation))]).margin(8.0);
    if h.enabled {
        first = first.margin(0.0).trail(vec![if h.calibrated() {
            button("Recenter", h.face_visible, || act(|s| s.head.recenter()))
                .help("Make the direction you're looking right now straight ahead.")
        } else {
            button("Set straight ahead…", true, || act(|s| s.head.begin_calibration()))
        }]);
    }
    let mut rows = vec![first];
    if h.enabled {
        rows.push(
            Row::new("camera", vec![camera_picker(h, true)])
                .trail(vec![button("Refresh", true, || act(|s| s.head.refresh_cameras())).small()]),
        );
        let (running, visible) = (h.camera_running(), h.face_visible);
        let dot = match (running, visible) {
            (false, _) => Ink::Gray,
            (_, true) => Ink::Green,
            _ => Ink::Orange,
        };
        let status = match (h.calibrated(), running, visible) {
            (false, ..) => "Paused: straight ahead isn't set for this camera",
            (_, false, _) => "Camera off",
            (.., true) => "Tracking",
            _ => "No face in view (holding the last position, then easing back to front)",
        };
        let mut row = Row::new("tracking", vec![Line::One(body(status))]).lead(vec![Elem::Dot(dot)]);
        if h.camera_running() {
            let pose = format!("Head: {}, {}", yaw_text(h.pose.yaw), pitch_text(h.pose.pitch));
            row = row.trail(vec![text(Font::BodyDigits, Ink::Secondary, pose)]);
        }
        rows.push(row);
        let mut rounding = picker(
            "Direction rounding",
            DirectionRounding::ALL.map(|r| option(r.label(), r.id())).into(),
            h.rounding.id(),
            true,
            |id| {
                if let Some(r) = DirectionRounding::from_id(id) {
                    act(move |s| s.head.set_rounding(r))
                }
            },
        );
        if let Line::Split(_, menu) = &mut rounding {
            *menu = menu.clone().help(
                "How the measured direction of each speaker picks an exported BRIR. Towards front: with files at 0° and \
                 5°, 0–4.99° uses 0° and 5–9.99° uses 5°. Applies to azimuth and elevation.",
            );
        }
        rows.push(Row::new("rounding", vec![rounding]));
        let mut reverse = Row::new(
            "reverse",
            vec![switch_line("Reverse left/right", h.reverse_yaw, true, |on| act(move |s| s.head.set_reverse_yaw(on)))],
        );
        reverse.columns.push(vec![switch_line("Reverse up/down", h.reverse_pitch, true, |on| {
            act(move |s| s.head.set_reverse_pitch(on))
        })]);
        rows.push(reverse);
        rows.push(note(
            "reverse note",
            "Turn your head and check the readout above. If it reports the opposite direction, reverse that axis.",
        ));
        if !h.tracked_summary.is_empty() {
            rows.push(Row::new("summary", vec![Line::One(caption(&h.tracked_summary).selectable())]));
        }
    }
    if let Some(m) = &h.message {
        rows.push(Row::new("message", vec![Line::One(text(Font::Caption, Ink::Orange, m).selectable())]));
    }
    rows
}

fn yaw_text(y: f64) -> String {
    if y.abs() < 0.5 {
        "facing forward".into()
    } else {
        format!("turned {:.0}° {}", y.abs(), if y < 0.0 { "left" } else { "right" })
    }
}
fn pitch_text(p: f64) -> String {
    if p.abs() < 0.5 {
        "level".into()
    } else {
        format!("{:.0}° {}", p.abs(), if p > 0.0 { "up" } else { "down" })
    }
}

fn input(s: &AppState, local: &Local) -> Vec<Row> {
    let installed = s.virtual_device_installed();
    let tap = s.using_system_tap();
    let surround = s.wants_surround();
    let mut buttons = vec![];
    if installed {
        buttons.push(button("Uninstall…", true, state::uninstall_virtual_device));
    }
    let title = if installed { "Reinstall…" } else { "Install…" };
    buttons.push(button(title, local.driver_bundled, state::install_virtual_device));
    let mut rows = vec![Row::new(
        "surround device",
        vec![
            switch_line(
                "Use the BRIR Convolver Surround device for surround BRIRs",
                s.use_virtual_device,
                true,
                |on| act(move |s| s.set_use_virtual_device(on)),
            ),
            Line::One(caption(if installed {
                "Installed. While a surround BRIR is loaded it becomes the macOS output; picking another output in macOS \
                 sends the convolved audio there instead (e.g. GraphWorks EQ)."
            } else {
                "Not installed. Installing asks for your password once and restarts Core Audio."
            })),
        ],
    )
    .trail(buttons)];
    if s.surround_suspended {
        rows.push(
            warning("suspended", "Surround device paused (see the message under Status).")
                .trail(vec![button("Re-enable", true, || act(AppState::resume_surround)).small()]),
        );
    }
    let mut captures = vec![option("System audio (stereo tap of all apps)", "")];
    captures
        .extend(s.input_devices.iter().map(|d| option(format!("{} ({} ch)", d.name, d.input_channels), &d.uid)));
    rows.push(choose("Capture", captures, &s.input_uid, true, |uid| {
        let uid = uid.to_string();
        act(move |s| s.set_input(uid))
    }));
    let mut layouts = vec![option("Automatic (device's speaker configuration)", "")];
    layouts.extend(SpeakerOrder::ALL.map(|o| option(o.id(), o.id())));
    let layout = s.input_layout.map_or("", SpeakerOrder::id);
    rows.push(choose("Channel layout", layouts, layout, !tap && !surround, |id| {
        let layout = SpeakerOrder::from_id(id);
        act(move |s| s.set_input_layout(layout))
    }));
    let db = |v: Option<f64>| v.map_or("Off".to_string(), |v| format!("{v:+.0} dB"));
    let levels = LFE_CHOICES.map(|v| option(db(v), db(v))).into();
    rows.push(choose("LFE level", levels, &db(s.lfe_gain_db), !tap, |v| {
        let level = v.strip_suffix(" dB").and_then(|v| v.parse().ok());
        act(move |s| s.set_lfe_gain(level))
    }));
    rows.push(note(
        "capture note",
        if surround {
            format!(
                "Capturing 7.1.4 from {} (automatic while a surround BRIR is loaded).",
                virtual_device::NAME
            )
        } else if tap {
            "Stereo only: the front speaker pair of a surround BRIR is used. Load a surround BRIR with the surround device \
             installed, or capture from another multichannel loopback device."
                .into()
        } else {
            "Apps play into this device and BRIR Convolver plays the result to the Output below, which must be a different \
             device (your DAC or GraphWorks EQ, not the system default)."
                .into()
        },
    ));
    if !s.routing_info.is_empty() {
        rows.push(Row::new("routing", vec![Line::One(caption(&s.routing_info).selectable())]));
    }
    rows
}

fn processing(s: &AppState) -> Vec<Row> {
    let reductions = match s.preamp_reductions {
        0 => String::new(),
        n => format!(" Lowered {n}× since the last reset."),
    };
    vec![
        switch("Enable system-wide convolution", s.enabled, true, |on| act(move |s| s.set_enabled(on))),
        switch(
            "Bypass (passthrough, no preamp; multichannel input is downmixed to stereo)",
            s.bypass,
            s.enabled,
            |on| act(move |s| s.set_bypass(on)),
        ),
        Row::new(
            "ab",
            vec![
                Line::One(body("A/B")),
                Line::One(caption(
                    "Hold to hear the original without the BRIR. The preamp stays on so the levels can be matched.",
                )),
            ],
        )
        .trail(vec![Elem::HoldButton {
            title: if s.ab_held { "Original (dry)" } else { "Hold for A/B" },
            held: s.ab_held,
            enabled: s.running && !s.bypass,
            action: Action::Hold(|pressed| act(move |s| s.set_ab_held(pressed.is_some()))),
        }]),
        Row::new(
            "preamp",
            vec![
                Line::One(body("Preamp (adaptive)")),
                Line::One(caption(format!(
                    "Starts at 0 dB and drops only as far as needed to keep the output below 0 dBFS. It never rises on its \
                     own; reset it after something loud.{reductions}"
                ))),
            ],
        )
        .trail(vec![
            text(Font::BodyDigits, Ink::Primary, format!("{:.2} dB", s.preamp_db)),
            button("Reset to 0 dB", s.preamp_db != 0.0, || act(AppState::reset_preamp)),
        ]),
    ]
}

fn test(s: &AppState, local: &Local) -> Vec<Row> {
    let sounds = local.sounds.iter().map(|x| option(x, x)).collect();
    let trail = if s.test_playing {
        let speaker = s.test_speaker.map_or("Preparing…", |sp| sp.name());
        vec![
            text(Font::BodyDigits, Ink::Secondary, speaker),
            button("Stop", true, || act(AppState::stop_surround_test)),
        ]
    } else {
        vec![button("Play from each speaker", s.running && !s.bypass, || act(AppState::run_surround_test))]
    };
    let sound = picker("Sound", sounds, &s.test_sound, true, |v| {
        let v = v.to_string();
        act(move |s| s.set_test_sound(v))
    });
    vec![
        Row::new("sound", vec![sound]).fixed(220.0).trail(trail),
        note(
            "test note",
            "Plays the sound from each virtual speaker in turn (front left, centre, front right, around the back, then the \
             heights), through the BRIR and preamp. Other audio is muted while it plays.",
        ),
    ]
}

fn output(s: &AppState) -> Vec<Row> {
    let mut outputs = vec![option("System default output", SYSTEM_DEFAULT)];
    outputs.extend(s.devices.iter().map(|d: &DeviceInfo| option(&d.name, &d.uid)));
    vec![
        choose("Send convolved audio to", outputs, &s.output_uid, true, |uid| {
            let uid = uid.to_string();
            act(move |s| s.set_output(uid))
        }),
        note(
            "output note",
            "For GraphWorks EQ: leave GraphWorks EQ as the macOS output (or pick it here). This app feeds GraphWorks EQ, \
             which applies your headphone EQ last. While the surround device is the macOS output, “System default” means \
             the device it replaced. Set GraphWorks EQ's own output to your DAC rather than System Default.",
        ),
    ]
}

fn status(s: &AppState) -> Vec<Row> {
    let m = &s.meters;
    let dot = match (s.running, s.bypass || s.ab_held) {
        (false, _) => Ink::Gray,
        (_, true) => Ink::Yellow,
        _ => Ink::Green,
    };
    let status = match (s.running, s.ab_held, s.bypass) {
        (true, true, _) => format!("{} (A/B: dry)", s.status),
        (true, _, true) => format!("{} (bypassed)", s.status),
        _ => s.status.clone(),
    };
    let mut first = Row::new("status", vec![Line::One(body(status))]).lead(vec![Elem::Dot(dot)]).trail_gap(14.0);
    if s.running {
        let figure = |s: String| text(Font::BodyDigits, Ink::Secondary, s);
        let with_help = |e: Elem, help: String| match e {
            Elem::Text(t) => Elem::Text(Text { help, ..t }),
            e => e,
        };
        first = first.trail(vec![
            figure(format!("Added delay {:.1} ms", m.added_delay_ms)).help(
                "Latency this app adds between an app's audio and the output device: Core Audio capture→output plus the \
                 convolver partition. See the breakdown below.",
            ),
            with_help(
                figure(format!("DSP {:.3} ms (peak {:.3})", m.compute_avg_ms, m.compute_max_ms)),
                format!(
                    "Time spent computing each audio callback of {} frames: average {:.3} ms, recent worst {:.3} ms, \
                     deadline {:.2} ms.",
                    m.callback_frames, m.compute_avg_ms, m.compute_max_ms, m.budget_ms
                ),
            ),
            figure(format!("Load {:.1}%", m.cpu * 100.0)).help(
                "Average compute time as a share of the time available per callback. Dropouts start near 100%.",
            ),
        ]);
    }
    let mut rows = vec![first];
    if !s.detail.is_empty() {
        rows.push(note("detail", &s.detail));
    }
    if s.running {
        let figures = |key: &str, s| Row::new(key, vec![Line::One(text(Font::CaptionDigits, Ink::Secondary, s))]);
        rows.push(figures(
            "delay",
            format!(
                "Delay: I/O {:.1} ms + partition {:.1} ms = {:.1} ms added · output device reports {:.1} ms",
                m.io_ms, m.partition_ms, m.added_delay_ms, m.downstream_ms
            ),
        ));
        let headroom = if m.compute_max_ms > 0.0 { m.budget_ms / m.compute_max_ms } else { 0.0 };
        rows.push(figures(
            "compute",
            format!(
                "Compute: {:.3} ms average, {:.3} ms recent peak per {}-frame callback, against a {:.2} ms deadline \
                 ({headroom:.0}× headroom at peak). {} callbacks, {} with missing input.",
                m.compute_avg_ms, m.compute_max_ms, m.callback_frames, m.budget_ms, m.callbacks, m.starved
            ),
        ));
    }
    if let Some(e) = &s.last_error {
        rows.push(Row::new("error", vec![Line::One(text(Font::Caption, Ink::Red, e).selectable())]));
    }
    if s.running {
        rows.push(Row::new(
            "in",
            vec![Line::One(Elem::Meters(MeterBars {
                title: "In — click and hold a channel to hear only that channel",
                labels: s.input_labels.clone(),
                levels: m.inputs.clone(),
                solo: s.solo_channel,
                action: Action::Hold(|ch| act(move |s| s.set_solo(ch))),
            }))],
        ));
        if !s.receiving_summary.is_empty() {
            rows.push(note(
                "receiving",
                format!("{}  (channels above −70 dBFS in the last 20 s)", s.receiving_summary),
            ));
        }
        rows.push(Row::new(
            "out",
            vec![Line::One(Elem::Meters(MeterBars {
                title: "Out",
                labels: vec!["L".into(), "R".into()],
                levels: m.out.to_vec(),
                solo: None,
                action: Action::None,
            }))],
        ));
        if let Some(hint) = &s.capture_hint {
            rows.push(warning("hint", format!("⚠︎ {hint}")));
        }
        if m.non_finite_input > 0 {
            rows.push(warning(
                "nan",
                format!(
                    "⚠︎ {} input samples were NaN/infinite and were replaced with silence.",
                    m.non_finite_input
                ),
            ));
        }
        if m.clips > 0 {
            rows.push(
                warning("clips", format!("⚠︎ {} samples over 0 dBFS (bypass / A/B passthrough)", m.clips))
                    .trail(vec![button("Reset", true, || act(AppState::reset_clips)).small()]),
            );
        }
    }
    if s.using_system_tap() {
        rows.push(note(
            "excluded",
            if s.excluded_names.is_empty() {
                "Not tapping: this app. (GraphWorks EQ not detected.)".into()
            } else {
                format!("Not tapping: this app, {}", s.excluded_names.join(", "))
            },
        ));
    }
    rows
}

fn advanced(s: &AppState) -> Vec<Row> {
    let exclusions = "Also never tap (comma-separated bundle IDs / names)";
    let sizes = BLOCK_SIZES.map(|n| option(format!("{n} samples"), n.to_string())).into();
    vec![
        choose("Partition size (latency vs. CPU)", sizes, &s.block_size.to_string(), true, |v| {
            if let Ok(n) = v.parse() {
                act(move |s| s.set_block_size(n))
            }
        }),
        switch("Drift compensation (tap or capture device)", s.drift_compensation, true, |on| {
            act(move |s| s.set_drift_compensation(on))
        }),
        Row::new(
            "exclusions",
            vec![Line::Entry(
                body(exclusions),
                Elem::Field {
                    label: exclusions.into(),
                    value: s.extra_exclusions.clone(),
                    action: Action::Edit(|v| {
                        let v = v.to_string();
                        act(move |s| s.set_extra_exclusions(v))
                    }),
                },
            )],
        )
        .trail(vec![button("Apply", true, || act(AppState::apply_exclusion_changes))]),
        switch("Launch at login", s.launch_at_login, true, |on| act(move |s| s.set_launch_at_login(on))),
    ]
}
