//! Views the windows are made of. Each element is described by an [`Elem`]; a [`Widget`] is the view showing it, and
//! only changes what differs from the description it showed before.

use crate::brir::Speaker;
use block2::RcBlock;
use objc2::rc::{Allocated, Retained};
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
    let provider = RcBlock::new(move |a: NonNull<NSAppearance>| {
        // SAFETY: AppKit passes a valid appearance, and expects a colour it doesn't own.
        unsafe {
            let names = NSArray::from_slice(&[NSAppearanceNameAqua, NSAppearanceNameDarkAqua]);
            let best = a.as_ref().bestMatchFromAppearancesWithNames(&names);
            let white = if best.is_some_and(|n| &*n == NSAppearanceNameDarkAqua) { 1.0 } else { 0.0 };
            let color = NSColor::colorWithSRGBRed_green_blue_alpha(white, white, white, alpha);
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
    Header,
    Body,
    BodyDigits,
    Callout,
    CalloutDigits,
    Caption,
    CaptionDigits,
}
impl Font {
    pub fn get(self) -> Retained<NSFont> {
        // SAFETY: constants exported by AppKit.
        let (regular, semibold, light) = unsafe { (NSFontWeightRegular, NSFontWeightSemibold, NSFontWeightLight) };
        let digits = NSFont::monospacedDigitSystemFontOfSize_weight;
        match self {
            Font::Title2 => NSFont::systemFontOfSize_weight(17.0, semibold),
            Font::Title3 => NSFont::systemFontOfSize(15.0),
            Font::Countdown => digits(40.0, light),
            Font::Header => NSFont::systemFontOfSize_weight(13.0, semibold),
            Font::Body => NSFont::systemFontOfSize(13.0),
            Font::BodyDigits => digits(13.0, regular),
            Font::Callout => NSFont::systemFontOfSize(12.0),
            Font::CalloutDigits => digits(12.0, regular),
            Font::Caption => NSFont::systemFontOfSize(10.0),
            Font::CaptionDigits => digits(10.0, regular),
        }
    }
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
#[derive(Clone, Copy)]
pub enum Action {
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
    Switch { label: String, on: bool, enabled: bool, action: Action },
    PopUp {
        label: String,
        options: Options,
        selected: String,
        enabled: bool,
        help: &'static str,
        action: Action,
        /// Drawn as a button, as outside a form.
        bordered: bool,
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
            Elem::Button { help, .. } | Elem::PopUp { help, .. } => *help = s,
            Elem::Text(t) => t.help = s.into(),
            _ => {}
        }
        self
    }
    pub fn bordered(mut self) -> Elem {
        if let Elem::PopUp { bordered, .. } = &mut self {
            *bordered = true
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
impl Default for Action {
    fn default() -> Self {
        Action::None
    }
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
            let font = NSFont::systemFontOfSize_weight(12.0, unsafe { NSFontWeightMedium });
            let ink = if face.held { NSColor::blackColor() } else { NSColor::labelColor() };
            let s = styled(face.title, &font, &ink);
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
            let font = NSFont::monospacedDigitSystemFontOfSize_weight(10.0, unsafe { NSFontWeightRegular });
            let s = styled(&self.ivars().borrow(), &font, &NSColor::secondaryLabelColor());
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
                let font = NSFont::systemFontOfSize_weight(10.0, unsafe { NSFontWeightSemibold });
                styled(m.title, &font, &NSColor::labelColor()).drawAtPoint(NSPoint::new(0.0, 0.0));
            }
            // SAFETY: a constant exported by AppKit.
            let mono = NSFont::monospacedSystemFontOfSize_weight(10.0, unsafe { NSFontWeightRegular });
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
                styled(&m.label(i), &mono, &ink).drawAtPoint(NSPoint::new(4.0, y + 1.0));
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
        let old = self.ivars().data.replace(Some(m.clone()));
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
        let mut meters = self.ivars().meters.borrow_mut();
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
            let lit_width = snap(((db + 60.0) / 60.0).clamp(0.0, 1.0) * (w - 94.0));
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

define_class!(
    /// A pop-up button in the style of a grouped form: its title, then a pair of chevrons in a circle.
    // SAFETY: drawing is the only thing overridden.
    #[unsafe(super(NSPopUpButton, NSButton, NSControl, NSView, NSResponder, NSObject))]
    #[thread_kind = MainThreadOnly]
    #[name = "BRIRPopUpButton"]
    pub struct PopUpButton;

    impl PopUpButton {
        #[unsafe(method(wantsUpdateLayer))]
        fn wants_update_layer(&self) -> bool {
            false
        }
        #[unsafe(method(drawRect:))]
        fn draw(&self, _: NSRect) {
            let b = self.bounds();
            let enabled = self.isEnabled();
            let ink = if enabled { NSColor::labelColor() } else { NSColor::tertiaryLabelColor() };
            let title = self.titleOfSelectedItem().unwrap_or_default();
            let s = styled(&title.to_string(), &Font::Body.get(), &ink);
            let size = s.size();
            let y = (b.size.height - size.height) / 2.0;
            let right = b.size.width - POPUP_RIGHT;
            let x = (right - size.width).max(12.0);
            draw_truncated(&s, x, y, right - x);
            let circle = rect(b.size.width - 23.0, (b.size.height - 20.0) / 2.0, 20.0, 20.0);
            tint(if enabled { 0.074 } else { 0.045 }).setFill();
            NSBezierPath::bezierPathWithOvalInRect(circle).fill();
            let ink = if enabled { tint(1.0) } else { ink };
            if let Some(image) = symbol("chevron.up.chevron.down", 10.0, &ink) {
                let s = image.size();
                let (x, y) = (circle.origin.x + (20.0 - s.width) / 2.0, circle.origin.y + (20.0 - s.height) / 2.0);
                image.drawInRect(rect(x, y, s.width, s.height));
            }
        }
    }
);
const POPUP_RIGHT: f64 = 35.0;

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
    let weight = unsafe { if size > 20.0 { NSFontWeightLight } else { NSFontWeightSemibold } };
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

pub fn styled(s: &str, font: &NSFont, color: &NSColor) -> Retained<NSAttributedString> {
    // SAFETY: the attributes have the types AppKit documents for them.
    unsafe {
        let keys = [NSFontAttributeName, NSForegroundColorAttributeName];
        let attrs = NSDictionary::from_slices::<NSString>(&keys, &[font as &AnyObject, color as &AnyObject]);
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

fn upcast<T: ClassType + Message>(v: Retained<T>) -> Retained<NSView>
where
    T: AsRef<NSView>,
{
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
                    b.setFont(Some(&NSFont::systemFontOfSize(11.0)));
                }
                control(&b);
                upcast(b)
            }
            Elem::Disclosure { title, .. } => {
                let b = NSButton::new(mtm);
                b.setBordered(false);
                b.setTitle(&ns(title));
                b.setFont(Some(&Font::Body.get()));
                b.setImagePosition(NSCellImagePosition::ImageLeading);
                b.setAlignment(NSTextAlignment::Left);
                b.setContentTintColor(Some(&NSColor::labelColor()));
                control(&b);
                upcast(b)
            }
            Elem::Switch { .. } => {
                let s = NSSwitch::new(mtm);
                s.setControlSize(NSControlSize::Mini);
                control(&s);
                upcast(s)
            }
            Elem::PopUp { bordered: true, .. } => {
                let p = NSPopUpButton::new(mtm);
                p.setAutoenablesItems(false);
                control(&p);
                upcast(p)
            }
            Elem::PopUp { .. } => {
                // SAFETY: NSPopUpButton's initialiser.
                let p: Retained<PopUpButton> = unsafe {
                    let this: Allocated<PopUpButton> = PopUpButton::alloc(mtm);
                    msg_send![this, initWithFrame: rect(0.0, 0.0, 100.0, 24.0), pullsDown: false]
                };
                p.setBordered(false);
                p.setAutoenablesItems(false);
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
                    f.setFont(Some(&t.font.get()));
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
                v.setImage(symbol(name, if *name == "waveform.path.ecg" { 28.0 } else { 9.0 }, &ink.get()).as_deref());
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
            Elem::Switch { label, on, enabled, action } => {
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
                    self.view.setNeedsDisplay(true);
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
                    let one = t.font.get();
                    let line = (one.ascender() - one.descender() + one.leading()).ceil();
                    s.height = s.height.min(t.max_lines as f64 * line);
                }
                NSSize::new((s.width - 2.0 * LABEL_INSET).ceil().min(width), s.height.ceil())
            }
            Elem::Symbol { .. } => self.cast::<NSImageView>().image().map_or(NSSize::ZERO, |i| i.size()),
            Elem::Dot(_) => NSSize::new(9.0, 9.0),
            Elem::Button { .. } | Elem::Stepper { .. } | Elem::PopUp { bordered: true, .. } => self.view.fittingSize(),
            Elem::Disclosure { .. } => NSSize::new(width, 24.0),
            Elem::Switch { .. } => NSSize::new(36.0, 16.0),
            Elem::PopUp { options, selected, .. } => {
                let title = options.iter().find(|o| o.1 == *selected).map_or("", |o| &o.0);
                let w = styled(title, &Font::Body.get(), &NSColor::labelColor()).size().width.ceil();
                NSSize::new((w + 12.0 + POPUP_RIGHT).min(width), 17.5)
            }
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
            Elem::PopUp { bordered: false, .. } => rect(o.x, o.y + (s.height - 24.0) / 2.0, s.width, 24.0),
            _ => rect(o.x, o.y, s.width, s.height),
        };
        let r = if matches!(self.elem, Elem::Button { .. } | Elem::Stepper { .. } | Elem::PopUp { bordered: true, .. }) {
            self.view.frameForAlignmentRect(r)
        } else {
            r
        };
        let r = rect(snap(r.origin.x), snap(r.origin.y), snap(r.size.width), snap(r.size.height));
        if self.view.frame() != r {
            let resized = self.view.frame().size != r.size;
            self.view.setFrame(r);
            if resized && matches!(self.elem, Elem::Meters(_) | Elem::PopUp { .. }) {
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
