//! Información y ajustes del proceso en Linux (`/proc`, `libc`, `systemd-inhibit`).

pub use crate::ThreadQos;

use std::collections::HashSet;
use std::process::{Child, Command, Stdio};

/// Ejecuta `work` en un hilo separado con captura de pánicos.
pub fn spawn_detached(name: &str, work: impl FnOnce() + Send + 'static) {
    let clean: String = name.chars().filter(|&c| c != '\0').collect();
    if let Err(e) = std::thread::Builder::new().name(clean).spawn(move || crate::from_system(work)) {
        log::error!("No se pudo crear el hilo {name}: {e}");
    }
}

/// Ejecuta `work` en segundo plano con prioridad `Utility` y captura de pánicos.
pub fn spawn_utility(work: impl FnOnce() + Send + 'static) {
    spawn_detached("streamo-util", move || {
        set_thread_qos(ThreadQos::Utility);
        work();
    });
}

/// Segundos de CPU (usuario + sistema) consumidos por el proceso.
pub fn cpu_time_secs() -> f64 {
    let mut usage = std::mem::MaybeUninit::<libc::rusage>::zeroed();
    // SAFETY: `usage` es un `libc::rusage` escribible que `getrusage` rellena.
    if unsafe { libc::getrusage(libc::RUSAGE_SELF, usage.as_mut_ptr()) } != 0 {
        return 0.0;
    }
    // SAFETY: `getrusage` devolvió 0 y rellenó todos los campos de enteros.
    let usage = unsafe { usage.assume_init() };
    let secs = |tv: libc::timeval| tv.tv_sec as f64 + tv.tv_usec as f64 / 1e6;
    secs(usage.ru_utime) + secs(usage.ru_stime)
}

/// Fija la prioridad relativa (nice) del hilo/proceso actual como aproximación a QoS.
/// Devuelve `false` si el kernel rechaza el cambio (p. ej. subir prioridad sin privilegios).
pub fn set_thread_qos(qos: ThreadQos) -> bool {
    let nice = match qos {
        ThreadQos::UserInteractive => -5,
        ThreadQos::UserInitiated => 0,
        ThreadQos::Utility => 5,
    };
    // SAFETY: `PRIO_PROCESS` con `who = 0` ajusta el hilo actual en Linux; no usa punteros.
    unsafe { libc::setpriority(libc::PRIO_PROCESS, 0, nice) == 0 }
}

/// Memoria física proporcional del proceso (`Pss` de `/proc/self/smaps_rollup`),
/// en bytes, con respaldo a `VmRSS` de `/proc/self/status` si `smaps_rollup` no
/// está disponible. Evita contar varias veces bibliotecas compartidas (`libvulkan`,
/// GTK, Wayland, etc.) y se aproxima al «Memory» / `ri_phys_footprint` de macOS.
pub fn phys_footprint() -> Option<u64> {
    if let Ok(rollup) = std::fs::read_to_string("/proc/self/smaps_rollup")
        && let Some(pss) = parse_proc_kb(&rollup, "Pss:")
    {
        return Some(pss);
    }
    let status = std::fs::read_to_string("/proc/self/status").ok()?;
    parse_proc_kb(&status, "VmRSS:")
}

#[cfg(test)]
fn parse_phys_footprint_sources(smaps_rollup: Option<&str>, status: Option<&str>) -> Option<u64> {
    if let Some(rollup) = smaps_rollup
        && let Some(pss) = parse_proc_kb(rollup, "Pss:")
    {
        return Some(pss);
    }
    status.and_then(|s| parse_proc_kb(s, "VmRSS:"))
}

/// Comprueba si el proceso `pid` sigue vivo.
pub fn is_alive(pid: u32) -> bool {
    let Ok(pid) = libc::pid_t::try_from(pid) else { return false };
    if pid <= 0 {
        return false;
    }
    // SAFETY: la señal 0 no se envía: `kill` sólo comprueba si el proceso existe.
    // `pid` es positivo, así que no apunta a un grupo de procesos.
    let found = unsafe { libc::kill(pid, 0) } == 0;
    found || std::io::Error::last_os_error().raw_os_error() == Some(libc::EPERM)
}

