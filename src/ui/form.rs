//! A scrolling form of titled cards, laid out like macOS's grouped forms.

use super::kit::*;
use objc2::rc::Retained;
use objc2::runtime::ProtocolObject;
use objc2::{define_class, msg_send, DefinedClass, MainThreadOnly};
use objc2_app_kit::*;
use objc2_foundation::*;
use std::cell::Cell;
use std::path::Path;

/// One line of a column.
#[derive(Clone, PartialEq)]
pub enum Line {
    One(Elem),
    /// A wrapping label with a control at the right edge.
    Split(Elem, Elem),
    /// A wrapping label with a field taking the rest of the width.
    Entry(Elem, Elem),
}

/// Elements side by side, centred vertically: leading ones, columns sharing the remaining width, trailing ones.
#[derive(Clone, PartialEq)]
pub struct Row {
    key: String,
    lead: Vec<Elem>,
    pub columns: Vec<Vec<Line>>,
    trail: Vec<Elem>,
    /// Space around everything, between elements, between trailing elements, and between columns.
    pad: f64,
    gap: f64,
    trail_gap: f64,
    column_gap: f64,
    /// Width of the first column, if it isn't flexible.
    fixed: Option<f64>,
    /// Empty space the columns leave at their right.
    margin: f64,
    /// Files can be dropped here.
    drop: bool,
    joined: bool,
    steppers: bool,
}
impl Row {
    pub fn new(key: impl Into<String>, column: Vec<Line>) -> Row {
        Row {
            key: key.into(),
            lead: vec![],
            columns: vec![column],
            trail: vec![],
            pad: 0.0,
            gap: 8.0,
            trail_gap: 8.0,
            column_gap: 16.0,
            fixed: None,
            joined: false,
            steppers: false,
            margin: 0.0,
            drop: false,
        }
    }
    pub fn lead(mut self, e: Vec<Elem>) -> Row {
        self.lead = e;
        self
    }
    pub fn trail(mut self, e: Vec<Elem>) -> Row {
        self.trail = e;
        self
    }
    pub fn trail_gap(mut self, g: f64) -> Row {
        self.trail_gap = g;
        self
    }
    pub fn fixed(mut self, w: f64) -> Row {
        self.fixed = Some(w);
        self
    }
    /// Put it directly below the row before, without a line between them.
    pub fn joined(mut self) -> Row {
        self.joined = true;
        self
    }
    /// A name, then labels with a stepper each, in columns; joined to the row before.
    pub fn steppers(mut self) -> Row {
        self.steppers = true;
        self.joined()
    }
    pub fn margin(mut self, w: f64) -> Row {
        self.margin = w;
        self
    }
    pub fn drop_area(mut self, pad: f64, gap: f64) -> Row {
        (self.pad, self.gap, self.trail_gap, self.drop) = (pad, gap, gap, true);
        self
    }
    fn elems(&self) -> impl Iterator<Item = &Elem> {
        let lines = self.columns.iter().flatten().flat_map(|l| match l {
            Line::One(a) => vec![a],
            Line::Split(a, b) | Line::Entry(a, b) => vec![a, b],
        });
        self.lead.iter().chain(lines).chain(&self.trail)
    }
}

#[derive(Clone, PartialEq)]
pub struct Section {
    pub title: &'static str,
    pub rows: Vec<Row>,
}

/// Least space between a label and its control.
const GAP: f64 = 20.0;

struct RowView {
    row: Row,
    widgets: Vec<Widget>,
    separator: Retained<NSBox>,
}
impl RowView {
    fn new(row: &Row, doc: &NSView) -> RowView {
        let separator = color_box(&tint(0.046), 0.0);
        doc.addSubview(&separator);
        RowView { row: row.clone(), widgets: row.elems().map(|e| Widget::new(e, doc)).collect(), separator }
    }
    fn update(&mut self, row: &Row, doc: &NSView) {
        let fits = self.widgets.len() == row.elems().count()
            && self.widgets.iter().zip(row.elems()).all(|(w, e)| w.fits(e));
        if fits {
            self.widgets.iter_mut().zip(row.elems()).for_each(|(w, e)| w.update(e));
        } else {
            self.widgets.iter().for_each(Widget::remove);
            self.widgets = row.elems().map(|e| Widget::new(e, doc)).collect();
        }
        self.row = row.clone();
    }
    fn remove(&self) {
        self.widgets.iter().for_each(Widget::remove);
        self.separator.removeFromSuperview();
    }

