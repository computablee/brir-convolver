//! BRIR Convolver Surround: a virtual 12-channel (7.1.4) loopback audio device (Core Audio AudioServerPlugIn).
//!
//! Apps play into the device's output; the same audio appears on its input, where BRIR Convolver
//! captures it. The device reports a 7.1.4 channel layout, so apps send surround (and, where they
//! support it, Dolby Atmos rendered to 7.1.4) without any Audio MIDI Setup configuration. Stereo and
//! 7.1 sources land on the matching channels. Its volume and mute controls are applied to the audio, so
//! the keyboard volume keys keep working while it is the default output.
//!
//! Written against Apple's public <CoreAudio/AudioServerPlugIn.h> API, with no dependencies beyond the
//! system frameworks. It runs inside the audio server, so nothing here may panic, and the IO calls
//! neither allocate nor block.

mod abi;
mod log;

use abi::*;
use std::ffi::c_void;
use std::mem::size_of;
use std::ptr::null_mut;
use std::sync::atomic::{AtomicI64, AtomicPtr, AtomicU32, AtomicU64, Ordering::SeqCst};
use std::sync::{Mutex, MutexGuard};

// MARK: - Configuration

const MANUFACTURER: &str = "BRIR Convolver";
const DEVICE_NAME: &str = "BRIR Convolver Surround";
const DEVICE_UID: &str = "com.phil.brirconvolver.device.surround";
const DEVICE_MODEL_UID: &str = "com.phil.brirconvolver.device.model";

/// Channel layout (7.1.4, in the order of kAudioChannelLayoutTag_Atmos_7_1_4). To change the channel
/// count, edit this table only.
const LABELS: [u32; 12] = [
    1,  // Left
    2,  // Right
    3,  // Center
    4,  // LFEScreen
    5,  // LeftSurround
    6,  // RightSurround
    33, // RearSurroundLeft
    34, // RearSurroundRight
    13, // LeftTopFront
    15, // RightTopFront
    52, // LeftTopRear
    54, // RightTopRear
];
const CHANNELS: usize = LABELS.len();
const BYTES_PER_FRAME: u32 = (CHANNELS * size_of::<f32>()) as u32;

/// Ring buffer length in frames; also the zero-timestamp period.
const RING_FRAMES: usize = 16384;

const SAMPLE_RATES: [f64; 6] = [44100.0, 48000.0, 88200.0, 96000.0, 176400.0, 192000.0];

const MIN_DB: f32 = -64.0;

const PLUGIN: AudioObjectID = 1; // kAudioObjectPlugInObject
const DEVICE: AudioObjectID = 2;
const STREAM_INPUT: AudioObjectID = 3;
const STREAM_OUTPUT: AudioObjectID = 4;
const VOLUME: AudioObjectID = 5;
const MUTE: AudioObjectID = 6;

// MARK: - State

struct State {
    ref_count: u32,
    sample_rate: f64,
    io_running: u32,
    input_active: bool,
    output_active: bool,
}

struct Clock {
    ticks_per_second: f64,
    ticks_per_frame: f64,
    anchor_host_time: u64,
    period_count: u64,
    /// Changes whenever the timeline restarts, so the HAL never mixes timestamps from two timelines.
    seed: u64,
}

/// Properties. Lock before `CLOCK` when both are needed; never held while calling the host.
static STATE: Mutex<State> = Mutex::new(State {
    ref_count: 0,
    sample_rate: 48000.0,
    io_running: 0,
    input_active: true,
    output_active: true,
});
/// Zero timestamps.
static CLOCK: Mutex<Clock> =
    Mutex::new(Clock { ticks_per_second: 0.0, ticks_per_frame: 0.0, anchor_host_time: 0, period_count: 0, seed: 1 });

static HOST: AtomicPtr<HostInterface> = AtomicPtr::new(null_mut());
/// Scalar 0…1, as f32 bits.
static VOLUME_SCALAR: AtomicU32 = AtomicU32::new(0x3F80_0000);
static MUTED: AtomicU32 = AtomicU32::new(0);

// Diagnostics (logged about every 2 s while IO runs): frames read that had data vs read as silence.
static READ_VALID: AtomicU64 = AtomicU64::new(0);
static READ_SILENT: AtomicU64 = AtomicU64::new(0);
static WRITE_CALLS: AtomicU64 = AtomicU64::new(0);
static LAST_LOG_HOST: AtomicU64 = AtomicU64::new(0);
/// Host ticks between those log lines.
static LOG_TICKS: AtomicU64 = AtomicU64::new(u64::MAX);

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

