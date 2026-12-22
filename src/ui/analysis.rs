//! The analysis of the loaded BRIR, which fills most of the main window: figures, then a choice of charts.

use super::kit::{draw_truncated, mtm, ns, rect, tint, Action, Target};
use super::plot::*;
use crate::analysis::{ramp, IrAnalysis, SPEC_RANGE};
use crate::brir::SpeakerPair;
use crate::main_queue::on_main;
use crate::spectrum::{self, Analyzer, TAP};
use crate::state::{act, every, AppState};
use objc2::rc::Retained;
use objc2::runtime::AnyObject;
use objc2::{define_class, msg_send, AnyThread, DefinedClass, MainThreadOnly, Message};
use objc2_app_kit::*;
use objc2_core_graphics::*;
use objc2_foundation::*;
use objc2_quartz_core::{CAShapeLayer, CATransaction};
use std::cell::{Cell, RefCell};
use std::collections::HashSet;
use std::rc::Rc;
use std::sync::Arc;

#[derive(Clone, Copy, PartialEq)]
enum Tab {
    Response,
    Decay,
    Spectrogram,
    Impulse,
}
const TABS: [(Tab, &str, f64); 4] = [
    (Tab::Response, "Frequency response", 130.0),
    (Tab::Decay, "Reverb decay", 130.0),
    (Tab::Spectrogram, "Spectrogram", 130.0),
    (Tab::Impulse, "Impulse", 130.0),
];
const MODES: [(&str, f64); 2] = [("4 paths", 82.0), ("Ear sum", 82.0)];
const SMOOTHING: [(f64, &str); 5] = [
    (1.0 / 48.0, "1/48 oct"),
    (1.0 / 24.0, "1/24 oct"),
    (1.0 / 12.0, "1/12 oct"),
    (1.0 / 6.0, "1/6 oct"),
    (1.0 / 3.0, "1/3 oct"),
];
const WINDOWS: [(f64, &str, f64); 4] =
    [(3.0, "3 ms", 56.0), (10.0, "10 ms", 60.0), (30.0, "30 ms", 62.0), (100.0, "100 ms", 68.0)];

const F_MIN: f64 = 20.0;
const F_MAX: f64 = 20000.0;
const CURVE_POINTS: usize = 720;
const PATHS: [usize; 4] = [0, 3, 1, 2];
const EARS: [usize; 2] = [4, 5];
/// Row 1: left ear (L→L, R→L); row 2: right ear (L→R, R→R).
const CELLS: [usize; 4] = [0, 2, 1, 3];

const PAD: f64 = 16.0;
const TILE: f64 = 75.0; // height of the figures at the top
const TABS_Y: f64 = PAD + TILE + 14.0;
const TOP: f64 = TABS_Y + 24.0 + 12.0; // where the tab's content starts
/// The narrowest the charts and their controls fit in.
pub const MIN_WIDTH: f64 = 830.0;

/// What the user has chosen here; kept while the app runs, even with the window closed.
#[derive(Clone)]
pub struct Choices {
    tab: Tab,
    ears: bool,
    smoothing: usize,
    include_preamp: bool,
    hidden: HashSet<usize>,
    window: usize,
    /// Show the spectrum of what is playing behind the frequency response.
    spectrum: bool,
}
impl Choices {
    pub fn new() -> Self {
        Choices { tab: Tab::Response, ears: false, smoothing: 1, include_preamp: false, hidden: HashSet::new(), window: 1, spectrum: true }
    }
}

/// Everything the window shows.
struct Scene {
    choices: Choices,
    info: String,
    analysis: Option<Arc<IrAnalysis>>,
    analysis_id: usize,
    analyzing: bool,
    /// Audio is being convolved, so there is something for the live spectrum to show.
    running: bool,
    preamp_db: f64,
    pairs: Vec<SpeakerPair>,
    pair: SpeakerPair,
    /// Smoothed curves of the six series, and the (analysis, smoothing) they're for.
    curves: Vec<Vec<f64>>,
    curves_for: (usize, usize),
    /// Spectrogram pictures of the four paths, made when first shown.
    pictures: Vec<objc2_core_foundation::CFRetained<CGImage>>,
    hover: Option<NSPoint>,
    size: NSSize,
}

