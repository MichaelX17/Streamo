//! Fuente de navegador fuera de pantalla en Windows mediante Microsoft Edge WebView2
//! (`WebView2Loader.dll` cargado dinámicamente con `LoadLibraryW`) en un hilo STA COM dedicado.
//!
//! No requiere enlazar `WebView2LoaderStatic.lib` en compilación: si `WebView2Loader.dll`
//! o el runtime de Edge WebView2 no están instalados, `WebPage::open` devuelve
//! `Err(WebError::RuntimeUnavailable(_))`.

pub use crate::web_common::WebError;

use crate::frame::{ColorMatrix, FrameBuffer, FrameBufferPool, PixelFormat};
use crate::web_common::{decode_png_to_bgra_frame, validate_url};
use std::collections::HashMap;
use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, OnceLock, mpsc};
use windows::Win32::Foundation::{BOOL, HMODULE, HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::System::Com::StructuredStorage::CreateStreamOnHGlobal;
use windows::Win32::System::Com::{
    COINIT_APARTMENTTHREADED, CoInitializeEx, CoUninitialize, IStream, STREAM_SEEK_SET,
};
use windows::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryW};
use windows::Win32::System::Threading::GetCurrentThreadId;
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, GetMessageW, MSG, PostThreadMessageW,
    RegisterClassW, TranslateMessage, WM_APP, WNDCLASSW, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_EX_TRANSPARENT,
    WS_POPUP,
};
use windows::core::{GUID, HRESULT, Interface, PCSTR, PCWSTR, w};

const WM_WEB_TASK: u32 = WM_APP + 1;
const COREWEBVIEW2_CAPTURE_PREVIEW_IMAGE_FORMAT_PNG: u32 = 0;

/// IID de `ICoreWebView2Controller2` (`{C979903E-D4CA-4228-92EB-47EE3FA96EAB}`).
const IID_ICOREWEBVIEW2_CONTROLLER2: GUID = GUID::from_u128(0xc979903e_d4ca_4228_92eb_47ee3fa96eab);

#[repr(C)]
#[derive(Clone, Copy)]
struct CoreWebView2Color {
    a: u8,
    r: u8,
    g: u8,
    b: u8,
}

type CreateEnvFn = unsafe extern "system" fn(
    browser_executable_folder: PCWSTR,
    user_data_folder: PCWSTR,
    environment_options: *mut c_void,
    handler: *mut c_void,
) -> HRESULT;

struct LoaderApi {
    _module: HMODULE,
    create_env: CreateEnvFn,
}

// SAFETY: `HMODULE` de una DLL nunca descargada y puntero a función `extern "system"` inmutable.
unsafe impl Send for LoaderApi {}
// SAFETY: Los punteros de función resueltos con `GetProcAddress` son inmutables.
unsafe impl Sync for LoaderApi {}

impl LoaderApi {
    fn load() -> Result<Self, String> {
        // SAFETY: Literal UTF-16 terminado en NUL pasado a `LoadLibraryW`.
        let module = unsafe { LoadLibraryW(w!("WebView2Loader.dll")) }.map_err(|e| {
            format!(
                "No se pudo cargar WebView2Loader.dll ({e}); instala Microsoft Edge WebView2 Runtime y coloca WebView2Loader.dll junto al ejecutable"
            )
        })?;
        // SAFETY: `module` es un `HMODULE` válido; el nombre del símbolo termina en NUL.
        let proc = unsafe { GetProcAddress(module, PCSTR(c"CreateCoreWebView2EnvironmentWithOptions".as_ptr().cast())) };
        let Some(proc) = proc else {
            return Err("WebView2Loader.dll no exporta CreateCoreWebView2EnvironmentWithOptions".into());
        };
        // SAFETY: Firma oficial de `CreateCoreWebView2EnvironmentWithOptions` en WebView2 SDK.
        let create_env: CreateEnvFn = unsafe { std::mem::transmute::<unsafe extern "system" fn() -> isize, CreateEnvFn>(proc) };
        Ok(Self { _module: module, create_env })
    }
}

