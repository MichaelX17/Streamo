//! Enumeración de pantallas activas en Linux a partir de DRM sysfs (`/sys/class/drm`).
//!
//! Funciona igual en Wayland, X11 y entornos sin servidor gráfico, sin añadir
//! dependencias externas. Cada conector activo (`status == "connected"` y
//! `enabled != "disabled"`) recibe un identificador `u32` determinista y un
//! UUID estable derivado de su EDID (o del nombre del conector si no hay EDID).

use std::fs;
use std::path::Path;
use std::sync::{Mutex, OnceLock};

const DRM_SYSFS_DIR: &str = "/sys/class/drm";

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct DisplayDetails {
    pub id: u32,
    pub uuid: String,
    pub name: String,
    pub width: u32,
    pub height: u32,
}

fn cache() -> &'static Mutex<Vec<DisplayDetails>> {
    static CACHE: OnceLock<Mutex<Vec<DisplayDetails>>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(Vec::new()))
}

/// Pantallas activas con resolución y nombre legible.
pub(crate) fn active_display_details() -> Vec<DisplayDetails> {
    let entries = enumerate_from_drm_dir(Path::new(DRM_SYSFS_DIR));
    if let Ok(mut guard) = cache().lock() {
        *guard = entries.clone();
    }
    entries
}

/// Pantallas activas en orden determinista.
pub fn active_displays() -> Vec<u32> {
    active_display_details().into_iter().map(|e| e.id).collect()
}

/// UUID estable de una pantalla (vacío si no existe).
pub fn display_uuid(id: u32) -> String {
    if let Ok(guard) = cache().lock()
        && let Some(found) = guard.iter().find(|e| e.id == id)
    {
        return found.uuid.clone();
    }
    let entries = enumerate_from_drm_dir(Path::new(DRM_SYSFS_DIR));
    let uuid = entries.iter().find(|e| e.id == id).map(|e| e.uuid.clone()).unwrap_or_default();
    if let Ok(mut guard) = cache().lock() {
        *guard = entries;
    }
    uuid
}

fn enumerate_from_drm_dir(drm_dir: &Path) -> Vec<DisplayDetails> {
    let Ok(read_dir) = fs::read_dir(drm_dir) else {
        return Vec::new();
    };
    let mut connectors: Vec<(String, std::path::PathBuf)> = Vec::new();
    for entry in read_dir.flatten() {
        let name = entry.file_name();
        let Some(name) = name.to_str() else { continue };
        // Los conectores DRM tienen la forma `card<N>-<TIPO>-<M>` (p. ej. `card1-DP-1`).
        if !is_drm_connector(name) {
            continue;
        }
        let path = entry.path();
        if !is_connector_active(&path) {
            continue;
        }
        connectors.push((name.to_string(), path));
    }
    connectors.sort_by(|a, b| a.0.cmp(&b.0));

    let mut out: Vec<DisplayDetails> = Vec::with_capacity(connectors.len());
    for (name, path) in connectors {
        let mut id = stable_display_id(&name);
        while out.iter().any(|e| e.id == id) {
            id = id.wrapping_add(1).max(1);
        }
        let edid = fs::read(path.join("edid")).ok().filter(|bytes| bytes.len() >= 128);
        let uuid = match edid.as_deref() {
            Some(bytes) => format_uuid_from_bytes(b"streamo-edid:", bytes),
            None => format_uuid_from_bytes(b"streamo-drm:", name.as_bytes()),
        };
        let short_port = name.split_once('-').map_or(name.as_str(), |(_, rest)| rest);
        let display_name = edid
            .as_deref()
            .and_then(parse_edid_monitor_name)
            .unwrap_or_else(|| short_port.to_string());
        let (width, height) = read_preferred_mode(&path).unwrap_or((1920, 1080));
        out.push(DisplayDetails { id, uuid, name: display_name, width, height });
    }
    out
}

/// Lee la resolución preferida (primera línea de `modes`, p. ej. `2560x1440`).
fn read_preferred_mode(path: &Path) -> Option<(u32, u32)> {
    let modes = fs::read_to_string(path.join("modes")).ok()?;
    for line in modes.lines() {
        let trimmed = line.trim();
        let Some((w, h)) = trimmed.split_once('x') else { continue };
        let h_digits: String = h.chars().take_while(|c| c.is_ascii_digit()).collect();
        if let (Ok(w), Ok(h)) = (w.parse::<u32>(), h_digits.parse::<u32>())
            && w > 0
            && h > 0
        {
            return Some((w, h));
        }
    }
    None
}

/// Extrae el nombre del monitor del bloque descriptor EDID 0xFC (si existe).
fn parse_edid_monitor_name(edid: &[u8]) -> Option<String> {
    if edid.len() < 128 {
        return None;
    }
    for offset in [54usize, 72, 90, 108] {
        let desc = &edid[offset..offset + 18];
        if desc[0] == 0 && desc[1] == 0 && desc[2] == 0 && desc[3] == 0xFC {
            let raw = &desc[5..18];
            let end = raw.iter().position(|&b| b == b'\n' || b == 0).unwrap_or(raw.len());
            let name = String::from_utf8_lossy(&raw[..end]).trim().to_string();
            if !name.is_empty() {
                return Some(name);
            }
        }
    }
    None
}

