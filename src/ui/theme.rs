// SPDX-License-Identifier: GPL-3.0-only
//! Obsidian Studio Telemetry visual tokens & live theme engine for Streamo's GPUI UI.
//!
//! Single source of truth for Dark & Light 4-step tonal surface elevation,
//! Wayland-safe 1 px opaque hairlines, 1 px top specular rims, semantic
//! telemetry colors, curated 1-click studio presets, and parameterized radii.
//! See `docs/DESIGN_BIBLE.md`.

use crate::config::{ThemeModeConfig, UiAppearanceConfig};
use crate::i18n::tr;
use gpui_kit::component::{Theme, ThemeMode};
use gpui_kit::{App, Hsla, Pixels, px, rgb};
use std::sync::RwLock;

/// Spatial rhythm tokens (4 px / 8 px base grid).
#[allow(dead_code)]
pub const SPACE_XS: f32 = 4.;
#[allow(dead_code)]
pub const SPACE_SM: f32 = 8.;
#[allow(dead_code)]
pub const SPACE_MD: f32 = 12.;
#[allow(dead_code)]
pub const SPACE_LG: f32 = 16.;
#[allow(dead_code)]
pub const SPACE_XL: f32 = 24.;

/// Metadata for each curated 1-click Studio Theme preset.
#[derive(Clone, Copy, Debug)]
pub struct StudioPreset {
    pub id: &'static str,
    pub name: &'static str,
    pub tagline_es: &'static str,
    pub tagline_en: &'static str,
    pub mode: ThemeModeConfig,
    pub accent_rgb: [u8; 3],
    pub highlight_rgb: [u8; 3],
    pub bg_void_rgb: [u8; 3],
    pub bg_sidebar_rgb: [u8; 3],
    pub surface_rgb: [u8; 3],
    pub surface_raised_rgb: [u8; 3],
    pub surface_hover_rgb: [u8; 3],
    pub capsule_rgb: [u8; 3],
    pub border_rgb: [u8; 3],
    pub border_hover_rgb: [u8; 3],
    pub divider_rgb: [u8; 3],
    pub specular_rgb: [u8; 3],
}

impl StudioPreset {
    pub fn tagline(self) -> &'static str {
        tr(self.tagline_es, self.tagline_en)
    }
}

