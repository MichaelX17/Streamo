// SPDX-License-Identifier: GPL-3.0-only
//! Dynamic C-ABI loader (`dlopen` / `LoadLibrary`) for real `libobs` and OS display handles.
//!
//! Because symbols are resolved at runtime, `streamo-obs-compat` compiles cleanly on all
//! platforms and CI runners without requiring OBS Studio development headers at build time.

use anyhow::{Result, bail};
use std::ffi::{CStr, CString, c_char, c_double, c_float, c_int, c_longlong, c_void};

pub const MAX_AV_PLANES: usize = 8;

// `enum obs_nix_platform_type`
pub const OBS_NIX_PLATFORM_X11_EGL: c_int = 1;
pub const OBS_NIX_PLATFORM_WAYLAND: c_int = 2;

// `enum obs_source_type`
pub const OBS_SOURCE_TYPE_INPUT: c_int = 0;
pub const OBS_SOURCE_TYPE_FILTER: c_int = 1;
pub const OBS_SOURCE_TYPE_TRANSITION: c_int = 2;

// `OBS_SOURCE_*` output flags
pub const OBS_SOURCE_VIDEO: u32 = 1 << 0;
pub const OBS_SOURCE_AUDIO: u32 = 1 << 1;

// `enum video_format`
pub const VIDEO_FORMAT_NV12: c_int = 2;

// `enum video_colorspace`
pub const VIDEO_CS_709: c_int = 2;

// `enum video_range_type`
pub const VIDEO_RANGE_PARTIAL: c_int = 1;

// `enum obs_scale_type`
pub const OBS_SCALE_BICUBIC: c_int = 2;
pub const OBS_SCALE_BILINEAR: c_int = 3;

// `enum speaker_layout`
pub const SPEAKERS_MONO: c_int = 1;
pub const SPEAKERS_STEREO: c_int = 2;

// `enum audio_format`
pub const AUDIO_FORMAT_FLOAT_PLANAR: c_int = 8;

// `enum gs_color_format`
pub const GS_BGRA: c_int = 5;

// `enum gs_zstencil_format`
pub const GS_ZS_NONE: c_int = 0;

// `GS_CLEAR_COLOR`
pub const GS_CLEAR_COLOR: u32 = 1 << 0;

// `GS_DYNAMIC`
pub const GS_DYNAMIC: u32 = 1 << 1;

// `enum gs_blend_type`
pub const GS_BLEND_ONE: c_int = 1;
pub const GS_BLEND_SRCALPHA: c_int = 4;
pub const GS_BLEND_INVSRCALPHA: c_int = 5;

// `OBS_MODULE_*` return codes
pub const MODULE_SUCCESS: c_int = 0;

// Opaque C handles
pub enum ObsModule {}
pub enum ObsSource {}
pub enum ObsScene {}
pub enum ObsSceneItem {}
pub enum ObsData {}
pub enum ObsProperties {}
pub enum ObsProperty {}
pub enum GsEffect {}
pub enum GsEparam {}
pub enum GsTexture {}
pub enum GsTexRender {}
pub enum GsStageSurf {}

#[repr(C)]
pub struct Vec4 {
    pub x: c_float,
    pub y: c_float,
    pub z: c_float,
    pub w: c_float,
}

#[repr(C)]
pub struct ObsVideoInfo {
    pub graphics_module: *const c_char,
    pub fps_num: u32,
    pub fps_den: u32,
    pub base_width: u32,
    pub base_height: u32,
    pub output_width: u32,
    pub output_height: u32,
    pub output_format: c_int,
    pub adapter: u32,
    pub gpu_conversion: bool,
    pub colorspace: c_int,
    pub range: c_int,
    pub scale_type: c_int,
}

#[repr(C)]
pub struct ObsAudioInfo {
    pub samples_per_sec: u32,
    pub speakers: c_int,
}

#[repr(C)]
pub struct ObsSourceAudio {
    pub data: [*const u8; MAX_AV_PLANES],
    pub frames: u32,
    pub speakers: c_int,
    pub format: c_int,
    pub samples_per_sec: u32,
    pub timestamp: u64,
}

#[repr(C)]
pub struct AudioData {
    pub data: [*mut u8; MAX_AV_PLANES],
    pub frames: u32,
    pub timestamp: u64,
}