impl Scene {
    fn series(&self) -> &'static [usize] {
        if self.choices.ears && self.choices.tab == Tab::Response {
            &EARS
        } else {
            &PATHS
        }
    }
    fn visible(&self) -> Vec<usize> {
        self.series().iter().copied().filter(|s| !self.choices.hidden.contains(s)).collect()
    }

    // MARK: Layout

    fn width(&self) -> f64 {
        self.size.width - 2.0 * PAD
    }
    fn bottom(&self) -> f64 {
        self.size.height - PAD
    }
    /// The card of the tab's main chart.
    fn card(&self) -> NSRect {
        let (top, bottom) = match self.choices.tab {
            Tab::Decay => (TOP + 25.0, self.bottom() - 225.0),
            _ => (TOP + 34.0, self.bottom() - 24.0),
        };
        rect(PAD, top, self.width(), (bottom - top).max(60.0))
    }
    fn band_card(&self) -> NSRect {
        rect(PAD, self.bottom() - 190.0, self.width(), 190.0)
    }
    /// The plot inside a card, which leaves room for axis labels.
    fn inside(card: NSRect, right: f64, bottom: f64) -> NSRect {
        let NSRect { origin: o, size: s } = card;
        rect(o.x + 8.0 + 52.0, o.y + 10.0 + 8.0, s.width - 16.0 - 52.0 - right, s.height - 20.0 - 8.0 - bottom)
    }
    fn cell(&self, i: usize) -> NSRect {
        let w = (self.width() - 54.0 - 14.0 - 10.0) / 2.0;
        let h = (self.bottom() - 22.0 - TOP - 10.0) / 2.0;
        let (col, row) = ((i % 2) as f64, (i / 2) as f64);
        rect(PAD + col * (w + 10.0), TOP + row * (h + 10.0), w, h)
    }
    fn cell_plot(&self, a: &IrAnalysis, i: usize) -> Plot {
        let NSRect { origin: o, size: s } = self.cell(i);
        let top = o.y + 8.0 + 14.0 + 4.0;
        let r = rect(o.x + 8.0 + 44.0, top + 2.0, s.width - 16.0 - 48.0, o.y + s.height - 8.0 - top - 20.0);
        Plot::new(r, (0.0, duration_ms(a)), (a.spec_f_min.ln(), a.spec_f_max.ln()), false)
    }

    fn response_plot(&self) -> Plot {
        // y-range from visible data, padded and snapped to 5 dB
        let off = self.offset();
        let (mut lo, mut hi) = (f64::INFINITY, f64::NEG_INFINITY);
        for v in self.visible().iter().flat_map(|s| &self.curves[*s]) {
            lo = lo.min(v + off);
            hi = hi.max(v + off);
        }
        if !lo.is_finite() || !hi.is_finite() {
            (lo, hi) = (-20.0, 10.0);
        }
        lo = lo.max(hi - 60.0);
        let mut y = (((lo - 3.0) / 5.0).floor() * 5.0, ((hi + 3.0) / 5.0).ceil() * 5.0);
        if y.1 - y.0 < 30.0 {
            y.0 = (((y.0 + y.1) / 2.0 - 15.0) / 5.0).floor() * 5.0;
            y.1 = y.0 + 30.0;
        }
        Plot::new(Self::inside(self.card(), 64.0, 26.0), (F_MIN, F_MAX), y, true)
    }
    fn offset(&self) -> f64 {
        if self.choices.include_preamp {
            self.preamp_db
        } else {
            0.0
        }
    }
    fn decay_plot(&self, a: &IrAnalysis) -> Plot {
        Plot::new(Self::inside(self.card(), 64.0, 26.0), (0.0, duration_ms(a)), (-90.0, 0.0), false)
    }
    fn band_plot(&self, a: &IrAnalysis) -> Plot {
        let longest = a.band_rt60.iter().flatten().copied().reduce(f64::max).unwrap_or(0.5);
        let max = (longest * 1.2).max(0.1) * 1000.0;
        let r = Self::inside(self.band_card(), 20.0, 40.0);
        Plot::new(r, (0.0, a.band_rt60.len() as f64), (0.0, max), false)
    }
    fn impulse_plot(&self, a: &IrAnalysis) -> (Plot, usize, f64) {
        let ms = WINDOWS[self.choices.window].0;
        let count = a.impulse.first().map_or(0, Vec::len).min((ms / 1000.0 * a.sample_rate) as usize);
        let visible = self.visible();
        let samples = visible.iter().flat_map(|s| &a.impulse[*s][..count]);
        let peak = samples.fold(1e-9, |m: f64, v| m.max(v.abs()));
        let t_max = (count as f64 / a.sample_rate * 1000.0).max(1e-3);
        let y = peak * 1.08;
        (Plot::new(Self::inside(self.card(), 64.0, 26.0), (0.0, t_max), (-y, y), false), count, peak)
    }

    // MARK: Drawing

    fn draw(&mut self, dirty: NSRect) {
        fill(&hex(SURFACE), dirty, 0.0);
        // SAFETY: a constant exported by AppKit.
        let medium = unsafe { NSFontWeightMedium };
        let Some(a) = self.analysis.clone() else {
            let s = if self.analyzing {
                "Analyzing impulse response…"
            } else {
                "Drop a BRIR here, or choose one above, to see its analysis."
            };
            return draw(&label(s, 13.0, TEXT2), self.size.width / 2.0, self.size.height / 2.0, Anchor::Center);
        };
        let tile_width = (self.width() - 50.0) / 6.0;
        for (i, [title, value, unit, note]) in tiles(&a).iter().enumerate() {
            let x = PAD + i as f64 * (tile_width + 10.0);
            let room = tile_width - 20.0;
            fill(&hex(SURFACE2), rect(x, PAD, tile_width, TILE), 10.0);
            draw_truncated(&weighted(title, 11.0, medium, TEXT2), x + 10.0, PAD + 8.0, room);
            let value = super::kit::styled(value, rounded_digits(22.0).as_deref(), &hex(TEXT));
            draw(&value, x + 10.0, PAD + 24.0, Anchor::TopLeading);
            let unit_x = x + 10.0 + value.size().width.ceil() + 3.0;
            draw(&label(unit, 11.0, TEXT2), unit_x, PAD + 32.5, Anchor::TopLeading);
            draw_truncated(&label(note, 10.0, MUTED), x + 10.0, PAD + 54.0, room);
        }
        let card = |r| fill(&hex_alpha(SURFACE2, 0.55), r, 12.0);
        let heading = |s: &str, y| draw(&weighted(s, 12.0, medium, TEXT2), PAD, y, Anchor::TopLeading);
        let footnote = |s: &str| draw(&label(s, 11.0, MUTED), PAD, self.bottom() - 14.0, Anchor::TopLeading);
        match self.choices.tab {
            Tab::Response => {
                card(self.card());
                footnote(if self.choices.ears {
                    "What each ear receives when both speakers play the same (mono) signal: |L→ear + R→ear|. This is the \
                     net tonal colouration of centred content."
                } else {
                    "Magnitude response of each speaker-to-ear path, i.e. the EQ the BRIR applies on that path. 0 dB = \
                     unity. Solid = same-side ear, dashed = opposite ear."
                });
                self.update_curves(&a);
                self.draw_response_grid()
            }
            Tab::Decay => {
                heading("Energy decay (Schroeder integral) over the 1 ms peak envelope", TOP);
                card(self.card());
                self.draw_decay(&a);
                heading(
                    "Reverberation time by octave band (all four paths, summed energy)",
                    self.bottom() - 215.0,
                );
                card(self.band_card());
                self.draw_bands(&a)
            }
            Tab::Spectrogram => {
                (0..4).for_each(|i| card(self.cell(i)));
                footnote(&format!(
                    "Time–frequency energy of each path (1024-sample Hann window, {:.1} ms hop). Brightness is relative \
                     to the loudest point across all four paths.",
                    a.spec_hop as f64 / a.sample_rate * 1000.0
                ));
                self.draw_spectrograms(&a)
            }
            Tab::Impulse => {
                draw(&label("Window", 12.0, TEXT), PAD, TOP + 12.0, Anchor::Leading);
                card(self.card());
                footnote(
                    "Raw waveform of each path from t = 0: direct sound, the interaural delay and level difference, then \
                     the first reflections.",
                );
                self.draw_impulse(&a)
            }
        }
    }

    fn update_curves(&mut self, a: &IrAnalysis) {
        let key = (self.analysis_id, self.choices.smoothing);
        if self.curves_for != key || self.curves.is_empty() {
            let width = SMOOTHING[self.choices.smoothing].0;
            self.curves = (0..6).map(|s| a.curve(s, width, F_MIN, F_MAX, CURVE_POINTS)).collect();
            self.curves_for = key;
        }
    }

    fn draw_response_grid(&self) {
        let p = self.response_plot();
        p.draw_log_frequency_axis();
        p.draw_y_grid(if p.y_range.1 - p.y_range.0 > 45.0 { 10.0 } else { 5.0 }, " dB", Some(0.0));
    }

    /// The response curves, which are drawn by a view of their own so that the live spectrum can lie beneath them.
    fn draw_response_lines(&mut self) {
        let Some(a) = self.analysis.clone().filter(|_| self.choices.tab == Tab::Response) else { return };
        self.update_curves(&a);
        let p = self.response_plot();
        let off = self.offset();
        let mut ends = vec![];
        clipped(rect(p.x0 - 2.0, p.y0 - 2.0, p.x1 - p.x0 + 4.0, p.y1 - p.y0 + 4.0), || {
            for &s in self.visible().iter().rev() {
                let c = &self.curves[s];
                let step = (p.x1 - p.x0) / (c.len() - 1) as f64; // the points are evenly spaced on the log axis
                let line = Line::new(c.iter().enumerate().map(|(i, v)| (p.x0 + i as f64 * step, p.y(v + off))));
                line.stroke_series(s, if dashed(s) { 1.6 } else { 2.0 });
                ends.push((s, p.y(c[c.len() - 1] + off)));
            }
        });
        p.draw_end_labels(ends);
    }

    fn draw_time_grid(p: &Plot, step: f64, lines: bool, format: impl Fn(f64) -> String) {
        let mut t = 0.0;
        while t <= p.x_range.1 + 1e-6 {
            if lines {
                p.vertical(p.x(t)).stroke(&grid(), 1.0);
            }
            draw(&label(&format(t), 10.0, MUTED), p.x(t), p.y1 + 12.0, Anchor::Center);
            t += step;
        }
    }

    fn draw_decay(&self, a: &IrAnalysis) {
        let p = self.decay_plot(a);
        p.draw_y_grid(10.0, " dB", Some(-60.0));
        Self::draw_time_grid(&p, if p.x_range.1 > 400.0 { 100.0 } else { 50.0 }, true, |t| format!("{t:.0} ms"));
        let visible = self.visible();
        let line = |times: &[f64], v: &[f64]| {
            Line::new(times.iter().zip(v).map(|(t, v)| (p.x(t * 1000.0), p.y(v.max(-95.0)))))
        };
        let mut ends = vec![];
        clipped(p.rect(), || {
            // Envelopes (recessive)
            for &s in &visible {
                line(&a.env_times, &a.env_db[s]).stroke(&hex_alpha(series_color(s), 0.22), 1.0);
            }
            for &s in visible.iter().rev() {
                line(&a.edc_times, &a.edc_db[s]).stroke_series(s, 2.0);
                let mid = a.edc_db[s][a.edc_db[s].len() * 3 / 5];
                ends.push((s, p.y(mid.max(-90.0))));
            }
        });
        draw(&label("−60 dB", 10.0, TEXT2), p.x1 - 4.0, p.y(-60.0) - 8.0, Anchor::Trailing);
        p.draw_end_labels(ends);
    }

    fn hovered_band(&self, a: &IrAnalysis) -> Option<usize> {
        let p = self.band_plot(a);
        let h = self.hover.filter(|h| (p.x0..p.x1).contains(&h.x) && (p.y0 - 30.0..p.y1 + 30.0).contains(&h.y))?;
        Some((p.x_value(h.x) as usize).min(a.band_rt60.len() - 1))
    }

    fn draw_bands(&self, a: &IrAnalysis) {
        let p = self.band_plot(a);
        let max = p.y_range.1;
        p.draw_y_grid(if max > 800.0 { 200.0 } else if max > 300.0 { 100.0 } else { 50.0 }, " ms", None);
        let slot = (p.x1 - p.x0) / a.band_rt60.len() as f64;
        let width = (slot * 0.6).min(46.0);
        let hovered = self.hovered_band(a);
        for (i, v) in a.band_rt60.iter().enumerate() {
            let x = p.x0 + slot * (i as f64 + 0.5);
            draw(&label(&kilo(a.band_centers[i]), 10.0, MUTED), x, p.y1 + 11.0, Anchor::Center);
            let text = v.map_or("—".into(), |v| format!("{:.0}", v * 1000.0));
            draw(&digits(&text, 10.0, TEXT2), x, p.y1 + 25.0, Anchor::Center);
            let Some(v) = v else { continue };
            let top = p.y(v * 1000.0);
            let alpha = if hovered.is_none_or(|h| h == i) { 1.0 } else { 0.45 };
            // Rounded at the top only: the lower corners are drawn below the axis and cut off.
            clipped(rect(x - width / 2.0, top, width, p.y1 - top), || {
                fill(&hex_alpha(RIGHT_SPEAKER, alpha), rect(x - width / 2.0, top, width, p.y1 - top + 8.0), 4.0)
            });
        }
    }

    fn draw_spectrograms(&mut self, a: &IrAnalysis) {
        if self.pictures.is_empty() {
            self.pictures = (0..4).filter_map(|s| picture(a, s)).collect();
        }
        for (i, &s) in CELLS.iter().enumerate() {
            let cell = self.cell(i).origin;
            let (x, y) = (cell.x + 8.0, cell.y + 8.0 + 7.0);
            segment((x + 1.0, y), (x + 19.0, y)).stroke_series(s, 2.0);
            // SAFETY: a constant exported by AppKit.
            let medium = unsafe { NSFontWeightMedium };
            draw(&weighted(series_name(s), 11.5, medium, TEXT2), x + 26.0, y, Anchor::Leading);
            let p = self.cell_plot(a, i);
            if let Some(image) = self.pictures.get(s) {
                let image = NSImage::initWithCGImage_size(NSImage::alloc(), image, NSSize::ZERO);
                // SAFETY: no drawing hints are passed.
                unsafe {
                    image.drawInRect_fromRect_operation_fraction_respectFlipped_hints(
                        p.rect(),
                        NSRect::ZERO,
                        NSCompositingOperation::SourceOver,
                        1.0,
                        true,
                        None,
                    )
                };
            }
            for f in [50.0, 100.0, 200.0, 500.0, 1000.0, 2000.0, 5000.0, 10000.0] {
                if f < a.spec_f_max {
                    let y = p.y(f64::ln(f));
                    p.horizontal(y).stroke(&white(0.07), 1.0);
                    draw(&label(&kilo(f), 9.5, MUTED), p.x0 - 5.0, y, Anchor::Trailing);
                }
            }
            let step = if p.x_range.1 > 400.0 { 200.0 } else { 100.0 };
            let mut t = 0.0;
            while t <= p.x_range.1 + 1e-6 {
                let anchor = if t == 0.0 { Anchor::Leading } else { Anchor::Center };
                draw(&label(&format!("{t:.0} ms"), 9.5, MUTED), p.x(t), p.y1 + 9.0, anchor);
                t += step;
            }
        }
        // Colour bar
        let (x, top) = (PAD + self.width() - 54.0 + 4.0, TOP + 26.0);
        let height = self.bottom() - 22.0 - TOP - 60.0;
        let steps = 64;
        for i in 0..steps {
            let [r, g, b] = ramp(1.0 - i as f64 / (steps - 1) as f64).map(u32::from);
            let y = top + height * i as f64 / steps as f64;
            fill(&hex(r << 16 | g << 8 | b), rect(x, y, 12.0, height / steps as f64 + 0.5), 0.0);
        }
        for db in (0..=SPEC_RANGE as i32).step_by(24) {
            let y = top + height * db as f64 / SPEC_RANGE as f64;
            draw(&label(&(-db).to_string(), 9.5, MUTED), x + 12.0 + 5.0, y, Anchor::Leading);
        }
        draw(&label("dB", 10.0, TEXT2), x, TOP + 12.0, Anchor::Leading);
    }

    fn draw_impulse(&self, a: &IrAnalysis) {
        let (p, count, peak) = self.impulse_plot(a);
        for fraction in [-1.0, -0.5, 0.0, 0.5, 1.0] {
            let v = fraction * peak;
            let color = if fraction == 0.0 { grid_strong() } else { grid() };
            p.horizontal(p.y(v)).stroke(&color, 1.0);
            draw(&label(&format!("{v:.2}"), 10.0, MUTED), p.x0 - 6.0, p.y(v), Anchor::Trailing);
        }
        let t_max = p.x_range.1;
        let step = [0.5, 1.0, 2.0, 5.0, 10.0, 20.0].into_iter().find(|s| t_max / s <= 10.0).unwrap_or(20.0);
        let decimals = if step < 1.0 { 1 } else { 0 };
        Self::draw_time_grid(&p, step, false, |t| format!("{t:.decimals$} ms"));
        let columns = ((p.x1 - p.x0) as usize).max(1);
        let visible = self.visible();
        clipped(p.rect(), || {
            for &s in visible.iter().rev() {
                let h = &a.impulse[s][..count];
                let line = if count <= columns * 2 {
                    Line::new(h.iter().enumerate().map(|(i, v)| (p.x(i as f64 / a.sample_rate * 1000.0), p.y(*v))))
                } else {
                    // Lowest and highest sample of each pixel column
                    Line::new((0..columns).flat_map(|c| {
                        let from = c * count / columns;
                        let to = ((c + 1) * count / columns).max(from + 1).min(count);
                        let (lo, hi) = h[from..to].iter().fold((h[from], h[from]), |(l, u), v| (l.min(*v), u.max(*v)));
                        let x = p.x0 + c as f64;
                        [(x, p.y(lo)), (x, p.y(hi))]
                    }))
                };
                line.stroke_series(s, if dashed(s) { 1.4 } else { 1.8 });
            }
        });
        p.draw_end_labels(visible.iter().rev().map(|&s| (s, p.y(0.0) + s as f64 * 0.01)).collect());
    }

    /// Crosshair, markers and tooltip at the pointer, drawn on a layer of their own over the charts.
    fn draw_hover(&self) {
        let (Some(h), Some(a)) = (self.hover, &self.analysis) else { return };
        let line = tint(0.3);
        let within = |card: NSRect| {
            let NSRect { origin: o, size: s } = card;
            rect(o.x + 8.0, o.y + 10.0, s.width - 16.0, s.height - 20.0)
        };
        let visible = self.visible();
        match self.choices.tab {
            Tab::Response if !self.curves.is_empty() => {
                let p = self.response_plot();
                if !p.contains(h) {
                    return;
                }
                let f = p.x_value(h.x);
                let n = self.curves[0].len();
                let i = ((f / F_MIN).ln() / (F_MAX / F_MIN).ln() * (n - 1) as f64).round() as usize;
                p.vertical(h.x).stroke(&line, 1.0);
                let rows: Vec<_> = visible
                    .iter()
                    .map(|&s| {
                        let v = self.curves[s][i.min(n - 1)] + self.offset();
                        dot(SURFACE, h.x, p.y(v), 4.5);
                        dot(series_color(s), h.x, p.y(v), 3.5);
                        (Some(s), format!("{}  {v:+6.2} dB", series_name(s)))
                    })
                    .collect();
                draw_tooltip(h, within(self.card()), &format_hz(f), &rows);
            }
            Tab::Decay => {
                let p = self.decay_plot(a);
                if p.contains(h) {
                    let ms = p.x_value(h.x);
                    p.vertical(h.x).stroke(&line, 1.0);
                    let last = a.edc_times.len() - 1;
                    let end = a.edc_times.last().copied().unwrap_or(1.0);
                    let i = ((ms / 1000.0 / end * last as f64) as usize).min(last);
                    let rows: Vec<_> = visible
                        .iter()
                        .map(|&s| {
                            let v = a.edc_db[s][i];
                            dot(series_color(s), h.x, p.y(v.max(-95.0)), 3.5);
                            (Some(s), format!("{}  {v:6.1} dB", series_name(s)))
                        })
                        .collect();
                    draw_tooltip(h, within(self.card()), &format!("{ms:.1} ms"), &rows);
                }
                if let Some(i) = self.hovered_band(a) {
                    let title = format!("{} octave", format_hz(a.band_centers[i]));
                    let row = a.band_rt60[i].map_or("Decay too short to measure".into(), |v| {
                        format!("RT60  {:.0} ms  ({})", v * 1000.0, a.band_method[i])
                    });
                    draw_tooltip(h, within(self.band_card()), &title, &[(None, row)]);
                }
            }
            Tab::Spectrogram => {
                for (i, &s) in CELLS.iter().enumerate() {
                    let p = self.cell_plot(a, i);
                    if !p.contains(h) {
                        continue;
                    }
                    let (lo, hi) = p.y_range;
                    let f = (lo + (p.y1 - h.y) / (p.y1 - p.y0) * (hi - lo)).exp();
                    let index = |t: f64, n: usize| ((t * n as f64) as usize).min(n - 1);
                    let col = index((h.x - p.x0) / (p.x1 - p.x0), a.spec_frames);
                    let row = index((h.y - p.y0) / (p.y1 - p.y0), a.spec_rows);
                    let db = a.spec_db[s][row * a.spec_frames + col].max(-SPEC_RANGE);
                    p.vertical(h.x).stroke(&white(0.3), 1.0);
                    p.horizontal(h.y).stroke(&white(0.3), 1.0);
                    let NSRect { origin: o, size } = self.cell(i);
                    let bounds = rect(o.x + 8.0, o.y + 26.0, size.width - 16.0, size.height - 34.0);
                    let title = format!("{} · {:.1} ms", format_hz(f), p.x_value(h.x));
                    draw_tooltip(h, bounds, &title, &[(None, format!("{db:.1} dB re max"))]);
                }
            }
            Tab::Impulse => {
                let (p, count, _) = self.impulse_plot(a);
                if !p.contains(h) || count == 0 {
                    return;
                }
                let i = ((p.x_value(h.x) / 1000.0 * a.sample_rate).round() as usize).min(count - 1);
                p.vertical(h.x).stroke(&line, 1.0);
                let rows: Vec<_> = visible
                    .iter()
                    .map(|&s| {
                        let v = a.impulse[s][i];
                        let db = 20.0 * v.abs().max(1e-9).log10();
                        (Some(s), format!("{}  {v:+.4} ({db:.1} dBFS)", series_name(s)))
                    })
                    .collect();
                let title = format!("{:.3} ms · sample {i}", i as f64 / a.sample_rate * 1000.0);
                draw_tooltip(h, within(self.card()), &title, &rows);
            }
            _ => {}
        }
    }
}

