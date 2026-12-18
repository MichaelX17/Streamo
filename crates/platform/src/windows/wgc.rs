//! Captura de pantalla y ventanas en Windows 10/11 mediante Windows.Graphics.Capture (WGC) + Direct3D 11.

use crate::frame::{ColorMatrix, FrameBufferPool, PixelFormat};
use crate::pixel_convert::{copy_bgra8_into, is_capturable_window};
use crate::windows::capture::{FrameCallback, ScreenTarget, Window};
use crate::windows::display::hmonitor_for_id;
use std::ffi::c_void;
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicIsize, AtomicU32, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};
use windows::Foundation::TypedEventHandler;
use windows::Graphics::Capture::{
    Direct3D11CaptureFramePool, GraphicsCaptureItem, GraphicsCaptureSession,
};
use windows::Graphics::DirectX::Direct3D11::IDirect3DDevice;
use windows::Graphics::DirectX::DirectXPixelFormat;
use windows::Graphics::SizeInt32;
use windows::Win32::Foundation::{CloseHandle, HMODULE, HWND, LPARAM, RECT};
use windows::Win32::Graphics::Direct3D::{
    D3D_DRIVER_TYPE_HARDWARE, D3D_DRIVER_TYPE_WARP, D3D_FEATURE_LEVEL_11_0, D3D_FEATURE_LEVEL_11_1,
};
use windows::Win32::Graphics::Direct3D11::{
    D3D11_CPU_ACCESS_READ, D3D11_CREATE_DEVICE_BGRA_SUPPORT, D3D11_MAP_READ,
    D3D11_MAPPED_SUBRESOURCE, D3D11_SDK_VERSION, D3D11_TEXTURE2D_DESC, D3D11_USAGE_STAGING,
    D3D11CreateDevice, ID3D11Device, ID3D11DeviceContext, ID3D11Resource, ID3D11Texture2D,
};
use windows::Win32::Graphics::Dwm::{
    DWMWA_CLOAKED, DWMWA_EXTENDED_FRAME_BOUNDS, DwmGetWindowAttribute,
};
use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_SAMPLE_DESC};
use windows::Win32::Graphics::Dxgi::IDXGIDevice;
use windows::Win32::Graphics::Gdi::HMONITOR;
use windows::Win32::System::Threading::{
    OpenProcess, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION, QueryFullProcessImageNameW,
};
use windows::Win32::System::WinRT::Direct3D11::{
    CreateDirect3D11DeviceFromDXGIDevice, IDirect3DDxgiInterfaceAccess,
};
use windows::Win32::System::WinRT::Graphics::Capture::IGraphicsCaptureItemInterop;
use windows::Win32::System::WinRT::{RO_INIT_MULTITHREADED, RoInitialize, RoUninitialize};
use windows::Win32::UI::WindowsAndMessaging::{
    EnumWindows, GWL_EXSTYLE, GetWindowLongW, GetWindowRect, GetWindowTextLengthW, GetWindowTextW,
    GetWindowThreadProcessId, IsIconic, IsWindow, IsWindowVisible, WS_EX_TOOLWINDOW,
};
use windows::core::{BOOL, Interface, PWSTR, Ref, factory};

/// Convierte un `HWND` Win32 a `u32` (los handles USER en Win64 tienen extensión de signo de 32 bits).
#[inline]
fn hwnd_to_id(hwnd: HWND) -> u32 {
    hwnd.0 as usize as u32
}

/// Reconstruye un `HWND` Win32 a partir de su identificador `u32`.
#[inline]
fn id_to_hwnd(id: u32) -> HWND {
    HWND((id as i32) as isize as *mut c_void)
}

/// Enumera las ventanas de nivel superior visibles y capturables del escritorio Windows.
pub(crate) fn list_windows() -> Vec<Window> {
    let mut windows: Vec<Window> = Vec::new();
    // SAFETY: `enum_windows_proc` cumple la firma `WNDENUMPROC` y `windows` vive
    // durante toda la ejecución síncrona de `EnumWindows`.
    let _ = unsafe { EnumWindows(Some(enum_windows_proc), LPARAM(&mut windows as *mut Vec<Window> as isize)) };
    windows
}

