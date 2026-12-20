//! The parts of <CoreAudio/AudioServerPlugIn.h>, CoreFoundation and libdispatch the driver uses.

use std::ffi::c_void;

pub type AudioObjectID = u32;
pub type OSStatus = i32;
pub type CFStringRef = *const c_void;
pub type CFUUIDRef = *const c_void;
/// Passed by value like the C struct of 16 bytes.
#[repr(C)]
#[derive(PartialEq)]
pub struct CFUUIDBytes([u8; 16]);

const fn cc(code: &[u8; 4]) -> u32 {
    u32::from_be_bytes(*code)
}

// Results
pub const NO_ERROR: OSStatus = 0;
pub const UNSPECIFIED: OSStatus = cc(b"what") as i32;
pub const UNKNOWN_PROPERTY: OSStatus = cc(b"who?") as i32;
pub const BAD_PROPERTY_SIZE: OSStatus = cc(b"!siz") as i32;
pub const ILLEGAL_OPERATION: OSStatus = cc(b"nope") as i32;
pub const BAD_OBJECT: OSStatus = cc(b"!obj") as i32;
pub const UNSUPPORTED_OPERATION: OSStatus = cc(b"unop") as i32;
pub const UNSUPPORTED_FORMAT: OSStatus = cc(b"!dat") as i32;
pub const E_NOINTERFACE: i32 = 0x8000_0004_u32 as i32;

// Scopes and elements
pub const ELEMENT_MAIN: u32 = 0;
pub const OBJECT_UNKNOWN: AudioObjectID = 0;
pub const SCOPE_GLOBAL: u32 = cc(b"glob");
pub const SCOPE_INPUT: u32 = cc(b"inpt");
pub const SCOPE_OUTPUT: u32 = cc(b"outp");

// Classes
pub const CLASS_OBJECT: u32 = cc(b"aobj");
pub const CLASS_PLUGIN: u32 = cc(b"aplg");
pub const CLASS_DEVICE: u32 = cc(b"adev");
pub const CLASS_STREAM: u32 = cc(b"astr");
pub const CLASS_LEVEL_CONTROL: u32 = cc(b"levl");
pub const CLASS_VOLUME_CONTROL: u32 = cc(b"vlme");
pub const CLASS_BOOLEAN_CONTROL: u32 = cc(b"togl");
pub const CLASS_MUTE_CONTROL: u32 = cc(b"mute");

// Properties of any object
pub const BASE_CLASS: u32 = cc(b"bcls");
pub const CLASS: u32 = cc(b"clas");
pub const OWNER: u32 = cc(b"stdv");
pub const OBJECT_NAME: u32 = cc(b"lnam");
pub const OBJECT_MANUFACTURER: u32 = cc(b"lmak");
pub const OWNED_OBJECTS: u32 = cc(b"ownd");
pub const CONTROL_LIST: u32 = cc(b"ctrl");
pub const LATENCY: u32 = cc(b"ltnc");

// Plug-in
pub const PLUGIN_DEVICE_LIST: u32 = cc(b"dev#");
pub const PLUGIN_TRANSLATE_UID: u32 = cc(b"uidd");
pub const PLUGIN_RESOURCE_BUNDLE: u32 = cc(b"rsrc");

// Device
pub const DEVICE_CONFIGURATION_APP: u32 = cc(b"capp");
pub const DEVICE_UID_PROPERTY: u32 = cc(b"uid ");
pub const DEVICE_MODEL_UID_PROPERTY: u32 = cc(b"muid");
pub const DEVICE_TRANSPORT_TYPE: u32 = cc(b"tran");
pub const DEVICE_RELATED: u32 = cc(b"akin");
pub const DEVICE_CLOCK_DOMAIN: u32 = cc(b"clkd");
pub const DEVICE_IS_ALIVE: u32 = cc(b"livn");
pub const DEVICE_IS_RUNNING: u32 = cc(b"goin");
pub const DEVICE_CAN_BE_DEFAULT: u32 = cc(b"dflt");
pub const DEVICE_CAN_BE_DEFAULT_SYSTEM: u32 = cc(b"sflt");
pub const DEVICE_STREAMS: u32 = cc(b"stm#");
pub const DEVICE_SAFETY_OFFSET: u32 = cc(b"saft");
pub const DEVICE_NOMINAL_SAMPLE_RATE: u32 = cc(b"nsrt");
pub const DEVICE_AVAILABLE_SAMPLE_RATES: u32 = cc(b"nsr#");
pub const DEVICE_IS_HIDDEN: u32 = cc(b"hidn");
pub const DEVICE_STEREO_CHANNELS: u32 = cc(b"dch2");
pub const DEVICE_CHANNEL_LAYOUT: u32 = cc(b"srnd");
pub const DEVICE_ZERO_TIMESTAMP_PERIOD: u32 = cc(b"ring");
pub const TRANSPORT_VIRTUAL: u32 = cc(b"virt");

