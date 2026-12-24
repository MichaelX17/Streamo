# Streamo Audit Fix & Hardening Plan

**Source:** Full end-to-end engineering, runtime, UI, and cross-platform audit (`2026-12-21`, branch `production`).
**Goal:** Resolve all **5 P0 Blockers**, **26 P1 Bugs/Regressions**, and **P2 Polish/Debt** items in small, independently verifiable phases that can be executed seamlessly across multiple AI chats.

---

## How to Continue This Plan in a New Chat

Paste this prompt (or tell the AI: *"Continue `docs/AUDIT_FIX_PLAN.md`"*):

1. Read `AGENTS.md`, `.agents/rules/project.md`, `docs/STATUS.md`, and this file (`docs/AUDIT_FIX_PLAN.md`).
2. Find the first phase in the **Master Progress Table** whose status is `PENDING` or `IN_PROGRESS`.
3. Implement every unchecked (`- [ ]`) task in that phase (keep changes strictly scoped to the listed files; respect `project.md` safety & zero-unapproved-schema-change rules).
4. Run the phase's **Verification Gate** commands and confirm all pass.
5. Update this file: check off completed `[x]` items, update the Master Progress Table status to `DONE`, and append a row to the **Session Log** at the bottom.
6. Update `docs/STATUS.md` **Last Handoff** if ending the session.

---

## Master Progress Table

| Phase | Priority | Focus | Tasks | Status |
|---|---|---|---|---|
| **Phase 0** | **P0 Blocker** | macOS compile fixes, VST2 OOB safety, plugin archive security | `FIX-01` – `FIX-05` | `DONE` |
| **Phase 1** | **P1 Cross-Platform & CI** | CI branch/clippy gates, Windows `obs.dll`, macOS slideshow, host packaging | `FIX-06` – `FIX-10` | `DONE` |
| **Phase 2** | **P1 Backend & Engine** | VRAM leak, encoder deadlock, VA-API multi-GPU, PipeWire/JACK FFI, OBS SHM/VV | `FIX-11` – `FIX-19` | `DONE` |
| **Phase 3** | **P1 Security & Secrets** | Plugin path traversal/symlinks, profile rename secret prune, `0600` backup | `FIX-20` – `FIX-22` | `DONE` |
| **Phase 4** | **P1 GPUI UI & Modals** | `AnyView::cached` fixes, Studio Mode leak, dead button, click bubbling, scroll | `FIX-23` – `FIX-30` | `DONE` |
| **Phase 5** | **P2 Polish & Debt** | 46 Clippy warnings, 3 theme colors, UI polish, RT audio/leaks, macOS parity | `FIX-31` – `FIX-36` | `DONE` |

> **Release Gate:** Completing **Phase 0** unblocks compilation and critical safety/security. Completing **Phases 0–4** makes `production` ready to push and cut a cross-platform release.

---

## Phase 0 — P0 Blockers (macOS Build, VST2 Safety, Plugin Importer Security)

**Why first:** Fixes 3 guaranteed macOS compile failures (`E0308`), 1 memory-corruption bug, and 1 archive-extraction / command-injection vulnerability.

- [x] **`FIX-01` — Fix macOS `FrameBuffer` → `PixelBuffer` mismatch in `obs_plugin.rs`**
  - **Files:** `src/engine/obs_plugin.rs:148`, `src/engine/obs_plugin.rs:302`
  - **Change:** Convert via `.into()` (`slot.publish(buf.into_shared().into())` and `out_slot.publish(dst_fb.into_shared().into())`) so macOS uses `From<FrameBuffer> for cv::PixelBuffer` while Linux/Windows use identity `From<T> for T`.
- [x] **`FIX-02` — Fix macOS `pixel_format()` return type mismatch in `obs_plugin.rs`**
  - **Files:** `src/engine/obs_plugin.rs:226`
  - **Change:** Replace `fb.pixel_format() != Some(PixelFormat::Bgra8)` with `fb.known_pixel_format() != Some(PixelFormat::Bgra8)`.
