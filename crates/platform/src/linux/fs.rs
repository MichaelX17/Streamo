//! Operaciones con archivos en Linux.

use std::ffi::CString;
use std::io;
use std::os::unix::ffi::OsStrExt;
use std::path::Path;

fn c_path(path: &Path) -> io::Result<CString> {
    CString::new(path.as_os_str().as_bytes())
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "la ruta contiene un byte nulo"))
}

/// Intercambia de forma atómica `a` y `b` en el mismo sistema de archivos
/// mediante `renameat2(..., RENAME_EXCHANGE)`.
pub fn swap(a: &Path, b: &Path) -> io::Result<()> {
    let (a, b) = (c_path(a)?, c_path(b)?);
    // SAFETY: `a` y `b` son cadenas C terminadas en nulo válidas durante la llamada;
    // `SYS_renameat2` acepta `(dirfd, oldpath, dirfd, newpath, flags)`.
    let rc = unsafe {
        libc::syscall(
            libc::SYS_renameat2,
            libc::AT_FDCWD,
            a.as_ptr(),
            libc::AT_FDCWD,
            b.as_ptr(),
            libc::RENAME_EXCHANGE,
        )
    };
    if rc == 0 {
        Ok(())
    } else {
        Err(io::Error::last_os_error())
    }
}

/// Comprueba si el usuario puede escribir en `path`.
pub fn is_writable(path: &Path) -> bool {
    let Ok(path) = c_path(path) else { return false };
    // SAFETY: `path` es una cadena C terminada en nulo que vive hasta que
    // vuelve la llamada; `access` sólo la lee.
    unsafe { libc::access(path.as_ptr(), libc::W_OK) == 0 }
}

/// Bytes disponibles para usuarios sin privilegios en el volumen que contiene `path`.
pub fn available_disk_bytes(path: &Path) -> io::Result<u64> {
    let path = c_path(path)?;
    let mut stats = std::mem::MaybeUninit::<libc::statvfs>::zeroed();
    // SAFETY: `path` es una cadena C válida y `stats` apunta a un `libc::statvfs` escribible.
    if unsafe { libc::statvfs(path.as_ptr(), stats.as_mut_ptr()) } != 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: `statvfs` devolvió 0 y rellenó la estructura de enteros.
    let stats = unsafe { stats.assume_init() };
    #[allow(clippy::unnecessary_cast)]
    Ok((stats.f_bavail as u64).saturating_mul(stats.f_frsize as u64))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn swaps_folders_and_checks_disk_space() {
        let dir = std::env::temp_dir().join(format!("streamo-linux-fs-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let (a, b) = (dir.join("a"), dir.join("b"));
        std::fs::create_dir_all(&a).unwrap();
        std::fs::create_dir_all(&b).unwrap();
        std::fs::write(a.join("version"), "1").unwrap();
        std::fs::write(b.join("version"), "2").unwrap();

        swap(&a, &b).unwrap();
        assert_eq!(std::fs::read_to_string(a.join("version")).unwrap(), "2");
        assert_eq!(std::fs::read_to_string(b.join("version")).unwrap(), "1");
        assert!(swap(&a, &dir.join("missing")).is_err());

        assert!(is_writable(&dir));
        assert!(available_disk_bytes(&dir).unwrap() > 0);

        std::fs::remove_dir_all(&dir).unwrap();
    }
}
