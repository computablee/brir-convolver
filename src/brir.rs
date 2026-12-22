//! Virtual speakers, BRIR file layouts, directional folders, and how input channels are routed to speakers.

use crate::wav::{resample_all, WavFile};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;

/// An impulse response. Shared, because the same samples are held by the loaded set, its routing and its caches.
pub type Ir = Arc<Vec<f64>>;

/// A virtual loudspeaker in a 7.1.4 layout.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug)]
pub enum Speaker {
    FL,
    FR,
    FC,
    LFE,
    SL,
    SR,
    BL,
    BR,
    TFL,
    TFR,
    TBL,
    TBR,
}
use Speaker::*;

impl Speaker {
    pub const ALL: [Speaker; 12] = [FL, FR, FC, LFE, SL, SR, BL, BR, TFL, TFR, TBL, TBR];
    /// Speakers a directional BRIR folder supplies (LFE uses the centre's).
    pub const DIRECTIONAL: [Speaker; 11] = [FL, FR, FC, SL, SR, BL, BR, TFL, TFR, TBL, TBR];

    pub fn id(self) -> &'static str {
        ["FL", "FR", "FC", "LFE", "SL", "SR", "BL", "BR", "TFL", "TFR", "TBL", "TBR"][self as usize]
    }
    pub fn from_id(s: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|x| x.id() == s)
    }
    pub fn name(self) -> &'static str {
        [
            "Front left",
            "Front right",
            "Centre",
            "LFE",
            "Side left",
            "Side right",
            "Back left",
            "Back right",
            "Top front left",
            "Top front right",
            "Top back left",
            "Top back right",
        ][self as usize]
    }
    pub fn is_height(self) -> bool {
        matches!(self, TFL | TFR | TBL | TBR)
    }
    pub fn is_left(self) -> bool {
        matches!(self, FL | SL | BL | TFL | TBL)
    }
    pub fn is_right(self) -> bool {
        matches!(self, FR | SR | BR | TFR | TBR)
    }

    /// Default position (ITU-R BS.775 / Dolby 7.1.4 style) in ASH Toolset's convention:
    /// elevation up-positive, azimuth negative to the left.
    pub fn default_direction(self) -> Direction {
        let (e, a) = match self {
            FL => (0, -30),
            FR => (0, 30),
            FC | LFE => (0, 0),
            SL => (0, -90),
            SR => (0, 90),
            BL => (0, -135),
            BR => (0, 135),
            TFL => (45, -45),
            TFR => (45, 45),
            TBL => (45, -135),
            TBR => (45, 135),
        };
        Direction::new(e, a)
    }
}

/// A direction in ASH Toolset's convention: elevation in degrees (up positive), azimuth in degrees
/// (0 = front, negative = left, ±180 = behind). Ordered by (elevation, azimuth).
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug)]
pub struct Direction {
    pub elevation: i64,
    pub azimuth: i64,
}

impl Direction {
    pub const fn new(elevation: i64, azimuth: i64) -> Self {
        Direction { elevation, azimuth }
    }
    /// Angle between two directions, in degrees.
    pub fn angle(self, o: Direction) -> f64 {
        let v = |d: Direction| {
            let (e, a) = ((d.elevation as f64).to_radians(), (d.azimuth as f64).to_radians());
            (e.cos() * a.cos(), e.cos() * a.sin(), e.sin())
        };
        let ((x1, y1, z1), (x2, y2, z2)) = (v(self), v(o));
        (x1 * x2 + y1 * y2 + z1 * z2).clamp(-1.0, 1.0).acos().to_degrees()
    }
    pub fn label(self) -> String {
        format!("E{}° A{}°", self.elevation, self.azimuth)
    }
}

/// How the four channels of a true-stereo BRIR file are ordered.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum ChannelOrder {
    /// Equalizer APO / ASH-Toolset convention: L→L, L→R, R→L, R→R (input-major).
    InputMajor,
    /// Output-major alternative: L→L, R→L, L→R, R→R.
    OutputMajor,
}

impl ChannelOrder {
    pub const ALL: [ChannelOrder; 2] = [ChannelOrder::InputMajor, ChannelOrder::OutputMajor];
    pub fn id(self) -> &'static str {
        ["LL LR RL RR", "LL RL LR RR"][self as usize]
    }
    pub fn from_id(s: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|x| x.id() == s)
    }
    pub fn label(self) -> &'static str {
        ["L→L, L→R, R→L, R→R (EAPO / ASH default)", "L→L, R→L, L→R, R→R"][self as usize]
    }
}

