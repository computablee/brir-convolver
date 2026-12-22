//! Core Audio property access: devices, channel layouts, processes and listeners.

use crate::brir::{InputRole, Speaker::*};
use crate::pipeline::AGGREGATE_UID_PREFIX;
use block2::RcBlock;
use dispatch2::DispatchQueue;
use objc2::rc::Retained;
use objc2_audio_toolbox::{
    kAudioFormatProperty_ChannelLayoutForBitmap, kAudioFormatProperty_ChannelLayoutForTag, AudioFormatGetProperty,
    AudioFormatGetPropertyInfo,
};
use objc2_core_audio::*;
use objc2_core_audio_types::*;
use objc2_foundation::NSString;
use std::ffi::{c_void, CStr};
use std::mem::{offset_of, size_of};
use std::path::Path;
use std::ptr::{null, NonNull};

pub type ObjectId = AudioObjectID;
pub const UNKNOWN: ObjectId = 0;
pub const SYSTEM: ObjectId = kAudioObjectSystemObject as ObjectId;
pub const GLOBAL: u32 = kAudioObjectPropertyScopeGlobal;
pub const INPUT: u32 = kAudioObjectPropertyScopeInput;
pub const OUTPUT: u32 = kAudioObjectPropertyScopeOutput;

extern "C" {
    fn proc_pidpath(pid: i32, buffer: *mut c_void, size: u32) -> i32;
}

#[derive(Clone, PartialEq)]
pub struct DeviceInfo {
    pub uid: String,
    pub name: String,
    pub output_channels: usize,
    pub input_channels: usize,
}

pub struct ProcessInfo {
    pub object_id: ObjectId,
    pub pid: i32,
    pub bundle_id: String,
    pub path: String,
}

impl ProcessInfo {
    pub fn display_name(&self) -> String {
        if self.bundle_id.is_empty() {
            Path::new(&self.path).file_name().unwrap_or_default().to_string_lossy().into_owned()
        } else {
            self.bundle_id.clone()
        }
    }
}

/// `Err("<what> failed (OSStatus …)")` unless `status` is success.
pub fn check(status: i32, what: &str) -> Result<(), String> {
    if status == 0 {
        return Ok(());
    }
    let bytes = status.to_be_bytes();
    let four_cc = if bytes.iter().all(|b| (32..127).contains(b)) {
        format!(" '{}'", String::from_utf8_lossy(&bytes))
    } else {
        String::new()
    };
    Err(format!("{what} failed (OSStatus {status}{four_cc})"))
}

/// Types Core Audio may fill with raw bytes.
pub trait Plain: Copy {}
impl Plain for u32 {}
impl Plain for i32 {}
impl Plain for f32 {}
impl Plain for f64 {}
impl Plain for AudioStreamBasicDescription {}

pub const NO_FORMAT: AudioStreamBasicDescription = AudioStreamBasicDescription {
    mSampleRate: 0.0,
    mFormatID: 0,
    mFormatFlags: 0,
    mBytesPerPacket: 0,
    mFramesPerPacket: 0,
    mBytesPerFrame: 0,
    mChannelsPerFrame: 0,
    mBitsPerChannel: 0,
    mReserved: 0,
};

fn address(selector: u32, scope: u32) -> AudioObjectPropertyAddress {
    AudioObjectPropertyAddress { mSelector: selector, mScope: scope, mElement: kAudioObjectPropertyElementMain }
}

/// Read a fixed-size property.
pub fn get<T: Plain>(obj: ObjectId, selector: u32, scope: u32, initial: T) -> Option<T> {
    let mut value = initial;
    let mut size = size_of::<T>() as u32;
    // SAFETY: Core Audio writes at most `size` bytes into `value`, which accepts any bytes.
    let st = unsafe {
        AudioObjectGetPropertyData(
            obj,
            NonNull::from(&mut address(selector, scope)),
            0,
            null(),
            NonNull::from(&mut size),
            NonNull::from(&mut value).cast(),
        )
    };
    (st == 0).then_some(value)
}

pub fn get_u32(obj: ObjectId, selector: u32, scope: u32) -> Option<u32> {
    get(obj, selector, scope, 0u32)
}

