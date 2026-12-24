//! Carga dinámica (`dlopen` / `LoadLibrary`) de `libspeexdsp` para supresión de ruido Speex.
//!
//! No requiere `libspeexdsp` en tiempo de compilación: si la biblioteca no está
//! instalada en el sistema, [`SpeexDenoiser::new`] devuelve un error descriptivo
//! y la cadena de filtros sigue funcionando sin caerse.

use std::ffi::{c_int, c_void};
use std::sync::OnceLock;

const SPEEX_PREPROCESS_SET_DENOISE: c_int = 0;
const SPEEX_PREPROCESS_SET_NOISE_SUPPRESS: c_int = 18;

#[repr(C)]
struct SpeexPreprocessState {
    _private: [u8; 0],
}

type FnInit = unsafe extern "C" fn(frame_size: c_int, sampling_rate: c_int) -> *mut SpeexPreprocessState;
type FnDestroy = unsafe extern "C" fn(st: *mut SpeexPreprocessState);
type FnRun = unsafe extern "C" fn(st: *mut SpeexPreprocessState, x: *mut i16) -> c_int;
type FnCtl = unsafe extern "C" fn(st: *mut SpeexPreprocessState, request: c_int, ptr: *mut c_void) -> c_int;

struct SpeexApi {
    init: FnInit,
    destroy: FnDestroy,
    run: FnRun,
    ctl: FnCtl,
}

// SAFETY: `SpeexApi` sólo contiene punteros a funciones C resueltas de una biblioteca
// compartida que permanece cargada durante toda la vida del proceso.
unsafe impl Send for SpeexApi {}
// SAFETY: Los punteros a funciones C son inmutables y seguros de invocar desde cualquier hilo.
unsafe impl Sync for SpeexApi {}

static API: OnceLock<Result<SpeexApi, String>> = OnceLock::new();

#[cfg(unix)]
fn load_api() -> Result<SpeexApi, String> {
    use std::ffi::CStr;

    #[cfg(target_os = "macos")]
    const NAMES: &[&CStr] = &[c"libspeexdsp.1.dylib", c"libspeexdsp.dylib", c"/opt/homebrew/lib/libspeexdsp.1.dylib"];
    #[cfg(not(target_os = "macos"))]
    const NAMES: &[&CStr] = &[c"libspeexdsp.so.1", c"libspeexdsp.so"];

    let mut handle: *mut c_void = std::ptr::null_mut();
    for name in NAMES {
        // SAFETY: `name` es un literal C terminado en NUL; `RTLD_NOW | RTLD_LOCAL`
        // carga la biblioteca compartida sin contaminar símbolos globales.
        let h = unsafe { libc::dlopen(name.as_ptr(), libc::RTLD_NOW | libc::RTLD_LOCAL) };
        if !h.is_null() {
            handle = h;
            break;
        }
    }
    if handle.is_null() {
        return Err("libspeexdsp no está instalada en el sistema (instala el paquete `speexdsp`).".into());
    }

    let sym = |name: &CStr| -> Result<*mut c_void, String> {
        // SAFETY: `handle` es un identificador válido devuelto por `dlopen` y `name` es NUL-terminated.
        let p = unsafe { libc::dlsym(handle, name.as_ptr()) };
        if p.is_null() {
            Err(format!("Falta el símbolo {} en libspeexdsp.", name.to_string_lossy()))
        } else {
            Ok(p)
        }
    };

    let init_p = sym(c"speex_preprocess_state_init")?;
    let destroy_p = sym(c"speex_preprocess_state_destroy")?;
    let run_p = sym(c"speex_preprocess_run")?;
    let ctl_p = sym(c"speex_preprocess_ctl")?;

    // SAFETY: Los símbolos resueltos pertenecen a la ABI pública de `libspeexdsp`
    // (`speex/speex_preprocess.h`) con las firmas exactas declaradas arriba.
    Ok(unsafe {
        SpeexApi {
            init: std::mem::transmute::<*mut c_void, FnInit>(init_p),
            destroy: std::mem::transmute::<*mut c_void, FnDestroy>(destroy_p),
            run: std::mem::transmute::<*mut c_void, FnRun>(run_p),
            ctl: std::mem::transmute::<*mut c_void, FnCtl>(ctl_p),
        }
    })
}

