//! Head-tracking geometry: calibration, head rotation, and choosing among exported directions.

use crate::brir::Direction;
use std::f64::consts::PI;

/// Head orientation in ASH Toolset's convention, in degrees: `yaw` is the azimuth the face points to
/// (negative = turned left), `pitch` the elevation (positive = looking up).
#[derive(Clone, Copy, PartialEq, Debug, Default)]
pub struct HeadPose {
    pub yaw: f64,
    pub pitch: f64,
}

impl HeadPose {
    pub const FORWARD: HeadPose = HeadPose { yaw: 0.0, pitch: 0.0 };
}

/// A face exactly as Apple's Vision reports it: angles in degrees (Vision's own signs and offsets), and where the
/// middle of the face is in the picture, from its lower left corner. Both `x` and `y` are in widths of the picture, so
/// that a step in either is the same distance.
#[derive(Clone, Copy, PartialEq, Debug)]
pub struct RawPose {
    pub yaw: f64,
    pub pitch: f64,
    pub x: f64,
    pub y: f64,
}

/// Where "straight ahead" is: Vision's reading while the listener faced forward. Head angles are Vision's change
/// from it, with the signs turned into ASH's convention (Apple's headers: yaw is positive counterclockwise, which
/// is taken to mean turning left; pitch is positive nodding down). Either sign can be reversed in the UI in case
/// a camera reports the other way.
///
/// Vision sees how far a face is turned away from the camera, not from the room: a head that only moves to the side
/// reads as turned. A real turn does both, since the head turns about the neck and the face swings out to the side, so
/// without a correction every turn reads too large. macOS doesn't tell how wide a camera's view is, so the size of the
/// effect is measured, by having the listener move sideways without turning.
#[derive(Clone, PartialEq, Debug)]
pub struct HeadCalibration {
    /// Camera the calibration was made with ("" = the default camera).
    pub camera_id: String,
    pub forward: RawPose,
    /// How much further turned a face reads for each width of the picture that it moves sideways.
    pub degrees_per_width: f64,
}

impl HeadCalibration {
    /// For a camera that sees about 60° across, as laptop cameras do in this format.
    pub const TYPICAL_DEGREES_PER_WIDTH: f64 = 50.0;

    /// `degrees_per_width` from readings of a head that moved sideways without turning: the slope of the line through
    /// them. None if it hardly moved, or if the readings don't fit any likely camera, as when it turned as well.
    pub fn measure_shift(readings: &[RawPose]) -> Option<f64> {
        let n = readings.len() as f64;
        let mean = |f: fn(&RawPose) -> f64| readings.iter().map(f).sum::<f64>() / n;
        let (mx, my) = (mean(|r| r.x), mean(|r| r.yaw));
        let (mut xx, mut xy, mut yy) = (0.0, 0.0, 0.0);
        for r in readings {
            let (dx, dy) = (r.x - mx, r.yaw - my);
            xx += dx * dx;
            xy += dx * dy;
            yy += dy * dy;
        }
        let (min, max) = readings.iter().fold((f64::MAX, f64::MIN), |(a, b), r| (a.min(r.x), b.max(r.x)));
        let (slope, fit) = (xy / xx, xy * xy / (xx * yy));
        (max - min >= 0.12 && fit >= 0.6 && (25.0..=110.0).contains(&slope)).then_some(slope)
    }

    pub fn pose(&self, r: RawPose, reverse_yaw: bool, reverse_pitch: bool) -> HeadPose {
        let sign = |reverse| if reverse { 1.0 } else { -1.0 };
        // What moving across the picture alone adds. These hold for mirrored pictures too, which mirror Vision's yaw.
        let right = (r.x - self.forward.x) * self.degrees_per_width;
        let up = (r.y - self.forward.y) * self.degrees_per_width;
        HeadPose {
            yaw: (sign(reverse_yaw) * (r.yaw - self.forward.yaw - right)).clamp(-180.0, 180.0),
            pitch: (sign(reverse_pitch) * (r.pitch - self.forward.pitch + up)).clamp(-90.0, 90.0),
        }
    }
}

