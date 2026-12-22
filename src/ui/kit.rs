//! Views the windows are made of. Each element is described by an [`Elem`]; a [`Widget`] is the view showing it, and
//! only changes what differs from the description it showed before.

use crate::brir::Speaker;
use crate::log::{self, Channel};
use block2::RcBlock;
use objc2::rc::Retained;
use objc2::runtime::{AnyObject, Bool};
use objc2::{define_class, msg_send, sel, AnyThread, ClassType, DefinedClass, MainThreadMarker, MainThreadOnly, Message};
use objc2_app_kit::*;
use objc2_foundation::*;
use std::cell::{Cell, RefCell};
use std::ptr::NonNull;

pub fn mtm() -> MainThreadMarker {
    MainThreadMarker::new().expect("the user interface belongs to the main thread")
}
pub fn rect(x: f64, y: f64, w: f64, h: f64) -> NSRect {
    NSRect::new(NSPoint::new(x, y), NSSize::new(w, h))
}
pub fn ns(s: &str) -> Retained<NSString> {
    NSString::from_str(s)
}
thread_local! {
    static SCALE: Cell<f64> = const { Cell::new(1.0) };
}
/// Pixels per point of the screen that's being laid out for.
pub fn set_scale(pixels: f64) {
    SCALE.set(pixels.max(1.0))
}
/// Round to whole pixels.
pub fn snap(v: f64) -> f64 {
    (v * SCALE.get()).round() / SCALE.get()
}
/// Black in light and white in dark appearance, at an opacity: the tints of a grouped form.
pub fn tint(alpha: f64) -> Retained<NSColor> {
    dynamic(move |dark| {
        let white = if dark { 1.0 } else { 0.0 };
        NSColor::colorWithSRGBRed_green_blue_alpha(white, white, white, alpha)
    })
}
/// A colour that `pick` chooses for dark or light appearance whenever it is used.
pub fn dynamic(pick: impl Fn(bool) -> Retained<NSColor> + 'static) -> Retained<NSColor> {
    let provider = RcBlock::new(move |a: NonNull<NSAppearance>| {
        // SAFETY: AppKit passes a valid appearance, and expects a colour it doesn't own.
        unsafe {
            let names = NSArray::from_slice(&[NSAppearanceNameAqua, NSAppearanceNameDarkAqua]);
            let best = a.as_ref().bestMatchFromAppearancesWithNames(&names);
            let color = pick(best.is_some_and(|n| &*n == NSAppearanceNameDarkAqua));
            NonNull::new_unchecked(Retained::autorelease_ptr(color))
        }
    });
    // SAFETY: the provider takes an appearance and returns a colour, and is kept by the colour it makes.
    unsafe { NSColor::colorWithName_dynamicProvider(None, &provider) }
}

// MARK: Descriptions

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Font {
    Title2,
    Title3,
    Countdown,
    /// A reading that stands on its own.
    Figure,
    Header,
    Body,
    BodyDigits,
    Callout,
    CalloutDigits,
    Caption,
    CaptionDigits,
}
impl Font {
    pub fn get(self) -> Option<Retained<NSFont>> {
        // SAFETY: constants exported by AppKit.
        let (regular, semibold, light, medium) =
            unsafe { (NSFontWeightRegular, NSFontWeightSemibold, NSFontWeightLight, NSFontWeightMedium) };
        let (face, size, weight) = match self {
            Font::Title2 => (Face::System, 17.0, semibold),
            Font::Title3 => (Face::System, 15.0, regular),
            Font::Countdown => (Face::Digits, 40.0, light),
            Font::Figure => (Face::Digits, 20.0, medium),
            Font::Header => (Face::System, 13.0, semibold),
            Font::Body => (Face::System, 13.0, regular),
            Font::BodyDigits => (Face::Digits, 13.0, regular),
            Font::Callout => (Face::System, 12.0, regular),
            Font::CalloutDigits => (Face::Digits, 12.0, regular),
            Font::Caption => (Face::System, 10.0, regular),
            Font::CaptionDigits => (Face::Digits, 10.0, regular),
        };
        system_font(face, size, weight)
    }
}

/// The variants of the system font.
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Face {
    System,
    /// Digits of equal width.
    Digits,
    /// All characters of equal width.
    Mono,
}
/// The system font, or a plainer variant when macOS has none to give.
///
/// Don't use NSFont's own constructors for this. AppKit declares that they always return a font, so the bindings panic
/// when they don't, and a panic ends the app. Yet `monospacedSystemFontOfSize:weight:` has returned nil in the middle of
/// drawing a meter, for reasons unknown (macOS 27.4 beta). Nothing is kept: the next drawing asks again.
pub fn system_font(face: Face, size: f64, weight: NSFontWeight) -> Option<Retained<NSFont>> {
    // SAFETY: the methods take two CGFloats and return an autoreleased font; Option allows for nil.
    let ask = |face: Face| -> Option<Retained<NSFont>> {
        unsafe {
            match face {
                Face::System => msg_send![NSFont::class(), systemFontOfSize: size, weight: weight],
                Face::Digits => msg_send![NSFont::class(), monospacedDigitSystemFontOfSize: size, weight: weight],
                Face::Mono => msg_send![NSFont::class(), monospacedSystemFontOfSize: size, weight: weight],
            }
        }
    };
    ask(face).or_else(|| {
        log::error(Channel::System, &format!("macOS returned no {face:?} font of size {size}; using a plainer one"));
        [Face::Digits, Face::System].into_iter().filter(|f| *f != face).find_map(ask)
    })
}

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Ink {
    Primary,
    Secondary,
    Accent,
    Red,
    Orange,
    Yellow,
    Green,
    Gray,
}
impl Ink {
    pub fn get(self) -> Retained<NSColor> {
        match self {
            Ink::Primary => NSColor::labelColor(),
            Ink::Secondary => NSColor::secondaryLabelColor(),
            Ink::Accent => NSColor::controlAccentColor(),
            Ink::Red => NSColor::systemRedColor(),
            Ink::Orange => NSColor::systemOrangeColor(),
            Ink::Yellow => NSColor::systemYellowColor(),
            Ink::Green => NSColor::systemGreenColor(),
            Ink::Gray => NSColor::systemGrayColor(),
        }
    }
}