// MARK: - Helpers

fn scalar_to_db(s: f32) -> f32 {
    if s > 0.0 {
        (40.0 * s.log10()).clamp(MIN_DB, 0.0) // the gain applied is s², so this is its level in dB
    } else {
        MIN_DB
    }
}

fn db_to_scalar(db: f32) -> f32 {
    if db > MIN_DB {
        10f32.powf(db.min(0.0) / 40.0)
    } else {
        0.0
    }
}

fn volume() -> f32 {
    f32::from_bits(VOLUME_SCALAR.load(SeqCst))
}

fn is_supported_rate(rate: f64) -> bool {
    SAMPLE_RATES.contains(&rate)
}

fn format(rate: f64) -> AudioStreamBasicDescription {
    AudioStreamBasicDescription {
        sample_rate: rate,
        format_id: FORMAT_LINEAR_PCM,
        format_flags: FORMAT_FLAG_IS_FLOAT | FORMAT_FLAG_IS_PACKED,
        bytes_per_packet: BYTES_PER_FRAME,
        frames_per_packet: 1,
        bytes_per_frame: BYTES_PER_FRAME,
        channels_per_frame: CHANNELS as u32,
        bits_per_channel: 32,
        reserved: 0,
    }
}

fn notify<const N: usize>(object: AudioObjectID, selectors: [u32; N]) {
    let host = HOST.load(SeqCst);
    if host.is_null() {
        return;
    }
    let address = |i: usize| AudioObjectPropertyAddress { selector: selectors[i], scope: SCOPE_GLOBAL, element: ELEMENT_MAIN };
    let addresses: [_; N] = std::array::from_fn(address);
    // SAFETY: the host interface stays valid for the life of the plug-in; `addresses` outlives the call.
    unsafe { ((*host).properties_changed)(host, object, N as u32, addresses.as_ptr()) };
}

/// Announce a running-state change outside StartIO/StopIO, which the host calls with its own locks held.
fn post_running_changed() {
    extern "C" fn run(_: *mut c_void) {
        notify(DEVICE, [DEVICE_IS_RUNNING])
    }
    // SAFETY: a global queue always exists, and `run` ignores its context.
    unsafe { dispatch_async_f(dispatch_get_global_queue(QOS_CLASS_DEFAULT, 0), null_mut(), run) }
}

// MARK: - Properties

/// Where a property's value goes. Without `data` only the size is reported.
struct Reply {
    capacity: u32,
    size: *mut u32,
    data: *mut c_void,
}

impl Reply {
    fn set_size(&self, bytes: usize) {
        // SAFETY: `property` checked that `size` is not null.
        unsafe { self.size.write(bytes as u32) }
    }
    /// Reply with the plain C value `make` returns, which is only called when the value is wanted.
    fn with<T>(&self, make: impl FnOnce() -> T) -> OSStatus {
        self.set_size(size_of::<T>());
        if !self.data.is_null() {
            if (self.capacity as usize) < size_of::<T>() {
                return BAD_PROPERTY_SIZE;
            }
            // SAFETY: the caller's buffer holds at least `capacity` bytes.
            unsafe { self.data.cast::<T>().write_unaligned(make()) }
        }
        NO_ERROR
    }
    fn value<T>(&self, v: T) -> OSStatus {
        self.with(|| v)
    }
    fn flag(&self, on: bool) -> OSStatus {
        self.value(on as u32)
    }
    /// A string the caller releases.
    fn string(&self, s: &str) -> OSStatus {
        self.with(|| cf_string(s))
    }
    /// As many elements as fit.
    fn array<T>(&self, items: &[T]) -> OSStatus {
        let n = if self.data.is_null() { items.len() } else { items.len().min(self.capacity as usize / size_of::<T>()) };
        if !self.data.is_null() {
            // SAFETY: `n` elements fit in the caller's buffer, which can't overlap ours.
            unsafe { std::ptr::copy_nonoverlapping(items.as_ptr().cast::<u8>(), self.data.cast(), n * size_of::<T>()) }
        }
        self.set_size(n * size_of::<T>());
        NO_ERROR
    }
    fn ids(&self, ids: &[AudioObjectID]) -> OSStatus {
        self.array(ids)
    }
    /// In/out properties: the caller passes the value to convert in `data`.
    fn convert(&self, f: fn(f32) -> f32) -> OSStatus {
        // SAFETY: `with` has checked that `data` holds an f32.
        self.with(|| f(unsafe { self.data.cast::<f32>().read_unaligned() }))
    }
}

