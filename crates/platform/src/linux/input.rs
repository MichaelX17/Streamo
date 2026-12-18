//! Captura global de botones extra del ratón en Linux.
//!
//! Usa dos backends nativos sin dependencias externas:
//! 1. **X11 XInput2** (`libX11.so.6` + `libXi.so.6` vía `dlopen`, eventos
//!    `XI_RawButtonPress`) cuando hay sesión X11 (`DISPLAY`), sin requerir
//!    permisos adicionales.
//! 2. **evdev** (`/dev/input/event*`) cuando el usuario tiene permiso de lectura
//!    (p. ej. grupo `input`), compatible con Wayland y X11.
//!
//! En sesiones Wayland estrictas sin acceso a `/dev/input/event*`, degrada con
//! gracia a un no-op y [`has_permission`] devuelve `false` para avisar en Ajustes.

use std::ffi::{CStr, CString, c_char, c_int, c_long, c_uint, c_ulong, c_void};
use std::fs;
use std::os::unix::ffi::OsStrExt;
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

/// Primer botón que se puede asignar (la rueda). Los anteriores son los principales.
pub const FIRST_EXTRA_BUTTON: i64 = 2;

/// URL de ajustes de permisos (vacía en Linux: no hay panel universal del sistema).
pub const PERMISSION_SETTINGS_URL: &str = "";

/// Captura global de los botones extra del ratón en Linux.
pub struct MouseButtonHook {
    buttons: Arc<AtomicU64>,
    learning: Arc<AtomicBool>,
    stop: Arc<AtomicBool>,
    wake_write_fd: c_int,
}

impl MouseButtonHook {
    /// Inicia el hilo de captura global. `on_press` recibe el número de botón
    /// normalizado (`2` rueda, `3` lateral trasero, `4` lateral delantero…).
    pub fn start(on_press: impl Fn(i64) + Send + 'static) -> Self {
        let buttons = Arc::new(AtomicU64::new(0));
        let learning = Arc::new(AtomicBool::new(false));
        let stop = Arc::new(AtomicBool::new(false));
        let (wake_read_fd, wake_write_fd) = create_wake_pipe();

        let state = HookState {
            buttons: buttons.clone(),
            learning: learning.clone(),
            stop: stop.clone(),
            on_press: Box::new(on_press),
        };
        let spawned = std::thread::Builder::new()
            .name("streamo-mouse".into())
            .spawn(move || crate::from_system(|| run_hook(state, wake_read_fd)));
        if let Err(e) = spawned {
            log::warn!("No se pudo crear el hilo del ratón: {e}");
            close_fd(wake_read_fd);
        }

        Self { buttons, learning, stop, wake_write_fd }
    }

    /// Botones que se capturan. Los principales y los que no caben en la máscara se ignoran.
    pub fn set_buttons(&self, buttons: impl IntoIterator<Item = i64>) {
        let mask = buttons_to_mask(buttons);
        self.buttons.store(mask, Ordering::Relaxed);
    }

    /// Mientras aprende, cualquier botón extra se captura y se notifica.
    pub fn set_learning(&self, on: bool) {
        self.learning.store(on, Ordering::Relaxed);
    }
}

impl Drop for MouseButtonHook {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if self.wake_write_fd >= 0 {
            let byte: u8 = 1;
            // SAFETY: `wake_write_fd` es el extremo de escritura no bloqueante de nuestro pipe.
            let _ = unsafe { libc::write(self.wake_write_fd, &byte as *const u8 as *const c_void, 1) };
            close_fd(self.wake_write_fd);
            self.wake_write_fd = -1;
        }
    }
}

struct HookState {
    buttons: Arc<AtomicU64>,
    learning: Arc<AtomicBool>,
    stop: Arc<AtomicBool>,
    on_press: Box<dyn Fn(i64) + Send>,
}

impl HookState {
    fn captures(&self, button: i64) -> bool {
        (FIRST_EXTRA_BUTTON..64).contains(&button)
            && (self.learning.load(Ordering::Relaxed) || (self.buttons.load(Ordering::Relaxed) & (1 << button)) != 0)
    }

    fn dispatch(&self, button: i64) {
        if self.captures(button) {
            (self.on_press)(button);
        }
    }
}

fn buttons_to_mask(buttons: impl IntoIterator<Item = i64>) -> u64 {
    buttons
        .into_iter()
        .filter(|b| (FIRST_EXTRA_BUTTON..64).contains(b))
        .fold(0u64, |mask, b| mask | (1u64 << b))
}