/// SAFETY: Windows invoca este callback síncronamente desde `EnumWindows` con `lparam`
/// apuntando al `Vec<Window>` vivo en `list_windows`.
unsafe extern "system" fn enum_windows_proc(hwnd: HWND, lparam: LPARAM) -> BOOL {
    crate::from_system_or(BOOL(1), || {
        // SAFETY: `hwnd` fue entregado por `EnumWindows`.
        let visible = unsafe { IsWindowVisible(hwnd) }.as_bool();
        // SAFETY: `hwnd` fue entregado por `EnumWindows`.
        let iconic = unsafe { IsIconic(hwnd) }.as_bool();
        if !visible || iconic {
            return BOOL(1);
        }

        let mut cloaked: u32 = 0;
        // SAFETY: `cloaked` es un `u32` válido del tamaño pasado en `cbattribute`.
        let _ = unsafe {
            DwmGetWindowAttribute(
                hwnd,
                DWMWA_CLOAKED,
                (&mut cloaked as *mut u32).cast::<c_void>(),
                std::mem::size_of::<u32>() as u32,
            )
        };
        // SAFETY: `hwnd` es válido durante la enumeración.
        let ex_style = unsafe { GetWindowLongW(hwnd, GWL_EXSTYLE) } as u32;
        let tool_window = (ex_style & WS_EX_TOOLWINDOW.0) != 0;

        let title = window_title(hwnd);
        let (width, height) = window_dimensions(hwnd);
        if !is_capturable_window(visible, iconic, cloaked != 0, tool_window, width, height, &title) {
            return BOOL(1);
        }

        let app = window_app_name(hwnd);
        // SAFETY: `lparam` es el puntero `&mut Vec<Window>` pasado desde `list_windows`.
        let out = unsafe { &mut *(lparam.0 as *mut Vec<Window>) };
        out.push(Window { id: hwnd_to_id(hwnd), title, app, width, height });
        BOOL(1)
    })
}

fn window_title(hwnd: HWND) -> String {
    // SAFETY: `hwnd` es un handle válido entregado por `EnumWindows`.
    let len = unsafe { GetWindowTextLengthW(hwnd) };
    if len <= 0 {
        return String::new();
    }
    let mut buf = vec![0u16; (len as usize) + 1];
    // SAFETY: `buf` tiene longitud suficiente para el texto y el terminador NUL.
    let copied = unsafe { GetWindowTextW(hwnd, &mut buf) };
    if copied <= 0 {
        return String::new();
    }
    String::from_utf16_lossy(&buf[..copied as usize])
}

fn window_dimensions(hwnd: HWND) -> (u32, u32) {
    let mut rect = RECT::default();
    // SAFETY: `rect` es un `RECT` válido del tamaño indicado.
    let dwm_ok = unsafe {
        DwmGetWindowAttribute(
            hwnd,
            DWMWA_EXTENDED_FRAME_BOUNDS,
            (&mut rect as *mut RECT).cast::<c_void>(),
            std::mem::size_of::<RECT>() as u32,
        )
    }
    .is_ok();
    if !dwm_ok {
        // SAFETY: `rect` es un `RECT` válido.
        let _ = unsafe { GetWindowRect(hwnd, &mut rect) };
    }
    let w = (rect.right - rect.left).max(0) as u32;
    let h = (rect.bottom - rect.top).max(0) as u32;
    (w, h)
}