fn plugin_property(selector: u32, qualifier: &[u8], out: &Reply) -> OSStatus {
    match selector {
        BASE_CLASS => out.value(CLASS_OBJECT),
        CLASS => out.value(CLASS_PLUGIN),
        OWNER => out.value(OBJECT_UNKNOWN),
        OBJECT_MANUFACTURER => out.string(MANUFACTURER),
        OWNED_OBJECTS | PLUGIN_DEVICE_LIST => out.ids(&[DEVICE]),
        PLUGIN_TRANSLATE_UID => out.with(|| {
            let uid = <[u8; 8]>::try_from(qualifier).map_or(0, usize::from_ne_bytes) as CFStringRef;
            if cf_string_is(uid, DEVICE_UID) { DEVICE } else { OBJECT_UNKNOWN }
        }),
        PLUGIN_RESOURCE_BUNDLE => out.string(""),
        _ => UNKNOWN_PROPERTY,
    }
}

fn device_property(state: &State, selector: u32, scope: u32, out: &Reply) -> OSStatus {
    match selector {
        BASE_CLASS => out.value(CLASS_OBJECT),
        CLASS => out.value(CLASS_DEVICE),
        OWNER => out.value(PLUGIN),
        OBJECT_NAME => out.string(DEVICE_NAME),
        OBJECT_MANUFACTURER => out.string(MANUFACTURER),
        OWNED_OBJECTS => match scope {
            SCOPE_INPUT => out.ids(&[STREAM_INPUT]),
            SCOPE_OUTPUT => out.ids(&[STREAM_OUTPUT, VOLUME, MUTE]),
            _ => out.ids(&[STREAM_INPUT, STREAM_OUTPUT, VOLUME, MUTE]),
        },
        DEVICE_STREAMS => match scope {
            SCOPE_INPUT => out.ids(&[STREAM_INPUT]),
            SCOPE_OUTPUT => out.ids(&[STREAM_OUTPUT]),
            _ => out.ids(&[STREAM_INPUT, STREAM_OUTPUT]),
        },
        CONTROL_LIST => out.ids(&[VOLUME, MUTE]),
        DEVICE_UID_PROPERTY => out.string(DEVICE_UID),
        DEVICE_MODEL_UID_PROPERTY => out.string(DEVICE_MODEL_UID),
        DEVICE_TRANSPORT_TYPE => out.value(TRANSPORT_VIRTUAL),
        DEVICE_RELATED => out.ids(&[DEVICE]),
        DEVICE_CLOCK_DOMAIN => out.value(0u32),
        DEVICE_IS_ALIVE => out.flag(true),
        DEVICE_IS_RUNNING => out.flag(state.io_running > 0),
        // It can be the default output, but not the default input (it isn't a microphone) or the alert device.
        DEVICE_CAN_BE_DEFAULT => out.flag(scope != SCOPE_INPUT),
        DEVICE_CAN_BE_DEFAULT_SYSTEM => out.flag(false),
        LATENCY | DEVICE_SAFETY_OFFSET => out.value(0u32),
        DEVICE_NOMINAL_SAMPLE_RATE => out.value(state.sample_rate),
        DEVICE_AVAILABLE_SAMPLE_RATES => out.array(&SAMPLE_RATES.map(|r| AudioValueRange { minimum: r, maximum: r })),
        DEVICE_IS_HIDDEN => out.flag(false),
        DEVICE_ZERO_TIMESTAMP_PERIOD => out.value(RING_FRAMES as u32),
        DEVICE_STEREO_CHANNELS => out.value([1u32, 2]),
        DEVICE_CHANNEL_LAYOUT => out.value(AudioChannelLayout {
            tag: 0, // kAudioChannelLayoutTag_UseChannelDescriptions
            bitmap: 0,
            count: CHANNELS as u32,
            descriptions: LABELS.map(|label| AudioChannelDescription { label, flags: 0, coordinates: [0.0; 3] }),
        }),
        DEVICE_CONFIGURATION_APP => out.string("com.apple.audio.AudioMIDISetup"),
        _ => UNKNOWN_PROPERTY,
    }
}

