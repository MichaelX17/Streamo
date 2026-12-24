//! Métricas de GPU, temperatura y ahorro de energía en Linux (`fdinfo` + `sysfs`).

pub use crate::{GpuUsage, GpuUsageScope, ThermalState};

use std::collections::HashMap;
use std::path::Path;
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

/// Ventana mínima entre muestras de `fdinfo` para evitar ruido al dividir por `dt` diminutos.
const MIN_FDINFO_INTERVAL: Duration = Duration::from_millis(50);

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
struct DrmClientKey {
    driver: String,
    pdev: String,
    client_id: String,
}

#[derive(Clone, Debug, Default)]
struct DrmClientEngines {
    /// Tiempo acumulado ocupado por motor (p. ej. `gfx`, `compute`, `enc`) en nanosegundos.
    busy_ns: HashMap<String, u64>,
    /// Capacidad paralela opcional por motor (`drm-engine-capacity-*`, por defecto 1).
    capacity: HashMap<String, u64>,
}

#[derive(Default)]
struct DrmFdinfoSampler {
    prev_at: Option<Instant>,
    prev_clients: HashMap<DrmClientKey, DrmClientEngines>,
    last_pct: Option<f32>,
}

impl DrmFdinfoSampler {
    fn update(&mut self, now: Instant, curr_clients: HashMap<DrmClientKey, DrmClientEngines>) -> Option<f32> {
        if curr_clients.is_empty() {
            self.prev_at = None;
            self.prev_clients.clear();
            self.last_pct = None;
            return None;
        }
        let Some(prev_at) = self.prev_at else {
            self.prev_at = Some(now);
            self.prev_clients = curr_clients;
            self.last_pct = Some(0.0);
            return Some(0.0);
        };
        let dt = now.saturating_duration_since(prev_at);
        if dt < MIN_FDINFO_INTERVAL {
            return self.last_pct.or(Some(0.0));
        }
        let dt_ns = dt.as_nanos() as f64;

        // Agrega deltas de tiempo ocupado por `(dispositivo PCI, motor)` entre todos los
        // clientes DRM distintos del proceso (p. ej. contexto Vulkan de GPUI + compositor `wgpu`),
        // evitando doble conteo de descriptores duplicados (`dup()`) gracias a `DrmClientKey`.
        let mut engine_deltas: HashMap<(&str, &str), (u64, u64)> = HashMap::new();
        for (key, curr) in &curr_clients {
            let Some(prev) = self.prev_clients.get(key) else {
                continue;
            };
            for (engine, &curr_ns) in &curr.busy_ns {
                let Some(&prev_ns) = prev.busy_ns.get(engine) else {
                    continue;
                };
                let delta_ns = curr_ns.saturating_sub(prev_ns);
                let cap = curr.capacity.get(engine).copied().unwrap_or(1).max(1);
                let entry = engine_deltas
                    .entry((key.pdev.as_str(), engine.as_str()))
                    .or_insert((0, cap));
                entry.0 = entry.0.saturating_add(delta_ns);
                entry.1 = entry.1.max(cap);
            }
        }

        let mut max_pct: f64 = 0.0;
        for &(delta_ns, cap) in engine_deltas.values() {
            let pct = (delta_ns as f64 / (dt_ns * cap as f64)) * 100.0;
            if pct > max_pct {
                max_pct = pct;
            }
        }
        let pct = (max_pct as f32).clamp(0.0, 100.0);
        self.prev_at = Some(now);
        self.prev_clients = curr_clients;
        self.last_pct = Some(pct);
        Some(pct)
    }
}

static DRM_SAMPLER: OnceLock<Mutex<DrmFdinfoSampler>> = OnceLock::new();

fn drm_sampler() -> &'static Mutex<DrmFdinfoSampler> {
    DRM_SAMPLER.get_or_init(|| Mutex::new(DrmFdinfoSampler::default()))
}

/// Uso de la GPU (%) con su ámbito de medición.
///
/// En Linux intenta primero calcular el uso exclusivo de este proceso leyendo los
/// contadores `drm-engine-*` de `/proc/self/fdinfo/*` sobre sus descriptores DRM;
/// si el controlador no expone `fdinfo` o aún no hay dispositivo DRM abierto,
/// recurre a `/sys/class/drm/card*/device/gpu_busy_percent` (ámbito del sistema).
pub fn gpu_usage(_device_id: Option<u64>) -> Option<GpuUsage> {
    let clients = read_drm_fdinfo_clients(Path::new("/proc/self"));
    if let Ok(mut sampler) = drm_sampler().lock()
        && let Some(percent) = sampler.update(Instant::now(), clients)
    {
        return Some(GpuUsage { percent, scope: GpuUsageScope::PerProcess });
    }
    sysfs_gpu_busy_percent().map(|percent| GpuUsage { percent, scope: GpuUsageScope::SystemWide })
}