// ---------- Vtables COM mínimas de WebView2 (ABI estable de WebView2.h) ----------

#[repr(C)]
struct IUnknownVtbl {
    query_interface: unsafe extern "system" fn(*mut c_void, *const GUID, *mut *mut c_void) -> HRESULT,
    add_ref: unsafe extern "system" fn(*mut c_void) -> u32,
    release: unsafe extern "system" fn(*mut c_void) -> u32,
}

#[inline]
unsafe fn com_release(ptr: *mut c_void) {
    if !ptr.is_null() {
        // SAFETY: `ptr` es un puntero de interfaz COM válido con `IUnknownVtbl` en el primer campo.
        unsafe {
            let vtbl = *(ptr as *const *const IUnknownVtbl);
            ((*vtbl).release)(ptr);
        }
    }
}

#[inline]
unsafe fn com_add_ref(ptr: *mut c_void) {
    if !ptr.is_null() {
        // SAFETY: `ptr` es un puntero de interfaz COM válido.
        unsafe {
            let vtbl = *(ptr as *const *const IUnknownVtbl);
            ((*vtbl).add_ref)(ptr);
        }
    }
}

#[inline]
unsafe fn com_query_interface(ptr: *mut c_void, iid: &GUID) -> Option<*mut c_void> {
    if ptr.is_null() {
        return None;
    }
    let mut out = std::ptr::null_mut();
    // SAFETY: `ptr` es un puntero de interfaz COM válido.
    let hr = unsafe {
        let vtbl = *(ptr as *const *const IUnknownVtbl);
        ((*vtbl).query_interface)(ptr, iid as *const GUID, &mut out)
    };
    if hr.is_ok() && !out.is_null() { Some(out) } else { None }
}

/// Obtiene el puntero a función del slot `index` de una vtable COM.
#[inline]
unsafe fn vtbl_slot(ptr: *mut c_void, index: usize) -> *const c_void {
    // SAFETY: `ptr` apunta a un objeto COM cuya primera palabra es su tabla de funciones virtuales.
    unsafe {
        let vtbl = *(ptr as *const *const *const c_void);
        *vtbl.add(index)
    }
}

// ---------- Objetos COM de callback (1 método Invoke en slot 3) ----------

#[repr(C)]
struct HandlerVtbl<F> {
    base: IUnknownVtbl,
    invoke: F,
}

#[repr(C)]
struct ComHandler<V, S> {
    vtbl: *const V,
    refs: AtomicU32,
    state: S,
}

unsafe extern "system" fn handler_qi<V, S>(
    this: *mut c_void,
    _riid: *const GUID,
    ppv: *mut *mut c_void,
) -> HRESULT {
    if ppv.is_null() {
        return HRESULT(-2147467261); // E_POINTER
    }
    // SAFETY: `this` es nuestro `ComHandler` y `ppv` es no nulo.
    unsafe {
        *ppv = this;
        handler_add_ref::<V, S>(this);
    }
    HRESULT(0)
}

unsafe extern "system" fn handler_add_ref<V, S>(this: *mut c_void) -> u32 {
    // SAFETY: `this` apunta a un `ComHandler<V, S>` vivo.
    let obj = unsafe { &*(this as *const ComHandler<V, S>) };
    obj.refs.fetch_add(1, Ordering::Relaxed) + 1
}

unsafe extern "system" fn handler_release<V, S>(this: *mut c_void) -> u32 {
    // SAFETY: `this` apunta a un `ComHandler<V, S>` asignado con `Box::into_raw`.
    let obj = unsafe { &*(this as *const ComHandler<V, S>) };
    let prev = obj.refs.fetch_sub(1, Ordering::AcqRel);
    if prev == 1 {
        // SAFETY: Última referencia COM; liberamos el `Box`.
        unsafe {
            let _ = Box::from_raw(this as *mut ComHandler<V, S>);
        }
    }
    prev - 1
}

fn new_handler<V, S>(vtbl: &'static V, state: S) -> *mut c_void {
    Box::into_raw(Box::new(ComHandler { vtbl, refs: AtomicU32::new(1), state })).cast()
}

