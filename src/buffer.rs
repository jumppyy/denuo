//! The disk ring buffer.
//!
//! Encoded video and audio packets are written to small files of about two
//! seconds each. Files older than the buffer length are deleted. Only the file
//! being written lives in RAM (through a 1 MB write buffer), so a 5-minute
//! buffer costs about as much memory as a 5-second one.
//!
//! File format, repeated for every packet:
//!   track u8 | keyframe u8 | pts i64 (100 ns units, little-endian) | length u32 | bytes

use std::collections::{HashMap, VecDeque};
use std::fs::{self, File};
use std::io::{BufWriter, Write};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::Receiver;
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;

use crate::clip::{self, SaveJob};
use crate::log;
use crate::util::{self, HNS_PER_SEC};

/// One encoded frame. Track 0 is video; tracks 1.. are audio.
#[derive(Debug, Clone)]
pub struct Packet {
    pub track: u8,
    pub pts: i64,
    pub key: bool,
    pub data: Vec<u8>,
}

/// Everything needed to turn buffered packets back into an MP4.
#[derive(Debug, Clone)]
pub struct StreamInfo {
    pub width: u32,
    pub height: u32,
    pub fps: u32,
    pub audio_tracks: Vec<String>,
    pub audio_bitrate: u32,
    pub game: String,
}

pub enum Msg {
    /// A new recording started; the old buffer is cleared.
    Start(StreamInfo),
    Packet(Packet),
    /// Save the last N seconds as a clip.
    Save,
    /// Recording stopped (game closed). The buffer stays so a clip can still be saved.
    Stop,
    Quit,
}

const SEGMENT_HNS: i64 = 2 * HNS_PER_SEC;
const WRITE_BUFFER: usize = 1 << 20;

struct Segment {
    index: u64,
    path: PathBuf,
    first_pts: i64,
    last_pts: i64,
    keyframes: Vec<i64>,
}

pub struct BufferSettings {
    pub dir: PathBuf,
    pub clips_dir: PathBuf,
    pub buffer_seconds: u32,
    pub clip_seconds: u32,
}

pub fn spawn(settings: BufferSettings, rx: Receiver<Msg>) -> std::io::Result<JoinHandle<()>> {
    fs::create_dir_all(&settings.dir)?;
    clear_dir(&settings.dir);
    std::thread::Builder::new()
        .name("buffer-writer".into())
        .spawn(move || Writer::new(settings).run(rx))
}

fn clear_dir(dir: &PathBuf) {
    if let Ok(entries) = fs::read_dir(dir) {
        for e in entries.flatten() {
            if e.path().extension().map(|x| x == "seg").unwrap_or(false) {
                let _ = fs::remove_file(e.path());
            }
        }
    }
}

struct Writer {
    s: BufferSettings,
    info: Option<StreamInfo>,
    sps: Option<Vec<u8>>,
    pps: Option<Vec<u8>>,
    segs: VecDeque<Segment>,
    file: Option<BufWriter<File>>,
    next_index: u64,
    last_video_pts: i64,
    /// Segments in use by a save in progress (save id -> lowest segment index).
    pins: Arc<Mutex<HashMap<u64, u64>>>,
    next_save: Arc<AtomicU64>,
}

impl Writer {
    fn new(s: BufferSettings) -> Writer {
        Writer {
            s,
            info: None,
            sps: None,
            pps: None,
            segs: VecDeque::new(),
            file: None,
            next_index: 0,
            last_video_pts: 0,
            pins: Arc::new(Mutex::new(HashMap::new())),
            next_save: Arc::new(AtomicU64::new(0)),
        }
    }

    fn run(mut self, rx: Receiver<Msg>) {
        while let Ok(msg) = rx.recv() {
            let result = match msg {
                Msg::Start(info) => {
                    self.close_file();
                    self.delete_all();
                    self.info = Some(info);
                    self.sps = None;
                    self.pps = None;
                    self.last_video_pts = 0;
                    Ok(())
                }
                Msg::Packet(p) => self.write_packet(p),
                Msg::Save => {
                    self.save();
                    Ok(())
                }
                Msg::Stop => {
                    self.close_file();
                    Ok(())
                }
                Msg::Quit => {
                    self.close_file();
                    // Give running saves a moment, then clean up.
                    for _ in 0..100 {
                        if self.pins.lock().unwrap().is_empty() {
                            break;
                        }
                        std::thread::sleep(std::time::Duration::from_millis(100));
                    }
                    self.delete_all();
                    return;
                }
            };
            if let Err(e) = result {
                log!("Buffer write failed: {e}. Is the disk full?");
            }
        }
    }