/// Smooths one angle: firmly while the head is still, where jitter would show, and hardly while it moves, where delay
/// would. (This is the "1€ filter" of Casiez, Roussel and Vogel.) It doesn't predict: aiming ahead by enough to hide the
/// camera's delay overshot by 4 to 14° in simulated turns, which sounds worse than trailing.
#[derive(Clone, Copy, Default)]
pub struct Steady {
    pub value: f64,
    /// Degrees per second, itself smoothed.
    speed: f64,
}

impl Steady {
    /// Cutoff (Hz) while still, what each degree per second adds to it, and the cutoff for the speed.
    const STILL: f64 = 1.0;
    const PER_SPEED: f64 = 0.1;
    const SPEED: f64 = 2.0;

    pub fn at(value: f64) -> Self {
        Steady { value, speed: 0.0 }
    }
    /// Take in a reading made `dt` seconds after the last.
    pub fn follow(&mut self, reading: f64, dt: f64) {
        if dt <= 0.0 {
            return;
        }
        let share = |cutoff: f64| 1.0 / (1.0 + 1.0 / (2.0 * PI * cutoff * dt));
        self.speed += ((reading - self.value) / dt - self.speed) * share(Self::SPEED);
        self.value += (reading - self.value) * share(Self::STILL + Self::PER_SPEED * self.speed.abs());
    }
}

/// Where a speaker fixed in the room (`d`) is relative to the listener's head: undo the head's yaw, then its
/// pitch. Returns (elevation, azimuth) in degrees, ASH convention.
pub fn relative(d: Direction, head: HeadPose) -> (f64, f64) {
    let r = PI / 180.0;
    let (e, a) = (d.elevation as f64 * r, (d.azimuth as f64 - head.yaw) * r);
    // x forward, y right, z up
    let (x, y, z) = (e.cos() * a.cos(), e.cos() * a.sin(), e.sin());
    let p = head.pitch * r;
    let x2 = x * p.cos() + z * p.sin();
    let z2 = -x * p.sin() + z * p.cos();
    (z2.clamp(-1.0, 1.0).asin() / r, y.atan2(x2) / r)
}

/// How a head-relative direction picks among the exported ones. Azimuth and elevation are each rounded
/// relative to straight ahead (azimuth 0°, elevation 0°).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum DirectionRounding {
    /// The closest exported direction.
    Nearest,
    /// The closest exported direction that is no further from straight ahead, on each axis, than the measured one.
    /// With files at A0° and A5°: 0–4.99° → A0°, 5–9.99° → A5°.
    TowardFront,
    /// The closest exported direction that is no closer to straight ahead, on each axis, than the measured one.
    /// With files at A0° and A5°: 0.01–5° → A5°.
    AwayFromFront,
}

impl DirectionRounding {
    pub const ALL: [Self; 3] = [Self::Nearest, Self::TowardFront, Self::AwayFromFront];
    pub fn id(self) -> &'static str {
        ["nearest", "towardFront", "awayFromFront"][self as usize]
    }
    pub fn from_id(s: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|x| x.id() == s)
    }
    pub fn label(self) -> &'static str {
        ["Round to nearest", "Round towards front", "Round away from front"][self as usize]
    }
}

type Vec3 = (f64, f64, f64);

fn unit(e: f64, a: f64) -> Vec3 {
    let (e, a) = (e * PI / 180.0, a * PI / 180.0);
    (e.cos() * a.cos(), e.cos() * a.sin(), e.sin())
}
fn dot(u: Vec3, v: Vec3) -> f64 {
    u.0 * v.0 + u.1 * v.1 + u.2 * v.2
}
fn degrees(dot: f64) -> f64 {
    dot.clamp(-1.0, 1.0).acos() * 180.0 / PI
}
/// Angle in (−180, 180].
fn wrap(x: f64) -> f64 {
    let r = (x + 180.0) % 360.0;
    (if r <= 0.0 { r + 360.0 } else { r }) - 180.0
}

/// The directions of a directional BRIR folder, for fast nearest-direction lookups.
pub struct DirectionIndex {
    dirs: Vec<(Direction, Vec3)>,
}