fn duration_ms(a: &IrAnalysis) -> f64 {
    a.length as f64 / a.sample_rate * 1000.0
}

/// Title, value, unit and note of each figure.
fn tiles(a: &IrAnalysis) -> [[String; 4]; 6] {
    let ms = |v: Option<f64>| v.map_or("—".into(), |v| format!("{:.0}", v * 1000.0));
    let tile = |title: &str, value, unit: &str, note: &str| [title.into(), value, unit.into(), note.into()];
    [
        tile("RT60 (mid)", ms(a.rt60_mid), "ms", "500 Hz–1 kHz, T20"),
        tile("Early decay", ms(a.edt), "ms", "EDT, broadband"),
        tile("Direct / reverb", format!("{:+.1}", a.drr), "dB", "DRR, same-side ear"),
        tile("Clarity", format!("{:+.1}", a.c50), "dB", "C50"),
        tile("Interaural level", format!("{:.1}", a.ild_direct), "dB", "ILD, direct sound"),
        tile("Interaural time", format!("{:.0}", a.itd_micros), "µs", "ITD, < 1.5 kHz"),
    ]
}

fn picture(a: &IrAnalysis, path: usize) -> Option<objc2_core_foundation::CFRetained<CGImage>> {
    let pixels = objc2_core_foundation::CFData::from_bytes(&a.spectrogram_pixels(path));
    let provider = CGDataProvider::with_cf_data(Some(&pixels))?;
    // SAFETY: a constant exported by CoreGraphics.
    let space = CGColorSpace::with_name(Some(unsafe { kCGColorSpaceSRGB }))?;
    // SAFETY: the provider holds exactly `spec_rows` rows of `spec_frames` four-byte pixels.
    unsafe {
        CGImage::new(
            a.spec_frames,
            a.spec_rows,
            8,
            32,
            a.spec_frames * 4,
            Some(&space),
            CGBitmapInfo(CGImageAlphaInfo::NoneSkipLast.0),
            Some(&provider),
            std::ptr::null(),
            true,
            CGColorRenderingIntent::RenderingIntentDefault,
        )
    }
}