/// Speaker order of an ASH Toolset 16-channel WAV (8 speakers × left/right ear), matching
/// ASH's `PRESET_16CH_LABELS`. Also used as a manual channel order for multichannel input.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum SpeakerOrder {
    Standard,
    BackBeforeSide,
    Cinema,
    SidePriority,
    LateLfe,
    BackBeforeCenter,
}

impl SpeakerOrder {
    pub const ALL: [SpeakerOrder; 6] = [
        SpeakerOrder::Standard,
        SpeakerOrder::BackBeforeSide,
        SpeakerOrder::Cinema,
        SpeakerOrder::SidePriority,
        SpeakerOrder::LateLfe,
        SpeakerOrder::BackBeforeCenter,
    ];
    pub fn id(self) -> &'static str {
        [
            "FL|FR|FC|LFE|SL|SR|BL|BR",
            "FL|FR|FC|LFE|BL|BR|SL|SR",
            "FC|LFE|FL|FR|SL|SR|BL|BR",
            "FL|FR|SL|SR|FC|LFE|BL|BR",
            "FL|FR|FC|SL|SR|LFE|BL|BR",
            "FL|FR|BL|BR|FC|LFE|SL|SR",
        ][self as usize]
    }
    pub fn from_id(s: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|x| x.id() == s)
    }
    pub fn speakers(self) -> Vec<Speaker> {
        self.id().split('|').filter_map(Speaker::from_id).collect()
    }
    pub fn label(self) -> String {
        let what = [
            "standard 7.1 (ASH default)",
            "back before side",
            "cinema / front priority",
            "side priority",
            "late LFE",
            "back before centre",
        ][self as usize];
        format!("{} — {what}", self.id())
    }
}

/// The two ear responses of one virtual speaker.
#[derive(Clone)]
pub struct SpeakerIr {
    pub speaker: Speaker,
    /// speaker → left ear
    pub left: Ir,
    /// speaker → right ear
    pub right: Ir,
}

/// A set of BRIRs, one left/right-ear pair per virtual speaker.
#[derive(Clone)]
pub struct BrirSet {
    pub speakers: Vec<SpeakerIr>,
    pub sample_rate: f64,
    /// Human-readable description of the file layout.
    pub format: String,
    /// For directional folders: the direction chosen for each speaker.
    pub chosen: Vec<String>,
    /// For directional folders: the exported direction each speaker's BRIR came from.
    pub directions: BTreeMap<Speaker, Direction>,
}

impl BrirSet {
    pub fn new(speakers: Vec<SpeakerIr>, sample_rate: f64, format: impl Into<String>) -> Self {
        BrirSet { speakers, sample_rate, format: format.into(), chosen: vec![], directions: BTreeMap::new() }
    }

    pub fn len(&self) -> usize {
        self.speakers.iter().map(|s| s.left.len().max(s.right.len())).max().unwrap_or(0)
    }
    pub fn ir(&self, s: Speaker) -> Option<&SpeakerIr> {
        self.speakers.iter().find(|x| x.speaker == s)
    }
    pub fn speaker_list(&self) -> String {
        join(self.speakers.iter().map(|s| s.speaker.id()), " ")
    }

    /// Supported layouts:
    /// - 2 ch: symmetric pair (ch1 = same-side ear, ch2 = opposite ear)
    /// - 4 ch: true stereo, in `order`
    /// - 14 ch: HeSuVi (FL-L FL-R SL-L SL-R BL-L BL-R FC-L FR-R FR-L SR-R SR-L BR-R BR-L FC-R)
    /// - 16 ch: ASH Toolset, 8 speakers × (left ear, right ear) in `mapping` order
    pub fn from_channels(
        channels: Vec<Vec<f64>>,
        sample_rate: f64,
        order: ChannelOrder,
        mapping: SpeakerOrder,
    ) -> Result<Self, String> {
        let c: Vec<Ir> = channels.into_iter().map(Arc::new).collect();
        let spk = |speaker, l: usize, r: usize| SpeakerIr { speaker, left: c[l].clone(), right: c[r].clone() };
        let (speakers, format) = match c.len() {
            2 => (vec![spk(FL, 0, 1), spk(FR, 1, 0)], "symmetric stereo pair".to_string()),
            4 => (
                match order {
                    ChannelOrder::InputMajor => vec![spk(FL, 0, 1), spk(FR, 2, 3)],
                    ChannelOrder::OutputMajor => vec![spk(FL, 0, 2), spk(FR, 1, 3)],
                },
                "true stereo".to_string(),
            ),
            14 => (
                vec![
                    spk(FL, 0, 1),
                    spk(FR, 8, 7),
                    spk(FC, 6, 13),
                    spk(SL, 2, 3),
                    spk(SR, 10, 9),
                    spk(BL, 4, 5),
                    spk(BR, 12, 11),
                ],
                "HeSuVi 7.1".to_string(),
            ),
            16 => {
                let mut list: Vec<_> =
                    mapping.speakers().into_iter().enumerate().map(|(i, s)| spk(s, 2 * i, 2 * i + 1)).collect();
                list.sort_by_key(|s| s.speaker);
                (list, format!("16-ch 7.1 ({})", mapping.id()))
            }
            n => {
                return Err(format!(
                    "Unsupported channel count {n}. Expected 4 (true stereo), 14 (HeSuVi), 16 (ASH 16-channel) or 2 \
                     (symmetric pair)."
                ))
            }
        };
        Ok(BrirSet::new(speakers, sample_rate, format))
    }

