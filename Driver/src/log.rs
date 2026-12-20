//! Unified logging under "com.phil.brirconvolver.device". Formats on the stack, so it can be used on the
//! IO thread.

use std::ffi::{c_char, c_void};
use std::fmt::{Arguments, Write};
use std::ptr::null_mut;
use std::sync::atomic::{AtomicPtr, Ordering::SeqCst};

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

static LOG: AtomicPtr<c_void> = AtomicPtr::new(null_mut());

pub fn open() {
    // SAFETY: both strings are NUL-terminated and copied.
    LOG.store(unsafe { os_log_create(c"com.phil.brirconvolver.device".as_ptr(), c"io".as_ptr()) }, SeqCst);
}

/// A message being built; whatever doesn't fit is dropped. Always NUL-terminated.
struct Line {
    text: [u8; 256],
    len: usize,
}

impl Write for Line {
    fn write_str(&mut self, s: &str) -> std::fmt::Result {
        for c in s.chars() {
            if self.len + c.len_utf8() >= self.text.len() {
                return Err(std::fmt::Error);
            }
            self.len += c.encode_utf8(&mut self.text[self.len..]).len();
        }
        Ok(())
    }
}

pub fn line(message: Arguments) {
    let log = LOG.load(SeqCst);
    // SAFETY: `log` came from os_log_create. The buffer follows os_log's argument encoding: one public
    // string argument (type 2, public flag 2), passed by pointer and copied before the call returns.
    unsafe {
        if log.is_null() || !os_log_type_enabled(log, 0) {
            return;
        }
        let mut line = Line { text: [0; 256], len: 0 };
        let _ = line.write_fmt(message);
        let mut buf = [0u8; 12];
        buf[..4].copy_from_slice(&[0x02, 1, 0x22, 8]);
        buf[4..].copy_from_slice(&(line.text.as_ptr() as u64).to_ne_bytes());
        _os_log_impl((&raw const __dso_handle).cast(), log, 0, FORMAT.as_ptr().cast(), buf.as_ptr(), 12);
    }
}