fn stream_property(state: &State, object: AudioObjectID, selector: u32, out: &Reply) -> OSStatus {
    let is_input = object == STREAM_INPUT;
    match selector {
        BASE_CLASS => out.value(CLASS_OBJECT),
        CLASS => out.value(CLASS_STREAM),
        OWNER => out.value(DEVICE),
        OWNED_OBJECTS => out.ids(&[]),
        STREAM_IS_ACTIVE => out.flag(if is_input { state.input_active } else { state.output_active }),
        STREAM_DIRECTION => out.flag(is_input),
        STREAM_TERMINAL_TYPE => out.value(if is_input { TERMINAL_LINE } else { TERMINAL_SPEAKER }),
        STREAM_STARTING_CHANNEL => out.value(1u32),
        LATENCY => out.value(0u32),
        STREAM_VIRTUAL_FORMAT | STREAM_PHYSICAL_FORMAT => out.value(format(state.sample_rate)),
        STREAM_AVAILABLE_VIRTUAL_FORMATS | STREAM_AVAILABLE_PHYSICAL_FORMATS => {
            out.array(&SAMPLE_RATES.map(|r| AudioStreamRangedDescription {
                format: format(r),
                range: AudioValueRange { minimum: r, maximum: r },
            }))
        }
        _ => UNKNOWN_PROPERTY,
    }
}

fn volume_property(selector: u32, out: &Reply) -> OSStatus {
    match selector {
        BASE_CLASS => out.value(CLASS_LEVEL_CONTROL),
        CLASS => out.value(CLASS_VOLUME_CONTROL),
        OWNER => out.value(DEVICE),
        OWNED_OBJECTS => out.ids(&[]),
        CONTROL_SCOPE => out.value(SCOPE_OUTPUT),
        CONTROL_ELEMENT => out.value(ELEMENT_MAIN),
        LEVEL_SCALAR => out.value(volume()),
        LEVEL_DECIBELS => out.value(scalar_to_db(volume())),
        LEVEL_DECIBEL_RANGE => out.value(AudioValueRange { minimum: MIN_DB.into(), maximum: 0.0 }),
        LEVEL_SCALAR_TO_DECIBELS => out.convert(scalar_to_db),
        LEVEL_DECIBELS_TO_SCALAR => out.convert(db_to_scalar),
        _ => UNKNOWN_PROPERTY,
    }
}

fn mute_property(selector: u32, out: &Reply) -> OSStatus {
    match selector {
        BASE_CLASS => out.value(CLASS_BOOLEAN_CONTROL),
        CLASS => out.value(CLASS_MUTE_CONTROL),
        OWNER => out.value(DEVICE),
        OWNED_OBJECTS => out.ids(&[]),
        CONTROL_SCOPE => out.value(SCOPE_OUTPUT),
        CONTROL_ELEMENT => out.value(ELEMENT_MAIN),
        BOOLEAN_VALUE => out.value(MUTED.load(SeqCst)),
        _ => UNKNOWN_PROPERTY,
    }
}

/// One entry point for size queries (no data pointer) and reads.
fn property(object: AudioObjectID, address: *const AudioObjectPropertyAddress, qualifier: &[u8], out: &Reply) -> OSStatus {
    // SAFETY: the host passes null or a valid address.
    let Some(a) = (unsafe { address.as_ref() }) else { return ILLEGAL_OPERATION };
    if out.size.is_null() {
        return ILLEGAL_OPERATION;
    }
    match object {
        PLUGIN => plugin_property(a.selector, qualifier, out),
        DEVICE => device_property(&lock(&STATE), a.selector, a.scope, out),
        STREAM_INPUT | STREAM_OUTPUT => stream_property(&lock(&STATE), object, a.selector, out),
        VOLUME => volume_property(a.selector, out),
        MUTE => mute_property(a.selector, out),
        _ => BAD_OBJECT,
    }
}

/// The size of a property's value, or why it has none.
fn property_size(object: AudioObjectID, address: *const AudioObjectPropertyAddress) -> Result<u32, OSStatus> {
    let mut size = 0;
    match property(object, address, &[], &Reply { capacity: 0, size: &mut size, data: null_mut() }) {
        NO_ERROR => Ok(size),
        error => Err(error),
    }
}

fn settable(object: AudioObjectID, selector: u32) -> bool {
    match object {
        DEVICE => selector == DEVICE_NOMINAL_SAMPLE_RATE,
        STREAM_INPUT | STREAM_OUTPUT => {
            matches!(selector, STREAM_IS_ACTIVE | STREAM_VIRTUAL_FORMAT | STREAM_PHYSICAL_FORMAT)
        }
        VOLUME => matches!(selector, LEVEL_SCALAR | LEVEL_DECIBELS),
        MUTE => selector == BOOLEAN_VALUE,
        _ => false,
    }
}

