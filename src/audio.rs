//! Audio capture (WASAPI) for up to four sources, mixed and encoded to AAC.
//!
//! Tracks in every clip, in order:
//!   1. Mix (what plays by default everywhere): desktop + microphone
//!   2. Game only            (per-app loopback of the game process)
//!   3. Desktop              (everything you hear)
//!   4. Microphone
//!   5. Discord              (per-app loopback of Discord)
//!
//! Disabled sources are left out.
//!
//! Every source is placed on one timeline counted in samples since recording
//! started. Gaps (Windows sends nothing while a source is silent) are filled
//! with silence, so tracks never drift apart.

use std::sync::atomic::{AtomicBool, AtomicI64, Ordering};
use std::sync::mpsc::Sender;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use anyhow::{Context, Result};
use windows::core::{implement, Interface, HRESULT};
use windows::Win32::Foundation::{CloseHandle, HANDLE};
use windows::Win32::Media::Audio::*;
use windows::Win32::Media::KernelStreaming::WAVE_FORMAT_EXTENSIBLE;
use windows::Win32::Media::Multimedia::{KSDATAFORMAT_SUBTYPE_IEEE_FLOAT, WAVE_FORMAT_IEEE_FLOAT};
use windows::Win32::System::Com::StructuredStorage::PROPVARIANT;
use windows::Win32::System::Com::{CoCreateInstance, CoTaskMemFree, BLOB, CLSCTX_ALL};
use windows::Win32::System::Threading::CreateEventW;
use windows::Win32::System::Variant::VT_BLOB;

use crate::aac::AacEncoder;
use crate::buffer::{Msg, Packet};
use crate::config;
use crate::timeline::{Timeline, LATENCY};
use crate::log;
use crate::util::{now_hns, AAC_FRAME, AUDIO_RATE, HNS_PER_SEC};


#[derive(Clone, Copy, Debug, PartialEq)]
enum Kind {
    Game(u32),
    Desktop,
    Mic,
    Discord,
}

pub struct AudioPlan {
    kinds: Vec<Kind>,
    pub track_names: Vec<String>,
    bitrate_kbps: u32,
}

impl AudioPlan {
    pub fn new(cfg: &config::Audio, game_pid: u32) -> AudioPlan {
        let mut kinds = Vec::new();
        if cfg.game {
            kinds.push(Kind::Game(game_pid));
        }
        if cfg.desktop {
            kinds.push(Kind::Desktop);
        }
        if cfg.microphone {
            kinds.push(Kind::Mic);
        }
        if cfg.discord {
            kinds.push(Kind::Discord);
        }
        let mut track_names = Vec::new();
        if !kinds.is_empty() {
            track_names.push("Mix".to_string());
            for k in &kinds {
                track_names.push(
                    match k {
                        Kind::Game(_) => "Game",
                        Kind::Desktop => "Desktop",
                        Kind::Mic => "Microphone",
                        Kind::Discord => "Discord",
                    }
                    .to_string(),
                );
            }
        }
        AudioPlan { kinds, track_names, bitrate_kbps: cfg.bitrate_kbps }
    }

    pub fn bitrate_bps(&self) -> u32 {
        self.bitrate_kbps * 1000
    }
}

/// Run the audio side of a recording until `stop` is set. `t0` is the shared
/// start time; it's 0 until the first video frame arrives.
pub fn run(plan: AudioPlan, t0: Arc<AtomicI64>, stop: Arc<AtomicBool>, tx: Sender<Msg>) {
    if plan.kinds.is_empty() {
        return;
    }
    if let Err(e) = run_inner(plan, t0, stop, tx) {
        log!("Audio stopped: {e:#}");
    }
}