    /// Build a 7.1(.4) set from a directional folder: each speaker uses the file nearest its position.
    /// Height speakers are included only if the folder has directions at least 20° up. LFE uses the centre.
    pub fn from_folder(folder: &DirectionalFolder, positions: &BTreeMap<Speaker, Direction>) -> Result<Self, String> {
        let format = format!("directional ({} directions)", folder.files.len());
        let mut set = BrirSet::new(vec![], 0.0, format);
        for s in Speaker::DIRECTIONAL {
            if s.is_height() && !folder.has_heights() {
                continue;
            }
            let position = positions.get(&s).copied().unwrap_or(s.default_direction());
            let (d, path) = folder.nearest(position).ok_or("The folder has no directional BRIRs.")?;
            if s.is_height() && d.elevation < 20 {
                continue;
            }
            let (ears, rate) = open_directional(path)?;
            if set.sample_rate == 0.0 {
                set.sample_rate = rate;
            } else if rate != set.sample_rate {
                return Err("Directional BRIRs have mixed sample rates.".into());
            }
            let [left, right] = ears.map(Arc::new);
            set.speakers.push(SpeakerIr { speaker: s, left, right });
            set.chosen.push(format!("{} {}", s.id(), d.label()));
            set.directions.insert(s, d);
        }
        Ok(set)
    }

    pub fn resampled(&self, rate: f64) -> BrirSet {
        if rate == self.sample_rate {
            return self.clone();
        }
        // Speakers can have a response in common: both of a symmetric pair, or the centre and the LFE. Resample each
        // one once, and share the result as the original is shared.
        let mut distinct: Vec<&Ir> = vec![];
        let mut index = |ir| {
            let found = distinct.iter().position(|d| Arc::ptr_eq(d, ir) || *d == ir);
            found.unwrap_or_else(|| {
                distinct.push(ir);
                distinct.len() - 1
            })
        };
        let places: Vec<_> = self.speakers.iter().map(|s| (s.speaker, index(&s.left), index(&s.right))).collect();
        let paths: Vec<&[f64]> = distinct.iter().map(|ir| &ir[..]).collect();
        let out: Vec<Ir> = resample_all(&paths, self.sample_rate, rate).into_iter().map(Arc::new).collect();
        let speakers = places
            .into_iter()
            .map(|(speaker, l, r)| SpeakerIr { speaker, left: out[l].clone(), right: out[r].clone() })
            .collect();
        BrirSet { speakers, sample_rate: rate, ..self.clone() }
    }

    /// A left/right speaker pair viewed as a true-stereo IR (for analysis).
    pub fn pair(&self, p: SpeakerPair) -> Option<TrueStereoIr> {
        let (l, r) = p.speakers();
        let (l, r) = (self.ir(l)?, self.ir(r)?);
        Some(TrueStereoIr {
            paths: [l.left.clone(), l.right.clone(), r.left.clone(), r.right.clone()],
            sample_rate: self.sample_rate,
        })
    }
    pub fn available_pairs(&self) -> Vec<SpeakerPair> {
        SpeakerPair::ALL.into_iter().filter(|p| self.pair(*p).is_some()).collect()
    }
}

