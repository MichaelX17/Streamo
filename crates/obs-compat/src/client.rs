// SPDX-License-Identifier: GPL-3.0-only
//! Safe out-of-process IPC client & crash-isolated supervisor for `streamo-obs-host`.

use crate::protocol::*;
use crate::shm::{DEFAULT_SLOT_CAP, ShmAudioRing, ShmFrameChannel};
use anyhow::{Context, Result, bail};
use parking_lot::Mutex;
use serde_json::Value;
use std::collections::HashMap;
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};

/// A rendered BGRA8 video frame transferred from `streamo-obs-host` over shared memory.
#[derive(Clone, Debug)]
pub struct ObsVideoFrame {
    pub seq: u64,
    pub width: u32,
    pub height: u32,
    pub bgra: Vec<u8>,
}

struct HostProcess {
    child: Child,
    stdin: ChildStdin,
    stdout: BufReader<ChildStdout>,
    libobs_version: String,
    graphics_ready: bool,
    frontend_api_ready: bool,
}

impl HostProcess {
    fn request(&mut self, req: &HostRequest) -> Result<HostResponse> {
        let line = serde_json::to_string(req)?;
        self.stdin.write_all(line.as_bytes())?;
        self.stdin.write_all(b"\n")?;
        self.stdin.flush()?;
        let mut resp_line = String::new();
        let n = self.stdout.read_line(&mut resp_line)?;
        if n == 0 {
            bail!("streamo-obs-host exited unexpectedly (crash isolated)");
        }
        let resp: HostResponse =
            serde_json::from_str(&resp_line).context("invalid JSON response from streamo-obs-host")?;
        Ok(resp)
    }
}

