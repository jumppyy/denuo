//! The icon in the taskbar corner, its right-click menu, and "Clip saved"
//! notifications.

use std::sync::atomic::{AtomicPtr, AtomicU32, Ordering};

use anyhow::{Context, Result};
use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, WPARAM};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Shell::{
    Shell_NotifyIconW, NIF_ICON, NIF_INFO, NIF_MESSAGE, NIF_TIP, NIIF_INFO, NIM_ADD, NIM_DELETE, NIM_MODIFY,
    NOTIFYICONDATAW,
};
use windows::Win32::UI::WindowsAndMessaging::*;

/// Menu commands, delivered to the main loop as `WM_TRAY_COMMAND` with the id in wParam.
pub const CMD_SAVE: usize = 1;
pub const CMD_OPEN_CLIPS: usize = 2;
pub const CMD_SETTINGS: usize = 3;
pub const CMD_LOG: usize = 4;
pub const CMD_QUIT: usize = 5;
pub const CMD_LIBRARY: usize = 6;

pub const WM_TRAY_COMMAND: u32 = WM_APP + 2;
const WM_TRAY_CALLBACK: u32 = WM_APP + 1;
const ICON_ID: u32 = 1;
const CLASS: PCWSTR = w!("DenuoTrayWindow");
const WAITING: &str = "Denuo: waiting for a game";

static TRAY_HWND: AtomicPtr<core::ffi::c_void> = AtomicPtr::new(std::ptr::null_mut());
static TASKBAR_CREATED: AtomicU32 = AtomicU32::new(0);

pub struct Tray {
    hwnd: HWND,
}

impl Tray {
    pub fn create(hotkey: &str) -> Result<Tray> {
        unsafe {
            let hinstance = GetModuleHandleW(None)?;
            let class = CLASS;
            let wc = WNDCLASSW {
                lpfnWndProc: Some(wndproc),
                hInstance: hinstance.into(),
                lpszClassName: class,
                ..Default::default()
            };
            RegisterClassW(&wc);
            TASKBAR_CREATED.store(RegisterWindowMessageW(w!("TaskbarCreated")), Ordering::Relaxed);
            let hwnd = CreateWindowExW(
                WINDOW_EX_STYLE(0),
                class,
                w!("Denuo"),
                WS_OVERLAPPED,
                0,
                0,
                0,
                0,
                None,
                None,
                Some(hinstance.into()),
                None,
            )
            .context("couldn't create the tray window")?;
            TRAY_HWND.store(hwnd.0, Ordering::Release);
            MENU_HOTKEY.with(|h| *h.borrow_mut() = hotkey.to_string());
            add_icon(hwnd);
            set_status(WAITING);
            Ok(Tray { hwnd })
        }
    }
}

impl Drop for Tray {
    fn drop(&mut self) {
        unsafe {
            let nid = base_data(self.hwnd);
            let _ = Shell_NotifyIconW(NIM_DELETE, &nid);
            let _ = DestroyWindow(self.hwnd);
        }
        TRAY_HWND.store(std::ptr::null_mut(), Ordering::Release);
    }
}

thread_local! {
    static MENU_HOTKEY: std::cell::RefCell<String> = const { std::cell::RefCell::new(String::new()) };
}

/// Change the text shown when hovering the icon. Safe from any thread.
pub fn set_status(text: &str) {
    let Some(hwnd) = hwnd() else { return };
    let mut nid = base_data(hwnd);
    nid.uFlags = NIF_TIP;
    copy_wide(&mut nid.szTip, text);
    unsafe {
        let _ = Shell_NotifyIconW(NIM_MODIFY, &nid);
        // The library window (another process) reads the status from here.
        let _ = SetWindowTextW(hwnd, &windows::core::HSTRING::from(text));
    }
}

/// What the background recorder is doing, asked from any process.
/// None when it isn't running.
pub fn running_status() -> Option<String> {
    unsafe {
        let hwnd = FindWindowW(CLASS, None).ok()?;
        let mut buf = [0u16; 256];
        let n = GetWindowTextW(hwnd, &mut buf);
        Some(crate::util::from_wide(&buf[..n.max(0) as usize]))
    }
}

/// Show a Windows notification from the tray icon. Safe from any thread.
pub fn notify(title: &str, text: &str) {
    let Some(hwnd) = hwnd() else { return };
    let mut nid = base_data(hwnd);
    nid.uFlags = NIF_INFO;
    nid.dwInfoFlags = NIIF_INFO;
    copy_wide(&mut nid.szInfoTitle, title);
    copy_wide(&mut nid.szInfo, text);
    unsafe {
        let _ = Shell_NotifyIconW(NIM_MODIFY, &nid);
    }
}