    /// Place everything with the row's top left at (x, y); returns the height without the separator.
    fn layout(&self, x: f64, y: f64, width: f64, next_joined: bool) -> f64 {
        let r = &self.row;
        let edge = 10.0 + r.pad;
        let (left, right) = (x + edge, x + width - edge);
        let inner = right - left;
        let top = y + if r.joined { 0.0 } else { edge };
        let below = if next_joined { 0.0 } else { edge };
        if r.steppers {
            let name = self.widgets[0].size(120.0);
            self.widgets[0].place(rect(left, top + 2.0, name.width, name.height));
            let column = (inner - 128.0 - 8.0) / 2.0;
            for (i, pair) in self.widgets[1..].chunks(2).enumerate() {
                let cx = left + 128.0 + i as f64 * (column + 8.0);
                let (label, stepper) = (pair[0].size(column), pair[1].size(column));
                pair[0].place(rect(cx, top, label.width, label.height));
                pair[1].place(rect(cx + column - stepper.width, top - 5.0, stepper.width, stepper.height));
            }
            return top - y + 80.0 / 3.0 + below;
        }
        let columns_at = r.lead.len();
        let trail_at = self.widgets.len() - r.trail.len();
        // First the sizes of what has its own, then the columns in what's left.
        let lead: Vec<NSSize> = self.widgets[..columns_at]
            .iter()
            .map(|w| w.size(inner))
            .collect();
        let mut trail: Vec<NSSize> = self.widgets[trail_at..].iter().map(|w| w.size(inner)).collect();
        let lead_width: f64 = lead.iter().map(|s| s.width + r.gap).sum();
        let trail_width: f64 =
            trail.iter().map(|s| s.width + r.trail_gap).sum::<f64>() + if trail.is_empty() { 0.0 } else { r.gap - r.trail_gap };
        let n = r.columns.len() as f64;
        let mut flexible = (inner - lead_width - trail_width - r.margin - r.column_gap * (n - 1.0)) / n;
        // When space is short, a wide button gives up some of its own.
        if let Some(wide) = trail.last_mut().filter(|s| s.width > flexible && r.drop) {
            let each = (wide.width + flexible) / 2.0;
            (wide.width, flexible) = (each, each);
        }
        let column_width = r.fixed.unwrap_or(flexible).max(40.0);

        // Measure the columns' lines: (height, sizes).
        let mut at = columns_at;
        let mut columns = vec![];
        for lines in &r.columns {
            let mut sizes = vec![];
            for l in lines {
                let w = &self.widgets[at..];
                sizes.push(match l {
                    Line::One(_) => (w[0].size(column_width), NSSize::ZERO),
                    Line::Split(..) => {
                        // The control gets its size unless that would leave next to nothing for the label.
                        let mut b = w[1].size(column_width);
                        b.width = b.width.min(column_width - GAP - w[0].size(1e4).width.min(column_width * 0.4));
                        (w[0].size(column_width - b.width - GAP), b)
                    }
                    Line::Entry(..) => {
                        let label = (column_width * 0.4133).max(210.0).round();
                        let mut a = w[0].size(label);
                        a.width = label;
                        (a, w[1].size(column_width - label - 8.0))
                    }
                });
                at += if matches!(l, Line::One(_)) { 1 } else { 2 };
            }
            let height: f64 =
                sizes.iter().map(|(a, b)| a.height.max(b.height)).sum::<f64>() + 2.0 * (sizes.len().max(1) - 1) as f64;
            columns.push((height, sizes));
        }
        let heights = lead.iter().chain(&trail).map(|s| s.height).chain(columns.iter().map(|c| c.0));
        let height = heights.fold(16.0, f64::max);
        let place = |w: &Widget, x: f64, s: NSSize| {
            w.place(rect(x, top + (height - s.height) / 2.0, s.width, s.height));
        };

        let mut cx = left;
        for (w, s) in self.widgets.iter().zip(&lead) {
            place(w, cx, *s);
            cx += s.width + r.gap;
        }
        let mut at = columns_at;
        for ((h, sizes), lines) in columns.iter().zip(&r.columns) {
            let mut ly = top + (height - h) / 2.0;
            for ((a, b), l) in sizes.iter().zip(lines) {
                let lh = a.height.max(b.height);
                // A short label lines up with the first line of a taller one beside it.
                let offset = |s: &NSSize| match l {
                    Line::One(_) => 0.0,
                    _ if a.height > b.height + 8.0 => 0.0,
                    _ => ((lh - s.height) / 2.0).floor(),
                };
                self.widgets[at].place(rect(cx, ly + offset(a), a.width, a.height));
                at += 1;
                if !matches!(l, Line::One(_)) {
                    let bx = cx + column_width - b.width;
                    self.widgets[at].place(rect(bx, ly + offset(b), b.width, b.height));
                    at += 1;
                }
                ly += lh + 2.0;
            }
            cx += column_width + r.column_gap;
        }
        let mut tx = right;
        for (w, s) in self.widgets[trail_at..].iter().zip(&trail).rev() {
            tx -= s.width;
            place(w, tx, *s);
            tx -= r.trail_gap;
        }
        top - y + height + below
    }
}

