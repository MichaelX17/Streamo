//! Almacén de secretos en Linux mediante `libsecret-1.so.0` (Secret Service D-Bus),
//! cargado dinámicamente con `dlopen` para no requerir cabeceras de compilación ni
//! fallar en entornos headless sin daemon de llavero.

use std::ffi::{CStr, CString, c_char, c_int, c_void};
use std::sync::OnceLock;

pub use crate::secrets_common::SecretError;
use crate::secrets_common::check_enabled;

const SECRET_SCHEMA_NONE: c_int = 0;
const SECRET_SCHEMA_ATTRIBUTE_STRING: c_int = 0;

#[repr(C)]
struct GError {
    domain: u32,
    code: c_int,
    message: *mut c_char,
}

type SecretSchemaNewFn = unsafe extern "C" fn(*const c_char, c_int, ...) -> *mut c_void;
type SecretPasswordStoreSyncFn = unsafe extern "C" fn(
    *const c_void,
    *const c_char,
    *const c_char,
    *const c_char,
    *mut c_void,
    *mut *mut GError,
    ...
) -> c_int;
type SecretPasswordLookupSyncFn = unsafe extern "C" fn(
    *const c_void,
    *mut c_void,
    *mut *mut GError,
    ...
) -> *mut c_char;
type SecretPasswordClearSyncFn = unsafe extern "C" fn(
    *const c_void,
    *mut c_void,
    *mut *mut GError,
    ...
) -> c_int;
type SecretPasswordFreeFn = unsafe extern "C" fn(*mut c_char);
type GErrorFreeFn = unsafe extern "C" fn(*mut GError);

struct LibSecret {
    schema: *mut c_void,
    store_sync: SecretPasswordStoreSyncFn,
    lookup_sync: SecretPasswordLookupSyncFn,
    clear_sync: SecretPasswordClearSyncFn,
    password_free: SecretPasswordFreeFn,
    error_free: GErrorFreeFn,
}

// SAFETY: `LibSecret` sólo almacena punteros a funciones cargadas de `libsecret-1.so.0`
// y un `SecretSchema` inmutable creado una sola vez para toda la vida del proceso.
unsafe impl Send for LibSecret {}
// SAFETY: las funciones `secret_password_*_sync` de libsecret son thread-safe con un esquema inmutable.
unsafe impl Sync for LibSecret {}

static LIBSECRET: OnceLock<Result<LibSecret, String>> = OnceLock::new();

fn load_libsecret() -> Result<&'static LibSecret, SecretError> {
    let res = LIBSECRET.get_or_init(|| {
        // Sin bus de sesión D-Bus no existe Secret Service; evitamos que libsecret
        // intente arrancar un bus o bloquee en entornos headless/CI.
        if std::env::var_os("DBUS_SESSION_BUS_ADDRESS").is_none() {
            return Err("sin sesión D-Bus (DBUS_SESSION_BUS_ADDRESS no definida)".into());
        }

        let lib_name = c"libsecret-1.so.0";
        // SAFETY: `lib_name` es una cadena C estática terminada en NUL.
        let handle = unsafe { libc::dlopen(lib_name.as_ptr(), libc::RTLD_NOW | libc::RTLD_LOCAL) };
        if handle.is_null() {
            return Err("libsecret-1.so.0 no disponible en el sistema".into());
        }

        unsafe fn load_sym<T>(handle: *mut c_void, name: &CStr) -> Result<T, String> {
            // SAFETY: `handle` proviene de `dlopen` válido y `name` es una cadena C terminada en NUL.
            let ptr = unsafe { libc::dlsym(handle, name.as_ptr()) };
            if ptr.is_null() {
                return Err(format!("símbolo {} ausente en libsecret-1.so.0", name.to_string_lossy()));
            }
            // SAFETY: el llamador garantiza que `T` coincide con la firma C del símbolo.
            Ok(unsafe { std::mem::transmute_copy(&ptr) })
        }

        // SAFETY: cada símbolo coincide con la ABI pública de `libsecret-1` y `libglib-2.0`.
        let (schema_new, store_sync, lookup_sync, clear_sync, password_free, error_free) = unsafe {
            (
                load_sym::<SecretSchemaNewFn>(handle, c"secret_schema_new")?,
                load_sym::<SecretPasswordStoreSyncFn>(handle, c"secret_password_store_sync")?,
                load_sym::<SecretPasswordLookupSyncFn>(handle, c"secret_password_lookup_sync")?,
                load_sym::<SecretPasswordClearSyncFn>(handle, c"secret_password_clear_sync")?,
                load_sym::<SecretPasswordFreeFn>(handle, c"secret_password_free")?,
                load_sym::<GErrorFreeFn>(handle, c"g_error_free")?,
            )
        };

        // SAFETY: argumentos variádicos terminados en NULL según la firma de `secret_schema_new`.
        let schema = unsafe {
            schema_new(
                c"dev.midu.streamo.Secret".as_ptr(),
                SECRET_SCHEMA_NONE,
                c"service".as_ptr(),
                SECRET_SCHEMA_ATTRIBUTE_STRING,
                c"account".as_ptr(),
                SECRET_SCHEMA_ATTRIBUTE_STRING,
                std::ptr::null::<c_char>(),
            )
        };
        if schema.is_null() {
            return Err("secret_schema_new devolvió NULL".into());
        }

        Ok(LibSecret {
            schema,
            store_sync,
            lookup_sync,
            clear_sync,
            password_free,
            error_free,
        })
    });

    res.as_ref().map_err(|msg| SecretError::Unavailable(msg.clone()))
}