// ---------- Hilo STA COM y cola de tareas ----------

type StaTask = Box<dyn FnOnce(&mut StaState) + Send + 'static>;

struct StaRuntime {
    thread_id: u32,
}

static RUNTIME: OnceLock<Result<StaRuntime, String>> = OnceLock::new();
static NEXT_PAGE_ID: AtomicU64 = AtomicU64::new(1);

struct StaState {
    api: &'static LoaderApi,
    pages: HashMap<u64, WinPage>,
}

type SnapshotCallback = Arc<dyn Fn(Option<FrameBuffer>) + Send + Sync>;

struct WinPage {
    hwnd: HWND,
    controller: *mut c_void,
    webview: *mut c_void,
    width: u32,
    height: u32,
    pool: Arc<FrameBufferPool>,
    alive: Arc<AtomicBool>,
    terminated: Arc<AtomicBool>,
    on_snapshot: SnapshotCallback,
}

impl WinPage {
    fn close_com(&mut self) {
        if !self.webview.is_null() {
            // SAFETY: `ICoreWebView2::Stop` es el slot 43 de la vtable de `ICoreWebView2`.
            unsafe {
                let stop =
                    std::mem::transmute::<*const c_void, unsafe extern "system" fn(*mut c_void) -> HRESULT>(vtbl_slot(
                        self.webview,
                        43,
                    ));
                let _ = stop(self.webview);
                com_release(self.webview);
            }
            self.webview = std::ptr::null_mut();
        }
        if !self.controller.is_null() {
            // SAFETY: `ICoreWebView2Controller::Close` es el slot 24 de la vtable.
            unsafe {
                let close =
                    std::mem::transmute::<*const c_void, unsafe extern "system" fn(*mut c_void) -> HRESULT>(vtbl_slot(
                        self.controller,
                        24,
                    ));
                let _ = close(self.controller);
                com_release(self.controller);
            }
            self.controller = std::ptr::null_mut();
        }
        if !self.hwnd.0.is_null() {
            // SAFETY: `hwnd` fue creado en este hilo STA con `CreateWindowExW`.
            unsafe {
                let _ = DestroyWindow(self.hwnd);
            }
            self.hwnd = HWND::default();
        }
    }
}

impl Drop for WinPage {
    fn drop(&mut self) {
        self.close_com();
    }
}

unsafe extern "system" fn hidden_wnd_proc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    // SAFETY: Procedimiento estándar de ventana Win32.
    unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
}

fn runtime() -> Result<&'static StaRuntime, WebError> {
    let res = RUNTIME.get_or_init(|| {
        let api: &'static LoaderApi = Box::leak(Box::new(LoaderApi::load()?));
        let (tx, rx) = mpsc::sync_channel::<Result<u32, String>>(1);
        std::thread::Builder::new()
            .name("streamo-webview2".into())
            .spawn(move || {
                // SAFETY: Inicializa COM en modo STA para este hilo dedicado de WebView2.
                let hr = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) };
                if hr.is_err() {
                    let _ = tx.send(Err(format!("CoInitializeEx STA falló: {hr:?}")));
                    return;
                }
                let class_name = w!("StreamoOffscreenWebHost");
                let wc = WNDCLASSW {
                    lpfnWndProc: Some(hidden_wnd_proc),
                    lpszClassName: class_name,
                    ..Default::default()
                };
                // SAFETY: Registro de clase de ventana Win32 con nombre literal válido.
                unsafe {
                    let _ = RegisterClassW(&wc);
                }
                // SAFETY: Consulta el identificador Win32 del hilo actual.
                let tid = unsafe { GetCurrentThreadId() };
                let mut msg = MSG::default();
                let _ = tx.send(Ok(tid));
                let mut state = StaState { api, pages: HashMap::new() };
                // SAFETY: Bucle estándar de mensajes Win32 en el hilo STA.
                while unsafe { GetMessageW(&mut msg, None, 0, 0) }.as_bool() {
                    if msg.message == WM_WEB_TASK && msg.lParam.0 != 0 {
                        // SAFETY: `lParam` fue creado con `Box::into_raw` en `dispatch_sta`.
                        let task = unsafe { Box::from_raw(msg.lParam.0 as *mut StaTask) };
                        crate::from_system(|| task(&mut state));
                        continue;
                    }
                    // SAFETY: Traducción y despacho estándar de mensajes Win32.
                    unsafe {
                        let _ = TranslateMessage(&msg);
                        DispatchMessageW(&msg);
                    }
                }
                state.pages.clear();
                // SAFETY: Empareja `CoInitializeEx` al salir del hilo.
                unsafe { CoUninitialize() };
            })
            .map_err(|e| format!("No se pudo crear el hilo STA de WebView2: {e}"))?;
        let thread_id =
            rx.recv().map_err(|_| "El hilo STA de WebView2 terminó antes de inicializarse".to_string())??;
        Ok(StaRuntime { thread_id })
    });
    res.as_ref().map_err(|msg| WebError::RuntimeUnavailable(msg.clone()))
}