    fn write_packet(&mut self, p: Packet) -> std::io::Result<()> {
        if self.info.is_none() {
            return Ok(());
        }
        if p.track == 0 && p.key {
            for nal in nal_units(&p.data) {
                match nal.first().map(|b| b & 0x1f) {
                    Some(7) => self.sps = Some(nal.to_vec()),
                    Some(8) => self.pps = Some(nal.to_vec()),
                    _ => {}
                }
            }
            let rotate = match self.segs.back() {
                Some(seg) => self.file.is_none() || p.pts - seg.first_pts >= SEGMENT_HNS,
                None => true,
            };
            if rotate {
                self.open_segment(p.pts)?;
                self.prune();
            }
        }
        let Some(file) = self.file.as_mut() else {
            return Ok(()); // waiting for the first keyframe
        };
        file.write_all(&[p.track, p.key as u8])?;
        file.write_all(&p.pts.to_le_bytes())?;
        file.write_all(&(p.data.len() as u32).to_le_bytes())?;
        file.write_all(&p.data)?;

        let seg = self.segs.back_mut().unwrap();
        seg.last_pts = seg.last_pts.max(p.pts);
        if p.track == 0 {
            self.last_video_pts = p.pts;
            if p.key {
                seg.keyframes.push(p.pts);
            }
        }
        Ok(())
    }

    fn open_segment(&mut self, pts: i64) -> std::io::Result<()> {
        self.close_file();
        let index = self.next_index;
        self.next_index += 1;
        let path = self.s.dir.join(format!("{index:010}.seg"));
        let f = File::create(&path)?;
        self.file = Some(BufWriter::with_capacity(WRITE_BUFFER, f));
        self.segs.push_back(Segment { index, path, first_pts: pts, last_pts: pts, keyframes: Vec::new() });
        Ok(())
    }

    fn close_file(&mut self) {
        if let Some(mut f) = self.file.take() {
            let _ = f.flush();
        }
    }

    /// Delete segments older than the buffer length, unless a save is using them.
    fn prune(&mut self) {
        let keep_from = self.last_video_pts - self.s.buffer_seconds as i64 * HNS_PER_SEC;
        let min_pinned = self.pins.lock().unwrap().values().copied().min().unwrap_or(u64::MAX);
        while self.segs.len() > 1 {
            let front = self.segs.front().unwrap();
            if front.last_pts >= keep_from || front.index >= min_pinned {
                break;
            }
            let _ = fs::remove_file(&front.path);
            self.segs.pop_front();
        }
    }

    fn delete_all(&mut self) {
        for s in self.segs.drain(..) {
            let _ = fs::remove_file(&s.path);
        }
        clear_dir(&self.s.dir);
    }

    fn save(&mut self) {
        let (Some(info), Some(sps), Some(pps)) = (self.info.clone(), self.sps.clone(), self.pps.clone()) else {
            log!("Nothing recorded yet. Start a game first.");
            return;
        };
        if let Some(f) = self.file.as_mut() {
            let _ = f.flush();
        }
        let end = self.last_video_pts;
        let want = end - self.s.clip_seconds as i64 * HNS_PER_SEC;
        // Start on the last keyframe at or before the requested start.
        let all_keys = self.segs.iter().flat_map(|s| s.keyframes.iter().copied());
        let video_start = all_keys
            .clone()
            .filter(|&k| k <= want)
            .max()
            .or_else(|| all_keys.min())
            .unwrap_or(0);
        let segs: Vec<&Segment> = self.segs.iter().filter(|s| s.last_pts >= video_start).collect();
        let Some(first) = segs.first() else { return };

        let id = self.next_save.fetch_add(1, Ordering::Relaxed);
        self.pins.lock().unwrap().insert(id, first.index);

        let name = format!("{}_{}.mp4", util::safe_name(&info.game), util::timestamp_for_filename());
        let job = SaveJob {
            segments: segs.iter().map(|s| s.path.clone()).collect(),
            out: self.s.clips_dir.join(name),
            info,
            sps,
            pps,
            video_start,
            end,
        };
        let pins = self.pins.clone();
        let _ = std::thread::Builder::new().name("clip-saver".into()).spawn(move || {
            let t = std::time::Instant::now();
            match clip::save(&job) {
                Ok(secs) => {
                    log!(
                        "Saved {:.0}s clip in {:.1}s: {}",
                        secs,
                        t.elapsed().as_secs_f32(),
                        job.out.display()
                    );
                    crate::feedback::clip_saved(
                        &job.out.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default(),
                    );
                }
                Err(e) => log!("Couldn't save the clip: {e:#}"),
            }
            pins.lock().unwrap().remove(&id);
        });
    }
}

/// Split an Annex-B H.264 stream into NAL units (without start codes).
pub fn nal_units(data: &[u8]) -> impl Iterator<Item = &[u8]> {
    let mut starts = Vec::new();
    let mut i = 0;
    while i + 3 <= data.len() {
        if data[i] == 0 && data[i + 1] == 0 && data[i + 2] == 1 {
            starts.push(i + 3);
            i += 3;
        } else {
            i += 1;
        }
    }
    let mut units = Vec::with_capacity(starts.len());
    for (n, &s) in starts.iter().enumerate() {
        let mut end = if n + 1 < starts.len() { starts[n + 1] - 3 } else { data.len() };
        // Trailing zero belongs to a 4-byte start code of the next unit.
        while end > s && data[end - 1] == 0 && n + 1 < starts.len() {
            end -= 1;
        }
        units.push(&data[s..end]);
    }
    units.into_iter()
}
