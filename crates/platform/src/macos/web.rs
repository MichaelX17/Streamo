//! WebKit: página web en una ventana fuera de pantalla con instantáneas.
//!
//! `WebPage` es `Send + Sync` y despacha internamente toda operación de
//! AppKit/WebKit a la cola principal de GCD (`DispatchQueue::main()`), volcando
//! las instantáneas `CGImage` a `FrameBuffer` BGRA8 premultiplicados en una
//! cola global `UserInitiated`.

pub use crate::web_common::WebError;

use crate::frame::FrameBuffer;
use crate::macos::cg;
use crate::macos::cv::{BufferPool, ColorMatrix};
use crate::web_common::validate_url;
use block2::RcBlock;
use dispatch2::{DispatchQoS, DispatchQueue, GlobalQueueIdentifier};
use objc2::rc::{Retained, autoreleasepool};
use objc2::runtime::{NSObject, NSObjectProtocol, ProtocolObject};
use objc2::{DefinedClass, MainThreadMarker, MainThreadOnly, define_class, msg_send};
use objc2_app_kit::{
    NSBackingStoreType, NSColor, NSImage, NSWindow, NSWindowCollectionBehavior, NSWindowSharingType, NSWindowStyleMask,
};
use objc2_core_foundation::{CGPoint, CGRect, CGSize};
use objc2_core_graphics::CGImage;
use objc2_core_video::kCVPixelFormatType_32BGRA;
use objc2_foundation::{NSError, NSNumber, NSObjectNSKeyValueCoding, NSString, NSURL, NSURLRequest, ns_string};
use objc2_web_kit::{
    WKAudiovisualMediaTypes, WKInactiveSchedulingPolicy, WKNavigationDelegate, WKSnapshotConfiguration, WKUserScript,
    WKUserScriptInjectionTime, WKWebView, WKWebViewConfiguration,
};
use std::cell::RefCell;
use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

static NEXT_PAGE_ID: AtomicU64 = AtomicU64::new(1);

pub struct NavIvars {
    terminated: Arc<AtomicBool>,
}

define_class!(
    // SAFETY: NSObject no tiene requisitos de subclase; sólo se usa en el hilo principal.
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[name = "StreamoWebNavDelegate"]
    #[ivars = NavIvars]
    struct NavDelegate;

    // SAFETY: NSObjectProtocol no tiene requisitos adicionales.
    unsafe impl NSObjectProtocol for NavDelegate {}

    // SAFETY: firma idéntica a la de WKNavigationDelegate.
    unsafe impl WKNavigationDelegate for NavDelegate {
        #[unsafe(method(webViewWebContentProcessDidTerminate:))]
        fn web_content_terminated(&self, _view: &WKWebView) {
            self.ivars().terminated.store(true, Ordering::Release);
        }
    }
);

impl NavDelegate {
    fn new(mtm: MainThreadMarker, terminated: Arc<AtomicBool>) -> Retained<Self> {
        let this = Self::alloc(mtm).set_ivars(NavIvars { terminated });
        // SAFETY: `init` de NSObject sobre instancia recién reservada.
        unsafe { msg_send![super(this), init] }
    }
}

type SnapshotCallback = Arc<dyn Fn(Option<FrameBuffer>) + Send + Sync>;

/// Página cargada en una ventana sin bordes fuera de pantalla. Vive sólo en el hilo principal.
struct MainThreadWebPage {
    window: Retained<NSWindow>,
    view: Retained<WKWebView>,
    _delegate: Retained<NavDelegate>,
    terminated: Arc<AtomicBool>,
    alive: Arc<AtomicBool>,
    snapshot: Retained<WKSnapshotConfiguration>,
    completion: RcBlock<dyn Fn(*mut NSImage, *mut NSError)>,
    on_snapshot: SnapshotCallback,
}

thread_local! {
    static PAGES: RefCell<HashMap<u64, MainThreadWebPage>> = RefCell::new(HashMap::new());
}

/// Activa o desactiva la detección de oclusión (método privado, si existe).
/// Fuera de pantalla la ventana cuenta como tapada y WebKit pausa animaciones,
/// vídeos y requestAnimationFrame.
fn set_awake_view(view: &WKWebView, awake: bool) {
    let selector = objc2::sel!(_setWindowOcclusionDetectionEnabled:);
    // SAFETY: respondsToSelector: es de NSObject; el método privado sólo se
    // llama si existe, con su firma (BOOL) → void.
    unsafe {
        let responds: bool = objc2::msg_send![view, respondsToSelector: selector];
        if responds {
            let _: () = objc2::msg_send![view, _setWindowOcclusionDetectionEnabled: !awake];
        }
    }
}

