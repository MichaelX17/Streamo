# Cross-Platform Porting Plan (Windows & Linux)

AI-executable master plan to bring `midulive` to **Linux** and **Windows** while preserving zero-regression **macOS 14+ (arm64)** support.

> **Single Source of Truth for Progress:** Do **not** check off tasks in this file. Task ownership and completion live exclusively in [BACKLOG.md](BACKLOG.md) (`BL-005`..`BL-020`) and session handoffs live in [STATUS.md](STATUS.md).

---

## How to Continue in a New Chat

Paste this prompt into any new AI session (Antigravity, Claude Code, Codex, Cursor):

```text
Follow AGENTS.md, .agents/rules/project.md, docs/STATUS.md, docs/AI_WORKFLOW.md, and docs/CROSS_PLATFORM_PLAN.md.
Pick the next unblocked open cross-platform task (BL-005..BL-020) in docs/BACKLOG.md, claim it, implement it, run all applicable verification checks, and complete the Session-End Handoff checklist.
```

### AI Cold-Start Checklist
1. Read `AGENTS.md` → `.agents/rules/project.md` → `docs/STATUS.md` → `docs/BACKLOG.md`.
2. Find the lowest-numbered `open` task (`BL-005`..`BL-020`) whose `Depends on` tasks are `done`.
3. Claim it in `docs/BACKLOG.md` (`assignee = <ai>@<UTC>`, `status = claimed`) **before** editing code.
4. Read only the section for that `XP-xx` task below and the exact files listed under **Files Owned**.
5. Before finishing, run the task's **Verify** command + `python3 .agents/skills/structure/verify.py`, update `docs/BACKLOG.md` and `docs/STATUS.md`.

---

## Architectural Strategy & Invariants

1. **Preserve `#![forbid(unsafe_code)]` in `src/`:** All FFI and OS `unsafe` code lives exclusively in `crates/platform` (`midulive-platform`) with a `// SAFETY:` comment on every `unsafe` block.
2. **Zero macOS regressions:** Keep existing macOS frameworks (Metal, VideoToolbox, ScreenCaptureKit, CoreAudio, WKWebView, Vision) under `crates/platform/src/macos/` and `#[cfg(target_os = "macos")]`.
3. **Encapsulate direct Apple imports out of `src/`:** Currently `src/` imports `objc2-*`, `dispatch2`, and `rustix` directly (notably `compositor.rs`, `devices.rs`, `video_encoder.rs`, `core.rs`, `gpu.rs`, `browser.rs`, `media.rs`, `segment.rs`, `ui/main_view.rs`). Move these behind OS-agnostic traits/types in `crates/platform`.
4. **Shared GPU Compositor (`wgpu`) for Linux & Windows:** Instead of maintaining separate Vulkan and Direct3D 12 compositors, implement a single `wgpu` + WGSL compositor backend shared by Linux (Vulkan) and Windows (DX12/Vulkan), keeping Metal on macOS.
5. **Leverage existing GPUI cross-platform UI:** `vendor/gpui-pre` / `gpui-kit` already ship `gpui-pre-linux` (Wayland/X11 + wgpu) and `gpui-pre-windows` (Win32 + wgpu). **Key gap:** `gpui::PaintSurface` / `SurfaceSource` is `#[cfg(any(target_os = "macos", target_os = "ios"))]` (`CVPixelBuffer`) only. Solve this on Linux/Windows via `gpui::RenderImage` (BGRA8) in Phase 1, with an optional zero-copy `wgpu` surface optimization later.
6. **Config schema guardrail:** Do **not** break or rename existing `config.json` fields without explicit user approval (`.agents/rules/project.md`).

---

## Platform Technology Matrix

