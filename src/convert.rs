//! GPU colour conversion: BGRA game frame -> scaled NV12 frame for the encoder.
//! Uses the GPU's fixed-function video processor, so it barely costs the game
//! anything, and the frame never leaves video memory.

use std::mem::ManuallyDrop;

use anyhow::{Context, Result};
use windows::core::{Interface, BOOL};
use windows::Win32::Foundation::RECT;
use windows::Win32::Graphics::Direct3D11::*;
use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT_NV12, DXGI_RATIONAL, DXGI_SAMPLE_DESC};

use crate::d3d::Gpu;

/// How many output frames we rotate through. The encoder may still be reading
/// a few of them while we fill the next one.
const POOL: usize = 8;

pub struct Converter {
    vdev: ID3D11VideoDevice,
    vctx: ID3D11VideoContext,
    out_w: u32,
    out_h: u32,
    fps: u32,
    outputs: Vec<ID3D11Texture2D>,
    next: usize,
    /// Rebuilt whenever the game's frame size changes.
    input: Option<InputState>,
}

struct InputState {
    tex_size: (u32, u32),
    content: (u32, u32),
    tex_ptr: *mut core::ffi::c_void,
    processor: ID3D11VideoProcessor,
    view: ID3D11VideoProcessorInputView,
    out_views: Vec<ID3D11VideoProcessorOutputView>,
}

unsafe impl Send for Converter {}

impl Converter {
    pub fn new(gpu: &Gpu, out_w: u32, out_h: u32, fps: u32) -> Result<Converter> {
        let vdev: ID3D11VideoDevice = gpu.device.cast().context("GPU has no video processor")?;
        let vctx: ID3D11VideoContext = gpu.context.cast()?;
        let mut outputs = Vec::with_capacity(POOL);
        for _ in 0..POOL {
            let desc = D3D11_TEXTURE2D_DESC {
                Width: out_w,
                Height: out_h,
                MipLevels: 1,
                ArraySize: 1,
                Format: DXGI_FORMAT_NV12,
                SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                Usage: D3D11_USAGE_DEFAULT,
                BindFlags: D3D11_BIND_RENDER_TARGET.0 as u32,
                CPUAccessFlags: 0,
                MiscFlags: 0,
            };
            let mut tex = None;
            unsafe { gpu.device.CreateTexture2D(&desc, None, Some(&mut tex))? };
            outputs.push(tex.context("couldn't create NV12 texture")?);
        }
        Ok(Converter { vdev, vctx, out_w, out_h, fps, outputs, next: 0, input: None })
    }

    /// Convert `src` (whose picture occupies `content` pixels) into the next
    /// NV12 output texture, scaled to fit with black bars if needed.
    pub fn convert(
        &mut self,
        src: &ID3D11Texture2D,
        tex_size: (u32, u32),
        content: (u32, u32),
    ) -> Result<ID3D11Texture2D> {
        self.ensure_input(src, tex_size, content)?;
        let st = self.input.as_ref().unwrap();
        let idx = self.next;
        self.next = (self.next + 1) % self.outputs.len();

        let stream = D3D11_VIDEO_PROCESSOR_STREAM {
            Enable: BOOL::from(true),
            OutputIndex: 0,
            InputFrameOrField: 0,
            PastFrames: 0,
            FutureFrames: 0,
            ppPastSurfaces: std::ptr::null_mut(),
            pInputSurface: ManuallyDrop::new(Some(st.view.clone())),
            ppFutureSurfaces: std::ptr::null_mut(),
            ppPastSurfacesRight: std::ptr::null_mut(),
            pInputSurfaceRight: ManuallyDrop::new(None),
            ppFutureSurfacesRight: std::ptr::null_mut(),
        };
        let mut streams = [stream];
        let res = unsafe {
            self.vctx.VideoProcessorBlt(&st.processor, &st.out_views[idx], 0, &streams)
        };
        // Release the extra reference we put into the stream struct.
        unsafe { ManuallyDrop::drop(&mut streams[0].pInputSurface) };
        res.context("GPU video processor failed")?;
        Ok(self.outputs[idx].clone())
    }

