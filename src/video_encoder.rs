//! Hardware H.264 encoding through Media Foundation.
//! NVIDIA (NVENC), AMD (AMF) and Intel (QuickSync) all ship a Media Foundation
//! encoder with their drivers, so this one file covers all three.

use std::mem::ManuallyDrop;

use anyhow::{bail, Context, Result};
use windows::core::{Interface, GUID, PWSTR};
use windows::Win32::System::Variant::{VARIANT, VARIANT_0, VARIANT_0_0, VARIANT_0_0_0, VT_UI4};
use windows::Win32::Graphics::Direct3D11::ID3D11Texture2D;
use windows::Win32::Media::MediaFoundation::*;
use windows::Win32::System::Com::CoTaskMemFree;

use crate::buffer::Packet;
use crate::d3d::Gpu;
use crate::log;

pub struct VideoEncoder {
    transform: IMFTransform,
    events: Option<IMFMediaEventGenerator>,
    _manager: IMFDXGIDeviceManager,
    need_input: u32,
    provides_samples: bool,
    out_size: u32,
    pub name: String,
}

unsafe impl Send for VideoEncoder {}

impl VideoEncoder {
    pub fn new(gpu: &Gpu, w: u32, h: u32, fps: u32, bitrate_bps: u32) -> Result<VideoEncoder> {
        let (activate, name) = find_encoder(gpu)?;
        let transform: IMFTransform = unsafe { activate.ActivateObject()? };

        // Hardware encoders run asynchronously and must be unlocked first.
        let attrs = unsafe { transform.GetAttributes()? };
        let is_async = unsafe { attrs.GetUINT32(&MF_TRANSFORM_ASYNC).unwrap_or(0) } != 0;
        unsafe {
            if is_async {
                attrs.SetUINT32(&MF_TRANSFORM_ASYNC_UNLOCK, 1)?;
            }
            let _ = attrs.SetUINT32(&MF_LOW_LATENCY, 1);
        }

        // Hand the encoder our GPU so frames never leave video memory.
        let mut token = 0u32;
        let mut manager = None;
        unsafe { MFCreateDXGIDeviceManager(&mut token, &mut manager)? };
        let manager: IMFDXGIDeviceManager = manager.context("no DXGI device manager")?;
        unsafe {
            manager.ResetDevice(&gpu.device, token)?;
            transform
                .ProcessMessage(MFT_MESSAGE_SET_D3D_MANAGER, manager.as_raw() as usize)
                .context("The GPU encoder refused our Direct3D device")?;
        }

        set_codec_options(&transform, fps, bitrate_bps);

        unsafe {
            // Encoders want the output type before the input type.
            let out = MFCreateMediaType()?;
            out.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)?;
            out.SetGUID(&MF_MT_SUBTYPE, &MFVideoFormat_H264)?;
            out.SetUINT32(&MF_MT_AVG_BITRATE, bitrate_bps)?;
            out.SetUINT64(&MF_MT_FRAME_SIZE, pack(w, h))?;
            out.SetUINT64(&MF_MT_FRAME_RATE, pack(fps, 1))?;
            out.SetUINT64(&MF_MT_PIXEL_ASPECT_RATIO, pack(1, 1))?;
            out.SetUINT32(&MF_MT_INTERLACE_MODE, MFVideoInterlace_Progressive.0 as u32)?;
            out.SetUINT32(&MF_MT_MPEG2_PROFILE, eAVEncH264VProfile_High.0 as u32)?;
            transform
                .SetOutputType(0, &out, 0)
                .with_context(|| format!("{name} doesn't support {w}x{h} at {fps}fps"))?;

            let inp = MFCreateMediaType()?;
            inp.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)?;
            inp.SetGUID(&MF_MT_SUBTYPE, &MFVideoFormat_NV12)?;
            inp.SetUINT64(&MF_MT_FRAME_SIZE, pack(w, h))?;
            inp.SetUINT64(&MF_MT_FRAME_RATE, pack(fps, 1))?;
            inp.SetUINT64(&MF_MT_PIXEL_ASPECT_RATIO, pack(1, 1))?;
            inp.SetUINT32(&MF_MT_INTERLACE_MODE, MFVideoInterlace_Progressive.0 as u32)?;
            transform.SetInputType(0, &inp, 0).context("encoder refused NV12 input")?;

            let info = transform.GetOutputStreamInfo(0)?;
            let provides_samples = info.dwFlags
                & (MFT_OUTPUT_STREAM_PROVIDES_SAMPLES.0 | MFT_OUTPUT_STREAM_CAN_PROVIDE_SAMPLES.0) as u32
                != 0;

            transform.ProcessMessage(MFT_MESSAGE_COMMAND_FLUSH, 0)?;
            transform.ProcessMessage(MFT_MESSAGE_NOTIFY_BEGIN_STREAMING, 0)?;
            transform.ProcessMessage(MFT_MESSAGE_NOTIFY_START_OF_STREAM, 0)?;

