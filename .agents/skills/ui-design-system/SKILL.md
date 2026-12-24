---
name: ui-design-system
description: Obsidian Studio Telemetry design system (AimRust + AppImage-Hub visual DNA) for Streamo's GPUI desktop UI. Use when designing, styling, or refactoring src/ui/ views, themes, or components.
---

# Skill: UI Design System ("Obsidian Studio Telemetry")

Canonical spec: [DESIGN_BIBLE.md](../../../docs/DESIGN_BIBLE.md).

## Visual DNA
- **Tonal elevation, no murky shadows:** 4-step surface ramp (`bg_void` → `bg_sidebar` → `surface` → `surface_raised` → `surface_hover`) with **1 px opaque Wayland-safe hairlines** and a **1 px top specular rim** on Bento cards.
- **Dark + Light parity:** Derive all colors from `StreamoPalette` (`src/ui/theme.rs`) and GPUI `cx.theme()` so Dark and Light modes and custom accents stay legible (`on_accent` auto-contrast).
- **4 px / 8 px spatial rhythm & radii:** Snap spacing to `4/8/12/16/24 px`; use `radius_lg` (12 px) for Bento cards, `radius_md` (8 px) for rows/inputs, `RADIUS_PILL` for CTAs/status badges/search.
- **Typography & zero-jitter telemetry:** Real font weights + monospace tabular numerals for all live metrics (uptime, FPS, bitrate, dB, viewers). Micro uppercase (`10–11 px`, tracked) for section/card headers.
- **Dual-coded semantic states:** Always pair color with an icon, dot, or glyph (`AppIcon` / Lucide SVGs only—zero emojis in UI chrome).

## Guardrails
1. **No hardcoded colors in views:** Keep `rgb(0x...)` / `rgba(0x...)` strictly inside `src/ui/theme.rs` (and `src/ui/mod.rs` until Phase 0 migration completes).
2. **Use shared primitives:** Build screens with `bento_card`, `pill_button`, `icon_button`, `nav_row`, `telemetry_pill`, and `SizeClass` breakpoints (`src/ui/breakpoints.rs`) instead of ad-hoc inline styling.
3. **Preserve GPU/render performance:** Keep `AnyView::cached` boundaries, `paint_meter_levels` overlay, and the `WgpuAtlas` sentinel intact.
4. **Keep modules focused:** Avoid expanding monolithic files (`>600 LOC`); split new panels into dedicated submodules.
5. **Config schema gate:** Ask the user before adding theme persistence fields to `src/config.rs`.

## Verify
Run the zero-dependency UI token & module auditor:
```sh
python3 .agents/skills/ui-design-system/audit_ui.py
```
Also run `python3 .agents/skills/design/verify.py` before handoff.
