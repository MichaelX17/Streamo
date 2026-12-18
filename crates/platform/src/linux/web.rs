//! Fuente de navegador fuera de pantalla en Linux mediante WebKitGTK (`libwebkit2gtk-4.1` / `4.0`)
//! cargado dinámicamente con `dlopen` en un hilo dedicado de GLib/GTK3.
//!
//! No añade dependencias de compilación en C (`pkg-config` / `webkit2gtk-rs`):
//! si `libwebkit2gtk` o el servidor gráfico (Wayland/X11) no están presentes en
//! tiempo de ejecución, `WebPage::open` devuelve `Err(WebError::RuntimeUnavailable(_))`.

pub use crate::web_common::WebError;

use crate::frame::{ColorMatrix, FrameBuffer, FrameBufferPool, PixelFormat};
use crate::web_common::validate_url;
use std::cell::RefCell;
use std::collections::HashMap;
use std::ffi::{CStr, CString, c_char, c_int, c_uint, c_ulong, c_void};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, OnceLock, mpsc};

const WEBKIT_USER_CONTENT_INJECT_TOP_FRAME: c_int = 1;
const WEBKIT_USER_SCRIPT_INJECT_AT_DOCUMENT_END: c_int = 1;
const WEBKIT_SNAPSHOT_REGION_VISIBLE: c_int = 0;
const WEBKIT_SNAPSHOT_OPTIONS_TRANSPARENT_BACKGROUND: c_int = 1 << 1;
const WEBKIT_HARDWARE_ACCELERATION_POLICY_NEVER: c_int = 2;

const CAIRO_SURFACE_TYPE_IMAGE: c_int = 0;
const CAIRO_FORMAT_ARGB32: c_int = 0;
const CAIRO_OPERATOR_SOURCE: c_int = 1;

#[repr(C)]
#[derive(Clone, Copy)]
struct GdkRgba {
    red: f64,
    green: f64,
    blue: f64,
    alpha: f64,
}

type GSourceFunc = extern "C" fn(*mut c_void) -> c_int;
type GClosureNotify = extern "C" fn(*mut c_void, *mut c_void);
type GAsyncReadyCallback = extern "C" fn(*mut c_void, *mut c_void, *mut c_void);