/// Uso de la GPU (%): por proceso vía DRM `fdinfo` cuando está disponible, o
/// de sistema vía `/sys/class/drm/card*/device/gpu_busy_percent` como respaldo.
pub fn gpu_utilization(device_id: Option<u64>) -> Option<f32> {
    gpu_usage(device_id).map(|u| u.percent)
}

fn sysfs_gpu_busy_percent() -> Option<f32> {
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

fn read_drm_fdinfo_clients(proc_dir: &Path) -> HashMap<DrmClientKey, DrmClientEngines> {
    let mut clients: HashMap<DrmClientKey, DrmClientEngines> = HashMap::new();
    let Ok(entries) = std::fs::read_dir(proc_dir.join("fd")) else {
        return clients;
    };
    let fdinfo_dir = proc_dir.join("fdinfo");
    for entry in entries.flatten() {
        let Ok(target) = std::fs::read_link(entry.path()) else {
            continue;
        };
        let target_str = target.to_string_lossy();
        if !target_str.starts_with("/dev/dri/") {
            continue;
        }
        let fd_name = entry.file_name();
        let Some(fd_str) = fd_name.to_str() else {
            continue;
        };
        let Ok(content) = std::fs::read_to_string(fdinfo_dir.join(fd_str)) else {
            continue;
        };
        if let Some((key, engines)) = parse_drm_fdinfo(&content, fd_str) {
            merge_drm_client(&mut clients, key, engines);
        }
    }
    clients
}

fn merge_drm_client(
    clients: &mut HashMap<DrmClientKey, DrmClientEngines>,
    key: DrmClientKey,
    engines: DrmClientEngines,
) {
    match clients.get_mut(&key) {
        Some(existing) => {
            // Descriptores duplicados (`dup()`) comparten el mismo `drm-client-id` y
            // reportan los mismos contadores acumulados: tomamos el máximo, nunca sumamos.
            for (engine, ns) in engines.busy_ns {
                existing
                    .busy_ns
                    .entry(engine)
                    .and_modify(|cur| *cur = (*cur).max(ns))
                    .or_insert(ns);
            }
            for (engine, cap) in engines.capacity {
                existing
                    .capacity
                    .entry(engine)
                    .and_modify(|cur| *cur = (*cur).max(cap))
                    .or_insert(cap);
            }
        }
        None => {
            clients.insert(key, engines);
        }
    }
}

fn parse_drm_fdinfo(content: &str, fallback_fd: &str) -> Option<(DrmClientKey, DrmClientEngines)> {
    let mut driver = String::new();
    let mut pdev = String::new();
    let mut client_id = String::new();
    let mut ino = String::new();
    let mut engines = DrmClientEngines::default();

    for line in content.lines() {
        let Some((raw_key, raw_val)) = line.split_once(':') else {
            continue;
        };
        let key = raw_key.trim();
        let val = raw_val.trim();
        match key {
            "drm-driver" => driver = val.to_string(),
            "drm-pdev" => pdev = val.to_string(),
            "drm-client-id" => client_id = val.to_string(),
            "ino" => ino = val.to_string(),
            _ => {
                if let Some(engine) = key.strip_prefix("drm-engine-capacity-") {
                    if !engine.is_empty()
                        && let Some(cap) = val.split_whitespace().next().and_then(|s| s.parse::<u64>().ok())
                        && cap > 0
                    {
                        engines.capacity.insert(engine.to_string(), cap);
                    }
                } else if let Some(engine) = key.strip_prefix("drm-engine-")
                    && !engine.is_empty()
                    && let Some(ns) = parse_drm_duration_ns(val)
                {
                    engines.busy_ns.insert(engine.to_string(), ns);
                }
            }
        }
    }

    if engines.busy_ns.is_empty() {
        return None;
    }
    if client_id.is_empty() {
        client_id = if !ino.is_empty() {
            format!("ino:{ino}")
        } else {
            format!("fd:{fallback_fd}")
        };
    }
    Some((DrmClientKey { driver, pdev, client_id }, engines))
}

fn parse_drm_duration_ns(val: &str) -> Option<u64> {
    let mut parts = val.split_whitespace();
    let amount: u64 = parts.next()?.parse().ok()?;
    let unit = parts.next()?;
    match unit {
        "ns" => Some(amount),
        "us" | "µs" | "μs" => Some(amount.saturating_mul(1_000)),
        "ms" => Some(amount.saturating_mul(1_000_000)),
        "s" => Some(amount.saturating_mul(1_000_000_000)),
        _ => None,
    }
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
        let _ = gpu_usage(None);
        let _ = gpu_utilization(None);
        let _ = thermal_state();
        let _ = low_power_mode();
    }

    #[test]
    fn parses_amdgpu_fdinfo_and_deduplicates_duped_fds() {
        let fdinfo_a = "\
pos:\t0
flags:\t02100002
ino:\t1140
drm-driver:\tamdgpu
drm-client-id:\t19
drm-pdev:\t0000:10:00.0
drm-engine-gfx:\t2226278586 ns
drm-engine-compute:\t33564434 ns
";
        let fdinfo_dup = "\
drm-driver:\tamdgpu
drm-client-id:\t19
drm-pdev:\t0000:10:00.0
drm-engine-gfx:\t2226278600 ns
drm-engine-compute:\t33564434 ns
";
        let mut clients = HashMap::new();
        let (k1, e1) = parse_drm_fdinfo(fdinfo_a, "25").expect("valid drm fdinfo");
        let (k2, e2) = parse_drm_fdinfo(fdinfo_dup, "26").expect("valid dup drm fdinfo");
        merge_drm_client(&mut clients, k1, e1);
        merge_drm_client(&mut clients, k2, e2);

        assert_eq!(clients.len(), 1, "dup'd fds with same drm-client-id must deduplicate");
        let entry = clients.values().next().unwrap();
        assert_eq!(entry.busy_ns.get("gfx"), Some(&2_226_278_600));
        assert_eq!(entry.busy_ns.get("compute"), Some(&33_564_434));
    }

    #[test]
    fn computes_per_process_delta_across_clients_and_engines() {
        let mk = |gfx_c1: u64, gfx_c2: u64, enc_c1: u64| {
            let mut map = HashMap::new();
            let (k1, e1) = parse_drm_fdinfo(
                &format!(
                    "drm-driver:\tamdgpu\ndrm-pdev:\t0000:10:00.0\ndrm-client-id:\t1\n\
                     drm-engine-gfx:\t{gfx_c1} ns\ndrm-engine-enc:\t{enc_c1} ns\n\
                     drm-engine-capacity-enc:\t2\n"
                ),
                "10",
            )
            .unwrap();
            let (k2, e2) = parse_drm_fdinfo(
                &format!(
                    "drm-driver:\tamdgpu\ndrm-pdev:\t0000:10:00.0\ndrm-client-id:\t2\n\
                     drm-engine-gfx:\t{gfx_c2} ns\n"
                ),
                "11",
            )
            .unwrap();
            merge_drm_client(&mut map, k1, e1);
            merge_drm_client(&mut map, k2, e2);
            map
        };

        let mut sampler = DrmFdinfoSampler::default();
        let t0 = Instant::now();
        // First sample establishes baseline -> 0.0%
        assert_eq!(sampler.update(t0, mk(100_000_000, 50_000_000, 0)), Some(0.0));

        // Rapid re-call (<50 ms) keeps previous reading without clobbering baseline
        let t_fast = t0 + Duration::from_millis(10);
        assert_eq!(sampler.update(t_fast, mk(110_000_000, 55_000_000, 0)), Some(0.0));

        // After 1.0 s: c1 gfx +20 ms, c2 gfx +30 ms => 50 ms / 1000 ms = 5.0%;
        // enc +200 ms across capacity=2 => 200 ms / 2000 ms = 10.0%; max across engines = 10.0%.
        let t1 = t0 + Duration::from_secs(1);
        let pct = sampler
            .update(t1, mk(120_000_000, 80_000_000, 200_000_000))
            .expect("delta sample");
        assert!((pct - 10.0).abs() < 0.05, "expected ~10.0%, got {pct}");

        // Next 1.0 s: only gfx active (+25 ms total across both clients => 2.5%)
        let t2 = t1 + Duration::from_secs(1);
        let pct2 = sampler
            .update(t2, mk(135_000_000, 90_000_000, 200_000_000))
            .expect("second delta");
        assert!((pct2 - 2.5).abs() < 0.05, "expected ~2.5%, got {pct2}");

        // When no DRM clients remain, returns None so caller falls back to sysfs.
        let t3 = t2 + Duration::from_secs(1);
        assert_eq!(sampler.update(t3, HashMap::new()), None);
    }

    #[test]
    fn parses_duration_units_and_ignores_non_engine_fdinfo() {
        assert_eq!(parse_drm_duration_ns("42 ns"), Some(42));
        assert_eq!(parse_drm_duration_ns("42 us"), Some(42_000));
        assert_eq!(parse_drm_duration_ns("42 µs"), Some(42_000));
        assert_eq!(parse_drm_duration_ns("42 ms"), Some(42_000_000));
        assert_eq!(parse_drm_duration_ns("2 s"), Some(2_000_000_000));
        assert_eq!(parse_drm_duration_ns("42 KiB"), None);
        assert!(parse_drm_fdinfo("drm-driver:\tnvidia\ndrm-client-id:\t5\n", "7").is_none());
    }
}
