//! Métricas de GPU, temperatura y ahorro de energía en Linux (`sysfs`).

pub use crate::ThermalState;

/// Uso de la GPU (%) leído de `/sys/class/drm/card*/device/gpu_busy_percent`
/// cuando el controlador (p. ej. `amdgpu` / `i915` / `xe`) lo expone.
pub fn gpu_utilization(_device_id: Option<u64>) -> Option<f32> {
    let entries = std::fs::read_dir("/sys/class/drm").ok()?;
    let mut highest: Option<f32> = None;
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(name) = name.to_str() else { continue };
        if !name.starts_with("card") || name.contains('-') {
            continue;
        }
        let path = entry.path().join("device/gpu_busy_percent");
        if let Ok(raw) = std::fs::read_to_string(path)
            && let Ok(val) = raw.trim().parse::<f32>()
        {
            let clamped = val.clamp(0.0, 100.0);
            highest = Some(highest.map_or(clamped, |h| h.max(clamped)));
        }
    }
    highest
}

/// Estado térmico aproximado a partir de `/sys/class/thermal/thermal_zone*/temp`.
pub fn thermal_state() -> ThermalState {
    let Ok(entries) = std::fs::read_dir("/sys/class/thermal") else {
        return ThermalState::Nominal;
    };
    let mut max_millic: i64 = 0;
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(name) = name.to_str() else { continue };
        if !name.starts_with("thermal_zone") {
            continue;
        }
        if let Ok(raw) = std::fs::read_to_string(entry.path().join("temp"))
            && let Ok(temp) = raw.trim().parse::<i64>()
            && (0..150_000).contains(&temp)
        {
            max_millic = max_millic.max(temp);
        }
    }
    thermal_from_millic(max_millic)
}

fn thermal_from_millic(millic: i64) -> ThermalState {
    if millic >= 95_000 {
        ThermalState::Critical
    } else if millic >= 85_000 {
        ThermalState::Serious
    } else if millic >= 75_000 {
        ThermalState::Fair
    } else {
        ThermalState::Nominal
    }
}

/// Comprueba si el perfil ACPI del sistema está en modo ahorro (`low-power` / `power-saver`).
pub fn low_power_mode() -> bool {
    std::fs::read_to_string("/sys/firmware/acpi/platform_profile")
        .ok()
        .is_some_and(|s| matches!(s.trim(), "low-power" | "power-saver"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn maps_temperature_thresholds() {
        assert_eq!(thermal_from_millic(55_000), ThermalState::Nominal);
        assert_eq!(thermal_from_millic(76_000), ThermalState::Fair);
        assert_eq!(thermal_from_millic(88_000), ThermalState::Serious);
        assert_eq!(thermal_from_millic(97_000), ThermalState::Critical);
    }

    #[test]
    fn linux_metrics_do_not_panic() {
        let _ = gpu_utilization(None);
        let _ = thermal_state();
        let _ = low_power_mode();
    }
}
