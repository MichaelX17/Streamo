//! Enumeración de pantallas activas en Windows (`user32` `EnumDisplayMonitors`).

use std::ffi::c_void;
use std::ptr::null_mut;
use std::sync::{Mutex, OnceLock};

type HMonitor = *mut c_void;
type Hdc = *mut c_void;
type Bool = i32;

const MONITORINFOF_PRIMARY: u32 = 0x0000_0001;
const EDD_GET_DEVICE_INTERFACE_NAME: u32 = 0x0000_0001;

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct Rect {
    left: i32,
    top: i32,
    right: i32,
    bottom: i32,
}

#[repr(C)]
struct MonitorInfoExW {
    cb_size: u32,
    rc_monitor: Rect,
    rc_work: Rect,
    dw_flags: u32,
    sz_device: [u16; 32],
}

#[repr(C)]
struct DisplayDeviceW {
    cb: u32,
    device_name: [u16; 32],
    device_string: [u16; 128],
    state_flags: u32,
    device_id: [u16; 128],
    device_key: [u16; 128],
}

type MonitorEnumProc = unsafe extern "system" fn(HMonitor, Hdc, *mut Rect, isize) -> Bool;

#[link(name = "user32")]
unsafe extern "system" {
    fn EnumDisplayMonitors(hdc: Hdc, lprc_clip: *const Rect, lpfn_enum: Option<MonitorEnumProc>, dw_data: isize) -> Bool;
    fn GetMonitorInfoW(hmonitor: HMonitor, lpmi: *mut MonitorInfoExW) -> Bool;
    fn EnumDisplayDevicesW(lp_device: *const u16, i_dev_num: u32, lp_display_device: *mut DisplayDeviceW, dw_flags: u32) -> Bool;
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct DisplayDetail {
    pub(crate) id: u32,
    pub(crate) uuid: String,
    pub(crate) name: String,
    pub(crate) width: u32,
    pub(crate) height: u32,
    pub(crate) primary: bool,
    pub(crate) hmonitor: usize,
}

fn cache() -> &'static Mutex<Vec<DisplayDetail>> {
    static CACHE: OnceLock<Mutex<Vec<DisplayDetail>>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(Vec::new()))
}

/// Pantallas activas en orden determinista (principal primero).
pub fn active_displays() -> Vec<u32> {
    active_display_details().into_iter().map(|e| e.id).collect()
}

/// Detalles completos de las pantallas activas (principal primero) y actualiza la caché.
pub(crate) fn active_display_details() -> Vec<DisplayDetail> {
    let entries = enumerate_monitors();
    if let Ok(mut guard) = cache().lock() {
        *guard = entries.clone();
    }
    entries
}

/// Resuelve el `HMONITOR` actual para un `id` de pantalla (refrescando si hace falta).
pub(crate) fn hmonitor_for_id(id: u32) -> Option<usize> {
    let entries = active_display_details();
    entries.into_iter().find(|e| e.id == id).map(|e| e.hmonitor)
}

/// UUID estable de una pantalla (vacío si no existe).
pub fn display_uuid(id: u32) -> String {
    if let Ok(guard) = cache().lock()
        && let Some(found) = guard.iter().find(|e| e.id == id)
    {
        return found.uuid.clone();
    }
    let entries = enumerate_monitors();
    let uuid = entries.iter().find(|e| e.id == id).map(|e| e.uuid.clone()).unwrap_or_default();
    if let Ok(mut guard) = cache().lock() {
        *guard = entries;
    }
    uuid
}

struct RawMonitor {
    primary: bool,
    device_name: String,
    friendly_name: String,
    device_id: String,
    width: u32,
    height: u32,
    hmonitor: usize,
}

fn enumerate_monitors() -> Vec<DisplayDetail> {
    let mut raw: Vec<RawMonitor> = Vec::new();
    // SAFETY: `monitor_enum_proc` cumple la firma `MONITORENUMPROC` y `raw` vive
    // durante toda la llamada síncrona a `EnumDisplayMonitors`.
    let ok = unsafe {
        EnumDisplayMonitors(
            null_mut(),
            null_mut(),
            Some(monitor_enum_proc),
            (&mut raw as *mut Vec<RawMonitor>) as isize,
        )
    };
    if ok == 0 {
        return Vec::new();
    }
    raw.sort_by(|a, b| b.primary.cmp(&a.primary).then_with(|| a.device_name.cmp(&b.device_name)));

    let mut out: Vec<DisplayDetail> = Vec::with_capacity(raw.len());
    for (idx, m) in raw.into_iter().enumerate() {
        let mut id = stable_display_id(&m.device_name);
        while out.iter().any(|e| e.id == id) {
            id = id.wrapping_add(1).max(1);
        }
        let key = if m.device_id.is_empty() { m.device_name.as_bytes() } else { m.device_id.as_bytes() };
        let uuid = format_uuid_from_bytes(b"streamo-win32-display:", key);
        let name = if m.friendly_name.is_empty() {
            format!("Display {}", idx + 1)
        } else {
            m.friendly_name
        };
        out.push(DisplayDetail {
            id,
            uuid,
            name,
            width: m.width,
            height: m.height,
            primary: m.primary,
            hmonitor: m.hmonitor,
        });
    }
    out
}