fn hwnd() -> Option<HWND> {
    let p = TRAY_HWND.load(Ordering::Acquire);
    if p.is_null() {
        None
    } else {
        Some(HWND(p))
    }
}

fn base_data(hwnd: HWND) -> NOTIFYICONDATAW {
    NOTIFYICONDATAW {
        cbSize: std::mem::size_of::<NOTIFYICONDATAW>() as u32,
        hWnd: hwnd,
        uID: ICON_ID,
        ..Default::default()
    }
}

fn copy_wide(dst: &mut [u16], s: &str) {
    let mut n = 0;
    for (d, c) in dst.iter_mut().zip(s.encode_utf16()) {
        *d = c;
        n += 1;
    }
    let end = n.min(dst.len() - 1);
    dst[end] = 0;
}

unsafe fn add_icon(hwnd: HWND) {
    let mut nid = base_data(hwnd);
    nid.uFlags = NIF_ICON | NIF_MESSAGE | NIF_TIP;
    nid.uCallbackMessage = WM_TRAY_CALLBACK;
    nid.hIcon = load_icon();
    copy_wide(&mut nid.szTip, WAITING);
    let _ = Shell_NotifyIconW(NIM_ADD, &nid);
}

/// Our icon from the exe's resources (id 1), or the standard app icon.
#[allow(clippy::manual_dangling_ptr)] // PCWSTR(1) is MAKEINTRESOURCE(1), not a real pointer
unsafe fn load_icon() -> HICON {
    let size = GetSystemMetrics(SM_CXSMICON);
    if let Ok(hinst) = GetModuleHandleW(None) {
        if let Ok(h) = LoadImageW(Some(hinst.into()), PCWSTR(1 as *const u16), IMAGE_ICON, size, size, LR_DEFAULTCOLOR) {
            return HICON(h.0);
        }
    }
    LoadIconW(None, IDI_APPLICATION).unwrap_or_default()
}

unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if msg == WM_TRAY_CALLBACK {
        let event = (lparam.0 & 0xffff) as u32;
        if event == WM_LBUTTONUP {
            let _ = PostMessageW(None, WM_TRAY_COMMAND, WPARAM(CMD_LIBRARY), LPARAM(0));
        } else if event == WM_RBUTTONUP || event == WM_CONTEXTMENU {
            show_menu(hwnd);
        }
        return LRESULT(0);
    }
    let tc = TASKBAR_CREATED.load(Ordering::Relaxed);
    if tc != 0 && msg == tc {
        // Explorer restarted: put the icon back.
        add_icon(hwnd);
        return LRESULT(0);
    }
    DefWindowProcW(hwnd, msg, wparam, lparam)
}

unsafe fn show_menu(hwnd: HWND) {
    let Ok(menu) = CreatePopupMenu() else { return };
    let hotkey = MENU_HOTKEY.with(|h| h.borrow().clone());
    let save = format!("Save clip now ({hotkey})");
    let items: [(usize, &str); 5] = [
        (CMD_LIBRARY, "Open Denuo"),
        (CMD_SAVE, &save),
        (CMD_OPEN_CLIPS, "Open clips folder"),
        (CMD_SETTINGS, "Settings (restart after editing)"),
        (CMD_LOG, "Open log"),
    ];
    for (id, text) in items {
        let wide: Vec<u16> = text.encode_utf16().chain(std::iter::once(0)).collect();
        let _ = AppendMenuW(menu, MF_STRING, id, PCWSTR(wide.as_ptr()));
    }
    let _ = AppendMenuW(menu, MF_SEPARATOR, 0, None);
    let _ = AppendMenuW(menu, MF_STRING, CMD_QUIT, w!("Quit Denuo"));

    let mut pt = POINT::default();
    let _ = GetCursorPos(&mut pt);
    // Needed so the menu closes when you click elsewhere.
    let _ = SetForegroundWindow(hwnd);
    let cmd = TrackPopupMenu(
        menu,
        TPM_RETURNCMD | TPM_RIGHTBUTTON | TPM_NONOTIFY,
        pt.x,
        pt.y,
        None,
        hwnd,
        None,
    );
    let _ = DestroyMenu(menu);
    if cmd.0 != 0 {
        // Hand the command to the main loop, which owns the settings.
        let _ = PostMessageW(None, WM_TRAY_COMMAND, WPARAM(cmd.0 as usize), LPARAM(0));
    }
}
