//! Host C-ABI de complementos de audio VST 2.x (`VSTPluginMain` / `main`, `AEffect`).
//!
//! Carga dinámicamente `.so` (Linux), `.vst`/`.dylib` (macOS) o `.dll` (Windows)
//! sin dependencias de SDK propietario, expone parámetros y chunks de estado de
//! forma segura y permite abrir la interfaz nativa (`effEditOpen`).

use std::ffi::{CStr, c_char, c_void};
use std::path::{Path, PathBuf};

const VST_MAGIC: i32 = i32::from_be_bytes(*b"VstP");
const EFF_FLAGS_HAS_EDITOR: i32 = 1 << 0;
const EFF_FLAGS_CAN_REPLACING: i32 = 1 << 4;
const EFF_FLAGS_PROGRAM_CHUNKS: i32 = 1 << 5;

const EFF_OPEN: i32 = 0;
const EFF_CLOSE: i32 = 1;
const EFF_GET_PARAM_NAME: i32 = 8;
const EFF_SET_SAMPLE_RATE: i32 = 10;
const EFF_SET_BLOCK_SIZE: i32 = 11;
const EFF_MAINS_CHANGED: i32 = 12;
#[cfg(target_os = "linux")]
const EFF_EDIT_GET_RECT: i32 = 13;
#[cfg(target_os = "linux")]
const EFF_EDIT_OPEN: i32 = 14;
#[cfg(target_os = "linux")]
const EFF_EDIT_CLOSE: i32 = 15;
const EFF_GET_CHUNK: i32 = 23;
const EFF_SET_CHUNK: i32 = 24;

const AUDIO_MASTER_VERSION: i32 = 1;
const AUDIO_MASTER_CURRENT_ID: i32 = 2;

#[cfg(target_os = "linux")]
#[repr(C)]
struct ERect {
    top: i16,
    left: i16,
    bottom: i16,
    right: i16,
}

type AudioMasterCallback = unsafe extern "C" fn(
    effect: *mut AEffect,
    opcode: i32,
    index: i32,
    value: isize,
    ptr: *mut c_void,
    opt: f32,
) -> isize;

type DispatcherProc = unsafe extern "C" fn(
    effect: *mut AEffect,
    opcode: i32,
    index: i32,
    value: isize,
    ptr: *mut c_void,
    opt: f32,
) -> isize;

type ProcessProc = unsafe extern "C" fn(
    effect: *mut AEffect,
    inputs: *const *const f32,
    outputs: *mut *mut f32,
    sample_frames: i32,
);

type SetParameterProc = unsafe extern "C" fn(effect: *mut AEffect, index: i32, value: f32);
type GetParameterProc = unsafe extern "C" fn(effect: *mut AEffect, index: i32) -> f32;
type VstEntryProc = unsafe extern "C" fn(callback: AudioMasterCallback) -> *mut AEffect;

/// Cabecera estándar VST 2.4 (`aeffect.h`).
#[repr(C)]
struct AEffect {
    magic: i32,
    dispatcher: Option<DispatcherProc>,
    process_deprecated: Option<ProcessProc>,
    set_parameter: Option<SetParameterProc>,
    get_parameter: Option<GetParameterProc>,
    num_programs: i32,
    num_params: i32,
    num_inputs: i32,
    num_outputs: i32,
    flags: i32,
    resvd1: isize,
    resvd2: isize,
    initial_delay: i32,
    real_qualities: i32,
    off_qualities: i32,
    io_ratio: f32,
    object: *mut c_void,
    user: *mut c_void,
    unique_id: i32,
    version: i32,
    process_replacing: Option<ProcessProc>,
    process_double_replacing: *const c_void,
    future: [u8; 56],
}

unsafe extern "C" fn host_callback(
    _effect: *mut AEffect,
    opcode: i32,
    _index: i32,
    _value: isize,
    _ptr: *mut c_void,
    _opt: f32,
) -> isize {
    match opcode {
        AUDIO_MASTER_VERSION => 2400,
        AUDIO_MASTER_CURRENT_ID => 0,
        _ => 0,
    }
}

/// Información de un plugin VST 2.x descubierto en disco.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Vst2Info {
    pub name: String,
    pub path: PathBuf,
}