fn take_gerror(lib: &LibSecret, err: *mut GError) -> SecretError {
    if err.is_null() {
        return SecretError::Backend("error desconocido en libsecret".into());
    }
    // SAFETY: `err` es un `GError*` válido asignado por libsecret; lo leemos y liberamos con `g_error_free`.
    let msg = unsafe {
        let msg_ptr = (*err).message;
        let text = if msg_ptr.is_null() {
            format!("código GError {}", (*err).code)
        } else {
            CStr::from_ptr(msg_ptr).to_string_lossy().into_owned()
        };
        (lib.error_free)(err);
        text
    };
    let lower = msg.to_ascii_lowercase();
    if lower.contains("org.freedesktop.secrets")
        || lower.contains("serviceunknown")
        || lower.contains("not provided by any .service")
        || lower.contains("cannot autolaunch")
        || lower.contains("locked")
        || lower.contains("dismissed")
    {
        SecretError::Unavailable(msg)
    } else {
        SecretError::Backend(msg)
    }
}

fn cstring(s: &str, field: &str) -> Result<CString, SecretError> {
    CString::new(s).map_err(|_| SecretError::Backend(format!("{field} contiene byte NUL")))
}

/// Lee un secreto del Secret Service de Linux. Devuelve `Ok(None)` si no existe.
pub fn get(service: &str, account: &str) -> Result<Option<String>, SecretError> {
    check_enabled()?;
    let lib = load_libsecret()?;
    let c_service = cstring(service, "service")?;
    let c_account = cstring(account, "account")?;
    let mut err: *mut GError = std::ptr::null_mut();

    // SAFETY: punteros C válidos terminados en NUL; lista variádica terminada en NULL.
    let pw_ptr = unsafe {
        (lib.lookup_sync)(
            lib.schema,
            std::ptr::null_mut(),
            &mut err,
            c"service".as_ptr(),
            c_service.as_ptr(),
            c"account".as_ptr(),
            c_account.as_ptr(),
            std::ptr::null::<c_char>(),
        )
    };
    if !err.is_null() {
        return Err(take_gerror(lib, err));
    }
    if pw_ptr.is_null() {
        return Ok(None);
    }
    // SAFETY: `pw_ptr` es una cadena C asignada por `secret_password_lookup_sync`;
    // se copia y se libera de inmediato con `secret_password_free`.
    let secret = unsafe {
        let s = CStr::from_ptr(pw_ptr).to_string_lossy().into_owned();
        (lib.password_free)(pw_ptr);
        s
    };
    Ok(Some(secret))
}

