//! Información y ajustes del proceso en Windows (Win32 `kernel32`).

pub use crate::ThreadQos;

use std::ffi::c_void;
use std::sync::atomic::{AtomicUsize, Ordering};

type Handle = *mut c_void;

const THREAD_PRIORITY_BELOW_NORMAL: i32 = -1;
const THREAD_PRIORITY_ABOVE_NORMAL: i32 = 1;
const THREAD_PRIORITY_HIGHEST: i32 = 2;

const PROCESS_QUERY_LIMITED_INFORMATION: u32 = 0x1000;
const STILL_ACTIVE: u32 = 259;

const ES_CONTINUOUS: u32 = 0x8000_0000;
const ES_SYSTEM_REQUIRED: u32 = 0x0000_0001;
const ES_DISPLAY_REQUIRED: u32 = 0x0000_0002;

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct FileTime {
    low: u32,
    high: u32,
}

#[repr(C)]
#[derive(Default)]
struct ProcessMemoryCounters {
    cb: u32,
    page_fault_count: u32,
    peak_working_set_size: usize,
    working_set_size: usize,
    quota_peak_paged_pool_usage: usize,
    quota_paged_pool_usage: usize,
    quota_peak_non_paged_pool_usage: usize,
    quota_non_paged_pool_usage: usize,
    pagefile_usage: usize,
    peak_pagefile_usage: usize,
}

#[repr(C)]
struct MemoryStatusEx {
    dw_length: u32,
    dw_memory_load: u32,
    ull_total_phys: u64,
    ull_avail_phys: u64,
    ull_total_page_file: u64,
    ull_avail_page_file: u64,
    ull_total_virtual: u64,
    ull_avail_virtual: u64,
    ull_avail_extended_virtual: u64,
}

#[link(name = "kernel32")]
unsafe extern "system" {
    fn GetCurrentThread() -> Handle;
    fn SetThreadPriority(thread: Handle, priority: i32) -> i32;
    fn GetCurrentProcess() -> Handle;
    fn GetProcessTimes(
        process: Handle,
        creation: *mut FileTime,
        exit: *mut FileTime,
        kernel: *mut FileTime,
        user: *mut FileTime,
    ) -> i32;
    fn K32GetProcessMemoryInfo(process: Handle, counters: *mut ProcessMemoryCounters, cb: u32) -> i32;
    fn OpenProcess(desired_access: u32, inherit_handle: i32, process_id: u32) -> Handle;
    fn GetExitCodeProcess(process: Handle, exit_code: *mut u32) -> i32;
    fn CloseHandle(handle: Handle) -> i32;
    fn GlobalMemoryStatusEx(buffer: *mut MemoryStatusEx) -> i32;
    fn SetThreadExecutionState(es_flags: u32) -> u32;
}

/// Ejecuta `work` en un hilo separado con captura de pánicos.
pub fn spawn_detached(name: &str, work: impl FnOnce() + Send + 'static) {
    let clean: String = name.chars().filter(|&c| c != '\0').collect();
    if let Err(e) = std::thread::Builder::new().name(clean).spawn(move || crate::from_system(work)) {
        log::error!("No se pudo crear el hilo {name}: {e}");
    }
}

/// Ejecuta `work` en segundo plano con prioridad `Utility` y captura de pánicos.
pub fn spawn_utility(work: impl FnOnce() + Send + 'static) {
    spawn_detached("streamo-util", move || {
        set_thread_qos(ThreadQos::Utility);
        work();
    });
}

/// Segundos de CPU (usuario + kernel) consumidos por el proceso.
pub fn cpu_time_secs() -> f64 {
    let mut creation = FileTime::default();
    let mut exit = FileTime::default();
    let mut kernel = FileTime::default();
    let mut user = FileTime::default();
    // SAFETY: `GetCurrentProcess()` devuelve un pseudo-handle válido y los 4
    // punteros apuntan a `FileTime` locales escribibles.
    let ok = unsafe { GetProcessTimes(GetCurrentProcess(), &mut creation, &mut exit, &mut kernel, &mut user) };
    if ok == 0 {
        return 0.0;
    }
    let to_secs = |ft: FileTime| (((ft.high as u64) << 32) | (ft.low as u64)) as f64 / 10_000_000.0;
    to_secs(kernel) + to_secs(user)
}

