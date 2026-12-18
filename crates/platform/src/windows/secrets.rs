//! Almacén de secretos en Windows mediante Credential Manager (`CredReadW`/`CredWriteW`).

use std::ffi::c_void;

use windows::Win32::Foundation::ERROR_NOT_FOUND;
use windows::Win32::Security::Credentials::{
    CRED_PERSIST_LOCAL_MACHINE, CRED_TYPE_GENERIC, CREDENTIALW, CredDeleteW, CredFree, CredReadW, CredWriteW,
};
use windows::core::{PCWSTR, PWSTR};

pub use crate::secrets_common::SecretError;
use crate::secrets_common::check_enabled;

fn encode_wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

fn target_name(service: &str, account: &str) -> Vec<u16> {
    encode_wide(&format!("{service}/{account}"))
}

/// Lee un secreto de Windows Credential Manager. Devuelve `Ok(None)` si no existe.
pub fn get(service: &str, account: &str) -> Result<Option<String>, SecretError> {
    check_enabled()?;
    let target = target_name(service, account);
    let mut cred_ptr: *mut CREDENTIALW = std::ptr::null_mut();
    // SAFETY: `target` es UTF-16 terminado en NUL y `cred_ptr` es un puntero válido en pila.
    let res = unsafe { CredReadW(PCWSTR(target.as_ptr()), CRED_TYPE_GENERIC, Some(0), &mut cred_ptr) };
    if let Err(err) = res {
        if err.code() == ERROR_NOT_FOUND.to_hresult() {
            return Ok(None);
        }
        return Err(SecretError::Backend(format!("CredReadW falló: {err}")));
    }
    if cred_ptr.is_null() {
        return Ok(None);
    }

    // SAFETY: `CredReadW` devolvió Ok con un puntero válido a `CREDENTIALW` propiedad nuestra
    // hasta liberarlo con `CredFree`.
    let bytes = unsafe {
        let cred = &*cred_ptr;
        let len = cred.CredentialBlobSize as usize;
        let data = if len > 0 && !cred.CredentialBlob.is_null() {
            std::slice::from_raw_parts(cred.CredentialBlob, len).to_vec()
        } else {
            Vec::new()
        };
        CredFree(cred_ptr as *const c_void);
        data
    };

    let secret = String::from_utf8(bytes)
        .map_err(|e| SecretError::Backend(format!("secreto UTF-8 inválido: {e}")))?;
    Ok(Some(secret))
}

/// Guarda o actualiza un secreto en Windows Credential Manager. Si está vacío, lo borra.
pub fn set(service: &str, account: &str, secret: &str) -> Result<(), SecretError> {
    check_enabled()?;
    if secret.is_empty() {
        return delete(service, account);
    }
    let mut target = target_name(service, account);
    let mut user = encode_wide(account);
    let mut blob = secret.as_bytes().to_vec();
    let blob_len = u32::try_from(blob.len())
        .map_err(|_| SecretError::Backend("secreto demasiado largo para Credential Manager".into()))?;

    let cred = CREDENTIALW {
        Type: CRED_TYPE_GENERIC,
        TargetName: PWSTR(target.as_mut_ptr()),
        UserName: PWSTR(user.as_mut_ptr()),
        CredentialBlobSize: blob_len,
        CredentialBlob: blob.as_mut_ptr(),
        Persist: CRED_PERSIST_LOCAL_MACHINE,
        ..Default::default()
    };

    // SAFETY: todos los buffers (`target`, `user`, `blob`) viven durante toda la llamada a `CredWriteW`.
    unsafe { CredWriteW(&cred, 0) }
        .map_err(|err| SecretError::Backend(format!("CredWriteW falló: {err}")))
}

/// Borra un secreto de Windows Credential Manager. Es idempotente si no existe.
pub fn delete(service: &str, account: &str) -> Result<(), SecretError> {
    check_enabled()?;
    let target = target_name(service, account);
    // SAFETY: `target` es UTF-16 terminado en NUL durante la llamada.
    match unsafe { CredDeleteW(PCWSTR(target.as_ptr()), CRED_TYPE_GENERIC, Some(0)) } {
        Ok(()) => Ok(()),
        Err(err) if err.code() == ERROR_NOT_FOUND.to_hresult() => Ok(()),
        Err(err) => Err(SecretError::Backend(format!("CredDeleteW falló: {err}"))),
    }
}