#[cfg(windows)]
fn load_api() -> Result<SpeexApi, String> {
    use windows::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryW};
    use windows::core::{PCSTR, PCWSTR};

    let wide: Vec<u16> = "libspeexdsp.dll\0".encode_utf16().collect();
    // SAFETY: `wide` es una cadena UTF-16 terminada en NUL válida para `LoadLibraryW`.
    let module = unsafe { LoadLibraryW(PCWSTR(wide.as_ptr())) }
        .map_err(|_| "libspeexdsp.dll no está disponible en el sistema.".to_string())?;

    let sym = |name: &'static [u8]| -> Result<*const c_void, String> {
        // SAFETY: `module` es un HMODULE válido y `name` termina en NUL.
        let p = unsafe { GetProcAddress(module, PCSTR(name.as_ptr())) };
        match p {
            Some(f) => Ok(f as *const c_void),
            None => Err("Falta un símbolo esperado en libspeexdsp.dll.".into()),
        }
    };

    let init_p = sym(b"speex_preprocess_state_init\0")?;
    let destroy_p = sym(b"speex_preprocess_state_destroy\0")?;
    let run_p = sym(b"speex_preprocess_run\0")?;
    let ctl_p = sym(b"speex_preprocess_ctl\0")?;

    // SAFETY: Los punteros de función resueltos corresponden a la ABI C de `libspeexdsp`.
    Ok(unsafe {
        SpeexApi {
            init: std::mem::transmute::<*const c_void, FnInit>(init_p),
            destroy: std::mem::transmute::<*const c_void, FnDestroy>(destroy_p),
            run: std::mem::transmute::<*const c_void, FnRun>(run_p),
            ctl: std::mem::transmute::<*const c_void, FnCtl>(ctl_p),
        }
    })
}

fn api() -> Result<&'static SpeexApi, String> {
    API.get_or_init(load_api).as_ref().map_err(Clone::clone)
}

/// Indica si `libspeexdsp` está disponible en este equipo.
pub fn is_available() -> bool {
    api().is_ok()
}

/// Instancia mono de `SpeexPreprocessState` lista para procesar bloques `i16`.
pub struct SpeexDenoiser {
    api: &'static SpeexApi,
    state: *mut SpeexPreprocessState,
    frame_size: usize,
}

// SAFETY: `SpeexPreprocessState` no tiene afinidad de hilo y sólo se accede desde
// el único propietario `&mut self` (hilo de audio).
unsafe impl Send for SpeexDenoiser {}

impl SpeexDenoiser {
    pub fn new(frame_size: usize, sample_rate: u32, suppression_db: i32) -> Result<Self, String> {
        let api = api()?;
        if frame_size == 0 || sample_rate == 0 {
            return Err("Parámetros de Speex inválidos.".into());
        }
        // SAFETY: `frame_size` y `sample_rate` son positivos y válidos para `speex_preprocess_state_init`.
        let state = unsafe { (api.init)(frame_size as c_int, sample_rate as c_int) };
        if state.is_null() {
            return Err("speex_preprocess_state_init devolvió NULL.".into());
        }
        let mut this = Self { api, state, frame_size };
        let mut enable: c_int = 1;
        // SAFETY: `this.state` es válido y `enable` apunta a un `c_int` vivo durante la llamada.
        unsafe {
            (this.api.ctl)(
                this.state,
                SPEEX_PREPROCESS_SET_DENOISE,
                (&mut enable as *mut c_int).cast::<c_void>(),
            );
        }
        this.set_suppression_db(suppression_db);
        Ok(this)
    }

    pub fn set_suppression_db(&mut self, db: i32) {
        let mut clamped: c_int = db.clamp(-60, 0);
        // SAFETY: `self.state` es válido y `clamped` es un `c_int` en rango [-60, 0].
        unsafe {
            (self.api.ctl)(
                self.state,
                SPEEX_PREPROCESS_SET_NOISE_SUPPRESS,
                (&mut clamped as *mut c_int).cast::<c_void>(),
            );
        }
    }

    /// Procesa exactamente `frame_size` muestras `i16` in-place.
    pub fn process_i16(&mut self, frame: &mut [i16]) {
        if frame.len() != self.frame_size {
            return;
        }
        // SAFETY: `self.state` es válido y `frame` tiene exactamente `self.frame_size` elementos `i16`.
        unsafe {
            (self.api.run)(self.state, frame.as_mut_ptr());
        }
    }
}

impl Drop for SpeexDenoiser {
    fn drop(&mut self) {
        if !self.state.is_null() {
            // SAFETY: `self.state` fue creado con `speex_preprocess_state_init` y se destruye una sola vez.
            unsafe {
                (self.api.destroy)(self.state);
            }
            self.state = std::ptr::null_mut();
        }
    }
}
