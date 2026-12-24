//! Enumeración de ventanas y captura X11 de respaldo mediante `x11rb`.
//!
//! Se usa para listar ventanas de escritorio en X11/XWayland y como respaldo de
//! captura cuando `xdg-desktop-portal` o PipeWire no están disponibles en una
//! sesión X11 (p. ej. Xvfb o gestores de ventanas sin portal).

use crate::frame::{ColorMatrix, FrameBufferPool, PixelFormat};
use crate::linux::capture::{Display, FrameCallback, Window};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicU32, Ordering};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};
use x11rb::connection::Connection;
use x11rb::protocol::xproto::{AtomEnum, ConnectionExt, ImageFormat, MapState};
use x11rb::rust_connection::RustConnection;

fn intern(conn: &RustConnection, name: &[u8]) -> Option<u32> {
    conn.intern_atom(false, name).ok()?.reply().ok().map(|r| r.atom)
}

fn get_string_prop_typed(conn: &RustConnection, win: u32, atom: u32, prop_type: u32) -> Option<String> {
    let reply = conn
        .get_property(false, win, atom, prop_type, 0, 1024)
        .ok()?
        .reply()
        .ok()?;
    if reply.value.is_empty() {
        return None;
    }
    let text = String::from_utf8_lossy(&reply.value);
    let first = text.split('\0').next().unwrap_or("").trim();
    (!first.is_empty()).then(|| first.to_string())
}

fn get_string_prop(conn: &RustConnection, win: u32, atom: u32) -> Option<String> {
    get_string_prop_typed(conn, win, atom, AtomEnum::ANY.into())
}

fn get_wm_class(conn: &RustConnection, win: u32) -> Option<String> {
    let reply = conn
        .get_property(false, win, AtomEnum::WM_CLASS, AtomEnum::STRING, 0, 256)
        .ok()?
        .reply()
        .ok()?;
    if reply.value.is_empty() {
        return None;
    }
    let parts: Vec<&str> = reply
        .value
        .split(|&b| b == 0)
        .filter_map(|s| std::str::from_utf8(s).ok())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .collect();
    parts.last().or(parts.first()).map(|s| (*s).to_string())
}

fn get_window_pid(conn: &RustConnection, win: u32, pid_atom: u32) -> Option<u32> {
    let reply = conn
        .get_property(false, win, pid_atom, AtomEnum::CARDINAL, 0, 1)
        .ok()?
        .reply()
        .ok()?;
    reply.value32()?.next()
}

/// Enumera las ventanas de nivel superior de X11/XWayland (excluyendo la propia app).
pub(crate) fn list_x11_windows() -> Vec<Window> {
    if std::env::var_os("DISPLAY").is_none() {
        return Vec::new();
    }
    let Ok((conn, screen_num)) = RustConnection::connect(None) else {
        return Vec::new();
    };
    let Some(screen) = conn.setup().roots.get(screen_num) else {
        return Vec::new();
    };
    let client_list_stacking = intern(&conn, b"_NET_CLIENT_LIST_STACKING");
    let client_list = intern(&conn, b"_NET_CLIENT_LIST");
    let utf8_string = intern(&conn, b"UTF8_STRING");
    let net_wm_name = intern(&conn, b"_NET_WM_NAME");
    let net_wm_pid = intern(&conn, b"_NET_WM_PID");

    let mut ids: Vec<u32> = Vec::new();
    for list_atom in [client_list_stacking, client_list].into_iter().flatten() {
        if let Ok(Ok(reply)) = conn
            .get_property(false, screen.root, list_atom, AtomEnum::WINDOW, 0, 4096)
            .map(|cookie| cookie.reply())
            && let Some(iter) = reply.value32()
        {
            ids = iter.collect();
            if !ids.is_empty() {
                break;
            }
        }
    }
    if ids.is_empty() {
        return Vec::new();
    }

    let own_pid = std::process::id();
    let mut windows = Vec::new();
    for wid in ids {
        if let Some(pid_atom) = net_wm_pid
            && get_window_pid(&conn, wid, pid_atom) == Some(own_pid)
        {
            continue;
        }
        if let Ok(Ok(attrs)) = conn.get_window_attributes(wid).map(|c| c.reply())
            && attrs.map_state != MapState::VIEWABLE
        {
            continue;
        }
        let Ok(Ok(geom)) = conn.get_geometry(wid).map(|c| c.reply()) else {
            continue;
        };
        if geom.width < 32 || geom.height < 32 {
            continue;
        }
        let title = net_wm_name
            .and_then(|atom| {
                utf8_string
                    .and_then(|utf8| get_string_prop_typed(&conn, wid, atom, utf8))
                    .or_else(|| get_string_prop(&conn, wid, atom))
            })
            .or_else(|| get_string_prop(&conn, wid, AtomEnum::WM_NAME.into()))
            .unwrap_or_default();
        if title.is_empty() {
            continue;
        }
        let app = get_wm_class(&conn, wid).unwrap_or_else(|| title.clone());
        windows.push(Window {
            id: wid,
            title,
            app,
            width: u32::from(geom.width),
            height: u32::from(geom.height),
        });
    }
    windows
}