            let events = if is_async { Some(transform.cast::<IMFMediaEventGenerator>()?) } else { None };
            Ok(VideoEncoder {
                transform,
                events,
                _manager: manager,
                need_input: 0,
                provides_samples,
                out_size: info.cbSize.max(1 << 20),
                name,
            })
        }
    }

    /// Encode one NV12 frame. Returns any finished packets (often one per call).
    pub fn encode(&mut self, frame: &ID3D11Texture2D, pts: i64, dur: i64) -> Result<Vec<Packet>> {
        let sample = unsafe {
            let buffer = MFCreateDXGISurfaceBuffer(&ID3D11Texture2D::IID, frame, 0, false)?;
            let len = buffer.cast::<IMF2DBuffer>()?.GetContiguousLength()?;
            buffer.SetCurrentLength(len)?;
            let sample = MFCreateSample()?;
            sample.AddBuffer(&buffer)?;
            sample.SetSampleTime(pts)?;
            sample.SetSampleDuration(dur)?;
            sample
        };

        let mut out = Vec::new();
        if self.events.is_some() {
            // Async: wait until the encoder asks for input.
            while self.need_input == 0 {
                self.handle_event(true, &mut out)?;
            }
            unsafe { self.transform.ProcessInput(0, &sample, 0)? };
            self.need_input -= 1;
            // Collect whatever is ready, without waiting.
            while self.handle_event(false, &mut out)? {}
        } else {
            unsafe { self.transform.ProcessInput(0, &sample, 0)? };
            while self.pull_output(&mut out)? {}
        }
        Ok(out)
    }

    /// Returns false when no event was waiting (only possible with `wait == false`).
    fn handle_event(&mut self, wait: bool, out: &mut Vec<Packet>) -> Result<bool> {
        let events = self.events.as_ref().unwrap();
        let flags = if wait { MEDIA_EVENT_GENERATOR_GET_EVENT_FLAGS(0) } else { MF_EVENT_FLAG_NO_WAIT };
        let ev = match unsafe { events.GetEvent(flags) } {
            Ok(ev) => ev,
            Err(e) if e.code() == MF_E_NO_EVENTS_AVAILABLE => return Ok(false),
            Err(e) => return Err(e).context("video encoder stopped responding"),
        };
        let kind = unsafe { ev.GetType()? };
        if kind == METransformNeedInput.0 as u32 {
            self.need_input += 1;
        } else if kind == METransformHaveOutput.0 as u32 {
            self.pull_output(out)?;
        } else if kind == MEError.0 as u32 {
            let status = unsafe { ev.GetStatus() }.unwrap_or_default();
            bail!("the GPU encoder reported an error ({status:?})");
        }
        Ok(true)
    }

    /// Fetch one encoded frame. Returns false when the encoder has nothing yet.
    fn pull_output(&mut self, out: &mut Vec<Packet>) -> Result<bool> {
        loop {
            let own_sample = if self.provides_samples {
                None
            } else {
                unsafe {
                    let s = MFCreateSample()?;
                    s.AddBuffer(&MFCreateMemoryBuffer(self.out_size)?)?;
                    Some(s)
                }
            };
            let mut buf = [MFT_OUTPUT_DATA_BUFFER {
                dwStreamID: 0,
                pSample: ManuallyDrop::new(own_sample),
                dwStatus: 0,
                pEvents: ManuallyDrop::new(None),
            }];
            let mut status = 0u32;
            let res = unsafe { self.transform.ProcessOutput(0, &mut buf, &mut status) };
            let sample = unsafe { ManuallyDrop::take(&mut buf[0].pSample) };
            unsafe { ManuallyDrop::drop(&mut buf[0].pEvents) };

            match res {
                Ok(()) => {}
                Err(e) if e.code() == MF_E_TRANSFORM_NEED_MORE_INPUT => return Ok(false),
                Err(e) if e.code() == MF_E_TRANSFORM_STREAM_CHANGE => {
                    // The encoder updated its output format; accept it and retry.
                    unsafe {
                        let t = self.transform.GetOutputAvailableType(0, 0)?;
                        self.transform.SetOutputType(0, &t, 0)?;
                        let info = self.transform.GetOutputStreamInfo(0)?;
                        self.out_size = info.cbSize.max(1 << 20);
                    }
                    continue;
                }
                Err(e) => return Err(e).context("video encoder output failed"),
            }

            let Some(sample) = sample else { return Ok(false) };
            unsafe {
                let pts = sample.GetSampleTime().unwrap_or(0);
                let clean = sample.GetUINT32(&MFSampleExtension_CleanPoint).unwrap_or(0) != 0;
                let buffer = sample.ConvertToContiguousBuffer()?;
                let mut ptr = std::ptr::null_mut();
                let mut len = 0u32;
                buffer.Lock(&mut ptr, None, Some(&mut len))?;
                let data = std::slice::from_raw_parts(ptr, len as usize).to_vec();
                buffer.Unlock()?;
                let key = clean || has_idr(&data);
                out.push(Packet { track: 0, pts, key, data });
            }
            return Ok(true);
        }
    }
}