/// Curated studio presets from `docs/DESIGN_BIBLE.md`.
pub const PRESETS: [StudioPreset; 6] = [
    StudioPreset {
        id: "obsidian-studio",
        name: "Obsidian Studio",
        tagline_es: "Oscuro lineal de estudio",
        tagline_en: "Linear-inspired broadcast dark",
        mode: ThemeModeConfig::Dark,
        accent_rgb: [0x63, 0x66, 0xF1],
        highlight_rgb: [0x38, 0xBD, 0xF8],
        bg_void_rgb: [0x08, 0x0A, 0x0F],
        bg_sidebar_rgb: [0x0F, 0x12, 0x19],
        surface_rgb: [0x15, 0x19, 0x23],
        surface_raised_rgb: [0x1C, 0x21, 0x2E],
        surface_hover_rgb: [0x24, 0x2B, 0x3B],
        capsule_rgb: [0x13, 0x17, 0x20],
        border_rgb: [0x25, 0x2C, 0x3B],
        border_hover_rgb: [0x36, 0x41, 0x56],
        divider_rgb: [0x1E, 0x24, 0x32],
        specular_rgb: [0x2E, 0x37, 0x4B],
    },
    StudioPreset {
        id: "heronite-ice",
        name: "Heronite Ice",
        tagline_es: "Cristal nórdico y hielo glacial",
        tagline_en: "Nordic glass & glacial ice",
        mode: ThemeModeConfig::Dark,
        accent_rgb: [0xA5, 0xDC, 0xEB],
        highlight_rgb: [0xF5, 0xCD, 0x5B],
        bg_void_rgb: [0x07, 0x09, 0x0C],
        bg_sidebar_rgb: [0x0D, 0x11, 0x17],
        surface_rgb: [0x14, 0x19, 0x22],
        surface_raised_rgb: [0x1B, 0x22, 0x2E],
        surface_hover_rgb: [0x23, 0x2C, 0x3B],
        capsule_rgb: [0x11, 0x16, 0x1E],
        border_rgb: [0x24, 0x2E, 0x3D],
        border_hover_rgb: [0x37, 0x46, 0x5C],
        divider_rgb: [0x1C, 0x24, 0x30],
        specular_rgb: [0x31, 0x3F, 0x54],
    },
    StudioPreset {
        id: "crimson-broadcast",
        name: "Crimson Broadcast",
        tagline_es: "Oscuro enérgico de emisión",
        tagline_en: "High-energy broadcast dark",
        mode: ThemeModeConfig::Dark,
        accent_rgb: [0xFF, 0x3B, 0x5C],
        highlight_rgb: [0xFF, 0x6B, 0x81],
        bg_void_rgb: [0x0D, 0x0A, 0x0F],
        bg_sidebar_rgb: [0x14, 0x10, 0x17],
        surface_rgb: [0x1A, 0x15, 0x1C],
        surface_raised_rgb: [0x23, 0x1C, 0x26],
        surface_hover_rgb: [0x2D, 0x24, 0x31],
        capsule_rgb: [0x18, 0x13, 0x1B],
        border_rgb: [0x31, 0x26, 0x36],
        border_hover_rgb: [0x47, 0x36, 0x4E],
        divider_rgb: [0x26, 0x1E, 0x2A],
        specular_rgb: [0x3E, 0x30, 0x45],
    },
    StudioPreset {
        id: "midnight-emerald",
        name: "Midnight Emerald",
        tagline_es: "Pizarra profunda y menta estudio",
        tagline_en: "Deep slate & studio mint",
        mode: ThemeModeConfig::Dark,
        accent_rgb: [0x10, 0xB9, 0x81],
        highlight_rgb: [0x34, 0xD3, 0x99],
        bg_void_rgb: [0x07, 0x0D, 0x0B],
        bg_sidebar_rgb: [0x0C, 0x15, 0x12],
        surface_rgb: [0x11, 0x1C, 0x18],
        surface_raised_rgb: [0x18, 0x26, 0x21],
        surface_hover_rgb: [0x20, 0x31, 0x2B],
        capsule_rgb: [0x0F, 0x19, 0x16],
        border_rgb: [0x21, 0x34, 0x2D],
        border_hover_rgb: [0x31, 0x4B, 0x41],
        divider_rgb: [0x19, 0x28, 0x23],
        specular_rgb: [0x2B, 0x44, 0x3B],
    },
    StudioPreset {
        id: "alabaster-studio",
        name: "Alabaster Studio",
        tagline_es: "Estudio claro de alta precisión",
        tagline_en: "Crisp daylight studio",
        mode: ThemeModeConfig::Light,
        accent_rgb: [0x4F, 0x46, 0xE5],
        highlight_rgb: [0x02, 0x84, 0xC7],
        bg_void_rgb: [0xEE, 0xF1, 0xF6],
        bg_sidebar_rgb: [0xE6, 0xEA, 0xF2],
        surface_rgb: [0xFF, 0xFF, 0xFF],
        surface_raised_rgb: [0xF3, 0xF5, 0xFA],
        surface_hover_rgb: [0xE8, 0xEC, 0xF4],
        capsule_rgb: [0xF7, 0xF9, 0xFC],
        border_rgb: [0xD4, 0xDB, 0xE6],
        border_hover_rgb: [0xB4, 0xC0, 0xD2],
        divider_rgb: [0xE3, 0xE8, 0xF0],
        specular_rgb: [0xFF, 0xFF, 0xFF],
    },
    StudioPreset {
        id: "nordic-daylight",
        name: "Nordic Daylight",
        tagline_es: "Bruma fría y azul océano",
        tagline_en: "Cool mist & ocean blue",
        mode: ThemeModeConfig::Light,
        accent_rgb: [0x02, 0x84, 0xC7],
        highlight_rgb: [0x0E, 0xA5, 0xE9],
        bg_void_rgb: [0xEB, 0xF2, 0xF8],
        bg_sidebar_rgb: [0xE2, 0xEC, 0xF5],
        surface_rgb: [0xFF, 0xFF, 0xFF],
        surface_raised_rgb: [0xF1, 0xF6, 0xFB],
        surface_hover_rgb: [0xE4, 0xEE, 0xF7],
        capsule_rgb: [0xF5, 0xF9, 0xFD],
        border_rgb: [0xCE, 0xDC, 0xE8],
        border_hover_rgb: [0xA9, 0xC0, 0xD4],
        divider_rgb: [0xDF, 0xE9, 0xF2],
        specular_rgb: [0xFF, 0xFF, 0xFF],
    },
];