fn run_inner(plan: AudioPlan, t0: Arc<AtomicI64>, stop: Arc<AtomicBool>, tx: Sender<Msg>) -> Result<()> {
    let _com = crate::com::init();

    let mut sources: Vec<Option<Source>> = plan
        .kinds
        .iter()
        .map(|k| match Source::open(*k) {
            Ok(s) => Some(s),
            Err(e) => {
                log!("  {} audio unavailable: {e:#}", name(*k));
                None
            }
        })
        .collect();

    let mut encoders = Vec::new();
    for i in 0..plan.track_names.len() {
        encoders.push(AacEncoder::new(i as u8 + 1, plan.bitrate_kbps)?);
    }

    // The mix track: desktop already contains game and Discord audio.
    let has_desktop = plan.kinds.contains(&Kind::Desktop);
    let mix_from: Vec<usize> = plan
        .kinds
        .iter()
        .enumerate()
        .filter(|(_, k)| if has_desktop { matches!(k, Kind::Desktop | Kind::Mic) } else { true })
        .map(|(i, _)| i)
        .collect();

    // Wait for video to start the clock, throwing early audio away.
    let start = loop {
        if stop.load(Ordering::Relaxed) {
            return Ok(());
        }
        let t = t0.load(Ordering::Acquire);
        for s in sources.iter_mut().flatten() {
            s.poll(None);
        }
        if t != 0 {
            break t;
        }
        std::thread::sleep(Duration::from_millis(10));
    };

    let mut frame: i64 = 0;
    let mut block = vec![0i16; (AAC_FRAME * 2) as usize];
    let mut mix = vec![0i32; (AAC_FRAME * 2) as usize];
    let mut mix16 = vec![0i16; (AAC_FRAME * 2) as usize];

    while !stop.load(Ordering::Relaxed) {
        std::thread::sleep(Duration::from_millis(10));
        let now_idx = (now_hns() - start) * AUDIO_RATE / HNS_PER_SEC;
        for s in sources.iter_mut().flatten() {
            s.poll(Some(now_idx));
        }

        while (frame + 1) * AAC_FRAME + LATENCY <= now_idx {
            let pts = frame * AAC_FRAME * HNS_PER_SEC / AUDIO_RATE;
            mix.iter_mut().for_each(|v| *v = 0);
            let mut packets: Vec<Packet> = Vec::new();
            for (i, slot) in sources.iter_mut().enumerate() {
                match slot {
                    Some(s) => s.timeline.take(frame * AAC_FRAME, &mut block),
                    None => block.iter_mut().for_each(|v| *v = 0),
                }
                if mix_from.contains(&i) {
                    for (m, &b) in mix.iter_mut().zip(block.iter()) {
                        *m += b as i32;
                    }
                }
                packets.extend(encoders[i + 1].encode(&block, pts)?);
            }
            for (o, &m) in mix16.iter_mut().zip(mix.iter()) {
                *o = m.clamp(i16::MIN as i32, i16::MAX as i32) as i16;
            }
            packets.extend(encoders[0].encode(&mix16, pts)?);
            for p in packets {
                let _ = tx.send(Msg::Packet(p));
            }
            frame += 1;
        }
    }
    Ok(())
}

fn name(k: Kind) -> &'static str {
    match k {
        Kind::Game(_) => "Game",
        Kind::Desktop => "Desktop",
        Kind::Mic => "Microphone",
        Kind::Discord => "Discord",
    }
}

/// The format Windows hands us.
#[derive(Clone, Copy)]
struct InFormat {
    channels: usize,
    rate: u32,
    float: bool,
    bits: u16,
}

const WANT: InFormat = InFormat { channels: 2, rate: AUDIO_RATE as u32, float: false, bits: 16 };

struct Source {
    _client: IAudioClient,
    capture: IAudioCaptureClient,
    event: Option<HANDLE>,
    fmt: InFormat,
    timeline: Timeline,
    // Resampler state (only used when the device isn't 48 kHz).
    res_pos: f64,
    res_last: (f32, f32),
}

unsafe impl Send for Source {}

impl Drop for Source {
    fn drop(&mut self) {
        unsafe {
            let _ = self._client.Stop();
            if let Some(h) = self.event.take() {
                let _ = CloseHandle(h);
            }
        }
    }
}

impl Source {
    fn open(kind: Kind) -> Result<Source> {
        let (client, fmt, event) = match kind {
            Kind::Desktop => open_endpoint(true)?,
            Kind::Mic => open_endpoint(false)?,
            Kind::Game(pid) => open_process(pid)?,
            Kind::Discord => {
                let pid = crate::detect::find_root_process(&["discord.exe", "discordptb.exe", "discordcanary.exe"])
                    .context("Discord isn't running")?;
                open_process(pid)?
            }
        };
        let capture: IAudioCaptureClient = unsafe { client.GetService()? };
        unsafe { client.Start()? };
        Ok(Source {
            _client: client,
            capture,
            event,
            fmt,
            timeline: Timeline::default(),
            res_pos: 0.0,
            res_last: (0.0, 0.0),
        })
    }

