// SPDX-License-Identifier: GPL-3.0-only
//! OBS plugin registry (`<config_dir>/plugins/plugins.json`), safe package importer
//! (`.so`/`.dll`/`.dylib`, folders, `.zip`/`.tar.gz`), reversible trash removal, and
//! live `streamo-obs-host` bridge.

use anyhow::{Context, Result, bail};
use obs_compat::{
    FrontendState, ObsHostClient, ObsItemKind, ObsProperty, ObsRegisteredItem, ObsVideoFrame,
};
use parking_lot::RwLock;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::io::Read;
use std::path::{Component, Path, PathBuf};
use std::sync::{Arc, OnceLock};
use std::time::{SystemTime, UNIX_EPOCH};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PluginKind {
    #[default]
    ObsNative,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "state", content = "message", rename_all = "snake_case")]
pub enum PluginStatus {
    #[default]
    Pending,
    Loaded,
    Disabled,
    Error(String),
}

/// Persistent metadata for an installed OBS plugin in `<config_dir>/plugins/plugins.json`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PluginEntry {
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub version: String,
    pub path: String,
    #[serde(default)]
    pub data_dir: String,
    #[serde(default)]
    pub kind: PluginKind,
    #[serde(default = "yes")]
    pub enabled: bool,
    #[serde(default)]
    pub status: PluginStatus,
    #[serde(default)]
    pub api_version: String,
    #[serde(default)]
    pub registered_items: Vec<ObsRegisteredItem>,
    #[serde(default)]
    pub logs: Vec<String>,
}

fn yes() -> bool {
    true
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct PluginRegistry {
    #[serde(default)]
    pub plugins: Vec<PluginEntry>,
}

impl PluginRegistry {
    pub fn load(path: &Path) -> Self {
        let Ok(bytes) = std::fs::read(path) else {
            return Self::default();
        };
        serde_json::from_slice(&bytes).unwrap_or_default()
    }

    pub fn save(&self, path: &Path) -> Result<()> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let tmp = path.with_extension("json.tmp");
        let data = serde_json::to_vec_pretty(self)?;
        std::fs::write(&tmp, &data)?;
        std::fs::rename(&tmp, path)?;
        Ok(())
    }
}

/// Shared manager owning the plugin registry and out-of-process `ObsHostClient`.
pub struct PluginManager {
    config_dir: PathBuf,
    plugins_dir: PathBuf,
    registry_path: PathBuf,
    registry: RwLock<PluginRegistry>,
    host: ObsHostClient,
    host_info: RwLock<Option<(String, bool, bool)>>,
}

static GLOBAL_MANAGER: OnceLock<Arc<PluginManager>> = OnceLock::new();

impl PluginManager {
    pub fn global() -> Arc<Self> {
        GLOBAL_MANAGER
            .get_or_init(|| {
                let cfg = crate::profiles::config_dir();
                let mgr = Arc::new(Self::new(cfg));
                mgr.load_enabled_plugins();
                mgr
            })
            .clone()
    }

    /// Returns the global manager only if it has already been initialized,
    /// without eagerly spawning `streamo-obs-host`.
    pub fn try_global() -> Option<Arc<Self>> {
        GLOBAL_MANAGER.get().cloned()
    }

    /// Lightweight disk check for whether any OBS plugin is currently enabled in
    /// `plugins.json`, avoiding spawning `streamo-obs-host` when 0 plugins are enabled.
    pub fn has_enabled_plugins_on_disk() -> bool {
        let path = crate::profiles::config_dir().join("plugins").join("plugins.json");
        PluginRegistry::load(&path).plugins.iter().any(|p| p.enabled)
    }

    pub fn loaded_count(&self) -> usize {
        self.registry
            .read()
            .plugins
            .iter()
            .filter(|e| matches!(e.status, PluginStatus::Loaded))
            .count()
    }

    pub fn new(config_dir: PathBuf) -> Self {
        let plugins_dir = config_dir.join("plugins");
        let registry_path = plugins_dir.join("plugins.json");
        let registry = PluginRegistry::load(&registry_path);
        let shm_dir = std::env::temp_dir().join("streamo-obs-shm");
        let host_cfg = plugins_dir.join("host-config");
        let host = ObsHostClient::new(shm_dir, host_cfg);
        Self {
            config_dir,
            plugins_dir,
            registry_path,
            registry: RwLock::new(registry),
            host,
            host_info: RwLock::new(None),
        }
    }

    pub fn host(&self) -> &ObsHostClient {
        &self.host
    }