struct WebKitApi {
    _handle: *mut c_void,
    // GLib / GObject
    g_main_loop_new: unsafe extern "C" fn(*mut c_void, c_int) -> *mut c_void,
    g_main_loop_run: unsafe extern "C" fn(*mut c_void),
    g_idle_add: unsafe extern "C" fn(GSourceFunc, *mut c_void) -> c_uint,
    g_signal_connect_data: unsafe extern "C" fn(
        *mut c_void,
        *const c_char,
        *const c_void,
        *mut c_void,
        Option<GClosureNotify>,
        c_int,
    ) -> c_ulong,
    g_error_free: unsafe extern "C" fn(*mut c_void),
    g_object_ref: unsafe extern "C" fn(*mut c_void) -> *mut c_void,
    g_object_unref: unsafe extern "C" fn(*mut c_void),
    // GTK3
    gtk_init_check: unsafe extern "C" fn(*mut c_int, *mut *mut *mut c_char) -> c_int,
    gtk_offscreen_window_new: unsafe extern "C" fn() -> *mut c_void,
    gtk_widget_set_size_request: unsafe extern "C" fn(*mut c_void, c_int, c_int),
    gtk_window_set_default_size: unsafe extern "C" fn(*mut c_void, c_int, c_int),
    gtk_window_resize: unsafe extern "C" fn(*mut c_void, c_int, c_int),
    gtk_container_add: unsafe extern "C" fn(*mut c_void, *mut c_void),
    gtk_widget_show_all: unsafe extern "C" fn(*mut c_void),
    gtk_widget_destroy: unsafe extern "C" fn(*mut c_void),
    // WebKit2GTK
    webkit_web_context_get_default: unsafe extern "C" fn() -> *mut c_void,
    webkit_user_content_manager_new: unsafe extern "C" fn() -> *mut c_void,
    webkit_user_script_new: unsafe extern "C" fn(
        *const c_char,
        c_int,
        c_int,
        *const *const c_char,
        *const *const c_char,
    ) -> *mut c_void,
    webkit_user_content_manager_add_script: unsafe extern "C" fn(*mut c_void, *mut c_void),
    webkit_user_script_unref: unsafe extern "C" fn(*mut c_void),
    webkit_web_view_new_with_user_content_manager: unsafe extern "C" fn(*mut c_void) -> *mut c_void,
    webkit_web_view_get_settings: unsafe extern "C" fn(*mut c_void) -> *mut c_void,
    webkit_settings_set_media_playback_requires_user_gesture: unsafe extern "C" fn(*mut c_void, c_int),
    webkit_settings_set_allow_file_access_from_file_urls: unsafe extern "C" fn(*mut c_void, c_int),
    webkit_settings_set_hardware_acceleration_policy: unsafe extern "C" fn(*mut c_void, c_int),
    webkit_web_view_set_background_color: unsafe extern "C" fn(*mut c_void, *const GdkRgba),
    webkit_web_view_load_uri: unsafe extern "C" fn(*mut c_void, *const c_char),
    webkit_web_view_load_html: unsafe extern "C" fn(*mut c_void, *const c_char, *const c_char),
    webkit_web_view_stop_loading: unsafe extern "C" fn(*mut c_void),
    webkit_web_view_get_snapshot:
        unsafe extern "C" fn(*mut c_void, c_int, c_int, *mut c_void, GAsyncReadyCallback, *mut c_void),
    webkit_web_view_get_snapshot_finish: unsafe extern "C" fn(*mut c_void, *mut c_void, *mut *mut c_void) -> *mut c_void,
    // Cairo
    cairo_surface_flush: unsafe extern "C" fn(*mut c_void),
    cairo_surface_get_type: unsafe extern "C" fn(*mut c_void) -> c_int,
    cairo_image_surface_get_format: unsafe extern "C" fn(*mut c_void) -> c_int,
    cairo_image_surface_get_data: unsafe extern "C" fn(*mut c_void) -> *const u8,
    cairo_image_surface_get_width: unsafe extern "C" fn(*mut c_void) -> c_int,
    cairo_image_surface_get_height: unsafe extern "C" fn(*mut c_void) -> c_int,
    cairo_image_surface_get_stride: unsafe extern "C" fn(*mut c_void) -> c_int,
    cairo_image_surface_create: unsafe extern "C" fn(c_int, c_int, c_int) -> *mut c_void,
    cairo_create: unsafe extern "C" fn(*mut c_void) -> *mut c_void,
    cairo_set_operator: unsafe extern "C" fn(*mut c_void, c_int),
    cairo_set_source_surface: unsafe extern "C" fn(*mut c_void, *mut c_void, f64, f64),
    cairo_paint: unsafe extern "C" fn(*mut c_void),
    cairo_destroy: unsafe extern "C" fn(*mut c_void),
    cairo_surface_destroy: unsafe extern "C" fn(*mut c_void),
}

// SAFETY: `WebKitApi` sólo guarda un handle de `dlopen` (nunca cerrado) y punteros a funciones C inmutables.
unsafe impl Send for WebKitApi {}
// SAFETY: Los punteros de función C cargados con `dlsym` son inmutables y seguros para lectura concurrente.
unsafe impl Sync for WebKitApi {}