/// What a control does. The functions run on the main thread and may change the state.
#[derive(Clone, Copy, Default)]
pub enum Action {
    #[default]
    None,
    Click(fn()),
    Flag(fn(bool)),
    /// Called with the value of the chosen option.
    Pick(fn(&str)),
    /// Called with the text of a field after every edit.
    Edit(fn(&str)),
    Angle(Speaker, fn(Speaker, i64)),
    /// Called on press with the row's number, and on release with None.
    Hold(fn(Option<usize>)),
}
impl PartialEq for Action {
    /// Never a reason to redraw: the current action is always stored.
    fn eq(&self, _: &Self) -> bool {
        true
    }
}

#[derive(Clone, PartialEq)]
pub struct Text {
    pub text: String,
    pub font: Font,
    pub ink: Ink,
    pub selectable: bool,
    /// 0 = as many as needed.
    pub max_lines: usize,
    pub help: String,
}

/// Choices of a pop-up menu: title and value.
pub type Options = Vec<(String, String)>;

#[derive(Clone, PartialEq)]
pub struct MeterBars {
    pub title: &'static str,
    pub labels: Vec<String>,
    pub levels: Vec<f64>,
    pub solo: Option<usize>,
    /// Pressing and holding a row solos that channel.
    pub action: Action,
}