fn dispatch_sta(rt: &'static StaRuntime, task: impl FnOnce(&mut StaState) + Send + 'static) {
    let boxed: Box<StaTask> = Box::new(Box::new(task));
    let ptr = Box::into_raw(boxed);
    // SAFETY: Envía un puntero `Box<StaTask>` al hilo STA, que lo libera al procesarlo.
    let res = unsafe { PostThreadMessageW(rt.thread_id, WM_WEB_TASK, WPARAM(0), LPARAM(ptr as isize)) };
    if res.is_err() {
        // SAFETY: El mensaje no se encoló; recuperamos y liberamos `ptr` para no fugarlo.
        unsafe {
            let _ = Box::from_raw(ptr);
        }
    }
}

fn to_wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

// ---------- Handlers COM para creación de entorno, controlador, crash y captura ----------

struct EnvCreatedState {
    id: u64,
    rt: &'static StaRuntime,
    hwnd: HWND,
    width: u32,
    height: u32,
    url: Vec<u16>,
    user_script: Option<Vec<u16>>,
    alive: Arc<AtomicBool>,
    terminated: Arc<AtomicBool>,
}

type EnvInvokeFn = unsafe extern "system" fn(*mut c_void, HRESULT, *mut c_void) -> HRESULT;
static ENV_VTBL: HandlerVtbl<EnvInvokeFn> = HandlerVtbl {
    base: IUnknownVtbl {
        query_interface: handler_qi::<HandlerVtbl<EnvInvokeFn>, EnvCreatedState>,
        add_ref: handler_add_ref::<HandlerVtbl<EnvInvokeFn>, EnvCreatedState>,
        release: handler_release::<HandlerVtbl<EnvInvokeFn>, EnvCreatedState>,
    },
    invoke: on_env_created,
};

unsafe extern "system" fn on_env_created(this: *mut c_void, result: HRESULT, env: *mut c_void) -> HRESULT {
    crate::from_system(|| {
        if result.is_err() || env.is_null() {
            log::warn!("WebView2: CreateCoreWebView2EnvironmentWithOptions falló: {result:?}");
            return;
        }
        // SAFETY: `this` es un `ComHandler` vivo durante la llamada COM.
        let st = unsafe { &(*(this as *const ComHandler<HandlerVtbl<EnvInvokeFn>, EnvCreatedState>)).state };
        if !st.alive.load(Ordering::Acquire) {
            return;
        }
        let ctrl_handler = new_handler(
            &CTRL_VTBL,
            CtrlCreatedState {
                id: st.id,
                rt: st.rt,
                width: st.width,
                height: st.height,
                url: st.url.clone(),
                user_script: st.user_script.clone(),
                alive: st.alive.clone(),
                terminated: st.terminated.clone(),
            },
        );
        // SAFETY: `ICoreWebView2Environment::CreateCoreWebView2Controller` es el slot 3 de la vtable.
        unsafe {
            let create_ctrl = std::mem::transmute::<
                *const c_void,
                unsafe extern "system" fn(*mut c_void, HWND, *mut c_void) -> HRESULT,
            >(vtbl_slot(env, 3));
            let _ = create_ctrl(env, st.hwnd, ctrl_handler);
            com_release(ctrl_handler);
        }
    });
    HRESULT(0)
}