impl WebKitApi {
    fn load() -> Result<Self, String> {
        const CANDIDATES: &[&CStr] = &[
            c"libwebkit2gtk-4.1.so.0",
            c"libwebkit2gtk-4.1.so",
            c"libwebkit2gtk-4.0.so.37",
            c"libwebkit2gtk-4.0.so",
        ];
        let mut handle = std::ptr::null_mut();
        for name in CANDIDATES {
            // SAFETY: `name` es un literal C válido terminado en NUL.
            let h = unsafe { libc::dlopen(name.as_ptr(), libc::RTLD_LAZY | libc::RTLD_LOCAL) };
            if !h.is_null() {
                handle = h;
                break;
            }
        }
        if handle.is_null() {
            return Err(
                "No se encontró libwebkit2gtk-4.1.so.0 ni libwebkit2gtk-4.0.so.37 (instala webkit2gtk-4.1)".into(),
            );
        }

        macro_rules! sym {
            ($name:literal, $ty:ty) => {{
                // SAFETY: `handle` es un handle válido de `dlopen` y `$name` termina en NUL.
                let ptr = unsafe { libc::dlsym(handle, concat!($name, "\0").as_ptr().cast()) };
                if ptr.is_null() {
                    return Err(format!("Símbolo faltante en WebKitGTK/GTK3: {}", $name));
                }
                // SAFETY: El puntero devuelto por `dlsym` coincide con la firma C del símbolo.
                unsafe { std::mem::transmute::<*mut c_void, $ty>(ptr) }
            }};
        }

        Ok(Self {
            _handle: handle,
            g_main_loop_new: sym!("g_main_loop_new", unsafe extern "C" fn(*mut c_void, c_int) -> *mut c_void),
            g_main_loop_run: sym!("g_main_loop_run", unsafe extern "C" fn(*mut c_void)),
            g_idle_add: sym!("g_idle_add", unsafe extern "C" fn(GSourceFunc, *mut c_void) -> c_uint),
            g_signal_connect_data: sym!(
                "g_signal_connect_data",
                unsafe extern "C" fn(
                    *mut c_void,
                    *const c_char,
                    *const c_void,
                    *mut c_void,
                    Option<GClosureNotify>,
                    c_int,
                ) -> c_ulong
            ),
            g_error_free: sym!("g_error_free", unsafe extern "C" fn(*mut c_void)),
            g_object_ref: sym!("g_object_ref", unsafe extern "C" fn(*mut c_void) -> *mut c_void),
            g_object_unref: sym!("g_object_unref", unsafe extern "C" fn(*mut c_void)),
            gtk_init_check: sym!("gtk_init_check", unsafe extern "C" fn(*mut c_int, *mut *mut *mut c_char) -> c_int),
            gtk_offscreen_window_new: sym!("gtk_offscreen_window_new", unsafe extern "C" fn() -> *mut c_void),
            gtk_widget_set_size_request: sym!(
                "gtk_widget_set_size_request",
                unsafe extern "C" fn(*mut c_void, c_int, c_int)
            ),
            gtk_window_set_default_size: sym!(
                "gtk_window_set_default_size",
                unsafe extern "C" fn(*mut c_void, c_int, c_int)
            ),
            gtk_window_resize: sym!("gtk_window_resize", unsafe extern "C" fn(*mut c_void, c_int, c_int)),
            gtk_container_add: sym!("gtk_container_add", unsafe extern "C" fn(*mut c_void, *mut c_void)),
            gtk_widget_show_all: sym!("gtk_widget_show_all", unsafe extern "C" fn(*mut c_void)),
            gtk_widget_destroy: sym!("gtk_widget_destroy", unsafe extern "C" fn(*mut c_void)),
            webkit_web_context_get_default: sym!(
                "webkit_web_context_get_default",
                unsafe extern "C" fn() -> *mut c_void
            ),
            webkit_user_content_manager_new: sym!(
                "webkit_user_content_manager_new",
                unsafe extern "C" fn() -> *mut c_void
            ),
            webkit_user_script_new: sym!(
                "webkit_user_script_new",
                unsafe extern "C" fn(
                    *const c_char,
                    c_int,
                    c_int,
                    *const *const c_char,
                    *const *const c_char,
                ) -> *mut c_void
            ),
            webkit_user_content_manager_add_script: sym!(
                "webkit_user_content_manager_add_script",
                unsafe extern "C" fn(*mut c_void, *mut c_void)
            ),
            webkit_user_script_unref: sym!("webkit_user_script_unref", unsafe extern "C" fn(*mut c_void)),
            webkit_web_view_new_with_user_content_manager: sym!(
                "webkit_web_view_new_with_user_content_manager",
                unsafe extern "C" fn(*mut c_void) -> *mut c_void
            ),
            webkit_web_view_get_settings: sym!(
                "webkit_web_view_get_settings",
                unsafe extern "C" fn(*mut c_void) -> *mut c_void
            ),
            webkit_settings_set_media_playback_requires_user_gesture: sym!(
                "webkit_settings_set_media_playback_requires_user_gesture",
                unsafe extern "C" fn(*mut c_void, c_int)
            ),
            webkit_settings_set_allow_file_access_from_file_urls: sym!(
                "webkit_settings_set_allow_file_access_from_file_urls",
                unsafe extern "C" fn(*mut c_void, c_int)
            ),
            webkit_settings_set_hardware_acceleration_policy: sym!(
                "webkit_settings_set_hardware_acceleration_policy",
                unsafe extern "C" fn(*mut c_void, c_int)
            ),
            webkit_web_view_set_background_color: sym!(
                "webkit_web_view_set_background_color",
                unsafe extern "C" fn(*mut c_void, *const GdkRgba)
            ),
            webkit_web_view_load_uri: sym!(
                "webkit_web_view_load_uri",
                unsafe extern "C" fn(*mut c_void, *const c_char)
            ),
            webkit_web_view_load_html: sym!(
                "webkit_web_view_load_html",
                unsafe extern "C" fn(*mut c_void, *const c_char, *const c_char)
            ),
            webkit_web_view_stop_loading: sym!("webkit_web_view_stop_loading", unsafe extern "C" fn(*mut c_void)),
            webkit_web_view_get_snapshot: sym!(
                "webkit_web_view_get_snapshot",
                unsafe extern "C" fn(*mut c_void, c_int, c_int, *mut c_void, GAsyncReadyCallback, *mut c_void)
            ),
            webkit_web_view_get_snapshot_finish: sym!(
                "webkit_web_view_get_snapshot_finish",
                unsafe extern "C" fn(*mut c_void, *mut c_void, *mut *mut c_void) -> *mut c_void
            ),
            cairo_surface_flush: sym!("cairo_surface_flush", unsafe extern "C" fn(*mut c_void)),
            cairo_surface_get_type: sym!("cairo_surface_get_type", unsafe extern "C" fn(*mut c_void) -> c_int),
            cairo_image_surface_get_format: sym!(
                "cairo_image_surface_get_format",
                unsafe extern "C" fn(*mut c_void) -> c_int
            ),
            cairo_image_surface_get_data: sym!(
                "cairo_image_surface_get_data",
                unsafe extern "C" fn(*mut c_void) -> *const u8
            ),
            cairo_image_surface_get_width: sym!(
                "cairo_image_surface_get_width",
                unsafe extern "C" fn(*mut c_void) -> c_int
            ),
            cairo_image_surface_get_height: sym!(
                "cairo_image_surface_get_height",
                unsafe extern "C" fn(*mut c_void) -> c_int
            ),
            cairo_image_surface_get_stride: sym!(
                "cairo_image_surface_get_stride",
                unsafe extern "C" fn(*mut c_void) -> c_int
            ),
            cairo_image_surface_create: sym!(
                "cairo_image_surface_create",
                unsafe extern "C" fn(c_int, c_int, c_int) -> *mut c_void
            ),
            cairo_create: sym!("cairo_create", unsafe extern "C" fn(*mut c_void) -> *mut c_void),
            cairo_set_operator: sym!("cairo_set_operator", unsafe extern "C" fn(*mut c_void, c_int)),
            cairo_set_source_surface: sym!(
                "cairo_set_source_surface",
                unsafe extern "C" fn(*mut c_void, *mut c_void, f64, f64)
            ),
            cairo_paint: sym!("cairo_paint", unsafe extern "C" fn(*mut c_void)),
            cairo_destroy: sym!("cairo_destroy", unsafe extern "C" fn(*mut c_void)),
            cairo_surface_destroy: sym!("cairo_surface_destroy", unsafe extern "C" fn(*mut c_void)),
        })
    }
}