    /// Read everything Windows has. `now` is the current sample number, or
    /// None to just throw the data away (before recording starts).
    fn poll(&mut self, now: Option<i64>) {
        loop {
            let size = unsafe { self.capture.GetNextPacketSize() }.unwrap_or(0);
            if size == 0 {
                break;
            }
            let mut data = std::ptr::null_mut();
            let mut frames = 0u32;
            let mut flags = 0u32;
            if unsafe { self.capture.GetBuffer(&mut data, &mut frames, &mut flags, None, None) }.is_err() {
                break;
            }
            let silent = flags & AUDCLNT_BUFFERFLAGS_SILENT.0 as u32 != 0;
            let stereo = if now.is_some() { self.convert(data, frames as usize, silent) } else { Vec::new() };
            unsafe {
                let _ = self.capture.ReleaseBuffer(frames);
            }
            if let Some(now) = now {
                self.timeline.place(stereo, now);
            }
        }
    }

    /// Any format -> stereo, 16-bit, 48 kHz.
    fn convert(&mut self, data: *mut u8, frames: usize, silent: bool) -> Vec<i16> {
        let f = self.fmt;
        if silent || data.is_null() {
            let out_frames = (frames as u64 * AUDIO_RATE as u64 / f.rate as u64) as usize;
            return vec![0; out_frames * 2];
        }
        if f.channels == 2 && f.rate == AUDIO_RATE as u32 && !f.float && f.bits == 16 {
            let s = unsafe { std::slice::from_raw_parts(data as *const i16, frames * 2) };
            return s.to_vec();
        }
        // Read as float stereo first.
        let mut lr: Vec<(f32, f32)> = Vec::with_capacity(frames);
        for i in 0..frames {
            let get = |ch: usize| -> f32 {
                let idx = i * f.channels + ch.min(f.channels - 1);
                unsafe {
                    match (f.float, f.bits) {
                        (true, 32) => *(data as *const f32).add(idx),
                        (false, 16) => *(data as *const i16).add(idx) as f32 / 32768.0,
                        (false, 32) => *(data as *const i32).add(idx) as f32 / 2147483648.0,
                        (false, 24) => {
                            let p = data.add(idx * 3);
                            let v = ((*p as i32) << 8 | (*p.add(1) as i32) << 16 | (*p.add(2) as i32) << 24) >> 8;
                            v as f32 / 8388608.0
                        }
                        _ => 0.0,
                    }
                }
            };
            lr.push((get(0), get(1)));
        }
        // Resample (linear) when the device isn't 48 kHz.
        let lr = if f.rate == AUDIO_RATE as u32 {
            lr
        } else {
            let step = f.rate as f64 / AUDIO_RATE as f64;
            let mut out = Vec::new();
            let mut pos = self.res_pos;
            while pos < lr.len() as f64 {
                let i = pos.floor() as isize;
                let frac = (pos - i as f64) as f32;
                let a = if i <= 0 { self.res_last } else { lr[i as usize - 1] };
                let b = lr[i.max(0) as usize];
                out.push((a.0 + (b.0 - a.0) * frac, a.1 + (b.1 - a.1) * frac));
                pos += step;
            }
            self.res_pos = pos - lr.len() as f64;
            self.res_last = *lr.last().unwrap_or(&self.res_last);
            out
        };
        lr.iter()
            .flat_map(|&(l, r)| [to_i16(l), to_i16(r)])
            .collect()
    }
}

fn to_i16(v: f32) -> i16 {
    (v.clamp(-1.0, 1.0) * 32767.0) as i16
}

fn want_waveformat() -> WAVEFORMATEX {
    WAVEFORMATEX {
        wFormatTag: WAVE_FORMAT_PCM as u16,
        nChannels: 2,
        nSamplesPerSec: AUDIO_RATE as u32,
        nAvgBytesPerSec: AUDIO_RATE as u32 * 4,
        nBlockAlign: 4,
        wBitsPerSample: 16,
        cbSize: 0,
    }
}

/// 200 ms of buffering inside Windows.
const WASAPI_BUFFER_HNS: i64 = 2_000_000;

/// Default speakers (loopback = what you hear) or default microphone.
fn open_endpoint(loopback: bool) -> Result<(IAudioClient, InFormat, Option<HANDLE>)> {
    let activate = || -> Result<IAudioClient> {
        unsafe {
            let en: IMMDeviceEnumerator = CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)?;
            let flow = if loopback { eRender } else { eCapture };
            let dev = en.GetDefaultAudioEndpoint(flow, eConsole).context("no default audio device")?;
            Ok(dev.Activate(CLSCTX_ALL, None)?)
        }
    };
    let base = if loopback { AUDCLNT_STREAMFLAGS_LOOPBACK } else { 0 };

    // First choice: let Windows convert to our format.
    let client = activate()?;
    let want = want_waveformat();
    let flags = base | AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM | AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY;
    if unsafe { client.Initialize(AUDCLNT_SHAREMODE_SHARED, flags, WASAPI_BUFFER_HNS, 0, &want, None) }.is_ok() {
        return Ok((client, WANT, None));
    }

    // Fallback: take the device's own format and convert it ourselves.
    let client = activate()?;
    unsafe {
        let mix = client.GetMixFormat()?;
        let fmt = parse_format(mix);
        let res = client.Initialize(AUDCLNT_SHAREMODE_SHARED, base, WASAPI_BUFFER_HNS, 0, mix, None);
        CoTaskMemFree(Some(mix as *const _));
        res.context("couldn't open the audio device")?;
        Ok((client, fmt, None))
    }
}