/// Read one file of a directional folder, which must be stereo: the left and the right ear, and the sample rate.
pub fn open_directional(path: &Path) -> Result<([Vec<f64>; 2], f64), String> {
    let wav = WavFile::open(path)?;
    let ears = wav.channels.try_into().map_err(|c: Vec<_>| {
        let name = file_name(path);
        format!("{name} has {} channels; directional BRIRs are stereo (left ear, right ear).", c.len())
    })?;
    Ok((ears, wav.sample_rate))
}

pub fn file_name(p: &Path) -> String {
    p.file_name().unwrap_or(p.as_os_str()).to_string_lossy().into_owned()
}

pub fn join<S: AsRef<str>>(items: impl IntoIterator<Item = S>, sep: &str) -> String {
    let mut out = String::new();
    for (i, s) in items.into_iter().enumerate() {
        if i > 0 {
            out.push_str(sep);
        }
        out.push_str(s.as_ref());
    }
    out
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum SpeakerPair {
    Front,
    Side,
    Back,
    TopFront,
    TopBack,
}

impl SpeakerPair {
    pub const ALL: [SpeakerPair; 5] =
        [SpeakerPair::Front, SpeakerPair::Side, SpeakerPair::Back, SpeakerPair::TopFront, SpeakerPair::TopBack];
    pub fn label(self) -> &'static str {
        ["Front L/R", "Side L/R", "Back L/R", "Top front L/R", "Top back L/R"][self as usize]
    }
    fn speakers(self) -> (Speaker, Speaker) {
        [(FL, FR), (SL, SR), (BL, BR), (TFL, TFR), (TBL, TBR)][self as usize]
    }
}

/// A folder of stereo WAVs named `BRIR_E<elevation>_A<azimuth>.wav`, one per direction
/// (ASH Toolset's "directional BRIR" export).
#[derive(Clone)]
pub struct DirectionalFolder {
    pub files: BTreeMap<Direction, PathBuf>,
}

impl DirectionalFolder {
    pub fn open(path: &Path) -> Result<Self, String> {
        // "No BRIR files" would be misleading for a folder that macOS won't let us read.
        let entries = std::fs::read_dir(path).map_err(|e| format!("Can't read {}: {e}", file_name(path)))?;
        let files: BTreeMap<_, _> = entries
            .flatten()
            .filter_map(|e| Some((Self::parse(e.file_name().to_str()?)?, e.path())))
            .collect();
        if files.is_empty() {
            return Err(format!(
                "No BRIR_E<elevation>_A<azimuth>.wav files in {}. Export ASH Toolset's directional BRIRs to a folder and \
                 choose that folder.",
                file_name(path)
            ));
        }
        Ok(DirectionalFolder { files })
    }

    /// `BRIR_E-15_A30.wav` → elevation −15, azimuth 30.
    pub fn parse(name: &str) -> Option<Direction> {
        let core = name.strip_prefix("BRIR_E")?;
        let dot = core.len().checked_sub(4)?;
        if !core.get(dot..)?.eq_ignore_ascii_case(".wav") {
            return None;
        }
        let (e, a) = core[..dot].split_once("_A")?;
        let d = Direction::new(e.parse().ok()?, a.parse().ok()?);
        ((-90..=90).contains(&d.elevation) && (-360..=360).contains(&d.azimuth)).then_some(d)
    }

    /// The exported direction closest to `d`, and its file; ties go to the lowest (elevation, azimuth).
    pub fn nearest(&self, d: Direction) -> Option<(Direction, &Path)> {
        let closest = self.files.iter().min_by(|(a, _), (b, _)| a.angle(d).total_cmp(&b.angle(d)).then(a.cmp(b)));
        closest.map(|(d, path)| (*d, path.as_path()))
    }
    pub fn has_heights(&self) -> bool {
        self.files.keys().any(|d| d.elevation >= 20)
    }
}

/// Four impulse responses indexed by `input * 2 + output` (0 = LL, 1 = LR, 2 = RL, 3 = RR). Used for analysis.
pub struct TrueStereoIr {
    pub paths: [Ir; 4],
    pub sample_rate: f64,
}

// MARK: Input channel roles and routing

/// What one captured input channel carries.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum InputRole {
    Speaker(Speaker),
    CenterSurround,
    Unused,
}

impl InputRole {
    pub fn short(self) -> &'static str {
        match self {
            InputRole::Speaker(s) => s.id(),
            InputRole::CenterSurround => "Cs",
            InputRole::Unused => "–",
        }
    }
}

