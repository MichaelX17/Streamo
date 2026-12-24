//! Fuente de navegador multiplataforma: una página web fuera de pantalla
//! (`WKWebView` en macOS, `WebKitGTK` en Linux, `WebView2` en Windows) de la que
//! se toman instantáneas BGRA8 premultiplicadas a los fps de la fuente.
//!
//! Sólo existe mientras alguna escena que se ve la usa (la sesión de captura se
//! crea y se suelta como las demás) y sólo se capturan instantáneas mientras
//! algo consume frames: el preview está visible o hay emisión o grabación.

use super::capture::FrameSlot;
use super::sys::PixelBuffer;
use crate::config::BrowserSource;
use parking_lot::Mutex;
use platform::frame::FrameBuffer;
use platform::web::{WebError, WebPage};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::time::{Duration, Instant};

/// Una instantánea que no termina en este tiempo: la página está colgada.
const SNAPSHOT_STUCK: Duration = Duration::from_secs(5);
/// Segundos seguidos de instantáneas fallidas (el proceso de la página murió:
/// el motor web no lo relanza solo) tras los que se rehace la página.
const FAILING_SECS: u64 = 3;
/// Entre dos reaperturas de la misma página; si tras rehacerla sigue sin
/// dibujarse, cada vez se espera el doble (hasta `RECREATE_MAX`).
const RECREATE_EVERY: Duration = Duration::from_secs(10);
const RECREATE_MAX: Duration = Duration::from_secs(300);

/// Lo que comparten la página vigente y su reloj de vigilancia.
/// Cada apertura crea su propio `PageHealth` y marca `alive = false` al cerrarla:
/// así un callback rezagado de una página colgada nunca pisa la nueva.
#[derive(Clone)]
struct PageHealth {
    alive: Arc<AtomicBool>,
    /// Hay una instantánea en curso en esta instancia.
    busy: Arc<AtomicBool>,
    /// Instantáneas fallidas seguidas.
    failures: Arc<AtomicU32>,
    /// Instantáneas que salieron bien.
    drawn: Arc<AtomicU64>,
    /// El proceso de renderizado web murió.
    crashed: Arc<AtomicBool>,
}

impl PageHealth {
    fn new(drawn: Arc<AtomicU64>) -> Self {
        Self {
            alive: Arc::new(AtomicBool::new(true)),
            busy: Arc::new(AtomicBool::new(false)),
            failures: Arc::default(),
            drawn,
            crashed: Arc::new(AtomicBool::new(false)),
        }
    }
}

/// Sesión de captura de una página. Al soltarla se cierra la página y se detiene su hilo.
pub struct BrowserCapture {
    stop: Arc<AtomicBool>,
    page: Arc<Mutex<Option<WebPage>>>,
}

/// El primer cambio observado restablece la cadencia completa. No se
/// sobrepasan los fps configurados, incluso si son inferiores a 15.
fn snapshot_stride(fps: u64, still: Duration) -> u64 {
    let floor = match still.as_secs() {
        0 => return 1,
        1..=2 => 30,
        _ => 15,
    };
    (fps / floor).max(1)
}