// MARK: Views

type Shared = Rc<RefCell<Scene>>;

define_class!(
    /// Draws everything but the controls, or (as the overlay) what follows the pointer.
    // SAFETY: NSView has no special subclassing requirements.
    #[unsafe(super(NSView, NSResponder, NSObject))]
    #[thread_kind = MainThreadOnly]
    #[name = "BRIRAnalysisView"]
    #[ivars = (Shared, Layer)]
    struct AnalysisView;

    impl AnalysisView {
        #[unsafe(method(isFlipped))]
        fn is_flipped(&self) -> bool {
            true
        }
        #[unsafe(method(drawRect:))]
        fn draw_rect(&self, dirty: NSRect) {
            let (scene, layer) = self.ivars();
            // AppKit decides when views are drawn. Should it be while the scene is in use, draw a moment later.
            let Ok(mut scene) = scene.try_borrow_mut() else { return redraw_soon() };
            scene.size = self.bounds().size;
            match layer {
                Layer::Chart => scene.draw(dirty),
                Layer::Lines => scene.draw_response_lines(),
                Layer::Hover => scene.draw_hover(),
            }
        }
        #[unsafe(method(setFrameSize:))]
        fn set_frame_size(&self, size: NSSize) {
            // SAFETY: the overridden method.
            let _: () = unsafe { msg_send![super(self), setFrameSize: size] };
            if self.ivars().1 == Layer::Chart {
                super::changed();
                self.setNeedsDisplay(true);
            }
        }
        #[unsafe(method(mouseMoved:))]
        fn mouse_moved(&self, e: &NSEvent) {
            self.hover(Some(self.convertPoint_fromView(e.locationInWindow(), None)))
        }
        #[unsafe(method(mouseEntered:))]
        fn mouse_entered(&self, e: &NSEvent) {
            self.hover(Some(self.convertPoint_fromView(e.locationInWindow(), None)))
        }
        #[unsafe(method(mouseExited:))]
        fn mouse_exited(&self, _: &NSEvent) {
            self.hover(None)
        }
        #[unsafe(method_id(hitTest:))]
        fn hit_test(&self, p: NSPoint) -> Option<Retained<NSView>> {
            if self.ivars().1 == Layer::Chart {
                // SAFETY: the overridden method.
                unsafe { msg_send![super(self), hitTest: p] }
            } else {
                None
            }
        }
        #[unsafe(method(isAccessibilityElement))]
        fn is_accessibility_element(&self) -> bool {
            self.ivars().1 == Layer::Chart
        }
        #[unsafe(method_id(accessibilityRole))]
        fn accessibility_role(&self) -> Retained<NSString> {
            // SAFETY: a constant exported by AppKit.
            unsafe { NSAccessibilityGroupRole }.retain()
        }
        #[unsafe(method_id(accessibilityLabel))]
        fn accessibility_label(&self) -> Retained<NSString> {
            let mut s = String::from("BRIR analysis");
            if let Ok(scene) = self.ivars().0.try_borrow() {
                s += &format!(". {}", scene.info);
                for [title, value, unit, note] in scene.analysis.iter().flat_map(|a| tiles(a)) {
                    s += &format!(". {title}: {value} {unit}, {note}");
                }
            }
            ns(&s)
        }
    }
);
fn redraw_soon() {
    on_main(|| {
        super::with_main(|m| m.dashboard.analysis.refresh());
    })
}