    pub fn plugins(&self) -> Vec<PluginEntry> {
        self.registry.read().plugins.clone()
    }

    pub fn host_status(&self) -> Option<(String, bool, bool)> {
        self.host_info.read().clone()
    }

    /// Return all registered OBS items of a given kind across currently enabled & loaded plugins.
    pub fn registered_items(&self, kind: ObsItemKind) -> Vec<(String, ObsRegisteredItem)> {
        let reg = self.registry.read();
        let mut out = Vec::new();
        for p in &reg.plugins {
            if !p.enabled || p.status != PluginStatus::Loaded {
                continue;
            }
            for item in &p.registered_items {
                if item.kind == kind {
                    out.push((p.id.clone(), item.clone()));
                }
            }
        }
        out
    }

    /// Boot the out-of-process host (if system `libobs` is available) and load all enabled plugins.
    pub fn load_enabled_plugins(&self) {
        let host_res = self.host.ensure_started();
        let host_err = match &host_res {
            Ok(info) => {
                *self.host_info.write() = Some(info.clone());
                None
            }
            Err(e) => {
                log::warn!("streamo-obs-host unavailable: {e}");
                Some(e.to_string())
            }
        };
        let mut reg = self.registry.write();
        for entry in &mut reg.plugins {
            if !entry.enabled {
                entry.status = PluginStatus::Disabled;
                continue;
            }
            if let Some(ref err) = host_err {
                entry.status = PluginStatus::Error(err.clone());
                continue;
            }
            self.load_entry_locked(entry);
        }
        let _ = reg.save(&self.registry_path);
    }

    fn load_entry_locked(&self, entry: &mut PluginEntry) {
        match self.host.load_plugin(
            &entry.id,
            Path::new(&entry.path),
            Path::new(&entry.data_dir),
        ) {
            Ok(res) => {
                entry.api_version = res.api_version;
                entry.logs = res.logs;
                if res.loaded {
                    entry.registered_items = res.registered_items;
                    entry.status = PluginStatus::Loaded;
                } else {
                    entry.status = PluginStatus::Error(
                        res.error.unwrap_or_else(|| "Unknown load error".into()),
                    );
                }
            }
            Err(e) => {
                entry.status = PluginStatus::Error(e.to_string());
                entry.logs.push(format!("Host error: {e}"));
            }
        }
    }

    /// Import an OBS plugin from a `.so`/`.dll`/`.dylib` binary, plugin folder, or `.zip`/`.tar.gz` archive.
    pub fn import_plugin(&self, source_path: &Path) -> Result<PluginEntry> {
        if !source_path.exists() {
            bail!("Plugin path does not exist: {}", source_path.display());
        }
        std::fs::create_dir_all(&self.plugins_dir)?;

        let raw_stem = plugin_stem_from_path(source_path);
        let id = sanitize_slug(&raw_stem);
        let dest_root = self.plugins_dir.join(&id);
        if dest_root.exists() {
            // Move previous install to reversible trash before replacing.
            self.move_to_trash(&dest_root, &format!("plugin-{id}-prev"))?;
        }
        std::fs::create_dir_all(&dest_root)?;

        if source_path.is_dir() {
            copy_dir_recursive(source_path, &dest_root)?;
        } else if is_archive(source_path) {
            extract_archive_safe(source_path, &dest_root)?;
        } else if is_plugin_binary(source_path) {
            let bin_dir = dest_root.join("bin").join("64bit");
            std::fs::create_dir_all(&bin_dir)?;
            let fname = source_path
                .file_name()
                .context("binary has no filename")?;
            std::fs::copy(source_path, bin_dir.join(fname))?;
            // Auto-detect sibling `data/` directory (e.g. `plugin/bin/64bit/foo.so` -> `plugin/data/`).
            if let Some(src_data) = find_sibling_data_dir(source_path) {
                copy_dir_recursive(&src_data, &dest_root.join("data"))?;
            }
        } else {
            bail!(
                "Unsupported plugin format: {} (expected .so/.dll/.dylib, folder, .zip, or .tar.gz)",
                source_path.display()
            );
        }

        let (bin_path, data_dir) = detect_plugin_layout(&dest_root)
            .with_context(|| format!("No OBS plugin binary found inside {}", dest_root.display()))?;

        let mut entry = PluginEntry {
            id: id.clone(),
            name: humanize_name(&raw_stem),
            version: String::new(),
            path: bin_path.to_string_lossy().into_owned(),
            data_dir: data_dir.to_string_lossy().into_owned(),
            kind: PluginKind::ObsNative,
            enabled: true,
            status: PluginStatus::Pending,
            api_version: String::new(),
            registered_items: Vec::new(),
            logs: Vec::new(),
        };

        match self.host.ensure_started() {
            Ok(info) => {
                *self.host_info.write() = Some(info);
                self.load_entry_locked(&mut entry);
            }
            Err(e) => {
                entry.status = PluginStatus::Error(format!("OBS host startup failed: {e}"));
            }
        }

        let mut reg = self.registry.write();
        reg.plugins.retain(|p| p.id != entry.id);
        reg.plugins.push(entry.clone());
        reg.save(&self.registry_path)?;
        Ok(entry)
    }