fn is_drm_connector(name: &str) -> bool {
    let Some(rest) = name.strip_prefix("card") else {
        return false;
    };
    let Some((digits, connector)) = rest.split_once('-') else {
        return false;
    };
    !digits.is_empty() && digits.bytes().all(|b| b.is_ascii_digit()) && !connector.is_empty()
}

fn is_connector_active(path: &Path) -> bool {
    let Ok(status) = fs::read_to_string(path.join("status")) else {
        return false;
    };
    if status.trim() != "connected" {
        return false;
    }
    if let Ok(enabled) = fs::read_to_string(path.join("enabled"))
        && enabled.trim() == "disabled"
    {
        return false;
    }
    true
}

fn stable_display_id(connector: &str) -> u32 {
    let mut hash: u32 = 0x811C_9DC5;
    for b in connector.as_bytes() {
        hash ^= u32::from(*b);
        hash = hash.wrapping_mul(0x0100_0193);
    }
    if hash == 0 { 1 } else { hash }
}

fn format_uuid_from_bytes(domain: &[u8], payload: &[u8]) -> String {
    // FNV-1a de 128 bits con formato UUID v4/determinista en mayúsculas (como CoreGraphics).
    let mut hash: u128 = 0x6C62_272E_07BB_0142_62B8_2175_6295_C58D;
    const PRIME: u128 = 0x0000_0000_0100_0000_0000_0000_0000_013B;
    for &b in domain.iter().chain(payload.iter()) {
        hash ^= u128::from(b);
        hash = hash.wrapping_mul(PRIME);
    }
    let mut bytes = hash.to_be_bytes();
    // Marca versión 5 (basado en nombre) y variante RFC 4122.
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

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn temp_drm_dir(label: &str) -> std::path::PathBuf {
        let nanos = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos();
        let dir = std::env::temp_dir().join(format!("streamo-drm-test-{label}-{}-{nanos}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn filters_connected_and_enabled_drm_connectors() {
        let dir = temp_drm_dir("filter");
        // Tarjeta base (no es conector)
        fs::create_dir_all(dir.join("card0")).unwrap();
        // Conector conectado y habilitado con EDID
        let dp1 = dir.join("card0-DP-1");
        fs::create_dir_all(&dp1).unwrap();
        fs::write(dp1.join("status"), "connected\n").unwrap();
        fs::write(dp1.join("enabled"), "enabled\n").unwrap();
        fs::write(dp1.join("edid"), [0x5Au8; 128]).unwrap();
        // Conector desconectado
        let hdmi = dir.join("card0-HDMI-A-1");
        fs::create_dir_all(&hdmi).unwrap();
        fs::write(hdmi.join("status"), "disconnected\n").unwrap();
        // Conector conectado pero deshabilitado (tapa cerrada)
        let edp = dir.join("card0-eDP-1");
        fs::create_dir_all(&edp).unwrap();
        fs::write(edp.join("status"), "connected\n").unwrap();
        fs::write(edp.join("enabled"), "disabled\n").unwrap();
        // Conector conectado sin fichero `enabled` ni EDID
        let vga = dir.join("card1-VGA-1");
        fs::create_dir_all(&vga).unwrap();
        fs::write(vga.join("status"), "connected\n").unwrap();

        let entries = enumerate_from_drm_dir(&dir);
        assert_eq!(entries.len(), 2);
        assert_eq!(entries[0].id, stable_display_id("card0-DP-1"));
        assert_eq!(entries[1].id, stable_display_id("card1-VGA-1"));
        assert_eq!(entries[0].uuid.len(), 36);
        assert_eq!(entries[1].uuid.len(), 36);
        assert_ne!(entries[0].uuid, entries[1].uuid);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn same_edid_produces_same_uuid_across_different_ports() {
        let edid = [0xA5u8; 128];
        let dir_a = temp_drm_dir("edid-a");
        let port_a = dir_a.join("card0-DP-1");
        fs::create_dir_all(&port_a).unwrap();
        fs::write(port_a.join("status"), "connected\n").unwrap();
        fs::write(port_a.join("edid"), edid).unwrap();

        let dir_b = temp_drm_dir("edid-b");
        let port_b = dir_b.join("card0-DP-2");
        fs::create_dir_all(&port_b).unwrap();
        fs::write(port_b.join("status"), "connected\n").unwrap();
        fs::write(port_b.join("edid"), edid).unwrap();

        let a = enumerate_from_drm_dir(&dir_a);
        let b = enumerate_from_drm_dir(&dir_b);
        assert_eq!(a.len(), 1);
        assert_eq!(b.len(), 1);
        assert_ne!(a[0].id, b[0].id);
        assert_eq!(a[0].uuid, b[0].uuid);

        let _ = fs::remove_dir_all(&dir_a);
        let _ = fs::remove_dir_all(&dir_b);
    }

    #[test]
    fn missing_drm_dir_returns_empty() {
        let missing = Path::new("/nonexistent/streamo/drm");
        assert!(enumerate_from_drm_dir(missing).is_empty());
    }
}