/// Escanea las rutas estándar de VST 2.x del sistema operativo.
pub fn scan_plugins() -> Vec<Vst2Info> {
    let mut dirs_to_scan: Vec<PathBuf> = Vec::new();
    #[cfg(target_os = "linux")]
    {
        if let Some(home) = std::env::var_os("HOME") {
            let h = PathBuf::from(home);
            dirs_to_scan.push(h.join(".vst"));
            dirs_to_scan.push(h.join(".lxvst"));
        }
        dirs_to_scan.push(PathBuf::from("/usr/lib/vst"));
        dirs_to_scan.push(PathBuf::from("/usr/lib/lxvst"));
        dirs_to_scan.push(PathBuf::from("/usr/local/lib/vst"));
        dirs_to_scan.push(PathBuf::from("/usr/local/lib/lxvst"));
    }
    #[cfg(target_os = "macos")]
    {
        if let Some(home) = std::env::var_os("HOME") {
            dirs_to_scan.push(PathBuf::from(home).join("Library/Audio/Plug-Ins/VST"));
        }
        dirs_to_scan.push(PathBuf::from("/Library/Audio/Plug-Ins/VST"));
    }
    #[cfg(target_os = "windows")]
    {
        dirs_to_scan.push(PathBuf::from(r"C:\Program Files\VSTPlugins"));
        dirs_to_scan.push(PathBuf::from(r"C:\Program Files\Common Files\VST2"));
        dirs_to_scan.push(PathBuf::from(r"C:\Program Files\Steinberg\VstPlugins"));
    }

    let mut found = Vec::new();
    let mut seen = std::collections::HashSet::new();
    for root in dirs_to_scan {
        if !root.is_dir() {
            continue;
        }
        let mut stack = vec![(root, 0usize)];
        while let Some((dir, depth)) = stack.pop() {
            let Ok(entries) = std::fs::read_dir(&dir) else { continue };
            for entry in entries.flatten() {
                let path = entry.path();
                let Ok(ft) = entry.file_type() else { continue };
                let ext = path.extension().and_then(|e| e.to_str()).unwrap_or("");
                #[cfg(target_os = "linux")]
                let is_plugin = ft.is_file() && ext.eq_ignore_ascii_case("so");
                #[cfg(target_os = "windows")]
                let is_plugin = ft.is_file() && ext.eq_ignore_ascii_case("dll");
                #[cfg(target_os = "macos")]
                let is_plugin = (ft.is_dir() && ext.eq_ignore_ascii_case("vst"))
                    || (ft.is_file() && ext.eq_ignore_ascii_case("dylib"));

                if is_plugin {
                    if seen.insert(path.clone()) {
                        let name = path
                            .file_stem()
                            .and_then(|s| s.to_str())
                            .unwrap_or("VST2")
                            .to_string();
                        found.push(Vst2Info { name, path });
                    }
                } else if ft.is_dir() && depth < 4 {
                    stack.push((path, depth + 1));
                }
            }
        }
    }
    found.sort_by_key(|a| a.name.to_lowercase());
    found
}

#[cfg(unix)]
struct NativeLib(*mut c_void);

#[cfg(unix)]
impl NativeLib {
    fn open(path: &Path) -> Result<Self, String> {
        use std::ffi::CString;
        use std::os::unix::ffi::OsStrExt;
        let cpath = CString::new(path.as_os_str().as_bytes()).map_err(|e| e.to_string())?;
        // SAFETY: `cpath` es una cadena C válida terminada en NUL.
        let handle = unsafe { libc::dlopen(cpath.as_ptr(), libc::RTLD_NOW | libc::RTLD_LOCAL) };
        if handle.is_null() {
            // SAFETY: `dlerror` devuelve un puntero C válido (o NULL) tras un fallo de `dlopen`.
            let err = unsafe {
                let p = libc::dlerror();
                if p.is_null() { "dlopen falló".to_string() } else { CStr::from_ptr(p).to_string_lossy().into_owned() }
            };
            return Err(err);
        }
        Ok(Self(handle))
    }

    fn symbol(&self, name: &CStr) -> Option<*mut c_void> {
        // SAFETY: `self.0` es un handle válido abierto por `dlopen` y `name` termina en NUL.
        let p = unsafe { libc::dlsym(self.0, name.as_ptr()) };
        if p.is_null() { None } else { Some(p) }
    }
}

