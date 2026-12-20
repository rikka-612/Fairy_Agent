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

type Shot<T> = Result<T, String>;

fn at<T>(stage: &str, result: windows::core::Result<T>) -> Shot<T> {
    result.map_err(|e| format!("{stage} HRESULT=0x{:08X}", e.code().0 as u32))
}

struct Request {
    raw: isize,
    pid: u32,
    result: std::sync::mpsc::Sender<Shot<DynamicImage>>,
}

/// WinRT activation factories can be cached beyond a single frame. Keep
/// their MTA alive across requests instead of repeatedly tearing down the
/// last initialized thread. Only the apartment is shared, not frame data.
pub(super) fn capture(window: isize) -> Shot<DynamicImage> {
    use std::sync::{mpsc, OnceLock};
    static WORKER: OnceLock<Shot<mpsc::SyncSender<Request>>> = OnceLock::new();
    let worker = WORKER.get_or_init(|| {
        let (tx, rx) = mpsc::sync_channel::<Request>(1);
        std::thread::Builder::new().name("window-capture".into()).spawn(move || {
            let init = at("RoInitialize", unsafe { RoInitialize(RO_INIT_MULTITHREADED) });
            for request in rx {
                let hwnd = HWND(request.raw as *mut _);
                let frame = match &init {
                    Err(e) => Err(e.clone()),
                    Ok(()) if super::win::window_pid(hwnd) != request.pid || !super::win::capture_allowed(hwnd) => {
                        Err("window changed or capture-protected".into())
                    }
                    Ok(()) => capture_frame(hwnd),
                };
                let _ = request.result.send(frame);
            }
            if init.is_ok() { unsafe { RoUninitialize() }; }
        }).map_err(|e| format!("start WGC worker: {e}"))?;
        Ok(tx)
    }).as_ref().map_err(Clone::clone)?;
    let pid = super::win::window_pid(HWND(window as *mut _));
    if pid == 0 { return Err("invalid window".into()); }
    let (result, reply) = mpsc::channel();
    worker.try_send(Request { raw: window, pid, result }).map_err(|e| format!("queue: {e}"))?;
    reply.recv_timeout(Duration::from_secs(4)).map_err(|e| format!("worker: {e}"))?
}

fn create_device(driver: windows::Win32::Graphics::Direct3D::D3D_DRIVER_TYPE) -> Shot<(ID3D11Device, ID3D11DeviceContext)> {
    let (mut device, mut context) = (None, None);
    at("D3D11CreateDevice", unsafe {
        D3D11CreateDevice(
            None, driver, HMODULE::default(), D3D11_CREATE_DEVICE_BGRA_SUPPORT,
            None, D3D11_SDK_VERSION, Some(&mut device), None, Some(&mut context),
        )
    })?;
    device.zip(context).ok_or_else(|| "empty D3D11 device".into())
}

fn capture_frame(hwnd: HWND) -> Shot<DynamicImage> {
    let stream = Stream::open(hwnd)?;
    next_image(&stream.pool, &stream.device, &stream.context)
}

struct Stream {
    device: ID3D11Device,
    context: ID3D11DeviceContext,
    surface_device: IDirect3DDevice,
    pool: Direct3D11CaptureFramePool,
    session: GraphicsCaptureSession,
}

