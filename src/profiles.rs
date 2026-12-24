//! Gestión de Perfiles (`profiles/<slug>.json`), Colecciones de Escenas
//! (`collections/<slug>.json`), migración segura y comprobador de archivos faltantes.

use crate::config::{
    AudioChannelTarget, AudioFilterKind, AudioSettings, Config, Destination, MouseBinding,
    OutputSettings, Scene, SourceKind, TransitionKind, TransitionSettings, TwitchAccount,
    UiSettings, VerticalSettings, VideoSettings, YouTubeAccount, YouTubeClient,
};
use crate::i18n::tr;
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::io::Write;
use std::path::{Path, PathBuf};

pub const DEFAULT_SLOT: &str = "Default";

/// Entrada enumerada de un perfil o colección en disco.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NamedSlot {
    pub slug: String,
    pub name: String,
    pub path: PathBuf,
}

/// Configuración global guardada en `config.json` (preferencias de app + punteros activos).
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct GlobalConfigFile {
    pub active_profile: String,
    pub active_collection: String,
    pub ui: UiSettings,
    pub mouse_buttons: Vec<MouseBinding>,
    pub hide_notifications: bool,
    pub check_updates: bool,
    pub last_version: String,
}

impl Default for GlobalConfigFile {
    fn default() -> Self {
        Self {
            active_profile: DEFAULT_SLOT.into(),
            active_collection: DEFAULT_SLOT.into(),
            ui: UiSettings::default(),
            mouse_buttons: Vec::new(),
            hide_notifications: true,
            check_updates: true,
            last_version: env!("CARGO_PKG_VERSION").into(),
        }
    }
}

impl GlobalConfigFile {
    pub fn from_config(cfg: &Config) -> Self {
        Self {
            active_profile: slugify(&cfg.active_profile),
            active_collection: slugify(&cfg.active_collection),
            ui: cfg.ui.clone(),
            mouse_buttons: cfg.mouse_buttons.clone(),
            hide_notifications: cfg.hide_notifications,
            check_updates: cfg.check_updates,
            last_version: cfg.last_version.clone(),
        }
    }
}

/// Datos de un Perfil (`profiles/<slug>.json`): vídeo, vertical, salida, audio,
/// destinos y cuentas conectadas.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ProfileData {
    pub name: String,
    pub video: VideoSettings,
    pub vertical: VerticalSettings,
    pub output: OutputSettings,
    pub audio: AudioSettings,
    pub destinations: Vec<Destination>,
    pub twitch: Option<TwitchAccount>,
    pub youtube: Option<YouTubeAccount>,
    pub youtube_client: YouTubeClient,
}

impl Default for ProfileData {
    fn default() -> Self {
        let cfg = Config::default();
        Self::from_config(&cfg, DEFAULT_SLOT.into())
    }
}

impl ProfileData {
    pub fn from_config(cfg: &Config, name: String) -> Self {
        Self {
            name,
            video: cfg.video.clone(),
            vertical: cfg.vertical.clone(),
            output: cfg.output.clone(),
            audio: cfg.audio.clone(),
            destinations: cfg.destinations.clone(),
            twitch: cfg.twitch.clone(),
            youtube: cfg.youtube.clone(),
            youtube_client: cfg.youtube_client.clone(),
        }
    }

    pub fn apply_to(&self, cfg: &mut Config) {
        cfg.video = self.video.clone();
        cfg.vertical = self.vertical.clone();
        cfg.output = self.output.clone();
        cfg.audio = self.audio.clone();
        cfg.destinations = self.destinations.clone();
        cfg.twitch = self.twitch.clone();
        cfg.youtube = self.youtube.clone();
        cfg.youtube_client = self.youtube_client.clone();
    }

    /// Devuelve una copia con todos los secretos redactados (claves de emisión,
    /// tokens OAuth y secreto de cliente de Google vacíos) para exportación segura.
    pub fn redacted(&self) -> Self {
        let mut out = self.clone();
        for d in &mut out.destinations {
            d.key.clear();
        }
        if let Some(t) = &mut out.twitch {
            t.access_token.clear();
            t.refresh_token.clear();
        }
        if let Some(y) = &mut out.youtube {
            y.access_token.clear();
            y.refresh_token.clear();
        }
        out.youtube_client.secret.clear();
        out
    }
}

/// Datos de una Colección de Escenas (`collections/<slug>.json`): escenas,
/// escena activa y transición global.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct SceneCollectionData {
    pub name: String,
    pub scenes: Vec<Scene>,
    pub active_scene: u64,
    pub transition: TransitionSettings,
}

impl Default for SceneCollectionData {
    fn default() -> Self {
        let cfg = Config::default();
        Self::from_config(&cfg, DEFAULT_SLOT.into())
    }
}

impl SceneCollectionData {
    pub fn from_config(cfg: &Config, name: String) -> Self {
        Self {
            name,
            scenes: cfg.scenes.clone(),
            active_scene: cfg.active_scene,
            transition: cfg.transition.clone(),
        }
    }

    pub fn apply_to(&self, cfg: &mut Config) {
        cfg.scenes = self.scenes.clone();
        cfg.active_scene = self.active_scene;
        cfg.transition = self.transition.clone();
    }
}

// ----- Rutas y helpers de disco -----

pub fn config_dir() -> PathBuf {
    Config::path()
        .parent()
        .map(Path::to_path_buf)
        .unwrap_or_else(|| PathBuf::from("."))
}

