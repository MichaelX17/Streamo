//! Operaciones con archivos en Windows.

use std::io;
use std::os::windows::ffi::OsStrExt;
use std::path::Path;

#[link(name = "kernel32")]
unsafe extern "system" {
    fn GetDiskFreeSpaceExW(
        directory_name: *const u16,
        free_bytes_available_to_caller: *mut u64,
        total_number_of_bytes: *mut u64,
        total_number_of_free_bytes: *mut u64,
    ) -> i32;
}

fn wide_null(path: &Path) -> Vec<u16> {
    path.as_os_str().encode_wide().chain(std::iter::once(0)).collect()
}

/// Intercambia `a` y `b` usando una ruta temporal hermana en el mismo volumen.
pub fn swap(a: &Path, b: &Path) -> io::Result<()> {
    if !a.exists() || !b.exists() {
        return Err(io::Error::new(io::ErrorKind::NotFound, "una de las rutas no existe"));
    }
    let parent = a.parent().unwrap_or_else(|| Path::new("."));
    let tmp = parent.join(format!(".streamo-swap-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&tmp);
    let _ = std::fs::remove_file(&tmp);

    std::fs::rename(a, &tmp)?;
    if let Err(err) = std::fs::rename(b, a) {
        let _ = std::fs::rename(&tmp, a);
        return Err(err);
    }
    if let Err(err) = std::fs::rename(&tmp, b) {
        let _ = std::fs::rename(a, b);
        let _ = std::fs::rename(&tmp, a);
        return Err(err);
    }
    Ok(())
}

/// Comprueba si `path` existe y no está marcado como de sólo lectura.
pub fn is_writable(path: &Path) -> bool {
    std::fs::metadata(path).is_ok_and(|m| !m.permissions().readonly())
}

/// Bytes disponibles para el usuario actual en el volumen que contiene `path`.
pub fn available_disk_bytes(path: &Path) -> io::Result<u64> {
    let wide = wide_null(path);
    let mut avail = 0u64;
    let mut total = 0u64;
    let mut free = 0u64;
    // SAFETY: `wide` es una cadena UTF-16 terminada en nulo válida durante la llamada,
    // y los tres punteros de salida apuntan a variables locales escribibles.
    let ok = unsafe { GetDiskFreeSpaceExW(wide.as_ptr(), &mut avail, &mut total, &mut free) };
    if ok != 0 {
        Ok(avail)
    } else {
        Err(io::Error::last_os_error())
    }
}