/// The analysis is drawn in three views, one on top of the other, with the live spectrum between the first two.
#[derive(Clone, Copy, PartialEq)]
enum Layer {
    /// Everything but what the other two draw; the only one the pointer and VoiceOver meet.
    Chart,
    /// The frequency-response curves.
    Lines,
    /// What follows the pointer.
    Hover,
}

impl AnalysisView {
    fn new(scene: &Shared, layer: Layer) -> Retained<Self> {
        let this = Self::alloc(mtm()).set_ivars((scene.clone(), layer));
        // SAFETY: NSView's initialiser.
        unsafe { msg_send![super(this), init] }
    }
    fn hover(&self, p: Option<NSPoint>) {
        let scene = &self.ivars().0;
        let bands = |s: &Scene| s.analysis.clone().filter(|_| s.choices.tab == Tab::Decay).and_then(|a| s.hovered_band(&a));
        let (before, after, card) = {
            let Ok(mut s) = scene.try_borrow_mut() else { return };
            let before = bands(&s);
            s.hover = p;
            (before, bands(&s), s.band_card())
        };
        if before != after {
            self.setNeedsDisplayInRect(card);
        }
        let over = p.is_some();
        super::with_main(|m| m.dashboard.analysis.hover_changed(over));
    }
}

define_class!(
    /// Shows the live spectrum over the frequency response. Its layer is a shape, which is given a new outline many
    /// times a second: nothing is redrawn for that, least of all the chart underneath.
    // SAFETY: NSView has no special subclassing requirements.
    #[unsafe(super(NSView, NSResponder, NSObject))]
    #[thread_kind = MainThreadOnly]
    #[name = "BRIRSpectrumView"]
    struct SpectrumView;

    impl SpectrumView {
        /// The pointer reads the chart through it.
        #[unsafe(method_id(hitTest:))]
        fn hit_test(&self, _: NSPoint) -> Option<Retained<NSView>> {
            None
        }
    }
);
/// How often the live spectrum is brought up to date.
const SPECTRUM_RATE: f64 = 30.0;
fn spectrum_tick() {
    super::with_main(|m| m.dashboard.analysis.show_spectrum());
}