#[cfg(unix)]
impl Drop for NativeLib {
    fn drop(&mut self) {
        if !self.0.is_null() {
            // SAFETY: `self.0` se obtuvo de `dlopen` y se libera una única vez al soltar el plugin.
            unsafe {
                libc::dlclose(self.0);
            }
            self.0 = std::ptr::null_mut();
        }
    }
}

#[cfg(windows)]
struct NativeLib(windows::Win32::Foundation::HMODULE);

#[cfg(windows)]
impl NativeLib {
    fn open(path: &Path) -> Result<Self, String> {
        use std::os::windows::ffi::OsStrExt;
        use windows::Win32::System::LibraryLoader::LoadLibraryW;
        use windows::core::PCWSTR;
        let wide: Vec<u16> = path.as_os_str().encode_wide().chain(Some(0)).collect();
        // SAFETY: `wide` es UTF-16 terminado en NUL.
        let h = unsafe { LoadLibraryW(PCWSTR(wide.as_ptr())) }.map_err(|e| e.to_string())?;
        Ok(Self(h))
    }

    fn symbol(&self, name: &CStr) -> Option<*mut c_void> {
        use windows::Win32::System::LibraryLoader::GetProcAddress;
        use windows::core::PCSTR;
        // SAFETY: `self.0` es un HMODULE válido y `name` termina en NUL.
        unsafe { GetProcAddress(self.0, PCSTR(name.as_ptr().cast::<u8>())) }.map(|f| f as *mut c_void)
    }
}

#[cfg(windows)]
impl Drop for NativeLib {
    fn drop(&mut self) {
        use windows::Win32::Foundation::FreeLibrary;
        // SAFETY: `self.0` fue cargado con `LoadLibraryW` y se libera una sola vez.
        let _ = unsafe { FreeLibrary(self.0) };
    }
}

const MAX_CHANNELS: usize = 64;

/// Búferes preasignados por canal y tablas de punteros para invocar `processReplacing`
/// sin asignaciones en el hilo de audio, soportando plugins multicanal (>2 canales)
/// de forma segura mientras enruta los canales 0–1 al par estéreo L/R.
struct ChannelBuffers {
    in_bufs: Vec<Vec<f32>>,
    out_bufs: Vec<Vec<f32>>,
    in_ptrs: Vec<*const f32>,
    out_ptrs: Vec<*mut f32>,
    declared_outputs: usize,
    max_block: usize,
}

impl ChannelBuffers {
    fn new(num_inputs: i32, num_outputs: i32, max_block: usize) -> Result<Self, String> {
        if num_inputs < 0
            || num_outputs < 0
            || num_inputs as usize > MAX_CHANNELS
            || num_outputs as usize > MAX_CHANNELS
        {
            return Err(format!(
                "El plugin VST2 declaró un número de canales no soportado ({num_inputs} entradas, {num_outputs} salidas; máximo {MAX_CHANNELS})."
            ));
        }
        let declared_inputs = num_inputs as usize;
        let declared_outputs = num_outputs as usize;
        let in_channels = declared_inputs.max(2);
        let out_channels = declared_outputs.max(2);
        Ok(Self {
            in_bufs: vec![vec![0.0; max_block]; in_channels],
            out_bufs: vec![vec![0.0; max_block]; out_channels],
            in_ptrs: vec![std::ptr::null(); in_channels],
            out_ptrs: vec![std::ptr::null_mut(); out_channels],
            declared_outputs,
            max_block,
        })
    }

    fn process_stereo_with<F>(&mut self, samples: &mut [[f32; 2]], mut invoke: F)
    where
        F: FnMut(*const *const f32, *mut *mut f32, i32),
    {
        let mut offset = 0usize;
        while offset < samples.len() {
            let chunk = (samples.len() - offset).min(self.max_block);
            for i in 0..chunk {
                self.in_bufs[0][i] = samples[offset + i][0];
                self.in_bufs[1][i] = samples[offset + i][1];
            }
            for buf in &mut self.in_bufs[2..] {
                buf[..chunk].fill(0.0);
            }
            for buf in &mut self.out_bufs {
                buf[..chunk].fill(0.0);
            }
            for (ptr, buf) in self.in_ptrs.iter_mut().zip(self.in_bufs.iter()) {
                *ptr = buf.as_ptr();
            }
            for (ptr, buf) in self.out_ptrs.iter_mut().zip(self.out_bufs.iter_mut()) {
                *ptr = buf.as_mut_ptr();
            }
            invoke(self.in_ptrs.as_ptr(), self.out_ptrs.as_mut_ptr(), chunk as i32);
            let mono_out = self.declared_outputs == 1;
            for i in 0..chunk {
                let l = self.out_bufs[0][i];
                let r = if mono_out { l } else { self.out_bufs[1][i] };
                samples[offset + i][0] = if l.is_finite() { l } else { 0.0 };
                samples[offset + i][1] = if r.is_finite() { r } else { 0.0 };
            }
            offset += chunk;
        }
    }
}