- [x] **`FIX-03` — Fix macOS `FrameBuffer` → `PixelBuffer` mismatch in `slideshow.rs`**
  - **Files:** `src/engine/slideshow.rs:273, 299, 344, 354`
  - **Change:** Convert via `slot.publish(frame.into())` at all four publish sites (or return `Option<crate::engine::sys::PixelBuffer>` from `slide_to_frame`/`blend_slides`).
- [x] **`FIX-04` — Fix OOB stack read/write in VST2 `process_stereo` for >2-channel plugins**
  - **Files:** `crates/platform/src/vst2.rs:411-434`
  - **Change:** Inspect `(*effect).num_inputs` and `(*effect).num_outputs` on load; allocate per-channel buffers and pointer `Vec`s of length `num_inputs.max(2)` and `num_outputs.max(2)` (routing ch 0–1 to stereo L/R and zero-filled dummy buffers to extra channels, or rejecting absurd channel counts e.g. `> 64`). Add a unit test covering >2-channel buffer layout.
- [x] **`FIX-05` — Eliminate Zip-Slip/Tar-Slip & Windows PowerShell command injection in `extract_archive_safe`**
  - **Files:** `src/plugins/mod.rs:508-551`, `Cargo.toml` (if adding `zip` / `flate2` / `tar`, or check if already in `Cargo.lock`)
  - **Change:** Replace external `tar`/`unzip`/`powershell Expand-Archive` shelling with in-process Rust extraction validating every entry path contains only `Component::Normal` segments, rejecting symlinks/hardlinks, enforcing a sensible extracted-size cap, and verifying canonical destination stays within `dst`. Add unit tests for `../` traversal and symlink rejection.

**Verification Gate (Phase 0):**
```bash
cargo check --workspace --all-targets
cargo clippy -p streamo-platform -p streamo-obs-compat --all-targets -- -W clippy::undocumented_unsafe_blocks
cargo test --workspace -- --test-threads=4
python3 .agents/skills/backend/verify.py
```

---

## Phase 1 — CI, Cross-Platform & Packaging Readiness

- [x] **`FIX-06` — Enable CI on `production` branch**
  - **Files:** `.github/workflows/ci.yml:5`
  - **Change:** Update `on.push.branches` from `[main]` to `[main, production]`.
- [x] **`FIX-07` — Add `streamo-obs-compat` to CI Clippy unsafe-docs check**
  - **Files:** `.github/workflows/ci.yml:100-101`
  - **Change:** Run `cargo clippy -p streamo-platform -p streamo-obs-compat --all-targets -- -W clippy::undocumented_unsafe_blocks`.