struct CtrlCreatedState {
    id: u64,
    rt: &'static StaRuntime,
    width: u32,
    height: u32,
    url: Vec<u16>,
    user_script: Option<Vec<u16>>,
    alive: Arc<AtomicBool>,
    terminated: Arc<AtomicBool>,
}

type CtrlInvokeFn = unsafe extern "system" fn(*mut c_void, HRESULT, *mut c_void) -> HRESULT;
static CTRL_VTBL: HandlerVtbl<CtrlInvokeFn> = HandlerVtbl {
    base: IUnknownVtbl {
        query_interface: handler_qi::<HandlerVtbl<CtrlInvokeFn>, CtrlCreatedState>,
        add_ref: handler_add_ref::<HandlerVtbl<CtrlInvokeFn>, CtrlCreatedState>,
        release: handler_release::<HandlerVtbl<CtrlInvokeFn>, CtrlCreatedState>,
    },
    invoke: on_ctrl_created,
};

unsafe extern "system" fn on_ctrl_created(this: *mut c_void, result: HRESULT, ctrl: *mut c_void) -> HRESULT {
    crate::from_system(|| {
        if result.is_err() || ctrl.is_null() {
            log::warn!("WebView2: CreateCoreWebView2Controller falló: {result:?}");
            return;
        }
        // SAFETY: `this` es un `ComHandler` vivo durante la llamada COM.
        let st = unsafe { &(*(this as *const ComHandler<HandlerVtbl<CtrlInvokeFn>, CtrlCreatedState>)).state };
        if !st.alive.load(Ordering::Acquire) {
            return;
        }
        // SAFETY: Configura dimensiones, transparencia y navegación en `ICoreWebView2Controller` / `ICoreWebView2`.
        unsafe {
            let bounds = RECT { left: 0, top: 0, right: st.width as i32, bottom: st.height as i32 };
            let put_bounds = std::mem::transmute::<
                *const c_void,
                unsafe extern "system" fn(*mut c_void, RECT) -> HRESULT,
            >(vtbl_slot(ctrl, 6));
            let _ = put_bounds(ctrl, bounds);

            let put_visible = std::mem::transmute::<
                *const c_void,
                unsafe extern "system" fn(*mut c_void, BOOL) -> HRESULT,
            >(vtbl_slot(ctrl, 4));
            let _ = put_visible(ctrl, BOOL(1));

            // Fondo transparente vía ICoreWebView2Controller2::put_DefaultBackgroundColor (slot 27).
            if let Some(ctrl2) = com_query_interface(ctrl, &IID_ICOREWEBVIEW2_CONTROLLER2) {
                let put_bg = std::mem::transmute::<
                    *const c_void,
                    unsafe extern "system" fn(*mut c_void, CoreWebView2Color) -> HRESULT,
                >(vtbl_slot(ctrl2, 27));
                let _ = put_bg(ctrl2, CoreWebView2Color { a: 0, r: 0, g: 0, b: 0 });
                com_release(ctrl2);
            }

            let mut webview = std::ptr::null_mut();
            let get_wv = std::mem::transmute::<
                *const c_void,
                unsafe extern "system" fn(*mut c_void, *mut *mut c_void) -> HRESULT,
            >(vtbl_slot(ctrl, 25));
            if get_wv(ctrl, &mut webview).is_err() || webview.is_null() {
                return;
            }

            // Registrar detección de fallo del proceso WebView2 (`add_ProcessFailed`, slot 25).
            let pf_handler = new_handler(&PROCESS_FAILED_VTBL, st.terminated.clone());
            let mut token = 0i64;
            let add_pf = std::mem::transmute::<
                *const c_void,
                unsafe extern "system" fn(*mut c_void, *mut c_void, *mut i64) -> HRESULT,
            >(vtbl_slot(webview, 25));
            let _ = add_pf(webview, pf_handler, &mut token);
            com_release(pf_handler);

            // Inyectar script de usuario (`AddScriptToExecuteOnDocumentCreated`, slot 27).
            if let Some(script) = &st.user_script {
                let add_script = std::mem::transmute::<
                    *const c_void,
                    unsafe extern "system" fn(*mut c_void, PCWSTR, *mut c_void) -> HRESULT,
                >(vtbl_slot(webview, 27));
                let _ = add_script(webview, PCWSTR(script.as_ptr()), std::ptr::null_mut());
            }

            // Navegar a la URL (`Navigate`, slot 5).
            let navigate = std::mem::transmute::<
                *const c_void,
                unsafe extern "system" fn(*mut c_void, PCWSTR) -> HRESULT,
            >(vtbl_slot(webview, 5));
            let _ = navigate(webview, PCWSTR(st.url.as_ptr()));

            // Retener `ctrl` y pasar la propiedad de `(ctrl, webview)` a `StaState::pages`.
            com_add_ref(ctrl);
            let id = st.id;
            let ctrl_raw = ctrl as usize;
            let wv_raw = webview as usize;
            dispatch_sta(st.rt, move |state| {
                if let Some(page) = state.pages.get_mut(&id) {
                    page.controller = ctrl_raw as *mut c_void;
                    page.webview = wv_raw as *mut c_void;
                } else {
                    com_release(wv_raw as *mut c_void);
                    com_release(ctrl_raw as *mut c_void);
                }
            });
        }
    });
    HRESULT(0)
}

