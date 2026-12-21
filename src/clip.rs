//! Turns buffered packets into an MP4 file. Nothing is re-encoded: packets are
//! copied, so a one-minute clip takes about a second to save.

use std::fs::{self, File};
use std::io::{BufReader, BufWriter, Read};
use std::path::PathBuf;

use anyhow::{Context, Result};
use bytes::Bytes;
use mp4::{
    AacConfig, AudioObjectType, AvcConfig, ChannelConfig, MediaConfig, Mp4Config, Mp4Sample, Mp4Writer,
    SampleFreqIndex, TrackConfig, TrackType,
};

use crate::buffer::{nal_units, Packet, StreamInfo};
use crate::util::{AAC_FRAME, AUDIO_RATE, HNS_PER_SEC};

pub struct SaveJob {
    pub segments: Vec<PathBuf>,
    pub out: PathBuf,
    pub info: StreamInfo,
    pub sps: Vec<u8>,
    pub pps: Vec<u8>,
    /// First video keyframe of the clip (100 ns units).
    pub video_start: i64,
    /// Last packet time to include.
    pub end: i64,
}

const VIDEO_TIMESCALE: i64 = 90_000;

/// One sample waiting for the next one, so we know how long it lasts.
struct Pending {
    ts: u64,
    key: bool,
    bytes: Bytes,
}

/// Write the clip. Returns its length in seconds.
pub fn save(job: &SaveJob) -> Result<f64> {
    if let Some(dir) = job.out.parent() {
        fs::create_dir_all(dir).with_context(|| format!("creating {}", dir.display()))?;
    }
    let tmp = job.out.with_extension("mp4.part");
    let file = BufWriter::with_capacity(1 << 20, File::create(&tmp)?);

    let config = Mp4Config {
        major_brand: "isom".parse()?,
        minor_version: 512,
        compatible_brands: vec!["isom".parse()?, "iso2".parse()?, "avc1".parse()?, "mp41".parse()?],
        timescale: 1000,
    };
    let mut mp4 = Mp4Writer::write_start(file, &config)?;
    mp4.add_track(&TrackConfig {
        track_type: TrackType::Video,
        timescale: VIDEO_TIMESCALE as u32,
        language: "und".into(),
        media_conf: MediaConfig::AvcConfig(AvcConfig {
            width: job.info.width as u16,
            height: job.info.height as u16,
            seq_param_set: job.sps.clone(),
            pic_param_set: job.pps.clone(),
        }),
    })?;
    for _ in &job.info.audio_tracks {
        mp4.add_track(&TrackConfig {
            track_type: TrackType::Audio,
            timescale: AUDIO_RATE as u32,
            language: "und".into(),
            media_conf: MediaConfig::AacConfig(AacConfig {
                bitrate: job.info.audio_bitrate,
                profile: AudioObjectType::AacLowComplexity,
                freq_index: SampleFreqIndex::Freq48000,
                chan_conf: ChannelConfig::Stereo,
            }),
        })?;
    }

    let tracks = 1 + job.info.audio_tracks.len();
    let mut pending: Vec<Option<Pending>> = (0..tracks).map(|_| None).collect();
    let mut started = false;
    let mut last_video_ts = 0u64;

    for path in &job.segments {
        let Ok(f) = File::open(path) else { continue };
        let mut reader = BufReader::with_capacity(1 << 20, f);
        while let Some(p) = read_packet(&mut reader) {
            let t = p.track as usize;
            if t >= tracks || p.pts < job.video_start || p.pts > job.end {
                continue;
            }
            if t == 0 && !started {
                if !p.key {
                    continue;
                }
                started = true;
            }
            if !started {
                continue; // audio before the first video frame
            }
            let rel = p.pts - job.video_start;
            let (ts, bytes) = if t == 0 {
                let ts = (rel * VIDEO_TIMESCALE / HNS_PER_SEC) as u64;
                last_video_ts = ts;
                (ts, Bytes::from(annexb_to_avcc(&p.data)))
            } else {
                ((rel * AUDIO_RATE / HNS_PER_SEC) as u64, Bytes::from(p.data))
            };
            if let Some(prev) = pending[t].take() {
                write(&mut mp4, t, prev, ts)?;
            }
            pending[t] = Some(Pending { ts, key: p.key || t != 0, bytes });
        }
    }
    anyhow::ensure!(started, "the buffer had no video for that time range");

    // The last sample of each track gets the normal frame length.
    for (t, slot) in pending.iter_mut().enumerate() {
        if let Some(prev) = slot.take() {
            let step = if t == 0 { (VIDEO_TIMESCALE / job.info.fps as i64) as u64 } else { AAC_FRAME as u64 };
            let ts = prev.ts + step;
            write(&mut mp4, t, prev, ts)?;
        }
    }
    mp4.write_end()?;
    let mut file = mp4.into_writer();
    std::io::Write::flush(&mut file)?;
    drop(file);
    fs::rename(&tmp, &job.out)?;
    Ok(last_video_ts as f64 / VIDEO_TIMESCALE as f64)
}

fn write(mp4: &mut Mp4Writer<BufWriter<File>>, track: usize, s: Pending, next_ts: u64) -> Result<()> {
    let duration = next_ts.saturating_sub(s.ts).max(1) as u32;
    mp4.write_sample(
        track as u32 + 1,
        &Mp4Sample { start_time: s.ts, duration, rendering_offset: 0, is_sync: s.key, bytes: s.bytes },
    )?;
    Ok(())
}

/// Read one packet; None at the end of the file (or a half-written packet).
fn read_packet(r: &mut impl Read) -> Option<Packet> {
    let mut head = [0u8; 14];
    r.read_exact(&mut head).ok()?;
    let track = head[0];
    let key = head[1] != 0;
    let pts = i64::from_le_bytes(head[2..10].try_into().ok()?);
    let len = u32::from_le_bytes(head[10..14].try_into().ok()?) as usize;
    if len > 64 << 20 {
        return None; // corrupt
    }
    let mut data = vec![0u8; len];
    r.read_exact(&mut data).ok()?;
    Some(Packet { track, pts, key, data })
}

/// MP4 stores H.264 with length prefixes instead of start codes, and keeps
/// SPS/PPS in the header rather than in each frame.
fn annexb_to_avcc(data: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(data.len() + 16);
    for nal in nal_units(data) {
        if nal.is_empty() {
            continue;
        }
        if matches!(nal[0] & 0x1f, 7..=9) {
            continue; // SPS, PPS, access unit delimiter
        }
        out.extend_from_slice(&(nal.len() as u32).to_be_bytes());
        out.extend_from_slice(nal);
    }
    out
}
