//! Tipos y utilidades comunes para el almacén de secretos del sistema operativo.

use std::fmt;

/// Error al leer, escribir o borrar un secreto en el almacén nativo del sistema.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SecretError {
    /// El almacén de secretos no está disponible (p. ej. sesión headless sin
    /// Secret Service en Linux, llavero bloqueado o `STREAMO_NO_KEYCHAIN=1`).
    Unavailable(String),
    /// El backend devolvió un error al operar sobre el secreto.
    Backend(String),
}

impl fmt::Display for SecretError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Unavailable(msg) => write!(f, "almacén de secretos no disponible: {msg}"),
            Self::Backend(msg) => write!(f, "error en el almacén de secretos: {msg}"),
        }
    }
}

impl std::error::Error for SecretError {}

/// Comprueba si el almacén nativo se ha desactivado por entorno (`STREAMO_NO_KEYCHAIN=1`).
pub(crate) fn check_enabled() -> Result<(), SecretError> {
    if std::env::var_os("STREAMO_NO_KEYCHAIN").is_some_and(|v| !v.is_empty() && v != "0") {
        return Err(SecretError::Unavailable("desactivado por STREAMO_NO_KEYCHAIN".into()));
    }
    Ok(())
}
