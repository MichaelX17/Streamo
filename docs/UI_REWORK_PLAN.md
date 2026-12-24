# Streamo UI Rework Plan — Obsidian Studio Telemetry

**Goal:** Redesign Streamo's GPUI desktop interface (`src/ui/`) using the visual language formalized in [DESIGN_BIBLE.md](DESIGN_BIBLE.md) and [.agents/skills/ui-design-system/SKILL.md](../.agents/skills/ui-design-system/SKILL.md) (synthesized from **AimRust** and **AppImage-Hub**), while preserving 100% of existing broadcast functionality, `ui_tests`/`mouse_tests`, and ultra-low idle GPU usage.

---

## Current UI Audit Summary

| Area | Current State (`src/ui/`) | Target State (Obsidian Studio Telemetry) |
| :--- | :--- | :--- |
| **Theme & Tokens** | Dark-only, 9 functions in `palette::*` (`src/ui/mod.rs`) + 3 raw `rgb(0x...)` in `main_view.rs`; no light mode, presets, or specular rim | Single `StreamoPalette` (`src/ui/theme.rs`) with Obsidian Dark & Alabaster Light, 6 curated presets, opaque Wayland-safe hairlines, 1 px top specular rim, auto-contrast `on_accent` |
| **Module Structure** | Monolithic files: `main_view.rs` (`6,329 LOC`), `dialogs.rs` (`3,684 LOC`), `settings.rs` (`1,699 LOC`), `audio_filters.rs` (`1,414 LOC`), `live_panel.rs` (`1,398 LOC`) | Focused submodules (`<= 600 LOC` target) sharing `src/ui/components.rs` primitives and `src/ui/breakpoints.rs` `SizeClass` |
| **TopBar** | Flat ungrouped strip mixing dropdowns, badges, toggles, and icon buttons | Grouped floating capsule zones: Left (Brand + Profile/Collection capsule), Center (Dual-coded Live/Rec telemetry pills), Right (Canvas segmented pill + Snap + Chat + Undo/Redo + Plugins + Settings circular icon buttons) |
| **Bottom Dock (5 Columns)** | Flat columns separated by raw borders (`Scenes`, `Sources`, `Mixer`, `Destinations`, `Controls`) | Floating tonal Bento cards on deep obsidian canvas with `8 px` gaps, `12 px` radii, 1 px specular top rims, micro uppercase headers, 3 px active-row accent bars, and Hold-to-Stream pill CTA |
| **Stage & Studio Mode** | Utilitarian canvas chrome; plain Studio Mode center bar | Obsidian stage framing, sleek Studio Mode transition/T-Bar capsule, floating quick-transform pill bar, crisp cyan snap alignment guides |
| **StatusBar** | Plain muted text strip | Tabular-monospace telemetry strip with dual-coded health pills (CPU, GPU, FPS, Bitrate, Dropped Frames, Audio status) |
| **Settings & Modals** | Separate ad-hoc styling across `SettingsView`, `PluginManagerView`, `AudioFiltersView`, `VideoFiltersView`, `ObsPropertiesView`, `SourceEditor`, `LivePanel` | Unified AppImage-Hub/AimRust Settings Studio (`nav_item` sidebar + grouped `settings_card` rows), consistent modal chrome with `14 px` scrollbar gutters, plus **`Cmd/Ctrl+K` Command Palette** |
| **Responsiveness** | Ad-hoc width checks | Centralized `SizeClass` (`Large`, `Medium`, `Narrow`, `Tight`) in `src/ui/breakpoints.rs` |

---

## Non-Negotiable Constraints

1. **Zero Performance Regression:** Keep `AnyView::cached` boundaries (`TopBar`, `Dock`, `DockColumn`, `StatusBar`, `LivePanel`), zero-alloc `paint_meter_levels` overlay, and the `WgpuAtlas` 1×1 sentinel in `PreviewView` (0% idle GPU on RX 580 Wayland).
2. **Config Schema Gate (`project.md`):** Phases 0–4 require **zero changes** to `src/config.rs` (`config.json`). Phase 5 (persisting theme mode/preset/accent) requires explicit user approval before modifying `src/config.rs`.
3. **Bilingual Parity:** Preserve all `tr(...)` / `trf!(...)` Spanish & English strings; keep `resources/{en,es}.lproj/InfoPlist.strings` identical.
4. **Tests Green at Every Phase:** `cargo test --workspace -- --test-threads=4`, `python3 .agents/skills/ui-design-system/audit_ui.py`, `python3 .agents/skills/design/verify.py`, and `python3 .agents/skills/structure/verify.py` must pass after each phase.

---

## Phased Execution Roadmap

### Phase 0: Token Engine, Breakpoints & Shared Component Primitives *(Zero Config Schema Changes)*
**Objective:** Establish the design-system foundation before touching screen layouts.
- **Create `src/ui/theme.rs`:**
  - Define `StreamoPalette` (4-step elevation ramp, opaque Wayland-safe hairlines, `specular`, semantic telemetry tokens, radii, `on_accent` luminance contrast helper).
  - Define the 6 curated presets (*Obsidian Studio* default, *Heronite Ice*, *Crimson Broadcast*, *Midnight Emerald*, *Alabaster Studio*, *Nordic Daylight*).
  - Provide `apply_streamo_theme(cx, &StreamoPalette)` syncing `gpui_kit::Theme` + storing the active `StreamoPalette` in GPUI global state (`cx.global::<StreamoPalette>()`).