pub fn profiles_dir() -> PathBuf {
    config_dir().join("profiles")
}

pub fn collections_dir() -> PathBuf {
    config_dir().join("collections")
}

pub fn backups_dir() -> PathBuf {
    config_dir().join("backups")
}

pub fn trash_dir() -> PathBuf {
    config_dir().join("trash")
}

pub fn profile_path(slug: &str) -> PathBuf {
    profiles_dir().join(format!("{}.json", slugify(slug)))
}

pub fn collection_path(slug: &str) -> PathBuf {
    collections_dir().join(format!("{}.json", slugify(slug)))
}

/// Convierte un nombre humano en un slug seguro para nombre de archivo.
/// Conserva `Default` intacto para que `profiles/Default.json` y
/// `collections/Default.json` sean limpios y predecibles.
pub fn slugify(name: &str) -> String {
    let trimmed = name.trim();
    if trimmed.is_empty() || trimmed.eq_ignore_ascii_case(DEFAULT_SLOT) {
        return DEFAULT_SLOT.into();
    }
    let mut out = String::with_capacity(trimmed.len());
    let mut last_sep = false;
    for ch in trimmed.chars() {
        if ch.is_ascii_alphanumeric() || ch == '-' || ch == '_' {
            out.push(ch);
            last_sep = false;
        } else if (ch.is_whitespace() || ch == '.' || ch == '/' || ch == '\\')
            && !out.is_empty()
            && !last_sep
        {
            out.push('_');
            last_sep = true;
        }
    }
    let out = out.trim_matches(|c| c == '_' || c == '-').to_string();
    if out.is_empty() {
        DEFAULT_SLOT.into()
    } else {
        out
    }
}

/// Elige un slug único dentro de `dir`, añadiendo `-2`, `-3`… si ya existe.
fn unique_slug(dir: &Path, desired_name: &str) -> String {
    let base = slugify(desired_name);
    if !dir.join(format!("{base}.json")).exists() {
        return base;
    }
    for n in 2..10_000 {
        let candidate = format!("{base}-{n}");
        if !dir.join(format!("{candidate}.json")).exists() {
            return candidate;
        }
    }
    format!("{base}-{}", chrono::Local::now().format("%Y%m%d%H%M%S"))
}

/// Escritura atómica con permisos 0600 en Unix.
pub fn write_bytes_atomic_0600(path: &Path, data: &[u8]) -> std::io::Result<()> {
    #[cfg(unix)]
    use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};

    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let tmp = path.with_extension("json.tmp");
    let mut opts = std::fs::OpenOptions::new();
    opts.write(true).create(true).truncate(true);
    #[cfg(unix)]
    opts.mode(0o600);
    let mut file = opts.open(&tmp)?;
    #[cfg(unix)]
    let _ = file.set_permissions(std::fs::Permissions::from_mode(0o600));
    file.write_all(data)?;
    file.sync_all()?;
    std::fs::rename(&tmp, path)?;
    Ok(())
}

pub fn write_json_atomic_0600<T: Serialize>(path: &Path, value: &T) -> std::io::Result<()> {
    let data = serde_json::to_vec_pretty(value).map_err(std::io::Error::other)?;
    write_bytes_atomic_0600(path, &data)
}

/// Mueve un archivo a `<config_dir>/trash/<kind>-<slug>-<timestamp>.json`
/// de forma reversible (nunca borra con `remove_file`).
fn move_to_trash(kind: &str, slug: &str, path: &Path) -> Result<PathBuf, String> {
    let dir = trash_dir();
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    let stamp = chrono::Local::now().format("%Y%m%d-%H%M%S");
    let mut dest = dir.join(format!("{kind}-{slug}-{stamp}.json"));
    let mut idx = 2u32;
    while dest.exists() {
        dest = dir.join(format!("{kind}-{slug}-{stamp}-{idx}.json"));
        idx += 1;
    }
    std::fs::rename(path, &dest).map_err(|e| e.to_string())?;
    Ok(dest)
}

/// Crea una copia de seguridad automática de `config.json` en `backups/` antes
/// de la migración inicial al formato dividido.
pub fn backup_legacy_config(config_path: &Path) -> std::io::Result<PathBuf> {
    let dir = backups_dir();
    std::fs::create_dir_all(&dir)?;
    let stamp = chrono::Local::now().format("%Y%m%d-%H%M%S");
    let mut dest = dir.join(format!("config.json.pre-split-{stamp}.bak"));
    let mut idx = 2u32;
    while dest.exists() {
        dest = dir.join(format!("config.json.pre-split-{stamp}-{idx}.bak"));
        idx += 1;
    }
    let bytes = std::fs::read(config_path)?;
    write_bytes_atomic_0600(&dest, &bytes)?;
    Ok(dest)
}

// ----- Enumeración y CRUD de Perfiles -----

pub fn list_profiles() -> Vec<NamedSlot> {
    list_slots(&profiles_dir(), |bytes, slug| {
        serde_json::from_slice::<ProfileData>(bytes)
            .ok()
            .map(|p| if p.name.trim().is_empty() { slug.to_string() } else { p.name })
            .unwrap_or_else(|| slug.to_string())
    })
}

pub fn profile_display_name(slug: &str) -> String {
    let s = slugify(slug);
    let path = profile_path(&s);
    if let Ok(bytes) = std::fs::read(&path)
        && let Ok(p) = serde_json::from_slice::<ProfileData>(&bytes)
        && !p.name.trim().is_empty()
    {
        return p.name;
    }
    s
}

