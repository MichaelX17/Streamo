// SPDX-License-Identifier: GPL-3.0-only
//! Out-of-process `libobs` compatibility runtime (`streamo-obs-host`) and safe IPC client.
//!
//! All `unsafe` FFI calls to dynamically loaded `libobs` / `libobs-frontend-api` / OS shared
//! memory live inside `ffi.rs`, `runtime.rs`, and `shm.rs` with explicit `// SAFETY:` invariants.
#![warn(clippy::undocumented_unsafe_blocks)]

pub mod client;
pub mod ffi;
pub mod protocol;
pub mod runtime;
pub mod shm;

pub use client::{ObsHostClient, ObsVideoFrame};
pub use protocol::{
    FrontendState, HostEvent, HostRequest, HostResponse, ObsComboFormat, ObsComboType,
    ObsGroupType, ObsItemKind, ObsNumberType, ObsPathType, ObsPluginLoadResult, ObsProperty,
    ObsPropertyListItem, ObsPropertyType, ObsRegisteredItem, ObsTextType,
};

#[cfg(unix)]
fn take_clean_ipc_stdout() -> Box<dyn std::io::Write> {
    use std::os::unix::io::FromRawFd;
    // SAFETY: Duplicating stdout (fd 1) for dedicated JSON IPC and redirecting C stdout (fd 1)
    // to stderr (fd 2) prevents `libobs` / third-party plugin `printf` calls from corrupting IPC.
    unsafe {
        let ipc_fd = libc::dup(1);
        if ipc_fd >= 0 {
            let _ = libc::dup2(2, 1);
            return Box::new(std::fs::File::from_raw_fd(ipc_fd));
        }
    }
    Box::new(std::io::stdout())
}

#[cfg(not(unix))]
fn take_clean_ipc_stdout() -> Box<dyn std::io::Write> {
    Box::new(std::io::stdout())
}

/// Entry point for the out-of-process `libobs` host worker (used by both the standalone
/// `streamo-obs-host` binary and `streamo --obs-host` self-spawn fallback).
pub fn run_host_cli(args: &[String]) {
    use std::io::{self, BufRead};
    let mut ipc_out = take_clean_ipc_stdout();
    let config_dir = args
        .windows(2)
        .find(|w| w[0] == "--config-dir")
        .map(|w| w[1].clone())
        .unwrap_or_else(|| {
            std::env::temp_dir()
                .join("streamo-obs-host-cfg")
                .to_string_lossy()
                .into_owned()
        });
    let _ = std::fs::create_dir_all(&config_dir);

    let mut runtime = match runtime::ObsRuntime::start(&config_dir) {
        Ok(rt) => Some(rt),
        Err(err) => {
            let startup_err = format!("libobs unavailable: {err}");
            let stdin = io::stdin();
            for line in stdin.lock().lines().map_while(Result::ok) {
                if line.trim().is_empty() {
                    continue;
                }
                let resp = HostResponse::Error { message: startup_err.clone() };
                if let Ok(json) = serde_json::to_string(&resp) {
                    let _ = writeln!(ipc_out, "{json}");
                    let _ = ipc_out.flush();
                }
                if matches!(serde_json::from_str::<HostRequest>(&line), Ok(HostRequest::Shutdown)) {
                    break;
                }
            }
            return;
        }
    };

    let stdin = io::stdin();
    for line in stdin.lock().lines().map_while(Result::ok) {
        if line.trim().is_empty() {
            continue;
        }
        let req: HostRequest = match serde_json::from_str(&line) {
            Ok(r) => r,
            Err(e) => {
                let resp = HostResponse::Error { message: format!("bad request JSON: {e}") };
                if let Ok(json) = serde_json::to_string(&resp) {
                    let _ = writeln!(ipc_out, "{json}");
                    let _ = ipc_out.flush();
                }
                continue;
            }
        };
        let is_shutdown = matches!(req, HostRequest::Shutdown);
        let resp = if let Some(rt) = runtime.as_mut() {
            rt.handle(req)
        } else {
            HostResponse::Error { message: "runtime shut down".into() }
        };
        if let Ok(json) = serde_json::to_string(&resp) {
            let _ = writeln!(ipc_out, "{json}");
            let _ = ipc_out.flush();
        }
        if is_shutdown {
            break;
        }
    }
    drop(runtime);
}