    /// Toggle a plugin's enabled state and persist to `plugins.json`.
    pub fn set_enabled(&self, plugin_id: &str, enabled: bool) -> Result<PluginEntry> {
        let mut reg = self.registry.write();
        let entry = reg
            .plugins
            .iter_mut()
            .find(|p| p.id == plugin_id)
            .context("plugin not found")?;
        entry.enabled = enabled;
        if enabled {
            match self.host.ensure_started() {
                Ok(info) => {
                    *self.host_info.write() = Some(info);
                    self.load_entry_locked(entry);
                }
                Err(e) => {
                    entry.status = PluginStatus::Error(format!("OBS host startup failed: {e}"));
                }
            }
        } else {
            entry.status = PluginStatus::Disabled;
        }
        let cloned = entry.clone();
        reg.save(&self.registry_path)?;
        Ok(cloned)
    }

    /// Safely remove a plugin by moving its files to `<config_dir>/trash/` (never `rm`).
    pub fn remove_plugin(&self, plugin_id: &str) -> Result<PathBuf> {
        if plugin_id.is_empty() || sanitize_slug(plugin_id) != plugin_id {
            bail!("invalid plugin id: {plugin_id}");
        }
        let mut reg = self.registry.write();
        let idx = reg
            .plugins
            .iter()
            .position(|p| p.id == plugin_id)
            .context("plugin not found")?;
        reg.plugins.remove(idx);
        reg.save(&self.registry_path)?;
        drop(reg);

        let dir = self.plugins_dir.join(plugin_id);
        if dir.exists() {
            self.move_to_trash(&dir, &format!("plugin-{plugin_id}"))
        } else {
            Ok(self.config_dir.join("trash"))
        }
    }

    fn move_to_trash(&self, src: &Path, label: &str) -> Result<PathBuf> {
        let trash_dir = self.config_dir.join("trash");
        std::fs::create_dir_all(&trash_dir)?;
        let ts = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);
        let mut dst = trash_dir.join(format!("{label}-{ts}"));
        let mut suffix = 1u32;
        while dst.exists() {
            dst = trash_dir.join(format!("{label}-{ts}-{suffix}"));
            suffix = suffix.saturating_add(1);
        }
        std::fs::rename(src, &dst)
            .with_context(|| format!("move {} to {}", src.display(), dst.display()))?;
        Ok(dst)
    }

    // Convenience forwarding helpers for Engine & UI
    pub fn sync_audio_sources(&self, names: Vec<String>) {
        let _ = self.host.sync_audio_sources(names);
    }

    pub fn try_push_audio_stereo(&self, name: &str, sample_rate: u32, stereo_frames: &[[f32; 2]]) -> bool {
        self.host.try_push_audio_stereo(name, sample_rate, stereo_frames)
    }

    pub fn push_audio(&self, name: &str, sample_rate: u32, channels: u32, samples: Vec<f32>) {
        let _ = self.host.push_audio(name, sample_rate, channels, samples);
    }

    pub fn set_render_throttle(&self, target_fps: u32, paused: bool) {
        let _ = self.host.set_render_throttle(target_fps, paused);
    }

    pub fn create_source(&self, obs_id: &str, name: &str, settings: Value) -> Result<u64> {
        self.host.create_source(obs_id, name, settings)
    }

    #[allow(dead_code)]
    pub fn update_source(&self, instance_id: u64, settings: Value) -> Result<()> {
        self.host.update_source(instance_id, settings)
    }

    pub fn destroy_source(&self, instance_id: u64) {
        self.host.destroy_source(instance_id);
    }

    pub fn poll_source_frame_into(
        &self,
        instance_id: u64,
        dst: &mut Vec<u8>,
    ) -> Option<(u64, u32, u32)> {
        self.host.poll_source_frame_into(instance_id, dst)
    }

    #[allow(dead_code)]
    pub fn poll_source_frame(&self, instance_id: u64) -> Option<ObsVideoFrame> {
        self.host.poll_source_frame(instance_id)
    }

    pub fn get_properties(
        &self,
        instance_id: Option<u64>,
        obs_id: &str,
        settings: Value,
    ) -> Result<(Vec<ObsProperty>, Value)> {
        self.host.get_properties(instance_id, obs_id, settings)
    }

    pub fn property_modified(
        &self,
        instance_id: Option<u64>,
        obs_id: &str,
        property_name: &str,
        settings: Value,
    ) -> Result<(Vec<ObsProperty>, Value, bool)> {
        self.host.property_modified(instance_id, obs_id, property_name, settings)
    }

    #[allow(dead_code)]
    pub fn property_button_clicked(&self, instance_id: u64, property_name: &str) -> Result<()> {
        self.host.property_button_clicked(instance_id, property_name)
    }

    pub fn sync_frontend_state(&self, state: FrontendState) {
        let _ = self.host.sync_frontend_state(state);
    }
}

