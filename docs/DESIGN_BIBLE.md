# Streamo Design Bible — Obsidian Studio Telemetry

**Unified Visual Language & GPUI Implementation Specification**  
Synthesized from **AimRust** (*Cyber-Industrial Telemetry / Heronite Ice*) and **AppImage-Hub** (*Obsidian / Alabaster Studio*) for **Streamo** (Rust + GPUI cross-platform broadcast studio).

---

## 1. Design Philosophy & Visual DNA

Broadcasters operate under high cognitive load: managing live video stages, audio meters, chat feeds, scenes, and stream health simultaneously. Every surface must enable **instant peripheral scanning (<50 ms)** without visual fatigue or chrome clutter.

This system fuses two proven desktop aesthetics into one cohesive GPUI studio language:

1. **Tonal Depth Over Murky Shadows:** Elevation is communicated through a crisp 4-step surface luminance ramp and **1 px opaque hairline borders**—never heavy blurred drop shadows on dark backgrounds.
2. **Wayland-Safe Opaque Hairlines & Top Specular Rims:** All structural borders and dividers are pre-blended 100% opaque RGB colors (preventing alpha-channel punch-through on Linux/Wayland compositors), paired with a delicate **1 px top specular highlight** on elevated Bento cards.
3. **3-Tier Chromatic Luminance Hierarchy:**
   - **Tier 1 (High Luminance — Primary Focus):** Crisp primary ink (`#EEF2F7` / `#181822`), the live video stage, hero CTAs (*Go Live / Record*), and active selection indicators.
   - **Tier 2 (Dual-Coded Semantic Telemetry):** Status pills combining **color + icon/glyph** (Live crimson, Connected emerald, Caution amber, Active accent) so state is readable peripherally and accessible to color-vision-deficient users.
   - **Tier 3 (Low-Arousal Structural Chrome):** Muted slate borders, micro uppercase section captions, and quiet toolbar icons that recede into peripheral vision while live.
4. **Zero-Jitter Tabular Telemetry:** Every dynamic number (uptime, FPS, bitrate, dropped frames, dB readouts, viewer counts) uses **tabular monospace** so digits never shift horizontally at 30–60 Hz.
5. **Dark & Light Parity + Personalization:** First-class **Obsidian Dark** and **Alabaster Light** modes with auto-contrast `on_accent` ink and curated 1-click studio presets.

---

## 2. Color Tokens & Elevation Ladder

All UI views must consume tokens from a single `StreamoPalette` source of truth (never raw `rgb(0x...)` in feature views).

### 2.1 Base Surface & Text Tokens

| Token | Obsidian Dark (Default) | Alabaster Light | Role |
| :--- | :--- | :--- | :--- |
| `bg_void` | `#080A0F` | `#EEF1F6` | Deepest stage backdrop & window canvas |
| `bg_sidebar` | `#0F1219` | `#E8ECF2` | Inset chrome (TopBar, StatusBar, Settings nav) |
| `surface` | `#151923` | `#FFFFFF` | Primary Bento cards (Dock panels, Settings cards) |
| `surface_raised` | `#1C212E` | `#F1F3F8` | Inputs, secondary buttons, nested tiles, chips |
| `surface_hover` | `#242B3B` | `#E6EAF2` | Interactive hover surface |
| `border` | `#252C3B` | `#D6DCE6` | Default 1 px opaque hairline border |
| `border_hover` | `#364156` | `#B8C3D4` | Focused / hovered 1 px border |
| `divider` | `#1E2432` | `#E2E7F0` | Internal row dividers inside cards |
| `specular` | `#2E374B` | `#FFFFFF` | Delicate 1 px top-edge card rim highlight |
| `text_primary` | `#EEF2F7` | `#181822` | Titles, hero numerals, active labels (**>14:1** contrast) |
| `text_secondary` | `#9CA6BA` | `#52586A` | Descriptions, inactive tabs, secondary labels (**>6.5:1**) |
| `text_muted` | `#667085` | `#7E869A` | Micro uppercase captions, hints, placeholders |

### 2.2 Brand, Accent & Semantic Telemetry Tokens

| Token | Dark Mode | Light Mode | Role & Dual-Code Pairing |
| :--- | :--- | :--- | :--- |
| `accent` | `#6366F1` (Indigo) | `#4F46E5` | Primary interactive focus, active selection, sliders |
| `accent_hover` | `#818CF8` | `#4338CA` | Primary hover state |
| `accent_soft` | `accent @ 15%` | `accent @ 11%` | Active nav row wash, subtle accent pill fill |
| `on_accent` | Auto (`luminance > 152` → `#0C1218`, else `#F8FAFC`) | Auto | Guaranteed readable ink on any custom accent |
| `telemetry_cyan` | `#38BDF8` | `#0284C7` | Snap alignment guides, live bitrate/FPS curve accent |
| `live_danger` | `#F43F5E` | `#DC2626` | **LIVE / REC** badge, clipping peak, destructive actions (`●` dot / `■` stop) |
| `live_danger_soft` | `#38111D` | `#FEE2E2` | Danger pill container fill |
| `ok_success` | `#34D399` | `#15803D` | Healthy stream, destination ready, nominal audio (`✓` / `▲`) |
| `ok_success_soft` | `#062E23` | `#DCFCE7` | Success pill container fill |
| `warn_caution` | `#FBBF24` | `#B45309` | Dropped frames, missing key, audio hot zone (`▲` / `!`) |
| `warn_caution_soft` | `#2D1F07` | `#FEF3C7` | Warning pill container fill |