| Subsystem | macOS (Existing) | Linux Target | Windows Target |
| :--- | :--- | :--- | :--- |
| **UI Framework** | `gpui-kit` + `gpui-pre-apple` (Metal) | `gpui-kit` + `gpui-pre-linux` (Wayland/X11, wgpu) | `gpui-kit` + `gpui-pre-windows` (Win32, DX/wgpu) |
| **Preview Surface** | `CVPixelBuffer` → `window.paint_surface` | `FrameBuffer` BGRA8 → `gpui::RenderImage` | `FrameBuffer` BGRA8 → `gpui::RenderImage` |
| **GPU Compositor** | Metal (`objc2-metal` + `.metal` shaders) | `wgpu` (Vulkan) + WGSL shaders (shared) | `wgpu` (DX12/Vulkan) + WGSL shaders (shared) |
| **2D Text & Overlays** | CoreText / CoreGraphics / CoreImage | `cosmic-text` + `tiny-skia` (shared) | `cosmic-text` + `tiny-skia` (shared) |
| **Screen / Window Capture** | ScreenCaptureKit (`SCStream`) | XDG Desktop Portal (`ashpd`) + PipeWire | Windows.Graphics.Capture (`windows` crate) |
| **Camera Capture** | AVFoundation (`AVCaptureSession`) | V4L2 (`nokhwa` / `v4l`) | Media Foundation (`nokhwa` / `windows`) |
| **Audio Capture** | CoreAudio / SCKit audio | PipeWire / PulseAudio (`cpal` / `pipewire`) | WASAPI mic + loopback (`cpal` / `wasapi`) |
| **Audio Encode (AAC)** | AudioToolbox (`AudioConverter`) | `fdk-aac` or FFmpeg `libavcodec` (AAC) | Media Foundation AAC or FFmpeg `libavcodec` |
| **Video Encode (H.264/HEVC)** | VideoToolbox (`VTCompressionSession`) | VA-API / NVENC (`ffmpeg-next`) + x264/OpenH264 | Media Foundation (NVENC/AMF/QSV) + software |
| **Media File Decode** | AVFoundation (`AVAssetReader`) | FFmpeg (`ffmpeg-next`) | FFmpeg (`ffmpeg-next`) or Media Foundation |
| **Browser Source** | `WKWebView` snapshot | Offscreen WebKitGTK / CEF (optional feature) | Offscreen WebView2 (optional feature) |
| **Person Segmentation** | Apple Vision (`VNGeneratePersonSegmentation`) | ONNX Runtime (`ort`) + segmentation model | ONNX Runtime (`ort`) + DirectML / CPU |
| **Global Mouse Hook** | `CGEventTap` | `evdev` / X11 (graceful Wayland fallback) | Win32 `SetWindowsHookExW(WH_MOUSE_LL)` |
| **System / GPU Metrics** | `IOKit`, `sysctl`, `NSProcessInfo` | `/proc`, `sysfs` DRM/NVML, `statvfs` | PDH / DXGI / `GlobalMemoryStatusEx` / Win32 |
| **Packaging** | `.app`, `.dmg`, Homebrew Cask | AppImage + `.deb` + `.desktop` | `.msi` / NSIS installer + `.exe` manifest |

---

## Phased Execution Roadmap

### Phase 0: Build Gate & Platform Abstraction (Zero macOS Behavior Change)

#### XP-01 (`BL-005`): Target-Gate Build & `crates/platform` OS Layout
- **Depends on:** None
- **Target OS:** All (macOS, Linux, Windows)
- **Files Owned:** `build.rs`, `Cargo.toml`, `crates/platform/Cargo.toml`, `crates/platform/src/lib.rs`, `crates/platform/src/{macos,linux,windows}/`
- **Deliverables:**
  1. In `build.rs`, gate `-Wl,-sectcreate,__TEXT,__info_plist,...` behind `CARGO_CFG_TARGET_OS == "macos"`.
  2. In root `Cargo.toml` and `crates/platform/Cargo.toml`, move `objc2*`, `dispatch2`, `block2`, and `gpui-pre-apple` under `[target.'cfg(target_os = "macos")'.dependencies]` / `dev-dependencies`. Move `rustix` under `[target.'cfg(unix)'.dependencies]`.
  3. Re-export existing `crates/platform/src/*.rs` modules under `#[cfg(target_os = "macos")]` and add `linux/` and `windows/` module stubs exposing matching public signatures (returning `Unsupported` / no-op stubs where not yet implemented).
- **Verify:** `cargo check -p midulive-platform` passes on Linux (and Windows); `python3 .agents/skills/backend/verify.py` passes.