impl BrowserCapture {
    /// `active`: hay alguien consumiendo frames (preview visible o emisión).
    pub fn start(source: &BrowserSource, slot: Arc<FrameSlot>, active: Arc<AtomicBool>) -> Self {
        let stop = Arc::new(AtomicBool::new(false));
        let drawn = Arc::new(AtomicU64::new(0));
        let mut health = PageHealth::new(drawn.clone());
        let page_slot: Arc<Mutex<Option<WebPage>>> = Arc::new(Mutex::new(None));

        match open_page(source, slot.clone(), health.clone()) {
            Ok(page) => {
                *page_slot.lock() = Some(page);
            }
            Err(WebError::RuntimeUnavailable(msg)) => {
                log::warn!(
                    "Fuente de navegador deshabilitada para {} ({msg})",
                    host_of(&source.url)
                );
                return Self { stop, page: page_slot };
            }
            Err(err) => {
                log::warn!("No se pudo abrir la fuente de navegador de {}: {err}", host_of(&source.url));
                return Self { stop, page: page_slot };
            }
        }

        let fps = source.fps.clamp(1, 60) as u64;
        let interval = Duration::from_nanos(1_000_000_000 / fps);
        let stop_ticker = stop.clone();
        let page_handle = page_slot.clone();
        let page_source = source.clone();
        let spawned = std::thread::Builder::new().name("streamo-browser".into()).spawn(move || {
            let mut next = Instant::now();
            let mut awake = true;
            let (mut generation, mut changed_at) = (slot.generation(), next);
            let mut requested_at = Instant::now();
            let mut recreated_at: Option<Instant> = None;
            let (mut recreate_wait, mut drawn_then) = (RECREATE_EVERY, 0);
            let profile = super::frame_timings_enabled();
            let (mut rate_since, mut rate_drawn, mut rate_shown) = (Instant::now(), 0, slot.generation());
            while !stop_ticker.load(Ordering::Relaxed) {
                next += interval;
                let now = Instant::now();
                if next > now {
                    std::thread::sleep(next - now);
                } else {
                    next = now;
                }
                // Sin consumidores (ventana oculta y sin emisión) la página se duerme.
                let consuming = active.load(Ordering::Relaxed);
                if consuming != awake {
                    awake = consuming;
                    changed_at = Instant::now();
                    if let Some(page) = page_handle.lock().as_ref() {
                        page.set_awake(consuming);
                    }
                }
                let now = Instant::now();
                if !consuming {
                    // La espera de una instantánea sólo cuenta mientras se piden.
                    requested_at = now;
                    continue;
                }
                // Una página colgada no termina su instantánea; una cuyo proceso
                // de renderizado murió lo avisa al momento o acumula fallos. Se rehace.
                let terminated_now = page_handle
                    .lock()
                    .as_ref()
                    .is_some_and(|p| p.terminated_flag().load(Ordering::Acquire));
                let crashed = terminated_now || health.crashed.load(Ordering::Acquire);
                let stuck = health.busy.load(Ordering::Acquire)
                    && now.saturating_duration_since(requested_at) >= SNAPSHOT_STUCK;
                let failing = u64::from(health.failures.load(Ordering::Relaxed)) >= FAILING_SECS * fps;
                let cooldown = if crashed { Duration::from_secs(2) } else { recreate_wait };
                if (crashed || stuck || failing)
                    && recreated_at.is_none_or(|t| now.saturating_duration_since(t) >= cooldown)
                {
                    let drawn_now = drawn.load(Ordering::Relaxed);
                    recreate_wait = if recreated_at.is_some() && drawn_now == drawn_then {
                        (recreate_wait * 2).min(RECREATE_MAX)
                    } else {
                        RECREATE_EVERY
                    };
                    drawn_then = drawn_now;
                    recreated_at = Some(now);
                    requested_at = now;
                    let why = if crashed {
                        "cerró su proceso web"
                    } else if stuck {
                        "no responde"
                    } else {
                        "dejó de dibujarse"
                    };
                    log::warn!("La fuente de navegador de {} {why}: se vuelve a abrir", host_of(&page_source.url));
                    health.alive.store(false, Ordering::Release);
                    let fresh = PageHealth::new(drawn.clone());
                    health = fresh.clone();
                    // Cerrar la instancia anterior antes de abrir la nueva.
                    *page_handle.lock() = None;
                    if !stop_ticker.load(Ordering::Relaxed) {
                        match open_page(&page_source, slot.clone(), fresh) {
                            Ok(new_page) => {
                                if !stop_ticker.load(Ordering::Relaxed) {
                                    *page_handle.lock() = Some(new_page);
                                }
                            }
                            Err(WebError::RuntimeUnavailable(msg)) => {
                                log::warn!(
                                    "Runtime web no disponible al reabrir {} ({msg})",
                                    host_of(&page_source.url)
                                );
                                break;
                            }
                            Err(err) => {
                                log::warn!(
                                    "No se pudo reabrir la fuente de navegador de {}: {err}",
                                    host_of(&page_source.url)
                                );
                            }
                        }
                    }
                    continue;
                }
                if profile && now.saturating_duration_since(rate_since) >= Duration::from_secs(5) {
                    let (total, shown) = (drawn.load(Ordering::Relaxed), slot.generation());
                    let secs = now.saturating_duration_since(rate_since).as_secs_f64();
                    log::info!(
                        "navegador {}: {:.1} instantáneas/s, {:.1} distintas (pedidas a {fps})",
                        host_of(&page_source.url),
                        (total - rate_drawn) as f64 / secs,
                        (shown - rate_shown) as f64 / secs,
                    );
                    (rate_since, rate_drawn, rate_shown) = (now, total, shown);
                }
                if page_source.adaptive_fps {
                    let current = slot.generation();
                    if current != generation || health.failures.load(Ordering::Relaxed) != 0 {
                        (generation, changed_at) = (current, now);
                    }
                    let stride = snapshot_stride(fps, now.saturating_duration_since(changed_at));
                    if stride > 1
                        && now.saturating_duration_since(requested_at) + interval / 4 < interval * stride as u32
                    {
                        continue;
                    }
                }
                // Una instantánea en curso como mucho; sin consumidores, ninguna.
                if health.busy.swap(true, Ordering::AcqRel) {
                    continue;
                }
                requested_at = now;
                let guard = page_handle.lock();
                if let Some(page) = guard.as_ref() {
                    if page.terminated_flag().load(Ordering::Acquire) {
                        health.crashed.store(true, Ordering::Release);
                        health.busy.store(false, Ordering::Release);
                    } else {
                        page.snapshot();
                    }
                } else {
                    health.busy.store(false, Ordering::Release);
                }
            }
            *page_handle.lock() = None;
        });
        if let Err(e) = spawned {
            log::warn!("No se pudo crear el hilo de la fuente de navegador: {e}");
        }
        Self { stop, page: page_slot }
    }
}