/// Instancia cargada de un plugin VST 2.x lista para procesar bloques estéreo.
pub struct Vst2Plugin {
    _lib: NativeLib,
    effect: *mut AEffect,
    buffers: ChannelBuffers,
}

// SAFETY: La instancia del plugin VST2 se posee en exclusiva (`&mut self`) y se
// procesa de forma secuencial en el hilo de audio sin alias concurrente.
unsafe impl Send for Vst2Plugin {}

impl Vst2Plugin {
    pub fn load(path: &Path, sample_rate: f32, block_size: usize) -> Result<Self, String> {
        let resolved = resolve_plugin_binary(path);
        let lib = NativeLib::open(&resolved)?;
        let entry_ptr = lib
            .symbol(c"VSTPluginMain")
            .or_else(|| lib.symbol(c"main"))
            .or_else(|| lib.symbol(c"main_macho"))
            .ok_or_else(|| "El binario no exporta `VSTPluginMain` ni `main`.".to_string())?;

        // SAFETY: El símbolo exportado por un plugin VST 2.x sigue la firma `VstEntryProc`.
        let entry: VstEntryProc = unsafe { std::mem::transmute::<*mut c_void, VstEntryProc>(entry_ptr) };
        // SAFETY: `host_callback` tiene la firma exacta `AudioMasterCallback`.
        let effect = unsafe { entry(host_callback) };
        if effect.is_null() {
            return Err("El plugin VST2 devolvió un AEffect nulo.".into());
        }
        // SAFETY: `effect` no es nulo y acaba de ser inicializado por el plugin.
        let (magic, num_inputs, num_outputs) = unsafe {
            ((*effect).magic, (*effect).num_inputs, (*effect).num_outputs)
        };
        if magic != VST_MAGIC {
            return Err("El archivo no tiene firma VST 2.x válida (`VstP`).".into());
        }

        let max_block = block_size.max(512);
        let buffers = ChannelBuffers::new(num_inputs, num_outputs, max_block)?;
        let mut plugin = Self { _lib: lib, effect, buffers };
        plugin.dispatch(EFF_OPEN, 0, 0, std::ptr::null_mut(), 0.0);
        // Algunos plugins ajustan `numInputs`/`numOutputs` durante `effOpen`.
        // SAFETY: `plugin.effect` sigue siendo válido tras `EFF_OPEN`.
        let (post_in, post_out) = unsafe { ((*plugin.effect).num_inputs, (*plugin.effect).num_outputs) };
        if post_in != num_inputs || post_out != num_outputs {
            plugin.buffers = ChannelBuffers::new(post_in, post_out, max_block)?;
        }
        plugin.dispatch(EFF_SET_SAMPLE_RATE, 0, 0, std::ptr::null_mut(), sample_rate);
        plugin.dispatch(EFF_SET_BLOCK_SIZE, 0, max_block as isize, std::ptr::null_mut(), 0.0);
        plugin.dispatch(EFF_MAINS_CHANGED, 0, 1, std::ptr::null_mut(), 0.0);
        Ok(plugin)
    }

    fn dispatch(&self, opcode: i32, index: i32, value: isize, ptr: *mut c_void, opt: f32) -> isize {
        // SAFETY: `self.effect` es un puntero válido durante toda la vida de `Vst2Plugin`.
        let disp = unsafe { (*self.effect).dispatcher };
        if let Some(f) = disp {
            // SAFETY: El dispatcher del plugin acepta la firma estándar VST 2.4.
            unsafe { f(self.effect, opcode, index, value, ptr, opt) }
        } else {
            0
        }
    }

    pub fn num_params(&self) -> usize {
        // SAFETY: `self.effect` es válido.
        let n = unsafe { (*self.effect).num_params };
        n.clamp(0, 128) as usize
    }

