//! Denuo: a low-RAM game clipper for Windows.
//!
//! Runs in the background with an icon in the taskbar corner. Start a game,
//! press the hotkey (F8) to save the last minute. See README.md.
//!
//! denuo.exe               start recording in the background and open the window
//! denuo.exe --background  start recording only (used when Windows starts)
//! denuo.exe --library     open the window only

// Release builds have no console window; debug builds keep one for logs.
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod aac;
mod audio;
mod buffer;
mod capture;
mod clip;
mod clips;
mod com;
mod config;
mod convert;
mod d3d;
mod detect;
mod feedback;
mod hotkey;
#[cfg(windows)]
mod library;
mod recorder;
mod timeline;
mod tray;
mod util;
mod video_encoder;

use std::path::Path;
use std::sync::mpsc;
use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::{CloseHandle, GetLastError, ERROR_ALREADY_EXISTS, HWND};
use windows::Win32::Media::MediaFoundation::{MFShutdown, MFStartup, MFSTARTUP_FULL, MF_VERSION};
use windows::Win32::System::Threading::CreateMutexW;
use windows::Win32::UI::HiDpi::{SetProcessDpiAwarenessContext, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2};
use windows::Win32::UI::Input::KeyboardAndMouse::{RegisterHotKey, UnregisterHotKey, MOD_NOREPEAT};
use windows::Win32::UI::Shell::ShellExecuteW;
use windows::Win32::UI::WindowsAndMessaging::{
    DispatchMessageW, GetMessageW, MessageBoxW, PostQuitMessage, SetTimer, TranslateMessage, MB_ICONERROR,
    MB_OK, MSG, SW_SHOWNORMAL, WM_HOTKEY, WM_TIMER,
};

use crate::buffer::{BufferSettings, Msg};
use crate::config::Config;
use crate::recorder::Session;

const HOTKEY_SAVE: i32 = 1;

fn main() {
    util::open_log();
    let mode = std::env::args().nth(1).unwrap_or_default();
    if mode == "--library" {
        #[cfg(windows)]
        if let Err(e) = library::run() {
            log!("Library window failed: {e:#}");
            message_box(&format!("Denuo couldn't open its window:\n\n{e:#}\n\nYour clips folder opens instead."));
            if let Ok((cfg, _)) = Config::load_or_create() {
                let _ = std::fs::create_dir_all(cfg.clips_dir());
                open(&cfg.clips_dir(), None);
            }
        }
        return;
    }
    if mode != "--background" {
        // Started by hand: show the window. It works even if recording can't start.
        open_library();
    }
    if let Err(e) = run() {
        log!("Denuo stopped: {e:#}");
        message_box(
            &format!("Denuo stopped:\n\n{e:#}\n\nDetails are in {}", util::log_path().display()),
        );
    }
}

/// Start another denuo.exe in the given mode.
fn spawn_self(mode: &str) -> Result<()> {
    std::process::Command::new(std::env::current_exe()?).arg(mode).spawn()?;
    Ok(())
}

fn open_library() {
    if let Err(e) = spawn_self("--library") {
        log!("Couldn't open the window: {e:#}");
    }
}

fn message_box(text: &str) {
    let wide: Vec<u16> = text.encode_utf16().chain(std::iter::once(0)).collect();
    unsafe {
        MessageBoxW(None, PCWSTR(wide.as_ptr()), w!("Denuo"), MB_OK | MB_ICONERROR);
    }
}

