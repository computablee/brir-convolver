//! Unified-logging channels. View with:
//!   log show --last 10m --predicate 'subsystem == "com.phil.brirconvolver"'
//! All values are logged as public: they're device names, rates and counters, nothing personal.

use std::ffi::{c_char, c_void, CString};
use std::sync::OnceLock;

extern "C" {
    fn os_log_create(subsystem: *const c_char, category: *const c_char) -> *mut c_void;
    fn os_log_type_enabled(log: *mut c_void, ty: u8) -> bool;
    fn _os_log_impl(dso: *const c_void, log: *mut c_void, ty: u8, format: *const c_char, buf: *const u8, size: u32);
    static __dso_handle: u8;
}

// The log stores the format string as an offset into this image, so it has to live in its own section.
#[link_section = "__TEXT,__oslogstring,cstring_literals"]
#[used]
static FORMAT: [u8; 11] = *b"%{public}s\0";

#[derive(Clone, Copy)]
pub enum Channel {
    Pipeline,
    Health,
    System,
}

fn handle(c: Channel) -> *mut c_void {
    static LOGS: OnceLock<[usize; 3]> = OnceLock::new();
    LOGS.get_or_init(|| {
        [c"pipeline", c"health", c"system"]
            // SAFETY: both strings are NUL-terminated and os_log_create copies them.
            .map(|cat| unsafe { os_log_create(c"com.phil.brirconvolver".as_ptr(), cat.as_ptr()) } as usize)
    })[c as usize] as *mut c_void
}

fn write(c: Channel, ty: u8, msg: &str) {
    let log = handle(c);
    // SAFETY: `log` came from os_log_create. The buffer follows os_log's argument encoding: one public
    // string argument (type 2, public flag 2), passed by pointer and copied before the call returns.
    unsafe {
        if !os_log_type_enabled(log, ty) {
            return;
        }
        let Ok(s) = CString::new(msg) else { return };
        let mut buf = [0u8; 12];
        buf[..4].copy_from_slice(&[0x02, 1, 0x22, 8]);
        buf[4..].copy_from_slice(&(s.as_ptr() as u64).to_ne_bytes());
        _os_log_impl((&raw const __dso_handle).cast(), log, ty, FORMAT.as_ptr().cast(), buf.as_ptr(), 12);
    }
}

pub fn notice(c: Channel, msg: &str) {
    write(c, 0x00, msg)
}
pub fn info(c: Channel, msg: &str) {
    write(c, 0x01, msg)
}
pub fn error(c: Channel, msg: &str) {
    write(c, 0x10, msg)
}