pub fn os_name() -> &'static str {
    "Linux"
}

/// Versión legible del sistema operativo (de `/etc/os-release` o `uname`).
pub fn os_version() -> String {
    if let Ok(content) = std::fs::read_to_string("/etc/os-release") {
        if let Some(pretty) = parse_os_release_field(&content, "PRETTY_NAME") {
            return pretty;
        }
        if let Some(version) = parse_os_release_field(&content, "VERSION_ID") {
            return version;
        }
    }
    uname_release().unwrap_or_else(|| "Linux".into())
}

/// Versión larga del sistema para telemetría de capacidades.
pub fn os_version_string() -> String {
    os_version()
}

/// Identificador de distribución o nombre en clave (`VERSION_CODENAME` / `ID`).
pub fn os_release() -> String {
    if let Ok(content) = std::fs::read_to_string("/etc/os-release") {
        if let Some(codename) = parse_os_release_field(&content, "VERSION_CODENAME") {
            return codename;
        }
        if let Some(id) = parse_os_release_field(&content, "ID") {
            return id;
        }
    }
    "linux".into()
}

/// Modelo de CPU leído de `/proc/cpuinfo`.
pub fn cpu_brand() -> String {
    if let Ok(content) = std::fs::read_to_string("/proc/cpuinfo") {
        for key in ["model name", "Model", "Hardware"] {
            for line in content.lines() {
                if let Some((k, v)) = line.split_once(':')
                    && k.trim() == key
                {
                    let val = v.trim();
                    if !val.is_empty() {
                        return val.to_string();
                    }
                }
            }
        }
    }
    std::env::consts::ARCH.to_string()
}

/// `(núcleos físicos, núcleos lógicos)` de la CPU.
pub fn cpu_cores() -> (u64, u64) {
    let logical = std::thread::available_parallelism().map(|n| n.get() as u64).unwrap_or(1);
    let physical = std::fs::read_to_string("/proc/cpuinfo")
        .ok()
        .and_then(|s| parse_physical_cores(&s))
        .unwrap_or(logical);
    (physical.max(1), logical.max(1))
}

/// `(memoria total, memoria disponible)` en bytes, leídas de `/proc/meminfo`.
pub fn memory_bytes() -> (u64, u64) {
    let Ok(meminfo) = std::fs::read_to_string("/proc/meminfo") else {
        return (0, 0);
    };
    let total = parse_proc_kb(&meminfo, "MemTotal:").unwrap_or(0);
    let avail = parse_proc_kb(&meminfo, "MemAvailable:")
        .or_else(|| parse_proc_kb(&meminfo, "MemFree:"))
        .unwrap_or(0);
    (total, avail)
}

/// Actividad de energía del proceso: inhibe el reposo por inactividad mientras vive.
///
/// Usa `systemd-inhibit --mode=block cat` con `stdin` conectado por tubería:
/// al soltar `Activity` (o si el proceso muere), `cat` recibe EOF y sale solo.
pub struct Activity {
    child: Option<Child>,
}

impl Activity {
    pub fn prevent_sleep(keep_display: bool, reason: &str) -> Self {
        let what = if keep_display { "idle:sleep" } else { "sleep" };
        let child = Command::new("systemd-inhibit")
            .args(["--what", what, "--who=Streamo", "--why", reason, "--mode=block", "cat"])
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .ok();
        Self { child }
    }
}