// Streams
pub const STREAM_IS_ACTIVE: u32 = cc(b"sact");
pub const STREAM_DIRECTION: u32 = cc(b"sdir");
pub const STREAM_TERMINAL_TYPE: u32 = cc(b"term");
pub const STREAM_STARTING_CHANNEL: u32 = cc(b"schn");
pub const STREAM_VIRTUAL_FORMAT: u32 = cc(b"sfmt");
pub const STREAM_AVAILABLE_VIRTUAL_FORMATS: u32 = cc(b"sfma");
pub const STREAM_PHYSICAL_FORMAT: u32 = cc(b"pft ");
pub const STREAM_AVAILABLE_PHYSICAL_FORMATS: u32 = cc(b"pfta");
pub const TERMINAL_LINE: u32 = cc(b"line");
pub const TERMINAL_SPEAKER: u32 = cc(b"spkr");

// Controls
pub const CONTROL_SCOPE: u32 = cc(b"cscp");
pub const CONTROL_ELEMENT: u32 = cc(b"celm");
pub const LEVEL_SCALAR: u32 = cc(b"lcsv");
pub const LEVEL_DECIBELS: u32 = cc(b"lcdv");
pub const LEVEL_DECIBEL_RANGE: u32 = cc(b"lcdr");
pub const LEVEL_SCALAR_TO_DECIBELS: u32 = cc(b"lcsd");
pub const LEVEL_DECIBELS_TO_SCALAR: u32 = cc(b"lcds");
pub const BOOLEAN_VALUE: u32 = cc(b"bcvl");

// IO operations
pub const IO_READ_INPUT: u32 = cc(b"read");
pub const IO_WRITE_MIX: u32 = cc(b"rite");

// Formats
pub const FORMAT_LINEAR_PCM: u32 = cc(b"lpcm");
pub const FORMAT_FLAG_IS_FLOAT: u32 = 1;
pub const FORMAT_FLAG_IS_PACKED: u32 = 8;
pub const FORMAT_FLAG_IS_NON_INTERLEAVED: u32 = 32;

pub const IUNKNOWN_UUID: CFUUIDBytes = CFUUIDBytes(0x00000000_0000_0000_C000_000000000046_u128.to_be_bytes());
/// kAudioServerPlugInTypeUUID
pub const PLUGIN_TYPE_UUID: CFUUIDBytes = CFUUIDBytes(0x443ABAB8_E7B3_491A_B985_BEB9187030DB_u128.to_be_bytes());
/// kAudioServerPlugInDriverInterfaceUUID
pub const DRIVER_INTERFACE_UUID: CFUUIDBytes = CFUUIDBytes(0xEEA5773D_CC43_49F1_8E00_8F96E7D23B17_u128.to_be_bytes());

#[repr(C)]
pub struct AudioObjectPropertyAddress {
    pub selector: u32,
    pub scope: u32,
    pub element: u32,
}

#[repr(C)]
pub struct AudioValueRange {
    pub minimum: f64,
    pub maximum: f64,
}

#[repr(C)]
pub struct AudioStreamBasicDescription {
    pub sample_rate: f64,
    pub format_id: u32,
    pub format_flags: u32,
    pub bytes_per_packet: u32,
    pub frames_per_packet: u32,
    pub bytes_per_frame: u32,
    pub channels_per_frame: u32,
    pub bits_per_channel: u32,
    pub reserved: u32,
}

#[repr(C)]
pub struct AudioStreamRangedDescription {
    pub format: AudioStreamBasicDescription,
    pub range: AudioValueRange,
}

#[repr(C)]
pub struct AudioChannelDescription {
    pub label: u32,
    pub flags: u32,
    pub coordinates: [f32; 3],
}

#[repr(C)]
pub struct AudioChannelLayout<const N: usize> {
    pub tag: u32,
    pub bitmap: u32,
    pub count: u32,
    pub descriptions: [AudioChannelDescription; N],
}

#[repr(C)]
pub struct AudioTimeStamp {
    pub sample_time: f64,
    pub host_time: u64,
    pub rate_scalar: f64,
    pub word_clock_time: u64,
    pub smpte_time: [u32; 6],
    pub flags: u32,
    pub reserved: u32,
}

#[repr(C)]
pub struct IOCycleInfo {
    pub cycle: u64,
    pub nominal_frames: u32,
    pub current_time: AudioTimeStamp,
    pub input_time: AudioTimeStamp,
    pub output_time: AudioTimeStamp,
    pub main_ticks_per_frame: f64,
    pub device_ticks_per_frame: f64,
}
const _: () = assert!(size_of::<AudioTimeStamp>() == 64 && size_of::<IOCycleInfo>() == 224);

#[repr(C)]
pub struct MachTimebaseInfo {
    pub numer: u32,
    pub denom: u32,
}

/// What the audio server offers the driver.
#[repr(C)]
pub struct HostInterface {
    pub properties_changed:
        unsafe extern "C" fn(*const HostInterface, AudioObjectID, u32, *const AudioObjectPropertyAddress) -> OSStatus,
    pub copy_from_storage: *const c_void,
    pub write_to_storage: *const c_void,
    pub delete_from_storage: *const c_void,
    pub request_device_configuration_change:
        unsafe extern "C" fn(*const HostInterface, AudioObjectID, u64, *mut c_void) -> OSStatus,
}