type ProcessFailedInvokeFn = unsafe extern "system" fn(*mut c_void, *mut c_void, *mut c_void) -> HRESULT;
static PROCESS_FAILED_VTBL: HandlerVtbl<ProcessFailedInvokeFn> = HandlerVtbl {
    base: IUnknownVtbl {
        query_interface: handler_qi::<HandlerVtbl<ProcessFailedInvokeFn>, Arc<AtomicBool>>,
        add_ref: handler_add_ref::<HandlerVtbl<ProcessFailedInvokeFn>, Arc<AtomicBool>>,
        release: handler_release::<HandlerVtbl<ProcessFailedInvokeFn>, Arc<AtomicBool>>,
    },
    invoke: on_process_failed,
};

unsafe extern "system" fn on_process_failed(
    this: *mut c_void,
    _sender: *mut c_void,
    _args: *mut c_void,
) -> HRESULT {
    crate::from_system(|| {
        // SAFETY: `this` es un `ComHandler` vivo durante la invocación del evento.
        let flag = unsafe { &(*(this as *const ComHandler<HandlerVtbl<ProcessFailedInvokeFn>, Arc<AtomicBool>>)).state };
        flag.store(true, Ordering::Release);
    });
    HRESULT(0)
}

struct CapturePreviewState {
    stream: IStream,
    width: u32,
    height: u32,
    pool: Arc<FrameBufferPool>,
    alive: Arc<AtomicBool>,
    on_snapshot: SnapshotCallback,
}

type CaptureInvokeFn = unsafe extern "system" fn(*mut c_void, HRESULT) -> HRESULT;
static CAPTURE_VTBL: HandlerVtbl<CaptureInvokeFn> = HandlerVtbl {
    base: IUnknownVtbl {
        query_interface: handler_qi::<HandlerVtbl<CaptureInvokeFn>, CapturePreviewState>,
        add_ref: handler_add_ref::<HandlerVtbl<CaptureInvokeFn>, CapturePreviewState>,
        release: handler_release::<HandlerVtbl<CaptureInvokeFn>, CapturePreviewState>,
    },
    invoke: on_capture_preview,
};