fn window_app_name(hwnd: HWND) -> String {
    let mut pid: u32 = 0;
    // SAFETY: `pid` es un puntero válido a `u32`.
    let _ = unsafe { GetWindowThreadProcessId(hwnd, Some(&mut pid)) };
    if pid == 0 {
        return String::new();
    }
    // SAFETY: `OpenProcess` con `PROCESS_QUERY_LIMITED_INFORMATION` sólo consulta el nombre del proceso.
    let Ok(handle) = (unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) }) else {
        return String::new();
    };
    let mut buf = vec![0u16; 260];
    let mut size = buf.len() as u32;
    // SAFETY: `handle` es un handle de proceso abierto y `buf` tiene `size` elementos `u16`.
    let ok = unsafe {
        QueryFullProcessImageNameW(handle, PROCESS_NAME_WIN32, PWSTR(buf.as_mut_ptr()), &mut size)
    }
    .is_ok();
    // SAFETY: `handle` fue abierto por `OpenProcess` y no se vuelve a usar.
    let _ = unsafe { CloseHandle(handle) };
    if !ok || size == 0 {
        return String::new();
    }
    let full = String::from_utf16_lossy(&buf[..size as usize]);
    Path::new(&full)
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("")
        .to_string()
}

/// Guardia RAII para inicializar/finalizar WinRT en el hilo de captura.
struct RoGuard(bool);

impl RoGuard {
    fn init() -> Self {
        // SAFETY: Inicializa WinRT multihilo en este hilo dedicado.
        let ok = unsafe { RoInitialize(RO_INIT_MULTITHREADED) }.is_ok();
        Self(ok)
    }
}

impl Drop for RoGuard {
    fn drop(&mut self) {
        if self.0 {
            // SAFETY: Emparejado 1:1 con el `RoInitialize` exitoso en el mismo hilo.
            unsafe { RoUninitialize() };
        }
    }
}

/// Flujo activo de captura de pantalla o ventana vía Windows.Graphics.Capture.
pub(crate) struct WgcStream {
    cancelled: Arc<AtomicBool>,
    stopped: Arc<AtomicIsize>,
    fps: Arc<AtomicU32>,
    wake: Arc<(Mutex<bool>, Condvar)>,
    worker: Mutex<Option<JoinHandle<()>>>,
}

impl WgcStream {
    pub(crate) fn start(target: ScreenTarget, fps: u32, on_frame: FrameCallback) -> Option<Self> {
        if !GraphicsCaptureSession::IsSupported().unwrap_or(false) {
            log::warn!("Windows.Graphics.Capture no está soportado en esta versión de Windows");
            return None;
        }
        let cursor = match &target {
            ScreenTarget::Display { cursor, .. } => *cursor,
            ScreenTarget::Window(_) => true,
            ScreenTarget::SystemAudio => return None,
        };
        let cancelled = Arc::new(AtomicBool::new(false));
        let stopped = Arc::new(AtomicIsize::new(0));
        let fps_atom = Arc::new(AtomicU32::new(fps.clamp(1, 120)));
        let wake = Arc::new((Mutex::new(false), Condvar::new()));

        let (tx, rx) = std::sync::mpsc::sync_channel::<bool>(1);
        let c2 = cancelled.clone();
        let s2 = stopped.clone();
        let f2 = fps_atom.clone();
        let w2 = wake.clone();

        let worker = std::thread::Builder::new()
            .name("streamo-wgc".into())
            .spawn(move || {
                wgc_worker(target, cursor, c2, s2, f2, w2, on_frame, tx);
            })
            .ok()?;

        match rx.recv_timeout(Duration::from_secs(5)) {
            Ok(true) => Some(Self {
                cancelled,
                stopped,
                fps: fps_atom,
                wake,
                worker: Mutex::new(Some(worker)),
            }),
            _ => {
                cancelled.store(true, Ordering::Relaxed);
                let _ = worker.join();
                None
            }
        }
    }

    pub(crate) fn set_fps(&self, fps: u32) {
        self.fps.store(fps.clamp(1, 120), Ordering::Relaxed);
    }

    pub(crate) fn stopped_by_system(&self) -> Option<isize> {
        let code = self.stopped.load(Ordering::Relaxed);
        (code != 0).then_some(code)
    }

    pub(crate) fn stop(&self) {
        self.cancelled.store(true, Ordering::Relaxed);
        if let Ok(mut guard) = self.wake.0.lock() {
            *guard = true;
            self.wake.1.notify_all();
        }
        if let Ok(mut guard) = self.worker.lock()
            && let Some(handle) = guard.take()
        {
            let _ = handle.join();
        }
    }
}