fn run() -> Result<()> {
    // Only one Denuo at a time.
    let mutex = unsafe { CreateMutexW(None, true, w!("Local\\DenuoSingleInstance"))? };
    if unsafe { GetLastError() } == ERROR_ALREADY_EXISTS {
        return Ok(()); // already recording in the background
    }

    unsafe {
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
    }
    let _com = com::init();
    unsafe { MFStartup(MF_VERSION, MFSTARTUP_FULL).context("Media Foundation is missing")? };

    log!("Denuo v{} starting", env!("CARGO_PKG_VERSION"));
    let (cfg, cfg_path) = Config::load_or_create()?;
    log!("Settings: {}", cfg_path.display());

    let (tx, rx) = mpsc::channel::<Msg>();
    let writer = buffer::spawn(
        BufferSettings {
            dir: cfg.buffer_dir(),
            clips_dir: cfg.clips_dir(),
            buffer_seconds: cfg.recording.buffer_minutes * 60,
            clip_seconds: cfg.recording.clip_seconds,
        },
        rx,
    )
    .with_context(|| format!("couldn't create the buffer folder {}", cfg.buffer_dir().display()))?;
    log!("Buffer folder: {}", cfg.buffer_dir().display());
    log!("Clips folder:  {}", cfg.clips_dir().display());

    let (mods, vk) = hotkey::parse(&cfg.hotkeys.save_clip)?;
    unsafe {
        RegisterHotKey(None, HOTKEY_SAVE, mods | MOD_NOREPEAT, vk).with_context(|| {
            format!(
                "the hotkey {} is already used by another program. Change save_clip in {}",
                cfg.hotkeys.save_clip,
                cfg_path.display()
            )
        })?;
        // Check for games every 2 seconds.
        SetTimer(None, 0, 2000, None);
    }

    let tray = tray::Tray::create(&cfg.hotkeys.save_clip)?;
    log!(
        "Ready. Start a game, then press {} to save the last {} seconds.",
        cfg.hotkeys.save_clip,
        cfg.recording.clip_seconds
    );

    let mut session: Option<Session> = None;
    let mut failed_window: Option<(HWND, Instant)> = None;
    let mut msg = MSG::default();
    while unsafe { GetMessageW(&mut msg, None, 0, 0) }.as_bool() {
        match msg.message {
            WM_HOTKEY if msg.wParam.0 == HOTKEY_SAVE as usize => save_clip(&tx),
            WM_TIMER if msg.hwnd.0.is_null() => check_games(&cfg, &mut session, &mut failed_window, &tx),
            tray::WM_TRAY_COMMAND => match msg.wParam.0 {
                tray::CMD_LIBRARY => open_library(),
                tray::CMD_SAVE => save_clip(&tx),
                tray::CMD_OPEN_CLIPS => {
                    let _ = std::fs::create_dir_all(cfg.clips_dir());
                    open(&cfg.clips_dir(), None);
                }
                tray::CMD_SETTINGS => open(Path::new("notepad.exe"), Some(&cfg_path)),
                tray::CMD_LOG => open(Path::new("notepad.exe"), Some(&util::log_path())),
                tray::CMD_QUIT => unsafe { PostQuitMessage(0) },
                _ => {}
            },
            _ => unsafe {
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            },
        }
    }

    log!("Quitting");
    drop(tray);
    if let Some(s) = session.take() {
        s.stop();
    }
    let _ = tx.send(Msg::Quit);
    let _ = writer.join();
    unsafe {
        let _ = UnregisterHotKey(None, HOTKEY_SAVE);
        let _ = MFShutdown();
        let _ = CloseHandle(mutex);
    }
    Ok(())
}

fn save_clip(tx: &mpsc::Sender<Msg>) {
    log!("Saving clip...");
    let _ = tx.send(Msg::Save);
}

/// Open a file or folder (or run `program` with `arg`) the way Explorer would.
fn open(target: &Path, arg: Option<&Path>) {
    let wide = |p: &Path| -> Vec<u16> {
        p.as_os_str().to_string_lossy().encode_utf16().chain(std::iter::once(0)).collect()
    };
    let t = wide(target);
    let a = arg.map(|p| {
        let quoted = format!("\"{}\"", p.display());
        quoted.encode_utf16().chain(std::iter::once(0)).collect::<Vec<u16>>()
    });
    unsafe {
        ShellExecuteW(
            None,
            w!("open"),
            PCWSTR(t.as_ptr()),
            a.as_ref().map(|v| PCWSTR(v.as_ptr())).unwrap_or(PCWSTR::null()),
            PCWSTR::null(),
            SW_SHOWNORMAL,
        );
    }
}

/// Start recording when a game comes to the front; stop when it closes.
fn check_games(
    cfg: &Config,
    session: &mut Option<Session>,
    failed_window: &mut Option<(HWND, Instant)>,
    tx: &mpsc::Sender<Msg>,
) {
    if let Some(s) = session {
        let closed = !detect::window_alive(s.game.hwnd);
        if closed || s.failed() {
            let s = session.take().unwrap();
            if closed {
                log!("{} closed. Its last minutes can still be saved until the next game starts.", s.game.exe);
            } else {
                *failed_window = Some((s.game.hwnd, Instant::now()));
            }
            tray::set_status("Denuo: waiting for a game");
            s.stop();
        }
        return;
    }
    let Some(game) = detect::foreground_game(&cfg.games) else { return };
    if let Some((hwnd, when)) = *failed_window {
        if hwnd == game.hwnd && when.elapsed() < Duration::from_secs(30) {
            return; // give a window that just failed 30 s before trying again
        }
    }
    log!("Game found: {}", game.exe);
    tray::set_status(&format!("Denuo: recording {}", game.exe.trim_end_matches(".exe")));
    *session = Some(Session::start(cfg, game, tx.clone()));
}