/// Curated accent color swatches for 1-click customization.
pub const ACCENT_SWATCHES: [(&str, [u8; 3]); 8] = [
    ("Indigo", [0x63, 0x66, 0xF1]),
    ("Sky", [0x38, 0xBD, 0xF8]),
    ("Ice", [0xA5, 0xDC, 0xEB]),
    ("Emerald", [0x10, 0xB9, 0x81]),
    ("Amber", [0xF5, 0x9E, 0x0B]),
    ("Crimson", [0xFF, 0x3B, 0x5C]),
    ("Violet", [0xA8, 0x55, 0xF7]),
    ("Rose", [0xEC, 0x48, 0x99]),
];

pub fn find_preset(id: &str) -> &'static StudioPreset {
    PRESETS.iter().find(|p| p.id == id).unwrap_or(&PRESETS[0])
}

#[inline]
pub fn rgb_u8([r, g, b]: [u8; 3]) -> Hsla {
    let hex = (u32::from(r) << 16) | (u32::from(g) << 8) | u32::from(b);
    rgb(hex).into()
}

/// Linear RGB blend between two `[u8; 3]` colors (`t` in `0.0..=1.0`).
#[inline]
fn mix_rgb(a: [u8; 3], b: [u8; 3], t: f32) -> [u8; 3] {
    let t = t.clamp(0.0, 1.0);
    let ch = |x: u8, y: u8| (f32::from(x) + (f32::from(y) - f32::from(x)) * t).round() as u8;
    [ch(a[0], b[0]), ch(a[1], b[1]), ch(a[2], b[2])]
}

/// Pre-blends `fg` over `bg` at weight `t` (`0.0..=1.0`), returning a 100% opaque
/// Wayland-safe `Hsla` color with `a = 1.0`.
#[inline]
pub fn blend_over(bg: Hsla, fg: Hsla, t: f32) -> Hsla {
    let t = t.clamp(0.0, 1.0);
    let (a, b) = (bg.to_rgb(), fg.to_rgb());
    let l = |x: f32, y: f32| (x + (y - x) * t).clamp(0.0, 1.0);
    gpui_kit::Rgba { r: l(a.r, b.r), g: l(a.g, b.g), b: l(a.b, b.b), a: 1.0 }.into()
}

/// WCAG 2.1 relative luminance for an sRGB triple (`0.0..=1.0`).
#[inline]
pub fn relative_luminance([r, g, b]: [u8; 3]) -> f32 {
    let lin = |v: u8| {
        let c = f32::from(v) / 255.0;
        if c <= 0.04045 { c / 12.92 } else { ((c + 0.055) / 1.055).powf(2.4) }
    };
    0.2126 * lin(r) + 0.7152 * lin(g) + 0.0722 * lin(b)
}

/// WCAG 2.1 contrast ratio between two sRGB triples (`1.0..=21.0`).
#[inline]
pub fn contrast_ratio(a: [u8; 3], b: [u8; 3]) -> f32 {
    let la = relative_luminance(a);
    let lb = relative_luminance(b);
    (la.max(lb) + 0.05) / (la.min(lb) + 0.05)
}

