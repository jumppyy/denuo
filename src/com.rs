//! Per-thread COM setup (needed by Media Foundation, WASAPI and capture).

use windows::Win32::System::Com::{CoInitializeEx, CoUninitialize, COINIT_MULTITHREADED};

pub struct ComGuard(bool);

/// Initialise COM on this thread for as long as the returned guard lives.
pub fn init() -> ComGuard {
    let ok = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) }.is_ok();
    ComGuard(ok)
}

impl Drop for ComGuard {
    fn drop(&mut self) {
        if self.0 {
            unsafe { CoUninitialize() };
        }
    }
}
