//! Timer-resolution guard.
//!
//! On Windows the default timer tick is ~15.6 ms, so `sleep_until` wakes up to
//! a tick late. That lateness would be charged to request latency. Requesting
//! 1 ms resolution for the lifetime of a run removes most of it. No-op elsewhere.

pub struct HighResTimer;

#[cfg(windows)]
mod imp {
    #[link(name = "winmm")]
    extern "system" {
        fn timeBeginPeriod(ms: u32) -> u32;
        fn timeEndPeriod(ms: u32) -> u32;
    }
    pub fn begin() {
        unsafe { timeBeginPeriod(1) };
    }
    pub fn end() {
        unsafe { timeEndPeriod(1) };
    }
}

#[cfg(not(windows))]
mod imp {
    pub fn begin() {}
    pub fn end() {}
}

impl HighResTimer {
    pub fn acquire() -> Self {
        imp::begin();
        HighResTimer
    }
}

impl Drop for HighResTimer {
    fn drop(&mut self) {
        imp::end();
    }
}