impl DirectionIndex {
    /// `directions` can't be empty; `DirectionalFolder::open` sees to that.
    pub fn new(directions: impl IntoIterator<Item = Direction>) -> Self {
        // Same tie-break as DirectionalFolder::nearest: lowest (elevation, azimuth) wins.
        let mut dirs: Vec<_> =
            directions.into_iter().map(|d| (d, unit(d.elevation as f64, d.azimuth as f64))).collect();
        dirs.sort_by_key(|d| d.0);
        DirectionIndex { dirs }
    }

    fn best(&self, v: Vec3, ok: impl Fn(Direction) -> bool) -> Option<(Direction, f64)> {
        let mut best: Option<(Direction, f64)> = None;
        for &(d, u) in &self.dirs {
            let x = dot(u, v);
            if x > best.map_or(-2.0, |b| b.1) + 1e-12 && ok(d) {
                best = Some((d, x));
            }
        }
        best
    }

    /// Nothing is nearest to an angle that isn't a number, or among no directions. Staying put beats closing the app.
    fn stay(&self, current: Option<Direction>) -> Direction {
        current.or(self.dirs.first().map(|d| d.0)).unwrap_or(Direction::new(0, 0))
    }

    /// The exported direction nearest to (elevation, azimuth). Keeps `current` unless the nearest one is closer by
    /// more than `hysteresis` degrees, so a head held near a boundary doesn't flip between two files.
    pub fn nearest(&self, e: f64, a: f64, current: Option<Direction>, hysteresis: f64) -> Direction {
        let v = unit(e, a);
        let Some((b, best_dot)) = self.best(v, |_| true) else { return self.stay(current) };
        match current {
            Some(cur) if cur != b && hysteresis > 0.0 => {
                let angle = degrees(dot(unit(cur.elevation as f64, cur.azimuth as f64), v));
                if angle - degrees(best_dot) > hysteresis {
                    b
                } else {
                    cur
                }
            }
            _ => b,
        }
    }

    /// The exported direction for (elevation, azimuth) under `mode`. With a `current` direction, the choice only
    /// changes once the target has moved `hysteresis` degrees (per axis) past the point where it would switch.
    pub fn choose(
        &self,
        e: f64,
        a: f64,
        mode: DirectionRounding,
        current: Option<Direction>,
        hysteresis: f64,
    ) -> Direction {
        if !e.is_finite() || !a.is_finite() || self.dirs.is_empty() {
            return self.stay(current);
        }
        if mode == DirectionRounding::Nearest {
            return self.nearest(e, a, current, hysteresis);
        }
        let c = self.rounded(e, a, mode);
        let Some(cur) = current.filter(|cur| *cur != c && hysteresis > 0.0) else { return c };
        // Would the current direction still be chosen if the target were up to `hysteresis` closer to it?
        let e2 = e + (cur.elevation as f64 - e).clamp(-hysteresis, hysteresis);
        let a2 = a + wrap(cur.azimuth as f64 - a).clamp(-hysteresis, hysteresis);
        if self.rounded(e2, wrap(a2), mode) == cur {
            cur
        } else {
            c
        }
    }