impl Drop for Activity {
    fn drop(&mut self) {
        if let Some(mut child) = self.child.take() {
            // Al soltar `stdin`, `cat` recibe EOF y termina limpiamente.
            drop(child.stdin.take());
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

fn parse_proc_kb(text: &str, key: &str) -> Option<u64> {
    for line in text.lines() {
        if let Some(rest) = line.strip_prefix(key) {
            let kb: u64 = rest.split_whitespace().next()?.parse().ok()?;
            return Some(kb.saturating_mul(1024));
        }
    }
    None
}

fn parse_os_release_field(text: &str, key: &str) -> Option<String> {
    let prefix = format!("{key}=");
    for line in text.lines() {
        if let Some(val) = line.strip_prefix(&prefix) {
            let trimmed = val.trim().trim_matches('"').trim_matches('\'');
            if !trimmed.is_empty() {
                return Some(trimmed.to_string());
            }
        }
    }
    None
}

fn parse_physical_cores(cpuinfo: &str) -> Option<u64> {
    let mut pairs: HashSet<(u64, u64)> = HashSet::new();
    let mut phys_id: Option<u64> = None;
    let mut core_id: Option<u64> = None;
    for line in cpuinfo.lines() {
        if line.trim().is_empty() {
            if let (Some(p), Some(c)) = (phys_id.take(), core_id.take()) {
                pairs.insert((p, c));
            }
            continue;
        }
        if let Some((k, v)) = line.split_once(':') {
            match k.trim() {
                "physical id" => phys_id = v.trim().parse().ok(),
                "core id" => core_id = v.trim().parse().ok(),
                _ => {}
            }
        }
    }
    if let (Some(p), Some(c)) = (phys_id, core_id) {
        pairs.insert((p, c));
    }
    (!pairs.is_empty()).then_some(pairs.len() as u64)
}

fn uname_release() -> Option<String> {
    let mut uts = std::mem::MaybeUninit::<libc::utsname>::zeroed();
    // SAFETY: `uts` apunta a un `libc::utsname` escribible que `uname` rellena.
    if unsafe { libc::uname(uts.as_mut_ptr()) } != 0 {
        return None;
    }
    // SAFETY: `uname` devolvió 0 y rellenó `release` terminado en nulo.
    let uts = unsafe { uts.assume_init() };
    // SAFETY: `uts.release` es una cadena C terminada en nulo dentro de `uts`.
    let cstr = unsafe { std::ffi::CStr::from_ptr(uts.release.as_ptr()) };
    cstr.to_str().ok().map(str::to_string)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn process_metrics_work_on_linux() {
        assert!(cpu_time_secs() >= 0.0);
        assert!(phys_footprint().is_some_and(|bytes| bytes > 0));
        assert!(is_alive(std::process::id()));
        assert!(!is_alive(0));
        assert_eq!(os_name(), "Linux");
        assert!(!os_version().is_empty());
        assert!(!cpu_brand().is_empty());
        let (phys, logical) = cpu_cores();
        assert!(phys >= 1 && logical >= 1);
        let (total, _avail) = memory_bytes();
        assert!(total > 0);
    }

    #[test]
    fn parses_os_release_and_proc_kb() {
        let sample = "NAME=\"Ubuntu\"\nVERSION_ID=\"24.04\"\nPRETTY_NAME=\"Ubuntu 24.04 LTS\"\n";
        assert_eq!(parse_os_release_field(sample, "PRETTY_NAME").as_deref(), Some("Ubuntu 24.04 LTS"));
        assert_eq!(parse_proc_kb("VmRSS:\t   12345 kB\n", "VmRSS:"), Some(12345 * 1024));
    }

    #[test]
    fn phys_footprint_prefers_pss_with_vmrss_fallback() {
        let rollup = "\
55da1072b000-7ffdbf552000 ---p 00000000 00:00 0 [rollup]
Rss:              204800 kB
Pss_Dirty:         30000 kB
Pss:               81920 kB
Pss_Anon:          30000 kB
";
        let status = "Name:\tstreamo\nVmRSS:\t  204800 kB\n";
        assert_eq!(
            parse_phys_footprint_sources(Some(rollup), Some(status)),
            Some(81920 * 1024),
            "must prefer Pss: over VmRSS: and ignore Pss_Dirty:"
        );
        assert_eq!(
            parse_phys_footprint_sources(None, Some(status)),
            Some(204800 * 1024),
            "must fall back to VmRSS: when smaps_rollup is unavailable"
        );
        assert_eq!(
            parse_phys_footprint_sources(Some("Rss: 204800 kB\n"), Some(status)),
            Some(204800 * 1024),
            "must fall back to VmRSS: when smaps_rollup lacks Pss:"
        );
        assert_eq!(parse_phys_footprint_sources(None, None), None);
    }
}