impl Drop for BrowserCapture {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        *self.page.lock() = None;
    }
}

/// Sólo el servidor de una URL: las de los overlays llevan su clave en la ruta
/// o en los parámetros, y el registro no debe guardarla.
fn host_of(url: &str) -> &str {
    let rest = url.split_once("://").map_or(url, |(_, rest)| rest);
    rest.split(['/', '?', '#']).next().unwrap_or_default()
}

/// JavaScript que añade `css` a la página como hoja de estilos.
fn css_script(css: &str) -> String {
    let literal = serde_json::to_string(css).unwrap_or_else(|_| "\"\"".into());
    format!(
        "(function(){{var s=document.createElement('style');s.textContent={literal};\
         (document.head||document.documentElement).appendChild(s);}})();"
    )
}

fn open_page(source: &BrowserSource, slot: Arc<FrameSlot>, health: PageHealth) -> Result<WebPage, WebError> {
    let Some(url) = source.resolved_url() else {
        return Err(WebError::InvalidUrl("URL vacía".into()));
    };
    let w = source.width.clamp(16, 4096);
    let h = source.height.clamp(16, 4096);
    let size = (w as usize, h as usize);
    let last = Arc::new(Mutex::new(None::<PixelBuffer>));
    let script = (!source.css.trim().is_empty()).then(|| css_script(&source.css));
    let PageHealth { alive, busy, failures, drawn, crashed: _ } = health;

    WebPage::open(w, h, &url, script.as_deref(), move |frame: Option<FrameBuffer>| {
        if !alive.load(Ordering::Acquire) {
            return;
        }
        let Some(frame) = frame else {
            failures.fetch_add(1, Ordering::Relaxed);
            busy.store(false, Ordering::Release);
            return;
        };
        failures.store(0, Ordering::Relaxed);
        drawn.fetch_add(1, Ordering::Relaxed);
        let pixel_buf = super::sys::into_pixel_buffer(frame);
        // Una página quieta da la misma imagen: no se publica y el
        // compositor no recompone ni repinta el preview por ella.
        let mut last_guard = last.lock();
        if !last_guard.as_ref().is_some_and(|previous| same_pixels(previous, &pixel_buf, size))
            && alive.load(Ordering::Acquire)
        {
            *last_guard = Some(pixel_buf.clone());
            slot.publish(pixel_buf);
        }
        busy.store(false, Ordering::Release);
    })
}