pub fn load_profile(slug: &str) -> Result<ProfileData, String> {
    let path = profile_path(slug);
    let bytes = std::fs::read(&path).map_err(|e| e.to_string())?;
    let mut data: ProfileData = serde_json::from_slice(&bytes).map_err(|e| e.to_string())?;
    if data.name.trim().is_empty() {
        data.name = slugify(slug);
    }
    Ok(data)
}

pub fn create_profile(name: &str) -> Result<(String, ProfileData), String> {
    let clean = name.trim();
    if clean.is_empty() {
        return Err(tr("El nombre del perfil no puede estar vacío.", "Profile name cannot be empty.").into());
    }
    let dir = profiles_dir();
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    let slug = unique_slug(&dir, clean);
    let data = ProfileData { name: clean.to_string(), ..ProfileData::default() };
    write_json_atomic_0600(&dir.join(format!("{slug}.json")), &data).map_err(|e| e.to_string())?;
    Ok((slug, data))
}

pub fn duplicate_profile(cfg: &Config, new_name: &str) -> Result<(String, ProfileData), String> {
    let clean = new_name.trim();
    if clean.is_empty() {
        return Err(tr("El nombre del perfil no puede estar vacío.", "Profile name cannot be empty.").into());
    }
    let dir = profiles_dir();
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    let slug = unique_slug(&dir, clean);
    let data = ProfileData::from_config(cfg, clean.to_string());
    // Al guardar en disco, redactamos los secretos en el archivo; el invocador
    // aplicará y guardará con `cfg.save()` para copiarlos al almacén del sistema.
    write_json_atomic_0600(&dir.join(format!("{slug}.json")), &data.redacted())
        .map_err(|e| e.to_string())?;
    Ok((slug, data))
}

pub fn rename_profile(old_slug: &str, new_name: &str, cfg: &mut Config) -> Result<String, String> {
    let clean = new_name.trim();
    if clean.is_empty() {
        return Err(tr("El nombre del perfil no puede estar vacío.", "Profile name cannot be empty.").into());
    }
    let old = slugify(old_slug);
    let old_path = profile_path(&old);
    let dir = profiles_dir();
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    let desired = slugify(clean);
    let new_slug = if desired == old { old.clone() } else { unique_slug(&dir, clean) };
    let new_path = dir.join(format!("{new_slug}.json"));
    if old_path.exists() && old_path != new_path {
        std::fs::rename(&old_path, &new_path).map_err(|e| e.to_string())?;
    }
    cfg.active_profile = new_slug.clone();
    cfg.active_profile_name = clean.to_string();
    cfg.save().map_err(|e| e.to_string())?;
    if new_slug != old {
        Config::prune_profile_secrets(&old);
    }
    Ok(new_slug)
}

pub fn remove_profile(slug: &str) -> Result<PathBuf, String> {
    let all = list_profiles();
    if all.len() <= 1 {
        return Err(tr("Debe quedar al menos un perfil.", "At least one profile must remain.").into());
    }
    let target = slugify(slug);
    let path = profile_path(&target);
    if !path.exists() {
        return Err(tr("El perfil no existe.", "Profile does not exist.").into());
    }
    move_to_trash("profile", &target, &path)
}

/// Exporta el perfil activo a `dest`. Por defecto (`include_secrets = false`)
/// redacta todas las claves de emisión, tokens OAuth y secreto de cliente.
pub fn export_profile(cfg: &Config, dest: &Path, include_secrets: bool) -> Result<(), String> {
    let name = if cfg.active_profile_name.trim().is_empty() {
        profile_display_name(&cfg.active_profile)
    } else {
        cfg.active_profile_name.clone()
    };
    let mut data = ProfileData::from_config(cfg, name);
    if !include_secrets {
        data = data.redacted();
    }
    write_json_atomic_0600(dest, &data).map_err(|e| e.to_string())
}

pub fn import_profile(src: &Path) -> Result<(String, ProfileData), String> {
    let bytes = std::fs::read(src).map_err(|e| e.to_string())?;
    let mut data: ProfileData = serde_json::from_slice(&bytes).map_err(|e| {
        trf!("El archivo no es un perfil válido: {e}", "File is not a valid profile: {e}")
    })?;
    if data.name.trim().is_empty() {
        data.name = src
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or("Imported")
            .to_string();
    }
    let dir = profiles_dir();
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    let slug = unique_slug(&dir, &data.name);
    write_json_atomic_0600(&dir.join(format!("{slug}.json")), &data.redacted())
        .map_err(|e| e.to_string())?;
    Ok((slug, data))
}

// ----- Enumeración y CRUD de Colecciones de Escenas -----

pub fn list_collections() -> Vec<NamedSlot> {
    list_slots(&collections_dir(), |bytes, slug| {
        serde_json::from_slice::<SceneCollectionData>(bytes)
            .ok()
            .map(|c| if c.name.trim().is_empty() { slug.to_string() } else { c.name })
            .unwrap_or_else(|| slug.to_string())
    })
}

pub fn collection_display_name(slug: &str) -> String {
    let s = slugify(slug);
    let path = collection_path(&s);
    if let Ok(bytes) = std::fs::read(&path)
        && let Ok(c) = serde_json::from_slice::<SceneCollectionData>(&bytes)
        && !c.name.trim().is_empty()
    {
        return c.name;
    }
    s
}