/// Guarda o actualiza un secreto en el Secret Service de Linux. Si está vacío, lo borra.
pub fn set(service: &str, account: &str, secret: &str) -> Result<(), SecretError> {
    check_enabled()?;
    if secret.is_empty() {
        return delete(service, account);
    }
    let lib = load_libsecret()?;
    let c_service = cstring(service, "service")?;
    let c_account = cstring(account, "account")?;
    let c_label = cstring(&format!("Streamo ({account})"), "label")?;
    let c_secret = cstring(secret, "secret")?;
    let mut err: *mut GError = std::ptr::null_mut();

    // SAFETY: todas las cadenas C son válidas y la lista variádica termina en NULL.
    let ok = unsafe {
        (lib.store_sync)(
            lib.schema,
            c"default".as_ptr(),
            c_label.as_ptr(),
            c_secret.as_ptr(),
            std::ptr::null_mut(),
            &mut err,
            c"service".as_ptr(),
            c_service.as_ptr(),
            c"account".as_ptr(),
            c_account.as_ptr(),
            std::ptr::null::<c_char>(),
        )
    };
    if !err.is_null() {
        return Err(take_gerror(lib, err));
    }
    if ok == 0 {
        return Err(SecretError::Backend("secret_password_store_sync devolvió FALSE".into()));
    }
    Ok(())
}

/// Borra un secreto del Secret Service de Linux. Es idempotente si no existe.
pub fn delete(service: &str, account: &str) -> Result<(), SecretError> {
    check_enabled()?;
    let lib = load_libsecret()?;
    let c_service = cstring(service, "service")?;
    let c_account = cstring(account, "account")?;
    let mut err: *mut GError = std::ptr::null_mut();

    // SAFETY: cadenas C válidas y lista variádica terminada en NULL.
    let _cleared = unsafe {
        (lib.clear_sync)(
            lib.schema,
            std::ptr::null_mut(),
            &mut err,
            c"service".as_ptr(),
            c_service.as_ptr(),
            c"account".as_ptr(),
            c_account.as_ptr(),
            std::ptr::null::<c_char>(),
        )
    };
    if !err.is_null() {
        return Err(take_gerror(lib, err));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn no_keychain_env_or_headless_returns_unavailable_cleanly() {
        // Si hay D-Bus + Secret Service vivo en la máquina de desarrollo, no tocamos
        // el llavero real del usuario; sólo verificamos que la API responde sin pánico
        // al consultar una clave inexistente en un servicio de prueba.
        let res = get("dev.midu.streamo.unit-test-nonexistent", "probe");
        match res {
            Ok(None) | Err(SecretError::Unavailable(_)) => {}
            other => panic!("respuesta inesperada al consultar secreto de prueba: {other:?}"),
        }
    }

    /// Ida y vuelta contra un Secret Service real (GNOME Keyring, KWallet/ksecretd).
    /// Usa un servicio desechable y un valor ficticio, y lo borra al terminar.
    /// `cargo test -p platform -- --ignored secret_service_live_roundtrip`
    #[test]
    #[ignore = "requiere sesión de escritorio con Secret Service desbloqueado"]
    fn secret_service_live_roundtrip() {
        let service = format!("dev.midu.streamo.live-test-{}", std::process::id());
        let account = "roundtrip";
        match get(&service, account) {
            Err(SecretError::Unavailable(msg)) => {
                eprintln!("Secret Service no disponible: {msg}");
                return;
            }
            other => assert_eq!(other.unwrap(), None),
        }
        set(&service, account, "dummy-value-1").unwrap();
        assert_eq!(get(&service, account).unwrap().as_deref(), Some("dummy-value-1"));
        set(&service, account, "dummy-value-2").unwrap();
        assert_eq!(get(&service, account).unwrap().as_deref(), Some("dummy-value-2"));
        delete(&service, account).unwrap();
        assert_eq!(get(&service, account).unwrap(), None);
        delete(&service, account).unwrap(); // idempotente
    }
}