/// An input channel and the gain it is mixed in with.
#[derive(Clone, Copy, PartialEq, Debug)]
pub struct Feed {
    pub channel: usize,
    pub gain: f64,
}

/// One convolution source: a mono signal (a weighted sum of input channels) and its two ear responses.
#[derive(Clone)]
pub struct ConvolverSource {
    pub speaker: Speaker,
    pub left: Ir,
    pub right: Ir,
    pub inputs: Vec<Feed>,
}

/// How input channels reach the convolver (wet) and the stereo passthrough (dry).
#[derive(Clone)]
pub struct Routing {
    pub input_channels: usize,
    pub sources: Vec<ConvolverSource>,
    pub dry_l: Vec<Feed>,
    pub dry_r: Vec<Feed>,
    pub summary: String,
}

pub const MINUS_3DB: f64 = std::f64::consts::FRAC_1_SQRT_2;

/// Virtual speakers (and gains) that a channel meant for `s` is played on, given what the BRIR `has`.
fn targets(s: Speaker, has: &BTreeSet<Speaker>, lfe_target: Speaker) -> Vec<(Speaker, f64)> {
    let h = MINUS_3DB;
    let scaled = |s| targets(s, has, lfe_target).into_iter().map(|(t, g)| (t, g * h)).collect();
    let or = |alt: Speaker, front: Speaker| if has.contains(&alt) { vec![(alt, 1.0)] } else { vec![(front, h)] };
    match s {
        LFE if has.contains(&lfe_target) => vec![(lfe_target, 1.0)],
        LFE => vec![(FL, h), (FR, h)],
        _ if has.contains(&s) => vec![(s, 1.0)],
        FC => vec![(FL, h), (FR, h)],
        SL => or(BL, FL),
        SR => or(BR, FR),
        BL => or(SL, FL),
        BR => or(SR, FR),
        // Heights without height BRIRs fold down onto the ear-level speaker below them, −3 dB.
        TFL => scaled(FL),
        TFR => scaled(FR),
        TBL if has.contains(&TFL) => vec![(TFL, h)],
        TBR if has.contains(&TFR) => vec![(TFR, h)],
        TBL => scaled(BL),
        TBR => scaled(BR),
        FL | FR => vec![],
    }
}

impl Routing {
    /// - `roles`: one entry per input channel
    /// - `lfe_gain`: linear gain for LFE input channels (0 = discard)
    pub fn make(brir: &BrirSet, roles: &[InputRole], lfe_gain: f64) -> Routing {
        let has: BTreeSet<Speaker> = brir.speakers.iter().map(|s| s.speaker).collect();
        // An LFE BRIR identical to the centre one (ASH copies FC into LFE) is folded into the centre source.
        let lfe_target = match (brir.ir(LFE), brir.ir(FC)) {
            (None, _) => FC,
            (Some(lfe), Some(fc)) if fc.left == lfe.left && fc.right == lfe.right => FC,
            _ => LFE,
        };
        let h = MINUS_3DB;
        let mut feeds: BTreeMap<Speaker, Vec<Feed>> = BTreeMap::new();
        let (mut dry_l, mut dry_r) = (vec![], vec![]);
        for (channel, role) in roles.iter().enumerate() {
            let feed = |gain| Feed { channel, gain };
            let mut t = vec![];
            match *role {
                InputRole::Speaker(s) => {
                    t = targets(s, &has, lfe_target);
                    // Stereo passthrough downmix (ITU-style, LFE omitted).
                    match s {
                        FL => dry_l.push(feed(1.0)),
                        FR => dry_r.push(feed(1.0)),
                        FC => {
                            dry_l.push(feed(h));
                            dry_r.push(feed(h));
                        }
                        LFE => t.iter_mut().for_each(|x| x.1 *= lfe_gain.max(0.0)),
                        _ if s.is_left() => dry_l.push(feed(h)),
                        _ => dry_r.push(feed(h)),
                    }
                }
                InputRole::CenterSurround => {
                    t.extend(targets(BL, &has, lfe_target));
                    t.extend(targets(BR, &has, lfe_target));
                    t.iter_mut().for_each(|x| x.1 *= h);
                    dry_l.push(feed(0.5));
                    dry_r.push(feed(0.5));
                }
                InputRole::Unused => {}
            }
            for (spk, gain) in t {
                if gain != 0.0 {
                    feeds.entry(spk).or_default().push(feed(gain));
                }
            }
        }
        let sources: Vec<ConvolverSource> = feeds
            .into_iter()
            .filter_map(|(speaker, inputs)| {
                let ir = brir.ir(speaker)?;
                Some(ConvolverSource { speaker, left: ir.left.clone(), right: ir.right.clone(), inputs })
            })
            .collect();
        let used: Vec<String> = roles
            .iter()
            .enumerate()
            .filter(|(_, r)| **r != InputRole::Unused)
            .map(|(i, r)| format!("{}={}", i + 1, r.short()))
            .collect();
        let summary = format!(
            "Inputs {} → virtual speakers {}",
            if used.is_empty() { "none".into() } else { used.join(" ") },
            join(sources.iter().map(|s| s.speaker.id()), " ")
        );
        Routing { input_channels: roles.len(), sources, dry_l, dry_r, summary }
    }