#[cfg(test)]
#[inline]
pub fn hsla_to_rgb_u8(color: Hsla) -> [u8; 3] {
    let c = color.to_rgb();
    let ch = |v: f32| (v.clamp(0.0, 1.0) * 255.0).round() as u8;
    [ch(c.r), ch(c.g), ch(c.b)]
}

/// Automatic high-contrast foreground ink for any accent RGB using WCAG 2.1
/// relative luminance contrast comparison against `#0C1218` vs `#F8FAFC`.
pub fn on_accent_for_rgb(rgb_val: [u8; 3]) -> Hsla {
    const DARK_INK: [u8; 3] = [0x0C, 0x12, 0x18];
    const LIGHT_INK: [u8; 3] = [0xF8, 0xFA, 0xFC];
    if contrast_ratio(rgb_val, DARK_INK) >= contrast_ratio(rgb_val, LIGHT_INK) {
        rgb_u8(DARK_INK)
    } else {
        rgb_u8(LIGHT_INK)
    }
}

/// Derives a WCAG AA (`>= 4.5:1`) accent ink for text and icons placed on
/// `surface_rgb` or `soft_rgb` (auto-darkening bright swatches in Light Mode and
/// auto-lightening deep swatches in Dark Mode).
pub fn accent_ink_rgb(accent_rgb: [u8; 3], surface_rgb: [u8; 3], soft_rgb: [u8; 3], is_dark: bool) -> [u8; 3] {
    const MIN_CONTRAST: f32 = 4.5;
    let passes = |c: [u8; 3]| contrast_ratio(c, surface_rgb) >= MIN_CONTRAST && contrast_ratio(c, soft_rgb) >= MIN_CONTRAST;
    if passes(accent_rgb) {
        return accent_rgb;
    }
    let target = if is_dark { [0xFF, 0xFF, 0xFF] } else { [0x00, 0x00, 0x00] };
    for step in 1..=45 {
        let candidate = mix_rgb(accent_rgb, target, step as f32 * 0.02);
        if passes(candidate) {
            return candidate;
        }
    }
    mix_rgb(accent_rgb, target, 0.90)
}

/// Resolved Obsidian Studio Telemetry palette.
#[derive(Clone, Copy, Debug)]
#[allow(dead_code)]
pub struct StreamoPalette {
    pub is_dark: bool,
    pub borders_enabled: bool,
    pub specular_rim: bool,

    // 4-step tonal surface elevation ladder
    pub bg_void: Hsla,
    pub bg_sidebar: Hsla,
    pub surface: Hsla,
    pub surface_raised: Hsla,
    pub surface_hover: Hsla,
    pub capsule_bg: Hsla,

    // Wayland-safe 100% opaque hairlines & top specular rim
    pub border: Hsla,
    pub border_hover: Hsla,
    pub divider: Hsla,
    pub specular: Hsla,

    // Typography ink
    pub text_primary: Hsla,
    pub text_secondary: Hsla,
    pub text_muted: Hsla,

    // Brand & interactive accent
    pub accent: Hsla,
    pub accent_hover: Hsla,
    pub accent_active: Hsla,
    pub accent_soft: Hsla,
    pub accent_soft_hover: Hsla,
    pub accent_border: Hsla,
    pub accent_border_hover: Hsla,
    pub accent_ink: Hsla,
    pub on_accent: Hsla,
    pub on_danger: Hsla,

    // Semantic telemetry (paired with icons/dots) — all borders & fills 100% opaque
    pub telemetry_cyan: Hsla,
    pub telemetry_cyan_soft: Hsla,
    pub telemetry_cyan_border: Hsla,
    pub live_danger: Hsla,
    pub live_danger_hover: Hsla,
    pub live_danger_active: Hsla,
    pub live_danger_soft: Hsla,
    pub live_danger_border: Hsla,
    pub ok_success: Hsla,
    pub ok_success_soft: Hsla,
    pub ok_success_border: Hsla,
    pub warn_caution: Hsla,
    pub warn_caution_soft: Hsla,
    pub warn_caution_border: Hsla,
    pub warn_caution_badge_bg: Hsla,