    pub fn param_name(&self, index: usize) -> String {
        let mut buf = [0u8; 64];
        self.dispatch(EFF_GET_PARAM_NAME, index as i32, 0, buf.as_mut_ptr().cast::<c_void>(), 0.0);
        buf[63] = 0;
        // SAFETY: Garantizamos NUL-terminación en el último byte antes de leer como CStr.
        let name = unsafe { CStr::from_ptr(buf.as_ptr().cast::<c_char>()) }
            .to_string_lossy()
            .trim()
            .to_string();
        if name.is_empty() { format!("Param {}", index + 1) } else { name }
    }

    pub fn get_parameter(&self, index: usize) -> f32 {
        if index >= self.num_params() {
            return 0.0;
        }
        // SAFETY: `self.effect` es válido e `index` está en rango.
        let f = unsafe { (*self.effect).get_parameter };
        f.map(|cb| {
            // SAFETY: Invocación estándar `getParameter` con índice validado.
            unsafe { cb(self.effect, index as i32) }
        })
        .unwrap_or(0.0)
        .clamp(0.0, 1.0)
    }

    pub fn set_parameter(&mut self, index: usize, value: f32) {
        if index >= self.num_params() {
            return;
        }
        // SAFETY: `self.effect` es válido e `index` está en rango.
        let f = unsafe { (*self.effect).set_parameter };
        if let Some(cb) = f {
            // SAFETY: Invocación estándar `setParameter` con valor finito en [0, 1].
            unsafe { cb(self.effect, index as i32, value.clamp(0.0, 1.0)) };
        }
    }

    pub fn get_chunk(&self) -> Option<Vec<u8>> {
        // SAFETY: `self.effect` es válido.
        let flags = unsafe { (*self.effect).flags };
        if (flags & EFF_FLAGS_PROGRAM_CHUNKS) == 0 {
            return None;
        }
        let mut ptr: *mut c_void = std::ptr::null_mut();
        let len = self.dispatch(EFF_GET_CHUNK, 0, 0, (&mut ptr as *mut *mut c_void).cast::<c_void>(), 0.0);
        if len <= 0 || ptr.is_null() {
            return None;
        }
        // SAFETY: El plugin devolvió un búfer de `len` bytes válido hasta la siguiente llamada.
        let slice = unsafe { std::slice::from_raw_parts(ptr.cast::<u8>(), len as usize) };
        Some(slice.to_vec())
    }

    pub fn set_chunk(&mut self, data: &[u8]) -> bool {
        if data.is_empty() {
            return false;
        }
        // SAFETY: `self.effect` es válido.
        let flags = unsafe { (*self.effect).flags };
        if (flags & EFF_FLAGS_PROGRAM_CHUNKS) == 0 {
            return false;
        }
        self.dispatch(
            EFF_SET_CHUNK,
            0,
            data.len() as isize,
            data.as_ptr() as *mut c_void,
            0.0,
        ) != 0
    }

    pub fn has_editor(&self) -> bool {
        // SAFETY: `self.effect` es válido.
        let flags = unsafe { (*self.effect).flags };
        (flags & EFF_FLAGS_HAS_EDITOR) != 0
    }

    /// Procesa un bloque estéreo in-place sin asignaciones dinámicas.
    pub fn process_stereo(&mut self, samples: &mut [[f32; 2]]) {
        // SAFETY: `self.effect` es válido.
        let (flags, proc_rep, cur_in, cur_out) = unsafe {
            (
                (*self.effect).flags,
                (*self.effect).process_replacing,
                (*self.effect).num_inputs,
                (*self.effect).num_outputs,
            )
        };
        if (flags & EFF_FLAGS_CAN_REPLACING) == 0 {
            return;
        }
        let Some(process_replacing) = proc_rep else { return };
        if cur_in < 0
            || cur_out < 0
            || (cur_in as usize) > self.buffers.in_bufs.len()
            || (cur_out as usize) > self.buffers.out_bufs.len()
        {
            return;
        }

        let effect = self.effect;
        self.buffers.process_stereo_with(samples, |in_ptrs, out_ptrs, frames| {
            // SAFETY: `in_ptrs` y `out_ptrs` apuntan a `>= cur_in.max(2)` y `>= cur_out.max(2)`
            // canales contiguos de al menos `frames` muestras f32 válidas y disjuntas; `frames <= max_block`.
            unsafe {
                process_replacing(effect, in_ptrs, out_ptrs, frames);
            }
        });
    }
}