define_class!(
    /// A series in the legend: click to show or hide it.
    // SAFETY: NSView has no special subclassing requirements.
    #[unsafe(super(NSView, NSResponder, NSObject))]
    #[thread_kind = MainThreadOnly]
    #[name = "BRIRLegendItem"]
    #[ivars = (Cell<usize>, Cell<bool>)]
    struct LegendItem;

    impl LegendItem {
        #[unsafe(method(isFlipped))]
        fn is_flipped(&self) -> bool {
            true
        }
        #[unsafe(method(drawRect:))]
        fn draw_rect(&self, _: NSRect) {
            let s = self.ivars().0.get();
            segment((1.0, 7.0), (23.0, 7.0)).stroke_series(s, 2.0);
            draw(&label(legend_name(s), 11.5, TEXT2), 30.0, 7.0, Anchor::Leading);
        }
        #[unsafe(method(mouseUp:))]
        fn mouse_up(&self, e: &NSEvent) {
            if self.mouse_inRect(self.convertPoint_fromView(e.locationInWindow(), None), self.bounds()) {
                self.toggle()
            }
        }
        #[unsafe(method(mouseDown:))]
        fn mouse_down(&self, _: &NSEvent) {}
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
            ns(series_name(self.ivars().0.get()))
        }
        #[unsafe(method(accessibilityPerformPress))]
        fn accessibility_perform_press(&self) -> bool {
            self.toggle();
            true
        }
    }
);
impl LegendItem {
    fn toggle(&self) {
        let s = self.ivars().0.get();
        choose(move |c| {
            if !c.hidden.remove(&s) {
                c.hidden.insert(s);
            }
        })
    }
}

/// A series as the legend names it; the full name is its tooltip.
fn legend_name(s: usize) -> &'static str {
    crate::analysis::SHORT_NAMES.get(s).copied().unwrap_or_else(|| series_name(s))
}

/// Change what's shown.
fn choose(f: impl FnOnce(&mut Choices)) {
    super::with_main(|m| {
        let pane = &mut m.dashboard.analysis;
        if let Ok(mut scene) = pane.scene.try_borrow_mut() {
            f(&mut scene.choices)
        }
        pane.refresh();
    });
}

struct Segments {
    control: Retained<NSSegmentedControl>,
    _target: Retained<Target>,
    width: f64,
}
impl Segments {
    fn new(parent: &NSView, name: &str, items: &[(&str, f64)], action: fn(&str)) -> Segments {
        let control = NSSegmentedControl::new(mtm());
        control.setSegmentCount(items.len() as isize);
        for (i, (label, width)) in items.iter().enumerate() {
            control.setLabel_forSegment(&ns(label), i as isize);
            control.setWidth_forSegment(*width, i as isize);
        }
        control.setAccessibilityLabel(Some(&ns(name)));
        let target = Target::new();
        target.set(Action::Pick(action));
        target.set_values((0..items.len()).map(|i| i.to_string()).collect());
        target.attach(&control);
        parent.addSubview(&control);
        Segments { control, _target: target, width: items.iter().map(|i| i.1).sum() }
    }
    fn show(&self, selected: usize, visible: bool, x: f64, y: f64) {
        self.control.setSelectedSegment(selected as isize);
        self.control.setHidden(!visible);
        self.control.setFrame(self.control.frameForAlignmentRect(rect(x, y, self.width, 24.0)));
    }
}

struct Menu {
    control: Retained<NSPopUpButton>,
    target: Retained<Target>,
}
impl Menu {
    fn new(parent: &NSView, name: &str, action: fn(&str)) -> Menu {
        let control = NSPopUpButton::new(mtm());
        control.setAccessibilityLabel(Some(&ns(name)));
        let target = Target::new();
        target.set(Action::Pick(action));
        target.attach(&control);
        parent.addSubview(&control);
        Menu { control, target }
    }
    fn set(&self, titles: &[&str]) {
        super::kit::fill_menu(&self.control, &titles.iter().map(|t| (t.to_string(), String::new())).collect());
        self.target.set_values((0..titles.len()).map(|i| i.to_string()).collect());
    }
    fn show(&self, selected: usize, visible: bool, x: f64, y: f64, width: f64) {
        self.control.selectItemAtIndex(selected as isize);
        self.control.setHidden(!visible);
        self.control.setFrame(self.control.frameForAlignmentRect(rect(x, y, width, 24.0)));
    }
}

impl Drop for AnalysisPane {
    fn drop(&mut self) {
        self.set_spectrum_shown(false)
    }
}

pub struct AnalysisPane {
    scene: Shared,
    root: Retained<AnalysisView>,
    lines: Retained<AnalysisView>,
    overlay: Retained<AnalysisView>,
    tabs: Segments,
    modes: Segments,
    windows: Segments,
    smoothing: Menu,
    pair: Menu,
    pairs_shown: Vec<SpeakerPair>,
    preamp: Retained<NSButton>,
    _preamp_target: Retained<Target>,
    live: Retained<NSButton>,
    _live_target: Retained<Target>,
    spectrum: Retained<SpectrumView>,
    /// The spectrum's fill, and the line along its top.
    shape: Retained<CAShapeLayer>,
    outline: Retained<CAShapeLayer>,
    analyzer: Analyzer,
    levels: Vec<f64>,
    /// Runs while the live spectrum is in view.
    timer: Option<Retained<NSTimer>>,
    legend: Vec<Retained<LegendItem>>,
    spinner: Retained<NSProgressIndicator>,
}