impl MainThreadWebPage {
    fn open(
        mtm: MainThreadMarker,
        (w, h): (f64, f64),
        user_script: Option<&str>,
        pool: Arc<BufferPool>,
        alive: Arc<AtomicBool>,
        terminated: Arc<AtomicBool>,
        on_snapshot: SnapshotCallback,
    ) -> Self {
        let w = if w.is_finite() { w.clamp(1.0, 8192.0) } else { 1.0 };
        let h = if h.is_finite() { h.clamp(1.0, 8192.0) } else { 1.0 };
        let rect = CGRect::new(CGPoint::new(0.0, 0.0), CGSize::new(w, h));
        autoreleasepool(|_| {
            // SAFETY: objetos de AppKit/WebKit creados y usados en el hilo principal
            // (`mtm`); los métodos privados sólo se llaman si existen, con su firma.
            unsafe {
                let config = WKWebViewConfiguration::new(mtm);
                // Fuera de pantalla WebKit pararía los temporizadores y las animaciones.
                config.preferences().setInactiveSchedulingPolicy(WKInactiveSchedulingPolicy::None);
                config.setMediaTypesRequiringUserActionForPlayback(WKAudiovisualMediaTypes::None);
                if let Some(source) = user_script {
                    let script = WKUserScript::initWithSource_injectionTime_forMainFrameOnly(
                        WKUserScript::alloc(mtm),
                        &NSString::from_str(source),
                        WKUserScriptInjectionTime::AtDocumentEnd,
                        true,
                    );
                    config.userContentController().addUserScript(&script);
                }
                let view = WKWebView::initWithFrame_configuration(WKWebView::alloc(mtm), rect, &config);
                let delegate = NavDelegate::new(mtm, terminated.clone());
                let nav_proto: &ProtocolObject<dyn WKNavigationDelegate> = ProtocolObject::from_ref(&*delegate);
                view.setNavigationDelegate(Some(nav_proto));
                // Fondo transparente: los overlays se componen sobre la escena.
                view.setValue_forKey(Some(&NSNumber::new_bool(false)), ns_string!("drawsBackground"));
                // La instantánea es a 1× (un píxel por punto): sin esto WebKit mantiene la
                // página a la escala de la pantalla (Retina 2×), con el cuádruple de
                // píxeles en memoria y en cada repintado para dar la misma imagen.
                let one_x = objc2::sel!(_setOverrideDeviceScaleFactor:);
                let overridden: bool = objc2::msg_send![&*view, respondsToSelector: one_x];
                if overridden {
                    let _: () = objc2::msg_send![&*view, _setOverrideDeviceScaleFactor: 1.0f64];
                }
                set_awake_view(&view, true);

                // Ventana sin bordes lejos de cualquier pantalla pero dentro del espacio de
                // coordenadas de 16 bits con signo de WindowServer ([-32768, 32767]).
                let frame = CGRect::new(CGPoint::new(-16000.0 - w, -16000.0 - h), CGSize::new(w, h));
                let window = NSWindow::initWithContentRect_styleMask_backing_defer(
                    NSWindow::alloc(mtm),
                    frame,
                    NSWindowStyleMask::Borderless,
                    NSBackingStoreType::Buffered,
                    false,
                );
                window.setReleasedWhenClosed(false);
                window.setOpaque(false);
                window.setBackgroundColor(Some(&NSColor::clearColor()));
                window.setHasShadow(false);
                window.setIgnoresMouseEvents(true);
                window.setExcludedFromWindowsMenu(true);
                window.setSharingType(NSWindowSharingType::None);
                // En todos los escritorios: nunca queda «en otro Space» (y pausada).
                window.setCollectionBehavior(
                    NSWindowCollectionBehavior::Transient
                        | NSWindowCollectionBehavior::IgnoresCycle
                        | NSWindowCollectionBehavior::CanJoinAllSpaces,
                );
                // Al ocultar la app (⌘H) AppKit oculta todas sus ventanas: WebKit daba
                // la página por oculta, paraba requestAnimationFrame y el overlay se
                // congelaba en el directo.
                window.setCanHide(false);
                window.setContentView(Some(&view));
                window.setFrame_display(frame, false);
                window.orderBack(None);

                // Instantáneas a 1×: el ancho se da en puntos y la pantalla puede ser Retina
                // (con la escala forzada a 1×, la página ya no lo es).
                let scale = if overridden { 1.0 } else { window.backingScaleFactor().max(1.0) };
                let snapshot = WKSnapshotConfiguration::new(mtm);
                snapshot.setRect(rect);
                snapshot.setAfterScreenUpdates(false);
                snapshot.setSnapshotWidth(Some(&NSNumber::new_f64(w / scale)));

                let alive_cb = alive.clone();
                let on_snapshot_cb = on_snapshot.clone();
                // WebKit conserva el bloque hasta terminar la instantánea, incluso si se cierra la página.
                let completion = RcBlock::new(move |image: *mut NSImage, _error: *mut NSError| {
                    crate::from_system(|| {
                        if !alive_cb.load(Ordering::Acquire) {
                            return;
                        }
                        let cg_img = image
                            .as_ref()
                            .and_then(|image| image.CGImageForProposedRect_context_hints(std::ptr::null_mut(), None, None));
                        let Some(cg_img) = cg_img else {
                            on_snapshot_cb(None);
                            return;
                        };
                        let (pool, alive, on_snapshot) =
                            (pool.clone(), alive_cb.clone(), on_snapshot_cb.clone());
                        DispatchQueue::global_queue(GlobalQueueIdentifier::QualityOfService(
                            DispatchQoS::UserInitiated,
                        ))
                        .exec_async(move || {
                            autoreleasepool(|_| {
                                if !alive.load(Ordering::Acquire) {
                                    return;
                                }
                                let frame = draw_cg_image(&cg_img, &pool).map(FrameBuffer::from);
                                on_snapshot(frame);
                            });
                        });
                    })
                });
                Self { window, view, _delegate: delegate, terminated, alive, snapshot, completion, on_snapshot }
            }
        })
    }