impl Stream {
    fn open(hwnd: HWND) -> Shot<Self> {
        if !at("IsSupported", GraphicsCaptureSession::IsSupported())? {
            return Err("WGC not supported".into());
        }
        let interop = at("factory", factory::<GraphicsCaptureItem, IGraphicsCaptureItemInterop>())?;
        let item: GraphicsCaptureItem = at("CreateForWindow", unsafe { interop.CreateForWindow(hwnd) })?;
        let size = at("item.Size", item.Size())?;
        if size.Width <= 0 || size.Height <= 0 || i64::from(size.Width) * i64::from(size.Height) > 64 * 1024 * 1024 {
            return Err(format!("invalid item size {}x{}", size.Width, size.Height));
        }
        let (device, context) = create_device(D3D_DRIVER_TYPE_HARDWARE).or_else(|e| {
            crate::log!("screenshot: WGC hardware {e}, trying WARP");
            create_device(windows::Win32::Graphics::Direct3D::D3D_DRIVER_TYPE_WARP)
        })?;
        let dxgi: IDXGIDevice = at("IDXGIDevice", device.cast())?;
        let surface = at("CreateDirect3D11Device", unsafe { CreateDirect3D11DeviceFromDXGIDevice(&dxgi) })?;
        let surface_device: IDirect3DDevice = at("IDirect3DDevice", surface.cast())?;
        let pool = at("CreateFreeThreaded", Direct3D11CaptureFramePool::CreateFreeThreaded(
            &surface_device, DirectXPixelFormat::B8G8R8A8UIntNormalized, 2, size,
        ))?;
        let session = at("CreateCaptureSession", pool.CreateCaptureSession(&item))?;
        let _ = session.SetIsCursorCaptureEnabled(false);
        let stream = Self { device, context, surface_device, pool, session };
        at("StartCapture", stream.session.StartCapture())?;
        Ok(stream)
    }
}

impl Drop for Stream {
    fn drop(&mut self) {
        let _ = self.session.Close();
        let _ = self.pool.Close();
        let _ = self.surface_device.Close();
    }
}

/// Owned by one Live capture thread. Recreate on a target/size change,
/// never share an immediate D3D context or a mapped frame across threads.
pub(crate) struct Camera {
    stream: Option<Stream>,
    initialized: bool,
}

// WGC timestamps are QPC values in 100 ns units. Idle polling can leave
// an older frame in the pool, so receipt time is not its capture time.
fn captured_at(frame: &Direct3D11CaptureFrame) -> Shot<Instant> {
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn QueryPerformanceCounter(value: *mut i64) -> i32;
        fn QueryPerformanceFrequency(value: *mut i64) -> i32;
    }
    let stamp = at("SystemRelativeTime", frame.SystemRelativeTime())?.Duration;
    let (mut ticks, mut hz) = (0, 0);
    let now = Instant::now();
    unsafe {
        if QueryPerformanceCounter(&mut ticks) == 0 || QueryPerformanceFrequency(&mut hz) == 0 || hz <= 0 {
            return Err("QPC unavailable".into());
        }
    }
    let elapsed = (i128::from(ticks) * 10_000_000 / i128::from(hz) - i128::from(stamp)).max(0);
    now.checked_sub(Duration::from_micros((elapsed / 10) as u64)).ok_or("capture timestamp".into())
}

impl Camera {
    pub(crate) fn new() -> Self {
        Self { stream: None, initialized: unsafe { RoInitialize(RO_INIT_MULTITHREADED) }.is_ok() }
    }

    pub(crate) fn reset(&mut self) { self.stream.take(); }

    pub(crate) fn sample(&mut self, raw: i64, pid: i64) -> Shot<Option<(DynamicImage, Instant)>> {
        let hwnd = HWND(raw as *mut _);
        if !self.initialized || i64::from(super::win::window_pid(hwnd)) != pid || !super::win::capture_allowed(hwnd) {
            return Err("window unavailable".into());
        }
        if self.stream.is_none() {
            self.stream = Some(Stream::open(hwnd)?);
        }
        let stream = self.stream.as_ref().unwrap();
        let Ok(mut frame) = stream.pool.TryGetNextFrame() else { return Ok(None) };
        // Drop queued older frames, without spinning on a fast compositor.
        if let Ok(newer) = stream.pool.TryGetNextFrame() {
            let _ = frame.Close();
            frame = newer;
        }
        let image = captured_at(&frame).and_then(|when| {
            read_frame(&frame, &stream.device, &stream.context, true)
                .map(|img| (!blank_viewport(&img)).then_some((img, when)))
        });
        let _ = frame.Close();
        image
    }
}

impl Drop for Camera {
    fn drop(&mut self) {
        self.reset();
        if self.initialized { unsafe { RoUninitialize() }; }
    }
}