    fn ensure_input(
        &mut self,
        src: &ID3D11Texture2D,
        tex_size: (u32, u32),
        content: (u32, u32),
    ) -> Result<()> {
        if let Some(st) = &self.input {
            if st.tex_size == tex_size && st.content == content && st.tex_ptr == src.as_raw() {
                return Ok(());
            }
        }
        self.input = None;

        let rate = DXGI_RATIONAL { Numerator: self.fps, Denominator: 1 };
        let desc = D3D11_VIDEO_PROCESSOR_CONTENT_DESC {
            InputFrameFormat: D3D11_VIDEO_FRAME_FORMAT_PROGRESSIVE,
            InputFrameRate: rate,
            InputWidth: tex_size.0,
            InputHeight: tex_size.1,
            OutputFrameRate: rate,
            OutputWidth: self.out_w,
            OutputHeight: self.out_h,
            Usage: D3D11_VIDEO_USAGE_OPTIMAL_SPEED,
        };
        unsafe {
            let enumerator = self.vdev.CreateVideoProcessorEnumerator(&desc)?;
            let processor = self.vdev.CreateVideoProcessor(&enumerator, 0)?;

            let in_desc = D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC {
                FourCC: 0,
                ViewDimension: D3D11_VPIV_DIMENSION_TEXTURE2D,
                Anonymous: D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC_0 {
                    Texture2D: D3D11_TEX2D_VPIV { MipSlice: 0, ArraySlice: 0 },
                },
            };
            let mut view = None;
            self.vdev.CreateVideoProcessorInputView(src, &enumerator, &in_desc, Some(&mut view))?;
            let view = view.context("input view")?;

            let out_desc = D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC {
                ViewDimension: D3D11_VPOV_DIMENSION_TEXTURE2D,
                Anonymous: D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC_0 {
                    Texture2D: D3D11_TEX2D_VPOV { MipSlice: 0 },
                },
            };
            let mut out_views = Vec::with_capacity(self.outputs.len());
            for tex in &self.outputs {
                let mut ov = None;
                self.vdev.CreateVideoProcessorOutputView(tex, &enumerator, &out_desc, Some(&mut ov))?;
                out_views.push(ov.context("output view")?);
            }

            // Fit the picture inside the output, keeping its shape.
            let (cw, ch) = (content.0.max(2) as u64, content.1.max(2) as u64);
            let (ow, oh) = (self.out_w as u64, self.out_h as u64);
            let (dw, dh) = if cw * oh > ch * ow { (ow, ch * ow / cw) } else { (cw * oh / ch, oh) };
            let (dw, dh) = ((dw as i32) & !1, (dh as i32) & !1);
            let dx = ((self.out_w as i32 - dw) / 2) & !1;
            let dy = ((self.out_h as i32 - dh) / 2) & !1;

            let src_rect = RECT { left: 0, top: 0, right: content.0 as i32, bottom: content.1 as i32 };
            let dst_rect = RECT { left: dx, top: dy, right: dx + dw, bottom: dy + dh };
            let full = RECT { left: 0, top: 0, right: self.out_w as i32, bottom: self.out_h as i32 };

            let vctx = &self.vctx;
            vctx.VideoProcessorSetStreamFrameFormat(&processor, 0, D3D11_VIDEO_FRAME_FORMAT_PROGRESSIVE);
            vctx.VideoProcessorSetStreamSourceRect(&processor, 0, true, Some(&src_rect));
            vctx.VideoProcessorSetStreamDestRect(&processor, 0, true, Some(&dst_rect));
            vctx.VideoProcessorSetOutputTargetRect(&processor, true, Some(&full));
            vctx.VideoProcessorSetStreamAutoProcessingMode(&processor, 0, false);

            // Input: full-range RGB. Output: BT.709, limited range (what every
            // player expects from H.264).
            let input_cs = D3D11_VIDEO_PROCESSOR_COLOR_SPACE { _bitfield: 0 };
            let output_cs = D3D11_VIDEO_PROCESSOR_COLOR_SPACE { _bitfield: (1 << 2) | (1 << 4) };
            vctx.VideoProcessorSetStreamColorSpace(&processor, 0, &input_cs);
            vctx.VideoProcessorSetOutputColorSpace(&processor, &output_cs);

            // Black bars, in YCbCr.
            let black = D3D11_VIDEO_COLOR {
                Anonymous: D3D11_VIDEO_COLOR_0 {
                    YCbCr: D3D11_VIDEO_COLOR_YCbCrA { Y: 0.0625, Cb: 0.5, Cr: 0.5, A: 1.0 },
                },
            };
            vctx.VideoProcessorSetOutputBackgroundColor(&processor, true, &black);

            self.input = Some(InputState {
                tex_size,
                content,
                tex_ptr: src.as_raw(),
                processor,
                view,
                out_views,
            });
        }
        Ok(())
    }
}