/// Comprueba si hay algún backend global disponible (X11 XI2 o lectura de `/dev/input/event*`).
pub fn has_permission() -> bool {
    x11_xi2_available() || !open_evdev_mice().is_empty()
}

/// En Linux no hay diálogo de sistema estándar para conceder permisos de entrada global.
pub fn request_permission() {}

fn create_wake_pipe() -> (c_int, c_int) {
    let mut fds = [-1 as c_int; 2];
    // SAFETY: `fds` es un array válido de 2 `c_int`.
    if unsafe { libc::pipe2(fds.as_mut_ptr(), libc::O_NONBLOCK | libc::O_CLOEXEC) } == 0 {
        (fds[0], fds[1])
    } else {
        (-1, -1)
    }
}

fn close_fd(fd: c_int) {
    if fd >= 0 {
        // SAFETY: `fd` es un descriptor de fichero abierto perteneciente a este módulo.
        unsafe { libc::close(fd) };
    }
}

fn run_hook(state: HookState, wake_fd: c_int) {
    // 1) Preferir X11 XI2 cuando hay sesión X11 (funciona sin permisos de `/dev/input`).
    if run_x11_xi2(&state, wake_fd) {
        close_fd(wake_fd);
        return;
    }
    // 2) Fallback a `evdev` (funciona en Wayland y X11 si el usuario puede leer `/dev/input/event*`).
    if run_evdev(&state, wake_fd) {
        close_fd(wake_fd);
        return;
    }
    log::info!(
        "Botones del ratón: captura global no disponible en esta sesión \
         (Wayland sin acceso de lectura a /dev/input/event* ni X11 XI2)"
    );
    close_fd(wake_fd);
}

// ---------- Mapeo de códigos de botón ----------

/// Convierte un número de botón de X11 (`detail` de `XI_RawButtonPress`) al
/// número de botón de Streamo (`2` rueda, `3` lateral trasero, `4` delantero…).
fn x11_button_to_streamo(detail: i32) -> Option<i64> {
    match detail {
        2 => Some(2),
        8 => Some(3),
        9 => Some(4),
        10..=68 => Some(i64::from(detail) - 5),
        _ => None,
    }
}

/// Convierte un código `EV_KEY` de Linux (`BTN_*`) al número de botón de Streamo.
fn evdev_code_to_streamo(code: u16) -> Option<i64> {
    match code {
        0x112 => Some(2), // BTN_MIDDLE
        0x113 => Some(3), // BTN_SIDE (lateral trasero)
        0x114 => Some(4), // BTN_EXTRA (lateral delantero)
        0x115 => Some(5), // BTN_FORWARD
        0x116 => Some(6), // BTN_BACK
        0x117 => Some(7), // BTN_TASK
        _ => None,
    }
}

// ---------- Backend 1: X11 XInput2 vía dlopen ----------

const GENERIC_EVENT: c_int = 35;
const XI_ALL_MASTER_DEVICES: c_int = 1;
const XI_RAW_BUTTON_PRESS: usize = 15;

#[repr(C)]
struct XIEventMask {
    deviceid: c_int,
    mask_len: c_int,
    mask: *mut u8,
}

#[repr(C)]
struct XGenericEventCookie {
    type_: c_int,
    serial: c_ulong,
    send_event: c_int,
    display: *mut c_void,
    extension: c_int,
    evtype: c_int,
    cookie: c_uint,
    data: *mut c_void,
}

#[repr(C)]
struct XIRawEventHeader {
    type_: c_int,
    serial: c_ulong,
    send_event: c_int,
    display: *mut c_void,
    extension: c_int,
    evtype: c_int,
    time: c_ulong,
    deviceid: c_int,
    sourceid: c_int,
    detail: c_int,
}

struct X11Xi2Lib {
    x11_handle: *mut c_void,
    xi_handle: *mut c_void,
    open_display: unsafe extern "C" fn(*const c_char) -> *mut c_void,
    close_display: unsafe extern "C" fn(*mut c_void) -> c_int,
    default_root_window: unsafe extern "C" fn(*mut c_void) -> c_ulong,
    connection_number: unsafe extern "C" fn(*mut c_void) -> c_int,
    query_extension: unsafe extern "C" fn(*mut c_void, *const c_char, *mut c_int, *mut c_int, *mut c_int) -> c_int,
    pending: unsafe extern "C" fn(*mut c_void) -> c_int,
    next_event: unsafe extern "C" fn(*mut c_void, *mut [c_long; 24]) -> c_int,
    get_event_data: unsafe extern "C" fn(*mut c_void, *mut XGenericEventCookie) -> c_int,
    free_event_data: unsafe extern "C" fn(*mut c_void, *mut XGenericEventCookie),
    flush: unsafe extern "C" fn(*mut c_void) -> c_int,
    xi_select_events: unsafe extern "C" fn(*mut c_void, c_ulong, *mut XIEventMask, c_int) -> c_int,
}

