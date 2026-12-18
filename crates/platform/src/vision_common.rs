//! Tipos comunes OS-agnósticos para la segmentación de personas (`platform::vision`).

use std::fmt;

/// Error devuelto al inicializar o ejecutar la segmentación de personas.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct VisionError(String);

impl VisionError {
    pub fn new(message: impl Into<String>) -> Self {
        Self(message.into())
    }

    pub fn message(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for VisionError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for VisionError {}