- **Create `src/ui/breakpoints.rs`:**
  - Define `BP_LARGE = 1280.0`, `BP_MEDIUM = 960.0`, `BP_NARROW = 720.0` and `SizeClass::from_width(f32)` + unit tests.
- **Create `src/ui/components.rs`:**
  - Reusable GPUI builders: `bento_card`, `card_header`, `pill_button(ButtonTone)`, `icon_button`, `nav_row` (with 3 px left accent bar), `telemetry_pill` (dot/icon + tabular mono), `segmented_capsule`, `settings_card`, `setting_row`, `modal_shell`.
- **Clean up legacy colors:**
  - Route `src/ui/mod.rs::palette::*` through `StreamoPalette` and remove the 3 hardcoded `rgb(0x...)` calls in `src/ui/main_view.rs`.
- **Verify:** `python3 .agents/skills/ui-design-system/audit_ui.py --strict-colors` passes with `0 color warnings`.

---

### Phase 1: Floating Capsule TopBar & Tabular Telemetry StatusBar
**Objective:** Immediately modernize the framing chrome and make live broadcast telemetry scannable in <50 ms.
- **Extract `src/ui/top_bar.rs`** from `src/ui/main_view.rs`:
  - **Left Zone:** Compact Streamo brand mark + unified **Profile / Scene Collection** capsule dropdowns with subtle divider.
  - **Center Zone:** Dual-coded **LIVE** (pulsing crimson dot + tabular uptime `00:00:00`) and **REC** telemetry pills; quiet "Ready" indicator when idle.
  - **Right Zone:** Segmented **Canvas** pill (`16:9` / `9:16`), **Snap** toggle pill (`SubtleAccent` when active), **Studio Mode** pill, **Chat** toggle, **Undo/Redo** capsule, **Plugins** icon button (with active plugin count dot), and **Settings** circular icon button.
  - Responsive adaptation via `SizeClass`: hide secondary labels on `Medium`, collapse low-frequency actions into an overflow popover on `Narrow`/`Tight`.
- **Extract `src/ui/status_bar.rs`** from `src/ui/main_view.rs`:
  - Monospace tabular telemetry chips separated by subtle hairlines: **FPS**, **CPU %**, **GPU / Encoder**, **Bitrate (kbps)**, **Dropped Frames** (dual-coded emerald/amber/crimson), and **Active Profile / Collection** micro-caption on the right.

---

### Phase 2: Bento Dock Redesign & `main_view.rs` Decomposition
**Objective:** Replace the flat OBS-era 5-column bottom dock with tactile Bento cards while breaking `main_view.rs` (`6,329 LOC`) into maintainable modules.
- **Decompose `src/ui/main_view.rs`** into `src/ui/workspace/`:
  - `shell.rs` (`Shell`, drag-resize, keybindings, meter overlay)
  - `dock/mod.rs` (`Dock`, `DockColumn`, resizable Bento container on `bg_void` with `8 px` gutters)
  - `dock/scenes.rs`, `dock/sources.rs`, `dock/mixer.rs`, `dock/destinations.rs`, `dock/controls.rs`
- **Visual Upgrades per Bento Card:**
  - **Card Shell:** `surface` fill, `1 px` opaque `border`, `1 px` top `specular` rim, `12 px` radius, micro uppercase header (`SCENES`, `SOURCES`, `AUDIO MIXER`, `DESTINATIONS`, `CONTROLS`) with right-aligned circular `+` / action icon buttons.
  - **Scenes & Sources:** `32 px` rounded rows (`radius_md`), 3 px left accent pill indicator on active selection (respecting custom scene color tint), crisp Lucide eye/lock/filter icon buttons revealed cleanly without clutter, subtle `Cmd+1..9` monospace keycap hints.
  - **Audio Mixer:** Slimmed modern channel strips with crisp tabular dB peak readouts, pill mute/monitor/filter buttons, and preserved zero-alloc `paint_meter_levels` gradient overlay.
  - **Destinations:** Clean platform logo rows with dual-coded status pills (`Ready` emerald / `Missing key` amber / `Not set up` muted) and one-click toggle switches.
  - **Controls:** High-contrast pill hero CTAs (**Hold to Go Live** with smooth radial/fill progress bar, **Record** secondary/danger pill, **Studio Mode** & **Settings** compact pills).

---

