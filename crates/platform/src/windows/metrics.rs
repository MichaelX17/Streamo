//! Métricas de GPU, temperatura y ahorro de energía en Windows.

pub use crate::{GpuUsage, GpuUsageScope, ThermalState};

#[repr(C)]
#[derive(Default)]
struct SystemPowerStatus {
    ac_line_status: u8,
    battery_flag: u8,
    battery_life_percent: u8,
    system_status_flag: u8,
    battery_life_time: u32,
    battery_full_life_time: u32,
}

#[link(name = "kernel32")]
unsafe extern "system" {
    fn GetSystemPowerStatus(status: *mut SystemPowerStatus) -> i32;
}

/// Uso de la GPU (%) con ámbito en Windows (pendiente de integrar DXGI/PDH).
pub fn gpu_usage(_device_id: Option<u64>) -> Option<GpuUsage> {
    None
}

/// Uso de la GPU (%) en Windows (pendiente de integrar DXGI/PDH).
pub fn gpu_utilization(device_id: Option<u64>) -> Option<f32> {
    gpu_usage(device_id).map(|u| u.percent)
}

/// Estado térmico en Windows (Windows no expone un nivel unificado como macOS).
pub fn thermal_state() -> ThermalState {
    ThermalState::Nominal
}

/// Comprueba si el Ahorro de batería de Windows está activado (`SystemStatusFlag == 1`).
pub fn low_power_mode() -> bool {
    let mut status = SystemPowerStatus::default();
    // SAFETY: `status` es una estructura POD local escribible para `GetSystemPowerStatus`.
    unsafe { GetSystemPowerStatus(&mut status) != 0 && status.system_status_flag == 1 }
}