    /// Role of each channel when the device's speaker layout isn't known: standard 7.1.4 order prefix
    /// (L R C LFE Ls Rs Lrs Rrs Ltf Rtf Ltr Rtr), stereo for 2 channels.
    pub fn default_roles(count: usize) -> Vec<InputRole> {
        if count == 1 {
            return vec![InputRole::Speaker(FC)];
        }
        (0..count).map(|i| Speaker::ALL.get(i).map_or(InputRole::Unused, |s| InputRole::Speaker(*s))).collect()
    }
}

/// "stereo", "5.1", "7.1.4", … from the set of speakers carrying signal.
pub fn format_name(s: &BTreeSet<Speaker>, extra_ear_level: usize) -> String {
    let heights = s.iter().filter(|s| s.is_height()).count();
    let lfe = s.contains(&LFE) as usize;
    let ear = s.len() - heights - lfe + extra_ear_level;
    let only = |set: &[Speaker]| s.iter().all(|x| set.contains(x));
    match (ear, heights, lfe) {
        (0, 0, 1) => "LFE only".into(),
        (0, 0, _) => "unlabelled channels".into(),
        (2, 0, 0) if extra_ear_level == 0 && only(&[FL, FR]) => "stereo".into(),
        (1, 0, 0) if extra_ear_level == 0 && only(&[FC]) => "mono (centre)".into(),
        (1, 0, 0) if extra_ear_level == 0 && only(&[FL, FR]) => "one side of stereo".into(),
        (_, 0, _) => format!("{ear}.{lfe}"),
        _ => format!("{ear}.{lfe}.{heights}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `DirectionalFolder::open` never makes one, but nothing that uses it may count on that.
    #[test]
    fn a_folder_without_files_is_an_error() {
        let empty = DirectionalFolder { files: BTreeMap::new() };
        assert!(empty.nearest(Direction::new(0, 0)).is_none());
        assert!(BrirSet::from_folder(&empty, &BTreeMap::new()).is_err());
    }

    #[test]
    fn speaker_orders_name_eight_speakers() {
        for order in SpeakerOrder::ALL {
            assert_eq!(BTreeSet::from_iter(order.speakers()).len(), 8, "{}", order.id());
        }
    }

    #[test]
    fn directional_names() {
        assert_eq!(DirectionalFolder::parse("BRIR_E-15_A30.wav"), Some(Direction::new(-15, 30)));
        assert_eq!(DirectionalFolder::parse("BRIR_E0_A-180.WAV"), Some(Direction::new(0, -180)));
        for bad in ["BRIR_E91_A0.wav", "BRIR_E0_A361.wav", "BRIR_E0_A9223372036854775807.wav", "BRIR_E0.wav", "é.wav"] {
            assert_eq!(DirectionalFolder::parse(bad), None, "{bad}");
        }
    }

    #[test]
    fn an_unreadable_folder_says_so() {
        let e = DirectionalFolder::open(Path::new("/nonexistent/folder")).err().unwrap();
        assert!(e.starts_with("Can't read"), "{e}");
    }

    #[test]
    fn resampling_keeps_shared_responses_shared() {
        let channels = vec![vec![0.5; 100], vec![0.25; 100]];
        let set = BrirSet::from_channels(channels, 48_000.0, ChannelOrder::InputMajor, SpeakerOrder::Standard);
        let set = set.unwrap().resampled(44_100.0);
        let (l, r) = (&set.speakers[0], &set.speakers[1]);
        assert!(Arc::ptr_eq(&l.left, &r.right) && Arc::ptr_eq(&l.right, &r.left) && !Arc::ptr_eq(&l.left, &l.right));
        assert_eq!((set.len(), set.sample_rate), (92, 44_100.0));
    }
}
