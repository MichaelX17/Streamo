//! Idiomas preferidos del sistema en Linux (`LANGUAGE`, `LC_ALL`, `LC_MESSAGES`, `LANG`).

/// Devuelve los códigos de idioma preferidos por el usuario en orden de prioridad.
pub fn system_preferred_languages() -> Vec<String> {
    let mut out = Vec::new();
    if let Ok(language) = std::env::var("LANGUAGE") {
        for entry in language.split(':') {
            push_locale(&mut out, entry);
        }
    }
    for var in ["LC_ALL", "LC_MESSAGES", "LANG"] {
        if let Ok(val) = std::env::var(var) {
            push_locale(&mut out, &val);
        }
    }
    out
}

fn push_locale(out: &mut Vec<String>, raw: &str) {
    let cleaned = raw.trim().split(['.', '@']).next().unwrap_or_default();
    if cleaned.is_empty() || cleaned.eq_ignore_ascii_case("C") || cleaned.eq_ignore_ascii_case("POSIX") {
        return;
    }
    let normalized = cleaned.replace('_', "-");
    if !out.iter().any(|existing| existing.eq_ignore_ascii_case(&normalized)) {
        out.push(normalized);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalizes_posix_locales() {
        let mut out = Vec::new();
        push_locale(&mut out, "C.UTF-8");
        push_locale(&mut out, "POSIX");
        push_locale(&mut out, "es_ES.UTF-8");
        push_locale(&mut out, "en_US@euro");
        push_locale(&mut out, "es-ES");
        assert_eq!(out, vec!["es-ES", "en-US"]);
    }
}