fn request_rate(rate: f64) -> OSStatus {
    if !is_supported_rate(rate) {
        return ILLEGAL_OPERATION;
    }
    if rate == lock(&STATE).sample_rate {
        return NO_ERROR;
    }
    let host = HOST.load(SeqCst);
    if host.is_null() {
        return UNSPECIFIED;
    }
    // The rate changes in PerformDeviceConfigurationChange, when the host says it's safe.
    // SAFETY: the host interface stays valid for the life of the plug-in.
    unsafe { ((*host).request_device_configuration_change)(host, DEVICE, rate as u64, null_mut()) }
}

// MARK: - Driver interface

static INTERFACE: DriverInterface = DriverInterface {
    reserved: 0,
    query_interface,
    add_ref,
    release,
    initialize,
    create_device,
    destroy_device,
    add_device_client: device_client,
    remove_device_client: device_client,
    perform_configuration_change,
    abort_configuration_change,
    has_property,
    is_property_settable,
    get_property_data_size,
    get_property_data,
    set_property_data,
    start_io,
    stop_io,
    get_zero_time_stamp,
    will_do_io_operation,
    begin_io_operation: begin_end_io_operation,
    do_io_operation,
    end_io_operation: begin_end_io_operation,
};
static INTERFACE_POINTER: &DriverInterface = &INTERFACE;

fn driver_ref() -> DriverRef {
    (&raw const INTERFACE_POINTER).cast()
}

macro_rules! check {
    ($driver:expr) => {
        if $driver != driver_ref() {
            return BAD_OBJECT;
        }
    };
    ($driver:expr, $device:expr) => {
        if $driver != driver_ref() || $device != DEVICE {
            return BAD_OBJECT;
        }
    };
}

unsafe extern "C" fn query_interface(driver: DriverRef, uuid: CFUUIDBytes, out: *mut *const c_void) -> i32 {
    if driver != driver_ref() || out.is_null() {
        return BAD_OBJECT;
    }
    if uuid != IUNKNOWN_UUID && uuid != DRIVER_INTERFACE_UUID {
        return E_NOINTERFACE;
    }
    add_ref(driver);
    out.write(driver_ref().cast());
    NO_ERROR
}

unsafe extern "C" fn add_ref(driver: DriverRef) -> u32 {
    if driver != driver_ref() {
        return 0;
    }
    let mut s = lock(&STATE);
    s.ref_count = s.ref_count.saturating_add(1);
    s.ref_count
}

unsafe extern "C" fn release(driver: DriverRef) -> u32 {
    if driver != driver_ref() {
        return 0;
    }
    let mut s = lock(&STATE);
    s.ref_count = s.ref_count.saturating_sub(1);
    s.ref_count
}

unsafe extern "C" fn initialize(driver: DriverRef, host: *const HostInterface) -> OSStatus {
    check!(driver);
    HOST.store(host.cast_mut(), SeqCst);
    let mut tb = MachTimebaseInfo { numer: 1, denom: 1 };
    mach_timebase_info(&mut tb);
    let per_second = 1e9 * f64::from(tb.denom) / f64::from(tb.numer);
    let rate = lock(&STATE).sample_rate;
    let mut c = lock(&CLOCK);
    c.ticks_per_second = per_second;
    c.ticks_per_frame = per_second / rate;
    drop(c);
    LOG_TICKS.store((2.0 * per_second) as u64, SeqCst);
    log::open();
    log::line(format_args!("initialized"));
    NO_ERROR
}

unsafe extern "C" fn create_device(_: DriverRef, _: *const c_void, _: *const c_void, _: *mut AudioObjectID) -> OSStatus {
    UNSUPPORTED_OPERATION
}

unsafe extern "C" fn destroy_device(_: DriverRef, _: AudioObjectID) -> OSStatus {
    UNSUPPORTED_OPERATION
}

unsafe extern "C" fn device_client(driver: DriverRef, device: AudioObjectID, _: *const c_void) -> OSStatus {
    check!(driver, device);
    NO_ERROR
}

unsafe extern "C" fn perform_configuration_change(
    driver: DriverRef, device: AudioObjectID, action: u64, _: *mut c_void,
) -> OSStatus {
    check!(driver, device);
    let rate = action as f64;
    if !is_supported_rate(rate) {
        return ILLEGAL_OPERATION;
    }
    let mut s = lock(&STATE);
    let mut c = lock(&CLOCK);
    s.sample_rate = rate;
    c.ticks_per_frame = c.ticks_per_second / rate;
    NO_ERROR
}