struct GtkRuntime {
    api: &'static WebKitApi,
}

static RUNTIME: OnceLock<Result<GtkRuntime, String>> = OnceLock::new();
static NEXT_PAGE_ID: AtomicU64 = AtomicU64::new(1);

fn runtime() -> Result<&'static GtkRuntime, WebError> {
    let res = RUNTIME.get_or_init(|| {
        let api: &'static WebKitApi = Box::leak(Box::new(WebKitApi::load()?));
        let (tx, rx) = mpsc::sync_channel::<Result<(), String>>(1);
        std::thread::Builder::new()
            .name("streamo-webkit-gtk".into())
            .spawn(move || {
                // SAFETY: `gtk_init_check(NULL, NULL)` es seguro y devuelve FALSE sin abortar si no hay display.
                let ok = unsafe { (api.gtk_init_check)(std::ptr::null_mut(), std::ptr::null_mut()) };
                if ok == 0 {
                    let _ = tx.send(Err(
                        "No se pudo inicializar GTK3 (¿falta DISPLAY / WAYLAND_DISPLAY?)".into(),
                    ));
                    return;
                }
                // SAFETY: Crea un bucle principal sobre el contexto por defecto de GLib.
                let main_loop = unsafe { (api.g_main_loop_new)(std::ptr::null_mut(), 0) };
                if main_loop.is_null() {
                    let _ = tx.send(Err("g_main_loop_new devolvió puntero nulo".into()));
                    return;
                }
                // WebKitGTK registra un `atexit(g_object_unref)` sobre el `WebKitWebContext`
                // por defecto. Como GTK corre en este hilo dedicado (el hilo principal pertenece
                // a GPUI), `exit()` en el hilo principal bajaría el contador a 0 y destruiría
                // `WTF::RunLoop::TimerBase` desde el hilo equivocado (`SIGABRT`). Retener una
                // referencia extra evita esa destrucción en `exit()`; las páginas individuales
                // siguen liberándose con `gtk_widget_destroy` al soltar `WebPage`.
                // SAFETY: Se ejecuta en el hilo de GTK tras `gtk_init_check`; `g_object_ref`
                // sólo se llama si el puntero no es nulo.
                unsafe {
                    let ctx = (api.webkit_web_context_get_default)();
                    if !ctx.is_null() {
                        (api.g_object_ref)(ctx);
                    }
                }
                let _ = tx.send(Ok(()));
                // SAFETY: Ejecuta el bucle principal de GLib indefinidamente en este hilo dedicado.
                unsafe { (api.g_main_loop_run)(main_loop) };
            })
            .map_err(|e| format!("No se pudo lanzar el hilo de WebKitGTK: {e}"))?;
        rx.recv().map_err(|_| "El hilo de WebKitGTK terminó antes de inicializarse".to_string())??;
        Ok(GtkRuntime { api })
    });
    res.as_ref().map_err(|msg| WebError::RuntimeUnavailable(msg.clone()))
}