unsafe fn parse_format(p: *const WAVEFORMATEX) -> InFormat {
    let w = std::ptr::read_unaligned(p);
    let tag = w.wFormatTag as u32;
    let mut float = tag == WAVE_FORMAT_IEEE_FLOAT;
    if tag == WAVE_FORMAT_EXTENSIBLE {
        let ext = std::ptr::read_unaligned(p as *const WAVEFORMATEXTENSIBLE);
        let sub = ext.SubFormat;
        float = sub == KSDATAFORMAT_SUBTYPE_IEEE_FLOAT;
    }
    InFormat {
        channels: (w.nChannels as usize).max(1),
        rate: w.nSamplesPerSec.max(1),
        float,
        bits: w.wBitsPerSample,
    }
}

#[implement(IActivateAudioInterfaceCompletionHandler)]
struct Activated(Mutex<Option<std::sync::mpsc::Sender<()>>>);

impl IActivateAudioInterfaceCompletionHandler_Impl for Activated_Impl {
    fn ActivateCompleted(
        &self,
        _op: windows::core::Ref<'_, IActivateAudioInterfaceAsyncOperation>,
    ) -> windows::core::Result<()> {
        if let Some(tx) = self.0.lock().unwrap().take() {
            let _ = tx.send(());
        }
        Ok(())
    }
}

/// Audio from one program and its child processes only
/// (Windows 10 build 20348 or newer).
fn open_process(pid: u32) -> Result<(IAudioClient, InFormat, Option<HANDLE>)> {
    unsafe {
        let mut params = AUDIOCLIENT_ACTIVATION_PARAMS {
            ActivationType: AUDIOCLIENT_ACTIVATION_TYPE_PROCESS_LOOPBACK,
            Anonymous: AUDIOCLIENT_ACTIVATION_PARAMS_0 {
                ProcessLoopbackParams: AUDIOCLIENT_PROCESS_LOOPBACK_PARAMS {
                    TargetProcessId: pid,
                    ProcessLoopbackMode: PROCESS_LOOPBACK_MODE_INCLUDE_TARGET_PROCESS_TREE,
                },
            },
        };
        let mut pv = PROPVARIANT::default();
        {
            let inner = &mut *pv.Anonymous.Anonymous;
            inner.vt = VT_BLOB;
            inner.Anonymous.blob = BLOB {
                cbSize: std::mem::size_of::<AUDIOCLIENT_ACTIVATION_PARAMS>() as u32,
                pBlobData: &mut params as *mut _ as *mut u8,
            };
        }
        let (tx, rx) = std::sync::mpsc::channel();
        let handler: IActivateAudioInterfaceCompletionHandler = Activated(Mutex::new(Some(tx))).into();
        let op = ActivateAudioInterfaceAsync(
            VIRTUAL_AUDIO_DEVICE_PROCESS_LOOPBACK,
            &IAudioClient::IID,
            Some(&pv),
            &handler,
        )
        .context("per-app audio needs Windows 10 build 20348 or newer")?;
        rx.recv_timeout(Duration::from_secs(5)).context("Windows didn't answer the audio request")?;

        let mut hr = HRESULT(0);
        let mut unknown = None;
        op.GetActivateResult(&mut hr, &mut unknown)?;
        hr.ok().context("per-app audio was refused")?;
        let client: IAudioClient = unknown.context("no audio client")?.cast()?;

        let want = want_waveformat();
        client
            .Initialize(
                AUDCLNT_SHAREMODE_SHARED,
                AUDCLNT_STREAMFLAGS_LOOPBACK | AUDCLNT_STREAMFLAGS_EVENTCALLBACK,
                WASAPI_BUFFER_HNS,
                0,
                &want,
                None,
            )
            .context("couldn't start per-app audio")?;
        // Required by this mode; we poll instead of waiting on it.
        let event = CreateEventW(None, false, false, None)?;
        client.SetEventHandle(event)?;
        Ok((client, WANT, Some(event)))
    }
}