fn is_plugin_binary(path: &Path) -> bool {
    let ext = path.extension().and_then(|e| e.to_str()).unwrap_or("").to_ascii_lowercase();
    matches!(ext.as_str(), "so" | "dll" | "dylib" | "plugin")
}

fn is_archive(path: &Path) -> bool {
    let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("").to_ascii_lowercase();
    name.ends_with(".zip") || name.ends_with(".tar.gz") || name.ends_with(".tgz")
}

fn plugin_stem_from_path(path: &Path) -> String {
    let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("obs-plugin");
    for suffix in [".tar.gz", ".tgz", ".zip", ".plugin", ".so", ".dll", ".dylib"] {
        if let Some(stripped) = name.strip_suffix(suffix) {
            return stripped.to_string();
        }
    }
    name.to_string()
}

fn sanitize_slug(raw: &str) -> String {
    let mut s: String = raw
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() || c == '-' || c == '_' { c.to_ascii_lowercase() } else { '-' })
        .collect();
    while s.contains("--") {
        s = s.replace("--", "-");
    }
    let trimmed = s.trim_matches('-').to_string();
    if trimmed.is_empty() { "obs-plugin".into() } else { trimmed }
}

fn humanize_name(raw: &str) -> String {
    raw.replace(['-', '_'], " ")
}

fn find_sibling_data_dir(bin_path: &Path) -> Option<PathBuf> {
    let parent = bin_path.parent()?;
    [
        parent.join("data"),
        parent.parent().map(|p| p.join("data")).unwrap_or_default(),
        parent
            .parent()
            .and_then(|p| p.parent())
            .map(|p| p.join("data"))
            .unwrap_or_default(),
    ]
    .into_iter()
    .find(|candidate| candidate.is_dir())
}

fn detect_plugin_layout(root: &Path) -> Result<(PathBuf, PathBuf)> {
    let mut binaries = Vec::new();
    let mut data_dirs = Vec::new();
    collect_layout(root, 0, &mut binaries, &mut data_dirs);
    // Prefer binaries inside `bin/64bit/` when multiple exist.
    binaries.sort_by_key(|p| {
        let s = p.to_string_lossy();
        if s.contains("bin/64bit") || s.contains("bin\\64bit") {
            0
        } else if s.contains("bin/") || s.contains("bin\\") {
            1
        } else {
            2
        }
    });
    let bin = binaries.into_iter().next().context("no .so/.dll/.dylib/.plugin binary found")?;
    let data = data_dirs.into_iter().next().unwrap_or_else(|| root.join("data"));
    let _ = std::fs::create_dir_all(&data);
    Ok((bin, data))
}

fn collect_layout(dir: &Path, depth: usize, binaries: &mut Vec<PathBuf>, data_dirs: &mut Vec<PathBuf>) {
    if depth > 5 {
        return;
    }
    let Ok(rd) = std::fs::read_dir(dir) else { return };
    for entry in rd.flatten() {
        let p = entry.path();
        if p.is_dir() {
            if p.extension().and_then(|e| e.to_str()).is_some_and(|e| e.eq_ignore_ascii_case("plugin")) {
                binaries.push(p.clone());
                let res = p.join("Contents").join("Resources");
                if res.is_dir() {
                    data_dirs.push(res);
                }
            } else if p.file_name().and_then(|n| n.to_str()) == Some("data") {
                data_dirs.push(p.clone());
            } else {
                collect_layout(&p, depth + 1, binaries, data_dirs);
            }
        } else if is_plugin_binary(&p) {
            binaries.push(p);
        }
    }
}