/// SAFETY: Windows llama a este callback síncronamente desde `EnumDisplayMonitors`
/// con `dw_data` apuntando al `Vec<RawMonitor>` vivo en `enumerate_monitors`.
unsafe extern "system" fn monitor_enum_proc(
    hmonitor: HMonitor,
    _hdc: Hdc,
    _rect: *mut Rect,
    dw_data: isize,
) -> Bool {
    crate::from_system_or(1, || {
        let mut info = MonitorInfoExW {
            cb_size: std::mem::size_of::<MonitorInfoExW>() as u32,
            rc_monitor: Rect::default(),
            rc_work: Rect::default(),
            dw_flags: 0,
            sz_device: [0u16; 32],
        };
        // SAFETY: `info` tiene `cb_size` inicializado con `size_of::<MonitorInfoExW>()`.
        if unsafe { GetMonitorInfoW(hmonitor, &mut info) } == 0 {
            return 1;
        }
        let device_name = utf16_z_to_string(&info.sz_device);
        let primary = (info.dw_flags & MONITORINFOF_PRIMARY) != 0;
        let width = (info.rc_monitor.right - info.rc_monitor.left).max(0) as u32;
        let height = (info.rc_monitor.bottom - info.rc_monitor.top).max(0) as u32;

        let mut dev = DisplayDeviceW {
            cb: std::mem::size_of::<DisplayDeviceW>() as u32,
            device_name: [0u16; 32],
            device_string: [0u16; 128],
            state_flags: 0,
            device_id: [0u16; 128],
            device_key: [0u16; 128],
        };
        // SAFETY: `info.sz_device` termina en NUL y `dev.cb` coincide con `size_of::<DisplayDeviceW>()`.
        let (device_id, friendly_name) = if unsafe {
            EnumDisplayDevicesW(info.sz_device.as_ptr(), 0, &mut dev, EDD_GET_DEVICE_INTERFACE_NAME)
        } != 0
        {
            (utf16_z_to_string(&dev.device_id), utf16_z_to_string(&dev.device_string))
        } else {
            (String::new(), String::new())
        };

        // SAFETY: `dw_data` es el puntero `&mut Vec<RawMonitor>` pasado en `enumerate_monitors`.
        let list = unsafe { &mut *(dw_data as *mut Vec<RawMonitor>) };
        list.push(RawMonitor {
            primary,
            device_name,
            friendly_name,
            device_id,
            width,
            height,
            hmonitor: hmonitor as usize,
        });
        1
    })
}

fn utf16_z_to_string(buf: &[u16]) -> String {
    let len = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
    String::from_utf16_lossy(&buf[..len])
}

fn stable_display_id(name: &str) -> u32 {
    let mut hash: u32 = 0x811C_9DC5;
    for b in name.as_bytes() {
        hash ^= u32::from(*b);
        hash = hash.wrapping_mul(0x0100_0193);
    }
    if hash == 0 { 1 } else { hash }
}

fn format_uuid_from_bytes(domain: &[u8], payload: &[u8]) -> String {
    let mut hash: u128 = 0x6C62_272E_07BB_0142_62B8_2175_6295_C58D;
    const PRIME: u128 = 0x0000_0000_0100_0000_0000_0000_0000_013B;
    for &b in domain.iter().chain(payload.iter()) {
        hash ^= u128::from(b);
        hash = hash.wrapping_mul(PRIME);
    }
    let mut bytes = hash.to_be_bytes();
    bytes[6] = (bytes[6] & 0x0F) | 0x50;
    bytes[8] = (bytes[8] & 0x3F) | 0x80;
    format!(
        "{:02X}{:02X}{:02X}{:02X}-{:02X}{:02X}-{:02X}{:02X}-{:02X}{:02X}-{:02X}{:02X}{:02X}{:02X}{:02X}{:02X}",
        bytes[0], bytes[1], bytes[2], bytes[3],
        bytes[4], bytes[5],
        bytes[6], bytes[7],
        bytes[8], bytes[9],
        bytes[10], bytes[11], bytes[12], bytes[13], bytes[14], bytes[15],
    )
}