impl X11Xi2Lib {
    fn load() -> Option<Self> {
        let x11_handle = dlopen_first(&[c"libX11.so.6", c"libX11.so"])?;
        let Some(xi_handle) = dlopen_first(&[c"libXi.so.6", c"libXi.so"]) else {
            // SAFETY: `x11_handle` proviene de `libc::dlopen` en esta función.
            unsafe { libc::dlclose(x11_handle) };
            return None;
        };

        macro_rules! sym {
            ($handle:expr, $name:literal, $ty:ty) => {{
                // SAFETY: `$handle` es un manejador válido de `dlopen` y `$name` termina en NUL.
                let ptr = unsafe { libc::dlsym($handle, $name.as_ptr()) };
                if ptr.is_null() {
                    // SAFETY: ambos manejadores provienen de `dlopen`.
                    unsafe {
                        libc::dlclose(xi_handle);
                        libc::dlclose(x11_handle);
                    }
                    return None;
                }
                // SAFETY: el símbolo C de Xlib/XInput2 coincide exactamente con `$ty`.
                unsafe { std::mem::transmute::<*mut c_void, $ty>(ptr) }
            }};
        }

        Some(Self {
            x11_handle,
            xi_handle,
            open_display: sym!(x11_handle, c"XOpenDisplay", unsafe extern "C" fn(*const c_char) -> *mut c_void),
            close_display: sym!(x11_handle, c"XCloseDisplay", unsafe extern "C" fn(*mut c_void) -> c_int),
            default_root_window: sym!(x11_handle, c"XDefaultRootWindow", unsafe extern "C" fn(*mut c_void) -> c_ulong),
            connection_number: sym!(x11_handle, c"XConnectionNumber", unsafe extern "C" fn(*mut c_void) -> c_int),
            query_extension: sym!(
                x11_handle,
                c"XQueryExtension",
                unsafe extern "C" fn(*mut c_void, *const c_char, *mut c_int, *mut c_int, *mut c_int) -> c_int
            ),
            pending: sym!(x11_handle, c"XPending", unsafe extern "C" fn(*mut c_void) -> c_int),
            next_event: sym!(x11_handle, c"XNextEvent", unsafe extern "C" fn(*mut c_void, *mut [c_long; 24]) -> c_int),
            get_event_data: sym!(
                x11_handle,
                c"XGetEventData",
                unsafe extern "C" fn(*mut c_void, *mut XGenericEventCookie) -> c_int
            ),
            free_event_data: sym!(
                x11_handle,
                c"XFreeEventData",
                unsafe extern "C" fn(*mut c_void, *mut XGenericEventCookie)
            ),
            flush: sym!(x11_handle, c"XFlush", unsafe extern "C" fn(*mut c_void) -> c_int),
            xi_select_events: sym!(
                xi_handle,
                c"XISelectEvents",
                unsafe extern "C" fn(*mut c_void, c_ulong, *mut XIEventMask, c_int) -> c_int
            ),
        })
    }
}

impl Drop for X11Xi2Lib {
    fn drop(&mut self) {
        // SAFETY: ambos manejadores fueron abiertos por `dlopen` en `load()`.
        unsafe {
            libc::dlclose(self.xi_handle);
            libc::dlclose(self.x11_handle);
        }
    }
}

fn dlopen_first(names: &[&CStr]) -> Option<*mut c_void> {
    for name in names {
        // SAFETY: `name` es una cadena C válida terminada en NUL.
        let handle = unsafe { libc::dlopen(name.as_ptr(), libc::RTLD_LAZY | libc::RTLD_LOCAL) };
        if !handle.is_null() {
            return Some(handle);
        }
    }
    None
}