fn copy_dir_recursive(src: &Path, dst: &Path) -> Result<()> {
    std::fs::create_dir_all(dst)?;
    for entry in std::fs::read_dir(src)? {
        let entry = entry?;
        let ft = entry.file_type()?;
        if ft.is_symlink() {
            continue;
        }
        let p = entry.path();
        let target = dst.join(entry.file_name());
        if ft.is_dir() {
            copy_dir_recursive(&p, &target)?;
        } else if ft.is_file() {
            std::fs::copy(&p, &target)?;
        }
    }
    Ok(())
}

const MAX_ARCHIVE_EXTRACTED_BYTES: u64 = 512 * 1024 * 1024;
const MAX_ARCHIVE_ENTRIES: usize = 8192;

/// Validates an archive entry path so it can only resolve inside the extraction root.
/// Returns `Ok(None)` for benign root directory markers (e.g. `.` or `./`).
fn sanitize_archive_entry_path(raw: &Path) -> Result<Option<PathBuf>> {
    let raw_str = raw.to_string_lossy();
    if raw_str.contains('\0') {
        bail!("archive entry contains NUL byte");
    }
    // Reject Windows-style drive prefixes or backslash traversal segments on every OS.
    if raw_str.starts_with('/') || raw_str.starts_with('\\') {
        bail!("archive entry uses absolute path: {raw_str}");
    }
    let mut clean = PathBuf::new();
    for seg in raw_str.split(['/', '\\']) {
        if seg.is_empty() || seg == "." {
            continue;
        }
        if seg == ".." {
            bail!("archive entry escapes destination via `..`: {raw_str}");
        }
        if seg.contains(':') && clean.as_os_str().is_empty() {
            bail!("archive entry contains drive/prefix segment: {raw_str}");
        }
        clean.push(seg);
    }
    // Double-check via `std::path::Path::components()`.
    for comp in clean.components() {
        match comp {
            Component::Normal(_) => {}
            _ => bail!("archive entry contains disallowed path component: {raw_str}"),
        }
    }
    if clean.as_os_str().is_empty() {
        Ok(None)
    } else {
        Ok(Some(clean))
    }
}

fn copy_bounded<R: Read>(
    reader: &mut R,
    writer: &mut std::fs::File,
    total_bytes: &mut u64,
    limit: u64,
) -> Result<()> {
    let remaining = limit.saturating_sub(*total_bytes);
    let mut limited = reader.take(remaining.saturating_add(1));
    let copied = std::io::copy(&mut limited, writer)?;
    *total_bytes = total_bytes.saturating_add(copied);
    if *total_bytes > limit {
        bail!("archive exceeds maximum extracted size of {limit} bytes");
    }
    Ok(())
}

fn ensure_within_canonical_root(canonical_dst: &Path, target: &Path) -> Result<()> {
    let parent = target
        .parent()
        .ok_or_else(|| anyhow::anyhow!("archive target has no parent directory"))?;
    std::fs::create_dir_all(parent)?;
    let canonical_parent = std::fs::canonicalize(parent)?;
    if !canonical_parent.starts_with(canonical_dst) {
        bail!("archive entry escapes extraction directory: {}", target.display());
    }
    if let Ok(meta) = std::fs::symlink_metadata(target)
        && meta.file_type().is_symlink()
    {
        bail!("archive destination collides with symlink: {}", target.display());
    }
    Ok(())
}

