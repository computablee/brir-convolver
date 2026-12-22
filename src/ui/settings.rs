//! The Settings window: what is set up once and then left alone, in panes chosen from the window's toolbar.

use super::form::{scroll_view, Form, Line, Row, Section};
use super::kit::*;
use crate::brir::{join, ChannelOrder, Direction, Speaker, SpeakerOrder};
use crate::ca::DeviceInfo;
use crate::defaults;
use crate::head::DirectionRounding;
use crate::head_tracking::HeadTracking;
use crate::state::{self, act, AppState, BLOCK_SIZES, LFE_CHOICES, SYSTEM_DEFAULT};
use crate::surround_test;
use crate::virtual_device;
use objc2::rc::Retained;
use objc2::runtime::{AnyObject, ProtocolObject};
use objc2::{define_class, msg_send, sel, MainThreadOnly};
use objc2_app_kit::*;
use objc2_foundation::*;

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Pane {
    Audio,
    HeadTracking,
    Advanced,
    Diagnostics,
}
impl Pane {
    const ALL: [Pane; 4] = [Pane::Audio, Pane::HeadTracking, Pane::Advanced, Pane::Diagnostics];
    /// Title, SF Symbol and identifier.
    fn names(self) -> (&'static str, &'static str, &'static str) {
        match self {
            Pane::Audio => ("Audio", "hifispeaker.2", "audio"),
            Pane::HeadTracking => ("Head Tracking", "person.fill.viewfinder", "head"),
            Pane::Advanced => ("Advanced", "gearshape.2", "advanced"),
            Pane::Diagnostics => ("Diagnostics", "speedometer", "diagnostics"),
        }
    }
    fn from_id(id: &str) -> Option<Pane> {
        Pane::ALL.into_iter().find(|p| p.names().2 == id)
    }
    /// The pane that was open last.
    pub fn last() -> Pane {
        defaults::string(LAST_PANE).and_then(|id| Pane::from_id(&id)).unwrap_or(Pane::Audio)
    }
}
const LAST_PANE: &str = "settingsPane";
const WIDTH: f64 = 660.0;

/// Things only the window knows.
struct Local {
    positions_open: bool,
    sounds: Vec<String>,
    driver_bundled: bool,
}

fn note(key: &str, s: impl Into<String>) -> Row {
    Row::new(key, vec![Line::One(caption(s))])
}
fn warning(key: &str, s: impl Into<String>) -> Row {
    Row::new(key, vec![Line::One(text(Font::Caption, Ink::Orange, s))])
}
fn switch_line(label: &str, on: bool, enabled: bool, f: fn(bool)) -> Line {
    Line::Split(body(label), Elem::Switch { label: label.into(), on, enabled, big: false, action: Action::Flag(f) })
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
    };
    Line::Split(body(label), menu)
}
pub fn option(title: impl Into<String>, value: impl Into<String>) -> (String, String) {
    (title.into(), value.into())
}
fn choose(label: &'static str, options: Options, selected: &str, enabled: bool, f: fn(&str)) -> Row {
    Row::new(label, vec![picker(label, options, selected, enabled, f)])
}

fn sections(s: &AppState, local: &Local, pane: Pane) -> Vec<Section> {
    match pane {
        Pane::Audio => vec![
            Section { title: "Surround device", rows: surround_device(s, local) },
            Section { title: "Input", rows: input(s) },
            Section { title: "Output", rows: output(s) },
            Section { title: "Impulse response", rows: impulse_response(s, local) },
        ],
        Pane::HeadTracking => vec![Section { title: "Head tracking", rows: head_tracking(&s.head) }],
        Pane::Advanced => vec![
            Section { title: "Processing", rows: processing(s) },
            Section { title: "System audio tap", rows: tap(s) },
            Section { title: "Speaker test", rows: test(s, local) },
            Section { title: "General", rows: general(s) },
        ],
        Pane::Diagnostics => vec![Section { title: "Status", rows: status(s) }],
    }
}

fn impulse_response(s: &AppState, local: &Local) -> Vec<Row> {
    let mut rows = vec![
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
                action: Action::Click(|| {
                    super::with_settings(|w| w.local.positions_open ^= true);
                    super::changed()
                }),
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
    let mut first = Row::new("enabled", vec![toggle, Line::One(caption(explanation))]);
    if h.enabled {
        let set_up = |title| button(title, true, || act(|s| s.head.begin_calibration()));
        first = first.trail(if h.calibrated() {
            let recenter = button("Recenter", h.face_visible, || act(|s| s.head.recenter()))
                .help("Make the direction you're looking right now straight ahead.");
            vec![set_up("Set up again…"), recenter]
        } else {
            vec![set_up("Set straight ahead…")]
        });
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

fn surround_device(s: &AppState, local: &Local) -> Vec<Row> {
    let installed = s.virtual_device_installed();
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
                 sends the convolved audio there instead (for example to GraphWorks EQ)."
            } else {
                "Not installed. Installing asks for your password once and restarts Core Audio."
            })),
        ],
    )
    .trail(buttons)];
    if s.surround_suspended {
        rows.push(
            warning("suspended", "Surround device paused (see Diagnostics for why).")
                .trail(vec![button("Re-enable", true, || act(AppState::resume_surround)).small()]),
        );
    }
    rows
}