fn x11_xi2_available() -> bool {
    if std::env::var_os("DISPLAY").is_none_or(|d| d.is_empty()) {
        return false;
    }
    let Some(lib) = X11Xi2Lib::load() else {
        return false;
    };
    // SAFETY: `XOpenDisplay(NULL)` abre el display por defecto de `DISPLAY`.
    let display = unsafe { (lib.open_display)(std::ptr::null()) };
    if display.is_null() {
        return false;
    }
    let (mut opcode, mut event, mut error) = (0, 0, 0);
    // SAFETY: `display` es válido y los punteros locales son escribibles.
    let has_xi = unsafe {
        (lib.query_extension)(display, c"XInputExtension".as_ptr(), &mut opcode, &mut event, &mut error) != 0
    };
    // SAFETY: `display` fue abierto por `XOpenDisplay` arriba.
    unsafe { (lib.close_display)(display) };
    has_xi
}

fn run_x11_xi2(state: &HookState, wake_fd: c_int) -> bool {
    if std::env::var_os("DISPLAY").is_none_or(|d| d.is_empty()) {
        return false;
    }
    let Some(lib) = X11Xi2Lib::load() else {
        return false;
    };
    // SAFETY: `XOpenDisplay(NULL)` abre el display por defecto de `DISPLAY`.
    let display = unsafe { (lib.open_display)(std::ptr::null()) };
    if display.is_null() {
        return false;
    }
    let (mut xi_opcode, mut event, mut error) = (0, 0, 0);
    // SAFETY: `display` es un `Display*` válido.
    let has_xi = unsafe {
        (lib.query_extension)(display, c"XInputExtension".as_ptr(), &mut xi_opcode, &mut event, &mut error) != 0
    };
    if !has_xi {
        // SAFETY: `display` fue abierto por `XOpenDisplay`.
        unsafe { (lib.close_display)(display) };
        return false;
    }

    // SAFETY: `display` es un `Display*` válido.
    let root = unsafe { (lib.default_root_window)(display) };
    let mut mask_bytes = [0u8; 4];
    mask_bytes[XI_RAW_BUTTON_PRESS >> 3] |= 1u8 << (XI_RAW_BUTTON_PRESS & 7);
    let mut evmask = XIEventMask {
        deviceid: XI_ALL_MASTER_DEVICES,
        mask_len: mask_bytes.len() as c_int,
        mask: mask_bytes.as_mut_ptr(),
    };
    // SAFETY: `display`, `root` y `evmask` (con `mask_bytes` vivo) son válidos.
    let rc = unsafe { (lib.xi_select_events)(display, root, &mut evmask, 1) };
    if rc != 0 {
        // SAFETY: `display` fue abierto por `XOpenDisplay`.
        unsafe { (lib.close_display)(display) };
        return false;
    }
    // SAFETY: `display` es válido.
    unsafe { (lib.flush)(display) };
    // SAFETY: `display` es válido.
    let x_fd = unsafe { (lib.connection_number)(display) };
    log::info!("Botones del ratón: capturando vía X11 XInput2");

    let mut event_buf: [c_long; 24] = [0; 24];
    while !state.stop.load(Ordering::Relaxed) {
        // Vaciar todos los eventos ya en cola en Xlib antes de hacer `poll`.
        // SAFETY: `display` es válido y `event_buf` tiene el tamaño exacto de `XEvent`.
        while unsafe { (lib.pending)(display) } > 0 {
            // SAFETY: `display` y `event_buf` son válidos.
            unsafe { (lib.next_event)(display, &mut event_buf) };
            let cookie_ptr = event_buf.as_mut_ptr() as *mut XGenericEventCookie;
            // SAFETY: `XEvent` es una unión cuyo primer campo es `type: c_int`, compartido con `XGenericEventCookie`.
            let ev_type = unsafe { (*cookie_ptr).type_ };
            if ev_type == GENERIC_EVENT {
                // SAFETY: `cookie_ptr` apunta al `XGenericEventCookie` dentro de `event_buf`.
                let got = unsafe { (lib.get_event_data)(display, cookie_ptr) };
                if got != 0 {
                    // SAFETY: `XGetEventData` devolvió true, por lo que `extension`, `evtype` y `data` son válidos.
                    let (ext, evtype, data) = unsafe { ((*cookie_ptr).extension, (*cookie_ptr).evtype, (*cookie_ptr).data) };
                    if ext == xi_opcode && evtype == XI_RAW_BUTTON_PRESS as c_int && !data.is_null() {
                        // SAFETY: para `XI_RawButtonPress`, `data` apunta a un `XIRawEvent`.
                        let detail = unsafe { (*(data as *const XIRawEventHeader)).detail };
                        if let Some(button) = x11_button_to_streamo(detail) {
                            state.dispatch(button);
                        }
                    }
                    // SAFETY: se libera exactamente la cookie obtenida con `XGetEventData`.
                    unsafe { (lib.free_event_data)(display, cookie_ptr) };
                }
            }
        }

        let mut pfds = [
            libc::pollfd { fd: x_fd, events: libc::POLLIN, revents: 0 },
            libc::pollfd { fd: wake_fd, events: libc::POLLIN, revents: 0 },
        ];
        let nfds = if wake_fd >= 0 { 2 } else { 1 };
        // SAFETY: `pfds` tiene al menos `nfds` elementos válidos.
        let ready = unsafe { libc::poll(pfds.as_mut_ptr(), nfds, 250) };
        if ready < 0 {
            let err = std::io::Error::last_os_error();
            if err.raw_os_error() == Some(libc::EINTR) {
                continue;
            }
            break;
        }
        if (pfds[0].revents & (libc::POLLERR | libc::POLLHUP | libc::POLLNVAL)) != 0 {
            break;
        }
    }

    // SAFETY: `display` fue abierto por `XOpenDisplay` al inicio de `run_x11_xi2`.
    unsafe { (lib.close_display)(display) };
    true
}