    /// Carga `url` (`file://` da acceso de lectura a su carpeta). `false` si no es válida.
    fn load(&self, url: &str) -> bool {
        autoreleasepool(|_| {
            // SAFETY: vista válida en el hilo principal (los tipos no son Send);
            // se valida que la URL de archivo tenga ruta absoluta no vacía antes
            // de pasarla a WebKit (`fileURLWithPath:@""` devolvería nil y abortaría).
            unsafe {
                if url.starts_with("file://") {
                    let file = NSURL::URLWithString(&NSString::from_str(url)).or_else(|| {
                        let raw = url.strip_prefix("file://")?;
                        if raw.is_empty() || !std::path::Path::new(raw).is_absolute() {
                            return None;
                        }
                        Some(NSURL::fileURLWithPath_isDirectory(&NSString::from_str(raw), false))
                    });
                    let Some(file) = file else { return false };
                    if !file.isFileURL() {
                        return false;
                    }
                    let Some(path) = file.path().map(|p| p.to_string()) else { return false };
                    if path.is_empty() || !std::path::Path::new(&path).is_absolute() {
                        return false;
                    }
                    let Some(dir) = file.URLByDeletingLastPathComponent() else { return false };
                    if !dir.isFileURL() {
                        return false;
                    }
                    self.view.loadFileURL_allowingReadAccessToURL(&file, &dir);
                    true
                } else if let Some(nsurl) = NSURL::URLWithString(&NSString::from_str(url)) {
                    if nsurl.scheme().is_none() {
                        return false;
                    }
                    self.view.loadRequest(&NSURLRequest::requestWithURL(&nsurl));
                    true
                } else {
                    false
                }
            }
        })
    }

    fn set_awake(&self, awake: bool) {
        autoreleasepool(|_| {
            set_awake_view(&self.view, awake);
            if awake {
                self.window.orderBack(None);
            } else {
                self.window.orderOut(None);
            }
        });
    }

    fn snapshot(&self) {
        if self.terminated.load(Ordering::Acquire) {
            (self.on_snapshot)(None);
            return;
        }
        // SAFETY: vista, configuración y bloque válidos; el bloque tiene la firma
        // que espera WebKit, que lo llama en el hilo principal.
        autoreleasepool(|_| unsafe {
            self.view.takeSnapshotWithConfiguration_completionHandler(Some(&self.snapshot), &self.completion)
        });
    }
}

