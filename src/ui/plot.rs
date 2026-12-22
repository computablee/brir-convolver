//! Drawing helpers for the analysis charts: theme, axes, labels and tooltips.

use super::kit::{dynamic, rect, styled, system_font, tint, Face};
use crate::analysis::{EAR_NAMES, PATH_NAMES, SHORT_NAMES};
use objc2::rc::Retained;
use objc2_app_kit::*;
use objc2_foundation::*;

// The chart's colours as they are in dark appearance (`hex` has their light counterparts); series = speaker hue,
// ear = line style.
pub const SURFACE: u32 = 0x1a1a19;
pub const SURFACE2: u32 = 0x232322;
pub const TOOLTIP: u32 = 0x2b2b29;
pub const TEXT: u32 = 0xf0efec;
pub const TEXT2: u32 = 0xc3c2b7;
pub const MUTED: u32 = 0x8d8c85;
pub const LEFT_SPEAKER: u32 = 0xd95926; // orange
pub const RIGHT_SPEAKER: u32 = 0x3987e5; // blue

pub fn hex(c: u32) -> Retained<NSColor> {
    hex_alpha(c, 1.0)
}
/// A colour of the theme, which follows the appearance; any other colour is the same in both.
pub fn hex_alpha(c: u32, alpha: f64) -> Retained<NSColor> {
    let light = match c {
        SURFACE | TOOLTIP => 0xffffff,
        SURFACE2 => 0xeceae5,
        TEXT => 0x1c1c1a,
        TEXT2 => 0x45443f,
        MUTED => 0x6b6a64,
        LEFT_SPEAKER => 0xc2410c,
        RIGHT_SPEAKER => 0x1d6fd6,
        _ => return fixed(c, alpha),
    };
    dynamic(move |dark| fixed(if dark { c } else { light }, alpha))
}
fn fixed(c: u32, alpha: f64) -> Retained<NSColor> {
    let part = |shift: u32| ((c >> shift) & 0xff) as f64 / 255.0;
    NSColor::colorWithSRGBRed_green_blue_alpha(part(16), part(8), part(0), alpha)
}
pub fn white(alpha: f64) -> Retained<NSColor> {
    NSColor::colorWithSRGBRed_green_blue_alpha(1.0, 1.0, 1.0, alpha)
}
pub fn grid() -> Retained<NSColor> {
    tint(0.08)
}
pub fn grid_strong() -> Retained<NSColor> {
    tint(0.2)
}

/// Series 0..3 = LL, LR, RL, RR; 4/5 = left/right ear sums.
pub fn series_color(s: usize) -> u32 {
    if matches!(s, 0 | 1 | 4) {
        LEFT_SPEAKER
    } else {
        RIGHT_SPEAKER
    }
}
pub fn dashed(s: usize) -> bool {
    s == 1 || s == 2
}
pub fn series_name(s: usize) -> &'static str {
    PATH_NAMES.get(s).copied().unwrap_or_else(|| EAR_NAMES[s - 4])
}

/// A line through points, as it is stroked for a series.
pub struct Line(Retained<NSBezierPath>);
impl Line {
    /// Points that aren't numbers are left out: AppKit throws an exception over one, which ends the app.
    pub fn new(points: impl IntoIterator<Item = (f64, f64)>) -> Line {
        let p = NSBezierPath::new();
        let points = points.into_iter().filter(|(x, y)| x.is_finite() && y.is_finite());
        for (i, (x, y)) in points.enumerate() {
            let at = NSPoint::new(x, y);
            if i == 0 {
                p.moveToPoint(at)
            } else {
                p.lineToPoint(at)
            }
        }
        Line(p)
    }
    pub fn stroke(&self, color: &NSColor, width: f64) {
        color.setStroke();
        self.0.setLineWidth(width);
        self.0.stroke();
    }
    pub fn stroke_series(&self, s: usize, width: f64) {
        self.0.setLineCapStyle(NSLineCapStyle::Round);
        self.0.setLineJoinStyle(NSLineJoinStyle::Round);
        if dashed(s) {
            // SAFETY: two dash lengths, and a count of two.
            unsafe { self.0.setLineDash_count_phase([6.0, 4.0].as_ptr(), 2, 0.0) };
        }
        self.stroke(&hex(series_color(s)), width);
    }
}
pub fn segment(a: (f64, f64), b: (f64, f64)) -> Line {
    Line::new([a, b])
}

