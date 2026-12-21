//! Tells you a clip was saved: a Windows sound plus a notification from the
//! tray icon. (Windows hides notifications while a game is fullscreen;
//! the sound still plays.)

use windows::Win32::System::Diagnostics::Debug::MessageBeep;
use windows::Win32::UI::WindowsAndMessaging::MB_ICONASTERISK;

pub fn clip_saved(file_name: &str) {
    unsafe {
        let _ = MessageBeep(MB_ICONASTERISK);
    }
    crate::tray::notify("Clip saved", file_name);
}
