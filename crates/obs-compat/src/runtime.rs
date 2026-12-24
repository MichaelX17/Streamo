// SPDX-License-Identifier: GPL-3.0-only
//! Real `libobs` runtime hosted inside the out-of-process `streamo-obs-host` worker.
//!
//! Responsibilities:
//! - Initialize `libobs` + headless EGL/OpenGL (or D3D11) graphics context + 48 kHz stereo audio.
//! - Register internal virtual sources:
//!   - `streamo_virtual_audio`: mirrors Streamo audio inputs so `obs_enum_sources`,
//!     `obs_get_source_by_name`, and `obs_volmeter_t` (e.g. `TalkTure`) work natively.
//!   - `streamo_virtual_video`: feeds Streamo BGRA8 frames into OBS `gs_effect` video filters.
//! - Load third-party OBS plugins (`obs_open_module` + `obs_init_module`), track registered
//!   sources/filters/transitions, and render live frames to shared-memory BGRA8 channels.
//! - Serialize `obs_properties_t` and dispatch `obs_property_modified` / `button_clicked`.
//! - Process OBS audio filters (`filter_audio`) and video filters (`gs_effect`) synchronously.

use crate::ffi::{self, *};
use crate::protocol::{self, *};
use crate::shm::{ShmAudioRing, ShmFrameChannel};
use anyhow::{Result, bail};
use parking_lot::Mutex;
use serde_json::{Map, Value};
use std::collections::{HashMap, HashSet};
use std::ffi::{CStr, CString, c_char, c_void};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

const VIRTUAL_AUDIO_ID: &str = "streamo_virtual_audio";
const VIRTUAL_VIDEO_ID: &str = "streamo_virtual_video";

static GLOBAL_LIB: OnceLock<Arc<LibObs>> = OnceLock::new();

struct VirtualVideoState {
    width: u32,
    height: u32,
    bgra: Vec<u8>,
    dirty: bool,
    texture: *mut GsTexture,
    tex_w: u32,
    tex_h: u32,
}

// SAFETY: `texture` is only accessed on the OBS graphics thread inside `obs_enter_graphics()`.
unsafe impl Send for VirtualVideoState {}

struct VirtualVideoHandle {
    state: Mutex<VirtualVideoState>,
}

unsafe extern "C" fn va_get_name(_: *mut c_void) -> *const c_char {
    c"Streamo Virtual Audio".as_ptr()
}

unsafe extern "C" fn va_create(_: *mut ObsData, _: *mut ObsSource) -> *mut c_void {
    Box::into_raw(Box::new(0u8)).cast()
}

unsafe extern "C" fn va_destroy(data: *mut c_void) {
    if !data.is_null() {
        // SAFETY: `data` was allocated by `Box::into_raw(Box::new(0u8))` in `va_create`.
        unsafe {
            drop(Box::from_raw(data.cast::<u8>()));
        }
    }
}

unsafe extern "C" fn vv_get_name(_: *mut c_void) -> *const c_char {
    c"Streamo Virtual Video".as_ptr()
}

unsafe extern "C" fn vv_create(_: *mut ObsData, _: *mut ObsSource) -> *mut c_void {
    let h = Box::new(VirtualVideoHandle {
        state: Mutex::new(VirtualVideoState {
            width: 0,
            height: 0,
            bgra: Vec::new(),
            dirty: false,
            texture: std::ptr::null_mut(),
            tex_w: 0,
            tex_h: 0,
        }),
    });
    let raw = Box::into_raw(h);
    LAST_VV_HANDLE.with(|c| c.set(raw as *const VirtualVideoHandle));
    raw.cast()
}

unsafe extern "C" fn vv_destroy(data: *mut c_void) {
    if data.is_null() {
        return;
    }
    // SAFETY: `data` was allocated by `vv_create`.
    let handle = unsafe { Box::from_raw(data.cast::<VirtualVideoHandle>()) };
    let tex = handle.state.lock().texture;
    if !tex.is_null()
        && let Some(lib) = GLOBAL_LIB.get()
    {
        // SAFETY: `lib` is live and `tex` was created by `gs_texture_create`.
        unsafe {
            (lib.obs_enter_graphics)();
            (lib.gs_texture_destroy)(tex);
            (lib.obs_leave_graphics)();
        }
    }
}

unsafe extern "C" fn vv_get_width(data: *mut c_void) -> u32 {
    if data.is_null() {
        return 0;
    }
    // SAFETY: `data` is a valid `VirtualVideoHandle` alive until `vv_destroy`.
    let handle = unsafe { &*data.cast::<VirtualVideoHandle>() };
    handle.state.lock().width
}

unsafe extern "C" fn vv_get_height(data: *mut c_void) -> u32 {
    if data.is_null() {
        return 0;
    }
    // SAFETY: `data` is a valid `VirtualVideoHandle` alive until `vv_destroy`.
    let handle = unsafe { &*data.cast::<VirtualVideoHandle>() };
    handle.state.lock().height
}

unsafe extern "C" fn vv_video_render(data: *mut c_void, effect: *mut GsEffect) {
    if data.is_null() || effect.is_null() {
        return;
    }
    let Some(lib) = GLOBAL_LIB.get() else { return };
    // SAFETY: `data` is a valid `VirtualVideoHandle` alive until `vv_destroy`.
    let handle = unsafe { &*data.cast::<VirtualVideoHandle>() };
    let mut st = handle.state.lock();
    if st.width == 0 || st.height == 0 || st.bgra.is_empty() {
        return;
    }
    if st.texture.is_null() || st.tex_w != st.width || st.tex_h != st.height {
        if !st.texture.is_null() {
            // SAFETY: Called inside OBS graphics context during `video_render`.
            unsafe { (lib.gs_texture_destroy)(st.texture) };
        }
        // SAFETY: Called inside OBS graphics context with valid dimensions.
        st.texture = unsafe {
            (lib.gs_texture_create)(
                st.width,
                st.height,
                GS_BGRA,
                1,
                std::ptr::null_mut(),
                GS_DYNAMIC,
            )
        };
        st.tex_w = st.width;
        st.tex_h = st.height;
        st.dirty = true;
    }
    if !st.texture.is_null() && st.dirty {
        let stride = st.width * 4;
        // SAFETY: `st.bgra` has at least `stride * st.height` bytes and `st.texture` is valid.
        unsafe {
            (lib.gs_texture_set_image)(st.texture, st.bgra.as_ptr(), stride, false);
        }
        st.dirty = false;
    }
    if !st.texture.is_null() {
        // SAFETY: `effect` is non-null and we are inside OBS's graphics render pass.
        unsafe {
            let param = (lib.gs_effect_get_param_by_name)(effect, c"image".as_ptr());
            if !param.is_null() {
                (lib.gs_effect_set_texture)(param, st.texture);
                (lib.gs_draw_sprite)(st.texture, 0, st.width, st.height);
            }
        }
    }
}

struct LiveSource {
    source: *mut ObsSource,
    scene_item: *mut ObsSceneItem,
    shm: ShmFrameChannel,
    texrender: *mut GsTexRender,
    /// Double-buffered staging surfaces eliminate synchronous OpenGL GPU→CPU stalls.
    stages: [*mut GsStageSurf; 2],
    stage_idx: usize,
    staged_ready: bool,
    stage_w: u32,
    stage_h: u32,
    scratch: Vec<u8>,
    /// `(width, height, content_hash)` of the last published SHM frame for static-frame dedup.
    last_frame_sig: Option<(u32, u32, u64)>,
}

// SAFETY: `LiveSource` graphics handles are only touched inside `obs_enter_graphics` / render cb.
unsafe impl Send for LiveSource {}

struct VirtualAudioNode {
    source: *mut ObsSource,
    scene_item: *mut ObsSceneItem,
}

// SAFETY: `obs_source_t*` and `obs_sceneitem_t*` are managed by libobs thread-safe APIs.
unsafe impl Send for VirtualAudioNode {}

struct AudioCaptureBuf {
    out: Mutex<Vec<f32>>,
}

unsafe extern "C" fn audio_filter_capture_cb(
    param: *mut c_void,
    _source: *mut ObsSource,
    audio_data: *const AudioData,
    _muted: bool,
) {
    if param.is_null() || audio_data.is_null() {
        return;
    }
    // SAFETY: `param` points to `AudioCaptureBuf` owned by `LiveAudioFilter` until callback removal.
    let buf = unsafe { &*param.cast::<AudioCaptureBuf>() };
    // SAFETY: `audio_data` is valid for the duration of this callback.
    let ad = unsafe { &*audio_data };
    let frames = ad.frames as usize;
    if frames == 0 || ad.data[0].is_null() {
        return;
    }
    // SAFETY: Plane 0 holds `frames` f32 samples in planar float format.
    let ch0 = unsafe { std::slice::from_raw_parts(ad.data[0].cast::<f32>(), frames) };
    let ch1 = if !ad.data[1].is_null() {
        // SAFETY: Plane 1 holds `frames` f32 samples when stereo.
        unsafe { std::slice::from_raw_parts(ad.data[1].cast::<f32>(), frames) }
    } else {
        ch0
    };
    let mut out = buf.out.lock();
    out.clear();
    out.reserve(frames * 2);
    for i in 0..frames {
        out.push(ch0[i]);
        out.push(ch1[i]);
    }
}

