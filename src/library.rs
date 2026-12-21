//! The Denuo window: browse, play, rename and delete clips. Works whether or
//! not a game is running.
//!
//! It runs as its own process (`denuo.exe --library`) and shows a page
//! (ui/library.html) in WebView2, which is part of Windows 11. Closing the
//! window ends the process, so it uses no memory while you play.

use std::borrow::Cow;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use serde::Deserialize;
use serde_json::json;
use tao::dpi::{LogicalSize, PhysicalSize};
use tao::event::{Event, WindowEvent};
use tao::event_loop::{ControlFlow, EventLoop};
use tao::platform::windows::{IconExtWindows, WindowBuilderExtWindows};
use tao::window::{Icon, Theme, WindowBuilder};
use windows::core::{w, HSTRING, PCWSTR};
use windows::Win32::Foundation::{GetLastError, ERROR_ALREADY_EXISTS};
use windows::Win32::System::Threading::CreateMutexW;
use windows::Win32::UI::Shell::{
    SHFileOperationW, FOF_ALLOWUNDO, FOF_NOCONFIRMATION, FOF_NOERRORUI, FOF_SILENT, FO_DELETE, SHFILEOPSTRUCTW,
};
use windows::Win32::UI::WindowsAndMessaging::{
    FindWindowW, IsIconic, SetForegroundWindow, ShowWindow, SW_RESTORE,
};
use wry::http::{Method, Request, Response};
use wry::{WebContext, WebViewBuilder, WebViewBuilderExtWindows};

use crate::config::Config;
use crate::{clips, com, log, tray, util};

const CLASS: PCWSTR = w!("DenuoLibraryWindow");
const PAGE: &str = include_str!("../ui/library.html");

type Reply = Response<Cow<'static, [u8]>>;

struct Paths {
    clips: PathBuf,
    thumbs: PathBuf,
    config: PathBuf,
    hotkey: String,
    clip_seconds: u32,
}

/// Show the window and stay until it's closed.
pub fn run() -> Result<()> {
    // Already open: bring it to the front.
    let mutex = unsafe { CreateMutexW(None, true, w!("Local\\DenuoLibraryWindow"))? };
    if unsafe { GetLastError() } == ERROR_ALREADY_EXISTS {
        unsafe {
            if let Ok(hwnd) = FindWindowW(CLASS, None) {
                if IsIconic(hwnd).as_bool() {
                    let _ = ShowWindow(hwnd, SW_RESTORE);
                }
                let _ = SetForegroundWindow(hwnd);
            }
        }
        return Ok(());
    }

    let (cfg, config) = Config::load_or_create()?;
    let paths = Paths {
        clips: cfg.clips_dir(),
        thumbs: util::data_dir().join("thumbs"),
        config,
        hotkey: cfg.hotkeys.save_clip.clone(),
        clip_seconds: cfg.recording.clip_seconds,
    };
    std::fs::create_dir_all(&paths.clips)
        .with_context(|| format!("couldn't create the clips folder {}", paths.clips.display()))?;
    let _ = std::fs::create_dir_all(&paths.thumbs);
    remove_old_thumbs(&paths);
    let paths: &'static Paths = Box::leak(Box::new(paths)); // lives as long as the window

    let event_loop = EventLoop::new();
    let window = WindowBuilder::new()
        .with_title("Denuo")
        .with_window_classname("DenuoLibraryWindow")
        .with_window_icon(Icon::from_resource(1, None).ok())
        .with_taskbar_icon(Icon::from_resource(1, Some(PhysicalSize::new(256, 256))).ok())
        .with_theme(Some(Theme::Dark))
        .with_background_color((15, 11, 10, 255))
        .with_inner_size(LogicalSize::new(1180.0, 760.0))
        .with_min_inner_size(LogicalSize::new(560.0, 420.0))
        .build(&event_loop)
        .context("couldn't open the window")?;

    let mut context = WebContext::new(Some(util::data_dir().join("webview")));
    let mut builder = WebViewBuilder::new_with_web_context(&mut context);
    // Lets tests/window_test.py drive the window. Off unless this is set.
    if let Some(port) = std::env::var("DENUO_TEST_PORT").ok().and_then(|p| p.parse::<u16>().ok()) {
        builder = builder.with_additional_browser_args(format!("--remote-debugging-port={port}"));
    }
    let webview = builder
        .with_background_color((15, 11, 10, 255))
        .with_asynchronous_custom_protocol("denuo".into(), move |_, request, responder| {
            // Off the window's thread, so a slow disk can't freeze it.
            std::thread::spawn(move || responder.respond(handle(paths, request)));
        })
        // The window only ever shows Denuo's own page.
        .with_navigation_handler(|url| {
            url.starts_with("http://denuo.localhost/") || url.starts_with("denuo://localhost")
        })
        .with_url("denuo://localhost/")
        .build(&window)
        .context("the window needs Microsoft Edge WebView2, which is missing on this PC")?;
    log!("Library window opened");

    event_loop.run(move |event, _, flow| {
        // Keep these alive until the window closes.
        let _ = (&webview, &context, &window, &mutex);
        *flow = ControlFlow::Wait;
        if let Event::WindowEvent { event: WindowEvent::CloseRequested, .. } = event {
            *flow = ControlFlow::Exit;
        }
    })
}

fn handle(p: &Paths, req: Request<Vec<u8>>) -> Reply {
    route(p, &req).unwrap_or_else(|e| reply(400, "text/plain; charset=utf-8", format!("{e:#}").into_bytes()))
}