impl AnalysisPane {
    pub fn new(parent: &NSView, choices: Choices) -> AnalysisPane {
        let scene = Rc::new(RefCell::new(Scene {
            choices,
            info: String::new(),
            analysis: None,
            analysis_id: 0,
            analyzing: false,
            running: false,
            preamp_db: 0.0,
            pairs: vec![],
            pair: SpeakerPair::ALL[0],
            curves: vec![],
            curves_for: (0, 0),
            pictures: vec![],
            hover: None,
            size: NSSize::new(MIN_WIDTH, 560.0),
        }));
        let root = AnalysisView::new(&scene, Layer::Chart);
        let lines = AnalysisView::new(&scene, Layer::Lines);
        let overlay = AnalysisView::new(&scene, Layer::Hover);
        parent.addSubview(&root);
        let tabs = Segments::new(&root, "Chart", &TABS.map(|t| (t.1, t.2)), |v| {
            choose(|c| c.tab = TABS[v.parse::<usize>().unwrap_or(0)].0)
        });
        let modes = Segments::new(&root, "Curves", &MODES, |v| choose(|c| c.ears = v == "1"));
        let windows = Segments::new(&root, "Window", &WINDOWS.map(|w| (w.1, w.2)), |v| {
            choose(|c| c.window = v.parse().unwrap_or(1))
        });
        let smoothing = Menu::new(&root, "Smoothing", |v| choose(|c| c.smoothing = v.parse().unwrap_or(1)));
        smoothing.set(&SMOOTHING.map(|s| s.1));
        smoothing.control.setToolTip(Some(&ns("Smoothing of the curves, as a fraction of an octave")));
        modes.control.setToolTip(Some(&ns(
            "4 paths: each speaker to each ear. Ear sum: what each ear receives when both speakers play the same signal.",
        )));
        let pair = Menu::new(&root, "Speaker pair", |v| {
            let i: usize = v.parse().unwrap_or(0);
            act(move |s| {
                if let Some(p) = s.available_pairs.get(i).copied() {
                    s.set_analysis_pair(p)
                }
            })
        });
        // SAFETY: the target is set just below.
        let preamp = unsafe { NSButton::checkboxWithTitle_target_action(&ns(""), None, None, mtm()) };
        preamp.setTitle(&ns("Include preamp"));
        let preamp_target = Target::new();
        preamp_target.set(Action::Flag(|on| choose(|c| c.include_preamp = on)));
        preamp_target.attach(&preamp);
        root.addSubview(&preamp);
        // SAFETY: the target is set just below.
        let live = unsafe { NSButton::checkboxWithTitle_target_action(&ns("Live spectrum"), None, None, mtm()) };
        live.setToolTip(Some(&ns(
            "Shade the spectrum of what is playing right now behind the curves: the output at twelfth-octave resolution, \
             from −90 dBFS at the bottom of the chart to 0 dBFS at the top.",
        )));
        let live_target = Target::new();
        live_target.set(Action::Flag(|on| choose(|c| c.spectrum = on)));
        live_target.attach(&live);
        root.addSubview(&live);
        let shape = CAShapeLayer::new();
        let outline = CAShapeLayer::new();
        outline.setLineWidth(1.0);
        outline.setFillColor(None);
        shape.addSublayer(&outline);
        // SAFETY: NSView's initialiser.
        let spectrum: Retained<SpectrumView> = unsafe { msg_send![SpectrumView::alloc(mtm()), init] };
        spectrum.setLayer(Some(&shape));
        spectrum.setWantsLayer(true);
        spectrum.setHidden(true);
        root.addSubview(&spectrum);
        root.addSubview(&lines);
        let legend = (0..4)
            .map(|_| {
                let this = LegendItem::alloc(mtm()).set_ivars((Cell::new(0), Cell::new(false)));
                // SAFETY: NSView's initialiser.
                let item: Retained<LegendItem> = unsafe { msg_send![super(this), init] };

                root.addSubview(&item);
                item
            })
            .collect();
        let spinner = NSProgressIndicator::new(mtm());
        spinner.setStyle(NSProgressIndicatorStyle::Spinning);
        spinner.setControlSize(NSControlSize::Small);
        spinner.setDisplayedWhenStopped(false);
        root.addSubview(&spinner);
        overlay.setHidden(true);
        root.addSubview(&overlay);
        // SAFETY: the view handles the mouse events asked for, and outlives its own tracking area.
        unsafe {
            let options = NSTrackingAreaOptions::MouseMoved
                | NSTrackingAreaOptions::MouseEnteredAndExited
                | NSTrackingAreaOptions::ActiveAlways
                | NSTrackingAreaOptions::InVisibleRect;
            let owner: &AnyObject = &root;
            root.addTrackingArea(&NSTrackingArea::initWithRect_options_owner_userInfo(
                NSTrackingArea::alloc(),
                NSRect::ZERO,
                options,
                Some(owner),
                None,
            ));
        }
        AnalysisPane {
            scene,
            root,
            lines,
            overlay,
            tabs,
            modes,
            windows,
            smoothing,
            pair,
            pairs_shown: vec![],
            preamp,
            _preamp_target: preamp_target,
            live,
            _live_target: live_target,
            spectrum,
            shape,
            outline,
            analyzer: Analyzer::new(),
            levels: vec![],
            timer: None,
            legend,
            spinner,
        }
    }

    /// Where it is in the view it was made in.
    pub fn set_frame(&self, frame: NSRect) {
        if self.root.frame() != frame {
            self.root.setFrame(frame)
        }
    }

    /// What was chosen, for the next time the window opens.
    pub fn choices(&self) -> Choices {
        self.scene.try_borrow().map_or_else(|_| Choices::new(), |s| s.choices.clone())
    }

    pub fn update(&mut self, s: &AppState) {
        {
            // In use only if AppKit let this run while the charts are being drawn. Try again after that.
            let Ok(mut scene) = self.scene.try_borrow_mut() else { return super::changed() };
            let size = self.root.bounds().size;
            let preamp_shown = scene.choices.tab == Tab::Response;
            let same = scene.info == s.ir_info
                && scene.analysis.is_some() == s.analysis.is_some()
                && scene.analysis_id == s.analysis_id
                && scene.analyzing == s.analyzing
                && scene.running == s.running
                && (scene.preamp_db == s.preamp_db || !preamp_shown)
                && scene.pairs == s.available_pairs
                && scene.pair == s.analysis_pair
                && scene.size == size;
            if same {
                return;
            }
            scene.info.clone_from(&s.ir_info);
            if !scene.analysis.as_ref().zip(s.analysis.as_ref()).is_some_and(|(a, b)| Arc::ptr_eq(a, b)) {
                scene.pictures.clear();
                scene.curves.clear();
            }
            scene.analysis.clone_from(&s.analysis);
            scene.analysis_id = s.analysis_id;
            scene.analyzing = s.analyzing;
            scene.running = s.running;
            scene.preamp_db = s.preamp_db;
            scene.pairs.clone_from(&s.available_pairs);
            scene.pair = s.analysis_pair;
            scene.size = size;
        }
        self.refresh();
    }