unsafe extern "C" fn abort_configuration_change(
    driver: DriverRef, device: AudioObjectID, _: u64, _: *mut c_void,
) -> OSStatus {
    check!(driver, device);
    NO_ERROR
}

unsafe extern "C" fn has_property(
    driver: DriverRef, object: AudioObjectID, _: i32, address: *const AudioObjectPropertyAddress,
) -> u8 {
    (driver == driver_ref() && property_size(object, address).is_ok()) as u8
}

unsafe extern "C" fn is_property_settable(
    driver: DriverRef, object: AudioObjectID, _: i32, address: *const AudioObjectPropertyAddress, out: *mut u8,
) -> OSStatus {
    check!(driver);
    if address.is_null() || out.is_null() {
        return ILLEGAL_OPERATION;
    }
    if let Err(e) = property_size(object, address) {
        return e;
    }
    out.write(settable(object, (*address).selector) as u8);
    NO_ERROR
}

unsafe fn bytes<'a>(p: *const c_void, n: u32) -> &'a [u8] {
    if p.is_null() { &[] } else { std::slice::from_raw_parts(p.cast(), n as usize) }
}

unsafe extern "C" fn get_property_data_size(
    driver: DriverRef, object: AudioObjectID, _: i32, address: *const AudioObjectPropertyAddress,
    qualifier_size: u32, qualifier: *const c_void, size: *mut u32,
) -> OSStatus {
    check!(driver);
    property(object, address, bytes(qualifier, qualifier_size), &Reply { capacity: 0, size, data: null_mut() })
}

unsafe extern "C" fn get_property_data(
    driver: DriverRef, object: AudioObjectID, _: i32, address: *const AudioObjectPropertyAddress,
    qualifier_size: u32, qualifier: *const c_void, capacity: u32, size: *mut u32, data: *mut c_void,
) -> OSStatus {
    check!(driver);
    if data.is_null() {
        return ILLEGAL_OPERATION;
    }
    // Nothing is reported, not even the size, without room for the value to convert.
    let converts = |a: &AudioObjectPropertyAddress| {
        matches!(a.selector, LEVEL_SCALAR_TO_DECIBELS | LEVEL_DECIBELS_TO_SCALAR)
    };
    if object == VOLUME && address.as_ref().is_some_and(converts) && capacity < 4 {
        return BAD_PROPERTY_SIZE;
    }
    property(object, address, bytes(qualifier, qualifier_size), &Reply { capacity, size, data })
}

unsafe extern "C" fn set_property_data(
    driver: DriverRef, object: AudioObjectID, _: i32, address: *const AudioObjectPropertyAddress,
    _: u32, _: *const c_void, in_size: u32, data: *const c_void,
) -> OSStatus {
    check!(driver);
    if address.is_null() || data.is_null() {
        return ILLEGAL_OPERATION;
    }
    let selector = (*address).selector;
    let size = match property_size(object, address) {
        Ok(size) => size,
        Err(e) => return e,
    };
    if !settable(object, selector) {
        return UNSUPPORTED_OPERATION;
    }
    if in_size < size {
        return BAD_PROPERTY_SIZE;
    }
    // `data` holds a whole value of the property's type from here on.
    match object {
        DEVICE => request_rate(data.cast::<f64>().read_unaligned()),
        STREAM_INPUT | STREAM_OUTPUT if selector == STREAM_IS_ACTIVE => {
            let on = data.cast::<u32>().read_unaligned() != 0;
            let mut s = lock(&STATE);
            *(if object == STREAM_INPUT { &mut s.input_active } else { &mut s.output_active }) = on;
            drop(s);
            notify(object, [STREAM_IS_ACTIVE]);
            NO_ERROR
        }
        STREAM_INPUT | STREAM_OUTPUT => {
            let f = data.cast::<AudioStreamBasicDescription>().read_unaligned();
            if f.format_id != FORMAT_LINEAR_PCM
                || f.channels_per_frame != CHANNELS as u32
                || f.bits_per_channel != 32
                || f.format_flags & (FORMAT_FLAG_IS_FLOAT | FORMAT_FLAG_IS_NON_INTERLEAVED) != FORMAT_FLAG_IS_FLOAT
            {
                return UNSUPPORTED_FORMAT;
            }
            request_rate(f.sample_rate)
        }
        VOLUME => {
            let v = data.cast::<f32>().read_unaligned();
            if v.is_nan() {
                return ILLEGAL_OPERATION; // `clamp` lets it through, and every sample would become NaN
            }
            let s = if selector == LEVEL_SCALAR { v.clamp(0.0, 1.0) } else { db_to_scalar(v) };
            VOLUME_SCALAR.store(s.to_bits(), SeqCst);
            notify(VOLUME, [LEVEL_SCALAR, LEVEL_DECIBELS]);
            NO_ERROR
        }
        MUTE => {
            MUTED.store((data.cast::<u32>().read_unaligned() != 0) as u32, SeqCst);
            notify(MUTE, [BOOLEAN_VALUE]);
            NO_ERROR
        }
        _ => BAD_OBJECT,
    }
}