#### XP-02 (`BL-006`): Cross-Platform OS Helpers (`fs`, `process`, `i18n`, `logging`, `net`, `metrics`)
- **Depends on:** `XP-01`
- **Target OS:** Linux, Windows, macOS
- **Files Owned:** `crates/platform/src/{macos,linux,windows}/{fs,process,metrics}.rs`, `src/main.rs`, `src/i18n.rs`, `src/logging.rs`, `src/update.rs`, `src/obs_import.rs`, `src/engine/{recorder,core,enhanced,gpu}.rs`, `src/twitch/chat.rs`
- **Deliverables:**
  1. Replace `rustix::fs::statvfs` (`src/engine/recorder.rs`) with `platform::fs::available_disk_bytes(path)` (Unix `statvfs` + Windows `GetDiskFreeSpaceExW`).
  2. Replace `rustix::event::poll` (`src/twitch/chat.rs`) with cross-platform socket read-timeout / polling helper.
  3. Abstract `Malloc=1` relaunch and `NSApplication`/`CFRunLoop` `--selftest` wrapper in `src/main.rs` behind `#[cfg(target_os = "macos")]`.
  4. Implement `platform::process` (`set_thread_qos`, `spawn_detached`, `cpu_time_secs`, `phys_footprint`, `os_version`, `cpu_brand`, `prevent_sleep` / `Activity`) and `platform::i18n::system_preferred_languages` for Linux (`/proc`, `LANG`/`LC_ALL`, D-Bus screensaver inhibit) and Windows (Win32 thread priority, `GetProcessTimes`, `GetLocaleInfoEx`, `SetThreadExecutionState`).
  5. Implement `platform::metrics` (`gpu_utilization`, `thermal_state`, `low_power_mode`) replacing direct `NSProcessInfo` / `IOKit` calls in `src/engine/gpu.rs`.
- **Verify:** `cargo test --lib` (or module unit tests) for `i18n`, `logging`, `config`, `engine::gpu`, `twitch`, `youtube` pass on Linux/Windows.

#### XP-03 (`BL-007`): OS-Agnostic `FrameBuffer` & `PixelFormat` Abstraction
- **Depends on:** `XP-01`
- **Target OS:** All
- **Files Owned:** `crates/platform/src/{frame.rs,macos/cv.rs,linux/frame.rs,windows/frame.rs}`, `src/engine/{sys,capture}.rs`
- **Deliverables:**
  1. Define a safe, cloneable, `Send + Sync` `platform::frame::FrameBuffer` type supporting `PixelFormat::{Bgra8, Nv12, R8}` and `ColorMatrix::{Bt601Full, Bt709Video}` with `width()`, `height()`, `pixel_format()`, `lock_read()` (plane slice + stride).
  2. On macOS, back `FrameBuffer` with `CVPixelBuffer` (zero-copy, preserving `IOSurface` sharing). On Linux/Windows, back it with pooled `Arc`-managed byte buffers (upgradeable to DMA-BUF / DXGI shared handles later).
  3. Update `src/engine/sys.rs` (`is_black`) and `src/engine/capture.rs` (`FrameSlot`, `MaskedSlot`) to remove direct `objc2_core_video` imports.
- **Verify:** `cargo check -p midulive-platform` and unit tests for `engine::sys` and `engine::capture` pass on Linux & Windows.

---

### Phase 1: Cross-Platform UI Shell & CI Matrix (**Milestone M1**)

#### XP-04 (`BL-008`): Cross-Platform GPUI Preview Surface & OS-Neutral UI Diagnostics
- **Depends on:** `XP-02`, `XP-03`
- **Target OS:** Linux, Windows, macOS
- **Files Owned:** `src/ui/main_view.rs`, `src/ui/gpu.rs`, `src/ui/settings.rs`, `src/ui/dialogs.rs`
- **Deliverables:**
  1. In `src/ui/main_view.rs`, gate `window.paint_surface(*rect, frame.as_cv_pixel_buffer())` to `#[cfg(target_os = "macos")]`; on Linux/Windows, convert the preview `FrameBuffer` (BGRA8) to `Arc<gpui::RenderImage>` and draw via `window.paint_image(...)`.
  2. Remove direct `objc2::rc::autoreleasepool` from `src/ui/main_view.rs` (wrap in `platform::with_autorelease_pool` which is a zero-cost passthrough on Linux/Windows).
  3. Make `src/ui/gpu.rs` and `src/engine/gpu.rs` renderer/encoder strings and battery-settings actions OS-aware (`Metal` / `wgpu (Vulkan)` / `wgpu (DX12)`, `VideoToolbox` / `VA-API` / `NVENC` / `Media Foundation`).
- **Verify:** `cargo build` succeeds on Linux and Windows; app launches and renders the main GPUI window cleanly.