// ---------- Backend 2: Linux evdev (/dev/input/event*) ----------

const EV_KEY: u16 = 0x01;
const BTN_LEFT: usize = 0x110;
const BTN_MIDDLE: usize = 0x112;
const BTN_SIDE: usize = 0x113;

#[repr(C)]
#[derive(Clone, Copy)]
struct InputEvent {
    time: libc::timeval,
    type_: u16,
    code: u16,
    value: i32,
}

fn eviocgbit_key(len: usize) -> libc::Ioctl {
    // `_IOC(_IOC_READ=2, 'E', 0x20 + EV_KEY, len)` en el ABI de Linux.
    ((2u64 << 30) | ((len as u64) << 16) | ((b'E' as u64) << 8) | 0x21) as libc::Ioctl
}

fn open_evdev_mice() -> Vec<c_int> {
    let Ok(entries) = fs::read_dir(Path::new("/dev/input")) else {
        return Vec::new();
    };
    let mut fds = Vec::new();
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(name_str) = name.to_str() else { continue };
        if !name_str.starts_with("event") {
            continue;
        }
        let path = entry.path();
        let Ok(cpath) = CString::new(path.as_os_str().as_bytes()) else { continue };
        // SAFETY: `cpath` es una cadena C válida terminada en NUL.
        let fd = unsafe { libc::open(cpath.as_ptr(), libc::O_RDONLY | libc::O_NONBLOCK | libc::O_CLOEXEC) };
        if fd < 0 {
            continue;
        }
        if is_mouse_evdev(fd) {
            fds.push(fd);
        } else {
            close_fd(fd);
        }
    }
    fds
}

fn is_mouse_evdev(fd: c_int) -> bool {
    let mut bits = [0u8; 96]; // cubre hasta el código 767 (> KEY_MAX=767 / BTN_TASK=0x117)
    // SAFETY: `fd` es un descriptor evdev válido y `bits` tiene `bits.len()` bytes escribibles.
    let rc = unsafe { libc::ioctl(fd, eviocgbit_key(bits.len()), bits.as_mut_ptr()) };
    if rc < 0 {
        return false;
    }
    has_bit(&bits, BTN_LEFT) || has_bit(&bits, BTN_MIDDLE) || has_bit(&bits, BTN_SIDE)
}

fn has_bit(bits: &[u8], code: usize) -> bool {
    bits.get(code / 8).is_some_and(|byte| (byte & (1u8 << (code % 8))) != 0)
}