fn route(p: &Paths, req: &Request<Vec<u8>>) -> Result<Reply> {
    let path = percent_decode(req.uri().path());
    let post = req.method() == Method::POST;

    if let Some(name) = path.strip_prefix("/clip/") {
        return send_clip(&clips::path_of(&p.clips, name)?, req);
    }
    if let Some(name) = path.strip_prefix("/thumb/") {
        let file = thumb_path(p, name)?;
        if post {
            anyhow::ensure!(req.body().starts_with(&[0xff, 0xd8]) && req.body().len() < 1 << 20, "not a thumbnail");
            std::fs::write(file, req.body())?;
            return Ok(ok_json(json!({})));
        }
        return Ok(match std::fs::read(file) {
            Ok(data) => reply(200, "image/jpeg", data),
            Err(_) => reply(404, "text/plain", Vec::new()),
        });
    }
    if !post {
        return Ok(match path.as_str() {
            "/" => reply(200, "text/html; charset=utf-8", PAGE.as_bytes()),
            "/api/clips" => ok_json(json!(clips::list(&p.clips))),
            "/api/status" => ok_json(json!({
                "status": tray::running_status(),
                "hotkey": p.hotkey,
                "clip_seconds": p.clip_seconds,
                "folder": p.clips.display().to_string(),
                "version": env!("CARGO_PKG_VERSION"),
            })),
            _ => reply(404, "text/plain", Vec::new()),
        });
    }

    #[derive(Deserialize, Default)]
    #[serde(default)]
    struct Body {
        name: String,
        to: String,
    }
    let body: Body = if req.body().is_empty() { Body::default() } else { serde_json::from_slice(req.body())? };
    match path.as_str() {
        "/api/rename" => {
            let name = clips::rename(&p.clips, &body.name, &body.to)?;
            return Ok(ok_json(json!({ "name": name })));
        }
        "/api/delete" => {
            let file = clips::path_of(&p.clips, &body.name)?;
            let thumb = thumb_path(p, &body.name);
            recycle(&file)?;
            if let Ok(t) = thumb {
                let _ = std::fs::remove_file(t);
            }
        }
        "/api/reveal" => {
            use std::os::windows::process::CommandExt;
            let file = clips::path_of(&p.clips, &body.name)?;
            std::process::Command::new("explorer.exe")
                .raw_arg(format!("/select,\"{}\"", file.display()))
                .spawn()?;
        }
        "/api/open-folder" => crate::open(&p.clips, None),
        "/api/settings" => crate::open(Path::new("notepad.exe"), Some(&p.config)),
        "/api/start" => crate::spawn_self("--background")?,
        _ => return Ok(reply(404, "text/plain", Vec::new())),
    }
    Ok(ok_json(json!({})))
}

fn reply(status: u16, kind: &str, body: impl Into<Cow<'static, [u8]>>) -> Reply {
    Response::builder()
        .status(status)
        .header("Content-Type", kind)
        .header("Cache-Control", "no-store")
        .body(body.into())
        .unwrap()
}

fn ok_json(v: serde_json::Value) -> Reply {
    reply(200, "application/json", v.to_string().into_bytes())
}

/// Clips are sent in pieces, so a long clip never sits in RAM as a whole.
fn send_clip(file: &Path, req: &Request<Vec<u8>>) -> Result<Reply> {
    let range = req.headers().get("range").and_then(|v| v.to_str().ok());
    let Some(c) = clips::read_chunk(file, range)? else {
        return Ok(reply(416, "text/plain", Vec::new()));
    };
    let end = c.start + c.data.len() as u64 - 1;
    Ok(Response::builder()
        .status(206)
        .header("Content-Type", "video/mp4")
        .header("Accept-Ranges", "bytes")
        .header("Content-Length", c.data.len())
        .header("Content-Range", format!("bytes {}-{end}/{}", c.start, c.total))
        .body(c.data.into())
        .unwrap())
}

/// Thumbnails are cached per name and modification time.
fn thumb_path(p: &Paths, name: &str) -> Result<PathBuf> {
    let meta = std::fs::metadata(clips::path_of(&p.clips, name)?)?;
    let secs = meta.modified()?.duration_since(std::time::UNIX_EPOCH)?.as_secs();
    Ok(p.thumbs.join(format!("{name}.{secs}.jpg")))
}

/// Forget thumbnails whose clip is gone.
fn remove_old_thumbs(p: &Paths) {
    let keep: Vec<PathBuf> = clips::list(&p.clips).iter().filter_map(|c| thumb_path(p, &c.name).ok()).collect();
    for e in std::fs::read_dir(&p.thumbs).into_iter().flatten().flatten() {
        if !keep.contains(&e.path()) {
            let _ = std::fs::remove_file(e.path());
        }
    }
}

/// Move a file to the Recycle Bin.
fn recycle(file: &Path) -> Result<()> {
    let _com = com::init();
    // This call wants a list of names that ends with two NULs.
    let from = HSTRING::from(format!("{}\0", file.display()));
    let mut op = SHFILEOPSTRUCTW {
        wFunc: FO_DELETE,
        pFrom: PCWSTR(from.as_ptr()),
        fFlags: (FOF_ALLOWUNDO | FOF_NOCONFIRMATION | FOF_NOERRORUI | FOF_SILENT).0 as u16,
        ..Default::default()
    };
    let code = unsafe { SHFileOperationW(&mut op) };
    anyhow::ensure!(code == 0 && !file.exists(), "Windows couldn't delete the clip. Is it open in another program?");
    Ok(())
}

fn percent_decode(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        let hex = (b[i] == b'%').then(|| b.get(i + 1..i + 3)).flatten();
        match hex.and_then(|h| std::str::from_utf8(h).ok()).and_then(|h| u8::from_str_radix(h, 16).ok()) {
            Some(v) => {
                out.push(v);
                i += 3;
            }
            None => {
                out.push(b[i]);
                i += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}