fn next_image(pool: &Direct3D11CaptureFramePool, device: &ID3D11Device, context: &ID3D11DeviceContext) -> Shot<DynamicImage> {
    // Cold starts and a focus transition can cost several frames. An empty
    // frame pool is normal while waiting for the first frame.
    let deadline = Instant::now() + Duration::from_millis(1500);
    let mut frames = 0;
    let mut black = 0;
    let mut last_read = None;
    let mut last_poll = None;
    while Instant::now() < deadline {
        match pool.TryGetNextFrame() {
            Ok(frame) => {
                frames += 1;
                let image = read_frame(&frame, device, context, false);
                let _ = frame.Close();
                match image {
                    Ok(img) if !blank_viewport(&img) => return Ok(img),
                    Ok(_) => black += 1,
                    Err(e) => last_read = Some(e),
                }
            }
            Err(e) => last_poll = Some(e.code().0 as u32),
        }
        // Avoid repeatedly copying large black textures at the display refresh rate.
        std::thread::sleep(Duration::from_millis(if frames > 0 { 55 } else { 16 }));
    }
    if frames == 0 {
        return Err(format!("timeout: no frames, last poll HRESULT=0x{:08X}", last_poll.unwrap_or_default()));
    }
    Err(format!("timeout: frames={frames} blank={black} last_read={}", last_read.as_deref().unwrap_or("ok")))
}

fn read_frame(
    frame: &Direct3D11CaptureFrame,
    device: &ID3D11Device,
    context: &ID3D11DeviceContext,
    keep_bgra: bool,
) -> Shot<DynamicImage> {
    let size = at("ContentSize", frame.ContentSize())?;
    let surface = at("Surface", frame.Surface())?;
    let access: IDirect3DDxgiInterfaceAccess = at("DXGI surface", surface.cast())?;
    let (w, h) = (size.Width as u32, size.Height as u32);
    unsafe {
        let src: ID3D11Texture2D = at("texture", access.GetInterface())?;
        let mut desc = D3D11_TEXTURE2D_DESC::default();
        src.GetDesc(&mut desc);
        if (keep_bgra && u64::from(w) * u64::from(h) > 12_000_000)
            || w == 0 || h == 0 || w > desc.Width || h > desc.Height
            || desc.Format != DXGI_FORMAT_B8G8R8A8_UNORM || desc.SampleDesc.Count != 1
            || u64::from(desc.Width) * u64::from(desc.Height) > 64 * 1024 * 1024 {
            return Err(format!("content={w}x{h}, texture={}x{} format={} samples={}", desc.Width, desc.Height, desc.Format.0, desc.SampleDesc.Count));
        }
        desc.Usage = D3D11_USAGE_STAGING;
        desc.CPUAccessFlags = D3D11_CPU_ACCESS_READ.0 as u32;
        desc.BindFlags = 0;
        desc.MiscFlags = 0;
        let mut staging = None;
        at("CreateTexture2D", device.CreateTexture2D(&desc, None, Some(&mut staging)))?;
        let staging = staging.ok_or("no staging texture")?;
        context.CopyResource(&staging, &src);
        let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
        at("Map", context.Map(&staging, 0, D3D11_MAP_READ, 0, Some(&mut mapped)))?;
        // A texture row may have padding. Copy only the valid ContentSize
        // rectangle, with no borrow of GPU memory surviving Unmap.
        let result = if !mapped.pData.is_null() && mapped.RowPitch >= w * 4 {
            let mut rgba = RgbaImage::new(w, h);
            for (y, row) in rgba.chunks_exact_mut(w as usize * 4).enumerate() {
                let ptr = mapped.pData.cast::<u8>().add(y * mapped.RowPitch as usize);
                row.copy_from_slice(std::slice::from_raw_parts(ptr, row.len()));
                // Live samples the native byte order and swaps channels only on export.
                if keep_bgra { continue; }
                for px in row.chunks_exact_mut(4) {
                    px.swap(0, 2);
                    px[3] = 255;
                }
            }
            Ok(DynamicImage::ImageRgba8(rgba))
        } else {
            Err(format!("invalid texture mapping, width={w} pitch={}", mapped.RowPitch))
        };
        context.Unmap(&staging, 0);
        result
    }
}