/// Read a variable-size property as raw, 8-byte-aligned storage. Returns it with its size in bytes, which is never more
/// than the storage holds: the figure comes from the device's driver, which can be anybody's.
fn get_raw(obj: ObjectId, selector: u32, scope: u32) -> Option<(Vec<u64>, usize)> {
    let mut addr = address(selector, scope);
    let mut size = 0u32;
    // SAFETY: the buffer is at least as large as the size passed in.
    unsafe {
        let st =
            AudioObjectGetPropertyDataSize(obj, NonNull::from(&mut addr), 0, null(), NonNull::from(&mut size));
        if st != 0 || size == 0 {
            return None;
        }
        let mut buf = vec![0u64; (size as usize).div_ceil(8)];
        let st = AudioObjectGetPropertyData(
            obj,
            NonNull::from(&mut addr),
            0,
            null(),
            NonNull::from(&mut size),
            NonNull::new_unchecked(buf.as_mut_ptr()).cast(),
        );
        let size = (size as usize).min(size_of_val(&buf[..]));
        (st == 0).then_some((buf, size))
    }
}

/// Read a property holding a list of audio objects.
pub fn get_ids(obj: ObjectId, selector: u32, scope: u32) -> Vec<ObjectId> {
    let Some((buf, size)) = get_raw(obj, selector, scope) else { return vec![] };
    // SAFETY: `size` bytes of `buf` are initialised, and u32 has a weaker alignment than u64.
    unsafe { std::slice::from_raw_parts(buf.as_ptr().cast::<ObjectId>(), size / 4) }.to_vec()
}

pub fn get_string(obj: ObjectId, selector: u32) -> Option<String> {
    let mut value: *mut NSString = std::ptr::null_mut();
    let mut size = size_of::<*mut NSString>() as u32;
    // SAFETY: the property is a CFString, which the caller owns and which is toll-free bridged to NSString.
    unsafe {
        let st = AudioObjectGetPropertyData(
            obj,
            NonNull::from(&mut address(selector, GLOBAL)),
            0,
            null(),
            NonNull::from(&mut size),
            NonNull::from(&mut value).cast(),
        );
        if st != 0 {
            return None;
        }
        Retained::from_raw(value).map(|s| s.to_string())
    }
}

fn set<T: Plain>(obj: ObjectId, selector: u32, mut value: T) -> bool {
    // SAFETY: `value` is a plain value of the size given.
    unsafe {
        AudioObjectSetPropertyData(
            obj,
            NonNull::from(&mut address(selector, GLOBAL)),
            0,
            null(),
            size_of::<T>() as u32,
            NonNull::from(&mut value).cast(),
        ) == 0
    }
}

// MARK: Devices

pub fn default_output_device() -> Option<ObjectId> {
    get_u32(SYSTEM, kAudioHardwarePropertyDefaultOutputDevice, GLOBAL).filter(|d| *d != 0)
}
pub fn set_default_output_device(dev: ObjectId) -> bool {
    set(SYSTEM, kAudioHardwarePropertyDefaultOutputDevice, dev)
}
pub fn device_uid(dev: ObjectId) -> Option<String> {
    get_string(dev, kAudioDevicePropertyDeviceUID)
}
pub fn device_name(dev: ObjectId) -> Option<String> {
    get_string(dev, kAudioObjectPropertyName)
}
pub fn device_for_uid(uid: &str) -> Option<ObjectId> {
    all_devices().into_iter().find(|d| device_uid(*d).as_deref() == Some(uid))
}
fn all_devices() -> Vec<ObjectId> {
    get_ids(SYSTEM, kAudioHardwarePropertyDevices, GLOBAL)
}

/// The buffers of an audio buffer list.
///
/// # Safety
/// `list` must point at a valid list, and the result must not outlive it.
pub unsafe fn buffers<'a>(list: *const AudioBufferList) -> &'a [AudioBuffer] {
    // SAFETY: per the contract; the buffers follow the header, mNumberBuffers of them.
    unsafe {
        let first = list.byte_add(offset_of!(AudioBufferList, mBuffers)).cast::<AudioBuffer>();
        std::slice::from_raw_parts(first, (*list).mNumberBuffers as usize)
    }
}

pub fn channel_count(dev: ObjectId, scope: u32) -> usize {
    let Some((buf, size)) = get_raw(dev, kAudioDevicePropertyStreamConfiguration, scope) else { return 0 };
    let list = buf.as_ptr().cast::<AudioBufferList>();
    // SAFETY: this property is an AudioBufferList. Its count comes from the device's driver, which can be anybody's, so
    // the list is read only if that many buffers fit in what was returned.
    let buffers = unsafe {
        let count = (*list).mNumberBuffers as usize;
        if size < offset_of!(AudioBufferList, mBuffers) + count * size_of::<AudioBuffer>() {
            return 0;
        }
        buffers(list)
    };
    buffers.iter().map(|b| b.mNumberChannels as usize).sum()
}
pub fn nominal_sample_rate(dev: ObjectId) -> Option<f64> {
    get(dev, kAudioDevicePropertyNominalSampleRate, GLOBAL, 0f64)
}
/// A device's nominal rate in whole Hz, or `missing`.
pub fn rate_text(dev: Option<ObjectId>, missing: &str) -> String {
    dev.and_then(nominal_sample_rate).map_or(missing.into(), |r| (r as i64).to_string())
}
pub fn set_nominal_sample_rate(dev: ObjectId, rate: f64) -> bool {
    nominal_sample_rate(dev) == Some(rate) || set(dev, kAudioDevicePropertyNominalSampleRate, rate)
}
pub fn buffer_frame_size(dev: ObjectId) -> Option<usize> {
    get_u32(dev, kAudioDevicePropertyBufferFrameSize, GLOBAL).map(|n| n as usize)
}