- [x] **`FIX-08` — Fix Windows `obs.dll` sibling DLL loading & `libobs` data path**
  - **Files:** `crates/obs-compat/src/ffi.rs:239-250`, `crates/obs-compat/src/runtime.rs:389-393`
  - **Change:** On Windows, use `LoadLibraryExA(..., LOAD_WITH_ALTERED_SEARCH_PATH)` for absolute DLL paths so `obs.dll` resolves sibling DLLs in `obs-studio\bin\64bit\`; add `C:\Program Files\obs-studio\data\libobs\` to `obs_add_data_path` candidates in `runtime.rs`.
- [x] **`FIX-09` — Implement macOS `load_slide()` in `slideshow.rs`**
  - **Files:** `src/engine/slideshow.rs:135-141`
  - **Change:** Rasterize the decoded `CGImage` into a BGRA8 buffer via `platform::cg::Bitmap` and return `Some(DecodedSlide { width, height, bgra })` instead of `None`.
- [x] **`FIX-10` — Finalize `streamo-obs-host` packaging strategy**
  - **Files:** `scripts/package-linux.sh`, `scripts/package-windows.ps1`, `resources/windows/streamo.nsi`, `scripts/bundle.sh` (or document self-spawn in `docs/ARCHITECTURE_MAP.md`)
  - **Change:** Confirm whether release packages rely intentionally on `streamo --obs-host` self-spawn (already implemented in `client.rs:445-447` & `src/main.rs:24-27`) or should also build & ship standalone `streamo-obs-host`. Apply consistently across all 3 OS packagers.

**Verification Gate (Phase 1):**
```bash
cargo check --workspace --all-targets
bash scripts/package-linux.sh --dry-run --tarball-only
python3 .agents/skills/debug/verify.py
python3 .agents/skills/release/verify.py
```

---

## Phase 2 — Backend Stability, Deadlocks, Leaks & FFI Hardening

- [x] **`FIX-11` — Evict unused mismatched-size GPU targets in `WgpuBackend::bgra_targets`**
  - **Files:** `src/engine/compositor/wgpu_backend.rs:865-875, 1562-1584`
  - **Change:** When `acquire_bgra_target(w, h)` finds no unused matching target, drop unused entries with different `(width, height)` before pushing the new target to stop unbounded VRAM growth on window resize.
- [x] **`FIX-12` — Fix `PlatformVideoEncoder::encode_frame` deadlock vs `flush()`/`invalidate()`**
  - **Files:** `crates/platform/src/linux/encoder.rs:333, 391-431`
  - **Change:** Clone `writer_tx` under `self.state.lock()` and drop the `MutexGuard` before calling `tx.send(...)` (or use `try_send` with frame-drop logging when saturated).
- [x] **`FIX-13` — Probe all `/dev/dri/renderD*` nodes for VA-API**
  - **Files:** `crates/platform/src/linux/encoder.rs:105-155`
  - **Change:** Iterate through all existing `/dev/dri/renderD{128..136}` nodes in `probe_backend` instead of stopping after the first existing file (fixes dual-GPU systems).
- [x] **`FIX-14` — Remove `.expect()` panic inside PipeWire `extern "C"` `on_process`**
  - **Files:** `crates/platform/src/linux/pipewire.rs:809-810`
  - **Change:** Handle `FrameBufferPool::new(...)` returning `None` gracefully without panicking or poisoning `st.format`.
- [x] **`FIX-15` — Wrap PipeWire & JACK `extern "C"` callbacks in `crate::from_system`**
  - **Files:** `crates/platform/src/linux/pw_audio.rs:380, 479, 690, 710`, `crates/platform/src/linux/jack_audio.rs:172, 193`
  - **Change:** Guard every C callback with `crate::from_system(|| { ... })` so Rust panics never unwind across FFI.
- [x] **`FIX-16` — Prevent infinite hang in `list_pw_audio_nodes`**
  - **Files:** `crates/platform/src/linux/pw_audio.rs:551-581`
  - **Change:** Check `sync_fn` return value (`>= 0`), register a `PwCoreEvents.error` callback that quits the loop, and replace unbounded `pw_main_loop_run` with a bounded `pw_loop_iterate` timeout loop.
- [x] **`FIX-17` — Fix `JackAudioStream::start` leak on thread spawn failure**
  - **Files:** `crates/platform/src/linux/jack_audio.rs:363-381`
  - **Change:** On `thread::Builder::spawn` error, call `(lib.deactivate)(client)`, `(lib.client_close)(client)`, and `drop(Box::from_raw(rt_state_ptr))`.
- [x] **`FIX-18` — Fix `Vst2Filter` `chunk_b64` Base64 vs hex mismatch**
  - **Files:** `src/engine/audio_filters/mod.rs:193-194`, `src/engine/audio_filters/vst2.rs:12, 19-22, 46-58`
  - **Change:** Align on Base64 (matching `chunk_b64` field name) across encode/decode and add a round-trip unit test.
- [x] **`FIX-19` — Fix `LAST_VV_HANDLE` stale pointer & `ShmFrameChannel` torn metadata read**
  - **Files:** `crates/obs-compat/src/runtime.rs:1429-1461`, `crates/obs-compat/src/shm.rs:176-243`
  - **Change:**
    1. Clear `LAST_VV_HANDLE` to `null()` before `obs_source_create_private` and consume via `.replace(null())`.
    2. Make `ShmFrameChannel` resize-safe via an odd/even seqlock (`seq` incremented before and after writing metadata + payload; reader retries on odd `seq`) or per-slot `(width, height, stride)`. Add a concurrent resize unit test.

**Verification Gate (Phase 2):**
```bash
cargo clippy -p streamo-platform -p streamo-obs-compat --all-targets -- -W clippy::undocumented_unsafe_blocks
cargo test --workspace -- --test-threads=4
python3 .agents/skills/backend/verify.py
```

---

## Phase 3 — Security, Profiles & Secrets Hardening

- [x] **`FIX-20` — Harden `remove_plugin` path validation & `copy_dir_recursive` symlink handling**
  - **Files:** `src/plugins/mod.rs:323, 493-506`
  - **Change:** Reject `plugin_id` in `remove_plugin` unless `!plugin_id.is_empty() && sanitize_slug(plugin_id) == plugin_id`; in `copy_dir_recursive`, use `entry.file_type()?` and skip symlinks to prevent loops and host-file exfiltration. Add unit tests.
- [x] **`FIX-21` — Prune old OS keychain secrets on `rename_profile`**
  - **Files:** `src/profiles.rs:370-389`, `src/config.rs:2804-2820`
  - **Change:** After `cfg.save()` succeeds in `rename_profile` (when `new_slug != old`), prune all keys under the old `profile:<old_slug>:` prefix.
- [x] **`FIX-22` — Enforce `0600` permissions on unreadable `config.json` backup**
  - **Files:** `src/config.rs:2841-2846`
  - **Change:** Replace `std::fs::copy(&path, &backup)` with `crate::profiles::write_bytes_atomic_0600(&backup, &bytes)`.

**Verification Gate (Phase 3):**
```bash
cargo test --bin streamo plugins:: -- --test-threads=4
cargo test --bin streamo profiles:: -- --test-threads=4
cargo test --bin streamo config:: -- --test-threads=4
python3 .agents/skills/backend/verify.py
```

---

## Phase 4 — GPUI UI & Modals P1 Bug Fixes

- [x] **`FIX-23` — Fix frozen Hold-to-Stream animation under `AnyView::cached`**
  - **Files:** `src/ui/main_view.rs:4324-4333, 6299`
  - **Change:** Replace `window.request_animation_frame()` during `Hold::Pressed`/`Hold::Releasing` with `window.on_next_frame(cx.listener(|_, _, cx| cx.notify()))` so the cached `DockColumn` repaints smoothly.
- [x] **`FIX-24` — Invalidate `TopBar` when plugins are imported/toggled/removed**
  - **Files:** `src/ui/main_view.rs:2859, 3179-3197`, `src/ui/plugins.rs:18, 84, 337, 354`
  - **Change:** Pass `WeakEntity<MainView>` (or an `on_change` callback) into `plugins::open` and notify `MainView` on import, toggle, and remove.
- [x] **`FIX-25` — Fix `WgpuAtlas` texture leak when disabling Studio Mode**
  - **Files:** `src/ui/main_view.rs:3838, 4058-4060, 4197-4206`
  - **Change:** Push `dropped_program_image` into `dropped_images` (dropped in `preview_stage`'s paint closure after `atlas_pin`) so it is always freed even when `!studio_mode` returns early.
- [x] **`FIX-26` — Wire `ObsPropertyType::Button` click handler in `ObsPropertiesView`**
  - **Files:** `src/ui/obs_properties.rs:407-415`
  - **Change:** Attach `.on_click(...)` to invoke `PluginManager::global().property_clicked(...)` (or `property_modified`) and reload properties/settings when modified.
- [x] **`FIX-27` — Stop click propagation on row buttons in `VideoFiltersView` & `PluginManagerView`**
  - **Files:** `src/ui/video_filters.rs:177-229`, `src/ui/plugins.rs:175-179, 275-278, 322-369`
  - **Change:** Add `cx.stop_propagation()` to `vf-eye`, `vf-up`, `vf-down`, `vf-del`, `toggle-{id}`, and `remove-{id}`; in `VideoFiltersView`, only reset `this.obs_props = None` when `this.selected_id != Some(id)`.
- [x] **`FIX-28` — Fix flex scrolling & overflow in `AudioFiltersView` & `VideoFiltersView`**
  - **Files:** `src/ui/audio_filters.rs:1311-1314, 1348-1358`, `src/ui/video_filters.rs:254-257, 318-328`
  - **Change:** Add `.min_h_0()` to `left_pane`'s scrollable child and `.min_w_0()` to `right_pane` in both modals.
- [x] **`FIX-29` — Offload `import_plugin` off the UI thread**
  - **Files:** `src/ui/plugins.rs:75-79`
  - **Change:** Run `PluginManager::global().import_plugin(&path)` inside `cx.background_executor().spawn(async move { ... }).await` before updating view state.
- [x] **`FIX-30` — Invalidate cached `LivePanel` on UI language change**
  - **Files:** `src/ui/live_panel.rs:121-147`, `src/ui/main_view.rs:2875`
  - **Change:** Observe `&main` in `LivePanel::new` (or notify `chat_panel` when language changes in `MainView`).

**Verification Gate (Phase 4):**
```bash
cargo test --bin streamo ui:: -- --test-threads=4
python3 .agents/skills/design/verify.py
python3 .agents/skills/ui-design-system/audit_ui.py
```

---

## Phase 5 — P2 Polish, Clippy Cleanup & Technical Debt

- [x] **`FIX-31` — Clean up 46 Clippy warnings in `streamo` binary**
  - **Scope:** `src/` (`needless_range_loop`, `manual_is_multiple_of`, `collapsible_if`, `redundant_closure`, etc.)
  - **Target:** `cargo clippy --workspace --all-targets -- -W clippy::undocumented_unsafe_blocks` produces **0 warnings**.
- [x] **`FIX-32` — Eliminate 3 remaining hardcoded colors in `src/ui/main_view.rs`**
  - **Files:** `src/ui/main_view.rs:3674, 3680, 4004`
  - **Target:** Route through `theme::current()` so `audit_ui.py` reports **0 color warnings**.
- [x] **`FIX-33` — UI overflow, gutter, and cross-OS polish**
  - **Files:**
    - `src/ui/main_view.rs:3238-3255, 4081-4085, 4181-4185, 5927-5998` (`TopBar` scene badge `max_w`/`min_w_0().truncate()`, Studio Mode header `min_w_0()`, `Controls` telemetry pill truncation + `pr(px(14.))`)
    - `src/ui/obs_properties.rs:87-107, 306-334, 416-441` (look up fresh bounds in `commit_input`; add `min_w_0()`/`max_w` to `List` and `Group`)
    - `src/ui/audio_filters.rs:88, 192, 1246-1297` (`stop_propagation()` on row buttons; move VST2 scan/load off UI thread)
    - `src/ui/dialogs.rs:102-135, 511, 1916-2010` (gate Linux-only capture backends with `#[cfg(target_os = "linux")]`; add Cancel/Close footer to `pick_device`)
