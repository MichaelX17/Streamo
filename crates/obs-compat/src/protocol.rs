// SPDX-License-Identifier: GPL-3.0-only
//! Shared JSON-framed IPC protocol between Streamo and the out-of-process `streamo-obs-host`.

use serde::{Deserialize, Serialize};
use serde_json::Value;

/// Kind of OBS plugin object registered by a loaded module.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ObsItemKind {
    InputSource,
    VideoFilter,
    AudioFilter,
    Transition,
}

/// Metadata for a single OBS source/filter/transition type exposed by a plugin.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ObsRegisteredItem {
    pub id: String,
    pub display_name: String,
    pub kind: ObsItemKind,
    pub output_flags: u32,
}

/// Result of loading a plugin binary inside `streamo-obs-host`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ObsPluginLoadResult {
    pub plugin_id: String,
    pub loaded: bool,
    pub api_version: String,
    pub registered_items: Vec<ObsRegisteredItem>,
    pub logs: Vec<String>,
    pub error: Option<String>,
}

/// OBS property widget type (`enum obs_property_type`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ObsPropertyType {
    Invalid,
    Bool,
    Int,
    Float,
    Text,
    Path,
    List,
    Color,
    Button,
    Font,
    EditableList,
    FrameRate,
    Group,
    ColorAlpha,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ObsNumberType {
    Scroller,
    Slider,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ObsTextType {
    Default,
    Password,
    Multiline,
    Info,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ObsPathType {
    File,
    FileSave,
    Directory,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ObsComboType {
    Invalid,
    Editable,
    List,
    Radio,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ObsComboFormat {
    Invalid,
    Int,
    Float,
    String,
    Bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ObsGroupType {
    Invalid,
    Normal,
    Checkable,
}

/// Single option in an `OBS_PROPERTY_LIST` dropdown.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ObsPropertyListItem {
    pub name: String,
    pub value: Value,
    pub disabled: bool,
}

/// Serialized `obs_property_t` descriptor for dynamic GPUI rendering.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ObsProperty {
    pub name: String,
    pub description: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub long_description: Option<String>,
    pub kind: ObsPropertyType,
    pub enabled: bool,
    pub visible: bool,
    // Number limits / UI style
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub int_min: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub int_max: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub int_step: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub float_min: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub float_max: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub float_step: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub number_type: Option<ObsNumberType>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub suffix: Option<String>,
    // Text
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text_type: Option<ObsTextType>,
    // Path
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path_type: Option<ObsPathType>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path_filter: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_path: Option<String>,
    // List
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub list_type: Option<ObsComboType>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub list_format: Option<ObsComboFormat>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub list_items: Vec<ObsPropertyListItem>,
    // Group
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub group_type: Option<ObsGroupType>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub group_children: Vec<ObsProperty>,
}

/// Snapshot of Streamo frontend state forwarded to `obs-frontend-api` bridge.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct FrontendState {
    pub scenes: Vec<String>,
    pub active_scene: String,
    pub streaming: bool,
    pub recording: bool,
    pub studio_mode: bool,
}

/// Requests sent from Streamo to `streamo-obs-host`.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(tag = "cmd", rename_all = "snake_case")]
pub enum HostRequest {
    Ping,
    Shutdown,
    LoadPlugin {
        plugin_id: String,
        binary_path: String,
        data_dir: String,
    },
    ListRegisteredTypes,
    /// Attach a lock-free binary shared-memory SPSC audio ring (`ShmAudioRing`) so mirrored
    /// audio PCM bypasses JSON stdin/stdout IPC completely.
    AttachAudioRing {
        shm_path: String,
    },
    /// Dynamically adjust `main_render_cb` cadence (e.g. 30 fps in eco mode, 60 fps live,
    /// or paused when the preview window is hidden and not streaming/recording).
    SetRenderThrottle {
        target_fps: u32,
        paused: bool,
    },
    /// Ensure a mirrored Streamo audio source exists inside libobs so `obs_enum_sources`,
    /// `obs_get_source_by_name`, and `obs_volmeter_t` can attach to it.
    SyncAudioSources {
        names: Vec<String>,
    },
    /// Push interleaved stereo 48 kHz f32 PCM samples into a mirrored virtual audio source.
    PushAudio {
        name: String,
        sample_rate: u32,
        channels: u32,
        /// Interleaved f32 samples (length = frames * channels).
        samples: Vec<f32>,
    },
    /// Create or update an OBS input source instance (`TalkTure`, etc.).
    CreateSource {
        instance_id: u64,
        obs_id: String,
        name: String,
        settings: Value,
        /// Optional path to shared-memory file for BGRA8 frame output.
        shm_path: String,
    },
    UpdateSource {
        instance_id: u64,
        settings: Value,
    },
    DestroySource {
        instance_id: u64,
    },
    /// Inspect `obs_properties_t` + current settings JSON for an existing source/filter instance
    /// or a temporary probe of `obs_id`.
    GetProperties {
        instance_id: Option<u64>,
        obs_id: String,
        settings: Value,
    },
    /// Trigger `obs_property_modified` on a property and return refreshed properties + settings.
    PropertyModified {
        instance_id: Option<u64>,
        obs_id: String,
        property_name: String,
        settings: Value,
    },
    /// Trigger `obs_property_button_clicked` on a button property.
    PropertyButtonClicked {
        instance_id: u64,
        property_name: String,
    },
    /// Create/update an OBS audio filter instance and run `filter_audio` on PCM chunks.
    CreateAudioFilter {
        filter_id: u64,
        obs_id: String,
        name: String,
        settings: Value,
    },
    UpdateAudioFilter {
        filter_id: u64,
        settings: Value,
    },
    DestroyAudioFilter {
        filter_id: u64,
    },
    /// Process stereo 48 kHz interleaved f32 PCM through an OBS audio filter.
    ProcessAudioFilter {
        filter_id: u64,
        sample_rate: u32,
        channels: u32,
        samples: Vec<f32>,
    },
    /// Create/update an OBS video filter chain (`gs_effect` filters) on a virtual video source.
    CreateVideoFilter {
        filter_id: u64,
        obs_id: String,
        name: String,
        settings: Value,
        in_shm_path: String,
        out_shm_path: String,
    },
    UpdateVideoFilter {
        filter_id: u64,
        settings: Value,
    },
    DestroyVideoFilter {
        filter_id: u64,
    },
    /// Synchronously process one BGRA8 frame through a video filter chain (in_shm -> out_shm).
    ProcessVideoFilterFrame {
        filter_id: u64,
        width: u32,
        height: u32,
    },
    /// Forward Streamo frontend state (scenes, active scene, stream/record) to obs-frontend-api.
    SyncFrontendState {
        state: FrontendState,
    },
    /// List menu actions registered by plugins via `obs_frontend_add_tools_menu_item`.
    ListMenuActions,
    /// Trigger a plugin tools menu action by index.
    TriggerMenuAction {
        index: usize,
    },
}

/// Responses sent from `streamo-obs-host` back to Streamo.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum HostResponse {
    Ok,
    Pong {
        libobs_version: String,
        graphics_ready: bool,
        frontend_api_ready: bool,
    },
    PluginLoaded(ObsPluginLoadResult),
    RegisteredTypes {
        items: Vec<ObsRegisteredItem>,
    },
    Properties {
        properties: Vec<ObsProperty>,
        settings: Value,
        refreshed: bool,
    },
    AudioFiltered {
        samples: Vec<f32>,
    },
    VideoFiltered {
        width: u32,
        height: u32,
        seq: u64,
    },
    MenuActions {
        actions: Vec<String>,
    },
    Error {
        message: String,
    },
}

/// Asynchronous events emitted by `streamo-obs-host` (e.g. plugin frontend requests).
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(tag = "event", rename_all = "snake_case")]
pub enum HostEvent {
    SetCurrentScene { name: String },
    StartStreaming,
    StopStreaming,
    StartRecording,
    StopRecording,
    Log { level: i32, message: String },
}