/// Prefix of `struct obs_source_info` (passed with `sizeof(ObsSourceInfo)` to
/// `obs_register_source_s`, which zero-initializes any newer trailing fields).
#[repr(C)]
pub struct ObsSourceInfo {
    pub id: *const c_char,
    pub r#type: c_int,
    pub output_flags: u32,
    pub get_name: Option<unsafe extern "C" fn(*mut c_void) -> *const c_char>,
    pub create: Option<unsafe extern "C" fn(*mut ObsData, *mut ObsSource) -> *mut c_void>,
    pub destroy: Option<unsafe extern "C" fn(*mut c_void)>,
    pub get_width: Option<unsafe extern "C" fn(*mut c_void) -> u32>,
    pub get_height: Option<unsafe extern "C" fn(*mut c_void) -> u32>,
    pub get_defaults: Option<unsafe extern "C" fn(*mut ObsData)>,
    pub get_properties: Option<unsafe extern "C" fn(*mut c_void) -> *mut ObsProperties>,
    pub update: Option<unsafe extern "C" fn(*mut c_void, *mut ObsData)>,
    pub activate: Option<unsafe extern "C" fn(*mut c_void)>,
    pub deactivate: Option<unsafe extern "C" fn(*mut c_void)>,
    pub show: Option<unsafe extern "C" fn(*mut c_void)>,
    pub hide: Option<unsafe extern "C" fn(*mut c_void)>,
    pub video_tick: Option<unsafe extern "C" fn(*mut c_void, c_float)>,
    pub video_render: Option<unsafe extern "C" fn(*mut c_void, *mut GsEffect)>,
    pub filter_video: Option<unsafe extern "C" fn(*mut c_void, *mut c_void) -> *mut c_void>,
    pub filter_audio: Option<unsafe extern "C" fn(*mut c_void, *mut AudioData) -> *mut AudioData>,
}

impl Default for ObsSourceInfo {
    fn default() -> Self {
        Self {
            id: std::ptr::null(),
            r#type: OBS_SOURCE_TYPE_INPUT,
            output_flags: 0,
            get_name: None,
            create: None,
            destroy: None,
            get_width: None,
            get_height: None,
            get_defaults: None,
            get_properties: None,
            update: None,
            activate: None,
            deactivate: None,
            show: None,
            hide: None,
            video_tick: None,
            video_render: None,
            filter_video: None,
            filter_audio: None,
        }
    }
}

pub type MainRenderCallback = unsafe extern "C" fn(*mut c_void, u32, u32);
pub type AudioCaptureCallback =
    unsafe extern "C" fn(*mut c_void, *mut ObsSource, *const AudioData, bool);

/// Dynamically loaded shared library handle.
pub struct DynLib {
    handle: *mut c_void,
}

// SAFETY: Dynamic library handles are process-global OS pointers.
unsafe impl Send for DynLib {}
// SAFETY: Symbol lookups on loaded library handles are thread-safe.
unsafe impl Sync for DynLib {}

impl DynLib {
    #[cfg(unix)]
    pub fn open_global(candidates: &[&str]) -> Result<Self> {
        let mut last_err = String::new();
        for &name in candidates {
            let Ok(c_name) = CString::new(name) else { continue };
            // SAFETY: `c_name` is a valid NUL-terminated string; `RTLD_NOW | RTLD_GLOBAL`
            // makes `libobs` symbols visible to subsequently `dlopen`'d OBS plugins.
            let handle = unsafe { libc::dlopen(c_name.as_ptr(), libc::RTLD_NOW | libc::RTLD_GLOBAL) };
            if !handle.is_null() {
                return Ok(Self { handle });
            }
            // SAFETY: `dlerror()` returns a valid NUL-terminated error string or NULL.
            let err_ptr = unsafe { libc::dlerror() };
            if !err_ptr.is_null() {
                // SAFETY: `err_ptr` is non-null and NUL-terminated.
                last_err = unsafe { CStr::from_ptr(err_ptr) }.to_string_lossy().into_owned();
            }
        }
        bail!("failed to load any of {candidates:?}: {last_err}")
    }

    #[cfg(unix)]
    pub fn open_local(candidates: &[&str]) -> Result<Self> {
        let mut last_err = String::new();
        for &name in candidates {
            let Ok(c_name) = CString::new(name) else { continue };
            // SAFETY: `c_name` is a valid NUL-terminated string.
            let handle = unsafe { libc::dlopen(c_name.as_ptr(), libc::RTLD_LAZY | libc::RTLD_LOCAL) };
            if !handle.is_null() {
                return Ok(Self { handle });
            }
            // SAFETY: `dlerror()` returns a valid NUL-terminated string or NULL.
            let err_ptr = unsafe { libc::dlerror() };
            if !err_ptr.is_null() {
                // SAFETY: `err_ptr` is non-null and NUL-terminated.
                last_err = unsafe { CStr::from_ptr(err_ptr) }.to_string_lossy().into_owned();
            }
        }
        bail!("failed to load any of {candidates:?}: {last_err}")
    }

