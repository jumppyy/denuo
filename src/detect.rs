//! Game detection: decides whether the window in front is a game.

use windows::Win32::Foundation::{CloseHandle, HWND, RECT};
use windows::Win32::Graphics::Gdi::{GetMonitorInfoW, MonitorFromWindow, MONITORINFO, MONITOR_DEFAULTTONEAREST};
use windows::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, Process32FirstW, Process32NextW, PROCESSENTRY32W, TH32CS_SNAPPROCESS,
};
use windows::Win32::System::Threading::{
    OpenProcess, QueryFullProcessImageNameW, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION,
};
use windows::Win32::UI::WindowsAndMessaging::{
    GetDesktopWindow, GetForegroundWindow, GetShellWindow, GetWindowRect, GetWindowThreadProcessId, IsIconic,
    IsWindow, IsWindowVisible,
};
use windows::core::PWSTR;

use crate::config::Games;
use crate::util::from_wide;

#[derive(Clone, Debug)]
pub struct GameWindow {
    pub hwnd: HWND,
    pub pid: u32,
    pub exe: String,
}

unsafe impl Send for GameWindow {}

/// The foreground window, if it looks like a game.
pub fn foreground_game(rules: &Games) -> Option<GameWindow> {
    unsafe {
        let hwnd = GetForegroundWindow();
        if hwnd.0.is_null() || hwnd == GetShellWindow() || hwnd == GetDesktopWindow() {
            return None;
        }
        if !IsWindowVisible(hwnd).as_bool() || IsIconic(hwnd).as_bool() {
            return None;
        }
        let mut pid = 0u32;
        GetWindowThreadProcessId(hwnd, Some(&mut pid));
        if pid == 0 || pid == std::process::id() {
            return None;
        }
        let exe = exe_name(pid)?;
        let is = |list: &Vec<String>| list.iter().any(|n| n.eq_ignore_ascii_case(&exe));
        if is(&rules.exclude) {
            return None;
        }
        if is(&rules.include) || (rules.detect_fullscreen && covers_monitor(hwnd)) {
            return Some(GameWindow { hwnd, pid, exe });
        }
        None
    }
}

pub fn window_alive(hwnd: HWND) -> bool {
    unsafe { IsWindow(Some(hwnd)).as_bool() }
}

/// True when the window fills its whole monitor (fullscreen or borderless).
fn covers_monitor(hwnd: HWND) -> bool {
    unsafe {
        let mut r = RECT::default();
        if GetWindowRect(hwnd, &mut r).is_err() {
            return false;
        }
        let mon = MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST);
        let mut info = MONITORINFO { cbSize: std::mem::size_of::<MONITORINFO>() as u32, ..Default::default() };
        if !GetMonitorInfoW(mon, &mut info).as_bool() {
            return false;
        }
        let m = info.rcMonitor;
        r.left <= m.left && r.top <= m.top && r.right >= m.right && r.bottom >= m.bottom
    }
}

/// "game.exe" for a process id.
pub fn exe_name(pid: u32) -> Option<String> {
    unsafe {
        let h = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).ok()?;
        let mut buf = [0u16; 1024];
        let mut len = buf.len() as u32;
        let ok = QueryFullProcessImageNameW(h, PROCESS_NAME_WIN32, PWSTR(buf.as_mut_ptr()), &mut len).is_ok();
        let _ = CloseHandle(h);
        if !ok {
            return None;
        }
        let full = from_wide(&buf[..len as usize]);
        full.rsplit(['\\', '/']).next().map(str::to_string)
    }
}

/// The top process with one of these names (whose parent has none of them).
/// Per-app audio of that process includes all its children.
pub fn find_root_process(names: &[&str]) -> Option<u32> {
    let mut procs: Vec<(u32, u32, String)> = Vec::new();
    unsafe {
        let snap = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0).ok()?;
        let mut e = PROCESSENTRY32W { dwSize: std::mem::size_of::<PROCESSENTRY32W>() as u32, ..Default::default() };
        if Process32FirstW(snap, &mut e).is_ok() {
            loop {
                procs.push((e.th32ProcessID, e.th32ParentProcessID, from_wide(&e.szExeFile).to_lowercase()));
                if Process32NextW(snap, &mut e).is_err() {
                    break;
                }
            }
        }
        let _ = CloseHandle(snap);
    }
    let matches = |n: &str| names.iter().any(|x| x.eq_ignore_ascii_case(n));
    procs
        .iter()
        .filter(|(_, _, n)| matches(n))
        .find(|(_, parent, _)| !procs.iter().any(|(pid, _, n)| pid == parent && matches(n)))
        .map(|(pid, _, _)| *pid)
}