#### XP-05 (`BL-009`): Cross-Platform Global Mouse Hook & Display Enumeration
- **Depends on:** `XP-01`, `XP-04`
- **Target OS:** Linux, Windows
- **Files Owned:** `crates/platform/src/{linux,windows}/{input,display}.rs`, `src/ui/main_view.rs`, `src/ui/mouse_tests.rs`
- **Deliverables:**
  1. Abstract `platform::display::{active_displays, display_uuid}` (macOS `CGGetActiveDisplayList`, Linux Wayland/X11/DRM outputs, Windows `EnumDisplayMonitors`).
  2. Implement `platform::input::MouseButtonHook` on Windows (`SetWindowsHookExW(WH_MOUSE_LL)` on a dedicated message-loop thread) and Linux (X11 XI2 / `evdev` with graceful no-op + user notice under strict Wayland sandboxes).
- **Verify:** `src/ui/mouse_tests.rs` passes on Linux and Windows; manual mouse binding test works on desktop.

#### XP-06 (`BL-010`): Multi-OS GitHub Actions CI Matrix (Also covers `BL-001`)
- **Depends on:** `XP-04`
- **Target OS:** Linux (`ubuntu-latest`), Windows (`windows-latest`), macOS (`macos-14`)
- **Files Owned:** `.github/workflows/ci.yml`
- **Deliverables:**
  1. Add CI workflow running `python3 .agents/skills/*/verify.py` on every PR/push.
  2. Run `cargo check` + `cargo test` on `ubuntu-latest` (installing required Wayland/X11/Vulkan/ALSA/PipeWire dev libs), `windows-latest`, and `macos-14`.
  3. Run `cargo clippy -p midulive-platform -- -W clippy::undocumented_unsafe_blocks` on all 3 targets.
- **Verify:** All 3 OS jobs green in GitHub Actions (or validated locally via `act` / native check on Linux). **Milestone M1 reached.**

---

### Phase 2: Shared `wgpu` Compositor & 2D Text/Overlay Engine

#### XP-07 (`BL-011`): Extract `CompositorBackend` Trait & Implement `wgpu` Backend
- **Depends on:** `XP-03`, `XP-04`
- **Target OS:** Linux, Windows, macOS
- **Files Owned:** `src/engine/compositor.rs`, `src/engine/compositor/{metal.rs,wgpu_backend.rs,shaders.wgsl}`
- **Deliverables:**
  1. Split `src/engine/compositor.rs` into OS-agnostic scene/layout/transition logic + a `CompositorBackend` trait.
  2. Keep existing Metal implementation in `src/engine/compositor/metal.rs` (`#[cfg(target_os = "macos")]`).
  3. Implement `src/engine/compositor/wgpu_backend.rs` + `shaders.wgsl` (shared by Linux & Windows): BGRA/NV12 source upload, rounded-rect crop, alpha/opacity, color filters, transitions, dual canvas (horizontal + vertical), preview BGRA8 readback, and NV12 BT.709 encode readback.
- **Verify:** Headless `wgpu` compositor unit tests (solid color, layer blend, crop, NV12 conversion) pass on Linux & Windows (with software adapter fallback like Lavapipe/WARP in CI).

#### XP-08 (`BL-012`): Cross-Platform 2D Text & Overlay Rasterizer (`chat_feed`, `twitch_alerts`)
- **Depends on:** `XP-07`
- **Target OS:** Linux, Windows
- **Files Owned:** `crates/platform/src/{linux,windows}/text.rs`, `src/engine/compositor/{chat_feed,twitch_alerts}.rs`
- **Deliverables:**
  1. Replace direct `platform::cg::Bitmap`, `NSFontDescriptorSystemDesignMonospaced`, and `dispatch2` usage in `chat_feed.rs`, `twitch_alerts.rs`, and countdown/text rendering with `platform::text` / `platform::raster` APIs.
  2. Implement `cosmic-text` + `tiny-skia` rasterization for Linux/Windows returning premultiplied BGRA8 `FrameBuffer` bitmaps with tabular digits and emoji support.
- **Verify:** Unit tests rendering chat bubbles, alerts, and countdown timers produce non-empty BGRA8 buffers on Linux & Windows.

---

### Phase 3: Native Capture (Screen, Window, Camera) & Audio