    #[cfg(windows)]
    pub fn open_global(candidates: &[&str]) -> Result<Self> {
        Self::open_local(candidates)
    }

    #[cfg(windows)]
    pub fn open_local(candidates: &[&str]) -> Result<Self> {
        use windows_sys::Win32::System::LibraryLoader::{
            LOAD_WITH_ALTERED_SEARCH_PATH, LoadLibraryA, LoadLibraryExA,
        };
        for &name in candidates {
            let Ok(c_name) = CString::new(name) else { continue };
            let is_abs = std::path::Path::new(name).is_absolute();
            // SAFETY: `c_name` is a valid NUL-terminated path; for absolute DLL paths,
            // `LOAD_WITH_ALTERED_SEARCH_PATH` lets Windows resolve sibling DLLs next to `obs.dll`.
            let handle = unsafe {
                if is_abs {
                    LoadLibraryExA(c_name.as_ptr().cast(), std::ptr::null_mut(), LOAD_WITH_ALTERED_SEARCH_PATH)
                } else {
                    LoadLibraryA(c_name.as_ptr().cast())
                }
            };
            if !handle.is_null() {
                return Ok(Self { handle: handle.cast() });
            }
        }
        bail!("failed to load any of {candidates:?}")
    }

    pub fn symbol<T: Copy>(&self, name: &str) -> Result<T> {
        let c_name = CString::new(name)?;
        #[cfg(unix)]
        let ptr = {
            // SAFETY: `self.handle` is a valid `dlopen` handle and `c_name` is NUL-terminated.
            unsafe { libc::dlsym(self.handle, c_name.as_ptr()) }
        };
        #[cfg(windows)]
        let ptr = {
            use windows_sys::Win32::System::LibraryLoader::GetProcAddress;
            // SAFETY: `self.handle` is a valid HMODULE and `c_name` is NUL-terminated.
            let f = unsafe { GetProcAddress(self.handle.cast(), c_name.as_ptr().cast()) };
            f.map(|p| p as *mut c_void).unwrap_or(std::ptr::null_mut())
        };
        if ptr.is_null() {
            bail!("missing symbol `{name}`");
        }
        // SAFETY: Caller specifies the exact C function pointer type `T` matching `name`.
        Ok(unsafe { std::mem::transmute_copy::<*mut c_void, T>(&ptr) })
    }

    pub fn opt_symbol<T: Copy>(&self, name: &str) -> Option<T> {
        self.symbol(name).ok()
    }
}