/// ¿Los dos buffers (BGRA del mismo pool) tienen los mismos píxeles?
fn same_pixels(a: &PixelBuffer, b: &PixelBuffer, (w, h): (usize, usize)) -> bool {
    if a == b {
        return true;
    }
    let (Some(lock_a), Some(lock_b)) = (a.lock_read(), b.lock_read()) else { return false };
    let (Some(pa), Some(pb)) = (lock_a.plane(0), lock_b.plane(0)) else { return false };
    let row = w * 4;
    pa.stride >= row
        && pb.stride >= row
        && (0..h).all(|y| {
            let (ra, rb) = (pa.row(y, row), pb.row(y, row));
            ra.len() == row && ra == rb
        })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::BROWSER_DEFAULT_CSS;

    #[test]
    fn logs_never_keep_an_overlay_key() {
        assert_eq!(host_of("https://streamlabs.com/alert-box/v3/SECRET?x=1"), "streamlabs.com");
        assert_eq!(host_of("file:///Users/me/chat.html"), "");
        assert_eq!(host_of("localhost:3000/overlay#k"), "localhost:3000");
    }

    #[test]
    fn css_is_escaped_as_a_js_string() {
        let js = css_script("body { content: \"</style>\" }\n");
        assert!(js.contains(r#"s.textContent="body { content: \"</style>\" }\n""#), "{js}");
    }

    #[test]
    fn idle_browser_preserves_low_rates_and_returns_to_full_speed_on_change() {
        assert_eq!(snapshot_stride(60, Duration::from_secs(4)), 4);
        assert_eq!(snapshot_stride(60, Duration::from_secs(2)), 2);
        assert_eq!(snapshot_stride(30, Duration::from_secs(4)), 2);
        assert_eq!(snapshot_stride(10, Duration::from_secs(4)), 1);
        assert_eq!(snapshot_stride(60, Duration::ZERO), 1);
    }

    #[test]
    fn browser_capture_publishes_transparent_html_to_frame_slot() {
        let dir = std::env::temp_dir().join(format!("streamo-browser-engine-test-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let html_path = dir.join("test.html");
        let html = r#"<!doctype html>
<html>
<head>
<style>
  html, body { margin: 0; padding: 0; width: 100%; height: 100%; background: transparent; overflow: hidden; }
  #pill { position: absolute; left: 16px; top: 16px; width: 96px; height: 48px; background: rgb(30, 144, 255); }
</style>
</head>
<body><div id="pill"></div></body>
</html>"#;
        std::fs::write(&html_path, html).unwrap();

        let source = BrowserSource {
            url: html_path.to_string_lossy().to_string(),
            width: 160,
            height: 96,
            fps: 15,
            adaptive_fps: false,
            css: BROWSER_DEFAULT_CSS.into(),
        };
        let slot = Arc::new(FrameSlot::default());
        let active = Arc::new(AtomicBool::new(true));
        let capture = BrowserCapture::start(&source, slot.clone(), active);

        // Si el entorno no tiene WebKitGTK/display, `page` queda None y no se cuelga.
        if capture.page.lock().is_none() {
            let _ = std::fs::remove_file(&html_path);
            let _ = std::fs::remove_dir(&dir);
            return;
        }

        let deadline = Instant::now() + Duration::from_secs(10);
        let mut verified = false;
        while Instant::now() < deadline {
            if let Some(frame) = slot.get() {
                let lock = frame.lock_read().unwrap();
                let plane = lock.plane(0).unwrap();
                let corner = &plane.row(2, 12)[8..12];
                let pill = &plane.row(40, 204)[200..204];
                if corner[3] == 0 && pill[3] > 240 && pill[0] > 200 {
                    verified = true;
                    break;
                }
            }
            std::thread::sleep(Duration::from_millis(100));
        }

        drop(capture);
        let _ = std::fs::remove_file(&html_path);
        let _ = std::fs::remove_dir(&dir);
        assert!(verified, "BrowserCapture no publicó un fotograma BGRA8 transparente válido en FrameSlot");
    }
}