    /// Put the controls in place and redraw.
    fn refresh(&mut self) {
        let Ok(scene) = self.scene.try_borrow() else { return redraw_soon() };
        let c = &scene.choices;
        let ready = scene.analysis.is_some();
        let on = |t: Tab| ready && c.tab == t;
        let right = scene.size.width - PAD;
        let tab = TABS.iter().position(|t| t.0 == c.tab).unwrap_or(0);
        self.tabs.show(tab, ready, PAD, TABS_Y);
        if self.pairs_shown != scene.pairs {
            self.pairs_shown.clone_from(&scene.pairs);
            self.pair.set(&scene.pairs.iter().map(|p| p.label()).collect::<Vec<_>>());
        }
        let pair = scene.pairs.iter().position(|p| *p == scene.pair).unwrap_or(0);
        self.pair.show(pair, ready && scene.pairs.len() > 1, right - 140.0, TABS_Y, 140.0);

        self.modes.show(c.ears as usize, on(Tab::Response), PAD, TOP);
        self.smoothing.show(c.smoothing, on(Tab::Response), PAD + 174.0, TOP, 97.0);
        self.preamp.setHidden(!on(Tab::Response));
        let help = format!("Shift the curves by the preamp's current gain ({:.1} dB)", scene.preamp_db);
        self.preamp.setToolTip(Some(&ns(&help)));
        self.preamp.setState(c.include_preamp as isize);
        let size = self.preamp.fittingSize();
        let preamp = rect(PAD + 283.0, TOP + 12.0 - size.height / 2.0, size.width, size.height);
        self.preamp.setFrame(self.preamp.frameForAlignmentRect(preamp));
        self.windows.show(c.window, on(Tab::Impulse), 72.0, TOP);
        self.live.setHidden(!on(Tab::Response));
        self.live.setState(c.spectrum as isize);
        let size = self.live.fittingSize();
        let live = rect(PAD + 520.0 + 14.0, TABS_Y + 12.0 - size.height / 2.0, size.width, size.height);
        self.live.setFrame(self.live.frameForAlignmentRect(live));
        let spectrum_shown = on(Tab::Response) && c.spectrum && scene.running;
        self.spectrum.setFrame(Scene::inside(scene.card(), 64.0, 26.0));

        let series = if ready && c.tab != Tab::Spectrogram { scene.series() } else { &[] };
        let y = if c.tab == Tab::Decay { TOP + 0.5 } else { TOP + 5.0 };
        let mut x = right;
        for (i, item) in self.legend.iter().enumerate().rev() {
            item.setHidden(i >= series.len());
            let Some(&s) = series.get(i) else { continue };
            let width = 30.0 + label(legend_name(s), 11.5, TEXT2).size().width.ceil();
            item.setToolTip(Some(&ns(&format!("{}: click to show or hide", series_name(s)))));
            x -= width;
            item.setFrame(rect(x, y, width, 14.0));
            x -= 14.0;
            if item.ivars().0.replace(s) != s || !item.ivars().1.replace(true) {
                item.setNeedsDisplay(true);
            }
            item.setAlphaValue(if c.hidden.contains(&s) { 0.35 } else { 1.0 });
        }

        let waiting = !ready && scene.analyzing;
        let text = label("Analyzing impulse response…", 13.0, TEXT2).size().width;
        let (cx, cy) = (scene.size.width / 2.0 - text / 2.0 - 24.0, scene.size.height / 2.0 - 8.0);
        self.spinner.setFrame(rect(cx, cy, 16.0, 16.0));
        // SAFETY: the sender may be nil.
        unsafe {
            if waiting {
                self.spinner.startAnimation(None)
            } else {
                self.spinner.stopAnimation(None)
            }
        }
        self.overlay.setFrame(self.root.bounds());
        self.lines.setFrame(self.root.bounds());
        self.lines.setHidden(!on(Tab::Response));
        self.lines.setNeedsDisplay(true);
        self.root.setNeedsDisplay(true);
        self.overlay.setNeedsDisplay(true);
        drop(scene);
        self.set_spectrum_shown(spectrum_shown);
    }

    /// Start or stop following the audio. While nothing is shown, the audio thread records nothing.
    fn set_spectrum_shown(&mut self, shown: bool) {
        if shown == self.timer.is_some() {
            return;
        }
        TAP.set_enabled(shown);
        self.spectrum.setHidden(!shown);
        match self.timer.take() {
            Some(timer) => {
                timer.invalidate();
                self.shape.setPath(None);
                self.outline.setPath(None);
            }
            None => self.timer = Some(every(1.0 / SPECTRUM_RATE, 0.004, spectrum_tick)),
        }
    }

    /// Outline the spectrum of the audio as it is now.
    fn show_spectrum(&mut self) {
        let visible = |w: Retained<NSWindow>| w.occlusionState().contains(NSWindowOcclusionState::Visible);
        if !self.root.window().is_some_and(visible) || !self.analyzer.bands(F_MIN, F_MAX, &mut self.levels) {
            return;
        }
        let NSSize { width, height } = self.spectrum.bounds().size;
        let count = self.levels.len();
        // (`clamp` below panics on a negative or missing height.)
        if count < 2 || height.is_nan() || height <= 0.0 {
            return;
        }
        // One point at the middle of each band, joined by a smooth curve (a Catmull-Rom spline). The layer's origin
        // is at the bottom left.
        let x = |i: usize| (i as f64 + 0.5) / count as f64 * width;
        let y = |i: usize| (1.0 - self.levels[i.min(count - 1)] / spectrum::FLOOR_DB).clamp(0.0, 1.0) * height;
        let none = std::ptr::null();
        let path = CGMutablePath::new();
        // The fill is closed along the bottom; the outline is the curve alone.
        let outline = CGMutablePath::new();
        // SAFETY: no transform is passed.
        unsafe {
            CGMutablePath::move_to_point(Some(&path), none, 0.0, 0.0);
            CGMutablePath::add_line_to_point(Some(&path), none, 0.0, y(0));
            CGMutablePath::add_line_to_point(Some(&path), none, x(0), y(0));
            CGMutablePath::move_to_point(Some(&outline), none, 0.0, y(0));
            CGMutablePath::add_line_to_point(Some(&outline), none, x(0), y(0));
            let step = width / count as f64;
            for i in 0..count - 1 {
                let before = y(i.saturating_sub(1));
                let (from, to, after) = (y(i), y(i + 1), y(i + 2));
                let c1 = (from + (to - before) / 6.0).clamp(0.0, height);
                let c2 = (to - (after - from) / 6.0).clamp(0.0, height);
                for p in [&path, &outline] {
                    CGMutablePath::add_curve_to_point(
                        Some(p),
                        none,
                        x(i) + step / 3.0,
                        c1,
                        x(i + 1) - step / 3.0,
                        c2,
                        x(i + 1),
                        to,
                    );
                }
            }
            CGMutablePath::add_line_to_point(Some(&outline), none, width, y(count));
            CGMutablePath::add_line_to_point(Some(&path), none, width, y(count));
            CGMutablePath::add_line_to_point(Some(&path), none, width, 0.0);
        }
        CGMutablePath::close_subpath(Some(&path));
        let ink = hex(TEXT);
        CATransaction::begin();
        CATransaction::setDisableActions(true);
        self.shape.setFillColor(Some(&ink.colorWithAlphaComponent(0.13).CGColor()));
        self.outline.setStrokeColor(Some(&ink.colorWithAlphaComponent(0.3).CGColor()));
        self.shape.setPath(Some(&path));
        self.outline.setPath(Some(&outline));
        CATransaction::commit();
    }

    pub fn hover_changed(&self, over: bool) {
        self.overlay.setHidden(!over);
        self.overlay.setNeedsDisplay(true);
    }
}