struct LiveAudioFilter {
    host_source: *mut ObsSource,
    filter: *mut ObsSource,
    capture_buf: Box<AudioCaptureBuf>,
}

// SAFETY: Handles are owned exclusively by `ObsRuntime`.
unsafe impl Send for LiveAudioFilter {}

struct LiveVideoFilter {
    host_source: *mut ObsSource,
    video_handle: *const VirtualVideoHandle,
    filter: *mut ObsSource,
    in_shm: ShmFrameChannel,
    out_shm: ShmFrameChannel,
    texrender: *mut GsTexRender,
    stage: *mut GsStageSurf,
    stage_w: u32,
    stage_h: u32,
    scratch: Vec<u8>,
}

// SAFETY: Graphics resources are only accessed inside `obs_enter_graphics()`.
unsafe impl Send for LiveVideoFilter {}

struct RenderShared {
    lib: Arc<LibObs>,
    sources: Mutex<HashMap<u64, LiveSource>>,
    target_fps: AtomicU32,
    paused: AtomicBool,
    origin: Instant,
    last_render_ns: AtomicU64,
}

/// Fast 64-bit content hash over tightly-packed BGRA bytes (FxHash-style, ~0.04 ms / MiB).
#[inline]
fn hash_bgra_frame(bytes: &[u8]) -> u64 {
    const K: u64 = 0x517c_c1b7_2722_0a95;
    let mut h: u64 = 0xcbf2_9ce4_8422_2325 ^ (bytes.len() as u64);
    let (chunks, remainder) = bytes.as_chunks::<8>();
    for c in chunks {
        let word = u64::from_ne_bytes(*c);
        h = (h ^ word).wrapping_mul(K);
    }
    for &b in remainder {
        h = (h ^ u64::from(b)).wrapping_mul(K);
    }
    h ^ (h >> 32)
}

unsafe extern "C" fn main_render_cb(param: *mut c_void, _cx: u32, _cy: u32) {
    if param.is_null() {
        return;
    }
    // SAFETY: `param` points to `Arc<RenderShared>` kept alive until `obs_remove_main_render_callback`.
    let shared = unsafe { &*param.cast::<RenderShared>() };
    if shared.paused.load(Ordering::Relaxed) {
        return;
    }
    let target_fps = shared.target_fps.load(Ordering::Relaxed).clamp(1, 60);
    if target_fps < 60 {
        let now_ns = shared.origin.elapsed().as_nanos() as u64;
        let last_ns = shared.last_render_ns.load(Ordering::Relaxed);
        let min_interval_ns = (1_000_000_000u64 / u64::from(target_fps)).saturating_sub(2_000_000);
        if last_ns != 0 && now_ns.saturating_sub(last_ns) < min_interval_ns {
            return;
        }
        shared.last_render_ns.store(now_ns, Ordering::Relaxed);
    }
    let mut map = shared.sources.lock();
    if map.is_empty() {
        return;
    }
    for live in map.values_mut() {
        render_source_to_shm(&shared.lib, live);
    }
}

fn render_source_to_shm(lib: &LibObs, live: &mut LiveSource) {
    // SAFETY: Called on OBS's graphics thread with a live `obs_source_t*`.
    let (w, h) = unsafe {
        ((lib.obs_source_get_width)(live.source), (lib.obs_source_get_height)(live.source))
    };
    if w == 0 || h == 0 || w > 4096 || h > 4096 {
        return;
    }
    let needed = (w as usize) * (h as usize) * 4;
    if needed > live.shm.slot_cap() {
        return;
    }
    // SAFETY: Inside OBS graphics context.
    unsafe {
        if live.texrender.is_null() {
            live.texrender = (lib.gs_texrender_create)(GS_BGRA, GS_ZS_NONE);
        }
        if live.texrender.is_null() {
            return;
        }
        (lib.gs_texrender_reset)(live.texrender);
        if !(lib.gs_texrender_begin)(live.texrender, w, h) {
            return;
        }
        let clear = Vec4 { x: 0.0, y: 0.0, z: 0.0, w: 0.0 };
        (lib.gs_clear)(GS_CLEAR_COLOR, &clear, 0.0, 0);
        (lib.gs_ortho)(0.0, w as f32, 0.0, h as f32, -100.0, 100.0);
        (lib.gs_set_viewport)(0, 0, w as i32, h as i32);
        (lib.gs_blend_state_push)();
        (lib.gs_enable_blending)(true);
        (lib.gs_blend_function_separate)(
            GS_BLEND_SRCALPHA,
            GS_BLEND_INVSRCALPHA,
            GS_BLEND_ONE,
            GS_BLEND_INVSRCALPHA,
        );
        (lib.obs_source_video_render)(live.source);
        (lib.gs_blend_state_pop)();
        (lib.gs_texrender_end)(live.texrender);

        let tex = (lib.gs_texrender_get_texture)(live.texrender);
        if tex.is_null() {
            return;
        }
        if live.stages[0].is_null()
            || live.stages[1].is_null()
            || live.stage_w != w
            || live.stage_h != h
        {
            for s in &mut live.stages {
                if !s.is_null() {
                    (lib.gs_stagesurface_destroy)(*s);
                    *s = std::ptr::null_mut();
                }
            }
            live.stages[0] = (lib.gs_stagesurface_create)(w, h, GS_BGRA);
            live.stages[1] = (lib.gs_stagesurface_create)(w, h, GS_BGRA);
            live.stage_w = w;
            live.stage_h = h;
            live.stage_idx = 0;
            live.staged_ready = false;
            live.last_frame_sig = None;
        }
        if live.stages[0].is_null() || live.stages[1].is_null() {
            return;
        }

        // Queue async GPU→staging copy for current tick into `stages[cur]`, then map `stages[prev]`
        // (which already completed on GPU during the previous tick → zero OpenGL pipeline stall).
        let cur = live.stage_idx;
        let prev = 1 - cur;
        (lib.gs_stage_texture)(live.stages[cur], tex);

        if live.staged_ready {
            let mut ptr: *mut u8 = std::ptr::null_mut();
            let mut linesize: u32 = 0;
            if (lib.gs_stagesurface_map)(live.stages[prev], &mut ptr, &mut linesize) && !ptr.is_null() {
                let row_bytes = (w as usize) * 4;
                let stride = linesize as usize;
                if stride == row_bytes {
                    let slice = std::slice::from_raw_parts(ptr, needed);
                    let sig = (w, h, hash_bgra_frame(slice));
                    if live.last_frame_sig != Some(sig)
                        && live.shm.write_frame(w, h, slice).is_ok()
                    {
                        live.last_frame_sig = Some(sig);
                    }
                } else if stride >= row_bytes {
                    live.scratch.resize(needed, 0);
                    for y in 0..(h as usize) {
                        let src = std::slice::from_raw_parts(ptr.add(y * stride), row_bytes);
                        live.scratch[y * row_bytes..(y + 1) * row_bytes].copy_from_slice(src);
                    }
                    let sig = (w, h, hash_bgra_frame(&live.scratch));
                    if live.last_frame_sig != Some(sig)
                        && live.shm.write_frame(w, h, &live.scratch).is_ok()
                    {
                        live.last_frame_sig = Some(sig);
                    }
                }
                (lib.gs_stagesurface_unmap)(live.stages[prev]);
            }
        }
        live.staged_ready = true;
        live.stage_idx = prev;
    }
}

/// Complete hosted `libobs` session inside `streamo-obs-host`.
pub struct ObsRuntime {
    lib: Arc<LibObs>,
    _nix_display: Option<NixDisplay>,
    root_scene: *mut ObsScene,
    graphics_ready: bool,
    frontend_api_ready: bool,
    render_shared: Arc<RenderShared>,
    virtual_audio: Arc<Mutex<HashMap<String, VirtualAudioNode>>>,
    audio_ring_stop: Option<Arc<AtomicBool>>,
    audio_ring_thread: Option<std::thread::JoinHandle<()>>,
    audio_filters: HashMap<u64, LiveAudioFilter>,
    video_filters: HashMap<u64, LiveVideoFilter>,
    frontend_state: FrontendState,
    menu_actions: Vec<String>,
    start_instant: Instant,
}

