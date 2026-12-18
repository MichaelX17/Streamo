//! Captura global de botones extra del ratón en Windows (`WH_MOUSE_LL`).
//!
//! Instala un hook de bajo nivel en un hilo dedicado con su propio bucle de
//! mensajes (`GetMessageW`). Cuando un botón extra está asignado (o en modo
//! aprendizaje), su pulsación y su liberación se consumen para que el navegador
//! u otras apps no disparen atrás/adelante al mismo tiempo.

use std::cell::Cell;
use std::ffi::c_void;
use std::ptr::{null, null_mut};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};

/// Primer botón que se puede asignar (la rueda). Los anteriores son los principales.
pub const FIRST_EXTRA_BUTTON: i64 = 2;

/// URL de ajustes de permisos (vacía en Windows: `WH_MOUSE_LL` no requiere permiso previo).
pub const PERMISSION_SETTINGS_URL: &str = "";

type HHook = *mut c_void;
type HInstance = *mut c_void;
type HWnd = *mut c_void;
type LResult = isize;
type WParam = usize;
type LParam = isize;
type DWord = u32;
type Bool = i32;

const WH_MOUSE_LL: i32 = 14;
const WM_QUIT: u32 = 0x0012;
const WM_MBUTTONDOWN: usize = 0x0207;
const WM_MBUTTONUP: usize = 0x0208;
const WM_XBUTTONDOWN: usize = 0x020B;
const WM_XBUTTONUP: usize = 0x020C;

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct Point {
    x: i32,
    y: i32,
}

#[repr(C)]
struct MsLlHookStruct {
    pt: Point,
    mouse_data: DWord,
    flags: DWord,
    time: DWord,
    dw_extra_info: usize,
}

#[repr(C)]
#[derive(Default)]
struct Msg {
    hwnd: HWnd,
    message: u32,
    w_param: WParam,
    l_param: LParam,
    time: DWord,
    pt: Point,
    l_private: DWord,
}

type HookProc = unsafe extern "system" fn(i32, WParam, LParam) -> LResult;

#[link(name = "user32")]
unsafe extern "system" {
    fn SetWindowsHookExW(id_hook: i32, lpfn: Option<HookProc>, hmod: HInstance, dw_thread_id: DWord) -> HHook;
    fn UnhookWindowsHookEx(hhk: HHook) -> Bool;
    fn CallNextHookEx(hhk: HHook, n_code: i32, w_param: WParam, l_param: LParam) -> LResult;
    fn GetMessageW(lp_msg: *mut Msg, hwnd: HWnd, w_msg_filter_min: u32, w_msg_filter_max: u32) -> Bool;
    fn TranslateMessage(lp_msg: *const Msg) -> Bool;
    fn DispatchMessageW(lp_msg: *const Msg) -> LResult;
    fn PostThreadMessageW(id_thread: DWord, msg: u32, w_param: WParam, l_param: LParam) -> Bool;
}

#[link(name = "kernel32")]
unsafe extern "system" {
    fn GetCurrentThreadId() -> DWord;
}

/// Captura global de los botones extra del ratón en Windows.
pub struct MouseButtonHook {
    buttons: Arc<AtomicU64>,
    learning: Arc<AtomicBool>,
    thread_id: Arc<AtomicU32>,
}

impl MouseButtonHook {
    /// `on_press` recibe el número de botón normalizado (`2` rueda, `3` lateral
    /// trasero, `4` lateral delantero…) en el hilo del hook: debe volver rápido.
    pub fn start(on_press: impl Fn(i64) + Send + 'static) -> Self {
        let buttons = Arc::new(AtomicU64::new(0));
        let learning = Arc::new(AtomicBool::new(false));
        let thread_id = Arc::new(AtomicU32::new(0));
        let state = HookState {
            buttons: buttons.clone(),
            learning: learning.clone(),
            on_press: Box::new(on_press),
        };
        let tid = thread_id.clone();
        let spawned = std::thread::Builder::new()
            .name("streamo-mouse".into())
            .spawn(move || crate::from_system(|| run_hook(state, tid)));
        if let Err(e) = spawned {
            log::warn!("No se pudo crear el hilo del ratón: {e}");
        }
        Self { buttons, learning, thread_id }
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
        let tid = self.thread_id.swap(0, Ordering::AcqRel);
        if tid != 0 {
            // SAFETY: `tid` es el id Win32 del hilo del hook; `WM_QUIT` termina su `GetMessageW`.
            unsafe { PostThreadMessageW(tid, WM_QUIT, 0, 0) };
        }
    }
}

/// En Windows el hook global `WH_MOUSE_LL` no exige permiso de Accesibilidad.
pub fn has_permission() -> bool {
    true
}

pub fn request_permission() {}

struct HookState {
    buttons: Arc<AtomicU64>,
    learning: Arc<AtomicBool>,
    on_press: Box<dyn Fn(i64) + Send>,
}

impl HookState {
    fn captures(&self, button: i64) -> bool {
        (FIRST_EXTRA_BUTTON..64).contains(&button)
            && (self.learning.load(Ordering::Relaxed) || (self.buttons.load(Ordering::Relaxed) & (1 << button)) != 0)
    }
}

