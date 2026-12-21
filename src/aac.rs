//! AAC audio encoding with the encoder built into Windows (Media Foundation).

use std::mem::ManuallyDrop;

use anyhow::{Context, Result};
use windows::Win32::Media::MediaFoundation::*;
use windows::Win32::System::Com::CoTaskMemFree;

use crate::buffer::Packet;
use crate::util::{AAC_FRAME, AUDIO_RATE, HNS_PER_SEC};

pub struct AacEncoder {
    t: IMFTransform,
    out_size: u32,
    track: u8,
}

unsafe impl Send for AacEncoder {}

impl AacEncoder {
    pub fn new(track: u8, bitrate_kbps: u32) -> Result<AacEncoder> {
        let t = create_transform()?;
        unsafe {
            let inp = MFCreateMediaType()?;
            inp.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Audio)?;
            inp.SetGUID(&MF_MT_SUBTYPE, &MFAudioFormat_PCM)?;
            inp.SetUINT32(&MF_MT_AUDIO_BITS_PER_SAMPLE, 16)?;
            inp.SetUINT32(&MF_MT_AUDIO_SAMPLES_PER_SECOND, AUDIO_RATE as u32)?;
            inp.SetUINT32(&MF_MT_AUDIO_NUM_CHANNELS, 2)?;
            inp.SetUINT32(&MF_MT_AUDIO_BLOCK_ALIGNMENT, 4)?;
            inp.SetUINT32(&MF_MT_AUDIO_AVG_BYTES_PER_SECOND, AUDIO_RATE as u32 * 4)?;

            let out = MFCreateMediaType()?;
            out.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Audio)?;
            out.SetGUID(&MF_MT_SUBTYPE, &MFAudioFormat_AAC)?;
            out.SetUINT32(&MF_MT_AUDIO_BITS_PER_SAMPLE, 16)?;
            out.SetUINT32(&MF_MT_AUDIO_SAMPLES_PER_SECOND, AUDIO_RATE as u32)?;
            out.SetUINT32(&MF_MT_AUDIO_NUM_CHANNELS, 2)?;
            out.SetUINT32(&MF_MT_AUDIO_AVG_BYTES_PER_SECOND, bitrate_kbps * 1000 / 8)?;
            out.SetUINT32(&MF_MT_AAC_PAYLOAD_TYPE, 0)?; // raw AAC, as MP4 wants
            out.SetUINT32(&MF_MT_AAC_AUDIO_PROFILE_LEVEL_INDICATION, 0x29)?;

            // Encoders differ on which type must come first; try both orders.
            let input_first = t.SetInputType(0, &inp, 0).is_ok() && t.SetOutputType(0, &out, 0).is_ok();
            if !input_first {
                t.SetOutputType(0, &out, 0).context("AAC encoder refused its output format")?;
                t.SetInputType(0, &inp, 0).context("AAC encoder refused 48 kHz stereo input")?;
            }
            let info = t.GetOutputStreamInfo(0)?;
            t.ProcessMessage(MFT_MESSAGE_NOTIFY_BEGIN_STREAMING, 0)?;
            t.ProcessMessage(MFT_MESSAGE_NOTIFY_START_OF_STREAM, 0)?;
            Ok(AacEncoder { t, out_size: info.cbSize.max(8192), track })
        }
    }

    /// Encode 1024 stereo samples (2048 values) that start at `pts`.
    pub fn encode(&mut self, pcm: &[i16], pts: i64) -> Result<Vec<Packet>> {
        let bytes: Vec<u8> = pcm.iter().flat_map(|s| s.to_le_bytes()).collect();
        unsafe {
            let buffer = MFCreateMemoryBuffer(bytes.len() as u32)?;
            let mut ptr = std::ptr::null_mut();
            buffer.Lock(&mut ptr, None, None)?;
            std::ptr::copy_nonoverlapping(bytes.as_ptr(), ptr, bytes.len());
            buffer.Unlock()?;
            buffer.SetCurrentLength(bytes.len() as u32)?;
            let sample = MFCreateSample()?;
            sample.AddBuffer(&buffer)?;
            sample.SetSampleTime(pts)?;
            sample.SetSampleDuration(AAC_FRAME * HNS_PER_SEC / AUDIO_RATE)?;
            self.t.ProcessInput(0, &sample, 0)?;
        }
        let mut out = Vec::new();
        loop {
            let sample = unsafe {
                let s = MFCreateSample()?;
                s.AddBuffer(&MFCreateMemoryBuffer(self.out_size)?)?;
                s
            };
            let mut buf = [MFT_OUTPUT_DATA_BUFFER {
                dwStreamID: 0,
                pSample: ManuallyDrop::new(Some(sample)),
                dwStatus: 0,
                pEvents: ManuallyDrop::new(None),
            }];
            let mut status = 0u32;
            let res = unsafe { self.t.ProcessOutput(0, &mut buf, &mut status) };
            let sample = unsafe { ManuallyDrop::take(&mut buf[0].pSample) };
            unsafe { ManuallyDrop::drop(&mut buf[0].pEvents) };
            match res {
                Ok(()) => {}
                Err(e) if e.code() == MF_E_TRANSFORM_NEED_MORE_INPUT => break,
                Err(e) => return Err(e).context("AAC encoder failed"),
            }
            let Some(sample) = sample else { break };
            unsafe {
                let time = sample.GetSampleTime().unwrap_or(pts);
                let b = sample.ConvertToContiguousBuffer()?;
                let mut ptr = std::ptr::null_mut();
                let mut len = 0u32;
                b.Lock(&mut ptr, None, Some(&mut len))?;
                let data = std::slice::from_raw_parts(ptr, len as usize).to_vec();
                b.Unlock()?;
                if !data.is_empty() {
                    out.push(Packet { track: self.track, pts: time, key: true, data });
                }
            }
        }
        Ok(out)
    }
}

fn create_transform() -> Result<IMFTransform> {
    let input = MFT_REGISTER_TYPE_INFO { guidMajorType: MFMediaType_Audio, guidSubtype: MFAudioFormat_PCM };
    let output = MFT_REGISTER_TYPE_INFO { guidMajorType: MFMediaType_Audio, guidSubtype: MFAudioFormat_AAC };
    let mut list: *mut Option<IMFActivate> = std::ptr::null_mut();
    let mut count = 0u32;
    unsafe {
        MFTEnumEx(
            MFT_CATEGORY_AUDIO_ENCODER,
            MFT_ENUM_FLAG_SYNCMFT | MFT_ENUM_FLAG_LOCALMFT | MFT_ENUM_FLAG_SORTANDFILTER,
            Some(&input),
            Some(&output),
            &mut list,
            &mut count,
        )?;
        let mut acts = Vec::new();
        for i in 0..count as usize {
            if let Some(a) = std::ptr::read(list.add(i)) {
                acts.push(a);
            }
        }
        if !list.is_null() {
            CoTaskMemFree(Some(list as *const _));
        }
        let act = acts.into_iter().next().context("Windows' AAC encoder is missing (N editions need the Media Feature Pack)")?;
        Ok(act.ActivateObject()?)
    }
}