#### XP-09 (`BL-013`): Linux Screen, Window & Camera Capture
- **Depends on:** `XP-03`, `XP-07`
- **Target OS:** Linux (Wayland + X11)
- **Files Owned:** `crates/platform/src/linux/capture.rs`, `src/engine/devices.rs`
- **Deliverables:**
  1. Decouple `src/engine/devices.rs` from `objc2_*` behind `platform::capture` traits (display/window/camera enumeration + frame callbacks).
  2. Implement Linux screen/window capture using XDG Desktop Portal (`ashpd` ScreenCast) + PipeWire video stream (works on both Wayland and X11).
  3. Implement Linux webcam capture via V4L2 (`nokhwa` / `v4l`) publishing `FrameBuffer` into `FrameSlot`.
- **Verify:** Device enumeration test + live screen/camera preview verified on Linux desktop.

#### XP-10 (`BL-014`): Windows Screen, Window & Camera Capture
- **Depends on:** `XP-03`, `XP-07`
- **Target OS:** Windows 10/11
- **Files Owned:** `crates/platform/src/windows/capture.rs`, `src/engine/devices.rs`
- **Deliverables:**
  1. Implement Windows screen & window capture via Windows.Graphics.Capture (`windows` crate / `Direct3D11CaptureFramePool`) delivering `FrameBuffer` frames.
  2. Implement Windows webcam capture via Media Foundation (`nokhwa` / `windows`).
- **Verify:** Device enumeration + live screen/window/camera preview verified on Windows 10/11.

#### XP-11 (`BL-015`): Cross-Platform Audio Capture & AAC Encoding
- **Depends on:** `XP-01`, `XP-02`
- **Target OS:** Linux, Windows
- **Files Owned:** `crates/platform/src/{linux,windows}/{audio,aac}.rs`, `src/engine/{audio,devices}.rs`
- **Deliverables:**
  1. Implement mic + desktop audio loopback capture: PipeWire/PulseAudio monitor sources on Linux (`cpal`/`pipewire`); WASAPI mic + loopback on Windows (`cpal`/`wasapi`), feeding `AudioInput::push_interleaved` / `push_planar`.
  2. Implement `platform::aac::AacEncoder` on Linux & Windows (48 kHz / 44.1 kHz stereo LC-AAC with ADTS/AudioSpecificConfig matching `src/engine/flv.rs` & `recorder.rs`) using Media Foundation AAC (Windows) or FFmpeg `libavcodec` / `fdk-aac` (Linux/shared).
- **Verify:** Synthetic sine-wave encode test produces valid AAC frames + AudioSpecificConfig on Linux & Windows.

---

### Phase 4: Video Encoding & End-to-End Streaming/Recording (**Milestone M2**)

#### XP-12 (`BL-016`): Cross-Platform Hardware & Software Video Encoder
- **Depends on:** `XP-07`, `XP-11`
- **Target OS:** Linux, Windows
- **Files Owned:** `crates/platform/src/{linux,windows}/encoder.rs`, `src/engine/video_encoder.rs`
- **Deliverables:**
  1. Extract `VideoEncoderBackend` trait in `src/engine/video_encoder.rs` outputting Annex-B / AVCC NAL units + SPS/PPS/VPS headers and PTS/DTS matching `flv.rs`, `rtmp.rs`, and `recorder.rs`.
  2. Linux backend: VA-API (Intel/AMD) and NVENC (NVIDIA) via `ffmpeg-next` (or GStreamer/Vulkan Video) with automatic `openh264`/`libx264` software fallback and accurate `EncoderStatus { hardware: Some(bool) }` reporting.
  3. Windows backend: Media Foundation H.264/HEVC hardware MFTs (NVENC/AMF/QSV) with software fallback.
- **Verify:** Encode 60 synthetic frames → mux to MP4 (`recorder.rs`) and verify valid playable H.264/AAC output; test RTMP ingest against local/test server. **Milestone M2 reached.**

---

### Phase 5: Advanced Sources (Media, Browser, Person Segmentation)

#### XP-13 (`BL-017`): Cross-Platform Media File Playback (`media.rs`)
- **Depends on:** `XP-03`, `XP-11`
- **Target OS:** Linux, Windows
- **Files Owned:** `crates/platform/src/{linux,windows}/media.rs`, `src/engine/media.rs`
- **Deliverables:**
  1. Replace direct `AVAssetReader` / `CMSampleBuffer` calls in `src/engine/media.rs` with `platform::media::MediaReader`.
  2. Implement FFmpeg-backed video+audio decoding on Linux/Windows feeding `FrameSlot` and `AudioInput`.