impl Drop for VideoEncoder {
    fn drop(&mut self) {
        unsafe {
            let _ = self.transform.ProcessMessage(MFT_MESSAGE_NOTIFY_END_STREAMING, 0);
            if let Ok(s) = self.transform.cast::<IMFShutdown>() {
                let _ = s.Shutdown();
            }
        }
    }
}

fn pack(hi: u32, lo: u32) -> u64 {
    ((hi as u64) << 32) | lo as u64
}

/// Find the hardware H.264 encoder on the same GPU as our Direct3D device.
fn find_encoder(gpu: &Gpu) -> Result<(IMFActivate, String)> {
    let input = MFT_REGISTER_TYPE_INFO { guidMajorType: MFMediaType_Video, guidSubtype: MFVideoFormat_NV12 };
    let output = MFT_REGISTER_TYPE_INFO { guidMajorType: MFMediaType_Video, guidSubtype: MFVideoFormat_H264 };
    let mut list: *mut Option<IMFActivate> = std::ptr::null_mut();
    let mut count = 0u32;
    unsafe {
        MFTEnumEx(
            MFT_CATEGORY_VIDEO_ENCODER,
            MFT_ENUM_FLAG_HARDWARE | MFT_ENUM_FLAG_SORTANDFILTER,
            Some(&input),
            Some(&output),
            &mut list,
            &mut count,
        )?;
    }
    let mut found: Vec<(IMFActivate, String, bool)> = Vec::new();
    for i in 0..count as usize {
        // Take ownership of each entry so it is released properly.
        let act = unsafe { std::ptr::read(list.add(i)) };
        let Some(act) = act else { continue };
        let name = friendly_name(&act);
        let mut luid = [0u8; 8];
        let mut size = 0u32;
        let same_gpu = unsafe { act.GetBlob(&MFT_ENUM_ADAPTER_LUID, &mut luid, Some(&mut size)) }.is_ok()
            && size == 8
            && u32::from_le_bytes(luid[0..4].try_into().unwrap()) == gpu.luid.LowPart
            && i32::from_le_bytes(luid[4..8].try_into().unwrap()) == gpu.luid.HighPart;
        found.push((act, name, same_gpu));
    }
    if !list.is_null() {
        unsafe { CoTaskMemFree(Some(list as *const _)) };
    }
    for (_, name, same) in &found {
        log!("  found encoder: {name}{}", if *same { " (same GPU)" } else { "" });
    }
    let pick = found.iter().position(|f| f.2).unwrap_or(0);
    if found.is_empty() {
        bail!(
            "No hardware H.264 encoder found on this PC. Update your NVIDIA, AMD or Intel graphics driver."
        );
    }
    let (act, name, _) = found.swap_remove(pick);
    Ok((act, name))
}

fn friendly_name(act: &IMFActivate) -> String {
    unsafe {
        let mut p = PWSTR::null();
        let mut len = 0u32;
        if act.GetAllocatedString(&MFT_FRIENDLY_NAME_Attribute, &mut p, &mut len).is_ok() {
            let s = p.to_string().unwrap_or_default();
            CoTaskMemFree(Some(p.0 as *const _));
            s
        } else {
            "hardware encoder".into()
        }
    }
}

/// Bitrate, keyframe interval and B-frames. Every encoder supports a slightly
/// different set, so each setting is optional.
fn set_codec_options(transform: &IMFTransform, fps: u32, bitrate_bps: u32) {
    let Ok(api) = transform.cast::<ICodecAPI>() else { return };
    let set = |key: &GUID, v: VARIANT| unsafe {
        let _ = api.SetValue(key, &v);
    };
    set(&CODECAPI_AVEncCommonRateControlMode, uint(eAVEncCommonRateControlMode_PeakConstrainedVBR.0 as u32));
    set(&CODECAPI_AVEncCommonMeanBitRate, uint(bitrate_bps));
    set(&CODECAPI_AVEncCommonMaxBitRate, uint(bitrate_bps / 2 * 3));
    // One keyframe per second: clips and buffer files can start on any second.
    set(&CODECAPI_AVEncMPVGOPSize, uint(fps));
    // No B-frames: frames come out in order, which keeps saving simple.
    set(&CODECAPI_AVEncMPVDefaultBPictureCount, uint(0u32));
    set(&CODECAPI_AVEncCommonQualityVsSpeed, uint(60u32));
}

/// True if an Annex-B H.264 frame contains an IDR (keyframe) slice.
pub fn has_idr(data: &[u8]) -> bool {
    crate::buffer::nal_units(data).any(|n| !n.is_empty() && n[0] & 0x1f == 5)
}

/// A VARIANT holding a 32-bit unsigned number.
fn uint(v: u32) -> VARIANT {
    VARIANT {
        Anonymous: VARIANT_0 {
            Anonymous: ManuallyDrop::new(VARIANT_0_0 {
                vt: VT_UI4,
                wReserved1: 0,
                wReserved2: 0,
                wReserved3: 0,
                Anonymous: VARIANT_0_0_0 { ulVal: v },
            }),
        },
    }
}
