//! Almacén de secretos en macOS mediante `Security.framework` (Keychain).

use std::ffi::c_void;
use std::ptr::NonNull;

use objc2_core_foundation::{CFData, CFDictionary, CFRetained, CFString, CFType};

use crate::macos::cf;
pub use crate::secrets_common::SecretError;
use crate::secrets_common::check_enabled;

const ERR_SEC_SUCCESS: i32 = 0;
const ERR_SEC_USER_CANCELED: i32 = -128;
const ERR_SEC_AUTH_FAILED: i32 = -25293;
const ERR_SEC_DUPLICATE_ITEM: i32 = -25299;
const ERR_SEC_ITEM_NOT_FOUND: i32 = -25300;
const ERR_SEC_INTERACTION_NOT_ALLOWED: i32 = -25308;

#[link(name = "Security", kind = "framework")]
unsafe extern "C" {
    static kSecClass: &'static CFString;
    static kSecClassGenericPassword: &'static CFString;
    static kSecAttrService: &'static CFString;
    static kSecAttrAccount: &'static CFString;
    static kSecValueData: &'static CFString;
    static kSecReturnData: &'static CFString;
    static kSecMatchLimit: &'static CFString;
    static kSecMatchLimitOne: &'static CFString;

    fn SecItemAdd(attributes: *const CFDictionary, result: *mut *const c_void) -> i32;
    fn SecItemCopyMatching(query: *const CFDictionary, result: *mut *const c_void) -> i32;
    fn SecItemUpdate(query: *const CFDictionary, attributes_to_update: *const CFDictionary) -> i32;
    fn SecItemDelete(query: *const CFDictionary) -> i32;
}

fn sec_error(op: &str, status: i32) -> SecretError {
    match status {
        ERR_SEC_INTERACTION_NOT_ALLOWED | ERR_SEC_USER_CANCELED | ERR_SEC_AUTH_FAILED => {
            SecretError::Unavailable(format!("{op} devolvió OSStatus {status}"))
        }
        _ => SecretError::Backend(format!("{op} devolvió OSStatus {status}")),
    }
}

fn base_query(service: &str, account: &str) -> cf::Dict {
    let d = cf::dict();
    // SAFETY: constantes inmutables exportadas por Security.framework, válidas durante todo el proceso.
    unsafe {
        d.set(kSecClass, kSecClassGenericPassword);
        d.set(kSecAttrService, &CFString::from_str(service));
        d.set(kSecAttrAccount, &CFString::from_str(account));
    }
    d
}

/// Lee un secreto del llavero de macOS. Devuelve `Ok(None)` si no existe.
pub fn get(service: &str, account: &str) -> Result<Option<String>, SecretError> {
    check_enabled()?;
    let q = base_query(service, account);
    // SAFETY: constantes inmutables exportadas por Security.framework.
    unsafe {
        cf::set_bool(&q, kSecReturnData, true);
        q.set(kSecMatchLimit, kSecMatchLimitOne);
    }

    let mut out: *const c_void = std::ptr::null();
    // SAFETY: `q` es un CFDictionary válido y `out` apunta a un slot inicializado en pila.
    let status = unsafe { SecItemCopyMatching(cf::as_cfdict(&q), &mut out) };
    if status == ERR_SEC_ITEM_NOT_FOUND {
        return Ok(None);
    }
    if status != ERR_SEC_SUCCESS {
        return Err(sec_error("SecItemCopyMatching", status));
    }
    let Some(ptr) = NonNull::new(out as *mut CFType) else {
        return Ok(None);
    };
    // SAFETY: con `kSecReturnData = true` y `ERR_SEC_SUCCESS`, SecItemCopyMatching transfiere
    // una referencia retenida (+1) a un CFData/CFType que debemos liberar al soltar `CFRetained`.
    let obj = unsafe { CFRetained::from_raw(ptr) };
    let data = obj
        .downcast::<CFData>()
        .map_err(|_| SecretError::Backend("el llavero no devolvió CFData".into()))?;
    let secret = String::from_utf8(data.to_vec())
        .map_err(|e| SecretError::Backend(format!("secreto UTF-8 inválido: {e}")))?;
    Ok(Some(secret))
}

/// Guarda o actualiza un secreto en el llavero de macOS. Si está vacío, lo borra.
pub fn set(service: &str, account: &str, secret: &str) -> Result<(), SecretError> {
    check_enabled()?;
    if secret.is_empty() {
        return delete(service, account);
    }
    let attrs = base_query(service, account);
    let data = CFData::from_bytes(secret.as_bytes());
    // SAFETY: `kSecValueData` es una constante inmutable de Security.framework.
    unsafe {
        attrs.set(kSecValueData, &data);
    }
    // SAFETY: `attrs` es un CFDictionary válido; `result` es nulo porque no pedimos salida.
    let status = unsafe { SecItemAdd(cf::as_cfdict(&attrs), std::ptr::null_mut()) };
    if status == ERR_SEC_SUCCESS {
        return Ok(());
    }
    if status == ERR_SEC_DUPLICATE_ITEM {
        let query = base_query(service, account);
        let update = cf::dict();
        // SAFETY: `kSecValueData` es una constante inmutable de Security.framework.
        unsafe {
            update.set(kSecValueData, &data);
        }
        // SAFETY: ambos diccionarios son válidos durante toda la llamada.
        let upd_status = unsafe { SecItemUpdate(cf::as_cfdict(&query), cf::as_cfdict(&update)) };
        if upd_status == ERR_SEC_SUCCESS {
            return Ok(());
        }
        return Err(sec_error("SecItemUpdate", upd_status));
    }
    Err(sec_error("SecItemAdd", status))
}

/// Borra un secreto del llavero de macOS. Es idempotente si no existe.
pub fn delete(service: &str, account: &str) -> Result<(), SecretError> {
    check_enabled()?;
    let query = base_query(service, account);
    // SAFETY: `query` es un CFDictionary válido durante la llamada.
    let status = unsafe { SecItemDelete(cf::as_cfdict(&query)) };
    if status == ERR_SEC_SUCCESS || status == ERR_SEC_ITEM_NOT_FOUND {
        Ok(())
    } else {
        Err(sec_error("SecItemDelete", status))
    }
}