/// Complete dynamically resolved `libobs` function table.
pub struct LibObs {
    _lib: DynLib,
    pub _frontend_lib: Option<DynLib>,
    pub obs_get_version_string: unsafe extern "C" fn() -> *const c_char,
    pub obs_startup: unsafe extern "C" fn(*const c_char, *const c_char, *mut c_void) -> bool,
    pub obs_shutdown: unsafe extern "C" fn(),
    pub obs_add_data_path: Option<unsafe extern "C" fn(*const c_char)>,
    pub obs_set_nix_platform: Option<unsafe extern "C" fn(c_int)>,
    pub obs_set_nix_platform_display: Option<unsafe extern "C" fn(*mut c_void)>,
    pub obs_reset_video: unsafe extern "C" fn(*mut ObsVideoInfo) -> c_int,
    pub obs_reset_audio: unsafe extern "C" fn(*const ObsAudioInfo) -> bool,
    pub obs_open_module:
        unsafe extern "C" fn(*mut *mut ObsModule, *const c_char, *const c_char) -> c_int,
    pub obs_init_module: unsafe extern "C" fn(*mut ObsModule) -> bool,
    pub obs_post_load_modules: unsafe extern "C" fn(),
    pub obs_register_source_s: unsafe extern "C" fn(*const ObsSourceInfo, usize),
    pub obs_enum_input_types: unsafe extern "C" fn(usize, *mut *const c_char) -> bool,
    pub obs_enum_filter_types: unsafe extern "C" fn(usize, *mut *const c_char) -> bool,
    pub obs_enum_transition_types: unsafe extern "C" fn(usize, *mut *const c_char) -> bool,
    pub obs_source_get_display_name: unsafe extern "C" fn(*const c_char) -> *const c_char,
    pub obs_get_source_output_flags: unsafe extern "C" fn(*const c_char) -> u32,
    pub obs_scene_create: unsafe extern "C" fn(*const c_char) -> *mut ObsScene,
    pub obs_scene_release: unsafe extern "C" fn(*mut ObsScene),
    pub obs_scene_get_source: unsafe extern "C" fn(*const ObsScene) -> *mut ObsSource,
    pub obs_scene_add: unsafe extern "C" fn(*mut ObsScene, *mut ObsSource) -> *mut ObsSceneItem,
    pub obs_sceneitem_remove: unsafe extern "C" fn(*mut ObsSceneItem),
    pub obs_set_output_source: unsafe extern "C" fn(u32, *mut ObsSource),
    pub obs_source_create:
        unsafe extern "C" fn(*const c_char, *const c_char, *mut ObsData, *mut ObsData) -> *mut ObsSource,
    pub obs_source_create_private:
        unsafe extern "C" fn(*const c_char, *const c_char, *mut ObsData) -> *mut ObsSource,
    pub obs_source_release: unsafe extern "C" fn(*mut ObsSource),
    pub obs_source_update: unsafe extern "C" fn(*mut ObsSource, *mut ObsData),
    pub obs_source_get_settings: unsafe extern "C" fn(*const ObsSource) -> *mut ObsData,
    pub obs_source_properties: unsafe extern "C" fn(*const ObsSource) -> *mut ObsProperties,
    pub obs_get_source_properties: unsafe extern "C" fn(*const c_char) -> *mut ObsProperties,
    pub obs_get_source_defaults: unsafe extern "C" fn(*const c_char) -> *mut ObsData,
    pub obs_source_get_width: unsafe extern "C" fn(*mut ObsSource) -> u32,
    pub obs_source_get_height: unsafe extern "C" fn(*mut ObsSource) -> u32,
    pub obs_source_video_render: unsafe extern "C" fn(*mut ObsSource),
    pub obs_source_inc_showing: unsafe extern "C" fn(*mut ObsSource),
    pub obs_source_dec_showing: unsafe extern "C" fn(*mut ObsSource),
    pub obs_source_inc_active: unsafe extern "C" fn(*mut ObsSource),
    pub obs_source_dec_active: unsafe extern "C" fn(*mut ObsSource),
    pub obs_source_output_audio: unsafe extern "C" fn(*mut ObsSource, *const ObsSourceAudio),
    pub obs_source_filter_add: unsafe extern "C" fn(*mut ObsSource, *mut ObsSource),
    pub obs_source_filter_remove: unsafe extern "C" fn(*mut ObsSource, *mut ObsSource),
    pub obs_source_add_audio_capture_callback:
        unsafe extern "C" fn(*mut ObsSource, AudioCaptureCallback, *mut c_void),
    pub obs_source_remove_audio_capture_callback:
        unsafe extern "C" fn(*mut ObsSource, AudioCaptureCallback, *mut c_void),
    pub obs_add_main_render_callback: unsafe extern "C" fn(MainRenderCallback, *mut c_void),
    pub obs_remove_main_render_callback: unsafe extern "C" fn(MainRenderCallback, *mut c_void),
    pub obs_enter_graphics: unsafe extern "C" fn(),
    pub obs_leave_graphics: unsafe extern "C" fn(),
    // Data helpers
    pub obs_data_create: unsafe extern "C" fn() -> *mut ObsData,
    pub obs_data_create_from_json: unsafe extern "C" fn(*const c_char) -> *mut ObsData,
    pub obs_data_get_json: unsafe extern "C" fn(*mut ObsData) -> *const c_char,
    pub obs_data_apply: unsafe extern "C" fn(*mut ObsData, *mut ObsData),
    pub obs_data_release: unsafe extern "C" fn(*mut ObsData),
    // Properties helpers
    pub obs_properties_destroy: unsafe extern "C" fn(*mut ObsProperties),
    pub obs_properties_first: unsafe extern "C" fn(*mut ObsProperties) -> *mut ObsProperty,
    pub obs_properties_get:
        unsafe extern "C" fn(*mut ObsProperties, *const c_char) -> *mut ObsProperty,
    pub obs_properties_apply_settings: unsafe extern "C" fn(*mut ObsProperties, *mut ObsData),
    pub obs_property_next: unsafe extern "C" fn(*mut *mut ObsProperty) -> bool,
    pub obs_property_name: unsafe extern "C" fn(*mut ObsProperty) -> *const c_char,
    pub obs_property_description: unsafe extern "C" fn(*mut ObsProperty) -> *const c_char,
    pub obs_property_long_description: unsafe extern "C" fn(*mut ObsProperty) -> *const c_char,
    pub obs_property_get_type: unsafe extern "C" fn(*mut ObsProperty) -> c_int,
    pub obs_property_enabled: unsafe extern "C" fn(*mut ObsProperty) -> bool,
    pub obs_property_visible: unsafe extern "C" fn(*mut ObsProperty) -> bool,
    pub obs_property_modified: unsafe extern "C" fn(*mut ObsProperty, *mut ObsData) -> bool,
    pub obs_property_button_clicked: unsafe extern "C" fn(*mut ObsProperty, *mut c_void) -> bool,
    pub obs_property_int_min: unsafe extern "C" fn(*mut ObsProperty) -> c_int,
    pub obs_property_int_max: unsafe extern "C" fn(*mut ObsProperty) -> c_int,
    pub obs_property_int_step: unsafe extern "C" fn(*mut ObsProperty) -> c_int,
    pub obs_property_int_type: unsafe extern "C" fn(*mut ObsProperty) -> c_int,
    pub obs_property_int_suffix: unsafe extern "C" fn(*mut ObsProperty) -> *const c_char,
    pub obs_property_float_min: unsafe extern "C" fn(*mut ObsProperty) -> c_double,
    pub obs_property_float_max: unsafe extern "C" fn(*mut ObsProperty) -> c_double,
    pub obs_property_float_step: unsafe extern "C" fn(*mut ObsProperty) -> c_double,
    pub obs_property_float_type: unsafe extern "C" fn(*mut ObsProperty) -> c_int,
    pub obs_property_float_suffix: unsafe extern "C" fn(*mut ObsProperty) -> *const c_char,
    pub obs_property_text_type: unsafe extern "C" fn(*mut ObsProperty) -> c_int,
    pub obs_property_path_type: unsafe extern "C" fn(*mut ObsProperty) -> c_int,
    pub obs_property_path_filter: unsafe extern "C" fn(*mut ObsProperty) -> *const c_char,
    pub obs_property_path_default_path: unsafe extern "C" fn(*mut ObsProperty) -> *const c_char,
    pub obs_property_list_type: unsafe extern "C" fn(*mut ObsProperty) -> c_int,
    pub obs_property_list_format: unsafe extern "C" fn(*mut ObsProperty) -> c_int,
    pub obs_property_list_item_count: unsafe extern "C" fn(*mut ObsProperty) -> usize,
    pub obs_property_list_item_name: unsafe extern "C" fn(*mut ObsProperty, usize) -> *const c_char,
    pub obs_property_list_item_string:
        unsafe extern "C" fn(*mut ObsProperty, usize) -> *const c_char,
    pub obs_property_list_item_int: unsafe extern "C" fn(*mut ObsProperty, usize) -> c_longlong,
    pub obs_property_list_item_float: unsafe extern "C" fn(*mut ObsProperty, usize) -> c_double,
    pub obs_property_list_item_bool: unsafe extern "C" fn(*mut ObsProperty, usize) -> bool,
    pub obs_property_list_item_disabled: unsafe extern "C" fn(*mut ObsProperty, usize) -> bool,
    pub obs_property_group_type: unsafe extern "C" fn(*mut ObsProperty) -> c_int,
    pub obs_property_group_content: unsafe extern "C" fn(*mut ObsProperty) -> *mut ObsProperties,
    // Graphics (`gs_*`)
    pub gs_texrender_create: unsafe extern "C" fn(c_int, c_int) -> *mut GsTexRender,
    pub gs_texrender_destroy: unsafe extern "C" fn(*mut GsTexRender),
    pub gs_texrender_reset: unsafe extern "C" fn(*mut GsTexRender),
    pub gs_texrender_begin: unsafe extern "C" fn(*mut GsTexRender, u32, u32) -> bool,
    pub gs_texrender_end: unsafe extern "C" fn(*mut GsTexRender),
    pub gs_texrender_get_texture: unsafe extern "C" fn(*const GsTexRender) -> *mut GsTexture,
    pub gs_stagesurface_create: unsafe extern "C" fn(u32, u32, c_int) -> *mut GsStageSurf,
    pub gs_stagesurface_destroy: unsafe extern "C" fn(*mut GsStageSurf),
    pub gs_stage_texture: unsafe extern "C" fn(*mut GsStageSurf, *mut GsTexture),
    pub gs_stagesurface_map:
        unsafe extern "C" fn(*mut GsStageSurf, *mut *mut u8, *mut u32) -> bool,
    pub gs_stagesurface_unmap: unsafe extern "C" fn(*mut GsStageSurf),
    pub gs_texture_create:
        unsafe extern "C" fn(u32, u32, c_int, u32, *mut *const u8, u32) -> *mut GsTexture,
    pub gs_texture_destroy: unsafe extern "C" fn(*mut GsTexture),
    pub gs_texture_set_image: unsafe extern "C" fn(*mut GsTexture, *const u8, u32, bool),
    pub gs_effect_get_param_by_name:
        unsafe extern "C" fn(*const GsEffect, *const c_char) -> *mut GsEparam,
    pub gs_effect_set_texture: unsafe extern "C" fn(*mut GsEparam, *mut GsTexture),
    pub gs_draw_sprite: unsafe extern "C" fn(*mut GsTexture, u32, u32, u32),
    pub gs_clear: unsafe extern "C" fn(u32, *const Vec4, c_float, u8),
    pub gs_ortho: unsafe extern "C" fn(c_float, c_float, c_float, c_float, c_float, c_float),
    pub gs_set_viewport: unsafe extern "C" fn(c_int, c_int, c_int, c_int),
    pub gs_blend_state_push: unsafe extern "C" fn(),
    pub gs_blend_state_pop: unsafe extern "C" fn(),
    pub gs_blend_function_separate: unsafe extern "C" fn(c_int, c_int, c_int, c_int),
    pub gs_enable_blending: unsafe extern "C" fn(bool),
}