impl Drop for Vst2Plugin {
    fn drop(&mut self) {
        if !self.effect.is_null() {
            self.dispatch(EFF_MAINS_CHANGED, 0, 0, std::ptr::null_mut(), 0.0);
            self.dispatch(EFF_CLOSE, 0, 0, std::ptr::null_mut(), 0.0);
            self.effect = std::ptr::null_mut();
        }
    }
}

/// Abre la interfaz nativa (`effEditOpen`) de un plugin VST2 en una ventana auxiliar
/// (en Linux X11/XWayland crea una ventana X11 dedicada; devuelve error limpio si
/// el plugin no tiene editor o no hay servidor X11 disponible).
#[cfg(target_os = "linux")]
pub fn open_editor_window(path: &Path) -> Result<(), String> {
    use x11rb::connection::Connection;
    use x11rb::protocol::xproto::{ConnectionExt, CreateWindowAux, EventMask, WindowClass};

    let path = path.to_path_buf();
    let (tx, rx) = std::sync::mpsc::channel::<Result<(), String>>();
    std::thread::Builder::new()
        .name("streamo-vst2-ui".into())
        .spawn(move || {
            let plugin = match Vst2Plugin::load(&path, 48_000.0, 512) {
                Ok(p) => p,
                Err(e) => {
                    let _ = tx.send(Err(e));
                    return;
                }
            };
            if !plugin.has_editor() {
                let _ = tx.send(Err("Este plugin VST2 no incluye interfaz gráfica propia.".into()));
                return;
            }
            let Ok((conn, screen_num)) = x11rb::connect(None) else {
                let _ = tx.send(Err("No hay sesión X11/XWayland disponible para abrir el editor VST2.".into()));
                return;
            };
            let screen = &conn.setup().roots[screen_num];
            let Ok(win_id) = conn.generate_id() else {
                let _ = tx.send(Err("No se pudo generar identificador de ventana X11.".into()));
                return;
            };

            let mut rect_ptr: *mut ERect = std::ptr::null_mut();
            plugin.dispatch(
                EFF_EDIT_GET_RECT,
                0,
                0,
                (&mut rect_ptr as *mut *mut ERect).cast::<c_void>(),
                0.0,
            );
            let (w, h) = if !rect_ptr.is_null() {
                // SAFETY: El plugin rellenó `rect_ptr` con un `ERect` válido en `effEditGetRect`.
                let r = unsafe { &*rect_ptr };
                (
                    (i32::from(r.right) - i32::from(r.left)).clamp(200, 1920) as u16,
                    (i32::from(r.bottom) - i32::from(r.top)).clamp(120, 1200) as u16,
                )
            } else {
                (640u16, 420u16)
            };

            let aux = CreateWindowAux::new().event_mask(EventMask::STRUCTURE_NOTIFY | EventMask::EXPOSURE);
            if conn
                .create_window(0, win_id, screen.root, 0, 0, w, h, 0, WindowClass::INPUT_OUTPUT, 0, &aux)
                .is_err()
                || conn.map_window(win_id).is_err()
                || conn.flush().is_err()
            {
                let _ = tx.send(Err("No se pudo crear la ventana X11 del editor VST2.".into()));
                return;
            }

            plugin.dispatch(EFF_EDIT_OPEN, 0, 0, win_id as usize as *mut c_void, 0.0);
            let _ = tx.send(Ok(()));

            while let Ok(ev) = conn.wait_for_event() {
                if matches!(ev, x11rb::protocol::Event::DestroyNotify(_)) {
                    break;
                }
            }
            plugin.dispatch(EFF_EDIT_CLOSE, 0, 0, std::ptr::null_mut(), 0.0);
        })
        .map_err(|e| e.to_string())?;

    rx.recv().unwrap_or_else(|_| Err("El hilo del editor VST2 terminó inesperadamente.".into()))
}

#[cfg(not(target_os = "linux"))]
pub fn open_editor_window(_path: &Path) -> Result<(), String> {
    Err("La ventana nativa del editor VST2 se abrirá desde los controles de parámetros en esta plataforma.".into())
}