fn extract_tar_gz_safe(archive: &Path, canonical_dst: &Path) -> Result<()> {
    let file = std::fs::File::open(archive)
        .with_context(|| format!("open tar.gz archive {}", archive.display()))?;
    let gz = flate2::read::GzDecoder::new(file);
    let mut tar = tar::Archive::new(gz);
    let mut total_bytes = 0u64;
    let mut entry_count = 0usize;

    for entry_res in tar.entries().context("read tar entries")? {
        entry_count += 1;
        if entry_count > MAX_ARCHIVE_ENTRIES {
            bail!("archive exceeds maximum entry count ({MAX_ARCHIVE_ENTRIES})");
        }
        let mut entry = entry_res.context("read tar entry")?;
        let entry_type = entry.header().entry_type();
        if entry_type.is_symlink() || entry_type.is_hard_link() {
            bail!("archive contains disallowed symlink or hardlink");
        }
        let raw_path = entry.path().context("read tar entry path")?.into_owned();
        let Some(rel_path) = sanitize_archive_entry_path(&raw_path)? else {
            if entry_type.is_dir() {
                continue;
            }
            bail!("archive contains file entry with empty path");
        };
        let target = canonical_dst.join(&rel_path);
        if entry_type.is_dir() {
            ensure_within_canonical_root(canonical_dst, &target)?;
            std::fs::create_dir_all(&target)?;
            let canonical_dir = std::fs::canonicalize(&target)?;
            if !canonical_dir.starts_with(canonical_dst) {
                bail!("archive directory escapes extraction root");
            }
        } else if entry_type.is_file() {
            ensure_within_canonical_root(canonical_dst, &target)?;
            let mut out = std::fs::File::create(&target)?;
            copy_bounded(&mut entry, &mut out, &mut total_bytes, MAX_ARCHIVE_EXTRACTED_BYTES)?;
            #[cfg(unix)]
            if let Ok(mode) = entry.header().mode()
                && (mode & 0o111) != 0
            {
                use std::os::unix::fs::PermissionsExt;
                let _ = std::fs::set_permissions(&target, std::fs::Permissions::from_mode(0o755));
            }
        } else {
            bail!("archive contains unsupported tar entry type: {entry_type:?}");
        }
    }
    Ok(())
}

fn extract_zip_safe(archive: &Path, canonical_dst: &Path) -> Result<()> {
    let file = std::fs::File::open(archive)
        .with_context(|| format!("open zip archive {}", archive.display()))?;
    let mut zip = zip::ZipArchive::new(file).context("parse zip archive")?;
    if zip.len() > MAX_ARCHIVE_ENTRIES {
        bail!("archive exceeds maximum entry count ({MAX_ARCHIVE_ENTRIES})");
    }
    let mut total_bytes = 0u64;

    for i in 0..zip.len() {
        let mut entry = zip.by_index(i).context("read zip entry")?;
        if entry.is_symlink() {
            bail!("archive contains disallowed symlink: {}", entry.name());
        }
        let raw_name = entry.name().to_string();
        let Some(rel_path) = sanitize_archive_entry_path(Path::new(&raw_name))? else {
            if entry.is_dir() {
                continue;
            }
            bail!("archive contains file entry with empty path");
        };
        if entry.enclosed_name().is_none() {
            bail!("archive entry failed enclosed_name check: {raw_name}");
        }
        let target = canonical_dst.join(&rel_path);
        if entry.is_dir() {
            ensure_within_canonical_root(canonical_dst, &target)?;
            std::fs::create_dir_all(&target)?;
            let canonical_dir = std::fs::canonicalize(&target)?;
            if !canonical_dir.starts_with(canonical_dst) {
                bail!("archive directory escapes extraction root");
            }
        } else {
            ensure_within_canonical_root(canonical_dst, &target)?;
            let mut out = std::fs::File::create(&target)?;
            copy_bounded(&mut entry, &mut out, &mut total_bytes, MAX_ARCHIVE_EXTRACTED_BYTES)?;
            #[cfg(unix)]
            if let Some(mode) = entry.unix_mode()
                && (mode & 0o111) != 0
            {
                use std::os::unix::fs::PermissionsExt;
                let _ = std::fs::set_permissions(&target, std::fs::Permissions::from_mode(0o755));
            }
        }
    }
    Ok(())
}