### Phase 3: Stage & Studio Mode Polish (`PreviewView`)
**Objective:** Make the live canvas the unmistakable Tier-1 focal point.
- **Extract `src/ui/workspace/preview.rs`** (preserving `WgpuAtlas` 1×1 sentinel and `RenderImage` caching).
- **Obsidian Stage Framing:** Deep `bg_void` backdrop with subtle hairline canvas boundary and optional faint top ambient accent wash.
- **Studio Mode Split View:** Refined `PREVIEW` (amber/cyan micro badge) and `PROGRAM` (live crimson micro badge) card headers, centered vertical **Transition / T-Bar** capsule with tabular `%` readout, smooth T-Bar thumb, and quick-cut pill buttons.
- **Canvas Micro-HUD:** Subtle floating hover pill bar below or above the stage for quick transforms (`Fit`, `Center`, `Reset`, `Snap`) and live resolution/aspect badge (`1920×1080 · 60 fps`).
- **Selection & Guides:** Crisp `telemetry_cyan` (`#38BDF8`) snap alignment guides and clean 8 px circular/rounded resize handles with high-contrast border.

---

### Phase 4: Settings Studio, Unified Modals & `Cmd/Ctrl+K` Command Palette
**Objective:** Bring AppImage-Hub / AimRust polish to every secondary window and add keyboard-first navigation.
- **Settings Studio (`src/ui/settings.rs`):**
  - Left navigation rail (`bg_sidebar`, `208 px`) using `components::nav_row` (`36 px` height, 3 px left accent bar, Lucide icon).
  - Right scrollable pane (`24 px` margins, `14 px` scrollbar gutter) with `Bold 20 px` view title + muted subtitle and grouped `settings_card` containers (`1 px` top specular rim, `1 px` `divider` between `setting_row`s).
- **Modal & Panel Unification:**
  - Migrate `PluginManagerView` (`src/ui/plugins.rs`), `AudioFiltersView` (`src/ui/audio_filters.rs`), `VideoFiltersView` (`src/ui/video_filters.rs`), `ObsPropertiesView` (`src/ui/obs_properties.rs`), `SourceEditor` (`src/ui/dialogs.rs`), and `About` (`src/ui/about.rs`) onto `components::modal_shell` + `settings_card` + `pill_button`.
  - Split `src/ui/dialogs.rs` (`3,684 LOC`) into `src/ui/dialogs/{mod,add_source,source_editor,profiles,transitions,missing_files}.rs`.
- **Live Chat & Stream Info Rail (`src/ui/live_panel.rs`):**
  - Upgrade to a tonal Bento side panel with segmented `Chat | Stream Info` top capsule, pill send input, dual-coded platform connection pills, and refined pinned alert cards.
- **Command Palette (`src/ui/command_palette.rs` — `Cmd+K` / `Ctrl+K`):**
  - Floating spotlight modal (`modal_shell`) with pill search input and keyboard navigation (`↑`/`↓`/`Enter`/`Esc`) to switch scenes, toggle sources/mutes, toggle Studio Mode/Snap/Chat, open Plugins/Audio Filters/Settings, or start/stop Recording.

---

### Phase 5: Appearance Personalization & Theme Persistence *(Requires User Approval)*
**Objective:** Expose AimRust & AppImage-Hub's signature personalization directly inside Streamo.
> [!IMPORTANT]
> Per `.agents/rules/project.md`, modifying `src/config.rs` (`config.json` schema) requires explicit user approval before implementation.

- Add backward-compatible `#[serde(default)]` `UiAppearanceConfig` to `UiSettings` in `src/config.rs`:
  - `mode: ThemeMode` (`Dark` / `Light`)
  - `preset: String` (`obsidian-studio`, `heronite-ice`, `crimson-broadcast`, `midnight-emerald`, `alabaster-studio`, `nordic-daylight`, `custom`)
  - `accent_rgb: [u8; 3]`
  - `corner_radius: u8` (`8..=16`, default `12`)
  - `borders_enabled: bool` (default `true`)
  - `specular_rim: bool` (default `true`)
- Add an **Appearance** tab to `SettingsView` featuring:
  - 6 visual 1-click **Preset Cards** with live mini color swatches.
  - Dark / Light mode segmented toggle.
  - 8 curated accent swatches + hex input.
  - Corner radius slider (`Sharp 8 px` / `Balanced 12 px` / `Soft 16 px`) and Hairline Borders / Specular Rim toggles—applying instantaneously with zero restart.

---

### Phase 6: Verification, Performance Audit & Cross-OS Polish
**Objective:** Guarantee production stability across Linux (Wayland/X11), macOS 14+, and Windows.
- Run automated checks:
  - `python3 .agents/skills/ui-design-system/audit_ui.py --strict-colors`
  - `python3 .agents/skills/design/verify.py`
  - `python3 .agents/skills/structure/verify.py`
  - `cargo check --workspace --all-targets` (0 warnings)
  - `cargo test --workspace -- --test-threads=4` (all `ui_tests`, `mouse_tests`, `live_panel::tests` passing)
- Live Linux Wayland QA:
  - Verify opaque hairline borders produce zero compositor alpha bleed.
  - Verify idle GPU stays ~0% and CPU stays ≤10% of 1 core (no `WgpuAtlas` thrash or broken `AnyView::cached` invalidation).
  - Verify Dark & Light mode contrast across all modals, audio meters, and Studio Mode.
- Push for multi-OS GitHub Actions CI verification (`ubuntu-latest`, `windows-latest`, `macos-14`).
