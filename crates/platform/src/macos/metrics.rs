//! Métricas de GPU, temperatura y ahorro de energía en macOS (`IOKit` + `NSProcessInfo`).

pub use crate::{GpuUsage, GpuUsageScope, ThermalState};

use objc2_foundation::{NSProcessInfo, NSProcessInfoThermalState};

/// Uso de la GPU (%) junto con su ámbito (`SystemWide` vía `IOAccelerator`).
pub fn gpu_usage(registry_id: Option<u64>) -> Option<GpuUsage> {
    crate::iokit::accelerator_utilization(registry_id)
        .map(|percent| GpuUsage { percent, scope: GpuUsageScope::SystemWide })
}

/// Uso de la GPU (%) reportado por `IOAccelerator`.
pub fn gpu_utilization(registry_id: Option<u64>) -> Option<f32> {
    gpu_usage(registry_id).map(|u| u.percent)
}

/// Estado térmico reportado por `NSProcessInfo`.
pub fn thermal_state() -> ThermalState {
    objc2::rc::autoreleasepool(|_| match NSProcessInfo::processInfo().thermalState() {
        NSProcessInfoThermalState::Fair => ThermalState::Fair,
        NSProcessInfoThermalState::Serious => ThermalState::Serious,
        NSProcessInfoThermalState::Critical => ThermalState::Critical,
        _ => ThermalState::Nominal,
    })
}

/// Si está activo el Modo de bajo consumo de macOS.
pub fn low_power_mode() -> bool {
    objc2::rc::autoreleasepool(|_| NSProcessInfo::processInfo().isLowPowerModeEnabled())
}