type IdleTask = Box<dyn FnOnce(&'static WebKitApi) + Send + 'static>;

struct IdlePayload {
    api: &'static WebKitApi,
    task: Option<IdleTask>,
}

extern "C" fn idle_trampoline(data: *mut c_void) -> c_int {
    crate::from_system(|| {
        if data.is_null() {
            return;
        }
        // SAFETY: `data` fue creado con `Box::into_raw` en `dispatch_gtk` y se consume exactamente una vez.
        let mut payload = unsafe { Box::from_raw(data as *mut IdlePayload) };
        if let Some(task) = payload.task.take() {
            task(payload.api);
        }
    });
    0 // G_SOURCE_REMOVE
}

fn dispatch_gtk(rt: &'static GtkRuntime, task: impl FnOnce(&'static WebKitApi) + Send + 'static) {
    let payload = Box::into_raw(Box::new(IdlePayload { api: rt.api, task: Some(Box::new(task)) }));
    // SAFETY: `g_idle_add` es thread-safe en GLib; `idle_trampoline` libera `payload` y devuelve FALSE.
    unsafe {
        (rt.api.g_idle_add)(idle_trampoline, payload.cast());
    }
}

type SnapshotCallback = Arc<dyn Fn(Option<FrameBuffer>) + Send + Sync>;

struct GtkPage {
    window: *mut c_void,
    view: *mut c_void,
    width: u32,
    height: u32,
    pool: Arc<FrameBufferPool>,
    alive: Arc<AtomicBool>,
    terminated: Arc<AtomicBool>,
    on_snapshot: SnapshotCallback,
}

thread_local! {
    static PAGES: RefCell<HashMap<u64, GtkPage>> = RefCell::new(HashMap::new());
}

extern "C" fn on_web_process_terminated(_view: *mut c_void, _reason: c_int, data: *mut c_void) {
    crate::from_system(|| {
        if data.is_null() {
            return;
        }
        // SAFETY: `data` es un `Arc<AtomicBool>` vivo hasta que `drop_terminated_arc` lo libera al destruir la vista.
        let flag = unsafe { &*(data as *const AtomicBool) };
        flag.store(true, Ordering::Release);
    });
}

extern "C" fn drop_terminated_arc(data: *mut c_void, _closure: *mut c_void) {
    if !data.is_null() {
        // SAFETY: Empareja el `Arc::into_raw` pasado a `g_signal_connect_data`.
        unsafe {
            let _ = Arc::from_raw(data as *const AtomicBool);
        }
    }
}

struct SnapshotCtx {
    api: &'static WebKitApi,
    alive: Arc<AtomicBool>,
    width: u32,
    height: u32,
    pool: Arc<FrameBufferPool>,
    on_snapshot: SnapshotCallback,
}

extern "C" fn on_snapshot_ready(source_object: *mut c_void, res: *mut c_void, user_data: *mut c_void) {
    crate::from_system(|| {
        if user_data.is_null() {
            return;
        }
        // SAFETY: `user_data` fue asignado con `Box::into_raw` en `WebPage::snapshot` y se libera aquí.
        let ctx = unsafe { Box::from_raw(user_data as *mut SnapshotCtx) };
        let api = ctx.api;
        let mut err: *mut c_void = std::ptr::null_mut();
        // SAFETY: `source_object` es el `WebKitWebView` y `res` es el `GAsyncResult` de `get_snapshot`.
        let surface = unsafe { (api.webkit_web_view_get_snapshot_finish)(source_object, res, &mut err) };
        if !err.is_null() {
            // SAFETY: `err` es un `GError*` asignado por WebKitGTK.
            unsafe { (api.g_error_free)(err) };
        }
        let frame = if !surface.is_null() && ctx.alive.load(Ordering::Acquire) {
            let copied = copy_cairo_surface(api, surface, ctx.width, ctx.height, &ctx.pool);
            // SAFETY: `surface` fue devuelto por `webkit_web_view_get_snapshot_finish`.
            unsafe { (api.cairo_surface_destroy)(surface) };
            copied
        } else {
            if !surface.is_null() {
                // SAFETY: `surface` fue devuelto por `webkit_web_view_get_snapshot_finish`.
                unsafe { (api.cairo_surface_destroy)(surface) };
            }
            None
        };
        if ctx.alive.load(Ordering::Acquire) {
            (ctx.on_snapshot)(frame);
        }
    });
}