/// Every device with channels in `scope`, excluding our own aggregates.
fn devices(scope: u32) -> Vec<DeviceInfo> {
    let info = |id| {
        let channels = |s| if s == scope { channel_count(id, s) } else { 0 };
        let (input_channels, output_channels) = (channels(INPUT), channels(OUTPUT));
        if input_channels + output_channels == 0 {
            return None;
        }
        let uid = device_uid(id).filter(|u| !u.starts_with(AGGREGATE_UID_PREFIX))?;
        Some(DeviceInfo { name: device_name(id).unwrap_or(uid.clone()), uid, output_channels, input_channels })
    };
    all_devices().into_iter().filter_map(info).collect()
}
pub fn output_devices() -> Vec<DeviceInfo> {
    devices(OUTPUT)
}
/// Devices with input channels, e.g. a loopback driver such as BlackHole.
pub fn input_devices() -> Vec<DeviceInfo> {
    devices(INPUT)
}

// MARK: Channel layouts

/// Channel labels of the device's speaker configuration (Audio MIDI Setup → Configure Speakers).
/// Tries the output scope first (where loopback drivers such as BlackHole keep it), then input.
pub fn speaker_labels(dev: ObjectId) -> Option<Vec<u32>> {
    [OUTPUT, INPUT].into_iter().find_map(|scope| {
        let (buf, size) = get_raw(dev, kAudioDevicePropertyPreferredChannelLayout, scope)?;
        layout_labels(&buf, size, true).filter(|l| !l.is_empty())
    })
}

/// Labels of an `AudioChannelLayout` in memory, expanding layout tags and bitmaps.
fn layout_labels(buf: &[u64], size: usize, expand: bool) -> Option<Vec<u32>> {
    let header = offset_of!(AudioChannelLayout, mChannelDescriptions);
    if size < header {
        return None;
    }
    // SAFETY: the header is in bounds (checked), and so are the descriptions read below.
    unsafe {
        let base = buf.as_ptr().cast::<u8>();
        let word = |offset: usize| base.add(offset).cast::<u32>().read_unaligned();
        let n = word(offset_of!(AudioChannelLayout, mNumberChannelDescriptions)) as usize;
        if n > 0 {
            let stride = size_of::<AudioChannelDescription>();
            let n = n.min((size - header) / stride);
            return Some((0..n).map(|i| word(header + i * stride)).collect());
        }
        if !expand {
            return None;
        }
        let tag = word(offset_of!(AudioChannelLayout, mChannelLayoutTag));
        #[allow(non_upper_case_globals)]
        let (prop, spec) = match tag {
            kAudioChannelLayoutTag_UseChannelBitmap => (
                kAudioFormatProperty_ChannelLayoutForBitmap,
                word(offset_of!(AudioChannelLayout, mChannelBitmap)),
            ),
            kAudioChannelLayoutTag_UseChannelDescriptions => return None,
            _ => (kAudioFormatProperty_ChannelLayoutForTag, tag),
        };
        let spec_ptr = (&raw const spec).cast();
        let mut size = 0u32;
        if AudioFormatGetPropertyInfo(prop, 4, spec_ptr, NonNull::from(&mut size)) != 0 || size == 0 {
            return None;
        }
        let mut out = vec![0u64; (size as usize).div_ceil(8)];
        if AudioFormatGetProperty(prop, 4, spec_ptr, &mut size, out.as_mut_ptr().cast()) != 0 {
            return None;
        }
        layout_labels(&out, (size as usize).min(size_of_val(&out[..])), false)
    }
}

