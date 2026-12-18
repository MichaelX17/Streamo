//! Idiomas preferidos del sistema en Windows (`GetUserDefaultLocaleName`).

const LOCALE_NAME_MAX_LENGTH: i32 = 85;

#[link(name = "kernel32")]
unsafe extern "system" {
    fn GetUserDefaultLocaleName(locale_name: *mut u16, cch_locale_name: i32) -> i32;
}

/// Devuelve los códigos de idioma preferidos por el usuario en orden de prioridad.
pub fn system_preferred_languages() -> Vec<String> {
    let mut buf = [0u16; LOCALE_NAME_MAX_LENGTH as usize];
    // SAFETY: `buf` tiene longitud `LOCALE_NAME_MAX_LENGTH` y es escribible.
    let len = unsafe { GetUserDefaultLocaleName(buf.as_mut_ptr(), LOCALE_NAME_MAX_LENGTH) };
    if len > 1 {
        let slice = &buf[..(len as usize - 1)];
        let tag = String::from_utf16_lossy(slice);
        if !tag.is_empty() {
            return vec![tag];
        }
    }
    if let Ok(lang) = std::env::var("LANG") {
        let cleaned = lang.trim().split(['.', '@']).next().unwrap_or_default().replace('_', "-");
        if !cleaned.is_empty() {
            return vec![cleaned];
        }
    }
    Vec::new()
}