impl ObsRuntime {
    /// Boot `libobs`, headless graphics, audio subsystem, and internal virtual sources.
    pub fn start(module_config_dir: &str) -> Result<Self> {
        let lib = Arc::new(LibObs::load()?);
        let _ = GLOBAL_LIB.set(lib.clone());
        let frontend_api_ready = lib._frontend_lib.is_some();

        let nix_display = NixDisplay::open();
        if let (Some(nd), Some(set_plat), Some(set_dpy)) =
            (&nix_display, lib.obs_set_nix_platform, lib.obs_set_nix_platform_display)
        {
            // SAFETY: `nd.display` is a valid Wayland or X11 display connection kept alive by `self`.
            unsafe {
                set_plat(nd.platform);
                set_dpy(nd.display);
            }
        }

        // Add standard system libobs data paths so `default.effect` etc. load cleanly.
        if let Some(add_data) = lib.obs_add_data_path {
            for p in [
                "/usr/share/obs/libobs/",
                "/usr/local/share/obs/libobs/",
                "/Applications/OBS.app/Contents/Resources/data/libobs/",
                r"C:\Program Files\obs-studio\data\libobs\",
            ] {
                if std::path::Path::new(p).exists()
                    && let Ok(c) = CString::new(p)
                {
                    // SAFETY: `c` is a valid NUL-terminated directory path.
                    unsafe { add_data(c.as_ptr()) };
                }
            }
        }

        let locale = CString::new("en-US")?;
        let cfg_dir = CString::new(module_config_dir)?;
        // SAFETY: `locale` and `cfg_dir` are valid NUL-terminated C strings.
        let started = unsafe { (lib.obs_startup)(locale.as_ptr(), cfg_dir.as_ptr(), std::ptr::null_mut()) };
        if !started {
            bail!("obs_startup failed");
        }

        // Reset audio (48 kHz stereo) so `obs_volmeter_t` and audio filters run natively.
        let oai = ObsAudioInfo { samples_per_sec: 48_000, speakers: SPEAKERS_STEREO };
        // SAFETY: `oai` is a valid initialized `obs_audio_info`.
        let _ = unsafe { (lib.obs_reset_audio)(&oai) };

        // Reset video with headless OpenGL (Linux/macOS) or D3D11 (Windows).
        #[cfg(target_os = "windows")]
        let gfx_mod = CString::new("libobs-d3d11")?;
        #[cfg(not(target_os = "windows"))]
        let gfx_mod = CString::new("libobs-opengl")?;

        // Use a tiny 64×64 base canvas: every hosted OBS source renders at its own native
        // resolution into its dedicated `gs_texrender`, so a 1920×1080 bicubic NV12 main canvas
        // would burn GPU fillrate 60×/s for an output nobody reads.
        let mut ovi = ObsVideoInfo {
            graphics_module: gfx_mod.as_ptr(),
            fps_num: 60,
            fps_den: 1,
            base_width: 64,
            base_height: 64,
            output_width: 64,
            output_height: 64,
            output_format: VIDEO_FORMAT_NV12,
            adapter: 0,
            gpu_conversion: false,
            colorspace: VIDEO_CS_709,
            range: VIDEO_RANGE_PARTIAL,
            scale_type: OBS_SCALE_BILINEAR,
        };
        // SAFETY: `ovi` is fully initialized and `graphics_module` points to `gfx_mod`.
        let v_res = unsafe { (lib.obs_reset_video)(&mut ovi) };
        let graphics_ready = v_res == 0;

        // Register virtual audio & video bridge source types.
        let va_id = CString::new(VIRTUAL_AUDIO_ID)?;
        let va_info = ObsSourceInfo {
            id: va_id.as_ptr(),
            r#type: OBS_SOURCE_TYPE_INPUT,
            output_flags: OBS_SOURCE_AUDIO,
            get_name: Some(va_get_name),
            create: Some(va_create),
            destroy: Some(va_destroy),
            ..Default::default()
        };
        // SAFETY: `va_info` is valid for `obs_register_source_s` (libobs copies `id` and struct).
        unsafe {
            (lib.obs_register_source_s)(&va_info, std::mem::size_of::<ObsSourceInfo>());
        }

        let vv_id = CString::new(VIRTUAL_VIDEO_ID)?;
        let vv_info = ObsSourceInfo {
            id: vv_id.as_ptr(),
            r#type: OBS_SOURCE_TYPE_INPUT,
            output_flags: OBS_SOURCE_VIDEO,
            get_name: Some(vv_get_name),
            create: Some(vv_create),
            destroy: Some(vv_destroy),
            get_width: Some(vv_get_width),
            get_height: Some(vv_get_height),
            video_render: Some(vv_video_render),
            ..Default::default()
        };
        // SAFETY: `vv_info` is valid for `obs_register_source_s`.
        unsafe {
            (lib.obs_register_source_s)(&vv_info, std::mem::size_of::<ObsSourceInfo>());
        }

        // Create root scene and bind to output channel 0 so sources tick & volmeters run.
        // SAFETY: `obs_startup` succeeded; `root_scene` is released on Drop.
        let root_scene = unsafe {
            let scene = (lib.obs_scene_create)(c"streamo_root".as_ptr());
            if !scene.is_null() {
                let src = (lib.obs_scene_get_source)(scene);
                (lib.obs_set_output_source)(0, src);
            }
            scene
        };

        let render_shared = Arc::new(RenderShared {
            lib: lib.clone(),
            sources: Mutex::new(HashMap::new()),
            target_fps: AtomicU32::new(60),
            paused: AtomicBool::new(false),
            origin: Instant::now(),
            last_render_ns: AtomicU64::new(0),
        });
        if graphics_ready {
            let raw = Arc::as_ptr(&render_shared) as *mut c_void;
            // SAFETY: `render_shared` stays alive in `self` until `obs_remove_main_render_callback` in Drop.
            unsafe {
                (lib.obs_add_main_render_callback)(main_render_cb, raw);
            }
        }

        Ok(Self {
            lib,
            _nix_display: nix_display,
            root_scene,
            graphics_ready,
            frontend_api_ready,
            render_shared,
            virtual_audio: Arc::new(Mutex::new(HashMap::new())),
            audio_ring_stop: None,
            audio_ring_thread: None,
            audio_filters: HashMap::new(),
            video_filters: HashMap::new(),
            frontend_state: FrontendState::default(),
            menu_actions: Vec::new(),
            start_instant: Instant::now(),
        })
    }

    pub fn handle(&mut self, req: HostRequest) -> HostResponse {
        match self.handle_inner(req) {
            Ok(resp) => resp,
            Err(e) => HostResponse::Error { message: e.to_string() },
        }
    }

    fn handle_inner(&mut self, req: HostRequest) -> Result<HostResponse> {
        match req {
            HostRequest::Ping => Ok(HostResponse::Pong {
                libobs_version: self.lib.version_string(),
                graphics_ready: self.graphics_ready,
                frontend_api_ready: self.frontend_api_ready,
            }),
            HostRequest::Shutdown => Ok(HostResponse::Ok),
            HostRequest::LoadPlugin { plugin_id, binary_path, data_dir } => {
                Ok(HostResponse::PluginLoaded(self.load_plugin(&plugin_id, &binary_path, &data_dir)))
            }
            HostRequest::ListRegisteredTypes => {
                Ok(HostResponse::RegisteredTypes { items: self.list_all_types() })
            }
            HostRequest::AttachAudioRing { shm_path } => {
                self.attach_audio_ring(&shm_path)?;
                Ok(HostResponse::Ok)
            }
            HostRequest::SetRenderThrottle { target_fps, paused } => {
                self.render_shared.target_fps.store(target_fps.clamp(1, 60), Ordering::Relaxed);
                self.render_shared.paused.store(paused, Ordering::Relaxed);
                Ok(HostResponse::Ok)
            }
            HostRequest::SyncAudioSources { names } => {
                self.sync_audio_sources(&names)?;
                Ok(HostResponse::Ok)
            }
            HostRequest::PushAudio { name, sample_rate, channels, samples } => {
                self.push_audio(&name, sample_rate, channels, &samples);
                Ok(HostResponse::Ok)
            }
            HostRequest::CreateSource { instance_id, obs_id, name, settings, shm_path } => {
                self.create_source(instance_id, &obs_id, &name, &settings, &shm_path)?;
                Ok(HostResponse::Ok)
            }
            HostRequest::UpdateSource { instance_id, settings } => {
                self.update_source(instance_id, &settings)?;
                Ok(HostResponse::Ok)
            }
            HostRequest::DestroySource { instance_id } => {
                self.destroy_source(instance_id);
                Ok(HostResponse::Ok)
            }
            HostRequest::GetProperties { instance_id, obs_id, settings } => {
                let (properties, merged) = self.get_properties(instance_id, &obs_id, &settings)?;
                Ok(HostResponse::Properties { properties, settings: merged, refreshed: false })
            }
            HostRequest::PropertyModified { instance_id, obs_id, property_name, settings } => {
                let (properties, merged, refreshed) =
                    self.property_modified(instance_id, &obs_id, &property_name, &settings)?;
                Ok(HostResponse::Properties { properties, settings: merged, refreshed })
            }
            HostRequest::PropertyButtonClicked { instance_id, property_name } => {
                self.property_button_clicked(instance_id, &property_name)?;
                Ok(HostResponse::Ok)
            }
            HostRequest::CreateAudioFilter { filter_id, obs_id, name, settings } => {
                self.create_audio_filter(filter_id, &obs_id, &name, &settings)?;
                Ok(HostResponse::Ok)
            }
            HostRequest::UpdateAudioFilter { filter_id, settings } => {
                self.update_audio_filter(filter_id, &settings)?;
                Ok(HostResponse::Ok)
            }
            HostRequest::DestroyAudioFilter { filter_id } => {
                self.destroy_audio_filter(filter_id);
                Ok(HostResponse::Ok)
            }
            HostRequest::ProcessAudioFilter { filter_id, sample_rate, channels, samples } => {
                let out = self.process_audio_filter(filter_id, sample_rate, channels, &samples)?;
                Ok(HostResponse::AudioFiltered { samples: out })
            }
            HostRequest::CreateVideoFilter {
                filter_id,
                obs_id,
                name,
                settings,
                in_shm_path,
                out_shm_path,
            } => {
                self.create_video_filter(
                    filter_id,
                    &obs_id,
                    &name,
                    &settings,
                    &in_shm_path,
                    &out_shm_path,
                )?;
                Ok(HostResponse::Ok)
            }
            HostRequest::UpdateVideoFilter { filter_id, settings } => {
                self.update_video_filter(filter_id, &settings)?;
                Ok(HostResponse::Ok)
            }
            HostRequest::DestroyVideoFilter { filter_id } => {
                self.destroy_video_filter(filter_id);
                Ok(HostResponse::Ok)
            }
            HostRequest::ProcessVideoFilterFrame { filter_id, width, height } => {
                let seq = self.process_video_filter_frame(filter_id, width, height)?;
                Ok(HostResponse::VideoFiltered { width, height, seq })
            }
            HostRequest::SyncFrontendState { state } => {
                self.frontend_state = state;
                Ok(HostResponse::Ok)
            }
            HostRequest::ListMenuActions => {
                Ok(HostResponse::MenuActions { actions: self.menu_actions.clone() })
            }
            HostRequest::TriggerMenuAction { index } => {
                if index >= self.menu_actions.len() {
                    bail!("menu action index {index} out of range");
                }
                Ok(HostResponse::Ok)
            }
        }
    }