#[derive(Clone, PartialEq)]
pub enum Elem {
    Text(Text),
    Symbol { name: &'static str, ink: Ink },
    Dot(Ink),
    Button { title: String, enabled: bool, small: bool, key: &'static str, help: &'static str, action: Action },
    /// Shows or hides the rows below it.
    Disclosure { title: &'static str, open: bool, action: Action },
    /// `big` is the regular size, for a switch that stands on its own; otherwise it's a form row's small one.
    Switch { label: String, on: bool, enabled: bool, big: bool, action: Action },
    /// A push button that stays in while it's on.
    Toggle { title: String, on: bool, enabled: bool, help: &'static str, action: Action },
    PopUp {
        label: String,
        options: Options,
        selected: String,
        enabled: bool,
        help: &'static str,
        action: Action,
    },
    Stepper { label: String, value: i64, limit: i64, action: Action },
    Field { label: String, value: String, action: Action },
    HoldButton { title: &'static str, held: bool, enabled: bool, action: Action },
    Meters(MeterBars),
}

pub fn text(font: Font, ink: Ink, s: impl Into<String>) -> Elem {
    Elem::Text(Text { text: s.into(), font, ink, selectable: false, max_lines: 0, help: String::new() })
}
pub fn body(s: impl Into<String>) -> Elem {
    text(Font::Body, Ink::Primary, s)
}
pub fn caption(s: impl Into<String>) -> Elem {
    text(Font::Caption, Ink::Secondary, s)
}
pub fn button(title: impl Into<String>, enabled: bool, f: fn()) -> Elem {
    Elem::Button { title: title.into(), enabled, small: false, key: "", help: "", action: Action::Click(f) }
}
impl Elem {
    pub fn small(mut self) -> Elem {
        if let Elem::Button { small, .. } = &mut self {
            *small = true
        }
        self
    }
    pub fn key(mut self, k: &'static str) -> Elem {
        if let Elem::Button { key, .. } = &mut self {
            *key = k
        }
        self
    }
    pub fn help(mut self, s: &'static str) -> Elem {
        match &mut self {
            Elem::Button { help, .. } | Elem::PopUp { help, .. } | Elem::Toggle { help, .. } => *help = s,
            Elem::Text(t) => t.help = s.into(),
            _ => {}
        }
        self
    }
    pub fn selectable(mut self) -> Elem {
        if let Elem::Text(t) = &mut self {
            t.selectable = true
        }
        self
    }
}

// MARK: Classes

#[derive(Default)]
pub struct TargetIvars {
    action: Cell<Action>,
    values: RefCell<Vec<String>>,
}

define_class!(
    // SAFETY: NSObject has no subclassing requirements.
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[name = "BRIRActionTarget"]
    #[ivars = TargetIvars]
    pub struct Target;

    impl Target {
        #[unsafe(method(fire:))]
        fn fire(&self, sender: &AnyObject) {
            match self.ivars().action.get() {
                Action::Click(f) => f(),
                Action::Flag(f) => {
                    // SAFETY: sent by a switch or a button.
                    let state: isize = unsafe { msg_send![sender, state] };
                    f(state != 0);
                }
                Action::Pick(f) => {
                    // SAFETY: sent by a pop-up button or a segmented control, which both have this.
                    let i: isize = unsafe { msg_send![sender, indexOfSelectedItem] };
                    let value = self.ivars().values.borrow().get(i as usize).cloned();
                    if let Some(v) = value {
                        f(&v)
                    }
                }
                Action::Angle(speaker, f) => {
                    if let Some(c) = sender.downcast_ref::<NSControl>() {
                        f(speaker, c.integerValue() as i64)
                    }
                }
                Action::None | Action::Edit(_) | Action::Hold(_) => {}
            }
        }
    }

    unsafe impl NSObjectProtocol for Target {}
    unsafe impl NSControlTextEditingDelegate for Target {
        #[unsafe(method(controlTextDidChange:))]
        fn text_did_change(&self, n: &NSNotification) {
            let field = n.object().and_then(|o| o.downcast::<NSTextField>().ok());
            if let (Some(field), Action::Edit(f)) = (field, self.ivars().action.get()) {
                f(&field.stringValue().to_string())
            }
        }
    }
    unsafe impl NSTextFieldDelegate for Target {}
);
impl Target {
    pub fn new() -> Retained<Self> {
        let this = Self::alloc(mtm()).set_ivars(TargetIvars::default());
        // SAFETY: NSObject's initialiser.
        unsafe { msg_send![super(this), init] }
    }
    pub fn set(&self, a: Action) {
        self.ivars().action.set(a)
    }
    pub fn set_values(&self, v: Vec<String>) {
        *self.ivars().values.borrow_mut() = v
    }
    /// Make this what `c` calls when used.
    pub fn attach(&self, c: &NSControl) {
        // SAFETY: `fire:` takes the sender.
        unsafe {
            c.setTarget(Some(self));
            c.setAction(Some(sel!(fire:)));
        }
    }
}

#[derive(Default)]
pub struct CustomIvars<T> {
    data: RefCell<Option<T>>,
    action: Cell<Action>,
    pressed: Cell<Option<usize>>,
    /// Accessibility elements last handed out; clients only hold references to them.
    parts: RefCell<Option<Retained<NSArray>>>,
    /// The moving parts of each meter.
    meters: RefCell<Vec<(Retained<MeterFill>, Retained<MeterValue>)>>,
}

fn location(v: &NSView, e: &NSEvent) -> NSPoint {
    v.convertPoint_fromView(e.locationInWindow(), None)
}

#[derive(Clone, PartialEq)]
pub struct HoldFace {
    title: &'static str,
    held: bool,
    enabled: bool,
}

define_class!(
    /// Momentary button: reports press and release so the app can act while it's held.
    // SAFETY: NSView has no special subclassing requirements.
    #[unsafe(super(NSView, NSResponder, NSObject))]
    #[thread_kind = MainThreadOnly]
    #[name = "BRIRHoldButton"]
    #[ivars = CustomIvars<HoldFace>]
    pub struct HoldButton;

    impl HoldButton {
        #[unsafe(method(isFlipped))]
        fn is_flipped(&self) -> bool {
            true
        }
        #[unsafe(method(drawRect:))]
        fn draw(&self, _: NSRect) {
            let Some(face) = self.ivars().data.borrow().clone() else { return };
            let b = self.bounds();
            let fill = if face.held {
                NSColor::systemYellowColor()
            } else {
                tint(0.095)
            };
            fill.setFill();
            NSBezierPath::bezierPathWithRoundedRect_xRadius_yRadius(b, 6.0, 6.0).fill();
            // SAFETY: a constant exported by AppKit.
            let font = system_font(Face::System, 12.0, unsafe { NSFontWeightMedium });
            let ink = if face.held { NSColor::blackColor() } else { NSColor::labelColor() };
            let s = styled(face.title, font.as_deref(), &ink);
            let size = s.size();
            s.drawAtPoint(NSPoint::new((b.size.width - size.width) / 2.0, (b.size.height - size.height) / 2.0));
        }
        #[unsafe(method(acceptsFirstMouse:))]
        fn accepts_first_mouse(&self, _: Option<&NSEvent>) -> bool {
            false
        }
        #[unsafe(method(mouseDown:))]
        fn mouse_down(&self, e: &NSEvent) {
            self.press(e)
        }
        #[unsafe(method(mouseDragged:))]
        fn mouse_dragged(&self, e: &NSEvent) {
            self.press(e)
        }
        #[unsafe(method(mouseUp:))]
        fn mouse_up(&self, _: &NSEvent) {
            self.report(None)
        }
        #[unsafe(method(isAccessibilityElement))]
        fn is_accessibility_element(&self) -> bool {
            true
        }
        #[unsafe(method_id(accessibilityRole))]
        fn accessibility_role(&self) -> Retained<NSString> {
            // SAFETY: a constant exported by AppKit.
            unsafe { NSAccessibilityButtonRole }.retain()
        }
        #[unsafe(method_id(accessibilityLabel))]
        fn accessibility_label(&self) -> Retained<NSString> {
            ns(self.ivars().data.borrow().as_ref().map_or("", |f| f.title))
        }
        #[unsafe(method(isAccessibilityEnabled))]
        fn is_accessibility_enabled(&self) -> bool {
            self.ivars().data.borrow().as_ref().is_some_and(|f| f.enabled)
        }
    }
);
impl HoldButton {
    fn press(&self, e: &NSEvent) {
        let enabled = self.ivars().data.borrow().as_ref().is_some_and(|f| f.enabled);
        let inside = self.mouse_inRect(location(self, e), self.bounds());
        self.report((enabled && inside).then_some(0));
    }
    fn report(&self, pressed: Option<usize>) {
        if self.ivars().pressed.replace(pressed) != pressed {
            if let Action::Hold(f) = self.ivars().action.get() {
                f(pressed)
            }
        }
    }
}

define_class!(
    /// The lit part of a meter: a layer of one colour, so moving it draws nothing.
    // SAFETY: NSView has no special subclassing requirements.
    #[unsafe(super(NSView, NSResponder, NSObject))]
    #[thread_kind = MainThreadOnly]
    #[name = "BRIRMeterFill"]
    #[ivars = Cell<f64>]
    struct MeterFill;

    impl MeterFill {
        #[unsafe(method(wantsUpdateLayer))]
        fn wants_update_layer(&self) -> bool {
            true
        }
        #[unsafe(method(updateLayer))]
        fn update_layer(&self) {
            let color = match meter_color(self.ivars().get()) {
                MeterColor::Red => NSColor::systemRedColor(),
                MeterColor::Orange => NSColor::systemOrangeColor(),
                MeterColor::Green => NSColor::systemGreenColor(),
            };
            if let Some(layer) = self.layer() {
                layer.setBackgroundColor(Some(&color.CGColor()));
                layer.setCornerRadius(2.5);
            }
        }
        #[unsafe(method_id(hitTest:))]
        fn hit_test(&self, _: NSPoint) -> Option<Retained<NSView>> {
            None
        }
    }
);
define_class!(
    /// The figure at the end of a meter.
    // SAFETY: NSView has no special subclassing requirements.
    #[unsafe(super(NSView, NSResponder, NSObject))]
    #[thread_kind = MainThreadOnly]
    #[name = "BRIRMeterValue"]
    #[ivars = RefCell<String>]
    struct MeterValue;

    impl MeterValue {
        #[unsafe(method(isFlipped))]
        fn is_flipped(&self) -> bool {
            true
        }
        #[unsafe(method(drawRect:))]
        fn draw(&self, _: NSRect) {
            // SAFETY: a constant exported by AppKit.
            let font = system_font(Face::Digits, 10.0, unsafe { NSFontWeightRegular });
            let s = styled(&self.ivars().borrow(), font.as_deref(), &NSColor::secondaryLabelColor());
            s.drawAtPoint(NSPoint::new(self.bounds().size.width - s.size().width, 0.0));
        }
        #[unsafe(method_id(hitTest:))]
        fn hit_test(&self, _: NSPoint) -> Option<Retained<NSView>> {
            None
        }
    }
);

define_class!(
    /// One labelled bar per channel, under a title. With an action, pressing and holding a row reports that channel.
    ///
    /// Levels change many times a second. The moving parts are small views of their own: a large view that is
    /// redrawn that often gets GPU-accelerated drawing from Core Animation, which takes 200 MB of memory.
    // SAFETY: NSView has no special subclassing requirements.
    #[unsafe(super(NSView, NSResponder, NSObject))]
    #[thread_kind = MainThreadOnly]
    #[name = "BRIRMeterBars"]
    #[ivars = CustomIvars<MeterBars>]
    pub struct MeterView;

    impl MeterView {
        #[unsafe(method(isFlipped))]
        fn is_flipped(&self) -> bool {
            true
        }
        #[unsafe(method(drawRect:))]
        fn draw(&self, dirty: NSRect) {
            let data = self.ivars().data.borrow();
            let Some(m) = data.as_ref() else { return };
            let w = self.bounds().size.width;
            if dirty.origin.y < METER_TITLE {
                // SAFETY: a constant exported by AppKit.
                let font = system_font(Face::System, 10.0, unsafe { NSFontWeightSemibold });
                styled(m.title, font.as_deref(), &NSColor::labelColor()).drawAtPoint(NSPoint::new(0.0, 0.0));
            }
            // SAFETY: a constant exported by AppKit.
            let mono = system_font(Face::Mono, 10.0, unsafe { NSFontWeightRegular });
            for (i, &db) in m.levels.iter().enumerate() {
                let y = meter_row(i);
                if y > dirty.origin.y + dirty.size.height || y + METER_ROW < dirty.origin.y {
                    continue;
                }
                if m.solo == Some(i) {
                    NSColor::controlAccentColor().colorWithAlphaComponent(0.25).setFill();
                    let r = rect(0.0, y, w, METER_ROW);
                    NSBezierPath::bezierPathWithRoundedRect_xRadius_yRadius(r, 4.0, 4.0).fill();
                }
                let ink = if lit(db) { NSColor::labelColor() } else { NSColor::secondaryLabelColor() };
                styled(&m.label(i), mono.as_deref(), &ink).drawAtPoint(NSPoint::new(4.0, y + 1.0));
                tint(0.0825).setFill();
                let track = rect(42.0, y + 5.0, w - 94.0, 5.0);
                NSBezierPath::bezierPathWithRoundedRect_xRadius_yRadius(track, 2.5, 2.5).fill();
            }
        }
        #[unsafe(method(setFrameSize:))]
        fn set_frame_size(&self, size: NSSize) {
            // SAFETY: calling the overridden method with its own argument.
            let _: () = unsafe { msg_send![super(self), setFrameSize: size] };
            self.show_levels();
        }
        #[unsafe(method(mouseDown:))]
        fn mouse_down(&self, e: &NSEvent) {
            let row = self.row_at(e);
            self.report(row)
        }
        #[unsafe(method(mouseDragged:))]
        fn mouse_dragged(&self, e: &NSEvent) {
            // Like a button: released while the pointer is outside the row that was pressed.
            if self.ivars().pressed.get().is_some() && self.row_at(e) != self.ivars().pressed.get() {
                self.report(None)
            }
        }
        #[unsafe(method(mouseUp:))]
        fn mouse_up(&self, _: &NSEvent) {
            self.report(None)
        }
        #[unsafe(method_id(view:stringForToolTip:point:userData:))]
        fn tool_tip(&self, _: &NSView, _: NSToolTipTag, p: NSPoint, _: *mut std::ffi::c_void) -> Retained<NSString> {
            let data = self.ivars().data.borrow();
            let label = data.as_ref().zip(meter_at(p.y)).map(|(m, i)| m.label(i)).unwrap_or_default();
            ns(&format!("Hold to hear only {label}"))
        }
        #[unsafe(method(isAccessibilityElement))]
        fn is_accessibility_element(&self) -> bool {
            true
        }
        #[unsafe(method_id(accessibilityRole))]
        fn accessibility_role(&self) -> Retained<NSString> {
            // SAFETY: a constant exported by AppKit.
            unsafe { NSAccessibilityGroupRole }.retain()
        }
        #[unsafe(method_id(accessibilityLabel))]
        fn accessibility_label(&self) -> Retained<NSString> {
            ns(&self.ivars().data.borrow().as_ref().map_or(String::new(), MeterBars::description))
        }
        /// One button per channel where holding a channel does something.
        #[unsafe(method_id(accessibilityChildren))]
        fn accessibility_children(&self) -> Option<Retained<NSArray>> {
            self.channel_buttons()
        }
    }
);

const METER_TITLE: f64 = 13.0;
const METER_ROW: f64 = 15.0;
fn meter_row(i: usize) -> f64 {
    METER_TITLE + 3.0 + i as f64 * (METER_ROW + 3.0)
}
fn meter_at(y: f64) -> Option<usize> {
    let i = (y - meter_row(0)) / (METER_ROW + 3.0);
    (i >= 0.0 && i.fract() * (METER_ROW + 3.0) <= METER_ROW).then_some(i as usize)
}
#[derive(PartialEq)]
enum MeterColor {
    Green,
    Orange,
    Red,
}
fn meter_color(db: f64) -> MeterColor {
    match db {
        _ if db > -0.1 => MeterColor::Red,
        _ if db > -6.0 => MeterColor::Orange,
        _ => MeterColor::Green,
    }
}
/// Whether a channel counts as carrying a signal.
fn lit(db: f64) -> bool {
    db > -70.0
}
impl MeterBars {
    fn label(&self, i: usize) -> String {
        self.labels.get(i).cloned().unwrap_or((i + 1).to_string())
    }
    fn value(&self, i: usize) -> String {
        let db = self.levels[i];
        if db <= -119.9 { "—".into() } else { format!("{db:.1}") }
    }
    fn description(&self) -> String {
        let levels: Vec<String> =
            (0..self.levels.len()).map(|i| format!("{} {}", self.label(i), self.value(i))).collect();
        format!("{}: {}", self.title, levels.join(", "))
    }
    fn height(&self) -> f64 {
        meter_row(self.levels.len()) - 3.0
    }
}
/// Move a view, if it isn't there already.
fn place(v: &NSView, frame: NSRect) {
    if v.frame() != frame {
        v.setFrame(frame);
    }
}
impl MeterView {
    fn channel_buttons(&self) -> Option<Retained<NSArray>> {
        let data = self.ivars().data.borrow();
        let m = data.as_ref().filter(|m| matches!(m.action, Action::Hold(_)))?;
        let window = self.window()?;
        let w = self.bounds().size.width;
        let channel = |i: usize| {
            let frame = self.convertRect_toView(rect(0.0, meter_row(i), w, METER_ROW), None);
            // SAFETY: the role is a constant exported by AppKit, and the parent is a live view.
            unsafe {
                NSAccessibilityElement::accessibilityElementWithRole_frame_label_parent(
                    NSAccessibilityButtonRole,
                    window.convertRectToScreen(frame),
                    Some(&ns(&format!("{}, {}", m.label(i), m.value(i)))),
                    Some(self),
                )
            }
        };
        let channels: Vec<_> = (0..m.levels.len()).map(channel).collect();
        let channels = NSArray::from_retained_slice(&channels);
        self.ivars().parts.replace(Some(channels.clone()));
        Some(channels)
    }
    fn row_at(&self, e: &NSEvent) -> Option<usize> {
        let rows = self.ivars().data.borrow().as_ref().map_or(0, |m| m.levels.len());
        let p = location(self, e);
        meter_at(p.y).filter(|i| *i < rows && p.x >= 0.0 && p.x < self.bounds().size.width)
    }
    fn report(&self, pressed: Option<usize>) {
        if let Action::Hold(f) = self.ivars().action.get() {
            if self.ivars().pressed.replace(pressed) != pressed {
                f(pressed)
            }
        }
    }
    fn update(&self, m: &MeterBars) {
        self.ivars().action.set(m.action);
        // Busy only if AppKit called back while the meter is drawn; the next levels are a fraction of a second away.
        let Ok(mut data) = self.ivars().data.try_borrow_mut() else { return };
        let old = data.replace(m.clone());
        drop(data);
        let w = self.bounds().size.width;
        let same_rows = old.as_ref().is_some_and(|o| o.levels.len() == m.levels.len() && o.labels == m.labels);
        match old {
            Some(o) if same_rows => {
                for i in 0..m.levels.len() {
                    let look = |m: &MeterBars| (m.solo == Some(i), lit(m.levels[i]));
                    if look(&o) != look(m) {
                        self.setNeedsDisplayInRect(rect(0.0, meter_row(i), w, METER_ROW));
                    }
                }
            }
            _ => {
                self.setNeedsDisplay(true);
                self.removeAllToolTips();
                if matches!(m.action, Action::Hold(_)) {
                    for i in 0..m.levels.len() {
                        // SAFETY: the view implements the tool-tip method above and owns the tag.
                        unsafe {
                            let r = rect(0.0, meter_row(i), 10_000.0, METER_ROW);
                            self.addToolTipRect_owner_userData(r, self, std::ptr::null_mut());
                        }
                    }
                }
            }
        }
        self.show_levels();
    }
    /// Bring the moving parts up to date.
    fn show_levels(&self) {
        let data = self.ivars().data.borrow();
        let Some(m) = data.as_ref() else { return };
        let Ok(mut meters) = self.ivars().meters.try_borrow_mut() else { return };
        while meters.len() > m.levels.len() {
            if let Some((fill, value)) = meters.pop() {
                fill.removeFromSuperview();
                value.removeFromSuperview();
            }
        }
        while meters.len() < m.levels.len() {
            // SAFETY: plain NSView initializers.
            let part: (Retained<MeterFill>, Retained<MeterValue>) = unsafe {
                (
                    msg_send![super(MeterFill::alloc(mtm()).set_ivars(Cell::new(f64::NAN))), init],
                    msg_send![super(MeterValue::alloc(mtm()).set_ivars(RefCell::default())), init],
                )
            };
            part.0.setWantsLayer(true);
            self.addSubview(&part.0);
            self.addSubview(&part.1);
            meters.push(part);
        }
        let w = self.bounds().size.width;
        for (i, (fill, value)) in meters.iter().enumerate() {
            let (db, y) = (m.levels[i], meter_row(i));
            // `clamp` lets NaN through, and Core Animation ends the app over a frame that isn't a number.
            let level = if db.is_nan() { 0.0 } else { ((db + 60.0) / 60.0).clamp(0.0, 1.0) };
            let lit_width = snap(level * (w - 94.0));
            place(fill, rect(42.0, y + 5.0, lit_width, 5.0));
            if meter_color(fill.ivars().replace(db)) != meter_color(db) {
                fill.setNeedsDisplay(true);
            }
            place(value, rect(w - 44.0, y + 1.0, 40.0, METER_ROW - 1.0));
            let text = m.value(i);
            if *value.ivars().borrow() != text {
                value.ivars().replace(text);
                value.setNeedsDisplay(true);
            }
        }
    }
}

/// Draw in one line at most `width` wide, ending in … if it doesn't fit.
pub fn draw_truncated(s: &NSAttributedString, x: f64, y: f64, width: f64) {
    let size = s.size();
    if size.width.ceil() <= width {
        return s.drawAtPoint(NSPoint::new(x, y));
    }
    let options = NSStringDrawingOptions::UsesLineFragmentOrigin | NSStringDrawingOptions::TruncatesLastVisibleLine;
    s.drawWithRect_options_context(rect(x, y, width, size.height), options, None);
}

/// An SF Symbol in one colour.
pub fn symbol(name: &str, size: f64, color: &NSColor) -> Option<Retained<NSImage>> {
    // SAFETY: a constant exported by AppKit.
    let weight = unsafe { if size > 20.0 { NSFontWeightRegular } else { NSFontWeightSemibold } };
    let config = NSImageSymbolConfiguration::configurationWithPointSize_weight(size, weight)
        .configurationByApplyingConfiguration(&NSImageSymbolConfiguration::configurationWithPaletteColors(&NSArray::from_slice(&[color])));
    NSImage::imageWithSystemSymbolName_accessibilityDescription(&ns(name), None)?.imageWithSymbolConfiguration(&config)
}

/// The symbol of a disclosure, with some space after it.
fn chevron(name: &str) -> Option<Retained<NSImage>> {
    let image = symbol(name, 9.5, &NSColor::labelColor())?;
    let s = image.size();
    let draw = RcBlock::new(move |r: NSRect| {
        image.drawInRect(rect(r.origin.x + (10.0 - s.width) / 2.0, r.origin.y, s.width, s.height));
        Bool::YES
    });
    Some(NSImage::imageWithSize_flipped_drawingHandler(NSSize::new(10.0, s.height), false, &draw))
}

/// Text to draw. Without a font it's drawn in AppKit's default one.
pub fn styled(s: &str, font: Option<&NSFont>, color: &NSColor) -> Retained<NSAttributedString> {
    // SAFETY: the attributes have the types AppKit documents for them.
    unsafe {
        let attrs = match font {
            Some(font) => NSDictionary::from_slices::<NSString>(
                &[NSFontAttributeName, NSForegroundColorAttributeName],
                &[font as &AnyObject, color as &AnyObject],
            ),
            None => NSDictionary::from_slices::<NSString>(&[NSForegroundColorAttributeName], &[color as &AnyObject]),
        };
        NSAttributedString::initWithString_attributes(NSAttributedString::alloc(), &ns(s), Some(&attrs))
    }
}

/// A plain coloured (and optionally rounded) rectangle that follows light and dark appearance.
pub fn color_box(color: &NSColor, radius: f64) -> Retained<NSBox> {
    let b = NSBox::initWithFrame(NSBox::alloc(mtm()), NSRect::ZERO);
    b.setBoxType(NSBoxType::Custom);
    b.setTitlePosition(NSTitlePosition::NoTitle);
    b.setBorderWidth(0.0);
    b.setFillColor(color);
    b.setCornerRadius(radius);
    b.setAccessibilityElement(false);
    b
}

// MARK: Widgets

/// A view showing an [`Elem`].
pub struct Widget {
    pub view: Retained<NSView>,
    elem: Elem,
    target: Option<Retained<Target>>,
    /// Size at the width last asked for.
    measured: Cell<Option<(f64, NSSize)>>,
}

fn upcast<T: ClassType + Message + AsRef<NSView>>(v: Retained<T>) -> Retained<NSView> {
    let v: &NSView = (*v).as_ref();
    v.retain()
}

/// Labels draw their text this far inside their frame.
const LABEL_INSET: f64 = 2.0;

impl Widget {
    pub fn new(elem: &Elem, parent: &NSView) -> Widget {
        let mtm = mtm();
        let mut target = None;
        let mut control = |c: &NSControl| {
            let t = Target::new();
            t.attach(c);
            target = Some(t);
        };
        let view = match elem {
            Elem::Text(_) => upcast(NSTextField::wrappingLabelWithString(&ns(""), mtm)),
            Elem::Symbol { .. } => upcast(NSImageView::new(mtm)),
            Elem::Dot(ink) => upcast(color_box(&ink.get(), 4.5)),
            Elem::Button { small, .. } => {
                let b = NSButton::new(mtm);
                b.setBezelStyle(NSBezelStyle::Push);
                if *small {
                    b.setControlSize(NSControlSize::Small);
                    // SAFETY: a constant exported by AppKit.
                    b.setFont(system_font(Face::System, 11.0, unsafe { NSFontWeightRegular }).as_deref());
                }
                control(&b);
                upcast(b)
            }
            Elem::Disclosure { title, .. } => {
                let b = NSButton::new(mtm);
                b.setBordered(false);
                b.setTitle(&ns(title));
                b.setFont(Font::Body.get().as_deref());
                b.setImagePosition(NSCellImagePosition::ImageLeading);
                b.setAlignment(NSTextAlignment::Left);
                b.setContentTintColor(Some(&NSColor::labelColor()));
                control(&b);
                upcast(b)
            }
            Elem::Switch { big, .. } => {
                let s = NSSwitch::new(mtm);
                s.setControlSize(if *big { NSControlSize::Regular } else { NSControlSize::Mini });
                control(&s);
                upcast(s)
            }
            Elem::Toggle { .. } => {
                let b = NSButton::new(mtm);
                b.setBezelStyle(NSBezelStyle::Push);
                b.setButtonType(NSButtonType::PushOnPushOff);
                control(&b);
                upcast(b)
            }
            Elem::PopUp { .. } => {
                let p = NSPopUpButton::new(mtm);
                p.setAutoenablesItems(false);
                if let Some(c) = p.cell() {
                    c.setLineBreakMode(NSLineBreakMode::ByTruncatingTail);
                }
                control(&p);
                upcast(p)
            }
            Elem::Stepper { limit, .. } => {
                let s = NSStepper::new(mtm);
                s.setMinValue(-*limit as f64);
                s.setMaxValue(*limit as f64);
                s.setIncrement(5.0);
                s.setValueWraps(false);
                control(&s);
                upcast(s)
            }
            Elem::Field { label, .. } => {
                let f = NSTextField::textFieldWithString(&ns(""), mtm);
                f.setBordered(false);
                f.setDrawsBackground(false);
                f.setFocusRingType(NSFocusRingType::None);
                f.setAlignment(NSTextAlignment::Right);
                f.setUsesSingleLineMode(true);
                f.setAccessibilityLabel(Some(&ns(label)));
                let t = Target::new();
                // SAFETY: the target is a text-field delegate, and kept alongside the field.
                unsafe { f.setDelegate(Some(objc2::runtime::ProtocolObject::from_ref(&*t))) };
                target = Some(t);
                upcast(f)
            }
            Elem::HoldButton { .. } => {
                let this = HoldButton::alloc(mtm).set_ivars(CustomIvars::default_for());
                // SAFETY: NSView's initialiser.
                let v: Retained<HoldButton> = unsafe { msg_send![super(this), init] };
                upcast(v)
            }
            Elem::Meters(_) => {
                let this = MeterView::alloc(mtm).set_ivars(CustomIvars::default_for());
                // SAFETY: NSView's initialiser.
                let v: Retained<MeterView> = unsafe { msg_send![super(this), init] };
                upcast(v)
            }
        };
        parent.addSubview(&view);
        let w = Widget { view, elem: elem.clone(), target, measured: Cell::new(None) };
        w.show(None, elem);
        w
    }

    /// Whether `elem` can be shown by changing this view.
    pub fn fits(&self, elem: &Elem) -> bool {
        match (&self.elem, elem) {
            (Elem::Button { small: a, .. }, Elem::Button { small: b, .. }) => a == b,
            (Elem::Switch { big: a, .. }, Elem::Switch { big: b, .. }) => a == b,
            (a, b) => std::mem::discriminant(a) == std::mem::discriminant(b),
        }
    }

    pub fn update(&mut self, elem: &Elem) {
        let old = std::mem::replace(&mut self.elem, elem.clone());
        self.show(Some(&old), elem);
    }

    fn cast<T: objc2::DowncastTarget>(&self) -> &T {
        self.view.downcast_ref().expect("a widget's view has the class made for its element")
    }

    fn show(&self, old: Option<&Elem>, elem: &Elem) {
        let changed = old != Some(elem);
        if changed && !matches!(elem, Elem::Meters(_)) {
            self.measured.set(None);
        }
        let act = |a: &Action| {
            if let Some(t) = &self.target {
                t.set(*a)
            }
        };
        let help = |s: &str| self.view.setToolTip(if s.is_empty() { None } else { Some(ns(s)) }.as_deref());
        match elem {
            Elem::Text(t) if changed => {
                let f: &NSTextField = self.cast();
                let before = old.and_then(|o| if let Elem::Text(t) = o { Some(t) } else { None });
                if before.is_none_or(|b| (b.font, b.ink, b.selectable) != (t.font, t.ink, t.selectable)) {
                    f.setFont(t.font.get().as_deref());
                    f.setTextColor(Some(&t.ink.get()));
                    f.setSelectable(t.selectable);
                    f.setMaximumNumberOfLines(t.max_lines as isize);
                    if let Some(c) = f.cell() {
                        c.setTruncatesLastVisibleLine(t.max_lines > 0);
                    }
                }
                if before.is_none_or(|b| b.text != t.text) {
                    f.setStringValue(&ns(&t.text));
                }
                if before.is_none_or(|b| b.help != t.help) {
                    help(&t.help);
                }
            }
            Elem::Symbol { name, ink } if changed => {
                let v: &NSImageView = self.cast();
                v.setImage(symbol(name, if *name == "waveform.path.ecg" { 26.0 } else { 11.0 }, &ink.get()).as_deref());
            }
            Elem::Dot(ink) if changed => self.cast::<NSBox>().setFillColor(&ink.get()),
            Elem::Button { title, enabled, key, help: h, action, .. } => {
                act(action);
                if changed {
                    let b: &NSButton = self.cast();
                    b.setTitle(&ns(title));
                    b.setEnabled(*enabled);
                    b.setKeyEquivalent(&ns(key));
                    help(h);
                }
            }
            Elem::Disclosure { open, action, .. } => {
                act(action);
                if changed {
                    let name = if *open { "chevron.down" } else { "chevron.right" };
                    self.cast::<NSButton>().setImage(chevron(name).as_deref());
                }
            }
            Elem::Toggle { title, on, enabled, help: h, action } => {
                act(action);
                let b: &NSButton = self.cast();
                if (b.state() != 0) != *on {
                    b.setState(*on as isize);
                }
                if changed {
                    b.setTitle(&ns(title));
                    b.setEnabled(*enabled);
                    help(h);
                }
            }
            Elem::Switch { label, on, enabled, action, .. } => {
                act(action);
                let s: &NSSwitch = self.cast();
                // Compared with the control itself, which has already changed when the user clicked it.
                if (s.state() != 0) != *on {
                    s.setState(*on as isize);
                }
                if changed {
                    s.setEnabled(*enabled);
                    s.setAccessibilityLabel(Some(&ns(label)));
                }
            }
            Elem::PopUp { label, options, selected, enabled, help: h, action, .. } => {
                act(action);
                let p: &NSPopUpButton = self.cast();
                let old_options = old.and_then(|o| if let Elem::PopUp { options, .. } = o { Some(options) } else { None });
                if old_options != Some(options) {
                    fill_menu(p, options);
                    self.target.iter().for_each(|t| t.set_values(options.iter().map(|o| o.1.clone()).collect()));
                }
                let index = options.iter().position(|o| o.1 == *selected).map_or(-1, |i| i as isize);
                if p.indexOfSelectedItem() != index {
                    p.selectItemAtIndex(index);
                }
                if changed {
                    p.setEnabled(*enabled);
                    p.setAccessibilityLabel(Some(&ns(label)));
                    help(h);
                }
            }
            Elem::Stepper { label, value, action, .. } => {
                act(action);
                let s: &NSStepper = self.cast();
                if s.integerValue() as i64 != *value {
                    s.setIntegerValue(*value as isize);
                }
                if changed {
                    s.setAccessibilityLabel(Some(&ns(label)));
                }
            }
            Elem::Field { value, action, .. } => {
                act(action);
                let f: &NSTextField = self.cast();
                if f.stringValue().to_string() != *value {
                    f.setStringValue(&ns(value));
                }
            }
            Elem::HoldButton { title, held, enabled, action } => {
                let b: &HoldButton = self.cast();
                b.ivars().action.set(*action);
                if changed {
                    b.ivars().data.replace(Some(HoldFace { title, held: *held, enabled: *enabled }));
                    b.setNeedsDisplay(true);
                }
            }
            Elem::Meters(m) => {
                if changed {
                    self.cast::<MeterView>().update(m);
                    self.measured.set(None);
                }
            }
            _ => {}
        }
    }

    /// Size at most `width` wide, as the layout sees it.
    pub fn size(&self, width: f64) -> NSSize {
        if let Some((w, s)) = self.measured.get() {
            if w == width {
                return s;
            }
        }
        let s = match &self.elem {
            Elem::Text(t) => {
                let bounds = rect(0.0, 0.0, width + 2.0 * LABEL_INSET, 1e5);
                let mut s = self.cast::<NSTextField>().cell().map_or(NSSize::ZERO, |c| c.cellSizeForBounds(bounds));
                if t.max_lines > 0 {
                    // The cell measures all the lines, not only the ones it will show.
                    if let Some(one) = t.font.get() {
                        let line = (one.ascender() - one.descender() + one.leading()).ceil();
                        s.height = s.height.min(t.max_lines as f64 * line);
                    }
                }
                NSSize::new((s.width - 2.0 * LABEL_INSET).ceil().min(width), s.height.ceil())
            }
            Elem::Symbol { .. } => self.cast::<NSImageView>().image().map_or(NSSize::ZERO, |i| i.size()),
            Elem::Dot(_) => NSSize::new(9.0, 9.0),
            Elem::Button { .. } | Elem::Toggle { .. } | Elem::Stepper { .. } => self.view.fittingSize(),
            Elem::PopUp { .. } => {
                let s = self.view.fittingSize();
                NSSize::new(s.width.min(width), s.height)
            }
            Elem::Switch { big: true, .. } => self.view.fittingSize(),
            Elem::Disclosure { .. } => NSSize::new(width, 24.0),
            Elem::Switch { .. } => NSSize::new(36.0, 16.0),
            Elem::Field { .. } => NSSize::new(width, 16.0),
            Elem::HoldButton { .. } => NSSize::new(134.0, 25.0),
            Elem::Meters(m) => NSSize::new(width, m.height()),
        };
        self.measured.set(Some((width, s)));
        s
    }

    /// Put the view where the layout wants it.
    pub fn place(&self, r: NSRect) {
        let NSRect { origin: o, size: s } = r;
        let r = match &self.elem {
            Elem::Text(_) => rect(o.x - LABEL_INSET, o.y, s.width + 2.0 * LABEL_INSET, s.height),
            Elem::Field { .. } => rect(o.x - LABEL_INSET, o.y, s.width + 2.0 * LABEL_INSET, s.height),
            _ => rect(o.x, o.y, s.width, s.height),
        };
        let bezeled = matches!(
            self.elem,
            Elem::Button { .. } | Elem::Toggle { .. } | Elem::Stepper { .. } | Elem::PopUp { .. }
        );
        let r = if bezeled {
            self.view.frameForAlignmentRect(r)
        } else {
            r
        };
        let r = rect(snap(r.origin.x), snap(r.origin.y), snap(r.size.width), snap(r.size.height));
        if self.view.frame() != r {
            let resized = self.view.frame().size != r.size;
            self.view.setFrame(r);
            if resized && matches!(self.elem, Elem::Meters(_)) {
                self.view.setNeedsDisplay(true);
            }
        }
    }

    pub fn remove(&self) {
        self.view.removeFromSuperview();
    }
}

impl<T> CustomIvars<T> {
    fn default_for() -> Self {
        CustomIvars {
            data: RefCell::new(None),
            action: Cell::new(Action::None),
            pressed: Cell::new(None),
            parts: RefCell::new(None),
            meters: RefCell::new(Vec::new()),
        }
    }
}

/// Fill a pop-up with titles, which needn't be unique (unlike with `addItemWithTitle`).
pub fn fill_menu(p: &NSPopUpButton, options: &Options) {
    p.removeAllItems();
    let Some(menu) = p.menu() else { return };
    for (title, _) in options {
        let item = NSMenuItem::new(mtm());
        item.setTitle(&ns(title));
        menu.addItem(&item);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use objc2::runtime::{AnyClass, Imp, Sel};

    extern "C-unwind" fn no_font(_: &AnyClass, _: Sel, _: f64, _: f64) -> *mut NSFont {
        std::ptr::null_mut()
    }
    /// Run `f` while these class methods of NSFont return nil. Only this module's test looks fonts up.
    fn without(methods: &[Sel], f: impl FnOnce()) {
        // SAFETY: the replacement has the signature of the methods it stands in for, which are put back afterwards.
        unsafe {
            let none = std::mem::transmute::<extern "C-unwind" fn(&'static AnyClass, Sel, f64, f64) -> *mut NSFont, Imp>(no_font);
            let methods: Vec<_> = methods.iter().map(|s| NSFont::class().class_method(*s).unwrap()).collect();
            let real: Vec<_> = methods.iter().map(|m| m.set_implementation(none)).collect();
            f();
            for (method, real) in methods.iter().zip(real) {
                method.set_implementation(real);
            }
        }
    }

    /// macOS returned no monospaced font while a meter was being drawn, and that ended the app.
    #[test]
    fn text_can_be_drawn_when_macos_returns_no_font() {
        let system = sel!(systemFontOfSize:weight:);
        let digits = sel!(monospacedDigitSystemFontOfSize:weight:);
        let mono = sel!(monospacedSystemFontOfSize:weight:);
        // SAFETY: a constant exported by AppKit.
        let get = |face| system_font(face, 10.0, unsafe { NSFontWeightRegular });
        let draws = |face| styled("FL", get(face).as_deref(), &NSColor::blackColor()).size().width > 0.0;

        let [plain, even, fixed] = [Face::System, Face::Digits, Face::Mono].map(|f| get(f).unwrap());
        assert!(fixed.isFixedPitch());
        assert!(plain.isEqual(Some(&NSFont::systemFontOfSize(10.0))), "regular weight is the plain system font");

        without(&[mono], || {
            assert!(get(Face::Mono).unwrap().isEqual(Some(&even)));
            assert!(draws(Face::Mono));
        });
        without(&[mono, digits], || assert!(get(Face::Mono).unwrap().isEqual(Some(&plain))));
        without(&[mono, digits, system], || {
            for face in [Face::System, Face::Digits, Face::Mono] {
                assert!(get(face).is_none());
                assert!(draws(face));
            }
            assert!(Font::Body.get().is_none());
        });
        assert!(get(Face::Mono).unwrap().isFixedPitch(), "asks again next time");
    }
}