fn copy_cairo_surface(
    api: &'static WebKitApi,
    surface: *mut c_void,
    dst_w: u32,
    dst_h: u32,
    pool: &FrameBufferPool,
) -> Option<FrameBuffer> {
    // SAFETY: `surface` es un `cairo_surface_t*` válido propiedad del llamador.
    unsafe { (api.cairo_surface_flush)(surface) };
    // SAFETY: Consulta de tipo y formato sobre `surface` válido.
    let is_argb_image = unsafe {
        (api.cairo_surface_get_type)(surface) == CAIRO_SURFACE_TYPE_IMAGE
            && (api.cairo_image_surface_get_format)(surface) == CAIRO_FORMAT_ARGB32
    };

    let (img_surface, owned_temp) = if is_argb_image {
        (surface, false)
    } else {
        // SAFETY: Crea una superficie de imagen ARGB32 (BGRA8 premultiplicado en little-endian) y copia `surface`.
        let tmp = unsafe { (api.cairo_image_surface_create)(CAIRO_FORMAT_ARGB32, dst_w as c_int, dst_h as c_int) };
        if tmp.is_null() {
            return None;
        }
        // SAFETY: `tmp` es una superficie Cairo válida recién creada.
        unsafe {
            let cr = (api.cairo_create)(tmp);
            if !cr.is_null() {
                (api.cairo_set_operator)(cr, CAIRO_OPERATOR_SOURCE);
                (api.cairo_set_source_surface)(cr, surface, 0.0, 0.0);
                (api.cairo_paint)(cr);
                (api.cairo_destroy)(cr);
            }
            (api.cairo_surface_flush)(tmp);
        }
        (tmp, true)
    };

    // SAFETY: `img_surface` es una superficie de imagen ARGB32 válida.
    let (data_ptr, src_w, src_h, src_stride) = unsafe {
        (
            (api.cairo_image_surface_get_data)(img_surface),
            (api.cairo_image_surface_get_width)(img_surface),
            (api.cairo_image_surface_get_height)(img_surface),
            (api.cairo_image_surface_get_stride)(img_surface),
        )
    };

    let result = if !data_ptr.is_null() && src_w > 0 && src_h > 0 && src_stride >= src_w * 4 {
        let total_bytes = (src_stride as usize).checked_mul(src_h as usize)?;
        // SAFETY: Cairo garantiza que `data_ptr` apunta a `src_stride * src_h` bytes válidos mientras viva `img_surface`.
        let src_bytes = unsafe { std::slice::from_raw_parts(data_ptr, total_bytes) };
        let copy_w = (src_w as usize).min(dst_w as usize);
        let copy_h = (src_h as usize).min(dst_h as usize);
        let row_bytes = copy_w * 4;

        let mut frame = pool.next_mut()?;
        {
            let mut lock = frame.lock()?;
            let mut plane = lock.plane_mut(0)?;
            if copy_w < dst_w as usize || copy_h < dst_h as usize {
                plane.data.fill(0);
            }
            for y in 0..copy_h {
                let src_off = y * src_stride as usize;
                let src_row = &src_bytes[src_off..src_off + row_bytes];
                let dst_row = plane.row_mut(y, row_bytes);
                if dst_row.len() < row_bytes {
                    return None;
                }
                dst_row.copy_from_slice(src_row);
            }
        }
        Some(frame.into_shared())
    } else {
        None
    };

    if owned_temp {
        // SAFETY: `img_surface` fue creado con `cairo_image_surface_create` en esta función.
        unsafe { (api.cairo_surface_destroy)(img_surface) };
    }
    result
}

/// Página web fuera de pantalla respaldada por WebKitGTK (`GtkOffscreenWindow` + `WebKitWebView`).
pub struct WebPage {
    id: u64,
    rt: &'static GtkRuntime,
    alive: Arc<AtomicBool>,
    terminated: Arc<AtomicBool>,
}

impl WebPage {
    /// Abre una página web fuera de pantalla de `width × height` píxeles, carga `url`,
    /// inyecta `user_script` al final del documento si se indica, y entrega instantáneas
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
        let url_c = CString::new(url).map_err(|_| WebError::InvalidUrl("URL con carácter nulo".into()))?;
        let script_c = user_script.and_then(|s| CString::new(s).ok());

