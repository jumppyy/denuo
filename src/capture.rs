//! Windows Graphics Capture: receives the game's frames as GPU textures.
//! Nothing is injected into the game, so anti-cheat has nothing to see.

use anyhow::{Context, Result};
use windows::core::{factory, Interface};
use windows::Graphics::Capture::{Direct3D11CaptureFramePool, GraphicsCaptureItem, GraphicsCaptureSession};
use windows::Graphics::DirectX::Direct3D11::IDirect3DDevice;
use windows::Graphics::DirectX::DirectXPixelFormat;
use windows::Graphics::SizeInt32;
use windows::Win32::Foundation::HWND;
use windows::Win32::Graphics::Direct3D11::{
    ID3D11Texture2D, D3D11_BIND_RENDER_TARGET, D3D11_BIND_SHADER_RESOURCE, D3D11_TEXTURE2D_DESC,
    D3D11_USAGE_DEFAULT,
};
use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_SAMPLE_DESC};
use windows::Win32::Graphics::Dxgi::IDXGIDevice;
use windows::Win32::Graphics::Gdi::{MonitorFromWindow, MONITOR_DEFAULTTOPRIMARY};
use windows::Win32::System::WinRT::Direct3D11::{CreateDirect3D11DeviceFromDXGIDevice, IDirect3DDxgiInterfaceAccess};
use windows::Win32::System::WinRT::Graphics::Capture::IGraphicsCaptureItemInterop;

use crate::d3d::Gpu;

/// The newest frame: texture, texture size, picture size.
pub type Frame<'a> = (&'a ID3D11Texture2D, (u32, u32), (u32, u32));

pub struct Capture {
    _item: GraphicsCaptureItem,
    pool: Direct3D11CaptureFramePool,
    session: GraphicsCaptureSession,
    winrt_device: IDirect3DDevice,
    pool_size: SizeInt32,
    /// Our own copy of the newest frame. Keeping a copy lets us hand the
    /// capture buffer straight back to Windows.
    latest: Option<ID3D11Texture2D>,
    latest_size: (u32, u32),
    /// Width and height of the picture inside `latest` (even numbers).
    content: (u32, u32),
}

impl Capture {
    /// Start capturing `hwnd`, or the monitor it's on when `whole_monitor` is set.
    pub fn start(gpu: &Gpu, hwnd: HWND, whole_monitor: bool) -> Result<Capture> {
        let interop = factory::<GraphicsCaptureItem, IGraphicsCaptureItemInterop>()?;
        let item: GraphicsCaptureItem = unsafe {
            if whole_monitor {
                let mon = MonitorFromWindow(hwnd, MONITOR_DEFAULTTOPRIMARY);
                interop.CreateForMonitor(mon).context("Couldn't capture that monitor")?
            } else {
                interop.CreateForWindow(hwnd).context("Couldn't capture the game window")?
            }
        };

        let dxgi: IDXGIDevice = gpu.device.cast()?;
        let winrt_device: IDirect3DDevice = unsafe { CreateDirect3D11DeviceFromDXGIDevice(&dxgi)? }.cast()?;

        let size = item.Size()?;
        let pool = Direct3D11CaptureFramePool::CreateFreeThreaded(
            &winrt_device,
            DirectXPixelFormat::B8G8R8A8UIntNormalized,
            2,
            size,
        )?;
        let session = pool.CreateCaptureSession(&item)?;
        // Both of these need newer Windows builds; failure is harmless.
        let _ = session.SetIsBorderRequired(false);
        let _ = session.SetIsCursorCaptureEnabled(false);
        session.StartCapture()?;

        Ok(Capture {
            _item: item,
            pool,
            session,
            winrt_device,
            pool_size: size,
            latest: None,
            latest_size: (0, 0),
            content: (0, 0),
        })
    }

    /// Take the newest frame Windows has for us, if any, and copy it into our
    /// texture. Returns true when a new frame arrived.
    pub fn poll(&mut self, gpu: &Gpu) -> Result<bool> {
        let mut newest = None;
        // Drain the pool so we always use the most recent frame.
        while let Ok(frame) = self.pool.TryGetNextFrame() {
            if let Some(old) = newest.replace(frame) {
                let _ = old.Close();
            }
        }
        let Some(frame) = newest else { return Ok(false) };

        let content = frame.ContentSize()?;
        let surface = frame.Surface()?;
        let access: IDirect3DDxgiInterfaceAccess = surface.cast()?;
        let src: ID3D11Texture2D = unsafe { access.GetInterface()? };

        let mut desc = D3D11_TEXTURE2D_DESC::default();
        unsafe { src.GetDesc(&mut desc) };
        let w = (content.Width.max(2) as u32).min(desc.Width);
        let h = (content.Height.max(2) as u32).min(desc.Height);

        if self.latest.is_none() || self.latest_size != (desc.Width, desc.Height) {
            self.latest = Some(make_bgra_texture(gpu, desc.Width, desc.Height)?);
        }
        let dst = self.latest.as_ref().unwrap();
        unsafe { gpu.context.CopyResource(dst, &src) };
        self.latest_size = (desc.Width, desc.Height);
        let _ = frame.Close();

        // The window was resized: give Windows correctly sized buffers.
        if content.Width != self.pool_size.Width || content.Height != self.pool_size.Height {
            self.pool_size = content;
            self.pool.Recreate(
                &self.winrt_device,
                DirectXPixelFormat::B8G8R8A8UIntNormalized,
                2,
                content,
            )?;
        }
        self.content = (w & !1, h & !1);
        Ok(true)
    }

    /// The newest frame and the part of it that holds the picture.
    pub fn latest(&self) -> Option<Frame<'_>> {
        self.latest.as_ref().map(|t| (t, self.latest_size, self.content))
    }
}

impl Drop for Capture {
    fn drop(&mut self) {
        let _ = self.session.Close();
        let _ = self.pool.Close();
    }
}

fn make_bgra_texture(gpu: &Gpu, w: u32, h: u32) -> Result<ID3D11Texture2D> {
    let desc = D3D11_TEXTURE2D_DESC {
        Width: w,
        Height: h,
        MipLevels: 1,
        ArraySize: 1,
        Format: DXGI_FORMAT_B8G8R8A8_UNORM,
        SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
        Usage: D3D11_USAGE_DEFAULT,
        BindFlags: (D3D11_BIND_RENDER_TARGET.0 | D3D11_BIND_SHADER_RESOURCE.0) as u32,
        CPUAccessFlags: 0,
        MiscFlags: 0,
    };
    let mut tex = None;
    unsafe { gpu.device.CreateTexture2D(&desc, None, Some(&mut tex))? };
    tex.context("CreateTexture2D returned nothing")
}