impl Drop for WgcStream {
    fn drop(&mut self) {
        self.stop();
    }
}

fn create_d3d11_device() -> windows::core::Result<(ID3D11Device, ID3D11DeviceContext, IDirect3DDevice)> {
    let levels = [D3D_FEATURE_LEVEL_11_1, D3D_FEATURE_LEVEL_11_0];
    let mut device: Option<ID3D11Device> = None;
    let mut context: Option<ID3D11DeviceContext> = None;

    for driver in [D3D_DRIVER_TYPE_HARDWARE, D3D_DRIVER_TYPE_WARP] {
        // SAFETY: `levels` es un slice válido y los punteros de salida apuntan a variables locales.
        let res = unsafe {
            D3D11CreateDevice(
                None,
                driver,
                HMODULE::default(),
                D3D11_CREATE_DEVICE_BGRA_SUPPORT,
                Some(&levels),
                D3D11_SDK_VERSION,
                Some(&mut device),
                None,
                Some(&mut context),
            )
        };
        if res.is_ok() && device.is_some() && context.is_some() {
            break;
        }
    }

    let device = device.ok_or_else(windows::core::Error::from_thread)?;
    let context = context.ok_or_else(windows::core::Error::from_thread)?;
    let dxgi: IDXGIDevice = device.cast()?;
    // SAFETY: `dxgi` es un `IDXGIDevice` válido creado con `D3D11_CREATE_DEVICE_BGRA_SUPPORT`.
    let inspectable = unsafe { CreateDirect3D11DeviceFromDXGIDevice(&dxgi) }?;
    let winrt_device: IDirect3DDevice = inspectable.cast()?;
    Ok((device, context, winrt_device))
}

fn create_capture_item(target: &ScreenTarget) -> windows::core::Result<GraphicsCaptureItem> {
    let interop = factory::<GraphicsCaptureItem, IGraphicsCaptureItemInterop>()?;
    match target {
        ScreenTarget::Display { id, .. } => {
            let hmon = hmonitor_for_id(*id)
                .ok_or_else(|| windows::core::Error::new(windows::Win32::Foundation::E_INVALIDARG, "display not found"))?;
            // SAFETY: `hmon` proviene de `EnumDisplayMonitors` y se pasa a `CreateForMonitor`.
            unsafe { interop.CreateForMonitor(HMONITOR(hmon as *mut c_void)) }
        }
        ScreenTarget::Window(id) => {
            let hwnd = id_to_hwnd(*id);
            // SAFETY: Verifica que `hwnd` sigue existiendo antes de crear el item de captura.
            if !unsafe { IsWindow(Some(hwnd)) }.as_bool() {
                return Err(windows::core::Error::new(windows::Win32::Foundation::E_INVALIDARG, "window not found"));
            }
            // SAFETY: `hwnd` fue validado con `IsWindow`.
            unsafe { interop.CreateForWindow(hwnd) }
        }
        ScreenTarget::SystemAudio => {
            Err(windows::core::Error::new(windows::Win32::Foundation::E_NOTIMPL, "system audio uses WASAPI"))
        }
    }
}

fn create_staging_texture(device: &ID3D11Device, width: u32, height: u32) -> windows::core::Result<ID3D11Texture2D> {
    let desc = D3D11_TEXTURE2D_DESC {
        Width: width,
        Height: height,
        MipLevels: 1,
        ArraySize: 1,
        Format: DXGI_FORMAT_B8G8R8A8_UNORM,
        SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
        Usage: D3D11_USAGE_STAGING,
        BindFlags: 0,
        CPUAccessFlags: D3D11_CPU_ACCESS_READ.0 as u32,
        MiscFlags: 0,
    };
    let mut tex: Option<ID3D11Texture2D> = None;
    // SAFETY: `desc` describe una textura staging BGRA8 de lectura CPU válida.
    unsafe { device.CreateTexture2D(&desc, None, Some(&mut tex)) }?;
    tex.ok_or_else(windows::core::Error::from_thread)
}