        let id = NEXT_PAGE_ID.fetch_add(1, Ordering::Relaxed);
        let alive = Arc::new(AtomicBool::new(true));
        let terminated = Arc::new(AtomicBool::new(false));
        let on_snapshot: SnapshotCallback = Arc::new(on_snapshot);

        let alive_init = alive.clone();
        let terminated_init = terminated.clone();
        dispatch_gtk(rt, move |api| {
            if !alive_init.load(Ordering::Acquire) {
                return;
            }
            // SAFETY: Se ejecuta en el hilo principal de GTK/GLib ya inicializado con `gtk_init_check`.
            unsafe {
                let manager = (api.webkit_user_content_manager_new)();
                if manager.is_null() {
                    return;
                }
                if let Some(script_c) = &script_c {
                    let script = (api.webkit_user_script_new)(
                        script_c.as_ptr(),
                        WEBKIT_USER_CONTENT_INJECT_TOP_FRAME,
                        WEBKIT_USER_SCRIPT_INJECT_AT_DOCUMENT_END,
                        std::ptr::null(),
                        std::ptr::null(),
                    );
                    if !script.is_null() {
                        (api.webkit_user_content_manager_add_script)(manager, script);
                        (api.webkit_user_script_unref)(script);
                    }
                }
                let view = (api.webkit_web_view_new_with_user_content_manager)(manager);
                (api.g_object_unref)(manager);
                if view.is_null() {
                    return;
                }

                let settings = (api.webkit_web_view_get_settings)(view);
                if !settings.is_null() {
                    (api.webkit_settings_set_media_playback_requires_user_gesture)(settings, 0);
                    (api.webkit_settings_set_allow_file_access_from_file_urls)(settings, 1);
                    // `GtkOffscreenWindow` no soporta contextos OpenGL en GDK: forzar
                    // composición por software evita un aborto de GDK al crear el contexto GL.
                    (api.webkit_settings_set_hardware_acceleration_policy)(
                        settings,
                        WEBKIT_HARDWARE_ACCELERATION_POLICY_NEVER,
                    );
                }

                // Fondo transparente para overlays.
                let transparent = GdkRgba { red: 0.0, green: 0.0, blue: 0.0, alpha: 0.0 };
                (api.webkit_web_view_set_background_color)(view, &transparent);

                // Detectar caída del proceso WebContent.
                let term_ptr = Arc::into_raw(terminated_init.clone()) as *mut c_void;
                (api.g_signal_connect_data)(
                    view,
                    c"web-process-terminated".as_ptr(),
                    on_web_process_terminated as *const c_void,
                    term_ptr,
                    Some(drop_terminated_arc),
                    0,
                );

                let window = (api.gtk_offscreen_window_new)();
                if window.is_null() {
                    (api.gtk_widget_destroy)(view);
                    return;
                }
                (api.gtk_window_set_default_size)(window, w as c_int, h as c_int);
                (api.gtk_widget_set_size_request)(window, w as c_int, h as c_int);
                (api.gtk_widget_set_size_request)(view, w as c_int, h as c_int);
                (api.gtk_container_add)(window, view);
                (api.gtk_window_resize)(window, w as c_int, h as c_int);
                (api.gtk_widget_show_all)(window);

                (api.webkit_web_view_load_uri)(view, url_c.as_ptr());

                PAGES.with(|pages| {
                    pages.borrow_mut().insert(
                        id,
                        GtkPage {
                            window,
                            view,
                            width: w,
                            height: h,
                            pool,
                            alive: alive_init,
                            terminated: terminated_init,
                            on_snapshot,
                        },
                    );
                });
            }
        });

