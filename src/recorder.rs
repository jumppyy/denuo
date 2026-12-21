//! A recording session: one game, from detection until its window closes.
//! Runs a video thread (capture -> convert -> encode) and an audio thread.

use std::sync::atomic::{AtomicBool, AtomicI64, Ordering};
use std::sync::mpsc::Sender;
use std::sync::Arc;
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use anyhow::{bail, Result};
use windows::Win32::Media::{timeBeginPeriod, timeEndPeriod};

use crate::audio::{self, AudioPlan};
use crate::buffer::{Msg, StreamInfo};
use crate::capture::Capture;
use crate::config::Config;
use crate::convert::Converter;
use crate::d3d::Gpu;
use crate::detect::GameWindow;
use crate::log;
use crate::util::{now_hns, HNS_PER_SEC};
use crate::video_encoder::VideoEncoder;

pub struct Session {
    pub game: GameWindow,
    stop: Arc<AtomicBool>,
    failed: Arc<AtomicBool>,
    video: Option<JoinHandle<()>>,
    audio: Option<JoinHandle<()>>,
    tx: Sender<Msg>,
}

impl Session {
    pub fn start(cfg: &Config, game: GameWindow, tx: Sender<Msg>) -> Session {
        let stop = Arc::new(AtomicBool::new(false));
        let failed = Arc::new(AtomicBool::new(false));
        let t0 = Arc::new(AtomicI64::new(0));
        let plan = AudioPlan::new(&cfg.audio, game.pid);
        let track_names = plan.track_names.clone();
        let audio_bitrate = plan.bitrate_bps();

        let video = {
            let (cfg, game, stop, failed, t0, tx) =
                (cfg.clone(), game.clone(), stop.clone(), failed.clone(), t0.clone(), tx.clone());
            std::thread::Builder::new()
                .name("video".into())
                .spawn(move || {
                    let info = |w, h| StreamInfo {
                        width: w,
                        height: h,
                        fps: cfg.recording.fps,
                        audio_tracks: track_names.clone(),
                        audio_bitrate,
                        game: game.exe.clone(),
                    };
                    if let Err(e) = video_loop(&cfg, &game, &stop, &t0, &tx, info) {
                        log!("Video stopped: {e:#}");
                        failed.store(true, Ordering::Relaxed);
                    }
                })
                .ok()
        };
        let audio = {
            let (stop, t0, tx) = (stop.clone(), t0.clone(), tx.clone());
            std::thread::Builder::new()
                .name("audio".into())
                .spawn(move || audio::run(plan, t0, stop, tx))
                .ok()
        };
        Session { game, stop, failed, video, audio, tx }
    }

    pub fn failed(&self) -> bool {
        self.failed.load(Ordering::Relaxed)
    }

    pub fn stop(mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(h) = self.video.take() {
            let _ = h.join();
        }
        if let Some(h) = self.audio.take() {
            let _ = h.join();
        }
        let _ = self.tx.send(Msg::Stop);
    }
}

/// Output size: the game's size, shrunk to fit the configured maximum,
/// keeping its shape. Never upscaled. Always even.
fn output_size(content: (u32, u32), max_w: u32, max_h: u32) -> (u32, u32) {
    let (w, h) = (content.0.max(2) as u64, content.1.max(2) as u64);
    let scale_num_den = if w * max_h as u64 > h * max_w as u64 {
        (max_w as u64, w)
    } else {
        (max_h as u64, h)
    };
    let (num, den) = if scale_num_den.0 >= scale_num_den.1 { (1, 1) } else { scale_num_den };
    let ow = ((w * num / den) as u32).max(2) & !1;
    let oh = ((h * num / den) as u32).max(2) & !1;
    (ow, oh)
}

fn video_loop(
    cfg: &Config,
    game: &GameWindow,
    stop: &AtomicBool,
    t0: &AtomicI64,
    tx: &Sender<Msg>,
    info: impl Fn(u32, u32) -> StreamInfo,
) -> Result<()> {
    let _com = crate::com::init();
    let gpu = Gpu::new()?;
    log!("  GPU: {}", gpu.name);
    let mut cap = Capture::start(&gpu, game.hwnd, cfg.monitor_capture())?;

    // Wait for the first frame to learn the game's size.
    let waited = Instant::now();
    while !cap.poll(&gpu)? {
        if stop.load(Ordering::Relaxed) {
            return Ok(());
        }
        if waited.elapsed() > Duration::from_secs(10) {
            bail!(
                "no frames from {} after 10 s. If it stays black, set capture = \"monitor\" in config.toml.",
                game.exe
            );
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    let (_, _, content) = cap.latest().unwrap();
    let r = &cfg.recording;
    let (ow, oh) = output_size(content, r.max_width, r.max_height);
    let fps = r.fps;
    let mut conv = Converter::new(&gpu, ow, oh, fps)?;
    let mut enc = VideoEncoder::new(&gpu, ow, oh, fps, r.bitrate_mbps * 1_000_000)?;
    log!(
        "  Recording {}x{} at {}fps, {} Mbps, with {}",
        ow,
        oh,
        fps,
        r.bitrate_mbps,
        enc.name
    );

    let _ = tx.send(Msg::Start(info(ow, oh)));
    let start = now_hns();
    t0.store(start, Ordering::Release);

    let frame_hns = HNS_PER_SEC as f64 / fps as f64;
    let mut i: i64 = 0;
    unsafe { timeBeginPeriod(1) };
    let result = (|| -> Result<()> {
        while !stop.load(Ordering::Relaxed) {
            let target = start + (i as f64 * frame_hns) as i64;
            let now = now_hns();
            if target > now {
                // Timestamps come from the frame grid, not the wake-up time,
                // so ~1 ms of sleep jitter doesn't matter. No busy-waiting.
                std::thread::sleep(Duration::from_nanos(((target - now) * 100) as u64));
            } else if now - target > 4 * frame_hns as i64 {
                // We fell behind (PC very busy): skip ahead instead of piling up.
                i = ((now - start) as f64 / frame_hns) as i64 + 1;
                continue;
            }

            cap.poll(&gpu)?;
            let (tex, size, content) = cap.latest().unwrap();
            let nv12 = conv.convert(tex, size, content)?;
            let pts = (i as f64 * frame_hns) as i64;
            for p in enc.encode(&nv12, pts, frame_hns as i64)? {
                let _ = tx.send(Msg::Packet(p));
            }
            i += 1;
        }
        Ok(())
    })();
    unsafe { timeEndPeriod(1) };
    result
}

#[cfg(test)]
mod tests {
    use super::output_size;

    #[test]
    fn sizes() {
        assert_eq!(output_size((3840, 2160), 2560, 1440), (2560, 1440));
        assert_eq!(output_size((1920, 1080), 2560, 1440), (1920, 1080));
        assert_eq!(output_size((3440, 1440), 2560, 1440), (2560, 1070));
        assert_eq!(output_size((1281, 721), 2560, 1440), (1280, 720));
    }
}