struct SectionView {
    title: Widget,
    card: Retained<NSBox>,
    rows: Vec<RowView>,
}

pub struct FormIvars {
    /// Where files can be dropped.
    drop: Cell<NSRect>,
    outline: Retained<DropOutline>,
    /// Called when the width changes.
    resized: fn(),
    dropped: fn(&Path),
}

define_class!(
    /// The form's document: cards and rows, placed by [`Form::layout`].
    // SAFETY: NSView has no special subclassing requirements.
    #[unsafe(super(NSView, NSResponder, NSObject))]
    #[thread_kind = MainThreadOnly]
    #[name = "BRIRForm"]
    #[ivars = FormIvars]
    pub struct FormView;

    impl FormView {
        #[unsafe(method(isFlipped))]
        fn is_flipped(&self) -> bool {
            true
        }
        #[unsafe(method(setFrameSize:))]
        fn set_frame_size(&self, size: NSSize) {
            let before = self.frame().size.width;
            // SAFETY: the overridden method.
            let _: () = unsafe { msg_send![super(self), setFrameSize: size] };
            if before != size.width {
                (self.ivars().resized)()
            }
        }
        /// Clicking beside the controls ends editing.
        #[unsafe(method(mouseDown:))]
        fn mouse_down(&self, _: &NSEvent) {
            if let Some(w) = self.window() {
                w.makeFirstResponder(None);
            }
        }
    }

    unsafe impl NSObjectProtocol for FormView {}
    unsafe impl NSDraggingDestination for FormView {
        #[unsafe(method(draggingEntered:))]
        fn entered(&self, i: &ProtocolObject<dyn NSDraggingInfo>) -> NSDragOperation {
            self.target(i)
        }
        #[unsafe(method(draggingUpdated:))]
        fn updated(&self, i: &ProtocolObject<dyn NSDraggingInfo>) -> NSDragOperation {
            self.target(i)
        }
        #[unsafe(method(draggingExited:))]
        fn exited(&self, _: Option<&ProtocolObject<dyn NSDraggingInfo>>) {
            self.ivars().outline.setHidden(true)
        }
        #[unsafe(method(performDragOperation:))]
        fn perform(&self, i: &ProtocolObject<dyn NSDraggingInfo>) -> bool {
            self.ivars().outline.setHidden(true);
            let url = NSURL::URLFromPasteboard(&i.draggingPasteboard()).filter(|u| u.isFileURL());
            let path = url.and_then(|u| u.path());
            if let Some(p) = &path {
                (self.ivars().dropped)(Path::new(&p.to_string()));
            }
            path.is_some()
        }
    }
);
impl FormView {
    fn target(&self, i: &ProtocolObject<dyn NSDraggingInfo>) -> NSDragOperation {
        let p = self.convertPoint_fromView(i.draggingLocation(), None);
        let inside = self.mouse_inRect(p, self.ivars().drop.get());
        self.ivars().outline.setHidden(!inside);
        if inside {
            NSDragOperation::Copy
        } else {
            NSDragOperation::None
        }
    }
}

define_class!(
    /// The dashed outline around where a file would be dropped.
    // SAFETY: NSView has no special subclassing requirements.
    #[unsafe(super(NSView, NSResponder, NSObject))]
    #[thread_kind = MainThreadOnly]
    #[name = "BRIRDropOutline"]
    pub struct DropOutline;

    impl DropOutline {
        #[unsafe(method(drawRect:))]
        fn draw(&self, _: NSRect) {
            let b = self.bounds();
            let r = rect(1.0, 1.0, b.size.width - 2.0, b.size.height - 2.0);
            let p = NSBezierPath::bezierPathWithRoundedRect_xRadius_yRadius(r, 7.0, 7.0);
            p.setLineWidth(2.0);
            // SAFETY: one dash length, and a count of one.
            unsafe { p.setLineDash_count_phase(&6.0, 1, 0.0) };
            NSColor::controlAccentColor().setStroke();
            p.stroke();
        }
        /// Never in the way of what it's drawn around.
        #[unsafe(method_id(hitTest:))]
        fn hit_test(&self, _: NSPoint) -> Option<Retained<NSView>> {
            None
        }
    }
);

pub struct Form {
    pub doc: Retained<FormView>,
    sections: Vec<SectionView>,
}