    // Parameterized radii
    pub radius_sm: Pixels,
    pub radius_md: Pixels,
    pub radius_lg: Pixels,
    pub radius_pill: Pixels,
}

impl StreamoPalette {
    /// Default **Obsidian Studio** dark palette.
    pub fn obsidian_studio() -> Self {
        Self::from_appearance(&UiAppearanceConfig::default())
    }

    /// Resolves a complete `StreamoPalette` from persistent appearance preferences.
    pub fn from_appearance(cfg: &UiAppearanceConfig) -> Self {
        let preset = find_preset(&cfg.preset);
        let is_dark = cfg.mode == ThemeModeConfig::Dark;

        // If the user switched Dark/Light independently from the preset's native mode,
        // pick the neutral Dark or Light base ramp while preserving their chosen accent.
        let base = if preset.mode == cfg.mode {
            preset
        } else if is_dark {
            &PRESETS[0]
        } else {
            &PRESETS[4]
        };

        let accent_rgb = cfg.accent_rgb.unwrap_or(preset.accent_rgb);
        let accent = rgb_u8(accent_rgb);
        let accent_hover_rgb = if is_dark {
            mix_rgb(accent_rgb, [0xFF, 0xFF, 0xFF], 0.22)
        } else {
            mix_rgb(accent_rgb, [0x00, 0x00, 0x00], 0.14)
        };
        let accent_active_rgb = if is_dark {
            mix_rgb(accent_rgb, [0x00, 0x00, 0x00], 0.16)
        } else {
            mix_rgb(accent_rgb, [0x00, 0x00, 0x00], 0.26)
        };
        let accent_soft_rgb = mix_rgb(base.surface_rgb, accent_rgb, if is_dark { 0.18 } else { 0.13 });
        let accent_soft_hover_rgb = mix_rgb(base.surface_rgb, accent_rgb, if is_dark { 0.28 } else { 0.22 });
        let accent_border_rgb = mix_rgb(base.surface_rgb, accent_rgb, if is_dark { 0.42 } else { 0.36 });
        let accent_border_hover_rgb = mix_rgb(base.surface_rgb, accent_rgb, if is_dark { 0.64 } else { 0.56 });
        let accent_ink = rgb_u8(accent_ink_rgb(accent_rgb, base.surface_rgb, accent_soft_rgb, is_dark));

        let radius_lg_val = f32::from(cfg.corner_radius.clamp(8, 16));
        let radius_md_val = (radius_lg_val - 4.0).clamp(4.0, 12.0);
        let radius_sm_val = (radius_lg_val * 0.42).round().clamp(4.0, 6.0);

        let (text_primary, text_secondary, text_muted) = if is_dark {
            (rgb(0xEEF2F7).into(), rgb(0x9CA6BA).into(), rgb(0x808BA2).into())
        } else {
            (rgb(0x181822).into(), rgb(0x52586A).into(), rgb(0x60697E).into())
        };

        // Semantic telemetry stays independent of preset accent/highlight hues so
        // PREVIEW / live kbps never resemble PROGRAM red or caution amber.
        let (
            telemetry_cyan_rgb,
            live_danger_rgb,
            live_danger_hover_rgb,
            live_danger_active_rgb,
            live_danger_soft_rgb,
            ok_success_rgb,
            ok_success_soft_rgb,
            warn_caution_rgb,
            warn_caution_soft_rgb,
        ) = if is_dark {
            (
                [0x38, 0xBD, 0xF8],
                [0xF4, 0x3F, 0x5E],
                [0xFB, 0x71, 0x85],
                [0xE1, 0x1D, 0x48],
                [0x38, 0x11, 0x1D],
                [0x34, 0xD3, 0x99],
                [0x06, 0x2E, 0x23],
                [0xFB, 0xBF, 0x24],
                [0x2D, 0x1F, 0x07],
            )
        } else {
            (
                [0x02, 0x84, 0xC7],
                [0xDC, 0x26, 0x26],
                [0xEF, 0x44, 0x44],
                [0xB9, 0x1C, 0x1C],
                [0xFE, 0xE2, 0xE2],
                [0x15, 0x80, 0x3D],
                [0xDC, 0xFC, 0xE7],
                [0xB4, 0x53, 0x09],
                [0xFE, 0xF3, 0xC7],
            )
        };
        let telemetry_cyan_soft_rgb = mix_rgb(base.surface_rgb, telemetry_cyan_rgb, if is_dark { 0.16 } else { 0.12 });
        let telemetry_cyan_border_rgb = mix_rgb(telemetry_cyan_soft_rgb, telemetry_cyan_rgb, 0.36);
        let live_danger_border_rgb = mix_rgb(live_danger_soft_rgb, live_danger_rgb, 0.38);
        let ok_success_border_rgb = mix_rgb(ok_success_soft_rgb, ok_success_rgb, 0.38);
        let warn_caution_border_rgb = mix_rgb(warn_caution_soft_rgb, warn_caution_rgb, 0.38);
        let warn_caution_badge_bg_rgb = mix_rgb(warn_caution_soft_rgb, warn_caution_rgb, 0.20);

        Self {
            is_dark,
            borders_enabled: cfg.borders_enabled,
            specular_rim: cfg.specular_rim,

            bg_void: rgb_u8(base.bg_void_rgb),
            bg_sidebar: rgb_u8(base.bg_sidebar_rgb),
            surface: rgb_u8(base.surface_rgb),
            surface_raised: rgb_u8(base.surface_raised_rgb),
            surface_hover: rgb_u8(base.surface_hover_rgb),
            capsule_bg: rgb_u8(base.capsule_rgb),

            border: rgb_u8(base.border_rgb),
            border_hover: rgb_u8(base.border_hover_rgb),
            divider: rgb_u8(base.divider_rgb),
            specular: rgb_u8(base.specular_rgb),

            text_primary,
            text_secondary,
            text_muted,

            accent,
            accent_hover: rgb_u8(accent_hover_rgb),
            accent_active: rgb_u8(accent_active_rgb),
            accent_soft: rgb_u8(accent_soft_rgb),
            accent_soft_hover: rgb_u8(accent_soft_hover_rgb),
            accent_border: rgb_u8(accent_border_rgb),
            accent_border_hover: rgb_u8(accent_border_hover_rgb),
            accent_ink,
            on_accent: on_accent_for_rgb(accent_rgb),
            on_danger: rgb(0xFFFFFF).into(),

            telemetry_cyan: rgb_u8(telemetry_cyan_rgb),
            telemetry_cyan_soft: rgb_u8(telemetry_cyan_soft_rgb),
            telemetry_cyan_border: rgb_u8(telemetry_cyan_border_rgb),
            live_danger: rgb_u8(live_danger_rgb),
            live_danger_hover: rgb_u8(live_danger_hover_rgb),
            live_danger_active: rgb_u8(live_danger_active_rgb),
            live_danger_soft: rgb_u8(live_danger_soft_rgb),
            live_danger_border: rgb_u8(live_danger_border_rgb),
            ok_success: rgb_u8(ok_success_rgb),
            ok_success_soft: rgb_u8(ok_success_soft_rgb),
            ok_success_border: rgb_u8(ok_success_border_rgb),
            warn_caution: rgb_u8(warn_caution_rgb),
            warn_caution_soft: rgb_u8(warn_caution_soft_rgb),
            warn_caution_border: rgb_u8(warn_caution_border_rgb),
            warn_caution_badge_bg: rgb_u8(warn_caution_badge_bg_rgb),

            radius_sm: px(radius_sm_val),
            radius_md: px(radius_md_val),
            radius_lg: px(radius_lg_val),
            radius_pill: px(9999.),
        }
    }
}