pub fn fill(color: &NSColor, r: NSRect, radius: f64) {
    let NSRect { origin: o, size: s } = r;
    if ![o.x, o.y, s.width, s.height].iter().all(|v| v.is_finite()) {
        return; // as for points in `Line::new`
    }
    color.setFill();
    NSBezierPath::bezierPathWithRoundedRect_xRadius_yRadius(r, radius, radius).fill();
}
pub fn dot(color: u32, x: f64, y: f64, radius: f64) {
    fill(&hex(color), rect(x - radius, y - radius, 2.0 * radius, 2.0 * radius), radius);
}
/// Draw with everything outside `r` cut off.
pub fn clipped(r: NSRect, draw: impl FnOnce()) {
    NSGraphicsContext::saveGraphicsState_class();
    NSBezierPath::clipRect(r);
    draw();
    NSGraphicsContext::restoreGraphicsState_class();
}

#[derive(Clone, Copy)]
pub enum Anchor {
    TopLeading,
    Leading,
    Center,
    Trailing,
}

/// Text for drawing: system font at a size, optionally with digits of equal width.
pub fn label(s: &str, size: f64, color: u32) -> Retained<NSAttributedString> {
    // SAFETY: a constant exported by AppKit.
    weighted(s, size, unsafe { NSFontWeightRegular }, color)
}
pub fn digits(s: &str, size: f64, color: u32) -> Retained<NSAttributedString> {
    // SAFETY: a constant exported by AppKit.
    let font = system_font(Face::Digits, size, unsafe { NSFontWeightRegular });
    styled(s, font.as_deref(), &hex(color))
}
pub fn weighted(s: &str, size: f64, weight: NSFontWeight, color: u32) -> Retained<NSAttributedString> {
    styled(s, system_font(Face::System, size, weight).as_deref(), &hex(color))
}
pub fn draw(s: &NSAttributedString, x: f64, y: f64, anchor: Anchor) {
    let NSSize { width, height } = s.size();
    let width = width.ceil();
    let (x, y) = match anchor {
        Anchor::TopLeading => (x, y),
        Anchor::Leading => (x, y - height / 2.0),
        Anchor::Center => (x - width / 2.0, y - height / 2.0),
        Anchor::Trailing => (x - width, y - height / 2.0),
    };
    s.drawAtPoint(NSPoint::new(x, y));
}
// MARK: Axes

pub struct Plot {
    pub x0: f64,
    pub y0: f64,
    pub x1: f64,
    pub y1: f64,
    pub x_range: (f64, f64),
    pub y_range: (f64, f64),
    pub log_x: bool,
}
impl Plot {
    pub fn new(r: NSRect, x_range: (f64, f64), y_range: (f64, f64), log_x: bool) -> Plot {
        let (x0, y0) = (r.origin.x, r.origin.y);
        Plot { x0, y0, x1: x0 + r.size.width, y1: y0 + r.size.height, x_range, y_range, log_x }
    }
    pub fn rect(&self) -> NSRect {
        rect(self.x0, self.y0, self.x1 - self.x0, self.y1 - self.y0)
    }
    pub fn x(&self, v: f64) -> f64 {
        let (a, b) = self.x_range;
        let t = if self.log_x { (v / a).ln() / (b / a).ln() } else { (v - a) / (b - a) };
        self.x0 + t * (self.x1 - self.x0)
    }
    pub fn y(&self, v: f64) -> f64 {
        let (a, b) = self.y_range;
        self.y1 - (v - a) / (b - a) * (self.y1 - self.y0)
    }
    pub fn x_value(&self, px: f64) -> f64 {
        let (a, b) = self.x_range;
        let t = (px - self.x0) / (self.x1 - self.x0);
        if self.log_x {
            a * (b / a).powf(t)
        } else {
            a + t * (b - a)
        }
    }
    pub fn contains(&self, p: NSPoint) -> bool {
        (self.x0..self.x1).contains(&p.x) && (self.y0..self.y1).contains(&p.y)
    }
    pub fn vertical(&self, x: f64) -> Line {
        segment((x, self.y0), (x, self.y1))
    }
    pub fn horizontal(&self, y: f64) -> Line {
        segment((self.x0, y), (self.x1, y))
    }

    pub fn draw_y_grid(&self, step: f64, unit: &str, strong_at: Option<f64>) {
        let mut v = (self.y_range.0 / step).ceil() * step;
        while v <= self.y_range.1 + 1e-9 {
            let color = if strong_at == Some(v) { grid_strong() } else { grid() };
            self.horizontal(self.y(v)).stroke(&color, 1.0);
            draw(&label(&format!("{}{unit}", v + 0.0), 10.0, MUTED), self.x0 - 6.0, self.y(v), Anchor::Trailing);
            v += step;
        }
    }

    pub fn draw_log_frequency_axis(&self) {
        let visible = |f: &f64| *f >= self.x_range.0 && *f <= self.x_range.1;
        let minors = [10.0, 100.0, 1000.0, 10000.0].into_iter().flat_map(|d| (2..=9).map(move |m| d * m as f64));
        for f in minors.filter(visible) {
            self.vertical(self.x(f)).stroke(&tint(0.045), 1.0);
        }
        let majors = [20.0, 50.0, 100.0, 200.0, 500.0, 1000.0, 2000.0, 5000.0, 10000.0, 20000.0];
        for f in majors.into_iter().filter(visible) {
            self.vertical(self.x(f)).stroke(&grid(), 1.0);
            draw(&label(&kilo(f), 10.0, MUTED), self.x(f), self.y1 + 12.0, Anchor::Center);
        }
    }