/// Pantalla raíz X11 de respaldo cuando `/sys/class/drm` no reporta conectores (p. ej. Xvfb).
pub(crate) fn fallback_x11_display() -> Option<Display> {
    std::env::var_os("DISPLAY")?;
    let (conn, screen_num) = RustConnection::connect(None).ok()?;
    let screen = conn.setup().roots.get(screen_num)?;
    Some(Display {
        id: screen.root.max(1),
        uuid: format!("X11-SCREEN-{screen_num}"),
        name: format!("X11 Display {screen_num}"),
        width: u32::from(screen.width_in_pixels),
        height: u32::from(screen.height_in_pixels),
    })
}

pub(crate) struct X11CaptureStream {
    fps: Arc<AtomicU32>,
    cancelled: Arc<AtomicBool>,
    stopped_code: Arc<AtomicI32>,
    thread: Option<JoinHandle<()>>,
}

impl X11CaptureStream {
    pub(crate) fn start(window_id: Option<u32>, fps: u32, on_frame: FrameCallback) -> Option<Self> {
        std::env::var_os("DISPLAY")?;
        let (conn, screen_num) = RustConnection::connect(None).ok()?;
        let root = conn.setup().roots.get(screen_num)?.root;
        let drawable = window_id.unwrap_or(root);
        // Comprobamos que el drawable existe antes de arrancar el hilo.
        let geom = conn.get_geometry(drawable).ok()?.reply().ok()?;
        if geom.width == 0 || geom.height == 0 {
            return None;
        }

        let fps_atomic = Arc::new(AtomicU32::new(fps.max(1)));
        let cancelled = Arc::new(AtomicBool::new(false));
        let stopped_code = Arc::new(AtomicI32::new(0));
        let (fps2, cancelled2, stopped2) = (fps_atomic.clone(), cancelled.clone(), stopped_code.clone());

        let thread = std::thread::Builder::new()
            .name("streamo-x11-capture".into())
            .spawn(move || {
                let mut pool: Option<(u32, u32, FrameBufferPool)> = None;
                while !cancelled2.load(Ordering::Relaxed) {
                    let tick = Instant::now();
                    let Ok(Ok(geom)) = conn.get_geometry(drawable).map(|c| c.reply()) else {
                        stopped2.store(-3, Ordering::Relaxed);
                        break;
                    };
                    let (w, h) = (u32::from(geom.width), u32::from(geom.height));
                    if w == 0 || h == 0 {
                        std::thread::sleep(Duration::from_millis(50));
                        continue;
                    }
                    let Ok(Ok(img)) = conn
                        .get_image(ImageFormat::Z_PIXMAP, drawable, 0, 0, geom.width, geom.height, !0)
                        .map(|c| c.reply())
                    else {
                        stopped2.store(-4, Ordering::Relaxed);
                        break;
                    };

                    if pool.as_ref().is_none_or(|(pw, ph, _)| *pw != w || *ph != h) {
                        pool = FrameBufferPool::new(w, h, PixelFormat::Bgra8, ColorMatrix::Bt709Video)
                            .map(|p| (w, h, p));
                    }
                    if let Some((_, _, ref p)) = pool
                        && let Some(mut dst) = p.next_mut()
                    {
                        let row_bytes = (w as usize) * 4;
                        if img.data.len() >= row_bytes * (h as usize) {
                            let wrote = if let Some(mut lock) = dst.lock()
                                && let Some(mut plane) = lock.plane_mut(0)
                            {
                                for y in 0..h as usize {
                                    let src_row = &img.data[y * row_bytes..(y + 1) * row_bytes];
                                    let dst_row = plane.row_mut(y, row_bytes);
                                    dst_row.copy_from_slice(src_row);
                                    for px in dst_row.as_chunks_mut::<4>().0 {
                                        px[3] = 255;
                                    }
                                }
                                true
                            } else {
                                false
                            };
                            if wrote {
                                on_frame(dst.into_shared());
                            }
                        }
                    }

                    let target_fps = fps2.load(Ordering::Relaxed).max(1);
                    let interval = Duration::from_secs_f64(1.0 / f64::from(target_fps));
                    let remaining = interval.saturating_sub(tick.elapsed());
                    if !remaining.is_zero() {
                        std::thread::sleep(remaining.min(Duration::from_millis(250)));
                    }
                }
            })
            .ok()?;

        Some(Self {
            fps: fps_atomic,
            cancelled,
            stopped_code,
            thread: Some(thread),
        })
    }

    pub(crate) fn set_fps(&self, fps: u32) {
        self.fps.store(fps.max(1), Ordering::Relaxed);
    }

    pub(crate) fn stopped_by_system(&self) -> Option<isize> {
        let code = self.stopped_code.load(Ordering::Relaxed);
        (code != 0).then_some(code as isize)
    }

    pub(crate) fn stop(&self) {
        self.cancelled.store(true, Ordering::Relaxed);
    }
}

impl Drop for X11CaptureStream {
    fn drop(&mut self) {
        self.cancelled.store(true, Ordering::Relaxed);
        if let Some(handle) = self.thread.take() {
            let _ = handle.join();
        }
    }
}