- [x] **`FIX-34` — RT audio allocations, NaN sanitization & early-error resource leaks**
  - **Files:** `crates/platform/src/linux/{pw_audio.rs:334,746, capture.rs:372,464, v4l2.rs:442,763, encoder.rs:607-660, pipewire.rs:1013}`, `crates/platform/src/vst2.rs:501`, `src/engine/audio.rs:689`, `src/engine/audio_filters/obs_plugin.rs:47-54`, `crates/obs-compat/src/runtime.rs:1206,1244`, `src/plugins/mod.rs:338-339`
  - **Change:** Move RT scratch buffers into structs, sanitize NaN/Inf from OBS audio filters, wire `PipeWireVideoStream::stop()`, fix `dict_lookup` non-UTF-8 skip & `i16` `ERect` subtraction widening, clean up early-error leaks, add collision disambiguation in `plugins::move_to_trash`.
- [x] **`FIX-35` — Cross-platform packaging & warning polish**
  - **Files:** `crates/obs-compat/src/shm.rs:21` (`#[cfg(unix)]` on atomic imports), `scripts/package-linux.sh:135` (add `libspeexdsp1` to `.deb` `Recommends`), `src/plugins/mod.rs:401` (recognize macOS `.plugin` bundles).
- [x] **`FIX-36` — macOS feature parity (optional / when testing on macOS)**
  - **Files:** `src/engine/compositor/metal.rs:778-783` (`source.text_style`), `src/engine/core.rs:2257-2258` (custom Luma Wipe masks on macOS).