fn buttons_to_mask(buttons: impl IntoIterator<Item = i64>) -> u64 {
    buttons
        .into_iter()
        .filter(|b| (FIRST_EXTRA_BUTTON..64).contains(b))
        .fold(0u64, |mask, b| mask | (1u64 << b))
}

thread_local! {
    /// Estado del hook activo en este hilo (Windows invoca `WH_MOUSE_LL` en el
    /// mismo hilo que lo instaló).
    static THREAD_STATE: Cell<*const HookState> = const { Cell::new(null()) };
}

fn run_hook(state: HookState, thread_id: Arc<AtomicU32>) {
    // SAFETY: `GetCurrentThreadId` no tiene precondiciones.
    let tid = unsafe { GetCurrentThreadId() };
    thread_id.store(tid, Ordering::Release);

    let state = Box::new(state);
    THREAD_STATE.with(|slot| slot.set(&*state as *const HookState));

    // SAFETY: `mouse_proc` cumple `HOOKPROC` y `THREAD_STATE` apunta a `state`
    // mientras el hook esté instalado en este hilo.
    let hook = unsafe { SetWindowsHookExW(WH_MOUSE_LL, Some(mouse_proc), null_mut(), 0) };
    if hook.is_null() {
        log::warn!("Botones del ratón: SetWindowsHookExW(WH_MOUSE_LL) falló");
        THREAD_STATE.with(|slot| slot.set(null()));
        thread_id.store(0, Ordering::Release);
        return;
    }
    log::info!("Botones del ratón: capturando vía WH_MOUSE_LL");

    let mut msg = Msg::default();
    loop {
        // SAFETY: `msg` es un `MSG` válido en la pila.
        let rc = unsafe { GetMessageW(&mut msg, null_mut(), 0, 0) };
        if rc <= 0 {
            break;
        }
        // SAFETY: `msg` fue rellenado por `GetMessageW`.
        unsafe {
            TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }

    // SAFETY: `hook` es el manejador devuelto por `SetWindowsHookExW`.
    unsafe { UnhookWindowsHookEx(hook) };
    THREAD_STATE.with(|slot| slot.set(null()));
    thread_id.store(0, Ordering::Release);
}

/// Convierte `(w_param, mouse_data)` de `WH_MOUSE_LL` en `(button, is_down)`.
fn win32_mouse_event(w_param: WParam, mouse_data: DWord) -> Option<(i64, bool)> {
    match w_param {
        WM_MBUTTONDOWN => Some((2, true)),
        WM_MBUTTONUP => Some((2, false)),
        WM_XBUTTONDOWN | WM_XBUTTONUP => {
            let xbutton = (mouse_data >> 16) as u16;
            if xbutton == 0 {
                return None;
            }
            Some((2 + i64::from(xbutton), w_param == WM_XBUTTONDOWN))
        }
        _ => None,
    }
}

/// SAFETY: Windows invoca `mouse_proc` en el hilo que instaló `WH_MOUSE_LL`.
/// Cuando `n_code >= 0`, `l_param` apunta a un `MSLLHOOKSTRUCT` válido durante la llamada.
unsafe extern "system" fn mouse_proc(n_code: i32, w_param: WParam, l_param: LParam) -> LResult {
    crate::from_system_or(0, || {
        if n_code >= 0 && l_param != 0 {
            let state_ptr = THREAD_STATE.with(Cell::get);
            if !state_ptr.is_null() {
                // SAFETY: `l_param` es un `*const MSLLHOOKSTRUCT` válido cuando `n_code >= 0`.
                let mouse_data = unsafe { (*(l_param as *const MsLlHookStruct)).mouse_data };
                if let Some((button, is_down)) = win32_mouse_event(w_param, mouse_data) {
                    // SAFETY: `state_ptr` apunta al `HookState` vivo en la pila de `run_hook`.
                    let state = unsafe { &*state_ptr };
                    if state.captures(button) {
                        if is_down {
                            (state.on_press)(button);
                        }
                        return 1;
                    }
                }
            }
        }
        // SAFETY: encadena el evento al siguiente hook del sistema.
        unsafe { CallNextHookEx(null_mut(), n_code, w_param, l_param) }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn maps_win32_middle_and_xbuttons() {
        assert_eq!(win32_mouse_event(WM_MBUTTONDOWN, 0), Some((2, true)));
        assert_eq!(win32_mouse_event(WM_MBUTTONUP, 0), Some((2, false)));
        assert_eq!(win32_mouse_event(WM_XBUTTONDOWN, 1 << 16), Some((3, true)));
        assert_eq!(win32_mouse_event(WM_XBUTTONUP, 1 << 16), Some((3, false)));
        assert_eq!(win32_mouse_event(WM_XBUTTONDOWN, 2 << 16), Some((4, true)));
        assert_eq!(win32_mouse_event(WM_XBUTTONDOWN, 0), None);
        assert_eq!(win32_mouse_event(0x0201, 0), None); // WM_LBUTTONDOWN
    }
}