#[allow(clippy::too_many_arguments)]
fn wgc_worker(
    target: ScreenTarget,
    cursor: bool,
    cancelled: Arc<AtomicBool>,
    stopped: Arc<AtomicIsize>,
    fps: Arc<AtomicU32>,
    wake: Arc<(Mutex<bool>, Condvar)>,
    on_frame: FrameCallback,
    ready_tx: std::sync::mpsc::SyncSender<bool>,
) {
    let _ro = RoGuard::init();

    let Ok((d3d_device, d3d_context, winrt_device)) = create_d3d11_device() else {
        log::warn!("WGC: no se pudo inicializar Direct3D 11");
        let _ = ready_tx.send(false);
        return;
    };
    let Ok(item) = create_capture_item(&target) else {
        log::warn!("WGC: no se pudo abrir el origen de captura ({target:?})");
        let _ = ready_tx.send(false);
        return;
    };
    let Ok(mut pool_size) = item.Size() else {
        let _ = ready_tx.send(false);
        return;
    };
    if pool_size.Width <= 0 || pool_size.Height <= 0 {
        let _ = ready_tx.send(false);
        return;
    }

    let Ok(frame_pool) = Direct3D11CaptureFramePool::CreateFreeThreaded(
        &winrt_device,
        DirectXPixelFormat::B8G8R8A8UIntNormalized,
        2,
        pool_size,
    ) else {
        let _ = ready_tx.send(false);
        return;
    };

    let Ok(session) = frame_pool.CreateCaptureSession(&item) else {
        let _ = frame_pool.Close();
        let _ = ready_tx.send(false);
        return;
    };
    let _ = session.SetIsCursorCaptureEnabled(cursor);
    let _ = session.SetIsBorderRequired(false);

    // Notifica si la ventana o monitor capturado se cierra.
    let stopped_closed = stopped.clone();
    let wake_closed = wake.clone();
    let _ = item.Closed(&TypedEventHandler::<GraphicsCaptureItem, windows::core::IInspectable>::new(
        move |_sender: Ref<GraphicsCaptureItem>, _args: Ref<windows::core::IInspectable>| {
            stopped_closed.store(-1, Ordering::Relaxed);
            if let Ok(mut guard) = wake_closed.0.lock() {
                *guard = true;
                wake_closed.1.notify_all();
            }
            Ok(())
        },
    ));

    // Despierta al hilo worker cuando llega un fotograma al pool.
    let wake_frame = wake.clone();
    let _ = frame_pool.FrameArrived(&TypedEventHandler::<
        Direct3D11CaptureFramePool,
        windows::core::IInspectable,
    >::new(
        move |_sender: Ref<Direct3D11CaptureFramePool>, _args: Ref<windows::core::IInspectable>| {
            if let Ok(mut guard) = wake_frame.0.lock() {
                *guard = true;
                wake_frame.1.notify_one();
            }
            Ok(())
        },
    ));

    if session.StartCapture().is_err() {
        let _ = session.Close();
        let _ = frame_pool.Close();
        let _ = ready_tx.send(false);
        return;
    }
    let _ = ready_tx.send(true);

    let mut staging: Option<(u32, u32, ID3D11Texture2D)> = None;
    let mut cpu_pool: Option<FrameBufferPool> = None;
    let mut last_emit = Instant::now() - Duration::from_secs(1);

    while !cancelled.load(Ordering::Relaxed) && stopped.load(Ordering::Relaxed) == 0 {
        if let Ok(mut guard) = wake.0.lock() {
            if !*guard {
                let (g, _) = wake.1.wait_timeout(guard, Duration::from_millis(100)).unwrap_or_else(|e| e.into_inner());
                guard = g;
            }
            *guard = false;
        }
        if cancelled.load(Ordering::Relaxed) || stopped.load(Ordering::Relaxed) != 0 {
            break;
        }

        // Drena todos los frames pendientes conservando el más reciente para minimizar latencia.
        let mut latest = None;
        while let Ok(frame) = frame_pool.TryGetNextFrame() {
            latest = Some(frame);
        }
        let Some(frame) = latest else { continue };

        let Ok(content_size) = frame.ContentSize() else { continue };
        if content_size.Width <= 0 || content_size.Height <= 0 {
            continue;
        }
        if content_size != pool_size {
            pool_size = SizeInt32 { Width: content_size.Width, Height: content_size.Height };
            let _ = frame_pool.Recreate(
                &winrt_device,
                DirectXPixelFormat::B8G8R8A8UIntNormalized,
                2,
                pool_size,
            );
            continue;
        }

        let target_fps = fps.load(Ordering::Relaxed).max(1);
        let min_interval = Duration::from_nanos(1_000_000_000 / u64::from(target_fps));
        if last_emit.elapsed() < min_interval {
            continue;
        }

        let Ok(surface) = frame.Surface() else { continue };
        let Ok(access) = surface.cast::<IDirect3DDxgiInterfaceAccess>() else { continue };
        // SAFETY: `surface` proviene de `Direct3D11CaptureFrame` y envuelve un `ID3D11Texture2D`.
        let Ok(src_tex) = (unsafe { access.GetInterface::<ID3D11Texture2D>() }) else { continue };

        let mut src_desc = D3D11_TEXTURE2D_DESC::default();
        // SAFETY: `src_desc` es un puntero válido a `D3D11_TEXTURE2D_DESC`.
        unsafe { src_tex.GetDesc(&mut src_desc) };
        let tex_w = src_desc.Width;
        let tex_h = src_desc.Height;
        let copy_w = (content_size.Width as u32).min(tex_w);
        let copy_h = (content_size.Height as u32).min(tex_h);
        if copy_w == 0 || copy_h == 0 {
            continue;
        }

        if staging.as_ref().is_none_or(|(w, h, _)| *w != tex_w || *h != tex_h) {
            staging = create_staging_texture(&d3d_device, tex_w, tex_h)
                .ok()
                .map(|t| (tex_w, tex_h, t));
        }
        let Some((_, _, ref stg_tex)) = staging else { continue };

        if cpu_pool.as_ref().is_none_or(|p| p.width() != copy_w || p.height() != copy_h) {
            cpu_pool = FrameBufferPool::new(copy_w, copy_h, PixelFormat::Bgra8, ColorMatrix::Bt601Full);
        }
        let Some(ref pool) = cpu_pool else { continue };

        let (Ok(dst_res), Ok(src_res)) = (stg_tex.cast::<ID3D11Resource>(), src_tex.cast::<ID3D11Resource>()) else {
            continue;
        };
        // SAFETY: Ambas texturas pertenecen al mismo `ID3D11Device` y tienen idénticas dimensiones y formato BGRA8.
        unsafe { d3d_context.CopyResource(&dst_res, &src_res) };

        let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
        // SAFETY: `dst_res` es una textura `D3D11_USAGE_STAGING` con `D3D11_CPU_ACCESS_READ`.
        if unsafe { d3d_context.Map(&dst_res, 0, D3D11_MAP_READ, 0, Some(&mut mapped)) }.is_err() {
            continue;
        }
        let pitch = mapped.RowPitch as usize;
        let total = pitch.saturating_mul(copy_h as usize);
        let out_frame = if !mapped.pData.is_null() && total > 0 {
            // SAFETY: `mapped.pData` permanece válido y legible durante `total` bytes hasta `Unmap`.
            let raw = unsafe { std::slice::from_raw_parts(mapped.pData as *const u8, total) };
            pool.next_mut().and_then(|mut dst| {
                copy_bgra8_into(&mut dst, raw, copy_w as usize, copy_h as usize, pitch, true, false)
                    .then(|| dst.into_shared())
            })
        } else {
            None
        };
        // SAFETY: Emparejado con el `Map` exitoso inmediatamente anterior sobre `dst_res`.
        unsafe { d3d_context.Unmap(&dst_res, 0) };

        if let Some(buf) = out_frame {
            last_emit = Instant::now();
            on_frame(buf);
        }
    }

    let _ = session.Close();
    let _ = frame_pool.Close();
}
