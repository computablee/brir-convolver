//! The few Accelerate (vDSP) functions the app uses, and a small owner for double-precision FFT setups.

use std::ffi::c_void;

#[repr(C)]
#[derive(Clone, Copy)]
struct Split {
    re: *mut f64,
    im: *mut f64,
}

#[link(name = "Accelerate", kind = "framework")]
extern "C" {
    fn vDSP_create_fftsetupD(log2n: usize, radix: i32) -> *mut c_void;
    fn vDSP_destroy_fftsetupD(setup: *mut c_void);
    fn vDSP_fft_zripD(setup: *mut c_void, c: *const Split, stride: isize, log2n: usize, direction: i32);
    fn vDSP_ctozD(c: *const f64, ic: isize, z: *const Split, iz: isize, n: usize);
    fn vDSP_ztocD(z: *const Split, iz: isize, c: *mut f64, ic: isize, n: usize);
}

/// In-place packed real FFT of a power-of-two length `n`. Bin 0 holds DC (real part) and Nyquist (imaginary
/// part). The forward transform scales by 2 and forward + inverse by 2n, as vDSP defines them.
pub struct RealFft {
    setup: *mut c_void,
    log2n: usize,
    pub n: usize,
}

// SAFETY: an FFT setup is read-only once created; vDSP documents sharing one between threads.
unsafe impl Send for RealFft {}
unsafe impl Sync for RealFft {}

impl RealFft {
    pub fn new(n: usize) -> Self {
        assert!(n >= 2 && n.is_power_of_two());
        let log2n = n.trailing_zeros() as usize;
        // SAFETY: plain allocation call; the result is checked.
        let setup = unsafe { vDSP_create_fftsetupD(log2n, 0) };
        assert!(!setup.is_null(), "vDSP_create_fftsetupD failed");
        RealFft { setup, log2n, n }
    }

    /// `x` (n samples) → packed spectrum (n/2 bins).
    pub fn forward(&self, x: &[f64], re: &mut [f64], im: &mut [f64]) {
        let half = self.n / 2;
        assert!(x.len() >= self.n && re.len() >= half && im.len() >= half);
        let s = Split { re: re.as_mut_ptr(), im: im.as_mut_ptr() };
        // SAFETY: lengths checked above.
        unsafe {
            vDSP_ctozD(x.as_ptr(), 2, &s, 1, half);
            vDSP_fft_zripD(self.setup, &s, 1, self.log2n, 1);
        }
    }

    /// Packed spectrum (overwritten) → `x` (n samples).
    pub fn inverse(&self, re: &mut [f64], im: &mut [f64], x: &mut [f64]) {
        let half = self.n / 2;
        assert!(x.len() >= self.n && re.len() >= half && im.len() >= half);
        let s = Split { re: re.as_mut_ptr(), im: im.as_mut_ptr() };
        // SAFETY: lengths checked above.
        unsafe {
            vDSP_fft_zripD(self.setup, &s, 1, self.log2n, -1);
            vDSP_ztocD(&s, 1, x.as_mut_ptr(), 2, half);
        }
    }
}

impl Drop for RealFft {
    fn drop(&mut self) {
        // SAFETY: created by vDSP_create_fftsetupD and destroyed once.
        unsafe { vDSP_destroy_fftsetupD(self.setup) }
    }
}