fn run_evdev(state: &HookState, wake_fd: c_int) -> bool {
    let mut fds = open_evdev_mice();
    if fds.is_empty() {
        return false;
    }
    log::info!("Botones del ratón: capturando vía evdev ({} dispositivo(s))", fds.len());

    let mut events = [InputEvent {
        time: libc::timeval { tv_sec: 0, tv_usec: 0 },
        type_: 0,
        code: 0,
        value: 0,
    }; 32];
    let mut rescan_ticks = 0u32;

    while !state.stop.load(Ordering::Relaxed) {
        let mut pfds: Vec<libc::pollfd> = fds
            .iter()
            .map(|&fd| libc::pollfd { fd, events: libc::POLLIN, revents: 0 })
            .collect();
        if wake_fd >= 0 {
            pfds.push(libc::pollfd { fd: wake_fd, events: libc::POLLIN, revents: 0 });
        }
        // SAFETY: `pfds` apunta a un vector contiguo válido de `pfds.len()` elementos.
        let ready = unsafe { libc::poll(pfds.as_mut_ptr(), pfds.len() as libc::nfds_t, 500) };
        if ready < 0 {
            let err = std::io::Error::last_os_error();
            if err.raw_os_error() == Some(libc::EINTR) {
                continue;
            }
            break;
        }
        let mut need_rescan = false;
        for (idx, &fd) in fds.iter().enumerate() {
            let revents = pfds[idx].revents;
            if (revents & (libc::POLLERR | libc::POLLHUP | libc::POLLNVAL)) != 0 {
                need_rescan = true;
                continue;
            }
            if (revents & libc::POLLIN) == 0 {
                continue;
            }
            loop {
                // SAFETY: `fd` es un descriptor evdev no bloqueante y `events` es un buffer válido.
                let n = unsafe {
                    libc::read(
                        fd,
                        events.as_mut_ptr() as *mut c_void,
                        std::mem::size_of_val(&events),
                    )
                };
                if n <= 0 {
                    break;
                }
                let count = (n as usize) / std::mem::size_of::<InputEvent>();
                for ev in &events[..count] {
                    if ev.type_ == EV_KEY && ev.value == 1
                        && let Some(button) = evdev_code_to_streamo(ev.code)
                    {
                        state.dispatch(button);
                    }
                }
            }
        }
        rescan_ticks = rescan_ticks.saturating_add(1);
        if need_rescan || rescan_ticks >= 20 {
            rescan_ticks = 0;
            for fd in fds.drain(..) {
                close_fd(fd);
            }
            fds = open_evdev_mice();
        }
    }

    for fd in fds {
        close_fd(fd);
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    #[test]
    fn maps_x11_extra_buttons_and_ignores_primary_and_scroll() {
        assert_eq!(x11_button_to_streamo(1), None); // izquierdo
        assert_eq!(x11_button_to_streamo(2), Some(2)); // rueda
        assert_eq!(x11_button_to_streamo(3), None); // derecho
        assert_eq!(x11_button_to_streamo(4), None); // scroll arriba
        assert_eq!(x11_button_to_streamo(5), None); // scroll abajo
        assert_eq!(x11_button_to_streamo(6), None); // scroll izq
        assert_eq!(x11_button_to_streamo(7), None); // scroll der
        assert_eq!(x11_button_to_streamo(8), Some(3)); // lateral trasero
        assert_eq!(x11_button_to_streamo(9), Some(4)); // lateral delantero
        assert_eq!(x11_button_to_streamo(10), Some(5));
    }

    #[test]
    fn maps_evdev_extra_buttons_and_ignores_primary() {
        assert_eq!(evdev_code_to_streamo(0x110), None); // BTN_LEFT
        assert_eq!(evdev_code_to_streamo(0x111), None); // BTN_RIGHT
        assert_eq!(evdev_code_to_streamo(0x112), Some(2)); // BTN_MIDDLE
        assert_eq!(evdev_code_to_streamo(0x113), Some(3)); // BTN_SIDE
        assert_eq!(evdev_code_to_streamo(0x114), Some(4)); // BTN_EXTRA
        assert_eq!(evdev_code_to_streamo(0x115), Some(5)); // BTN_FORWARD
    }

    #[test]
    fn hook_state_respects_button_mask_and_learning() {
        let received = Arc::new(Mutex::new(Vec::new()));
        let rec = received.clone();
        let state = HookState {
            buttons: Arc::new(AtomicU64::new(buttons_to_mask([0, 1, 3, 4, 64]))),
            learning: Arc::new(AtomicBool::new(false)),
            stop: Arc::new(AtomicBool::new(false)),
            on_press: Box::new(move |b| rec.lock().unwrap().push(b)),
        };

        state.dispatch(0);
        state.dispatch(1);
        state.dispatch(2); // no asignado
        state.dispatch(3);
        state.dispatch(4);
        assert_eq!(*received.lock().unwrap(), vec![3, 4]);

        state.learning.store(true, Ordering::Relaxed);
        state.dispatch(2); // en modo aprendizaje se captura cualquier botón extra
        state.dispatch(1); // el botón principal nunca se captura
        assert_eq!(*received.lock().unwrap(), vec![3, 4, 2]);
    }
}