impl Form {
    pub fn new(resized: fn(), dropped: fn(&Path)) -> Form {
        let mtm = mtm();
        // SAFETY: NSView's initialisers.
        let (doc, outline) = unsafe {
            let outline: Retained<DropOutline> = msg_send![DropOutline::alloc(mtm), init];
            let ivars = FormIvars { drop: Cell::new(NSRect::ZERO), outline: outline.clone(), resized, dropped };
            let this = FormView::alloc(mtm).set_ivars(ivars);
            let doc: Retained<FormView> = msg_send![super(this), init];
            doc.registerForDraggedTypes(&NSArray::from_slice(&[NSPasteboardTypeFileURL]));
            (doc, outline)
        };
        outline.setHidden(true);
        doc.addSubview(&outline);
        Form { doc, sections: vec![] }
    }

    /// Show `sections`; the same sections are expected every time, though their rows may differ.
    pub fn update(&mut self, sections: &[Section]) {
        let doc: &NSView = &self.doc;
        if self.sections.is_empty() {
            self.sections = sections
                .iter()
                .map(|s| {
                    let card = color_box(&tint(0.031), 10.0);
                    doc.addSubview_positioned_relativeTo(&card, NSWindowOrderingMode::Below, None);
                    let title = Widget::new(&text(Font::Header, Ink::Primary, s.title), doc);
                    SectionView { title, card, rows: vec![] }
                })
                .collect();
        }
        for (view, s) in self.sections.iter_mut().zip(sections) {
            let mut old: Vec<RowView> = std::mem::take(&mut view.rows);
            for row in &s.rows {
                let found = old.iter().position(|v| v.row.key == row.key).map(|i| old.remove(i));
                view.rows.push(match found {
                    Some(mut v) => {
                        if v.row != *row {
                            v.update(row, doc);
                        } else {
                            // Controls may have changed by themselves when used.
                            v.widgets.iter_mut().zip(row.elems()).for_each(|(w, e)| w.update(e));
                        }
                        v
                    }
                    None => RowView::new(row, doc),
                });
            }
            old.iter().for_each(RowView::remove);
        }
        self.layout();
    }

    pub fn layout(&self) {
        let width = self.doc.frame().size.width;
        // Centred in the window: a scroll bar that is always shown takes its room from the margin.
        let window_width = self.doc.enclosingScrollView().map_or(width, |s| s.frame().size.width);
        set_scale(self.doc.window().map_or(1.0, |w| w.backingScaleFactor()));
        let card_width = (window_width - 40.0).min(704.0);
        let x = snap((window_width - card_width) / 2.0);
        let mut y = 20.0;
        for s in &self.sections {
            let t = s.title.size(card_width - 20.0);
            s.title.place(rect(x + 10.0, y, t.width, t.height));
            y += t.height + 10.0;
            let top = y;
            let n = s.rows.len();
            for (i, r) in s.rows.iter().enumerate() {
                let next_joined = s.rows.get(i + 1).is_some_and(|r| r.row.joined);
                let h = r.layout(x, y, card_width, next_joined);
                if r.row.drop {
                    let area = rect(x + 10.0, y + 10.0, card_width - 20.0, h - 20.0);
                    let iv = self.doc.ivars();
                    iv.drop.set(area);
                    iv.outline.setFrame(area);
                }
                y += h;
                let line = i + 1 < n && !next_joined;
                r.separator.setHidden(!line);
                if line {
                    set_frame(&r.separator, rect(x + 10.0, snap(y), card_width - 20.0, 1.0));
                    y += 1.0;
                }
            }
            set_frame(&s.card, rect(x, top, card_width, snap(y - top)));
            y += 30.0;
        }
        let size = NSSize::new(width, snap(y - 30.0 + 20.0));
        if self.doc.frame().size != size {
            self.doc.setFrameSize(size);
        }
    }
}

fn set_frame(v: &NSView, r: NSRect) {
    if v.frame() != r {
        v.setFrame(r)
    }
}

/// A vertically scrolling view of `doc`, filling `frame` and following its width.
pub fn scroll_view(doc: &NSView, frame: NSRect) -> Retained<NSScrollView> {
    let s = NSScrollView::initWithFrame(NSScrollView::alloc(mtm()), frame);
    s.setHasVerticalScroller(true);
    s.setDrawsBackground(false);
    s.setAutoresizingMask(NSAutoresizingMaskOptions::ViewWidthSizable | NSAutoresizingMaskOptions::ViewHeightSizable);
    doc.setFrame(rect(0.0, 0.0, s.contentSize().width, 100.0));
    doc.setAutoresizingMask(NSAutoresizingMaskOptions::ViewWidthSizable);
    s.setDocumentView(Some(doc));
    s
}