### 2.3 Curated Studio Presets

| Preset | Mode | Accent | Highlight / Detail | Canvas → Surface | Character |
| :--- | :--- | :--- | :--- | :--- | :--- |
| **Obsidian Studio** *(Default)* | Dark | `#6366F1` | `#38BDF8` | `#080A0F` → `#151923` | Linear-inspired broadcast dark |
| **Heronite Ice** | Dark | `#A5DCEB` | `#F5CD5B` | `#07090C` → `#141922` | AimRust Nord glass & glacial ice |
| **Crimson Broadcast** | Dark | `#FF3B5C` | `#FF6B81` | `#0D0A0F` → `#1A151C` | Raycast-style high-energy dark |
| **Midnight Emerald** | Dark | `#10B981` | `#34D399` | `#070D0B` → `#111C18` | Deep slate & studio mint |
| **Alabaster Studio** | Light | `#4F46E5` | `#6366F1` | `#EEF1F6` → `#FFFFFF` | Crisp daylight studio |
| **Nordic Daylight** | Light | `#0284C7` | `#0EA5E9` | `#EFF5FB` → `#FFFFFF` | Cool mist & ocean blue |

---

## 3. Typography & Optical Hierarchy

Use real font weights (Regular `400`, Medium `500`, SemiBold `600`, Bold `700`) and dedicated Monospace for telemetry. Never fake hierarchy with color alone.

| Level | Family | Size / Line | Weight | Case / Tracking | Usage |
| :--- | :--- | :--- | :--- | :--- | :--- |
| **View Title** | Sans | `18–20 px` / `24 px` | Bold (700) | Sentence | Settings section titles, modal headers |
| **Telemetry Hero** | Monospace | `20–24 px` / `28 px` | Bold (700) | Tabular | Live duration timer, Studio Mode transition % |
| **Panel Header** | Sans | `11 px` / `14 px` | SemiBold (600) | `UPPERCASE` `+0.06em` | Dock card titles (`SCENES`, `SOURCES`, `AUDIO MIXER`) |
| **Row / Control** | Sans | `13 px` / `18 px` | Medium (500) | Standard | Scene/source rows, settings labels, buttons |
| **Body / Hint** | Sans | `12 px` / `16 px` | Regular (400) | Standard | Setting hints, empty states, chat messages |
| **Stat Pill / Badge** | Monospace | `11 px` / `14 px` | SemiBold (600) | Tabular | `LIVE 01:24:08`, `60 FPS`, `6000 kbps`, `-12 dB` |
| **Micro Caption** | Sans | `10 px` / `12 px` | SemiBold (600) | `UPPERCASE` `+0.08em` | Group titles, shortcut keycaps, meter scale ticks |

---

## 4. Spatial Grid, Radii & Responsive Breakpoints

### 4.1 4 px / 8 px Base Spatial Rhythm
- **`SPACE_XS` (`4 px`):** Icon-to-label gap, numeral-to-unit gap (`60` `FPS`), badge internal vertical padding.
- **`SPACE_SM` (`8 px`):** Gap between adjacent Bento dock cards, stacked list rows, toolbar capsule gaps.
- **`SPACE_MD` (`12 px`):** Standard Bento card internal padding (`12 px` in dense dock, `16 px` in Settings/Modals), form field spacing.
- **`SPACE_LG` (`16 px`):** Modal/Settings card padding, section gaps.
- **`SPACE_XL` (`24 px`):** Modal outer margins, Settings page margins.

### 4.2 Parameterized Corner Radii
- **`radius_panel` / `radius_lg` (`12 px` default, configurable `8–16 px`):** Bento dock cards, Settings cards, floating modals/popovers.
- **`radius_md` (`8 px`):** List rows, inputs, nested sub-tiles, segmented control tracks.
- **`radius_sm` (`5 px`):** Industrial tags, inline shortcut keycaps, compact chips.
- **`RADIUS_PILL` (`9999 px` / `rounded_full()`):** Primary CTAs (*Go Live*, *Record*), status badges, search inputs, circular `30–32 px` icon buttons.