    fn list_all_types(&self) -> Vec<ObsRegisteredItem> {
        let mut out = Vec::new();
        // Inputs
        let mut idx = 0usize;
        loop {
            let mut id_ptr: *const c_char = std::ptr::null();
            // SAFETY: `obs_enum_input_types` writes a static `const char*` when returning true.
            if !unsafe { (self.lib.obs_enum_input_types)(idx, &mut id_ptr) } {
                break;
            }
            idx += 1;
            // SAFETY: `id_ptr` was written by `obs_enum_input_types` as a static C string.
            if let Some(id) = unsafe { ffi::cstr_opt(id_ptr) } {
                if id == VIRTUAL_AUDIO_ID || id == VIRTUAL_VIDEO_ID {
                    continue;
                }
                // SAFETY: `id_ptr` is a valid static OBS source type ID.
                let display_name = unsafe {
                    ffi::cstr_opt((self.lib.obs_source_get_display_name)(id_ptr))
                        .unwrap_or_else(|| id.clone())
                };
                // SAFETY: `id_ptr` is a valid static OBS source type ID.
                let flags = unsafe { (self.lib.obs_get_source_output_flags)(id_ptr) };
                out.push(ObsRegisteredItem {
                    id,
                    display_name,
                    kind: ObsItemKind::InputSource,
                    output_flags: flags,
                });
            }
        }
        // Filters
        idx = 0;
        loop {
            let mut id_ptr: *const c_char = std::ptr::null();
            // SAFETY: `obs_enum_filter_types` writes a static `const char*` when returning true.
            if !unsafe { (self.lib.obs_enum_filter_types)(idx, &mut id_ptr) } {
                break;
            }
            idx += 1;
            // SAFETY: `id_ptr` was written by `obs_enum_filter_types` as a static C string.
            if let Some(id) = unsafe { ffi::cstr_opt(id_ptr) } {
                // SAFETY: `id_ptr` is a valid static OBS filter type ID.
                let display_name = unsafe {
                    ffi::cstr_opt((self.lib.obs_source_get_display_name)(id_ptr))
                        .unwrap_or_else(|| id.clone())
                };
                // SAFETY: `id_ptr` is a valid static OBS filter type ID.
                let flags = unsafe { (self.lib.obs_get_source_output_flags)(id_ptr) };
                let kind = if (flags & OBS_SOURCE_AUDIO) != 0 && (flags & OBS_SOURCE_VIDEO) == 0 {
                    ObsItemKind::AudioFilter
                } else {
                    ObsItemKind::VideoFilter
                };
                out.push(ObsRegisteredItem { id, display_name, kind, output_flags: flags });
            }
        }
        // Transitions
        idx = 0;
        loop {
            let mut id_ptr: *const c_char = std::ptr::null();
            // SAFETY: `obs_enum_transition_types` writes a static `const char*` when returning true.
            if !unsafe { (self.lib.obs_enum_transition_types)(idx, &mut id_ptr) } {
                break;
            }
            idx += 1;
            // SAFETY: `id_ptr` was written by `obs_enum_transition_types` as a static C string.
            if let Some(id) = unsafe { ffi::cstr_opt(id_ptr) } {
                // SAFETY: `id_ptr` is a valid static OBS transition type ID.
                let display_name = unsafe {
                    ffi::cstr_opt((self.lib.obs_source_get_display_name)(id_ptr))
                        .unwrap_or_else(|| id.clone())
                };
                // SAFETY: `id_ptr` is a valid static OBS transition type ID.
                let flags = unsafe { (self.lib.obs_get_source_output_flags)(id_ptr) };
                out.push(ObsRegisteredItem {
                    id,
                    display_name,
                    kind: ObsItemKind::Transition,
                    output_flags: flags,
                });
            }
        }
        out
    }

    fn load_plugin(&mut self, plugin_id: &str, binary_path: &str, data_dir: &str) -> ObsPluginLoadResult {
        let api_version = self.lib.version_string();
        let before: HashSet<String> = self.list_all_types().into_iter().map(|i| i.id).collect();
        let mut logs = Vec::new();

        let Ok(c_bin) = CString::new(binary_path) else {
            return ObsPluginLoadResult {
                plugin_id: plugin_id.into(),
                loaded: false,
                api_version,
                registered_items: Vec::new(),
                logs,
                error: Some("invalid binary path".into()),
            };
        };
        let Ok(c_data) = CString::new(data_dir) else {
            return ObsPluginLoadResult {
                plugin_id: plugin_id.into(),
                loaded: false,
                api_version,
                registered_items: Vec::new(),
                logs,
                error: Some("invalid data_dir path".into()),
            };
        };

        let mut module: *mut ObsModule = std::ptr::null_mut();
        // SAFETY: `c_bin` and `c_data` are valid NUL-terminated paths.
        let code = unsafe { (self.lib.obs_open_module)(&mut module, c_bin.as_ptr(), c_data.as_ptr()) };
        if code != MODULE_SUCCESS || module.is_null() {
            let detail = probe_dlopen_error(binary_path)
                .map(|d| format!(" — {d}"))
                .unwrap_or_default();
            let err = format!(
                "obs_open_module failed (code {code}) for {binary_path}{detail} (installed libobs: {api_version})"
            );
            logs.push(err.clone());
            return ObsPluginLoadResult {
                plugin_id: plugin_id.into(),
                loaded: false,
                api_version,
                registered_items: Vec::new(),
                logs,
                error: Some(err),
            };
        }
        // SAFETY: `module` was returned non-null by `obs_open_module`.
        let ok = unsafe { (self.lib.obs_init_module)(module) };
        if !ok {
            let err = format!("obs_init_module returned false for {binary_path}");
            logs.push(err.clone());
            return ObsPluginLoadResult {
                plugin_id: plugin_id.into(),
                loaded: false,
                api_version,
                registered_items: Vec::new(),
                logs,
                error: Some(err),
            };
        }
        // SAFETY: Notifies loaded modules that initialization completed.
        unsafe { (self.lib.obs_post_load_modules)() };

        let registered_items: Vec<ObsRegisteredItem> = self
            .list_all_types()
            .into_iter()
            .filter(|i| !before.contains(&i.id))
            .collect();
        logs.push(format!(
            "Loaded {plugin_id} ({binary_path}) — {} registered item(s)",
            registered_items.len()
        ));

        ObsPluginLoadResult {
            plugin_id: plugin_id.into(),
            loaded: true,
            api_version,
            registered_items,
            logs,
            error: None,
        }
    }

    fn stop_audio_ring(&mut self) {
        if let Some(stop) = self.audio_ring_stop.take() {
            stop.store(true, Ordering::Release);
        }
        if let Some(handle) = self.audio_ring_thread.take() {
            let _ = handle.join();
        }
    }