pub fn load_collection(slug: &str) -> Result<SceneCollectionData, String> {
    let path = collection_path(slug);
    let bytes = std::fs::read(&path).map_err(|e| e.to_string())?;
    let mut data: SceneCollectionData = serde_json::from_slice(&bytes).map_err(|e| e.to_string())?;
    if data.name.trim().is_empty() {
        data.name = slugify(slug);
    }
    Ok(data)
}

pub fn create_collection(name: &str) -> Result<(String, SceneCollectionData), String> {
    let clean = name.trim();
    if clean.is_empty() {
        return Err(tr("El nombre de la colección no puede estar vacío.", "Collection name cannot be empty.").into());
    }
    let dir = collections_dir();
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    let slug = unique_slug(&dir, clean);
    let data = SceneCollectionData { name: clean.to_string(), ..SceneCollectionData::default() };
    write_json_atomic_0600(&dir.join(format!("{slug}.json")), &data).map_err(|e| e.to_string())?;
    Ok((slug, data))
}

pub fn duplicate_collection(cfg: &Config, new_name: &str) -> Result<(String, SceneCollectionData), String> {
    let clean = new_name.trim();
    if clean.is_empty() {
        return Err(tr("El nombre de la colección no puede estar vacío.", "Collection name cannot be empty.").into());
    }
    let dir = collections_dir();
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    let slug = unique_slug(&dir, clean);
    let data = SceneCollectionData::from_config(cfg, clean.to_string());
    write_json_atomic_0600(&dir.join(format!("{slug}.json")), &data).map_err(|e| e.to_string())?;
    Ok((slug, data))
}

pub fn rename_collection(old_slug: &str, new_name: &str, cfg: &mut Config) -> Result<String, String> {
    let clean = new_name.trim();
    if clean.is_empty() {
        return Err(tr("El nombre de la colección no puede estar vacío.", "Collection name cannot be empty.").into());
    }
    let old = slugify(old_slug);
    let old_path = collection_path(&old);
    let dir = collections_dir();
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    let desired = slugify(clean);
    let new_slug = if desired == old { old.clone() } else { unique_slug(&dir, clean) };
    let new_path = dir.join(format!("{new_slug}.json"));
    if old_path.exists() && old_path != new_path {
        std::fs::rename(&old_path, &new_path).map_err(|e| e.to_string())?;
    }
    cfg.active_collection = new_slug.clone();
    cfg.active_collection_name = clean.to_string();
    cfg.save().map_err(|e| e.to_string())?;
    Ok(new_slug)
}

pub fn remove_collection(slug: &str) -> Result<PathBuf, String> {
    let all = list_collections();
    if all.len() <= 1 {
        return Err(tr("Debe quedar al menos una colección de escenas.", "At least one scene collection must remain.").into());
    }
    let target = slugify(slug);
    let path = collection_path(&target);
    if !path.exists() {
        return Err(tr("La colección de escenas no existe.", "Scene collection does not exist.").into());
    }
    move_to_trash("collection", &target, &path)
}

pub fn export_collection(cfg: &Config, dest: &Path) -> Result<(), String> {
    let name = if cfg.active_collection_name.trim().is_empty() {
        collection_display_name(&cfg.active_collection)
    } else {
        cfg.active_collection_name.clone()
    };
    let data = SceneCollectionData::from_config(cfg, name);
    write_json_atomic_0600(dest, &data).map_err(|e| e.to_string())
}

pub fn import_collection(src: &Path) -> Result<(String, SceneCollectionData), String> {
    let bytes = std::fs::read(src).map_err(|e| e.to_string())?;
    let mut data: SceneCollectionData = serde_json::from_slice(&bytes).map_err(|e| {
        trf!("El archivo no es una colección válida: {e}", "File is not a valid scene collection: {e}")
    })?;
    if data.name.trim().is_empty() {
        data.name = src
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or("Imported")
            .to_string();
    }
    let dir = collections_dir();
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    let slug = unique_slug(&dir, &data.name);
    write_json_atomic_0600(&dir.join(format!("{slug}.json")), &data).map_err(|e| e.to_string())?;
    Ok((slug, data))
}

fn list_slots(dir: &Path, read_name: impl Fn(&[u8], &str) -> String) -> Vec<NamedSlot> {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for entry in entries.flatten() {
        let path = entry.path();
        if path.extension().and_then(|e| e.to_str()) != Some("json") {
            continue;
        }
        let Some(slug) = path.file_stem().and_then(|s| s.to_str()).map(String::from) else {
            continue;
        };
        let name = std::fs::read(&path)
            .map(|bytes| read_name(&bytes, &slug))
            .unwrap_or_else(|_| slug.clone());
        out.push(NamedSlot { slug, name, path });
    }
    out.sort_by(|a, b| {
        let a_def = a.slug == DEFAULT_SLOT;
        let b_def = b.slug == DEFAULT_SLOT;
        b_def.cmp(&a_def).then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
    });
    out
}

// ----- Comprobador de Archivos Faltantes (Check for Missing Files) -----