// SAFETY: `LibObs` only stores function pointers and process-global library handles.
unsafe impl Send for LibObs {}
// SAFETY: Function pointers are immutable once loaded.
unsafe impl Sync for LibObs {}

impl LibObs {
    /// Dynamically load system `libobs` (and optionally `libobs-frontend-api`).
    pub fn load() -> Result<Self> {
        #[cfg(target_os = "linux")]
        let candidates = ["libobs.so.30", "libobs.so.0", "libobs.so"];
        #[cfg(target_os = "macos")]
        let candidates = [
            "/Applications/OBS.app/Contents/Frameworks/libobs.framework/Versions/A/libobs",
            "libobs.dylib",
            "libobs.0.dylib",
        ];
        #[cfg(target_os = "windows")]
        let candidates = ["obs.dll", "C:\\Program Files\\obs-studio\\bin\\64bit\\obs.dll"];

        let lib = DynLib::open_global(&candidates)?;

        #[cfg(target_os = "linux")]
        let frontend_lib = DynLib::open_global(&[
            "libobs-frontend-api.so.30",
            "libobs-frontend-api.so.0",
            "libobs-frontend-api.so",
        ])
        .ok();
        #[cfg(target_os = "macos")]
        let frontend_lib = DynLib::open_global(&[
            "/Applications/OBS.app/Contents/Frameworks/libobs-frontend-api.dylib",
            "libobs-frontend-api.dylib",
        ])
        .ok();
        #[cfg(target_os = "windows")]
        let frontend_lib = DynLib::open_global(&[
            "obs-frontend-api.dll",
            "C:\\Program Files\\obs-studio\\bin\\64bit\\obs-frontend-api.dll",
        ])
        .ok();

        Ok(Self {
            obs_get_version_string: lib.symbol("obs_get_version_string")?,
            obs_startup: lib.symbol("obs_startup")?,
            obs_shutdown: lib.symbol("obs_shutdown")?,
            obs_add_data_path: lib.opt_symbol("obs_add_data_path"),
            obs_set_nix_platform: lib.opt_symbol("obs_set_nix_platform"),
            obs_set_nix_platform_display: lib.opt_symbol("obs_set_nix_platform_display"),
            obs_reset_video: lib.symbol("obs_reset_video")?,
            obs_reset_audio: lib.symbol("obs_reset_audio")?,
            obs_open_module: lib.symbol("obs_open_module")?,
            obs_init_module: lib.symbol("obs_init_module")?,
            obs_post_load_modules: lib.symbol("obs_post_load_modules")?,
            obs_register_source_s: lib.symbol("obs_register_source_s")?,
            obs_enum_input_types: lib.symbol("obs_enum_input_types")?,
            obs_enum_filter_types: lib.symbol("obs_enum_filter_types")?,
            obs_enum_transition_types: lib.symbol("obs_enum_transition_types")?,
            obs_source_get_display_name: lib.symbol("obs_source_get_display_name")?,
            obs_get_source_output_flags: lib.symbol("obs_get_source_output_flags")?,
            obs_scene_create: lib.symbol("obs_scene_create")?,
            obs_scene_release: lib.symbol("obs_scene_release")?,
            obs_scene_get_source: lib.symbol("obs_scene_get_source")?,
            obs_scene_add: lib.symbol("obs_scene_add")?,
            obs_sceneitem_remove: lib.symbol("obs_sceneitem_remove")?,
            obs_set_output_source: lib.symbol("obs_set_output_source")?,
            obs_source_create: lib.symbol("obs_source_create")?,
            obs_source_create_private: lib.symbol("obs_source_create_private")?,
            obs_source_release: lib.symbol("obs_source_release")?,
            obs_source_update: lib.symbol("obs_source_update")?,
            obs_source_get_settings: lib.symbol("obs_source_get_settings")?,
            obs_source_properties: lib.symbol("obs_source_properties")?,
            obs_get_source_properties: lib.symbol("obs_get_source_properties")?,
            obs_get_source_defaults: lib.symbol("obs_get_source_defaults")?,
            obs_source_get_width: lib.symbol("obs_source_get_width")?,
            obs_source_get_height: lib.symbol("obs_source_get_height")?,
            obs_source_video_render: lib.symbol("obs_source_video_render")?,
            obs_source_inc_showing: lib.symbol("obs_source_inc_showing")?,
            obs_source_dec_showing: lib.symbol("obs_source_dec_showing")?,
            obs_source_inc_active: lib.symbol("obs_source_inc_active")?,
            obs_source_dec_active: lib.symbol("obs_source_dec_active")?,
            obs_source_output_audio: lib.symbol("obs_source_output_audio")?,
            obs_source_filter_add: lib.symbol("obs_source_filter_add")?,
            obs_source_filter_remove: lib.symbol("obs_source_filter_remove")?,
            obs_source_add_audio_capture_callback: lib
                .symbol("obs_source_add_audio_capture_callback")?,
            obs_source_remove_audio_capture_callback: lib
                .symbol("obs_source_remove_audio_capture_callback")?,
            obs_add_main_render_callback: lib.symbol("obs_add_main_render_callback")?,
            obs_remove_main_render_callback: lib.symbol("obs_remove_main_render_callback")?,
            obs_enter_graphics: lib.symbol("obs_enter_graphics")?,
            obs_leave_graphics: lib.symbol("obs_leave_graphics")?,
            obs_data_create: lib.symbol("obs_data_create")?,
            obs_data_create_from_json: lib.symbol("obs_data_create_from_json")?,
            obs_data_get_json: lib.symbol("obs_data_get_json")?,
            obs_data_apply: lib.symbol("obs_data_apply")?,
            obs_data_release: lib.symbol("obs_data_release")?,
            obs_properties_destroy: lib.symbol("obs_properties_destroy")?,
            obs_properties_first: lib.symbol("obs_properties_first")?,
            obs_properties_get: lib.symbol("obs_properties_get")?,
            obs_properties_apply_settings: lib.symbol("obs_properties_apply_settings")?,
            obs_property_next: lib.symbol("obs_property_next")?,
            obs_property_name: lib.symbol("obs_property_name")?,
            obs_property_description: lib.symbol("obs_property_description")?,
            obs_property_long_description: lib.symbol("obs_property_long_description")?,
            obs_property_get_type: lib.symbol("obs_property_get_type")?,
            obs_property_enabled: lib.symbol("obs_property_enabled")?,
            obs_property_visible: lib.symbol("obs_property_visible")?,
            obs_property_modified: lib.symbol("obs_property_modified")?,
            obs_property_button_clicked: lib.symbol("obs_property_button_clicked")?,
            obs_property_int_min: lib.symbol("obs_property_int_min")?,
            obs_property_int_max: lib.symbol("obs_property_int_max")?,
            obs_property_int_step: lib.symbol("obs_property_int_step")?,
            obs_property_int_type: lib.symbol("obs_property_int_type")?,
            obs_property_int_suffix: lib.symbol("obs_property_int_suffix")?,
            obs_property_float_min: lib.symbol("obs_property_float_min")?,
            obs_property_float_max: lib.symbol("obs_property_float_max")?,
            obs_property_float_step: lib.symbol("obs_property_float_step")?,
            obs_property_float_type: lib.symbol("obs_property_float_type")?,
            obs_property_float_suffix: lib.symbol("obs_property_float_suffix")?,
            obs_property_text_type: lib.symbol("obs_property_text_type")?,
            obs_property_path_type: lib.symbol("obs_property_path_type")?,
            obs_property_path_filter: lib.symbol("obs_property_path_filter")?,
            obs_property_path_default_path: lib.symbol("obs_property_path_default_path")?,
            obs_property_list_type: lib.symbol("obs_property_list_type")?,
            obs_property_list_format: lib.symbol("obs_property_list_format")?,
            obs_property_list_item_count: lib.symbol("obs_property_list_item_count")?,
            obs_property_list_item_name: lib.symbol("obs_property_list_item_name")?,
            obs_property_list_item_string: lib.symbol("obs_property_list_item_string")?,
            obs_property_list_item_int: lib.symbol("obs_property_list_item_int")?,
            obs_property_list_item_float: lib.symbol("obs_property_list_item_float")?,
            obs_property_list_item_bool: lib.symbol("obs_property_list_item_bool")?,
            obs_property_list_item_disabled: lib.symbol("obs_property_list_item_disabled")?,
            obs_property_group_type: lib.symbol("obs_property_group_type")?,
            obs_property_group_content: lib.symbol("obs_property_group_content")?,
            gs_texrender_create: lib.symbol("gs_texrender_create")?,
            gs_texrender_destroy: lib.symbol("gs_texrender_destroy")?,
            gs_texrender_reset: lib.symbol("gs_texrender_reset")?,
            gs_texrender_begin: lib.symbol("gs_texrender_begin")?,
            gs_texrender_end: lib.symbol("gs_texrender_end")?,
            gs_texrender_get_texture: lib.symbol("gs_texrender_get_texture")?,
            gs_stagesurface_create: lib.symbol("gs_stagesurface_create")?,
            gs_stagesurface_destroy: lib.symbol("gs_stagesurface_destroy")?,
            gs_stage_texture: lib.symbol("gs_stage_texture")?,
            gs_stagesurface_map: lib.symbol("gs_stagesurface_map")?,
            gs_stagesurface_unmap: lib.symbol("gs_stagesurface_unmap")?,
            gs_texture_create: lib.symbol("gs_texture_create")?,
            gs_texture_destroy: lib.symbol("gs_texture_destroy")?,
            gs_texture_set_image: lib.symbol("gs_texture_set_image")?,
            gs_effect_get_param_by_name: lib.symbol("gs_effect_get_param_by_name")?,
            gs_effect_set_texture: lib.symbol("gs_effect_set_texture")?,
            gs_draw_sprite: lib.symbol("gs_draw_sprite")?,
            gs_clear: lib.symbol("gs_clear")?,
            gs_ortho: lib.symbol("gs_ortho")?,
            gs_set_viewport: lib.symbol("gs_set_viewport")?,
            gs_blend_state_push: lib.symbol("gs_blend_state_push")?,
            gs_blend_state_pop: lib.symbol("gs_blend_state_pop")?,
            gs_blend_function_separate: lib.symbol("gs_blend_function_separate")?,
            gs_enable_blending: lib.symbol("gs_enable_blending")?,
            _lib: lib,
            _frontend_lib: frontend_lib,
        })
    }