fn resolve_plugin_binary(path: &Path) -> PathBuf {
    #[cfg(target_os = "macos")]
    if path.is_dir() && path.extension().and_then(|e| e.to_str()).is_some_and(|e| e.eq_ignore_ascii_case("vst")) {
        if let Some(stem) = path.file_stem() {
            let candidate = path.join("Contents/MacOS").join(stem);
            if candidate.is_file() {
                return candidate;
            }
        }
    }
    path.to_path_buf()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn channel_buffers_rejects_negative_and_excessive_channel_counts() {
        assert!(ChannelBuffers::new(-1, 2, 512).is_err());
        assert!(ChannelBuffers::new(2, -1, 512).is_err());
        assert!(ChannelBuffers::new((MAX_CHANNELS + 1) as i32, 2, 512).is_err());
        assert!(ChannelBuffers::new(2, (MAX_CHANNELS + 1) as i32, 512).is_err());
        assert!(ChannelBuffers::new(MAX_CHANNELS as i32, MAX_CHANNELS as i32, 512).is_ok());
    }

    #[test]
    fn channel_buffers_handles_multichannel_plugin_without_oob() {
        let num_in = 6usize;
        let num_out = 8usize;
        let mut bufs = ChannelBuffers::new(num_in as i32, num_out as i32, 64).unwrap();
        assert_eq!(bufs.in_bufs.len(), num_in);
        assert_eq!(bufs.out_bufs.len(), num_out);
        assert_eq!(bufs.in_ptrs.len(), num_in);
        assert_eq!(bufs.out_ptrs.len(), num_out);

        let mut samples = [[0.25f32, -0.5]; 100]; // spans > 1 block (64 + 36)
        bufs.process_stereo_with(&mut samples, |in_ptrs, out_ptrs, frames| {
            let n = frames as usize;
            // SAFETY: `ChannelBuffers` provides `num_in` input and `num_out` output channels of `>= n` samples.
            let ins = unsafe { std::slice::from_raw_parts(in_ptrs, num_in) };
            // SAFETY: `ChannelBuffers` provides `num_out` disjoint mutable output channel pointers.
            let outs = unsafe { std::slice::from_raw_parts(out_ptrs, num_out) };

            // Verify extra input channels (2..num_in) are zero-filled and readable.
            for &ch_ptr in &ins[2..] {
                // SAFETY: Each input channel buffer has at least `n` initialized floats.
                let ch = unsafe { std::slice::from_raw_parts(ch_ptr, n) };
                assert!(ch.iter().all(|&v| v == 0.0));
            }

            // Write to every output channel (including extra channels 2..num_out) to confirm no OOB writes.
            // SAFETY: `ins[0]` and `ins[1]` have at least `n` readable floats.
            let (in_l, in_r) = unsafe {
                (std::slice::from_raw_parts(ins[0], n), std::slice::from_raw_parts(ins[1], n))
            };
            for (ch_idx, &ch_ptr) in outs.iter().enumerate() {
                // SAFETY: Each output channel buffer has at least `n` writable floats.
                let out = unsafe { std::slice::from_raw_parts_mut(ch_ptr, n) };
                for i in 0..n {
                    out[i] = match ch_idx {
                        0 => in_l[i] * 2.0,
                        1 => in_r[i] * 2.0,
                        _ => ch_idx as f32,
                    };
                }
            }
        });

        for frame in samples {
            assert!((frame[0] - 0.5).abs() < 1e-6);
            assert!((frame[1] + 1.0).abs() < 1e-6);
        }
    }

    #[test]
    fn channel_buffers_duplicates_mono_output_to_stereo() {
        let mut bufs = ChannelBuffers::new(1, 1, 64).unwrap();
        let mut samples = [[0.5f32, -0.25]; 8];
        bufs.process_stereo_with(&mut samples, |in_ptrs, out_ptrs, frames| {
            let n = frames as usize;
            // SAFETY: `ChannelBuffers` guarantees at least 2 input/output channels of `>= n` samples.
            unsafe {
                let in0 = std::slice::from_raw_parts(*in_ptrs, n);
                let out0 = std::slice::from_raw_parts_mut(*out_ptrs, n);
                for i in 0..n {
                    out0[i] = in0[i] * 0.5;
                }
            }
        });
        for frame in samples {
            assert!((frame[0] - 0.25).abs() < 1e-6);
            assert!((frame[1] - 0.25).abs() < 1e-6);
        }
    }
}