pub type DriverRef = *const *const DriverInterface;
type Address = *const AudioObjectPropertyAddress;
type Operation = unsafe extern "C" fn(DriverRef, AudioObjectID, u32, u32, u32, *const IOCycleInfo) -> OSStatus;
type Client = unsafe extern "C" fn(DriverRef, AudioObjectID, *const c_void) -> OSStatus;
type ConfigurationChange = unsafe extern "C" fn(DriverRef, AudioObjectID, u64, *mut c_void) -> OSStatus;

/// What the driver offers the audio server: AudioServerPlugInDriverInterface.
#[repr(C)]
pub struct DriverInterface {
    pub reserved: usize,
    pub query_interface: unsafe extern "C" fn(DriverRef, CFUUIDBytes, *mut *const c_void) -> i32,
    pub add_ref: unsafe extern "C" fn(DriverRef) -> u32,
    pub release: unsafe extern "C" fn(DriverRef) -> u32,
    pub initialize: unsafe extern "C" fn(DriverRef, *const HostInterface) -> OSStatus,
    pub create_device: unsafe extern "C" fn(DriverRef, *const c_void, *const c_void, *mut AudioObjectID) -> OSStatus,
    pub destroy_device: unsafe extern "C" fn(DriverRef, AudioObjectID) -> OSStatus,
    pub add_device_client: Client,
    pub remove_device_client: Client,
    pub perform_configuration_change: ConfigurationChange,
    pub abort_configuration_change: ConfigurationChange,
    pub has_property: unsafe extern "C" fn(DriverRef, AudioObjectID, i32, Address) -> u8,
    pub is_property_settable: unsafe extern "C" fn(DriverRef, AudioObjectID, i32, Address, *mut u8) -> OSStatus,
    pub get_property_data_size:
        unsafe extern "C" fn(DriverRef, AudioObjectID, i32, Address, u32, *const c_void, *mut u32) -> OSStatus,
    #[rustfmt::skip]
    pub get_property_data: unsafe extern "C" fn(
        DriverRef, AudioObjectID, i32, Address, u32, *const c_void, u32, *mut u32, *mut c_void) -> OSStatus,
    pub set_property_data:
        unsafe extern "C" fn(DriverRef, AudioObjectID, i32, Address, u32, *const c_void, u32, *const c_void) -> OSStatus,
    pub start_io: unsafe extern "C" fn(DriverRef, AudioObjectID, u32) -> OSStatus,
    pub stop_io: unsafe extern "C" fn(DriverRef, AudioObjectID, u32) -> OSStatus,
    pub get_zero_time_stamp:
        unsafe extern "C" fn(DriverRef, AudioObjectID, u32, *mut f64, *mut u64, *mut u64) -> OSStatus,
    pub will_do_io_operation: unsafe extern "C" fn(DriverRef, AudioObjectID, u32, u32, *mut u8, *mut u8) -> OSStatus,
    pub begin_io_operation: Operation,
    #[rustfmt::skip]
    pub do_io_operation: unsafe extern "C" fn(
        DriverRef, AudioObjectID, AudioObjectID, u32, u32, u32, *const IOCycleInfo, *mut c_void, *mut c_void) -> OSStatus,
    pub end_io_operation: Operation,
}

pub const QOS_CLASS_DEFAULT: isize = 0x15;
const UTF8: u32 = 0x0800_0100;

extern "C" {
    pub fn mach_absolute_time() -> u64;
    pub fn mach_timebase_info(info: *mut MachTimebaseInfo) -> i32;
    pub fn dispatch_get_global_queue(identifier: isize, flags: usize) -> *mut c_void;
    pub fn dispatch_async_f(queue: *mut c_void, context: *mut c_void, work: extern "C" fn(*mut c_void));
}

#[link(name = "CoreFoundation", kind = "framework")]
extern "C" {
    pub fn CFUUIDGetUUIDBytes(uuid: CFUUIDRef) -> CFUUIDBytes;
    fn CFStringCreateWithBytes(alloc: *const c_void, bytes: *const u8, n: isize, encoding: u32, bom: u8) -> CFStringRef;
    fn CFStringCompare(a: CFStringRef, b: CFStringRef, options: usize) -> isize;
    fn CFRelease(cf: *const c_void);
}

/// A new string the caller owns.
pub fn cf_string(s: &str) -> CFStringRef {
    // SAFETY: `s` is valid UTF-8 of the given length, and is copied.
    unsafe { CFStringCreateWithBytes(std::ptr::null(), s.as_ptr(), s.len() as isize, UTF8, 0) }
}

/// Whether `a`, which is null or a valid string, reads `b`.
pub fn cf_string_is(a: CFStringRef, b: &str) -> bool {
    if a.is_null() {
        return false;
    }
    let b = cf_string(b);
    // SAFETY: both are valid strings; `b` is ours to release.
    unsafe {
        let same = CFStringCompare(a, b, 0) == 0;
        CFRelease(b);
        same
    }
}