    fn attach_audio_ring(&mut self, shm_path: &str) -> Result<()> {
        self.stop_audio_ring();
        let ring = ShmAudioRing::open(shm_path)?;
        let stop = Arc::new(AtomicBool::new(false));
        let stop_bg = stop.clone();
        let lib = self.lib.clone();
        let virtual_audio = self.virtual_audio.clone();
        let start_instant = self.start_instant;
        let handle = std::thread::Builder::new()
            .name("obs-audio-shm".into())
            .spawn(move || {
                let mut name_buf = String::with_capacity(64);
                let mut samples_buf: Vec<f32> = Vec::with_capacity(2048);
                let mut left: Vec<f32> = Vec::with_capacity(1024);
                let mut right: Vec<f32> = Vec::with_capacity(1024);
                while !stop_bg.load(Ordering::Acquire) {
                    let mut drained = false;
                    while let Some((sr, ch)) = ring.pop_into(&mut name_buf, &mut samples_buf) {
                        drained = true;
                        Self::push_audio_into(
                            &lib,
                            &virtual_audio,
                            start_instant,
                            &name_buf,
                            sr,
                            ch,
                            &samples_buf,
                            &mut left,
                            &mut right,
                        );
                    }
                    if !drained {
                        std::thread::sleep(Duration::from_millis(8));
                    }
                }
            })?;
        self.audio_ring_stop = Some(stop);
        self.audio_ring_thread = Some(handle);
        Ok(())
    }