impl Drop for MainThreadWebPage {
    fn drop(&mut self) {
        self.alive.store(false, Ordering::Release);
        autoreleasepool(|_| {
            // SAFETY: vista válida en el hilo principal (MainThreadWebPage no es Send).
            // Cargar HTML vacío detiene audio y WebSockets aunque una instantánea
            // colgada mantenga retenida la vista unos segundos más.
            unsafe {
                self.view.setNavigationDelegate(None);
                self.view.stopLoading();
                self.view.configuration().userContentController().removeAllUserScripts();
                let _ = self.view.loadHTMLString_baseURL(ns_string!(""), None);
            }
            self.window.setContentView(None);
            self.window.orderOut(None);
            self.window.close();
        });
    }
}

/// Vuelca la instantánea `CGImage` en un buffer BGRA premultiplicado con IOSurface.
fn draw_cg_image(cg_img: &CGImage, pool: &BufferPool) -> Option<crate::macos::cv::PixelBuffer> {
    let mut buffer = pool.next_mut()?;
    let color_space = cg::srgb()?;
    buffer.draw_image(cg_img, &color_space).then(|| buffer.into_shared())
}

/// Handle seguro y `Send + Sync` a una página `WKWebView` fuera de pantalla en macOS.
pub struct WebPage {
    id: u64,
    alive: Arc<AtomicBool>,
    terminated: Arc<AtomicBool>,
}

impl WebPage {
    /// Abre una página web fuera de pantalla de `width × height` píxeles, carga `url`,
    /// inyecta opcionalmente `user_script` al final del documento y entrega cada
    /// instantánea BGRA8 premultiplicada a `on_snapshot`.
    pub fn open(
        width: u32,
        height: u32,
        url: &str,
        user_script: Option<&str>,
        on_snapshot: impl Fn(Option<FrameBuffer>) + Send + Sync + 'static,
    ) -> Result<Self, WebError> {
        validate_url(url)?;
        let w = width.clamp(16, 4096);
        let h = height.clamp(16, 4096);
        let pool = BufferPool::new(w, h, kCVPixelFormatType_32BGRA, ColorMatrix::Bt709)
            .map(Arc::new)
            .ok_or_else(|| WebError::InitFailed("no se pudo crear el pool de buffers BGRA8".into()))?;

        let id = NEXT_PAGE_ID.fetch_add(1, Ordering::Relaxed);
        let alive = Arc::new(AtomicBool::new(true));
        let terminated = Arc::new(AtomicBool::new(false));
        let url_owned = url.to_string();
        let script_owned = user_script.map(str::to_string);
        let on_snapshot: SnapshotCallback = Arc::new(on_snapshot);

        let (alive_init, terminated_init) = (alive.clone(), terminated.clone());
        DispatchQueue::main().exec_async(move || {
            if !alive_init.load(Ordering::Acquire) {
                return;
            }
            let Some(mtm) = MainThreadMarker::new() else { return };
            let page = MainThreadWebPage::open(
                mtm,
                (f64::from(w), f64::from(h)),
                script_owned.as_deref(),
                pool,
                alive_init,
                terminated_init,
                on_snapshot,
            );
            if !page.load(&url_owned) {
                log::warn!("URL no válida en una fuente de navegador: {url_owned}");
            }
            PAGES.with(|pages| pages.borrow_mut().insert(id, page));
        });

        Ok(Self { id, alive, terminated })
    }

    /// Bandera activada cuando el proceso `WebContent` de la vista termina inesperadamente.
    pub fn terminated_flag(&self) -> Arc<AtomicBool> {
        self.terminated.clone()
    }

    /// Despierta o duerme la página: dormida, WebKit la pausa del todo y no consume.
    pub fn set_awake(&self, awake: bool) {
        let id = self.id;
        DispatchQueue::main().exec_async(move || {
            PAGES.with(|pages| {
                if let Some(page) = pages.borrow().get(&id) {
                    page.set_awake(awake);
                }
            });
        });
    }

    /// Pide una instantánea; llega a `on_snapshot`.
    pub fn snapshot(&self) {
        let id = self.id;
        DispatchQueue::main().exec_async(move || {
            PAGES.with(|pages| {
                if let Some(page) = pages.borrow().get(&id) {
                    page.snapshot();
                }
            });
        });
    }

    /// Detiene la carga y cierra la ventana (lo mismo que soltarla).
    pub fn close(self) {}
}

impl Drop for WebPage {
    fn drop(&mut self) {
        self.alive.store(false, Ordering::Release);
        let id = self.id;
        DispatchQueue::main().exec_async(move || {
            PAGES.with(|pages| {
                let _ = pages.borrow_mut().remove(&id);
            });
        });
    }
}
