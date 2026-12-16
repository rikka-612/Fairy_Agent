//! Windows Graphics Capture for hardware-composited windows. Never substitute
//! the desktop: it can contain unrelated windows or the assistant itself.
use super::screen::blank_viewport;
use image::{DynamicImage, RgbaImage};
use std::time::{Duration, Instant};
use windows::core::{factory, Interface};
use windows::Graphics::Capture::{
    Direct3D11CaptureFrame, Direct3D11CaptureFramePool, GraphicsCaptureItem, GraphicsCaptureSession,
};
use windows::Graphics::DirectX::{Direct3D11::IDirect3DDevice, DirectXPixelFormat};
use windows::Win32::Foundation::{HMODULE, HWND};
use windows::Win32::Graphics::Direct3D::D3D_DRIVER_TYPE_HARDWARE;
use windows::Win32::Graphics::Direct3D11::*;
use windows::Win32::Graphics::Dxgi::{Common::DXGI_FORMAT_B8G8R8A8_UNORM, IDXGIDevice};
use windows::Win32::System::WinRT::{
    Direct3D11::{CreateDirect3D11DeviceFromDXGIDevice, IDirect3DDxgiInterfaceAccess},
    Graphics::Capture::IGraphicsCaptureItemInterop,
    RoInitialize, RoUninitialize, RO_INIT_MULTITHREADED,
};

pub(super) fn capture(window: isize) -> Option<DynamicImage> {
    // Called on the capture worker. Release WinRT objects before uninitializing.
    unsafe { RoInitialize(RO_INIT_MULTITHREADED) }.ok()?;
    let result = capture_frame(HWND(window as *mut _));
    unsafe { RoUninitialize() };
    result
}

fn capture_frame(hwnd: HWND) -> Option<DynamicImage> {
    if !GraphicsCaptureSession::IsSupported().ok()? { return None; }
    let interop = factory::<GraphicsCaptureItem, IGraphicsCaptureItemInterop>().ok()?;
    let item: GraphicsCaptureItem = unsafe { interop.CreateForWindow(hwnd) }.ok()?;
    let size = item.Size().ok()?;
    if size.Width <= 0 || size.Height <= 0 || i64::from(size.Width) * i64::from(size.Height) > 64 * 1024 * 1024 {
        return None;
    }
    let (mut device, mut context) = (None, None);
    unsafe {
        D3D11CreateDevice(
            None, D3D_DRIVER_TYPE_HARDWARE, HMODULE::default(),
            D3D11_CREATE_DEVICE_BGRA_SUPPORT, None, D3D11_SDK_VERSION,
            Some(&mut device), None, Some(&mut context),
        )
    }.ok()?;
    let (device, context) = (device?, context?);
    let dxgi: IDXGIDevice = device.cast().ok()?;
    let surface_device: IDirect3DDevice =
        unsafe { CreateDirect3D11DeviceFromDXGIDevice(&dxgi) }.ok()?.cast().ok()?;
    let pool = Direct3D11CaptureFramePool::CreateFreeThreaded(
        &surface_device, DirectXPixelFormat::B8G8R8A8UIntNormalized, 1, size,
    ).ok()?;
    let mut result = None;
    if let Ok(session) = pool.CreateCaptureSession(&item) {
        let _ = session.SetIsCursorCaptureEnabled(false);
        if session.StartCapture().is_ok() {
            let deadline = Instant::now() + Duration::from_millis(650);
            while Instant::now() < deadline {
                if let Ok(frame) = pool.TryGetNextFrame() {
                    let image = read_frame(&frame, &device, &context);
                    let _ = frame.Close();
                    if let Some(image) = image.filter(|img| !blank_viewport(img)) {
                        result = Some(image);
                        break;
                    }
                }
                std::thread::sleep(Duration::from_millis(16));
            }
        }
        let _ = session.Close();
    }
    let _ = pool.Close();
    let _ = surface_device.Close();
    result
}

fn read_frame(
    frame: &Direct3D11CaptureFrame,
    device: &ID3D11Device,
    context: &ID3D11DeviceContext,
) -> Option<DynamicImage> {
    let size = frame.ContentSize().ok()?;
    let access: IDirect3DDxgiInterfaceAccess = frame.Surface().ok()?.cast().ok()?;
    let (w, h) = (u32::try_from(size.Width).ok()?, u32::try_from(size.Height).ok()?);
    unsafe {
        let src: ID3D11Texture2D = access.GetInterface().ok()?;
        let mut desc = D3D11_TEXTURE2D_DESC::default();
        src.GetDesc(&mut desc);
        if w == 0 || h == 0 || w > desc.Width || h > desc.Height
            || desc.Format != DXGI_FORMAT_B8G8R8A8_UNORM || desc.SampleDesc.Count != 1
            || u64::from(desc.Width) * u64::from(desc.Height) > 64 * 1024 * 1024 {
            return None;
        }
        desc.Usage = D3D11_USAGE_STAGING;
        desc.CPUAccessFlags = D3D11_CPU_ACCESS_READ.0 as u32;
        desc.BindFlags = 0;
        desc.MiscFlags = 0;
        let mut staging = None;
        device.CreateTexture2D(&desc, None, Some(&mut staging)).ok()?;
        let staging = staging?;
        context.CopyResource(&staging, &src);
        let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
        context.Map(&staging, 0, D3D11_MAP_READ, 0, Some(&mut mapped)).ok()?;
        // A texture row may have padding. Copy only the valid ContentSize
        // rectangle, with no borrow of GPU memory surviving Unmap.
        let result = if !mapped.pData.is_null() && mapped.RowPitch >= w * 4 {
            let mut rgba = RgbaImage::new(w, h);
            for (y, row) in rgba.chunks_exact_mut(w as usize * 4).enumerate() {
                let ptr = mapped.pData.cast::<u8>().add(y * mapped.RowPitch as usize);
                row.copy_from_slice(std::slice::from_raw_parts(ptr, row.len()));
                for px in row.chunks_exact_mut(4) {
                    px.swap(0, 2);
                    px[3] = 255;
                }
            }
            Some(DynamicImage::ImageRgba8(rgba))
        } else {
            None
        };
        context.Unmap(&staging, 0);
        result
    }
}