unsafe extern "system" fn on_capture_preview(this: *mut c_void, result: HRESULT) -> HRESULT {
    crate::from_system(|| {
        // SAFETY: `this` es un `ComHandler` vivo durante la invocación del callback.
        let st = unsafe { &(*(this as *const ComHandler<HandlerVtbl<CaptureInvokeFn>, CapturePreviewState>)).state };
        if !st.alive.load(Ordering::Acquire) {
            return;
        }
        let frame = if result.is_ok() {
            read_istream_bytes(&st.stream)
                .and_then(|png| decode_png_to_bgra_frame(&png, st.width, st.height, &st.pool))
        } else {
            None
        };
        if st.alive.load(Ordering::Acquire) {
            (st.on_snapshot)(frame);
        }
    });
    HRESULT(0)
}

fn read_istream_bytes(stream: &IStream) -> Option<Vec<u8>> {
    // SAFETY: `IStream` válido creado con `CreateStreamOnHGlobal`.
    unsafe {
        stream.Seek(0, STREAM_SEEK_SET, None).ok()?;
    }
    let mut out = Vec::new();
    let mut chunk = [0u8; 16_384];
    loop {
        let mut read = 0u32;
        // SAFETY: `chunk` es un buffer válido de 16 KiB en la pila.
        let hr = unsafe { stream.Read(chunk.as_mut_ptr().cast(), chunk.len() as u32, Some(&mut read)) };
        if hr.is_err() {
            return None;
        }
        if read == 0 {
            break;
        }
        out.extend_from_slice(&chunk[..read as usize]);
        if (read as usize) < chunk.len() {
            break;
        }
    }
    Some(out)
}

/// Página web fuera de pantalla respaldada por Microsoft Edge WebView2 en Windows.
pub struct WebPage {
    id: u64,
    rt: &'static StaRuntime,
    alive: Arc<AtomicBool>,
    terminated: Arc<AtomicBool>,
}

impl WebPage {
    /// Abre una página web fuera de pantalla de `width × height` píxeles, carga `url`,
    /// inyecta `user_script` al crear el documento si se indica, y entrega instantáneas
    /// BGRA8 premultiplicadas a `on_snapshot`.
    pub fn open(
        width: u32,
        height: u32,
        url: &str,
        user_script: Option<&str>,
        on_snapshot: impl Fn(Option<FrameBuffer>) + Send + Sync + 'static,
    ) -> Result<Self, WebError> {
        validate_url(url)?;
        let rt = runtime()?;
        let w = width.clamp(16, 4096);
        let h = height.clamp(16, 4096);
        let pool = FrameBufferPool::new(w, h, PixelFormat::Bgra8, ColorMatrix::Bt709Video)
            .map(Arc::new)
            .ok_or_else(|| WebError::InitFailed("no se pudo crear el pool de buffers BGRA8".into()))?;

        let id = NEXT_PAGE_ID.fetch_add(1, Ordering::Relaxed);
        let alive = Arc::new(AtomicBool::new(true));
        let terminated = Arc::new(AtomicBool::new(false));
        let on_snapshot: SnapshotCallback = Arc::new(on_snapshot);
        let url_w = to_wide(url);
        let script_w = user_script.map(to_wide);

        let alive_init = alive.clone();
        let terminated_init = terminated.clone();
        dispatch_sta(rt, move |state| {
            if !alive_init.load(Ordering::Acquire) {
                return;
            }
            // SAFETY: Crea una ventana anfitriona oculta fuera de pantalla en el hilo STA.
            let hwnd = unsafe {
                CreateWindowExW(
                    WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE | WS_EX_TRANSPARENT,
                    w!("StreamoOffscreenWebHost"),
                    w!(""),
                    WS_POPUP,
                    -16000,
                    -16000,
                    w as i32,
                    h as i32,
                    None,
                    None,
                    None,
                    None,
                )
            };
            let Ok(hwnd) = hwnd else {
                log::warn!("WebView2: CreateWindowExW falló");
                return;
            };

            state.pages.insert(
                id,
                WinPage {
                    hwnd,
                    controller: std::ptr::null_mut(),
                    webview: std::ptr::null_mut(),
                    width: w,
                    height: h,
                    pool,
                    alive: alive_init.clone(),
                    terminated: terminated_init.clone(),
                    on_snapshot,
                },
            );

            let env_handler = new_handler(
                &ENV_VTBL,
                EnvCreatedState {
                    id,
                    rt,
                    hwnd,
                    width: w,
                    height: h,
                    url: url_w,
                    user_script: script_w,
                    alive: alive_init,
                    terminated: terminated_init,
                },
            );
            // SAFETY: Llama a `CreateCoreWebView2EnvironmentWithOptions` en el hilo STA.
            unsafe {
                let _ = (state.api.create_env)(PCWSTR::null(), PCWSTR::null(), std::ptr::null_mut(), env_handler);
                com_release(env_handler);
            }
        });

        Ok(Self { id, rt, alive, terminated })
    }