/// Map Core Audio channel labels to the roles the convolver understands. Returns None if no label
/// names a known speaker (e.g. a device that only reports discrete/unknown channels).
pub fn roles_for_labels(labels: &[u32]) -> Option<Vec<InputRole>> {
    // Numeric label values from CoreAudioBaseTypes.h.
    let has_side_direct = labels.contains(&10) || labels.contains(&11);
    let roles: Vec<InputRole> = labels
        .iter()
        .map(|l| {
            InputRole::Speaker(match l {
                1 => FL,                        // Left
                2 => FR,                        // Right
                3 | 42 => FC,                   // Center, Mono
                4 | 37 => LFE,                  // LFEScreen, LFE2
                5 if has_side_direct => BL,     // LeftSurround
                5 => SL,
                6 if has_side_direct => BR,     // RightSurround
                6 => SR,
                9 => return InputRole::CenterSurround,
                10 => SL,                       // LeftSurroundDirect
                11 => SR,                       // RightSurroundDirect
                33 => BL,                       // RearSurroundLeft
                34 => BR,                       // RearSurroundRight
                13 | 49 => TFL,                 // LeftTopFront (VerticalHeightLeft), LeftTopMiddle
                15 | 51 => TFR,                 // RightTopFront (VerticalHeightRight), RightTopMiddle
                16 | 52 => TBL,                 // TopBackLeft, LeftTopRear
                18 | 54 => TBR,                 // TopBackRight, RightTopRear
                _ => return InputRole::Unused,
            })
        })
        .collect();
    roles.iter().any(|r| *r != InputRole::Unused).then_some(roles)
}

// MARK: Processes

pub fn process_objects() -> Vec<ProcessInfo> {
    get_ids(SYSTEM, kAudioHardwarePropertyProcessObjectList, GLOBAL)
        .into_iter()
        .filter_map(|object_id| {
            let pid = get(object_id, kAudioProcessPropertyPID, GLOBAL, 0i32)?;
            let bundle_id = get_string(object_id, kAudioProcessPropertyBundleID).unwrap_or_default();
            Some(ProcessInfo { object_id, pid, bundle_id, path: executable_path(pid) })
        })
        .collect()
}

/// Devices a process is currently playing to.
pub fn process_output_devices(process: ObjectId) -> Vec<ObjectId> {
    get_ids(process, kAudioProcessPropertyDevices, OUTPUT)
}
pub fn process_is_playing(process: ObjectId) -> bool {
    get_u32(process, kAudioProcessPropertyIsRunningOutput, GLOBAL).unwrap_or(0) != 0
}

/// Core Audio's object for this process.
pub fn own_process_object() -> Option<ObjectId> {
    let pid = std::process::id() as i32;
    let mut obj: ObjectId = 0;
    let mut size = 4u32;
    // SAFETY: the qualifier is a pid and the result an AudioObjectID.
    let st = unsafe {
        AudioObjectGetPropertyData(
            SYSTEM,
            NonNull::from(&mut address(kAudioHardwarePropertyTranslatePIDToProcessObject, GLOBAL)),
            4,
            (&raw const pid).cast(),
            NonNull::from(&mut size),
            NonNull::from(&mut obj).cast(),
        )
    };
    if st == 0 && obj != 0 {
        return Some(obj);
    }
    process_objects().into_iter().find(|p| p.pid == pid).map(|p| p.object_id)
}

fn executable_path(pid: i32) -> String {
    let mut buf = [0u8; 4096];
    // SAFETY: the buffer's size is passed along.
    let n = unsafe { proc_pidpath(pid, buf.as_mut_ptr().cast(), buf.len() as u32) };
    if n <= 0 {
        return String::new();
    }
    CStr::from_bytes_until_nul(&buf).map(|s| s.to_string_lossy().into_owned()).unwrap_or_default()
}

// MARK: Listeners

/// Calls a handler on the main thread whenever a property changes, until dropped.
pub struct Listener {
    obj: ObjectId,
    selector: u32,
    block: RcBlock<dyn Fn(u32, NonNull<AudioObjectPropertyAddress>)>,
}

impl Listener {
    pub fn new(obj: ObjectId, selector: u32, handler: impl Fn() + 'static) -> Listener {
        let block: RcBlock<dyn Fn(u32, NonNull<AudioObjectPropertyAddress>)> = RcBlock::new(move |_, _| handler());
        // SAFETY: Core Audio copies the block; it runs only on the main queue.
        unsafe {
            AudioObjectAddPropertyListenerBlock(
                obj,
                NonNull::from(&mut address(selector, GLOBAL)),
                Some(DispatchQueue::main()),
                RcBlock::as_ptr(&block),
            )
        };
        Listener { obj, selector, block }
    }
}

impl Drop for Listener {
    fn drop(&mut self) {
        // SAFETY: the same arguments as when it was added.
        unsafe {
            AudioObjectRemovePropertyListenerBlock(
                self.obj,
                NonNull::from(&mut address(self.selector, GLOBAL)),
                Some(DispatchQueue::main()),
                RcBlock::as_ptr(&self.block),
            )
        };
    }
}
