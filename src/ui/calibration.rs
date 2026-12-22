//! The sheet that sets up head tracking: look straight ahead while that is captured, then move sideways.

use super::form::Line;
use super::kit::*;
use super::settings::camera_picker;
use crate::head_tracking::{CalibrationPhase, HeadTracking};
use crate::state::act;
use objc2::rc::Retained;
use objc2::{define_class, msg_send, MainThreadOnly};
use objc2_app_kit::*;
use objc2_foundation::*;

const WIDTH: f64 = 460.0;
const PAD: f64 = 24.0;

define_class!(
    // SAFETY: NSView has no special subclassing requirements.
    #[unsafe(super(NSView, NSResponder, NSObject))]
    #[thread_kind = MainThreadOnly]
    #[name = "BRIRSheetView"]
    struct SheetView;

    impl SheetView {
        #[unsafe(method(isFlipped))]
        fn is_flipped(&self) -> bool {
            true
        }
    }
);

pub struct Sheet {
    pub window: Retained<NSWindow>,
    view: Retained<SheetView>,
    widgets: Vec<Widget>,
}

/// Rows from top to bottom: leading elements, and one at the right edge.
type SheetRow = (Vec<Elem>, Option<Elem>);

fn rows(h: &HeadTracking) -> Vec<SheetRow> {
    use CalibrationPhase::*;
    let busy = matches!(h.phase, Countdown | Capturing | Sliding);
    let mut rows: Vec<SheetRow> = vec![(vec![text(Font::Title2, Ink::Primary, "Set straight ahead")], None)];
    if let Line::Split(label, menu) = camera_picker(h, !busy) {
        rows.push((vec![label, menu], None));
    }
    match h.phase {
        Ready => rows.push((
            vec![body(
                "Sit where you normally listen and look straight ahead, wherever the centre speaker should be. Press \
                 Start, keep looking there through the 3-second countdown, and hold still until the chime. Then you'll \
                 move your body to each side without turning your head, so that the app can tell moving from turning.",
            )],
            None,
        )),
        Countdown | Capturing => {
            rows.push((vec![text(Font::Title3, Ink::Primary, "Look straight ahead.")], None));
            let s = if h.phase == Countdown { h.countdown.to_string() } else { "Hold still…".into() };
            rows.push((vec![text(Font::Countdown, Ink::Primary, s)], None));
        }
        Sliding => {
            rows.push((
                vec![body(
                    "Now move your whole body slowly to the left, then to the right, about 15 cm each way. Keep your nose \
                     pointing the same way as before; don't turn back towards the screen.",
                )],
                None,
            ));
            rows.push((vec![text(Font::Countdown, Ink::Primary, h.countdown.to_string())], None));
        }
        Failed => {
            let problem = h.calibration_problem.as_deref().unwrap_or("That didn't work.");
            let s = format!("{problem} If this camera can't see you, pick another above.");
            rows.push((vec![text(Font::Body, Ink::Orange, s)], None));
        }
        Done if h.calibration_problem.is_some() => {
            let problem = h.calibration_problem.clone().unwrap_or_default();
            rows.push((vec![text(Font::Body, Ink::Orange, problem)], None))
        }
        Done => rows.push((
            vec![body(
                "Done. Turn your head and the speakers should stay where they are in the room. If they move the wrong \
                 way, use the Reverse switches. Press Recenter whenever you want to make where you're looking straight \
                 ahead again.",
            )],
            None,
        )),
    }
    let dot = if h.face_visible { Ink::Green } else { Ink::Orange };
    let seen = match h.raw {
        Some(r) => format!("Face seen — Vision reports yaw {:+.1}°, pitch {:+.1}°", r.yaw, r.pitch),
        None if h.camera_running() => "No face in view".into(),
        None => "Starting the camera…".into(),
    };
    rows.push((vec![Elem::Dot(dot), text(Font::CaptionDigits, Ink::Secondary, seen)], None));
    let start = || act(|s| s.head.start_calibration());
    let next = match h.phase {
        Ready => Some(button("Start", true, start)),
        Failed => Some(button("Try again", true, start)),
        Done => Some(button("Done", true, || act(|s| s.head.finish_calibration()))),
        Countdown | Capturing | Sliding => None,
    };
    let cancel = button("Cancel", true, || act(|s| s.head.cancel_calibration())).key("\u{1b}");
    let mut left = vec![cancel];
    if h.phase == Done && h.calibration_problem.is_some() {
        left.push(button("Try again", true, start));
    }
    rows.push((left, next.map(|b| b.key("\r"))));
    rows
}

impl Sheet {
    pub fn new(h: &HeadTracking) -> Sheet {
        // SAFETY: the window's initialiser; it is kept by reference counting, not released on closing.
        let (window, view) = unsafe {
            let window = NSWindow::initWithContentRect_styleMask_backing_defer(
                NSWindow::alloc(mtm()),
                rect(0.0, 0.0, WIDTH, 260.0),
                NSWindowStyleMask::Titled,
                NSBackingStoreType::Buffered,
                true,
            );
            window.setReleasedWhenClosed(false);
            let view: Retained<SheetView> = msg_send![SheetView::alloc(mtm()), init];
            (window, view)
        };
        window.setContentView(Some(&view));
        let mut s = Sheet { window, view, widgets: vec![] };
        s.update(h);
        s
    }

    pub fn update(&mut self, h: &HeadTracking) {
        let rows = rows(h);
        let elems: Vec<&Elem> = rows.iter().flat_map(|(a, b)| a.iter().chain(b)).collect();
        if self.widgets.len() == elems.len() && self.widgets.iter().zip(&elems).all(|(w, e)| w.fits(e)) {
            self.widgets.iter_mut().zip(&elems).for_each(|(w, e)| w.update(e));
        } else {
            self.widgets.iter().for_each(Widget::remove);
            self.widgets = elems.iter().map(|e| Widget::new(e, &self.view)).collect();
        }
        let inner = WIDTH - 2.0 * PAD;
        let mut widgets = self.widgets.iter();
        let mut y = PAD;
        for (lead, trail) in &rows {
            let mut x = PAD;
            let lead: Vec<_> = widgets.by_ref().take(lead.len()).collect();
            let trail: Vec<_> = widgets.by_ref().take(trail.iter().len()).collect();
            let size = |w: &Widget, room: f64| w.size(room);
            let mut placed = vec![];
            for w in lead {
                let s = size(w, PAD + inner - x);
                placed.push((w, x, s));
                x += s.width + 8.0;
            }
            for w in trail {
                let s = size(w, inner);
                placed.push((w, PAD + inner - s.width, s));
            }
            let height = placed.iter().map(|p| p.2.height).fold(0.0, f64::max) + if y == PAD { 1.0 } else { 0.0 };
            for (w, x, s) in placed {
                w.place(rect(x, y + (height - s.height) / 2.0, s.width, s.height));
            }
            y += height + 14.0;
        }
        let size = NSSize::new(WIDTH, y - 14.0 + PAD);
        if self.view.frame().size != size {
            self.window.setContentSize(size);
        }
    }
}