**Verification Gate (Phase 5 — Full Final Suite):**
```bash
cargo check --workspace --all-targets
cargo clippy --workspace --all-targets -- -W clippy::undocumented_unsafe_blocks
cargo test --workspace -- --test-threads=4
for s in .agents/skills/*/verify.py .agents/skills/ui-design-system/audit_ui.py; do python3 "$s"; done
bash scripts/package-linux.sh --dry-run --tarball-only
```

---

## Session Log

| Date | Chat / AI | Completed | Verification | Next |
|---|---|---|---|---|
| `2026-12-21` | Antigravity | Created plan from full audit (0 code edits) | All 6 skill scripts + `cargo test` (381/0/13) baseline | Start **Phase 0** (`FIX-01` – `FIX-05`) |
| `2026-12-21` | Antigravity | Completed **Phase 0** (`FIX-01` – `FIX-05`): macOS `PixelBuffer` conversions & `known_pixel_format()`, VST2 multi-channel `ChannelBuffers` + tests, in-process safe `tar`/`zip` archive extraction + traversal/symlink tests | `cargo check`, `cargo clippy` (0 warnings), `cargo test --workspace` (387 passed, 0 failed, 13 ignored), `backend/verify.py`, `structure/verify.py` | Start **Phase 1** (`FIX-06` – `FIX-10`) |
| `2026-12-21` | Antigravity | Completed **Phase 1** (`FIX-06` – `FIX-10`): enabled CI on `production` + added `streamo-obs-compat` to Clippy unsafe-docs gate, switched Windows absolute DLL loading to `LoadLibraryExA(LOAD_WITH_ALTERED_SEARCH_PATH)` + added Windows `libobs` data/frontend-api paths, implemented macOS `Bitmap::from_image` + `load_slide()`, and standardized single-binary `streamo --obs-host` self-spawn packaging across Linux/Windows/macOS + `ARCHITECTURE_MAP.md` | `cargo check`, `cargo clippy` (0 warnings), `sh -n`, `package-linux.sh --dry-run --tarball-only`, `debug`/`release`/`backend`/`structure` `verify.py` all passed | Start **Phase 2** (`FIX-11` – `FIX-19`) |
| `2026-12-21` | Antigravity | Completed **Phase 2** (`FIX-11` – `FIX-19`): evicted unused mismatched-size `bgra_targets` in `WgpuBackend`, dropped `self.state` lock before blocking `writer_tx.send` + probed all `/dev/dri/renderD*` nodes in `linux/encoder.rs`, removed `.expect()` in PipeWire `on_process`, wrapped all PipeWire/JACK `extern "C"` callbacks in `crate::from_system`/`from_system_or`, added `PwCoreEvents.error` + bounded `pw_loop_iterate` timeout in `list_pw_audio_nodes`, cleaned up JACK client/`rt_state_ptr` on thread-spawn error, switched `Vst2Filter` `chunk_b64` to RFC 4648 Base64 + tests, cleared/consumed `LAST_VV_HANDLE` in `runtime.rs`, and added odd/even seqlock + concurrent resize test in `ShmFrameChannel` | `cargo clippy -p streamo-platform -p streamo-obs-compat` (0 warnings), `cargo test --workspace` (390 passed, 0 failed, 13 ignored), `backend`/`structure` `verify.py` all passed | Start **Phase 3** (`FIX-20` – `FIX-22`) |
| `2026-12-21` | Antigravity | Completed **Phase 3** (`FIX-20` – `FIX-22`): rejected invalid/traversal `plugin_id` in `remove_plugin` & skipped symlinks via `entry.file_type()` in `copy_dir_recursive` (`src/plugins/mod.rs`), added `Config::prune_profile_secrets` and pruned old keychain prefix after `rename_profile` (`src/profiles.rs`, `src/config.rs`), and enforced `0600` permissions on unreadable `config.json` backup via `write_bytes_atomic_0600` (`src/config.rs`), with unit tests for all three | `cargo test --bin streamo` (`plugins::` 6/6, `profiles::` 4/4, `config::` 32/32), `backend`/`structure` `verify.py` all passed | Start **Phase 4** (`FIX-23` – `FIX-30`) |
| `2026-12-21` | Antigravity | Completed **Phase 4** (`FIX-23` – `FIX-30`): replaced `request_animation_frame` with `on_next_frame` notify in cached `DockColumn`, passed `WeakEntity<MainView>` to `plugins::open` to invalidate `TopBar` on import/toggle/remove, routed `dropped_program_image` through `dropped_images` (capacity 3) in `PreviewView` to eliminate Studio Mode atlas leak, wired `ObsPropertyType::Button` clicks to `property_modified`, added `stop_propagation()` on `VideoFiltersView` & `PluginManagerView` row buttons + guarded `obs_props` reset, added `.min_h_0()`/`.min_w_0()` to `AudioFiltersView` & `VideoFiltersView`, offloaded `import_plugin` onto `background_executor`, and observed `&main` in `LivePanel::new` for UI language changes | `cargo test --bin streamo ui::` (83 passed, 0 failed, 3 ignored), `design/verify.py`, `ui-design-system/audit_ui.py` (3 color warnings), `structure/verify.py` all passed | Start **Phase 5** (`FIX-31` – `FIX-36`) |
| `2026-12-21` | Antigravity | Completed **Phase 5** (`FIX-31` – `FIX-36`): eliminated all workspace Clippy warnings (0 warnings under `-D warnings`, using cross-platform `sys::into_pixel_buffer`/`into_frame_buffer`), routed final 3 hardcoded colors in `main_view.rs` through `theme::current()` (0 color warnings), fixed UI truncation/gutters/cross-OS gates/fresh `ObsPropertiesView` bounds/background VST2 scan & load, fixed RT audio allocations (`pw_audio.rs`, `audio.rs`), OBS filter NaN sanitization, `PipeWireVideoStream::stop()`, `dict_lookup` non-UTF-8 skip, `ERect` `i32` widening, early-error leaks (`v4l2.rs`, `encoder.rs`, `pipewire.rs`, `obs-compat/runtime.rs`), trash collision suffix, `#[cfg(unix)]` SHM atomics, `libspeexdsp1` `.deb` Recommends, macOS `.plugin` bundle detection, and macOS `text_style` + Luma Wipe parity | `cargo clippy --workspace --all-targets -- -W clippy::undocumented_unsafe_blocks -D warnings` (0 warnings), `cargo test --workspace` (393 passed, 0 failed, 13 ignored), all 6 skill scripts (`0 color warnings`), `package-linux.sh --dry-run --tarball-only` all passed | **All phases DONE** — push `production` to run multi-OS CI before release |