// MARK: - IO

unsafe extern "C" fn start_io(driver: DriverRef, device: AudioObjectID, client: u32) -> OSStatus {
    check!(driver, device);
    let mut s = lock(&STATE);
    let first = s.io_running == 0;
    if first {
        let mut c = lock(&CLOCK);
        c.anchor_host_time = mach_absolute_time();
        c.period_count = 0;
        c.seed = c.seed.wrapping_add(1);
        c.ticks_per_frame = c.ticks_per_second / s.sample_rate;
        drop(c);
        RING.clear();
    }
    s.io_running = s.io_running.saturating_add(1);
    let n = s.io_running;
    drop(s);
    log::line(format_args!("StartIO client {client} → {n} running{}", if first { " (new timeline)" } else { "" }));
    if first {
        post_running_changed();
    }
    NO_ERROR
}

unsafe extern "C" fn stop_io(driver: DriverRef, device: AudioObjectID, client: u32) -> OSStatus {
    check!(driver, device);
    let mut s = lock(&STATE);
    s.io_running = s.io_running.saturating_sub(1);
    let n = s.io_running;
    drop(s);
    log::line(format_args!("StopIO client {client} → {n} running"));
    if n == 0 {
        post_running_changed();
    }
    NO_ERROR
}

/// The device's clock: one zero timestamp per ring-buffer period, derived from the host clock.
unsafe extern "C" fn get_zero_time_stamp(
    driver: DriverRef, device: AudioObjectID, _: u32, sample_time: *mut f64, host_time: *mut u64, seed: *mut u64,
) -> OSStatus {
    check!(driver, device);
    let mut c = lock(&CLOCK);
    let ticks_per_period = c.ticks_per_frame * RING_FRAMES as f64;
    let now = mach_absolute_time();
    let at = |anchor: u64, period: u64| anchor.saturating_add((period as f64 * ticks_per_period) as u64);
    if ticks_per_period > 0.0 {
        while at(c.anchor_host_time, c.period_count + 1) <= now {
            c.period_count += 1;
        }
    }
    sample_time.write(c.period_count as f64 * RING_FRAMES as f64);
    host_time.write(at(c.anchor_host_time, c.period_count));
    seed.write(c.seed);
    NO_ERROR
}

unsafe extern "C" fn will_do_io_operation(
    driver: DriverRef, device: AudioObjectID, _: u32, operation: u32, will: *mut u8, in_place: *mut u8,
) -> OSStatus {
    check!(driver, device);
    if !will.is_null() {
        will.write(matches!(operation, IO_READ_INPUT | IO_WRITE_MIX) as u8);
    }
    if !in_place.is_null() {
        in_place.write(1);
    }
    NO_ERROR
}

unsafe extern "C" fn begin_end_io_operation(
    driver: DriverRef, device: AudioObjectID, _: u32, _: u32, _: u32, _: *const IOCycleInfo,
) -> OSStatus {
    check!(driver, device);
    NO_ERROR
}

unsafe extern "C" fn do_io_operation(
    driver: DriverRef, device: AudioObjectID, stream: AudioObjectID, _: u32, operation: u32, frames: u32,
    info: *const IOCycleInfo, main: *mut c_void, _: *mut c_void,
) -> OSStatus {
    check!(driver, device);
    if info.is_null() || main.is_null() {
        return ILLEGAL_OPERATION;
    }
    let samples = frames as usize * CHANNELS;
    match (operation, stream) {
        (IO_WRITE_MIX, STREAM_OUTPUT) => {
            let v = volume();
            let gain = if MUTED.load(SeqCst) != 0 { 0.0 } else { v * v };
            RING.write((*info).output_time.sample_time as i64, std::slice::from_raw_parts(main.cast(), samples), gain);
            WRITE_CALLS.fetch_add(1, SeqCst);
        }
        (IO_READ_INPUT, STREAM_INPUT) => {
            RING.read((*info).input_time.sample_time as i64, std::slice::from_raw_parts_mut(main.cast(), samples));
        }
        _ => {}
    }
    NO_ERROR
}