/// Fija la prioridad del hilo actual en Windows.
pub fn set_thread_qos(qos: ThreadQos) -> bool {
    let prio = match qos {
        ThreadQos::UserInteractive => THREAD_PRIORITY_HIGHEST,
        ThreadQos::UserInitiated => THREAD_PRIORITY_ABOVE_NORMAL,
        ThreadQos::Utility => THREAD_PRIORITY_BELOW_NORMAL,
    };
    // SAFETY: `GetCurrentThread()` devuelve el pseudo-handle del hilo actual.
    unsafe { SetThreadPriority(GetCurrentThread(), prio) != 0 }
}

/// Memoria física residente (`WorkingSetSize`), en bytes.
pub fn phys_footprint() -> Option<u64> {
    let mut counters = ProcessMemoryCounters {
        cb: std::mem::size_of::<ProcessMemoryCounters>() as u32,
        ..ProcessMemoryCounters::default()
    };
    // SAFETY: `GetCurrentProcess()` es válido y `counters.cb` coincide con el tamaño de la estructura.
    let ok = unsafe { K32GetProcessMemoryInfo(GetCurrentProcess(), &mut counters, counters.cb) };
    (ok != 0).then_some(counters.working_set_size as u64)
}

/// Comprueba si el proceso `pid` sigue vivo.
pub fn is_alive(pid: u32) -> bool {
    if pid == 0 {
        return false;
    }
    // SAFETY: `OpenProcess` devuelve un handle válido o nulo; se cierra antes de volver.
    let handle = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid) };
    if handle.is_null() {
        return false;
    }
    let mut code = 0u32;
    // SAFETY: `handle` no es nulo y `code` es una variable local escribible.
    let alive = unsafe { GetExitCodeProcess(handle, &mut code) != 0 && code == STILL_ACTIVE };
    // SAFETY: `handle` fue abierto por `OpenProcess` y se cierra exactamente una vez.
    unsafe { CloseHandle(handle) };
    alive
}

pub fn os_name() -> &'static str {
    "Windows"
}

pub fn os_version() -> String {
    std::env::var("OS").unwrap_or_else(|_| "Windows".into())
}

pub fn os_version_string() -> String {
    os_version()
}

pub fn os_release() -> String {
    "Windows".into()
}

pub fn cpu_brand() -> String {
    std::env::var("PROCESSOR_IDENTIFIER").unwrap_or_else(|_| std::env::consts::ARCH.to_string())
}

pub fn cpu_cores() -> (u64, u64) {
    let logical = std::thread::available_parallelism().map(|n| n.get() as u64).unwrap_or(1);
    (logical, logical)
}

pub fn memory_bytes() -> (u64, u64) {
    let mut status = MemoryStatusEx {
        dw_length: std::mem::size_of::<MemoryStatusEx>() as u32,
        dw_memory_load: 0,
        ull_total_phys: 0,
        ull_avail_phys: 0,
        ull_total_page_file: 0,
        ull_avail_page_file: 0,
        ull_total_virtual: 0,
        ull_avail_virtual: 0,
        ull_avail_extended_virtual: 0,
    };
    // SAFETY: `status.dw_length` coincide con el tamaño de `MemoryStatusEx`.
    if unsafe { GlobalMemoryStatusEx(&mut status) } != 0 {
        (status.ull_total_phys, status.ull_avail_phys)
    } else {
        (0, 0)
    }
}

static ACTIVE_INHIBITS: AtomicUsize = AtomicUsize::new(0);

/// Actividad de energía del proceso: impide la suspensión mediante `SetThreadExecutionState`.
pub struct Activity;

impl Activity {
    pub fn prevent_sleep(keep_display: bool, _reason: &str) -> Self {
        ACTIVE_INHIBITS.fetch_add(1, Ordering::Relaxed);
        let mut flags = ES_CONTINUOUS | ES_SYSTEM_REQUIRED;
        if keep_display {
            flags |= ES_DISPLAY_REQUIRED;
        }
        // SAFETY: sólo actualiza las banderas de energía del hilo actual; no recibe punteros.
        unsafe { SetThreadExecutionState(flags) };
        Self
    }
}

impl Drop for Activity {
    fn drop(&mut self) {
        if ACTIVE_INHIBITS.fetch_sub(1, Ordering::Relaxed) == 1 {
            // SAFETY: restaura el estado de energía por defecto del hilo actual.
            unsafe { SetThreadExecutionState(ES_CONTINUOUS) };
        }
    }
}