/// The devices audio can be captured from: title and identifier.
pub fn capture_options(s: &AppState) -> Options {
    let mut captures = vec![option("System audio (stereo tap of all apps)", "")];
    captures
        .extend(s.input_devices.iter().map(|d| option(format!("{} ({} ch)", d.name, d.input_channels), &d.uid)));
    captures
}
pub fn set_capture(uid: &str) {
    let uid = uid.to_string();
    act(move |s| s.set_input(uid))
}
/// The devices the result can be played to.
pub fn output_options(s: &AppState) -> Options {
    let mut outputs = vec![option("System default output", SYSTEM_DEFAULT)];
    outputs.extend(s.devices.iter().map(|d: &DeviceInfo| option(&d.name, &d.uid)));
    outputs
}
pub fn set_output(uid: &str) {
    let uid = uid.to_string();
    act(move |s| s.set_output(uid))
}

fn input(s: &AppState) -> Vec<Row> {
    let tap = s.using_system_tap();
    let surround = s.wants_surround();
    let mut rows = vec![choose("Capture", capture_options(s), &s.input_uid, true, set_capture)];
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
            "Apps play into this device and BRIR Convolver plays the result to the output, which must be a different \
             device (your DAC or GraphWorks EQ, not the system default)."
                .into()
        },
    ));
    rows
}

fn processing(s: &AppState) -> Vec<Row> {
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
    ]
}

fn test(s: &AppState, local: &Local) -> Vec<Row> {
    let sounds = local.sounds.iter().map(|x| option(x, x)).collect();
    let sound = picker("Sound", sounds, &s.test_sound, true, |v| {
        let v = v.to_string();
        act(move |s| s.set_test_sound(v))
    });
    vec![
        Row::new("sound", vec![sound]),
        note(
            "test note",
            "Test Speakers plays this sound from each virtual speaker in turn (front left, centre, front right, around \
             the back, then the heights), through the BRIR and preamp. Other audio is muted while it plays.",
        ),
    ]
}