    pub fn version_string(&self) -> String {
        // SAFETY: `obs_get_version_string` returns a static NUL-terminated string.
        let p = unsafe { (self.obs_get_version_string)() };
        if p.is_null() {
            return "unknown".into();
        }
        // SAFETY: `p` is non-null and NUL-terminated.
        unsafe { CStr::from_ptr(p) }.to_string_lossy().into_owned()
    }
}

/// Optional native Linux Wayland or X11 display handle kept alive for `libobs-opengl` EGL.
pub struct NixDisplay {
    pub platform: c_int,
    pub display: *mut c_void,
    _lib: DynLib,
}

// SAFETY: Display handle is passed once to `obs_set_nix_platform_display` before `obs_reset_video`.
unsafe impl Send for NixDisplay {}

impl NixDisplay {
    #[cfg(target_os = "linux")]
    pub fn open() -> Option<Self> {
        if std::env::var_os("WAYLAND_DISPLAY").is_some()
            && let Ok(lib) = DynLib::open_local(&["libwayland-client.so.0", "libwayland-client.so"])
            && let Ok(connect) =
                lib.symbol::<unsafe extern "C" fn(*const c_char) -> *mut c_void>("wl_display_connect")
        {
            // SAFETY: Passing NULL connects to the default `WAYLAND_DISPLAY` socket.
            let display = unsafe { connect(std::ptr::null()) };
            if !display.is_null() {
                return Some(Self { platform: OBS_NIX_PLATFORM_WAYLAND, display, _lib: lib });
            }
        }
        if std::env::var_os("DISPLAY").is_some()
            && let Ok(lib) = DynLib::open_local(&["libX11.so.6", "libX11.so"])
            && let Ok(open_dpy) =
                lib.symbol::<unsafe extern "C" fn(*const c_char) -> *mut c_void>("XOpenDisplay")
        {
            // SAFETY: Passing NULL connects to the default `DISPLAY` X server.
            let display = unsafe { open_dpy(std::ptr::null()) };
            if !display.is_null() {
                return Some(Self { platform: OBS_NIX_PLATFORM_X11_EGL, display, _lib: lib });
            }
        }
        None
    }

    #[cfg(not(target_os = "linux"))]
    pub fn open() -> Option<Self> {
        None
    }
}

/// Helper to read a nullable `const char *` into `Option<String>`.
///
/// # Safety
/// `ptr` must be null or point to a valid NUL-terminated C string.
pub unsafe fn cstr_opt(ptr: *const c_char) -> Option<String> {
    if ptr.is_null() {
        None
    } else {
        // SAFETY: Caller guarantees `ptr` is a valid NUL-terminated string.
        Some(unsafe { CStr::from_ptr(ptr) }.to_string_lossy().into_owned())
    }
}