    fn sync_audio_sources(&mut self, names: &[String]) -> Result<()> {
        let wanted: HashSet<&str> = names.iter().map(|s| s.as_str()).collect();
        let mut map = self.virtual_audio.lock();
        let to_remove: Vec<String> = map
            .keys()
            .filter(|k| !wanted.contains(k.as_str()))
            .cloned()
            .collect();
        for name in to_remove {
            if let Some(node) = map.remove(&name) {
                // SAFETY: `scene_item` and `source` were created by `obs_scene_add` / `obs_source_create`.
                unsafe {
                    if !node.scene_item.is_null() {
                        (self.lib.obs_sceneitem_remove)(node.scene_item);
                    }
                    (self.lib.obs_source_release)(node.source);
                }
            }
        }
        let id_c = CString::new(VIRTUAL_AUDIO_ID)?;
        for name in names {
            if map.contains_key(name) {
                continue;
            }
            let Ok(name_c) = CString::new(name.as_str()) else { continue };
            // SAFETY: `id_c` is our registered `streamo_virtual_audio` type; `name_c` is NUL-terminated.
            let source = unsafe {
                (self.lib.obs_source_create)(
                    id_c.as_ptr(),
                    name_c.as_ptr(),
                    std::ptr::null_mut(),
                    std::ptr::null_mut(),
                )
            };
            if source.is_null() {
                continue;
            }
            let scene_item = if !self.root_scene.is_null() {
                // SAFETY: Both `root_scene` and `source` are valid libobs objects.
                unsafe { (self.lib.obs_scene_add)(self.root_scene, source) }
            } else {
                std::ptr::null_mut()
            };
            map.insert(name.clone(), VirtualAudioNode { source, scene_item });
        }
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    fn push_audio_into(
        lib: &LibObs,
        virtual_audio: &Mutex<HashMap<String, VirtualAudioNode>>,
        start_instant: Instant,
        name: &str,
        sample_rate: u32,
        channels: u32,
        samples: &[f32],
        left: &mut Vec<f32>,
        right: &mut Vec<f32>,
    ) {
        let ch = channels.clamp(1, 2) as usize;
        let frames = samples.len() / ch;
        if frames == 0 {
            return;
        }
        left.clear();
        right.clear();
        left.reserve(frames);
        right.reserve(frames);
        for f in 0..frames {
            left.push(samples[f * ch]);
            right.push(if ch == 2 { samples[f * ch + 1] } else { samples[f * ch] });
        }
        let mut data = [std::ptr::null::<u8>(); MAX_AV_PLANES];
        data[0] = left.as_ptr().cast::<u8>();
        data[1] = right.as_ptr().cast::<u8>();
        let audio = ObsSourceAudio {
            data,
            frames: frames as u32,
            speakers: SPEAKERS_STEREO,
            format: AUDIO_FORMAT_FLOAT_PLANAR,
            samples_per_sec: sample_rate.max(8000),
            timestamp: start_instant.elapsed().as_nanos() as u64,
        };
        let map = virtual_audio.lock();
        let Some(node) = map.get(name) else { return };
        // SAFETY: `node.source` is live while `map` is locked and `left`/`right` stay valid through the call.
        unsafe {
            (lib.obs_source_output_audio)(node.source, &audio);
        }
    }

    fn push_audio(&self, name: &str, sample_rate: u32, channels: u32, samples: &[f32]) {
        let mut left = Vec::new();
        let mut right = Vec::new();
        Self::push_audio_into(
            &self.lib,
            &self.virtual_audio,
            self.start_instant,
            name,
            sample_rate,
            channels,
            samples,
            &mut left,
            &mut right,
        );
    }

    fn json_to_obs_data(&self, value: &Value) -> Result<*mut ObsData> {
        let s = serde_json::to_string(value)?;
        let c = CString::new(s)?;
        // SAFETY: `c` is a valid NUL-terminated JSON string; caller releases returned `ObsData`.
        let d = unsafe { (self.lib.obs_data_create_from_json)(c.as_ptr()) };
        if d.is_null() {
            // SAFETY: Fallback to empty `obs_data_t`.
            Ok(unsafe { (self.lib.obs_data_create)() })
        } else {
            Ok(d)
        }
    }

    fn obs_data_to_json(&self, data: *mut ObsData) -> Value {
        if data.is_null() {
            return Value::Object(Map::new());
        }
        // SAFETY: `data` is a valid `obs_data_t*`.
        let ptr = unsafe { (self.lib.obs_data_get_json)(data) };
        if ptr.is_null() {
            return Value::Object(Map::new());
        }
        // SAFETY: `obs_data_get_json` returns a NUL-terminated JSON string owned by `data`.
        let s = unsafe { CStr::from_ptr(ptr) }.to_string_lossy();
        serde_json::from_str(&s).unwrap_or_else(|_| Value::Object(Map::new()))
    }

    fn create_source(
        &mut self,
        instance_id: u64,
        obs_id: &str,
        name: &str,
        settings: &Value,
        shm_path: &str,
    ) -> Result<()> {
        self.destroy_source(instance_id);
        let shm = ShmFrameChannel::open(shm_path)?;
        let id_c = CString::new(obs_id)?;
        let name_c = CString::new(name)?;
        let data = self.json_to_obs_data(settings)?;
        // SAFETY: `id_c`, `name_c`, and `data` are valid; `data` is released immediately after.
        let source = unsafe {
            let s = (self.lib.obs_source_create)(
                id_c.as_ptr(),
                name_c.as_ptr(),
                data,
                std::ptr::null_mut(),
            );
            (self.lib.obs_data_release)(data);
            s
        };
        if source.is_null() {
            bail!("obs_source_create returned null for `{obs_id}`");
        }
        let scene_item = if !self.root_scene.is_null() {
            // SAFETY: Both `root_scene` and `source` are valid libobs objects.
            unsafe { (self.lib.obs_scene_add)(self.root_scene, source) }
        } else {
            // SAFETY: Keep source active/showing when no root scene exists.
            unsafe {
                (self.lib.obs_source_inc_showing)(source);
                (self.lib.obs_source_inc_active)(source);
            }
            std::ptr::null_mut()
        };
        self.render_shared.sources.lock().insert(
            instance_id,
            LiveSource {
                source,
                scene_item,
                shm,
                texrender: std::ptr::null_mut(),
                stages: [std::ptr::null_mut(); 2],
                stage_idx: 0,
                staged_ready: false,
                stage_w: 0,
                stage_h: 0,
                scratch: Vec::new(),
                last_frame_sig: None,
            },
        );
        Ok(())
    }

    fn update_source(&mut self, instance_id: u64, settings: &Value) -> Result<()> {
        let src = {
            let map = self.render_shared.sources.lock();
            map.get(&instance_id).map(|s| s.source)
        };
        let Some(source) = src else {
            bail!("source instance {instance_id} not found");
        };
        let data = self.json_to_obs_data(settings)?;
        // SAFETY: `source` and `data` are valid libobs objects.
        unsafe {
            (self.lib.obs_source_update)(source, data);
            (self.lib.obs_data_release)(data);
        }
        Ok(())
    }

    fn destroy_source(&mut self, instance_id: u64) {
        let Some(live) = self.render_shared.sources.lock().remove(&instance_id) else { return };
        // SAFETY: Cleaning up graphics and source handles owned by `live`.
        unsafe {
            let has_gfx = !live.texrender.is_null()
                || !live.stages[0].is_null()
                || !live.stages[1].is_null();
            if self.graphics_ready && has_gfx {
                (self.lib.obs_enter_graphics)();
                if !live.texrender.is_null() {
                    (self.lib.gs_texrender_destroy)(live.texrender);
                }
                for stage in live.stages {
                    if !stage.is_null() {
                        (self.lib.gs_stagesurface_destroy)(stage);
                    }
                }
                (self.lib.obs_leave_graphics)();
            }
            if !live.scene_item.is_null() {
                (self.lib.obs_sceneitem_remove)(live.scene_item);
            } else {
                (self.lib.obs_source_dec_active)(live.source);
                (self.lib.obs_source_dec_showing)(live.source);
            }
            (self.lib.obs_source_release)(live.source);
        }
    }

    fn serialize_properties(&self, props: *mut ObsProperties) -> Vec<protocol::ObsProperty> {
        let mut out = Vec::new();
        if props.is_null() {
            return out;
        }
        // SAFETY: `props` is a valid `obs_properties_t*`.
        let mut p = unsafe { (self.lib.obs_properties_first)(props) };
        while !p.is_null() {
            // SAFETY: `p` is a valid `obs_property_t*` inside `props`.
            unsafe {
                let name = ffi::cstr_opt((self.lib.obs_property_name)(p)).unwrap_or_default();
                let description =
                    ffi::cstr_opt((self.lib.obs_property_description)(p)).unwrap_or_else(|| name.clone());
                let long_description = ffi::cstr_opt((self.lib.obs_property_long_description)(p));
                let enabled = (self.lib.obs_property_enabled)(p);
                let visible = (self.lib.obs_property_visible)(p);
                let raw_type = (self.lib.obs_property_get_type)(p);
                let kind = match raw_type {
                    1 => ObsPropertyType::Bool,
                    2 => ObsPropertyType::Int,
                    3 => ObsPropertyType::Float,
                    4 => ObsPropertyType::Text,
                    5 => ObsPropertyType::Path,
                    6 => ObsPropertyType::List,
                    7 => ObsPropertyType::Color,
                    8 => ObsPropertyType::Button,
                    9 => ObsPropertyType::Font,
                    10 => ObsPropertyType::EditableList,
                    11 => ObsPropertyType::FrameRate,
                    12 => ObsPropertyType::Group,
                    13 => ObsPropertyType::ColorAlpha,
                    _ => ObsPropertyType::Invalid,
                };
                let mut prop = protocol::ObsProperty {
                    name,
                    description,
                    long_description,
                    kind,
                    enabled,
                    visible,
                    int_min: None,
                    int_max: None,
                    int_step: None,
                    float_min: None,
                    float_max: None,
                    float_step: None,
                    number_type: None,
                    suffix: None,
                    text_type: None,
                    path_type: None,
                    path_filter: None,
                    default_path: None,
                    list_type: None,
                    list_format: None,
                    list_items: Vec::new(),
                    group_type: None,
                    group_children: Vec::new(),
                };
                match kind {
                    ObsPropertyType::Int => {
                        prop.int_min = Some((self.lib.obs_property_int_min)(p) as i64);
                        prop.int_max = Some((self.lib.obs_property_int_max)(p) as i64);
                        prop.int_step = Some((self.lib.obs_property_int_step)(p) as i64);
                        prop.number_type = Some(if (self.lib.obs_property_int_type)(p) == 1 {
                            ObsNumberType::Slider
                        } else {
                            ObsNumberType::Scroller
                        });
                        prop.suffix = ffi::cstr_opt((self.lib.obs_property_int_suffix)(p));
                    }
                    ObsPropertyType::Float => {
                        prop.float_min = Some((self.lib.obs_property_float_min)(p));
                        prop.float_max = Some((self.lib.obs_property_float_max)(p));
                        prop.float_step = Some((self.lib.obs_property_float_step)(p));
                        prop.number_type = Some(if (self.lib.obs_property_float_type)(p) == 1 {
                            ObsNumberType::Slider
                        } else {
                            ObsNumberType::Scroller
                        });
                        prop.suffix = ffi::cstr_opt((self.lib.obs_property_float_suffix)(p));
                    }
                    ObsPropertyType::Text => {
                        prop.text_type = Some(match (self.lib.obs_property_text_type)(p) {
                            1 => ObsTextType::Password,
                            2 => ObsTextType::Multiline,
                            3 => ObsTextType::Info,
                            _ => ObsTextType::Default,
                        });
                    }
                    ObsPropertyType::Path => {
                        prop.path_type = Some(match (self.lib.obs_property_path_type)(p) {
                            1 => ObsPathType::FileSave,
                            2 => ObsPathType::Directory,
                            _ => ObsPathType::File,
                        });
                        prop.path_filter = ffi::cstr_opt((self.lib.obs_property_path_filter)(p));
                        prop.default_path =
                            ffi::cstr_opt((self.lib.obs_property_path_default_path)(p));
                    }
                    ObsPropertyType::List => {
                        prop.list_type = Some(match (self.lib.obs_property_list_type)(p) {
                            1 => ObsComboType::Editable,
                            2 => ObsComboType::List,
                            3 => ObsComboType::Radio,
                            _ => ObsComboType::Invalid,
                        });
                        let fmt = match (self.lib.obs_property_list_format)(p) {
                            1 => ObsComboFormat::Int,
                            2 => ObsComboFormat::Float,
                            3 => ObsComboFormat::String,
                            4 => ObsComboFormat::Bool,
                            _ => ObsComboFormat::Invalid,
                        };
                        prop.list_format = Some(fmt);
                        let count = (self.lib.obs_property_list_item_count)(p);
                        for i in 0..count {
                            let item_name =
                                ffi::cstr_opt((self.lib.obs_property_list_item_name)(p, i))
                                    .unwrap_or_default();
                            let disabled = (self.lib.obs_property_list_item_disabled)(p, i);
                            let val = match fmt {
                                ObsComboFormat::Int => {
                                    Value::from((self.lib.obs_property_list_item_int)(p, i))
                                }
                                ObsComboFormat::Float => {
                                    Value::from((self.lib.obs_property_list_item_float)(p, i))
                                }
                                ObsComboFormat::Bool => {
                                    Value::from((self.lib.obs_property_list_item_bool)(p, i))
                                }
                                _ => Value::from(
                                    ffi::cstr_opt((self.lib.obs_property_list_item_string)(p, i))
                                        .unwrap_or_default(),
                                ),
                            };
                            prop.list_items.push(ObsPropertyListItem {
                                name: item_name,
                                value: val,
                                disabled,
                            });
                        }
                    }
                    ObsPropertyType::Group => {
                        prop.group_type = Some(match (self.lib.obs_property_group_type)(p) {
                            1 => ObsGroupType::Normal,
                            2 => ObsGroupType::Checkable,
                            _ => ObsGroupType::Invalid,
                        });
                        let sub = (self.lib.obs_property_group_content)(p);
                        prop.group_children = self.serialize_properties(sub);
                    }
                    _ => {}
                }
                out.push(prop);
                if !(self.lib.obs_property_next)(&mut p) {
                    break;
                }
            }
        }
        out
    }

    fn get_properties(
        &self,
        instance_id: Option<u64>,
        obs_id: &str,
        settings: &Value,
    ) -> Result<(Vec<protocol::ObsProperty>, Value)> {
        let id_c = CString::new(obs_id)?;
        // SAFETY: Querying defaults & properties for a live or static OBS source type.
        unsafe {
            let defaults = (self.lib.obs_get_source_defaults)(id_c.as_ptr());
            let mut merged = self.obs_data_to_json(defaults);
            if !defaults.is_null() {
                (self.lib.obs_data_release)(defaults);
            }
            if let (Some(dst), Some(src)) = (merged.as_object_mut(), settings.as_object()) {
                for (k, v) in src {
                    dst.insert(k.clone(), v.clone());
                }
            }

            let live_src = instance_id.and_then(|id| {
                self.render_shared
                    .sources
                    .lock()
                    .get(&id)
                    .map(|s| s.source)
                    .or_else(|| self.audio_filters.get(&id).map(|f| f.filter))
                    .or_else(|| self.video_filters.get(&id).map(|f| f.filter))
            });
            let props = if let Some(s) = live_src {
                let s_data = (self.lib.obs_source_get_settings)(s);
                if !s_data.is_null() {
                    if let (Some(dst), Some(src)) =
                        (merged.as_object_mut(), self.obs_data_to_json(s_data).as_object())
                    {
                        for (k, v) in src {
                            dst.insert(k.clone(), v.clone());
                        }
                    }
                    (self.lib.obs_data_release)(s_data);
                }
                (self.lib.obs_source_properties)(s)
            } else {
                (self.lib.obs_get_source_properties)(id_c.as_ptr())
            };
            if props.is_null() {
                return Ok((Vec::new(), merged));
            }
            let data = match self.json_to_obs_data(&merged) {
                Ok(d) => d,
                Err(e) => {
                    (self.lib.obs_properties_destroy)(props);
                    return Err(e);
                }
            };
            (self.lib.obs_properties_apply_settings)(props, data);
            let serialized = self.serialize_properties(props);
            let final_settings = self.obs_data_to_json(data);
            (self.lib.obs_data_release)(data);
            (self.lib.obs_properties_destroy)(props);
            Ok((serialized, final_settings))
        }
    }

    fn property_modified(
        &self,
        instance_id: Option<u64>,
        obs_id: &str,
        property_name: &str,
        settings: &Value,
    ) -> Result<(Vec<protocol::ObsProperty>, Value, bool)> {
        let id_c = CString::new(obs_id)?;
        let prop_c = CString::new(property_name)?;
        // SAFETY: Invoking `obs_property_modified` with valid `obs_properties_t` and `obs_data_t`.
        unsafe {
            let live_src = instance_id.and_then(|id| {
                self.render_shared
                    .sources
                    .lock()
                    .get(&id)
                    .map(|s| s.source)
                    .or_else(|| self.audio_filters.get(&id).map(|f| f.filter))
                    .or_else(|| self.video_filters.get(&id).map(|f| f.filter))
            });
            let props = if let Some(s) = live_src {
                (self.lib.obs_source_properties)(s)
            } else {
                (self.lib.obs_get_source_properties)(id_c.as_ptr())
            };
            if props.is_null() {
                return Ok((Vec::new(), settings.clone(), false));
            }
            let data = match self.json_to_obs_data(settings) {
                Ok(d) => d,
                Err(e) => {
                    (self.lib.obs_properties_destroy)(props);
                    return Err(e);
                }
            };
            let p = (self.lib.obs_properties_get)(props, prop_c.as_ptr());
            let refreshed = if !p.is_null() {
                (self.lib.obs_property_modified)(p, data)
            } else {
                false
            };
            let serialized = self.serialize_properties(props);
            let final_settings = self.obs_data_to_json(data);
            (self.lib.obs_data_release)(data);
            (self.lib.obs_properties_destroy)(props);
            Ok((serialized, final_settings, refreshed))
        }
    }

    fn property_button_clicked(&self, instance_id: u64, property_name: &str) -> Result<()> {
        let prop_c = CString::new(property_name)?;
        let live_src = self
            .render_shared
            .sources
            .lock()
            .get(&instance_id)
            .map(|s| s.source)
            .or_else(|| self.audio_filters.get(&instance_id).map(|f| f.filter))
            .or_else(|| self.video_filters.get(&instance_id).map(|f| f.filter));
        let Some(src) = live_src else {
            bail!("instance {instance_id} not found");
        };
        // SAFETY: `src` is a live `obs_source_t*` and `prop_c` is NUL-terminated.
        unsafe {
            let props = (self.lib.obs_source_properties)(src);
            if !props.is_null() {
                let p = (self.lib.obs_properties_get)(props, prop_c.as_ptr());
                if !p.is_null() {
                    (self.lib.obs_property_button_clicked)(p, src.cast());
                }
                (self.lib.obs_properties_destroy)(props);
            }
        }
        Ok(())
    }

    fn create_audio_filter(
        &mut self,
        filter_id: u64,
        obs_id: &str,
        name: &str,
        settings: &Value,
    ) -> Result<()> {
        self.destroy_audio_filter(filter_id);
        let host_id = CString::new(VIRTUAL_AUDIO_ID)?;
        let host_name = CString::new(format!("streamo_afilter_host_{filter_id}"))?;
        let filter_obs_id = CString::new(obs_id)?;
        let filter_name = CString::new(name)?;
        let data = self.json_to_obs_data(settings)?;
        // SAFETY: Creating private virtual audio source + OBS audio filter + capture callback.
        unsafe {
            let host_source = (self.lib.obs_source_create_private)(
                host_id.as_ptr(),
                host_name.as_ptr(),
                std::ptr::null_mut(),
            );
            let filter = (self.lib.obs_source_create_private)(
                filter_obs_id.as_ptr(),
                filter_name.as_ptr(),
                data,
            );
            (self.lib.obs_data_release)(data);
            if host_source.is_null() || filter.is_null() {
                if !host_source.is_null() {
                    (self.lib.obs_source_release)(host_source);
                }
                if !filter.is_null() {
                    (self.lib.obs_source_release)(filter);
                }
                bail!("failed to create OBS audio filter `{obs_id}`");
            }
            (self.lib.obs_source_filter_add)(host_source, filter);
            let capture_buf = Box::new(AudioCaptureBuf { out: Mutex::new(Vec::new()) });
            let cb_param = (&*capture_buf as *const AudioCaptureBuf) as *mut c_void;
            (self.lib.obs_source_add_audio_capture_callback)(
                host_source,
                audio_filter_capture_cb,
                cb_param,
            );
            self.audio_filters
                .insert(filter_id, LiveAudioFilter { host_source, filter, capture_buf });
        }
        Ok(())
    }

    fn update_audio_filter(&mut self, filter_id: u64, settings: &Value) -> Result<()> {
        let Some(af) = self.audio_filters.get(&filter_id) else {
            bail!("audio filter {filter_id} not found");
        };
        let data = self.json_to_obs_data(settings)?;
        // SAFETY: `af.filter` and `data` are valid libobs objects.
        unsafe {
            (self.lib.obs_source_update)(af.filter, data);
            (self.lib.obs_data_release)(data);
        }
        Ok(())
    }

    fn destroy_audio_filter(&mut self, filter_id: u64) {
        let Some(af) = self.audio_filters.remove(&filter_id) else { return };
        // SAFETY: Removing callback before dropping `capture_buf` and releasing sources.
        unsafe {
            let cb_param = (&*af.capture_buf as *const AudioCaptureBuf) as *mut c_void;
            (self.lib.obs_source_remove_audio_capture_callback)(
                af.host_source,
                audio_filter_capture_cb,
                cb_param,
            );
            (self.lib.obs_source_filter_remove)(af.host_source, af.filter);
            (self.lib.obs_source_release)(af.filter);
            (self.lib.obs_source_release)(af.host_source);
        }
    }

    fn process_audio_filter(
        &mut self,
        filter_id: u64,
        sample_rate: u32,
        channels: u32,
        samples: &[f32],
    ) -> Result<Vec<f32>> {
        let Some(af) = self.audio_filters.get(&filter_id) else {
            bail!("audio filter {filter_id} not found");
        };
        let ch = channels.clamp(1, 2) as usize;
        let frames = samples.len() / ch;
        if frames == 0 {
            return Ok(Vec::new());
        }
        let mut left = Vec::with_capacity(frames);
        let mut right = Vec::with_capacity(frames);
        for f in 0..frames {
            left.push(samples[f * ch]);
            right.push(if ch == 2 { samples[f * ch + 1] } else { samples[f * ch] });
        }
        af.capture_buf.out.lock().clear();
        let mut data = [std::ptr::null::<u8>(); MAX_AV_PLANES];
        data[0] = left.as_ptr().cast::<u8>();
        data[1] = right.as_ptr().cast::<u8>();
        let audio = ObsSourceAudio {
            data,
            frames: frames as u32,
            speakers: SPEAKERS_STEREO,
            format: AUDIO_FORMAT_FLOAT_PLANAR,
            samples_per_sec: sample_rate.max(8000),
            timestamp: self.start_instant.elapsed().as_nanos() as u64,
        };
        // SAFETY: `obs_source_output_audio` runs attached audio filters synchronously and
        // invokes `audio_filter_capture_cb` before returning.
        unsafe {
            (self.lib.obs_source_output_audio)(af.host_source, &audio);
        }
        let out = af.capture_buf.out.lock().clone();
        if out.is_empty() {
            Ok(samples.to_vec())
        } else {
            Ok(out)
        }
    }

    fn create_video_filter(
        &mut self,
        filter_id: u64,
        obs_id: &str,
        name: &str,
        settings: &Value,
        in_shm_path: &str,
        out_shm_path: &str,
    ) -> Result<()> {
        self.destroy_video_filter(filter_id);
        let in_shm = ShmFrameChannel::open(in_shm_path)?;
        let out_shm = ShmFrameChannel::open(out_shm_path)?;
        let host_id = CString::new(VIRTUAL_VIDEO_ID)?;
        let host_name = CString::new(format!("streamo_vfilter_host_{filter_id}"))?;
        let filter_obs_id = CString::new(obs_id)?;
        let filter_name = CString::new(name)?;
        let data = self.json_to_obs_data(settings)?;

        // SAFETY: Creating private virtual video source + OBS `gs_effect` video filter.
        unsafe {
            LAST_VV_HANDLE.with(|c| c.set(std::ptr::null_mut()));
            let host_source = (self.lib.obs_source_create_private)(
                host_id.as_ptr(),
                host_name.as_ptr(),
                std::ptr::null_mut(),
            );
            let video_handle = LAST_VV_HANDLE.with(|c| c.replace(std::ptr::null_mut()));
            let filter = (self.lib.obs_source_create_private)(
                filter_obs_id.as_ptr(),
                filter_name.as_ptr(),
                data,
            );
            (self.lib.obs_data_release)(data);
            if host_source.is_null() || filter.is_null() {
                if !host_source.is_null() {
                    (self.lib.obs_source_release)(host_source);
                }
                if !filter.is_null() {
                    (self.lib.obs_source_release)(filter);
                }
                bail!("failed to create OBS video filter `{obs_id}`");
            }
            (self.lib.obs_source_filter_add)(host_source, filter);
            if video_handle.is_null() {
                (self.lib.obs_source_filter_remove)(host_source, filter);
                (self.lib.obs_source_release)(filter);
                (self.lib.obs_source_release)(host_source);
                bail!("failed to capture virtual video handle");
            }
            self.video_filters.insert(
                filter_id,
                LiveVideoFilter {
                    host_source,
                    video_handle,
                    filter,
                    in_shm,
                    out_shm,
                    texrender: std::ptr::null_mut(),
                    stage: std::ptr::null_mut(),
                    stage_w: 0,
                    stage_h: 0,
                    scratch: Vec::new(),
                },
            );
        }
        Ok(())
    }

    fn update_video_filter(&mut self, filter_id: u64, settings: &Value) -> Result<()> {
        let Some(vf) = self.video_filters.get(&filter_id) else {
            bail!("video filter {filter_id} not found");
        };
        let data = self.json_to_obs_data(settings)?;
        // SAFETY: `vf.filter` and `data` are valid libobs objects.
        unsafe {
            (self.lib.obs_source_update)(vf.filter, data);
            (self.lib.obs_data_release)(data);
        }
        Ok(())
    }

    fn destroy_video_filter(&mut self, filter_id: u64) {
        let Some(vf) = self.video_filters.remove(&filter_id) else { return };
        // SAFETY: Cleaning up graphics and filter handles owned by `vf`.
        unsafe {
            if self.graphics_ready && (!vf.texrender.is_null() || !vf.stage.is_null()) {
                (self.lib.obs_enter_graphics)();
                if !vf.texrender.is_null() {
                    (self.lib.gs_texrender_destroy)(vf.texrender);
                }
                if !vf.stage.is_null() {
                    (self.lib.gs_stagesurface_destroy)(vf.stage);
                }
                (self.lib.obs_leave_graphics)();
            }
            (self.lib.obs_source_filter_remove)(vf.host_source, vf.filter);
            (self.lib.obs_source_release)(vf.filter);
            (self.lib.obs_source_release)(vf.host_source);
        }
    }

    fn process_video_filter_frame(&mut self, filter_id: u64, width: u32, height: u32) -> Result<u64> {
        if !self.graphics_ready {
            bail!("OBS graphics context is not ready");
        }
        let Some(vf) = self.video_filters.get_mut(&filter_id) else {
            bail!("video filter {filter_id} not found");
        };
        let Some((_seq, w, h, bgra)) = vf.in_shm.read_frame_if_newer(0)? else {
            bail!("no input frame in shm for video filter {filter_id}");
        };
        let w = if w > 0 { w } else { width };
        let h = if h > 0 { h } else { height };
        // SAFETY: `vf.video_handle` stays alive until `vf.host_source` is released.
        unsafe {
            let handle = &*vf.video_handle;
            let mut st = handle.state.lock();
            st.width = w;
            st.height = h;
            st.bgra = bgra;
            st.dirty = true;
        }
        let needed = (w as usize) * (h as usize) * 4;
        let mut out_seq = 0u64;
        // SAFETY: Entering OBS graphics context to render `host_source` through attached filters.
        unsafe {
            (self.lib.obs_enter_graphics)();
            if vf.texrender.is_null() {
                vf.texrender = (self.lib.gs_texrender_create)(GS_BGRA, GS_ZS_NONE);
            }
            if !vf.texrender.is_null() {
                (self.lib.gs_texrender_reset)(vf.texrender);
                if (self.lib.gs_texrender_begin)(vf.texrender, w, h) {
                    let clear = Vec4 { x: 0.0, y: 0.0, z: 0.0, w: 0.0 };
                    (self.lib.gs_clear)(GS_CLEAR_COLOR, &clear, 0.0, 0);
                    (self.lib.gs_ortho)(0.0, w as f32, 0.0, h as f32, -100.0, 100.0);
                    (self.lib.gs_set_viewport)(0, 0, w as i32, h as i32);
                    (self.lib.obs_source_video_render)(vf.host_source);
                    (self.lib.gs_texrender_end)(vf.texrender);

                    let tex = (self.lib.gs_texrender_get_texture)(vf.texrender);
                    if !tex.is_null() {
                        if vf.stage.is_null() || vf.stage_w != w || vf.stage_h != h {
                            if !vf.stage.is_null() {
                                (self.lib.gs_stagesurface_destroy)(vf.stage);
                            }
                            vf.stage = (self.lib.gs_stagesurface_create)(w, h, GS_BGRA);
                            vf.stage_w = w;
                            vf.stage_h = h;
                        }
                        if !vf.stage.is_null() {
                            (self.lib.gs_stage_texture)(vf.stage, tex);
                            let mut ptr: *mut u8 = std::ptr::null_mut();
                            let mut linesize: u32 = 0;
                            if (self.lib.gs_stagesurface_map)(vf.stage, &mut ptr, &mut linesize)
                                && !ptr.is_null()
                            {
                                let row_bytes = (w as usize) * 4;
                                let stride = linesize as usize;
                                if stride == row_bytes {
                                    let slice = std::slice::from_raw_parts(ptr, needed);
                                    out_seq = vf.out_shm.write_frame(w, h, slice).unwrap_or(0);
                                } else if stride >= row_bytes {
                                    vf.scratch.resize(needed, 0);
                                    for y in 0..(h as usize) {
                                        let src =
                                            std::slice::from_raw_parts(ptr.add(y * stride), row_bytes);
                                        vf.scratch[y * row_bytes..(y + 1) * row_bytes]
                                            .copy_from_slice(src);
                                    }
                                    out_seq = vf.out_shm.write_frame(w, h, &vf.scratch).unwrap_or(0);
                                }
                                (self.lib.gs_stagesurface_unmap)(vf.stage);
                            }
                        }
                    }
                }
            }
            (self.lib.obs_leave_graphics)();
        }
        if out_seq == 0 {
            bail!("failed to render filtered video frame");
        }
        Ok(out_seq)
    }
}

thread_local! {
    static LAST_VV_HANDLE: std::cell::Cell<*const VirtualVideoHandle> =
        const { std::cell::Cell::new(std::ptr::null()) };
}

#[cfg(unix)]
fn probe_dlopen_error(path: &str) -> Option<String> {
    let c_path = CString::new(path).ok()?;
    // SAFETY: Probing with `RTLD_NOW | RTLD_LOCAL` solely to capture `dlerror()` diagnostics
    // when `obs_open_module` failed; if it somehow succeeds, we immediately `dlclose` it.
    unsafe {
        let h = libc::dlopen(c_path.as_ptr(), libc::RTLD_NOW | libc::RTLD_LOCAL);
        if !h.is_null() {
            libc::dlclose(h);
            return None;
        }
        let err = libc::dlerror();
        if err.is_null() {
            None
        } else {
            Some(CStr::from_ptr(err).to_string_lossy().into_owned())
        }
    }
}

#[cfg(not(unix))]
fn probe_dlopen_error(_path: &str) -> Option<String> {
    None
}

impl Drop for ObsRuntime {
    fn drop(&mut self) {
        self.stop_audio_ring();
        if self.graphics_ready {
            let raw = Arc::as_ptr(&self.render_shared) as *mut c_void;
            // SAFETY: Removing the exact callback registered in `ObsRuntime::start`.
            unsafe {
                (self.lib.obs_remove_main_render_callback)(main_render_cb, raw);
            }
        }
        let src_ids: Vec<u64> = self.render_shared.sources.lock().keys().copied().collect();
        for id in src_ids {
            self.destroy_source(id);
        }
        let af_ids: Vec<u64> = self.audio_filters.keys().copied().collect();
        for id in af_ids {
            self.destroy_audio_filter(id);
        }
        let vf_ids: Vec<u64> = self.video_filters.keys().copied().collect();
        for id in vf_ids {
            self.destroy_video_filter(id);
        }
        let mut va_map = self.virtual_audio.lock();
        let va_names: Vec<String> = va_map.keys().cloned().collect();
        for name in va_names {
            if let Some(node) = va_map.remove(&name) {
                // SAFETY: Releasing virtual audio scene items and sources before `obs_shutdown`.
                unsafe {
                    if !node.scene_item.is_null() {
                        (self.lib.obs_sceneitem_remove)(node.scene_item);
                    }
                    (self.lib.obs_source_release)(node.source);
                }
            }
        }
        drop(va_map);
        // SAFETY: Releasing root scene and shutting down libobs cleanly.
        unsafe {
            (self.lib.obs_set_output_source)(0, std::ptr::null_mut());
            if !self.root_scene.is_null() {
                (self.lib.obs_scene_release)(self.root_scene);
            }
            (self.lib.obs_shutdown)();
        }
    }
}