    /// Nearest exported direction among those that round the right way on both axes (any direction, if none do).
    fn rounded(&self, e: f64, a: f64, mode: DirectionRounding) -> Direction {
        let eps = 1e-6;
        let toward = mode == DirectionRounding::TowardFront;
        // Is `x` (a candidate's coordinate) on the right side of `t` (the target's), measured from 0?
        let ok = |x: f64, t: f64, both_sides: bool| {
            let same_side = both_sides || x.abs() < eps || if t.abs() < eps { !toward } else { (x > 0.0) == (t > 0.0) };
            same_side && if toward { x.abs() <= t.abs() + eps } else { x.abs() >= t.abs() - eps }
        };
        self.best(unit(e, a), |d| {
            let (de, da) = (d.elevation as f64, d.azimuth as f64);
            // ±180° is directly behind: on both the left and the right.
            ok(de, e, false) && ok(da, a, (da.abs() - 180.0).abs() < eps)
        })
        .map_or_else(|| self.nearest(e, a, None, 0.0), |b| b.0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn calibration(degrees_per_width: f64) -> HeadCalibration {
        // Straight ahead off centre, and not at zero.
        let forward = RawPose { yaw: 3.0, pitch: 15.0, x: 0.4, y: 0.3 };
        HeadCalibration { camera_id: String::new(), forward, degrees_per_width }
    }
    /// What a camera sees of a head that is moved sideways and turned (both in Vision's terms).
    fn seen(moved: f64, turned: f64) -> RawPose {
        let f = calibration(0.0).forward;
        RawPose { yaw: f.yaw + turned + 50.0 * moved, x: f.x + moved, ..f }
    }

    #[test]
    fn moving_without_turning_is_not_a_turn() {
        let cal = calibration(50.0);
        for moved in [-0.3, -0.1, 0.0, 0.2] {
            assert!(cal.pose(seen(moved, 0.0), false, false).yaw.abs() < 1e-9);
            assert!((cal.pose(seen(moved, 20.0), false, false).yaw + 20.0).abs() < 1e-9);
        }
        // Higher up in the picture reads as looking up, which Vision counts as negative.
        let f = cal.forward;
        let higher = RawPose { pitch: f.pitch - 5.0, y: f.y + 0.1, ..f };
        assert!(cal.pose(higher, false, false).pitch.abs() < 1e-9);
    }

    #[test]
    fn the_effect_of_moving_is_measured() {
        let slide = |yaw_per_width: f64, range: f64| -> Vec<RawPose> {
            // To one side and then the other, with a little jitter.
            (0..180)
                .map(|i| (range / 2.0 * (i as f64 / 180.0 * 2.0 * PI).sin(), if i % 2 == 0 { 0.7 } else { -0.7 }))
                .map(|(moved, jitter)| RawPose { yaw: 3.0 + yaw_per_width * moved + jitter, ..seen(moved, 0.0) })
                .collect()
        };
        let k = HeadCalibration::measure_shift(&slide(62.0, 0.3)).unwrap();
        assert!((k - 62.0).abs() < 1.0, "{k}");
        assert_eq!(HeadCalibration::measure_shift(&slide(62.0, 0.05)), None); // hardly moved
        assert_eq!(HeadCalibration::measure_shift(&slide(5.0, 0.3)), None); // kept turning back to the camera
        assert_eq!(HeadCalibration::measure_shift(&slide(-60.0, 0.3)), None);
        assert_eq!(HeadCalibration::measure_shift(&[]), None);
    }

    #[test]
    fn smoothing_keeps_up_without_overshoot() {
        let mut s = Steady::at(0.0);
        let mut worst: f64 = 0.0;
        for i in 0..60 {
            // 45° in half a second, then still.
            let target = (i as f64 * 3.0).min(45.0);
            s.follow(target, 1.0 / 30.0);
            assert!(s.value <= target + 0.01, "{} at {target}", s.value);
            worst = worst.max(target - s.value);
            if i == 20 {
                assert!(target - s.value < 2.0, "still {} behind", target - s.value);
            }
        }
        assert!(worst < 9.0, "{worst}");
        let settled = s.value;
        s.follow(f64::MAX, 0.0); // no time has passed
        assert_eq!(s.value, settled);
    }

    #[test]
    fn survives_an_empty_index() {
        let index = DirectionIndex::new([]);
        let here = Direction::new(0, 30);
        for mode in DirectionRounding::ALL {
            assert_eq!(index.choose(0.0, 0.0, mode, Some(here), 2.0), here);
            assert_eq!(index.choose(f64::NAN, 0.0, mode, None, 2.0), Direction::new(0, 0));
        }
    }

    #[test]
    fn angles_that_are_not_numbers_change_nothing() {
        let (front, side) = (Direction::new(0, 0), Direction::new(0, 90));
        let index = DirectionIndex::new([front, side]);
        for mode in DirectionRounding::ALL {
            assert_eq!(index.choose(f64::NAN, f64::NAN, mode, Some(side), 2.0), side);
            index.choose(0.0, f64::NAN, mode, None, 2.0); // any answer will do
        }
    }
}