    /// Bandera activada cuando el proceso de renderizado WebView2 falla.
    pub fn terminated_flag(&self) -> Arc<AtomicBool> {
        self.terminated.clone()
    }

    /// Despierta o duerme la página mediante `ICoreWebView2Controller::put_IsVisible`.
    pub fn set_awake(&self, awake: bool) {
        let id = self.id;
        dispatch_sta(self.rt, move |state| {
            let Some(page) = state.pages.get(&id) else {
                return;
            };
            if !page.controller.is_null() {
                // SAFETY: `ICoreWebView2Controller::put_IsVisible` es el slot 4 de la vtable.
                unsafe {
                    let put_visible = std::mem::transmute::<
                        *const c_void,
                        unsafe extern "system" fn(*mut c_void, BOOL) -> HRESULT,
                    >(vtbl_slot(page.controller, 4));
                    let _ = put_visible(page.controller, BOOL(i32::from(awake)));
                }
            }
        });
    }

    /// Pide una instantánea PNG mediante `ICoreWebView2::CapturePreview` y entrega un `FrameBuffer` BGRA8.
    pub fn snapshot(&self) {
        let id = self.id;
        dispatch_sta(self.rt, move |state| {
            let Some(page) = state.pages.get(&id) else {
                return;
            };
            if !page.alive.load(Ordering::Acquire) || page.terminated.load(Ordering::Acquire) {
                (page.on_snapshot)(None);
                return;
            }
            if page.webview.is_null() {
                (page.on_snapshot)(None);
                return;
            }
            // SAFETY: Crea un `IStream` en memoria con propiedad automática del bloque HGLOBAL.
            let Ok(stream) = (unsafe { CreateStreamOnHGlobal(Default::default(), true) }) else {
                (page.on_snapshot)(None);
                return;
            };
            let stream_raw = stream.as_raw();
            let handler = new_handler(
                &CAPTURE_VTBL,
                CapturePreviewState {
                    stream,
                    width: page.width,
                    height: page.height,
                    pool: page.pool.clone(),
                    alive: page.alive.clone(),
                    on_snapshot: page.on_snapshot.clone(),
                },
            );
            // SAFETY: `ICoreWebView2::CapturePreview` es el slot 30 de la vtable de `ICoreWebView2`.
            unsafe {
                let capture = std::mem::transmute::<
                    *const c_void,
                    unsafe extern "system" fn(*mut c_void, u32, *mut c_void, *mut c_void) -> HRESULT,
                >(vtbl_slot(page.webview, 30));
                let hr = capture(
                    page.webview,
                    COREWEBVIEW2_CAPTURE_PREVIEW_IMAGE_FORMAT_PNG,
                    stream_raw,
                    handler,
                );
                com_release(handler);
                if hr.is_err() {
                    (page.on_snapshot)(None);
                }
            }
        });
    }

    /// Detiene la carga y cierra la ventana fuera de pantalla.
    pub fn close(self) {}
}

impl Drop for WebPage {
    fn drop(&mut self) {
        self.alive.store(false, Ordering::Release);
        let id = self.id;
        dispatch_sta(self.rt, move |state| {
            if let Some(page) = state.pages.remove(&id) {
                page.alive.store(false, Ordering::Release);
            }
        });
    }
}