- **Verify:** Decoding a test MP4 produces synchronized video frames and PCM audio packets on Linux & Windows.

#### XP-14 (`BL-018`): Cross-Platform Offscreen Browser Source (`browser.rs`)
- **Depends on:** `XP-03`, `XP-07`
- **Target OS:** Linux, Windows
- **Files Owned:** `crates/platform/src/{linux,windows}/web.rs`, `src/engine/browser.rs`
- **Deliverables:**
  1. Remove direct `objc2` / `CGImage` / `dispatch2` calls from `src/engine/browser.rs`; route solely through `platform::web::WebPage`.
  2. Implement offscreen web capture on Windows (WebView2 headless/composition capture) and Linux (WebKitGTK offscreen or optional CEF backend), with graceful runtime-missing error messaging.
- **Verify:** Loading a local HTML page captures non-blank transparent BGRA8 frames.

#### XP-15 (`BL-019`): Cross-Platform Person Segmentation (`segment.rs`)
- **Depends on:** `XP-03`, `XP-07`
- **Target OS:** Linux, Windows
- **Files Owned:** `crates/platform/src/{linux,windows}/vision.rs`, `src/engine/segment.rs`
- **Deliverables:**
  1. Implement `platform::vision::PersonSegmenter` on Linux/Windows using ONNX Runtime (`ort`) with DirectML (Windows) / CUDA or CPU (Linux) outputting an `R8` alpha mask `FrameBuffer`.
  2. Keep feature-gated or lazy-downloaded model weights so base binary stays small and GPL-3.0 compatible.
- **Verify:** Unit test on a portrait image produces a valid `R8` mask buffer.

---

### Phase 6: Packaging, Installers & Release Tooling

#### XP-16 (`BL-020`): Linux & Windows Packaging, Icons, Licensing & Release Scripts
- **Depends on:** `XP-06`, `XP-12`
- **Target OS:** Linux, Windows
- **Files Owned:** `scripts/package-linux.sh`, `scripts/package-windows.ps1`, `resources/linux/`, `resources/windows/`, `docs/DEVELOPMENT.md`, `.agents/skills/debug/SKILL.md`
- **Deliverables:**
  1. Linux: `.desktop` file, PNG icon sizes from `scripts/make-icon.py`, AppImage + `.deb` packaging script, documented system deps.
  2. Windows: `.ico` generation, `midulive.exe` manifest/version resource (`embed-resource`), `.msi` (WiX) or NSIS installer script, Windows self-update flow in `src/update.rs`.
  3. Update `about.toml` / `THIRD_PARTY_LICENSES.md` generation for new cross-platform crates and update `docs/DEVELOPMENT.md`.
- **Verify:** Packaging scripts succeed in CI artifacts on `ubuntu-latest` and `windows-latest`; `python3 .agents/skills/debug/verify.py` passes.

---

## Dependency Graph

```text
XP-01 (Build Gate & platform layout)
 ├── XP-02 (OS helpers: fs, process, i18n, metrics)
 │    └── XP-04 (GPUI RenderImage preview & OS-neutral UI)
 │         ├── XP-05 (Mouse hook & display enum)
 │         └── XP-06 (CI Matrix: Linux/Win/macOS) ──▶ [Milestone M1: Builds & Boots]
 ├── XP-03 (FrameBuffer abstraction)
 │    ├── XP-04
 │    ├── XP-07 (wgpu Compositor backend)
 │    │    ├── XP-08 (cosmic-text / tiny-skia overlays)
 │    │    ├── XP-09 (Linux capture: Portal/PipeWire/V4L2)
 │    │    ├── XP-10 (Windows capture: WGC/MediaFoundation)
 │    │    ├── XP-12 (Video Encoder: VA-API/NVENC/MF/SW) ──▶ [Milestone M2: Streams & Records]
 │    │    │    └── XP-16 (Linux & Windows Packaging)
 │    │    ├── XP-14 (Browser source)
 │    │    └── XP-15 (Person segmentation)
 │    └── XP-13 (Media playback)
 └── XP-11 (Audio capture & AAC encoder) ──▶ XP-12, XP-13
```