        Ok(Self { id, rt, alive, terminated })
    }

    /// Bandera activada cuando el proceso WebContent termina inesperadamente.
    pub fn terminated_flag(&self) -> Arc<AtomicBool> {
        self.terminated.clone()
    }

    /// Despierta o duerme la página. En WebKitGTK la ventana offscreen se mantiene
    /// realizada para evitar recrear superficies Wayland/X11; cuando `awake == false`
    /// el motor deja de pedir instantáneas.
    pub fn set_awake(&self, _awake: bool) {}

    /// Pide una instantánea asíncrona; el resultado llega a `on_snapshot`.
    pub fn snapshot(&self) {
        let id = self.id;
        dispatch_gtk(self.rt, move |api| {
            PAGES.with(|pages| {
                let pages = pages.borrow();
                let Some(page) = pages.get(&id) else {
                    return;
                };
                if !page.alive.load(Ordering::Acquire) || page.terminated.load(Ordering::Acquire) {
                    (page.on_snapshot)(None);
                    return;
                }
                let ctx = Box::into_raw(Box::new(SnapshotCtx {
                    api,
                    alive: page.alive.clone(),
                    width: page.width,
                    height: page.height,
                    pool: page.pool.clone(),
                    on_snapshot: page.on_snapshot.clone(),
                }));
                // SAFETY: `page.view` es un `WebKitWebView` válido en el hilo de GTK; `on_snapshot_ready` libera `ctx`.
                unsafe {
                    (api.webkit_web_view_get_snapshot)(
                        page.view,
                        WEBKIT_SNAPSHOT_REGION_VISIBLE,
                        WEBKIT_SNAPSHOT_OPTIONS_TRANSPARENT_BACKGROUND,
                        std::ptr::null_mut(),
                        on_snapshot_ready,
                        ctx.cast(),
                    );
                }
            });
        });
    }

    /// Detiene la carga y cierra la ventana fuera de pantalla.
    pub fn close(self) {}
}

impl Drop for WebPage {
    fn drop(&mut self) {
        self.alive.store(false, Ordering::Release);
        let id = self.id;
        dispatch_gtk(self.rt, move |api| {
            let removed = PAGES.with(|pages| pages.borrow_mut().remove(&id));
            if let Some(page) = removed {
                page.alive.store(false, Ordering::Release);
                // SAFETY: Se ejecuta en el hilo de GTK; detiene carga/audio y destruye la ventana offscreen.
                unsafe {
                    (api.webkit_web_view_stop_loading)(page.view);
                    (api.webkit_web_view_load_html)(page.view, c"".as_ptr(), std::ptr::null());
                    (api.gtk_widget_destroy)(page.window);
                }
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{Duration, Instant};

    #[test]
    fn open_rejects_invalid_url() {
        let err = WebPage::open(320, 240, "not-a-url", None, |_| {}).err().unwrap();
        assert!(matches!(err, WebError::InvalidUrl(_)), "{err:?}");
    }

    #[test]
    fn captures_non_blank_transparent_bgra8_frame_from_local_html() {
        let dir = std::env::temp_dir().join(format!("streamo-web-test-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let html_path = dir.join("overlay.html");
        let html = r#"<!doctype html>
<html>
<head>
<style>
  html, body { margin: 0; padding: 0; width: 100%; height: 100%; background: rgba(0,0,0,0); overflow: hidden; }
  #box { position: absolute; left: 20px; top: 20px; width: 80px; height: 60px; background: rgb(220, 40, 60); }
</style>
</head>
<body><div id="box"></div></body>
</html>"#;
        std::fs::write(&html_path, html).unwrap();
        let url = format!("file://{}", html_path.display());

        let (tx, rx) = mpsc::channel::<Option<FrameBuffer>>();
        let page = match WebPage::open(160, 120, &url, None, move |frame| {
            let _ = tx.send(frame);
        }) {
            Ok(page) => page,
            Err(WebError::RuntimeUnavailable(msg)) => {
                // Entorno CI sin display o sin libwebkit2gtk: degradación limpia.
                eprintln!("Omitiendo prueba viva de WebKitGTK: {msg}");
                let _ = std::fs::remove_file(&html_path);
                let _ = std::fs::remove_dir(&dir);
                return;
            }
            Err(err) => panic!("error inesperado al abrir WebPage: {err}"),
        };

        let deadline = Instant::now() + Duration::from_secs(10);
        let mut verified = false;
        while Instant::now() < deadline {
            page.snapshot();
            if let Ok(Some(frame)) = rx.recv_timeout(Duration::from_millis(500)) {
                assert_eq!(frame.width(), 160);
                assert_eq!(frame.height(), 120);
                assert_eq!(frame.known_pixel_format(), Some(PixelFormat::Bgra8));
                let lock = frame.lock_read().unwrap();
                let plane = lock.plane(0).unwrap();
                // Esquina superior izquierda (4, 4) debe ser transparente (alpha == 0).
                let corner = &plane.row(4, 20)[16..20];
                // Centro de la caja roja (50, 50) debe tener rojo alto y alpha opaco.
                let box_px = &plane.row(50, 204)[200..204];
                if corner[3] == 0 && box_px[3] > 240 && box_px[2] > 180 && box_px[1] < 80 {
                    verified = true;
                    break;
                }
            }
            std::thread::sleep(Duration::from_millis(100));
        }

        page.close();
        let _ = std::fs::remove_file(&html_path);
        let _ = std::fs::remove_dir(&dir);
        assert!(verified, "no se recibió ningún fotograma BGRA8 transparente con la caja pintada");
    }
}
