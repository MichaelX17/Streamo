//! Idiomas preferidos del sistema en macOS (`NSLocale::preferredLanguages`).

/// Devuelve los códigos de idioma preferidos por el usuario en orden de prioridad.
pub fn system_preferred_languages() -> Vec<String> {
    objc2::rc::autoreleasepool(|_| {
        let languages = objc2_foundation::NSLocale::preferredLanguages();
        languages.iter().map(|l| l.to_string()).collect()
    })
}