impl Drop for HostProcess {
    fn drop(&mut self) {
        let _ = self.request(&HostRequest::Shutdown);
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

struct SourceShmSlot {
    channel: ShmFrameChannel,
    last_seq: u64,
}

struct VideoFilterShmPair {
    in_ch: ShmFrameChannel,
    out_ch: ShmFrameChannel,
    last_out_seq: u64,
}

/// Thread-safe handle to the out-of-process `streamo-obs-host` worker.
pub struct ObsHostClient {
    host_bin: PathBuf,
    extra_args: Vec<String>,
    shm_dir: PathBuf,
    module_config_dir: PathBuf,
    proc: Mutex<Option<HostProcess>>,
    audio_ring: Mutex<Option<ShmAudioRing>>,
    source_shms: Mutex<HashMap<u64, SourceShmSlot>>,
    vfilter_shms: Mutex<HashMap<u64, VideoFilterShmPair>>,
    next_id: AtomicU64,
}

impl ObsHostClient {
    /// Create a new supervisor client. The worker is spawned lazily on first call or `ensure_started()`.
    pub fn new(shm_dir: PathBuf, module_config_dir: PathBuf) -> Self {
        let (host_bin, extra_args) = find_host_command();
        Self {
            host_bin,
            extra_args,
            shm_dir,
            module_config_dir,
            proc: Mutex::new(None),
            audio_ring: Mutex::new(None),
            source_shms: Mutex::new(HashMap::new()),
            vfilter_shms: Mutex::new(HashMap::new()),
            next_id: AtomicU64::new(1),
        }
    }

    /// Create a client pointing at an explicit `streamo-obs-host` executable path (useful in tests).
    pub fn with_binary(host_bin: PathBuf, shm_dir: PathBuf, module_config_dir: PathBuf) -> Self {
        Self {
            host_bin,
            extra_args: Vec::new(),
            shm_dir,
            module_config_dir,
            proc: Mutex::new(None),
            audio_ring: Mutex::new(None),
            source_shms: Mutex::new(HashMap::new()),
            vfilter_shms: Mutex::new(HashMap::new()),
            next_id: AtomicU64::new(1),
        }
    }

    pub fn alloc_id(&self) -> u64 {
        self.next_id.fetch_add(1, Ordering::Relaxed)
    }

    pub fn ensure_started(&self) -> Result<(String, bool, bool)> {
        let mut guard = self.proc.lock();
        if let Some(p) = guard.as_mut() {
            if let Ok(None) = p.child.try_wait() {
                return Ok((p.libobs_version.clone(), p.graphics_ready, p.frontend_api_ready));
            }
            *guard = None;
        }
        std::fs::create_dir_all(&self.shm_dir)?;
        std::fs::create_dir_all(&self.module_config_dir)?;
        let mut child = Command::new(&self.host_bin)
            .args(&self.extra_args)
            .arg("--config-dir")
            .arg(&self.module_config_dir)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit())
            .spawn()
            .with_context(|| format!("spawn {}", self.host_bin.display()))?;
        let stdin = child.stdin.take().context("take stdin")?;
        let stdout = BufReader::new(child.stdout.take().context("take stdout")?);
        let mut host = HostProcess {
            child,
            stdin,
            stdout,
            libobs_version: String::new(),
            graphics_ready: false,
            frontend_api_ready: false,
        };
        match host.request(&HostRequest::Ping)? {
            HostResponse::Pong { libobs_version, graphics_ready, frontend_api_ready } => {
                host.libobs_version = libobs_version.clone();
                host.graphics_ready = graphics_ready;
                host.frontend_api_ready = frontend_api_ready;
                // Attach lock-free binary SHM audio ring on Unix so PCM mirroring never uses JSON.
                #[cfg(unix)]
                {
                    let ring_path =
                        self.shm_dir.join(format!("audio-{}-{}.shm", std::process::id(), self.alloc_id()));
                    if let Ok(ring) = ShmAudioRing::create(&ring_path) {
                        let req = HostRequest::AttachAudioRing {
                            shm_path: ring_path.to_string_lossy().into_owned(),
                        };
                        if matches!(host.request(&req), Ok(HostResponse::Ok)) {
                            *self.audio_ring.lock() = Some(ring);
                        }
                    }
                }
                *guard = Some(host);
                Ok((libobs_version, graphics_ready, frontend_api_ready))
            }
            HostResponse::Error { message } => bail!("streamo-obs-host startup error: {message}"),
            other => bail!("unexpected ping response: {other:?}"),
        }
    }

    pub fn send(&self, req: HostRequest) -> Result<HostResponse> {
        self.ensure_started()?;
        let mut guard = self.proc.lock();
        let host = guard.as_mut().context("host not running")?;
        let res = host.request(&req);
        if res.is_err() {
            // Isolate crash: drop dead process handle so next call can respawn cleanly.
            *guard = None;
            *self.audio_ring.lock() = None;
        }
        res
    }

    pub fn load_plugin(
        &self,
        plugin_id: &str,
        binary_path: &Path,
        data_dir: &Path,
    ) -> Result<ObsPluginLoadResult> {
        match self.send(HostRequest::LoadPlugin {
            plugin_id: plugin_id.into(),
            binary_path: binary_path.to_string_lossy().into_owned(),
            data_dir: data_dir.to_string_lossy().into_owned(),
        })? {
            HostResponse::PluginLoaded(r) => Ok(r),
            HostResponse::Error { message } => bail!("{message}"),
            other => bail!("unexpected load_plugin response: {other:?}"),
        }
    }

    pub fn list_registered_types(&self) -> Result<Vec<ObsRegisteredItem>> {
        match self.send(HostRequest::ListRegisteredTypes)? {
            HostResponse::RegisteredTypes { items } => Ok(items),
            HostResponse::Error { message } => bail!("{message}"),
            other => bail!("unexpected list_registered_types response: {other:?}"),
        }
    }

    pub fn sync_audio_sources(&self, names: Vec<String>) -> Result<()> {
        match self.send(HostRequest::SyncAudioSources { names })? {
            HostResponse::Ok => Ok(()),
            HostResponse::Error { message } => bail!("{message}"),
            other => bail!("unexpected sync_audio_sources response: {other:?}"),
        }
    }

    /// Non-blocking, zero-allocation fast path for mirroring stereo PCM into `streamo-obs-host`
    /// over shared memory (`ShmAudioRing`). Returns `true` when the SHM ring is active (whether
    /// queued or dropped on full ring); returns `false` when callers should fall back to IPC.
    pub fn try_push_audio_stereo(&self, name: &str, sample_rate: u32, stereo_frames: &[[f32; 2]]) -> bool {
        let Some(guard) = self.audio_ring.try_lock() else {
            // Lock briefly contended: drop this block rather than stalling the RT audio thread.
            return true;
        };
        if let Some(ring) = guard.as_ref() {
            let _ = ring.push_stereo(name, sample_rate, stereo_frames);
            true
        } else {
            false
        }
    }

    pub fn push_audio(&self, name: &str, sample_rate: u32, channels: u32, samples: Vec<f32>) -> Result<()> {
        if let Some(ring) = self.audio_ring.lock().as_ref() {
            let _ = ring.push_interleaved(name, sample_rate, channels, &samples);
            return Ok(());
        }
        match self.send(HostRequest::PushAudio {
            name: name.into(),
            sample_rate,
            channels,
            samples,
        })? {
            HostResponse::Ok => Ok(()),
            HostResponse::Error { message } => bail!("{message}"),
            other => bail!("unexpected push_audio response: {other:?}"),
        }
    }

    pub fn set_render_throttle(&self, target_fps: u32, paused: bool) -> Result<()> {
        match self.send(HostRequest::SetRenderThrottle { target_fps, paused })? {
            HostResponse::Ok => Ok(()),
            HostResponse::Error { message } => bail!("{message}"),
            other => bail!("unexpected set_render_throttle response: {other:?}"),
        }
    }

    pub fn create_source(&self, obs_id: &str, name: &str, settings: Value) -> Result<u64> {
        let instance_id = self.alloc_id();
        let shm_path = self.shm_dir.join(format!("src-{}-{instance_id}.shm", std::process::id()));
        let ch = ShmFrameChannel::create(&shm_path, DEFAULT_SLOT_CAP)?;
        let resp = self.send(HostRequest::CreateSource {
            instance_id,
            obs_id: obs_id.into(),
            name: name.into(),
            settings,
            shm_path: shm_path.to_string_lossy().into_owned(),
        })?;
        match resp {
            HostResponse::Ok => {
                self.source_shms
                    .lock()
                    .insert(instance_id, SourceShmSlot { channel: ch, last_seq: 0 });
                Ok(instance_id)
            }
            HostResponse::Error { message } => bail!("{message}"),
            other => bail!("unexpected create_source response: {other:?}"),
        }
    }

    pub fn update_source(&self, instance_id: u64, settings: Value) -> Result<()> {
        match self.send(HostRequest::UpdateSource { instance_id, settings })? {
            HostResponse::Ok => Ok(()),
            HostResponse::Error { message } => bail!("{message}"),
            other => bail!("unexpected update_source response: {other:?}"),
        }
    }

    pub fn destroy_source(&self, instance_id: u64) {
        let _ = self.send(HostRequest::DestroySource { instance_id });
        self.source_shms.lock().remove(&instance_id);
    }

    /// Poll the latest BGRA8 frame for a live OBS source into a reusable `dst` buffer (zero alloc).
    /// Returns `Some((seq, width, height))` when a newer frame was read.
    pub fn poll_source_frame_into(
        &self,
        instance_id: u64,
        dst: &mut Vec<u8>,
    ) -> Option<(u64, u32, u32)> {
        let mut map = self.source_shms.lock();
        let slot = map.get_mut(&instance_id)?;
        let (seq, width, height) = slot.channel.read_frame_into(slot.last_seq, dst).ok()??;
        slot.last_seq = seq;
        Some((seq, width, height))
    }

    /// Poll the latest BGRA8 frame for a live OBS source from shared memory (non-blocking).
    pub fn poll_source_frame(&self, instance_id: u64) -> Option<ObsVideoFrame> {
        let mut bgra = Vec::new();
        let (seq, width, height) = self.poll_source_frame_into(instance_id, &mut bgra)?;
        Some(ObsVideoFrame { seq, width, height, bgra })
    }

    pub fn get_properties(
        &self,
        instance_id: Option<u64>,
        obs_id: &str,
        settings: Value,
    ) -> Result<(Vec<ObsProperty>, Value)> {
        match self.send(HostRequest::GetProperties {
            instance_id,
            obs_id: obs_id.into(),
            settings,
        })? {
            HostResponse::Properties { properties, settings, .. } => Ok((properties, settings)),
            HostResponse::Error { message } => bail!("{message}"),
            other => bail!("unexpected get_properties response: {other:?}"),
        }
    }

    pub fn property_modified(
        &self,
        instance_id: Option<u64>,
        obs_id: &str,
        property_name: &str,
        settings: Value,
    ) -> Result<(Vec<ObsProperty>, Value, bool)> {
        match self.send(HostRequest::PropertyModified {
            instance_id,
            obs_id: obs_id.into(),
            property_name: property_name.into(),
            settings,
        })? {
            HostResponse::Properties { properties, settings, refreshed } => {
                Ok((properties, settings, refreshed))
            }
            HostResponse::Error { message } => bail!("{message}"),
            other => bail!("unexpected property_modified response: {other:?}"),
        }
    }

    pub fn property_button_clicked(&self, instance_id: u64, property_name: &str) -> Result<()> {
        match self.send(HostRequest::PropertyButtonClicked {
            instance_id,
            property_name: property_name.into(),
        })? {
            HostResponse::Ok => Ok(()),
            HostResponse::Error { message } => bail!("{message}"),
            other => bail!("unexpected property_button_clicked response: {other:?}"),
        }
    }

    pub fn create_audio_filter(&self, obs_id: &str, name: &str, settings: Value) -> Result<u64> {
        let filter_id = self.alloc_id();
        match self.send(HostRequest::CreateAudioFilter {
            filter_id,
            obs_id: obs_id.into(),
            name: name.into(),
            settings,
        })? {
            HostResponse::Ok => Ok(filter_id),
            HostResponse::Error { message } => bail!("{message}"),
            other => bail!("unexpected create_audio_filter response: {other:?}"),
        }
    }

    pub fn update_audio_filter(&self, filter_id: u64, settings: Value) -> Result<()> {
        match self.send(HostRequest::UpdateAudioFilter { filter_id, settings })? {
            HostResponse::Ok => Ok(()),
            HostResponse::Error { message } => bail!("{message}"),
            other => bail!("unexpected update_audio_filter response: {other:?}"),
        }
    }

    pub fn destroy_audio_filter(&self, filter_id: u64) {
        let _ = self.send(HostRequest::DestroyAudioFilter { filter_id });
    }

    pub fn process_audio_filter(
        &self,
        filter_id: u64,
        sample_rate: u32,
        channels: u32,
        samples: Vec<f32>,
    ) -> Result<Vec<f32>> {
        match self.send(HostRequest::ProcessAudioFilter {
            filter_id,
            sample_rate,
            channels,
            samples,
        })? {
            HostResponse::AudioFiltered { samples } => Ok(samples),
            HostResponse::Error { message } => bail!("{message}"),
            other => bail!("unexpected process_audio_filter response: {other:?}"),
        }
    }

    pub fn create_video_filter(&self, obs_id: &str, name: &str, settings: Value) -> Result<u64> {
        let filter_id = self.alloc_id();
        let pid = std::process::id();
        let in_path = self.shm_dir.join(format!("vf-in-{pid}-{filter_id}.shm"));
        let out_path = self.shm_dir.join(format!("vf-out-{pid}-{filter_id}.shm"));
        let in_ch = ShmFrameChannel::create(&in_path, DEFAULT_SLOT_CAP)?;
        let out_ch = ShmFrameChannel::create(&out_path, DEFAULT_SLOT_CAP)?;
        match self.send(HostRequest::CreateVideoFilter {
            filter_id,
            obs_id: obs_id.into(),
            name: name.into(),
            settings,
            in_shm_path: in_path.to_string_lossy().into_owned(),
            out_shm_path: out_path.to_string_lossy().into_owned(),
        })? {
            HostResponse::Ok => {
                self.vfilter_shms.lock().insert(
                    filter_id,
                    VideoFilterShmPair { in_ch, out_ch, last_out_seq: 0 },
                );
                Ok(filter_id)
            }
            HostResponse::Error { message } => bail!("{message}"),
            other => bail!("unexpected create_video_filter response: {other:?}"),
        }
    }

    pub fn destroy_video_filter(&self, filter_id: u64) {
        let _ = self.send(HostRequest::DestroyVideoFilter { filter_id });
        self.vfilter_shms.lock().remove(&filter_id);
    }

    pub fn process_video_filter_frame(
        &self,
        filter_id: u64,
        width: u32,
        height: u32,
        bgra: &[u8],
    ) -> Result<ObsVideoFrame> {
        {
            let mut map = self.vfilter_shms.lock();
            let pair = map.get_mut(&filter_id).context("video filter shm not found")?;
            pair.in_ch.write_frame(width, height, bgra)?;
        }
        match self.send(HostRequest::ProcessVideoFilterFrame { filter_id, width, height })? {
            HostResponse::VideoFiltered { .. } => {
                let mut map = self.vfilter_shms.lock();
                let pair = map.get_mut(&filter_id).context("video filter shm not found")?;
                let (seq, w, h, out_bgra) = pair
                    .out_ch
                    .read_frame_if_newer(pair.last_out_seq)?
                    .context("no filtered frame available")?;
                pair.last_out_seq = seq;
                Ok(ObsVideoFrame { seq, width: w, height: h, bgra: out_bgra })
            }
            HostResponse::Error { message } => bail!("{message}"),
            other => bail!("unexpected process_video_filter_frame response: {other:?}"),
        }
    }

    pub fn sync_frontend_state(&self, state: FrontendState) -> Result<()> {
        match self.send(HostRequest::SyncFrontendState { state })? {
            HostResponse::Ok => Ok(()),
            HostResponse::Error { message } => bail!("{message}"),
            other => bail!("unexpected sync_frontend_state response: {other:?}"),
        }
    }
}

fn find_host_command() -> (PathBuf, Vec<String>) {
    if let Ok(env_path) = std::env::var("STREAMO_OBS_HOST_BIN") {
        let p = PathBuf::from(env_path);
        if p.is_file() {
            return (p, Vec::new());
        }
    }
    let bin_name = if cfg!(windows) { "streamo-obs-host.exe" } else { "streamo-obs-host" };
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            let sibling = dir.join(bin_name);
            if sibling.is_file() {
                return (sibling, Vec::new());
            }
            // When running under `cargo test`, test binaries live in `target/debug/deps/`.
            if let Some(parent) = dir.parent() {
                let up = parent.join(bin_name);
                if up.is_file() {
                    return (up, Vec::new());
                }
            }
        }
        // Fallback: self-spawn `streamo --obs-host` so `cargo run`, `cargo run --release`,
        // AppImage, and single-binary bundles work out-of-the-box with full crash isolation.
        return (exe, vec!["--obs-host".into()]);
    }
    (PathBuf::from(bin_name), Vec::new())
}