/// The audio between output and input, stored at its sample time modulo the length. The HAL runs a
/// device's write and read operations in order within an IO cycle, so samples aren't locked.
struct Ring {
    samples: std::cell::UnsafeCell<[f32; RING_FRAMES * CHANNELS]>,
    /// Sample time just past the last frame written. The RING_FRAMES frames before it are valid.
    end: AtomicI64,
}
// SAFETY: samples are only accessed through raw pointers, in bounds; see above for ordering.
unsafe impl Sync for Ring {}

static RING: Ring = Ring { samples: std::cell::UnsafeCell::new([0.0; RING_FRAMES * CHANNELS]), end: AtomicI64::new(0) };

impl Ring {
    /// Pointer to the frame at sample time `t`.
    fn frame(&self, t: i64) -> *mut f32 {
        let index = t.rem_euclid(RING_FRAMES as i64) as usize * CHANNELS;
        // SAFETY: `index` is a whole frame inside the array.
        unsafe { self.samples.get().cast::<f32>().add(index) }
    }

    fn clear(&self) {
        // SAFETY: the pointer covers the whole array.
        unsafe { self.samples.get().write_bytes(0, 1) };
        self.end.store(0, SeqCst);
    }

    /// Store the mixed output at its sample time. Frames skipped since the last write (output stopped and
    /// restarted) are cleared, so stale audio from an earlier lap of the ring can never be read back.
    fn write(&self, start: i64, src: &[f32], gain: f32) {
        let previous_end = self.end.load(SeqCst);
        let gap = start.saturating_sub(previous_end).clamp(0, RING_FRAMES as i64);
        for t in start - gap..start {
            // SAFETY: `frame` points at CHANNELS samples.
            unsafe { self.frame(t).write_bytes(0, CHANNELS) };
        }
        let mut t = start;
        for frame in src.chunks_exact(CHANNELS) {
            let out = frame.as_ptr();
            let dst = self.frame(t);
            for c in 0..CHANNELS {
                // SAFETY: both point at CHANNELS samples.
                unsafe { dst.add(c).write(*out.add(c) * gain) };
            }
            t += 1;
        }
        self.end.store(t.max(previous_end), SeqCst);
    }

    /// Read frames back at their sample time; anything never written (or already overwritten) reads as silence.
    fn read(&self, start: i64, dst: &mut [f32]) {
        let end = self.end.load(SeqCst);
        let frames = (dst.len() / CHANNELS) as u64;
        let mut valid = 0;
        let mut t = start;
        for out in dst.chunks_exact_mut(CHANNELS) {
            if t < end && t >= end - RING_FRAMES as i64 {
                // SAFETY: `frame` points at CHANNELS samples, outside the caller's buffer.
                unsafe { std::ptr::copy_nonoverlapping(self.frame(t), out.as_mut_ptr(), CHANNELS) };
                valid += 1;
            } else {
                out.fill(0.0);
            }
            t += 1;
        }
        READ_VALID.fetch_add(valid, SeqCst);
        READ_SILENT.fetch_add(frames - valid, SeqCst);
        // Low-rate diagnostics: where reads land relative to what has been written.
        // SAFETY: no arguments, always available.
        let now = unsafe { mach_absolute_time() };
        if now.wrapping_sub(LAST_LOG_HOST.load(SeqCst)) > LOG_TICKS.load(SeqCst) {
            LAST_LOG_HOST.store(now, SeqCst);
            let take = |n: &AtomicU64| n.swap(0, SeqCst);
            log::line(format_args!(
                "read t={start} writeEnd={end} (read − written {}) · last 2 s: {} frames with data, {} silent, {} writes",
                start - end, take(&READ_VALID), take(&READ_SILENT), take(&WRITE_CALLS)
            ));
        }
    }
}

// MARK: - Factory

/// Named in Info.plist's CFPlugInFactories.
///
/// # Safety
/// `requested_type` must be null or a valid CFUUIDRef.
#[no_mangle]
pub unsafe extern "C" fn BRIRConvolverDevice_Create(_: *const c_void, requested_type: CFUUIDRef) -> *const c_void {
    if !requested_type.is_null() && CFUUIDGetUUIDBytes(requested_type) == PLUGIN_TYPE_UUID {
        driver_ref().cast()
    } else {
        std::ptr::null()
    }
}