static ACTIVE_PALETTE: RwLock<Option<StreamoPalette>> = RwLock::new(None);

/// Returns the active Obsidian Studio Telemetry palette.
#[inline]
pub fn current() -> StreamoPalette {
    ACTIVE_PALETTE
        .read()
        .ok()
        .and_then(|g| *g)
        .unwrap_or_else(StreamoPalette::obsidian_studio)
}

/// Applies the default Obsidian Studio palette to GPUI.
#[allow(dead_code)]
pub fn apply(cx: &mut App) {
    apply_appearance(cx, &UiAppearanceConfig::default());
}

/// Applies persistent `UiAppearanceConfig` live across GPUI & `StreamoPalette`.
pub fn apply_appearance(cx: &mut App, appearance: &UiAppearanceConfig) {
    let p = StreamoPalette::from_appearance(appearance);
    if let Ok(mut guard) = ACTIVE_PALETTE.write() {
        *guard = Some(p);
    }
    let mode = if p.is_dark { ThemeMode::Dark } else { ThemeMode::Light };
    Theme::change(mode, None, cx);
    Theme::update(cx, |t| {
        t.background = p.bg_void;
        t.foreground = p.text_primary;
        t.border = p.border;
        t.input = p.surface_raised;
        t.muted = p.surface;
        t.muted_foreground = p.text_secondary;
        t.primary = p.accent;
        t.primary_hover = p.accent_hover;
        t.primary_active = p.accent_active;
        t.primary_foreground = p.on_accent;
        t.ring = p.accent;
        t.button_primary = p.accent;
        t.button_primary_hover = p.accent_hover;
        t.button_primary_active = p.accent_active;
        t.button_primary_foreground = p.on_accent;
        t.button_danger = p.live_danger;
        t.button_danger_hover = p.live_danger_hover;
        t.button_danger_active = p.live_danger_active;
        t.button_danger_foreground = rgb(0xFFFFFF).into();
        t.secondary = p.surface_raised;
        t.secondary_hover = p.surface_hover;
        t.secondary_active = p.border_hover;
        t.popover = p.surface;
        t.title_bar = p.bg_sidebar;
        t.title_bar_border = p.border;
        t.danger = p.live_danger;
        t.danger_hover = p.live_danger_hover;
        t.danger_active = p.live_danger_active;
        t.slider_bar = p.accent;
        t.radius = p.radius_md;
        t.radius_lg = p.radius_lg;
        t.font_size = px(13.);
    });
    cx.refresh_windows();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn all_six_presets_resolve_cleanly() {
        assert_eq!(PRESETS.len(), 6);
        for preset in PRESETS {
            let cfg = UiAppearanceConfig {
                mode: preset.mode,
                preset: preset.id.to_string(),
                accent_rgb: None,
                corner_radius: 12,
                borders_enabled: true,
                specular_rim: true,
            };
            let p = StreamoPalette::from_appearance(&cfg);
            assert_eq!(p.is_dark, preset.mode == ThemeModeConfig::Dark);
            assert_eq!(p.radius_lg, px(12.));
            assert_eq!(p.radius_md, px(8.));
        }
    }

    #[test]
    fn on_accent_auto_contrast_switches_on_luminance() {
        let dark_ink: Hsla = rgb(0x0C1218).into();
        let light_ink: Hsla = rgb(0xF8FAFC).into();
        // Glacial ice (#A5DCEB) is bright → dark ink
        assert_eq!(on_accent_for_rgb([0xA5, 0xDC, 0xEB]), dark_ink);
        // Emerald (#10B981) has 7.4:1 against dark ink vs 2.47:1 against white → dark ink
        assert_eq!(on_accent_for_rgb([0x10, 0xB9, 0x81]), dark_ink);
        // Indigo (#6366F1) is darker → light ink
        assert_eq!(on_accent_for_rgb([0x63, 0x66, 0xF1]), light_ink);
        // Every curated swatch picks the strictly higher-contrast ink and exceeds WCAG AA UI/bold (>= 4.2:1).
        for (name, swatch) in ACCENT_SWATCHES {
            let chosen = hsla_to_rgb_u8(on_accent_for_rgb(swatch));
            let other = if chosen == [0x0C, 0x12, 0x18] { [0xF8, 0xFA, 0xFC] } else { [0x0C, 0x12, 0x18] };
            let ratio = contrast_ratio(swatch, chosen);
            assert!(
                ratio >= contrast_ratio(swatch, other),
                "swatch {name} did not select higher-contrast ink"
            );
            assert!(ratio >= 4.2, "swatch {name} on_accent contrast too low: {ratio:.2}");
        }
    }

    #[test]
    fn accent_ink_meets_wcag_aa_in_both_modes() {
        for mode in [ThemeModeConfig::Dark, ThemeModeConfig::Light] {
            for (name, swatch) in ACCENT_SWATCHES {
                let cfg = UiAppearanceConfig {
                    mode,
                    preset: if mode == ThemeModeConfig::Dark { "obsidian-studio" } else { "alabaster-studio" }.into(),
                    accent_rgb: Some(swatch),
                    ..Default::default()
                };
                let p = StreamoPalette::from_appearance(&cfg);
                let ink = hsla_to_rgb_u8(p.accent_ink);
                let surf = hsla_to_rgb_u8(p.surface);
                let soft = hsla_to_rgb_u8(p.accent_soft);
                assert!(
                    contrast_ratio(ink, surf) >= 4.5,
                    "{mode:?} {name} accent_ink on surface contrast {:.2} < 4.5",
                    contrast_ratio(ink, surf)
                );
                assert!(
                    contrast_ratio(ink, soft) >= 4.5,
                    "{mode:?} {name} accent_ink on accent_soft contrast {:.2} < 4.5",
                    contrast_ratio(ink, soft)
                );
            }
        }
    }

    #[test]
    fn preset_text_contrast_and_decoupled_telemetry_cyan() {
        let dark_cyan: Hsla = rgb(0x38BDF8).into();
        let light_cyan: Hsla = rgb(0x0284C7).into();
        for preset in PRESETS {
            let cfg = UiAppearanceConfig {
                mode: preset.mode,
                preset: preset.id.to_string(),
                accent_rgb: None,
                ..Default::default()
            };
            let p = StreamoPalette::from_appearance(&cfg);
            let surf = hsla_to_rgb_u8(p.surface);
            for (label, col) in [
                ("text_primary", p.text_primary),
                ("text_secondary", p.text_secondary),
                ("text_muted", p.text_muted),
            ] {
                let ratio = contrast_ratio(hsla_to_rgb_u8(col), surf);
                assert!(ratio >= 4.5, "{} {label} contrast {ratio:.2} < 4.5", preset.id);
            }
            // telemetry_cyan is strictly decoupled from preset.highlight_rgb
            let expected_cyan = if p.is_dark { dark_cyan } else { light_cyan };
            assert_eq!(p.telemetry_cyan, expected_cyan, "{} telemetry_cyan leaked highlight", preset.id);
            // All semantic borders are 100% opaque Wayland-safe
            for border in [
                p.accent_border,
                p.accent_border_hover,
                p.telemetry_cyan_border,
                p.live_danger_border,
                p.ok_success_border,
                p.warn_caution_border,
            ] {
                assert_eq!(border.a, 1.0, "{} semantic border must be opaque", preset.id);
            }
        }
    }

    #[test]
    fn corner_radius_clamps_to_safe_bounds() {
        let sharp = StreamoPalette::from_appearance(&UiAppearanceConfig { corner_radius: 2, ..Default::default() });
        assert_eq!(sharp.radius_lg, px(8.));
        assert_eq!(sharp.radius_md, px(4.));
        let soft = StreamoPalette::from_appearance(&UiAppearanceConfig { corner_radius: 30, ..Default::default() });
        assert_eq!(soft.radius_lg, px(16.));
        assert_eq!(soft.radius_md, px(12.));
    }
}
