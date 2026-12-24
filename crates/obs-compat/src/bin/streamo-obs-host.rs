// SPDX-License-Identifier: GPL-3.0-only
//! Standalone out-of-process `libobs` compatibility worker (`streamo-obs-host`).

fn main() {
    let args: Vec<String> = std::env::args().collect();
    streamo_obs_compat::run_host_cli(&args);
}