### 4.3 Responsive `SizeClass` Breakpoints (`src/ui/breakpoints.rs`)
Every width-dependent layout choice must route through `SizeClass::from_width(viewport_w)`:
- **`Large` (`≥ 1280 px`):** Full 5-column Bento dock + side-by-side Studio Mode + optional Live Chat rail + full TopBar labels.
- **`Medium` (`960..1280 px`):** Compact TopBar (icon-only secondary actions, abbreviated labels), tighter dock column minimums.
- **`Narrow` (`720..960 px`):** TopBar collapses secondary toggles into an overflow popover; Live Chat overlays as a floating drawer; dock allows horizontal compression.
- **`Tight` (`< 720 px`):** Compact single-purpose chrome; StatusBar hides secondary telemetry pills to protect stage visibility.

---

## 5. Core Component Blueprints (GPUI Mapping)

### 5.1 Bento Card (`components::bento_card`)
- **Fill:** `p.surface`
- **Border:** `1 px solid p.border` (opaque)
- **Top Specular Rim:** 1 px inner top highlight (`p.specular` via top border or inset `BoxShadow` `0 1px 0 0`) on cards wider than `36 px`.
- **Radius:** `p.radius_lg` (`12 px`)
- **Header Strip:** Micro uppercase title (`11 px` SemiBold, `p.text_muted`) on the left, compact icon action buttons (`26–28 px` ghost pills) on the right, separated by a `1 px` `p.divider` hairline.

### 5.2 Button Tone System (`components::pill_button` & `icon_button`)
| Tone | Default Fill | Hover Fill | Text / Icon | Border |
| :--- | :--- | :--- | :--- | :--- |
| **`Primary`** | `p.accent` | `p.accent_hover` | `p.on_accent` (Bold) | None |
| **`Secondary`** | `p.surface_raised` | `p.surface_hover` | `p.text_primary` (Medium) | `1 px p.border` → `p.border_hover` |
| **`Ghost`** | `Transparent` | `p.surface_hover` | `p.text_secondary` → `p.text_primary` | None |
| **`Danger`** | `p.live_danger` | Lightened `live_danger` | `#FFFFFF` (Bold) | None |
| **`SubtleAccent`** | `p.accent_soft` | Stronger `accent_soft` | `p.accent` (Medium) | `1 px accent @ 25%` |

### 5.3 Selection / Navigation Row (`components::nav_row` & list rows)
- **Height:** `32–36 px`, `rounded(p.radius_md)`.
- **Active State:** `p.accent_soft` background, **3 px × 16 px vertical accent pill bar** inset on the left edge, `p.accent` (or `p.text_primary` for dense lists) SemiBold text, optional right-aligned tabular count badge.
- **Hover State:** `p.surface_hover` background, smooth icon brightening (`text_secondary` → `text_primary`).

### 5.4 Dual-Coded Telemetry Pill (`components::telemetry_pill`)
- **Shape:** `rounded_full()`, height `22–24 px`, horizontal padding `8–10 px`.
- **Anatomy:** `[Status Dot / Lucide Icon]` + `4 px` gap + `[Monospace Tabular Value]`.
- **Semantic Fill:** `*_soft` background + `1 px` tinted border + high-contrast semantic text.

### 5.5 Lucide Vector Iconography
- Use embedded Lucide SVGs (`AppIcon` + `gpui-kit` `IconName`) at `14–16 px` (`1.6 px` visual stroke weight).
- **Zero emojis** in buttons, tabs, headers, or status pills.

### 5.6 Interactive Modals, Popovers & Command Palette
- Elevated `p.surface` (or `p.surface_raised` for popovers) with `1 px solid p.border_hover`, `p.radius_lg + 2 px` radius, backdrop scrim (`rgba(0,0,0,0.55)` dark / `rgba(15,23,42,0.35)` light), and fixed header + scrollable body (with `14 px` scrollbar gutter) + fixed action footer.

---

## 6. Architectural Checklist for UI Changes

- [ ] **Zero Raw Colors in Views:** No `rgb(0x...)` or `rgba(0x...)` outside `src/ui/theme.rs` (enforced by `.agents/skills/ui-design-system/audit_ui.py`).
- [ ] **Tabular Telemetry:** All live counters, timers, FPS, bitrate, and dB labels use monospace tabular formatting.
- [ ] **Dual-Coded Status:** Every semantic state pairs color with a dot, icon, or directional glyph.
- [ ] **4 px / 8 px Grid:** All padding, gaps, and margins snap to multiples of `4 px`.
- [ ] **Wayland-Safe Opaque Hairlines:** Borders and dividers use opaque pre-blended RGB tokens.
- [ ] **Cached View Discipline:** Preserve `AnyView::cached` boundaries and the `WgpuAtlas` 1×1 sentinel in `PreviewView` so idle GPU remains ~0%.
- [ ] **UI/Engine Separation:** UI modules dispatch intents via `MainView` / `Engine` handles—never call `platform::*` FFI or raw HTTP clients directly from render code.