/// Ubicación exacta de una ruta de archivo dentro de la colección activa.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum MissingFileTarget {
    SourceImage { scene_id: u64, source_id: u64 },
    SourceVideo { scene_id: u64, source_id: u64 },
    SourceLocalBrowser { scene_id: u64, source_id: u64 },
    SourceSlideShow { scene_id: u64, source_id: u64, index: usize },
    SourceTextFile { scene_id: u64, source_id: u64 },
    GlobalLumaMask,
    GlobalStingerVideo,
    SceneLumaMask { scene_id: u64 },
    SceneStingerVideo { scene_id: u64 },
    AudioFilterVst2 { channel: AudioChannelTarget, filter_id: u64 },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MissingFileEntry {
    pub target: MissingFileTarget,
    pub scene_name: String,
    pub source_name: String,
    pub kind_label: &'static str,
    pub path: String,
}

fn expand_local_path(raw: &str) -> Option<PathBuf> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    if let Some(rest) = trimmed.strip_prefix("file://") {
        return Some(PathBuf::from(rest));
    }
    if let Some(rest) = trimmed.strip_prefix("~/") {
        return dirs::home_dir().map(|h| h.join(rest));
    }
    Some(PathBuf::from(trimmed))
}

fn is_local_browser_url(raw: &str) -> bool {
    let t = raw.trim();
    t.starts_with('/') || t.starts_with("~/") || t.starts_with("file://")
}

fn is_missing(raw: &str) -> bool {
    let Some(path) = expand_local_path(raw) else {
        return false;
    };
    !path.is_file()
}

/// Escanea todas las rutas de archivo de la colección activa y devuelve las que no existen.
pub fn find_missing_files(cfg: &Config) -> Vec<MissingFileEntry> {
    let mut missing = Vec::new();
    let global_label = tr("Transición global", "Global Transition").to_string();

    match &cfg.transition.kind {
        TransitionKind::LumaWipe { mask_path, .. } if is_missing(mask_path) => {
            missing.push(MissingFileEntry {
                target: MissingFileTarget::GlobalLumaMask,
                scene_name: global_label.clone(),
                source_name: tr("Máscara Luma", "Luma Wipe Mask").into(),
                kind_label: tr("Transición", "Transition"),
                path: mask_path.clone(),
            });
        }
        TransitionKind::Stinger { video_path, .. } if is_missing(video_path) => {
            missing.push(MissingFileEntry {
                target: MissingFileTarget::GlobalStingerVideo,
                scene_name: global_label.clone(),
                source_name: tr("Vídeo Stinger", "Stinger Video").into(),
                kind_label: tr("Transición", "Transition"),
                path: video_path.clone(),
            });
        }
        _ => {}
    }

    for scene in &cfg.scenes {
        if let Some(ov) = &scene.transition_override {
            match &ov.kind {
                TransitionKind::LumaWipe { mask_path, .. } if is_missing(mask_path) => {
                    missing.push(MissingFileEntry {
                        target: MissingFileTarget::SceneLumaMask { scene_id: scene.id },
                        scene_name: scene.name.clone(),
                        source_name: tr("Máscara Luma (escena)", "Luma Wipe Mask (scene)").into(),
                        kind_label: tr("Transición", "Transition"),
                        path: mask_path.clone(),
                    });
                }
                TransitionKind::Stinger { video_path, .. } if is_missing(video_path) => {
                    missing.push(MissingFileEntry {
                        target: MissingFileTarget::SceneStingerVideo { scene_id: scene.id },
                        scene_name: scene.name.clone(),
                        source_name: tr("Vídeo Stinger (escena)", "Stinger Video (scene)").into(),
                        kind_label: tr("Transición", "Transition"),
                        path: video_path.clone(),
                    });
                }
                _ => {}
            }
        }

        for source in &scene.sources {
            match &source.kind {
                SourceKind::Image { path } if is_missing(path) => {
                    missing.push(MissingFileEntry {
                        target: MissingFileTarget::SourceImage { scene_id: scene.id, source_id: source.id },
                        scene_name: scene.name.clone(),
                        source_name: source.name.clone(),
                        kind_label: tr("Imagen", "Image"),
                        path: path.clone(),
                    });
                }
                SourceKind::Video { path, .. }
                    if !platform::media::is_network_url(path) && is_missing(path) =>
                {
                    missing.push(MissingFileEntry {
                        target: MissingFileTarget::SourceVideo { scene_id: scene.id, source_id: source.id },
                        scene_name: scene.name.clone(),
                        source_name: source.name.clone(),
                        kind_label: tr("Vídeo", "Video"),
                        path: path.clone(),
                    });
                }
                SourceKind::Browser(b) if is_local_browser_url(&b.url) && is_missing(&b.url) => {
                    missing.push(MissingFileEntry {
                        target: MissingFileTarget::SourceLocalBrowser { scene_id: scene.id, source_id: source.id },
                        scene_name: scene.name.clone(),
                        source_name: source.name.clone(),
                        kind_label: tr("Navegador local", "Local Browser"),
                        path: b.url.clone(),
                    });
                }
                SourceKind::ImageSlideShow(cfg) => {
                    for (idx, p) in cfg.paths.iter().enumerate() {
                        if let Some(expanded) = expand_local_path(p)
                            && !expanded.exists()
                        {
                            missing.push(MissingFileEntry {
                                target: MissingFileTarget::SourceSlideShow {
                                    scene_id: scene.id,
                                    source_id: source.id,
                                    index: idx,
                                },
                                scene_name: scene.name.clone(),
                                source_name: source.name.clone(),
                                kind_label: tr("Presentación", "Slide Show"),
                                path: p.clone(),
                            });
                        }
                    }
                }
                SourceKind::Text { .. }
                    if source.text_style.read_from_file
                        && source.text_style.file_path.as_deref().is_some_and(is_missing) =>
                {
                    if let Some(fp) = &source.text_style.file_path {
                        missing.push(MissingFileEntry {
                            target: MissingFileTarget::SourceTextFile { scene_id: scene.id, source_id: source.id },
                            scene_name: scene.name.clone(),
                            source_name: source.name.clone(),
                            kind_label: tr("Texto (archivo)", "Text (file)"),
                            path: fp.clone(),
                        });
                    }
                }
                _ => {}
            }
        }
    }

    for (channel, filters) in [
        (AudioChannelTarget::Mic, &cfg.audio.mic_filters),
        (AudioChannelTarget::System, &cfg.audio.system_filters),
    ] {
        for f in filters {
            if let AudioFilterKind::Vst2 { path, .. } = &f.kind
                && is_missing(path)
            {
                missing.push(MissingFileEntry {
                    target: MissingFileTarget::AudioFilterVst2 { channel, filter_id: f.id },
                    scene_name: channel.label().into(),
                    source_name: f.name.clone(),
                    kind_label: tr("VST 2.x", "VST 2.x"),
                    path: path.clone(),
                });
            }
        }
    }

    missing
}