fn output(s: &AppState) -> Vec<Row> {
    vec![
        choose("Send convolved audio to", output_options(s), &s.output_uid, true, set_output),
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
    if s.running && !s.receiving_summary.is_empty() {
        rows.push(note("receiving", format!("{}  (channels above −70 dBFS in the last 20 s)", s.receiving_summary)));
    }
    if !s.routing_info.is_empty() {
        rows.push(Row::new("routing", vec![Line::One(caption(&s.routing_info).selectable())]));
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

fn tap(s: &AppState) -> Vec<Row> {
    let exclusions = "Also never tap (comma-separated bundle IDs / names)";
    vec![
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
    ]
}

fn general(s: &AppState) -> Vec<Row> {
    vec![switch("Launch at login", s.launch_at_login, true, |on| act(move |s| s.set_launch_at_login(on)))]
}

// MARK: Window

define_class!(
    /// Makes the toolbar's items, one per pane, and shows the pane of the one that is clicked.
    // SAFETY: NSObject has no subclassing requirements.
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[name = "BRIRSettingsToolbar"]
    struct Toolbar;

    impl Toolbar {
        #[unsafe(method(pick:))]
        fn pick(&self, sender: &NSToolbarItem) {
            if let Some(pane) = Pane::from_id(&sender.itemIdentifier().to_string()) {
                super::open_settings(pane)
            }
        }
    }

    unsafe impl NSObjectProtocol for Toolbar {}
    unsafe impl NSToolbarDelegate for Toolbar {
        #[unsafe(method_id(toolbar:itemForItemIdentifier:willBeInsertedIntoToolbar:))]
        fn item(&self, _: &NSToolbar, id: &NSString, _: bool) -> Option<Retained<NSToolbarItem>> {
            Pane::from_id(&id.to_string()).map(|pane| self.item_for(pane, id))
        }
        #[unsafe(method_id(toolbarDefaultItemIdentifiers:))]
        fn default_items(&self, _: &NSToolbar) -> Retained<NSArray<NSString>> {
            identifiers()
        }
        #[unsafe(method_id(toolbarAllowedItemIdentifiers:))]
        fn allowed_items(&self, _: &NSToolbar) -> Retained<NSArray<NSString>> {
            identifiers()
        }
        #[unsafe(method_id(toolbarSelectableItemIdentifiers:))]
        fn selectable_items(&self, _: &NSToolbar) -> Retained<NSArray<NSString>> {
            identifiers()
        }
    }
);
impl Toolbar {
    fn item_for(&self, pane: Pane, id: &NSString) -> Retained<NSToolbarItem> {
        let (title, symbol, _) = pane.names();
        let item = NSToolbarItem::initWithItemIdentifier(NSToolbarItem::alloc(mtm()), id);
        item.setLabel(&ns(title));
        item.setImage(NSImage::imageWithSystemSymbolName_accessibilityDescription(&ns(symbol), None).as_deref());
        let target: &AnyObject = self;
        // SAFETY: `pick:` takes the item, and the toolbar's delegate lives as long as its window.
        unsafe {
            item.setTarget(Some(target));
            item.setAction(Some(sel!(pick:)));
        }
        item
    }
}
fn identifiers() -> Retained<NSArray<NSString>> {
    NSArray::from_retained_slice(&Pane::ALL.map(|p| ns(p.names().2)))
}

pub struct SettingsWindow {
    pub window: Retained<NSWindow>,
    toolbar: Retained<NSToolbar>,
    _delegate: Retained<Toolbar>,
    form: Form,
    pane: Pane,
    local: Local,
}

fn new_form() -> Form {
    let resized = || {
        if !super::with_settings(|w| w.form.layout()) {
            super::changed()
        }
    };
    Form::new(resized, |_| {})
}

impl SettingsWindow {
    pub fn new(pane: Pane) -> SettingsWindow {
        // A settings window can only be closed: there is nothing to gain from resizing or minimising it.
        let style = NSWindowStyleMask::Titled | NSWindowStyleMask::Closable;
        // SAFETY: the window's initialiser; it is kept by reference counting, not released on closing.
        let window = unsafe {
            let w = NSWindow::initWithContentRect_styleMask_backing_defer(
                NSWindow::alloc(mtm()),
                rect(0.0, 0.0, WIDTH, 400.0),
                style,
                NSBackingStoreType::Buffered,
                false,
            );
            w.setReleasedWhenClosed(false);
            w
        };
        window.setExcludedFromWindowsMenu(true);
        window.center();
        // SAFETY: NSObject's initialiser.
        let delegate: Retained<Toolbar> = unsafe { msg_send![Toolbar::alloc(mtm()), init] };
        let toolbar = NSToolbar::initWithIdentifier(NSToolbar::alloc(mtm()), &ns("settings"));
        toolbar.setDelegate(Some(ProtocolObject::from_ref(&*delegate)));
        toolbar.setAllowsUserCustomization(false);
        toolbar.setDisplayMode(NSToolbarDisplayMode::IconAndLabel);
        window.setToolbarStyle(NSWindowToolbarStyle::Preference);
        window.setToolbar(Some(&toolbar));
        let local = Local {
            positions_open: false,
            sounds: surround_test::available_sounds(),
            driver_bundled: virtual_device::is_bundled(),
        };
        let mut w = SettingsWindow { window, toolbar, _delegate: delegate, form: new_form(), pane, local };
        w.show(pane);
        w
    }

    /// Switch to a pane.
    pub fn show(&mut self, pane: Pane) {
        let (title, _, id) = pane.names();
        self.pane = pane;
        self.form = new_form();
        let frame = self.window.contentView().map_or(NSRect::ZERO, |v| v.bounds());
        self.window.setContentView(Some(&scroll_view(&self.form.doc, frame)));
        self.window.setTitle(&ns(title));
        self.toolbar.setSelectedItemIdentifier(Some(&ns(id)));
        defaults::set_string(LAST_PANE, id);
    }

    pub fn update(&mut self, s: &AppState) {
        self.form.update(&sections(s, &self.local, self.pane));
        // As tall as the pane, up to what fits a small screen; the top edge stays where it is.
        let height = self.form.doc.frame().size.height.clamp(120.0, 620.0);
        let content = self.window.contentRectForFrameRect(self.window.frame());
        if (content.size.height - height).abs() > 0.5 {
            let mut frame = self.window.frameRectForContentRect(rect(0.0, 0.0, WIDTH, height));
            let old = self.window.frame();
            frame.origin = NSPoint::new(old.origin.x, old.origin.y + old.size.height - frame.size.height);
            self.window.setFrame_display_animate(frame, true, self.window.isVisible());
        }
    }
}