fn extract_archive_safe(archive: &Path, dst: &Path) -> Result<()> {
    std::fs::create_dir_all(dst)?;
    let canonical_dst = std::fs::canonicalize(dst).context("canonicalize extract destination")?;
    let name = archive.file_name().and_then(|n| n.to_str()).unwrap_or("").to_ascii_lowercase();
    if name.ends_with(".tar.gz") || name.ends_with(".tgz") {
        extract_tar_gz_safe(archive, &canonical_dst)
    } else if name.ends_with(".zip") {
        extract_zip_safe(archive, &canonical_dst)
    } else {
        bail!("unsupported archive: {}", archive.display())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn registry_import_toggle_and_safe_trash_remove() {
        let tmp = tempfile::tempdir().unwrap();
        let mgr = PluginManager::new(tmp.path().to_path_buf());

        // Create a synthetic OBS plugin directory layout (`bin/64bit/demo.so` + `data/locale/en-US.ini`)
        let pkg = tmp.path().join("demo-plugin");
        std::fs::create_dir_all(pkg.join("bin/64bit")).unwrap();
        std::fs::create_dir_all(pkg.join("data/locale")).unwrap();
        std::fs::write(pkg.join("bin/64bit/demo.so"), b"fake-so").unwrap();
        std::fs::write(pkg.join("data/locale/en-US.ini"), b"Demo=\"Demo\"\n").unwrap();

        let entry = mgr.import_plugin(&pkg).unwrap();
        assert_eq!(entry.id, "demo-plugin");
        assert!(Path::new(&entry.path).ends_with("bin/64bit/demo.so"));
        assert!(Path::new(&entry.data_dir).ends_with("data"));

        // Verify persisted in plugins/plugins.json
        let reloaded = PluginRegistry::load(&tmp.path().join("plugins/plugins.json"));
        assert_eq!(reloaded.plugins.len(), 1);
        assert_eq!(reloaded.plugins[0].id, "demo-plugin");

        // Disable & verify persistence
        let disabled = mgr.set_enabled("demo-plugin", false).unwrap();
        assert!(!disabled.enabled);
        assert_eq!(disabled.status, PluginStatus::Disabled);

        // Remove -> moved reversibly to `<config_dir>/trash/`, never deleted
        let trashed = mgr.remove_plugin("demo-plugin").unwrap();
        assert!(trashed.starts_with(tmp.path().join("trash")));
        assert!(trashed.join("bin/64bit/demo.so").is_file());
        assert!(mgr.plugins().is_empty());
    }

    #[test]
    fn extract_archive_safe_extracts_valid_zip_and_tar_gz() {
        use std::io::Write;
        let tmp = tempfile::tempdir().unwrap();

        // Build a valid .zip
        let zip_path = tmp.path().join("ok.zip");
        {
            let f = std::fs::File::create(&zip_path).unwrap();
            let mut zw = zip::ZipWriter::new(f);
            let opts = zip::write::SimpleFileOptions::default();
            zw.start_file("bin/64bit/demo.so", opts).unwrap();
            zw.write_all(b"zip-so").unwrap();
            zw.finish().unwrap();
        }
        let zip_dst = tmp.path().join("zip_out");
        extract_archive_safe(&zip_path, &zip_dst).unwrap();
        assert_eq!(std::fs::read(zip_dst.join("bin/64bit/demo.so")).unwrap(), b"zip-so");

        // Build a valid .tar.gz
        let tgz_path = tmp.path().join("ok.tar.gz");
        {
            let f = std::fs::File::create(&tgz_path).unwrap();
            let gz = flate2::write::GzEncoder::new(f, flate2::Compression::fast());
            let mut tb = tar::Builder::new(gz);
            let payload = b"tar-so";
            let mut hdr = tar::Header::new_gnu();
            hdr.set_size(payload.len() as u64);
            hdr.set_mode(0o644);
            hdr.set_cksum();
            tb.append_data(&mut hdr, "bin/64bit/demo.so", &payload[..]).unwrap();
            tb.finish().unwrap();
        }
        let tgz_dst = tmp.path().join("tgz_out");
        extract_archive_safe(&tgz_path, &tgz_dst).unwrap();
        assert_eq!(std::fs::read(tgz_dst.join("bin/64bit/demo.so")).unwrap(), b"tar-so");
    }

    #[test]
    fn extract_archive_safe_rejects_zip_traversal_and_symlinks() {
        use std::io::Write;
        let tmp = tempfile::tempdir().unwrap();

        // 1. Zip-Slip (`../escape.txt`)
        let evil_zip = tmp.path().join("slip.zip");
        {
            let f = std::fs::File::create(&evil_zip).unwrap();
            let mut zw = zip::ZipWriter::new(f);
            let opts = zip::write::SimpleFileOptions::default();
            zw.start_file("../escape.txt", opts).unwrap();
            zw.write_all(b"pwned").unwrap();
            zw.finish().unwrap();
        }
        let dst = tmp.path().join("out_slip");
        assert!(extract_archive_safe(&evil_zip, &dst).is_err());
        assert!(!tmp.path().join("escape.txt").exists());

        // 2. Zip symlink entry (`S_IFLNK`)
        let sym_zip = tmp.path().join("sym.zip");
        {
            let f = std::fs::File::create(&sym_zip).unwrap();
            let mut zw = zip::ZipWriter::new(f);
            let opts = zip::write::SimpleFileOptions::default();
            zw.add_symlink("link.so", "/etc/passwd", opts).unwrap();
            zw.finish().unwrap();
        }
        let sym_dst = tmp.path().join("out_sym");
        assert!(extract_archive_safe(&sym_zip, &sym_dst).is_err());
        assert!(!sym_dst.join("link.so").exists());
    }

    #[test]
    fn extract_archive_safe_rejects_tar_traversal_and_symlinks() {
        let tmp = tempfile::tempdir().unwrap();

        // 1. Tar-Slip (`../escape.txt` written directly into the raw header bytes)
        let evil_tgz = tmp.path().join("slip.tar.gz");
        {
            let f = std::fs::File::create(&evil_tgz).unwrap();
            let gz = flate2::write::GzEncoder::new(f, flate2::Compression::fast());
            let mut tb = tar::Builder::new(gz);
            let payload = b"pwned";
            let mut hdr = tar::Header::new_gnu();
            hdr.as_gnu_mut().unwrap().name[..13].copy_from_slice(b"../escape.txt");
            hdr.set_size(payload.len() as u64);
            hdr.set_mode(0o644);
            hdr.set_entry_type(tar::EntryType::Regular);
            hdr.set_cksum();
            tb.append(&hdr, &payload[..]).unwrap();
            tb.finish().unwrap();
        }
        let dst = tmp.path().join("out_tar_slip");
        assert!(extract_archive_safe(&evil_tgz, &dst).is_err());
        assert!(!tmp.path().join("escape.txt").exists());

        // 2. Tar symlink entry
        let sym_tgz = tmp.path().join("sym.tar.gz");
        {
            let f = std::fs::File::create(&sym_tgz).unwrap();
            let gz = flate2::write::GzEncoder::new(f, flate2::Compression::fast());
            let mut tb = tar::Builder::new(gz);
            let mut hdr = tar::Header::new_gnu();
            hdr.set_entry_type(tar::EntryType::Symlink);
            hdr.set_size(0);
            hdr.set_mode(0o777);
            tb.append_link(&mut hdr, "evil_link", "/etc/passwd").unwrap();
            tb.finish().unwrap();
        }
        let sym_dst = tmp.path().join("out_tar_sym");
        assert!(extract_archive_safe(&sym_tgz, &sym_dst).is_err());
        assert!(!sym_dst.join("evil_link").exists());
    }

    #[test]
    fn remove_plugin_rejects_invalid_and_traversal_ids() {
        let tmp = tempfile::tempdir().unwrap();
        let mgr = PluginManager::new(tmp.path().to_path_buf());

        // Create an outside directory that a traversal id like `../outside` would target.
        let outside = tmp.path().join("outside");
        std::fs::create_dir_all(&outside).unwrap();
        std::fs::write(outside.join("keep.txt"), b"important").unwrap();

        // Tamper with registry to contain a traversal plugin id.
        {
            let mut reg = mgr.registry.write();
            reg.plugins.push(PluginEntry {
                id: "../outside".into(),
                name: "Evil".into(),
                version: String::new(),
                path: outside.join("evil.so").to_string_lossy().into_owned(),
                data_dir: outside.to_string_lossy().into_owned(),
                kind: PluginKind::ObsNative,
                enabled: true,
                status: PluginStatus::Pending,
                api_version: String::new(),
                registered_items: Vec::new(),
                logs: Vec::new(),
            });
            reg.save(&mgr.registry_path).unwrap();
        }

        for bad_id in ["", "..", "../outside", "a/b", "a\\b", "UpperCase", "--leading"] {
            assert!(mgr.remove_plugin(bad_id).is_err(), "expected rejection for {bad_id:?}");
        }
        assert!(outside.join("keep.txt").is_file(), "outside directory must remain untouched");
    }

    #[cfg(unix)]
    #[test]
    fn copy_dir_recursive_skips_symlinks() {
        use std::os::unix::fs::symlink;

        let tmp = tempfile::tempdir().unwrap();
        let secret = tmp.path().join("host_secret.txt");
        std::fs::write(&secret, b"do-not-copy").unwrap();

        let src = tmp.path().join("src_pkg");
        std::fs::create_dir_all(src.join("sub")).unwrap();
        std::fs::write(src.join("sub/ok.txt"), b"ok").unwrap();
        symlink(&secret, src.join("exfil.txt")).unwrap();
        symlink(&src, src.join("loop_dir")).unwrap();

        let dst = tmp.path().join("dst_pkg");
        copy_dir_recursive(&src, &dst).unwrap();

        assert_eq!(std::fs::read(dst.join("sub/ok.txt")).unwrap(), b"ok");
        assert!(!dst.join("exfil.txt").exists(), "file symlink must be skipped");
        assert!(!dst.join("loop_dir").exists(), "directory symlink loop must be skipped");
    }
}