    /// Direct labels at the right edge of the plot with simple vertical collision avoidance.
    pub fn draw_end_labels(&self, mut items: Vec<(usize, f64)>) {
        items.sort_by(|a, b| a.1.total_cmp(&b.1));
        let mut last = f64::NEG_INFINITY;
        for (s, y) in items {
            let y = y.max(self.y0 + 6.0).min(self.y1 - 6.0).max(last + 14.0);
            last = y;
            segment((self.x1 + 6.0, y), (self.x1 + 14.0, y)).stroke_series(s, 2.0);
            let name = SHORT_NAMES.get(s).copied().unwrap_or(if s == 4 { "L ear" } else { "R ear" });
            draw(&label(name, 10.5, TEXT2), self.x1 + 18.0, y, Anchor::Leading);
        }
    }
}

/// "500", "2k".
pub fn kilo(f: f64) -> String {
    if f >= 1000.0 {
        format!("{}k", f / 1000.0)
    } else {
        f.to_string()
    }
}
pub fn format_hz(f: f64) -> String {
    match f {
        _ if f >= 10000.0 => format!("{:.1} kHz", f / 1000.0),
        _ if f >= 1000.0 => format!("{:.2} kHz", f / 1000.0),
        _ => format!("{f:.0} Hz"),
    }
}

/// Rounded tooltip with a heading and rows, each with its series' swatch; positioned to stay inside `bounds`.
pub fn draw_tooltip(at: NSPoint, bounds: NSRect, title: &str, rows: &[(Option<usize>, String)]) {
    // SAFETY: a constant exported by AppKit.
    let title = weighted(title, 11.0, unsafe { NSFontWeightSemibold }, TEXT);
    let texts: Vec<_> = rows.iter().map(|r| digits(&r.1, 11.0, TEXT2)).collect();
    let size = title.size();
    let widest = texts.iter().map(|t| t.size().width).fold(0.0, f64::max);
    let line = 17.0;
    let w = size.width.max(widest + 22.0) + 20.0;
    let h = 12.0 + size.height + 6.0 + rows.len() as f64 * line + 4.0;
    let (mut x, mut y) = (at.x + 14.0, at.y - h - 10.0);
    if x + w > bounds.origin.x + bounds.size.width {
        x = at.x - w - 14.0;
    }
    if y < bounds.origin.y {
        y = at.y + 14.0;
    }
    let b = rect(x, y, w, h);
    fill(&hex_alpha(TOOLTIP, 0.97), b, 8.0);
    tint(0.14).setStroke();
    NSBezierPath::bezierPathWithRoundedRect_xRadius_yRadius(b, 8.0, 8.0).stroke();
    draw(&title, x + 10.0, y + 8.0, Anchor::TopLeading);
    let mut ry = y + 8.0 + size.height + 6.0;
    for ((series, _), t) in rows.iter().zip(&texts) {
        if let Some(s) = series {
            let sy = ry + line / 2.0 - 1.0;
            segment((x + 10.0, sy), (x + 24.0, sy)).stroke_series(*s, 2.5);
        }
        draw(t, x + if series.is_some() { 32.0 } else { 10.0 }, ry, Anchor::TopLeading);
        ry += line;
    }
}

/// System font with rounded letterforms and digits of equal width.
pub fn rounded_digits(size: f64) -> Option<Retained<NSFont>> {
    // SAFETY: constants exported by AppKit.
    let (weight, rounded) = unsafe { (NSFontWeightMedium, NSFontDescriptorSystemDesignRounded) };
    let font = system_font(Face::Digits, size, weight)?;
    let round = font.fontDescriptor().fontDescriptorWithDesign(rounded);
    round.and_then(|d| NSFont::fontWithDescriptor_size(&d, size)).or(Some(font))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Without the checks, AppKit's exception ends the test run.
    #[test]
    fn numbers_that_cannot_be_drawn_are_left_out() {
        let bad = [f64::NAN, f64::INFINITY, f64::NEG_INFINITY];
        for v in bad {
            let line = Line::new([(v, 0.0), (0.0, 0.0), (1.0, v), (2.0, 2.0)]);
            assert_eq!(line.0.elementCount(), 2);
            fill(&white(1.0), rect(0.0, v, 10.0, 10.0), 4.0);
            fill(&white(1.0), rect(0.0, 0.0, v, 10.0), 4.0);
        }
        assert!(Line::new(bad.map(|v| (v, v))).0.isEmpty());
    }
}