/// Actualiza la ruta de un archivo faltante en `cfg`.
pub fn set_missing_file_path(cfg: &mut Config, target: &MissingFileTarget, new_path: String) -> bool {
    match target {
        MissingFileTarget::GlobalLumaMask => {
            if let TransitionKind::LumaWipe { mask_path, .. } = &mut cfg.transition.kind {
                *mask_path = new_path;
                return true;
            }
            false
        }
        MissingFileTarget::GlobalStingerVideo => {
            if let TransitionKind::Stinger { video_path, .. } = &mut cfg.transition.kind {
                *video_path = new_path;
                return true;
            }
            false
        }
        MissingFileTarget::SceneLumaMask { scene_id } => {
            if let Some(scene) = cfg.scenes.iter_mut().find(|s| s.id == *scene_id)
                && let Some(ov) = &mut scene.transition_override
                && let TransitionKind::LumaWipe { mask_path, .. } = &mut ov.kind
            {
                *mask_path = new_path;
                return true;
            }
            false
        }
        MissingFileTarget::SceneStingerVideo { scene_id } => {
            if let Some(scene) = cfg.scenes.iter_mut().find(|s| s.id == *scene_id)
                && let Some(ov) = &mut scene.transition_override
                && let TransitionKind::Stinger { video_path, .. } = &mut ov.kind
            {
                *video_path = new_path;
                return true;
            }
            false
        }
        MissingFileTarget::SourceImage { scene_id, source_id } => {
            if let Some(source) = cfg
                .scenes
                .iter_mut()
                .find(|s| s.id == *scene_id)
                .and_then(|s| s.sources.iter_mut().find(|x| x.id == *source_id))
                && let SourceKind::Image { path } = &mut source.kind
            {
                *path = new_path;
                return true;
            }
            false
        }
        MissingFileTarget::SourceVideo { scene_id, source_id } => {
            if let Some(source) = cfg
                .scenes
                .iter_mut()
                .find(|s| s.id == *scene_id)
                .and_then(|s| s.sources.iter_mut().find(|x| x.id == *source_id))
                && let SourceKind::Video { path, .. } = &mut source.kind
            {
                *path = new_path;
                return true;
            }
            false
        }
        MissingFileTarget::SourceLocalBrowser { scene_id, source_id } => {
            if let Some(source) = cfg
                .scenes
                .iter_mut()
                .find(|s| s.id == *scene_id)
                .and_then(|s| s.sources.iter_mut().find(|x| x.id == *source_id))
                && let SourceKind::Browser(b) = &mut source.kind
            {
                b.url = new_path;
                return true;
            }
            false
        }
        MissingFileTarget::SourceSlideShow { scene_id, source_id, index } => {
            if let Some(source) = cfg
                .scenes
                .iter_mut()
                .find(|s| s.id == *scene_id)
                .and_then(|s| s.sources.iter_mut().find(|x| x.id == *source_id))
                && let SourceKind::ImageSlideShow(ss) = &mut source.kind
                && let Some(slot) = ss.paths.get_mut(*index)
            {
                *slot = new_path;
                return true;
            }
            false
        }
        MissingFileTarget::SourceTextFile { scene_id, source_id } => {
            if let Some(source) = cfg
                .scenes
                .iter_mut()
                .find(|s| s.id == *scene_id)
                .and_then(|s| s.sources.iter_mut().find(|x| x.id == *source_id))
            {
                source.text_style.file_path = (!new_path.is_empty()).then_some(new_path);
                return true;
            }
            false
        }
        MissingFileTarget::AudioFilterVst2 { channel, filter_id } => {
            let list = match channel {
                AudioChannelTarget::Mic => &mut cfg.audio.mic_filters,
                AudioChannelTarget::System => &mut cfg.audio.system_filters,
            };
            if let Some(f) = list.iter_mut().find(|x| x.id == *filter_id)
                && let AudioFilterKind::Vst2 { path, .. } = &mut f.kind
            {
                *path = new_path;
                return true;
            }
            false
        }
    }
}

pub fn clear_missing_file(cfg: &mut Config, target: &MissingFileTarget) -> bool {
    set_missing_file_path(cfg, target, String::new())
}

/// Busca recursivamente en `root` (hasta profundidad 8) archivos cuyo nombre
/// coincida con los archivos faltantes de `cfg` y los revincula automáticamente.
pub fn search_directory_relink(cfg: &mut Config, root: &Path) -> usize {
    let missing = find_missing_files(cfg);
    if missing.is_empty() || !root.is_dir() {
        return 0;
    }

    let wanted: HashSet<String> = missing
        .iter()
        .filter_map(|m| expand_local_path(&m.path))
        .filter_map(|p| p.file_name().map(|n| n.to_string_lossy().to_lowercase()))
        .collect();
    if wanted.is_empty() {
        return 0;
    }

    let mut found: HashMap<String, PathBuf> = HashMap::new();
    let mut stack: Vec<(PathBuf, usize)> = vec![(root.to_path_buf(), 0)];
    const MAX_DEPTH: usize = 8;

    while let Some((dir, depth)) = stack.pop() {
        let Ok(entries) = std::fs::read_dir(&dir) else { continue };
        for entry in entries.flatten() {
            let path = entry.path();
            let Ok(ft) = entry.file_type() else { continue };
            if ft.is_dir() && depth < MAX_DEPTH {
                stack.push((path, depth + 1));
            } else if ft.is_file()
                && let Some(name) = path.file_name().map(|n| n.to_string_lossy().to_lowercase())
                && wanted.contains(&name)
            {
                found.entry(name).or_insert(path);
            }
        }
        if found.len() == wanted.len() {
            break;
        }
    }

    let mut relinked = 0usize;
    for entry in &missing {
        let Some(fname) = expand_local_path(&entry.path)
            .and_then(|p| p.file_name().map(|n| n.to_string_lossy().to_lowercase()))
        else {
            continue;
        };
        if let Some(new_path) = found.get(&fname) {
            let path_str = new_path.to_string_lossy().into_owned();
            if set_missing_file_path(cfg, &entry.target, path_str) {
                relinked += 1;
            }
        }
    }
    relinked
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{BrowserSource, Scene, Source, SourceKind, TransitionKind, TransitionSettings, TwitchAccount, use_test_dir};

    #[test]
    fn legacy_config_auto_backs_up_and_migrates_to_split_files() {
        let dir = tempfile::tempdir().unwrap();
        use_test_dir(dir.path().to_path_buf());

        let mut legacy = Config::default();
        legacy.video.fps = 30;
        legacy.scenes[0].name = "Escena Legacy".into();
        legacy.destinations[0].key = "super_secret_stream_key".into();
        let dest_id = legacy.destinations[0].id;

        std::fs::create_dir_all(config_dir()).unwrap();
        std::fs::write(Config::path(), serde_json::to_vec_pretty(&legacy).unwrap()).unwrap();

        let loaded = Config::load();
        assert_eq!(loaded.video.fps, 30);
        assert_eq!(loaded.scenes[0].name, "Escena Legacy");
        assert_eq!(loaded.destinations.iter().find(|d| d.id == dest_id).unwrap().key, "super_secret_stream_key");

        // Auto-backup exists in backups/
        let backups: Vec<_> = std::fs::read_dir(backups_dir())
            .unwrap()
            .flatten()
            .filter(|e| e.file_name().to_string_lossy().starts_with("config.json.pre-split-"))
            .collect();
        assert_eq!(backups.len(), 1, "expected exactly 1 pre-split backup");

        // Split files exist and neither contains plaintext secret
        let prof_raw = std::fs::read_to_string(profile_path(DEFAULT_SLOT)).unwrap();
        let coll_raw = std::fs::read_to_string(collection_path(DEFAULT_SLOT)).unwrap();
        let global_raw = std::fs::read_to_string(Config::path()).unwrap();
        assert!(!prof_raw.contains("super_secret_stream_key"));
        assert!(!global_raw.contains("super_secret_stream_key"));
        assert!(coll_raw.contains("Escena Legacy"));
    }

    #[test]
    fn profile_crud_export_redaction_and_reversible_trash() {
        let dir = tempfile::tempdir().unwrap();
        use_test_dir(dir.path().to_path_buf());

        let mut cfg = Config::default();
        cfg.destinations[0].key = "live_secret_123".into();
        cfg.twitch = Some(TwitchAccount {
            user_id: "1".into(),
            login: "dev".into(),
            display_name: "Dev".into(),
            access_token: "tok_access".into(),
            refresh_token: "tok_refresh".into(),
        });
        cfg.youtube_client.secret = "google_secret".into();
        cfg.save().unwrap();

        // Export redacts secrets by default
        let export_path = dir.path().join("exported.profile.json");
        export_profile(&cfg, &export_path, false).unwrap();
        let exported = std::fs::read_to_string(&export_path).unwrap();
        for secret in ["live_secret_123", "tok_access", "tok_refresh", "google_secret"] {
            assert!(!exported.contains(secret), "{secret} must be redacted on export");
        }

        // Cannot remove the only profile
        assert!(remove_profile(DEFAULT_SLOT).is_err());

        // Create, duplicate, rename, import, and remove (to trash/)
        let (slug2, _) = create_profile("Gaming 1080p").unwrap();
        let (slug3, _) = duplicate_profile(&cfg, "Gaming Copy").unwrap();
        assert_eq!(list_profiles().len(), 3);

        let trashed = remove_profile(&slug3).unwrap();
        assert!(trashed.exists(), "removed profile must be moved reversibly to trash/");
        assert!(!profile_path(&slug3).exists());
        assert_eq!(list_profiles().len(), 2);

        let (imp_slug, _) = import_profile(&export_path).unwrap();
        assert_eq!(list_profiles().len(), 3);
        let _ = remove_profile(&imp_slug).unwrap();

        let renamed_slug = rename_profile(&slug2, "Podcast Audio", &mut cfg).unwrap();
        assert!(profile_path(&renamed_slug).exists());
    }

    #[test]
    fn rename_profile_prunes_old_keychain_secrets() {
        let dir = tempfile::tempdir().unwrap();
        use_test_dir(dir.path().to_path_buf());

        let (old_slug, _) = create_profile("Gaming Rig").unwrap();
        let mut cfg = Config {
            active_profile: old_slug.clone(),
            active_profile_name: "Gaming Rig".into(),
            ..Config::default()
        };
        let dest_id = cfg.destinations[0].id;
        cfg.destinations[0].key = "gaming_stream_key".into();
        cfg.youtube_client.secret = "gaming_google_secret".into();
        cfg.save().unwrap();

        let old_key_acct = format!("profile:{old_slug}:destination:{dest_id}:key");
        let old_yt_acct = format!("profile:{old_slug}:youtube_client:secret");
        assert_eq!(Config::test_secret_get(&old_key_acct).as_deref(), Some("gaming_stream_key"));
        assert_eq!(Config::test_secret_get(&old_yt_acct).as_deref(), Some("gaming_google_secret"));

        let new_slug = rename_profile(&old_slug, "Studio Main", &mut cfg).unwrap();
        assert_ne!(new_slug, old_slug);

        let new_key_acct = format!("profile:{new_slug}:destination:{dest_id}:key");
        let new_yt_acct = format!("profile:{new_slug}:youtube_client:secret");
        assert_eq!(Config::test_secret_get(&new_key_acct).as_deref(), Some("gaming_stream_key"));
        assert_eq!(Config::test_secret_get(&new_yt_acct).as_deref(), Some("gaming_google_secret"));
        assert_eq!(Config::test_secret_get(&old_key_acct), None, "old destination key must be pruned");
        assert_eq!(Config::test_secret_get(&old_yt_acct), None, "old youtube secret must be pruned");
    }

    #[test]
    fn collection_crud_and_missing_files_relink_search_clear() {
        let dir = tempfile::tempdir().unwrap();
        use_test_dir(dir.path().to_path_buf());

        let media_dir = dir.path().join("recovered_assets");
        let sub_dir = media_dir.join("nested");
        std::fs::create_dir_all(&sub_dir).unwrap();
        let real_img = sub_dir.join("logo.png");
        let real_vid = media_dir.join("intro.mp4");
        let real_mask = sub_dir.join("wipe.png");
        std::fs::write(&real_img, b"png").unwrap();
        std::fs::write(&real_vid, b"mp4").unwrap();
        std::fs::write(&real_mask, b"mask").unwrap();

        let mut cfg = Config {
            transition: TransitionSettings {
                kind: TransitionKind::LumaWipe {
                    mask_path: "/nonexistent/old/wipe.png".into(),
                    softness: 0.1,
                },
                duration_ms: 400,
            },
            ..Config::default()
        };
        let mut s_img = Source::new("Logo", SourceKind::Image { path: "/nonexistent/logo.png".into() }, (1920, 1080));
        s_img.id = 101;
        let mut s_vid = Source::new(
            "Intro",
            SourceKind::Video { path: "/nonexistent/intro.mp4".into(), looping: true, muted: false },
            (1920, 1080),
        );
        s_vid.id = 102;
        let mut s_web_remote = Source::new(
            "Remote",
            SourceKind::Browser(BrowserSource { url: "https://example.com".into(), ..Default::default() }),
            (1920, 1080),
        );
        s_web_remote.id = 103;
        let mut s_web_local = Source::new(
            "LocalHTML",
            SourceKind::Browser(BrowserSource { url: "/nonexistent/overlay.html".into(), ..Default::default() }),
            (1920, 1080),
        );
        s_web_local.id = 104;
        cfg.scenes[0].sources = vec![s_img, s_vid, s_web_remote, s_web_local];
        cfg.save().unwrap();

        // Missing files scanner detects all 4 missing local paths and ignores https://
        let missing = find_missing_files(&cfg);
        assert_eq!(missing.len(), 4);

        // Search Directory bulk-relinks 3 matching files (logo.png, intro.mp4, wipe.png)
        let relinked = search_directory_relink(&mut cfg, &media_dir);
        assert_eq!(relinked, 3);
        let remaining = find_missing_files(&cfg);
        assert_eq!(remaining.len(), 1);
        assert_eq!(remaining[0].source_name, "LocalHTML");

        // Clear removes the last missing path
        assert!(clear_missing_file(&mut cfg, &remaining[0].target));
        assert!(find_missing_files(&cfg).is_empty());

        // Collection CRUD + reversible trash
        assert!(remove_collection(DEFAULT_SLOT).is_err());
        let (c2, _) = create_collection("Just Chatting").unwrap();
        let mut scene2 = Scene::new("BRB");
        scene2.id = 202;
        assert_eq!(list_collections().len(), 2);
        let trashed = remove_collection(&c2).unwrap();
        assert!(trashed.exists());
        assert_eq!(list_collections().len(), 1);
    }
}
