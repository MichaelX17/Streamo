// SPDX-License-Identifier: GPL-3.0-only
//! Shared Obsidian Studio Telemetry GPUI component primitives.
//!
//! Provides tonal Bento cards with 1 px top specular rims, floating capsule
//! containers, pill action buttons, circular icon buttons, navigation rows with
//! 3 px left accent indicators, dual-coded telemetry pills, and section headers
//! aligned with `docs/DESIGN_BIBLE.md`.

use super::theme::{self, StreamoPalette};
use gpui_kit::component::{Icon, Sizable as _, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

/// Subtle 1 px top specular highlight inset on Bento cards.
pub fn specular_rim(p: &StreamoPalette) -> Vec<BoxShadow> {
    if !p.specular_rim {
        return Vec::new();
    }
    vec![BoxShadow {
        color: p.specular,
        offset: point(px(0.), px(1.)),
        blur_radius: px(0.),
        spread_radius: px(0.),
        inset: true,
    }]
}

/// Elevated Bento card container (`surface`, 1 px opaque hairline, 1 px top specular rim).
pub fn bento_card() -> Div {
    let p = theme::current();
    v_flex()
        .rounded(p.radius_lg)
        .bg(p.surface)
        .when(p.borders_enabled, |el| el.border_1().border_color(p.border))
        .shadow(specular_rim(&p))
}

/// Recessed sub-card / console / metadata tile (`surface_raised`).
pub fn inset_tile() -> Div {
    let p = theme::current();
    v_flex()
        .rounded(p.radius_md)
        .bg(p.surface_raised)
        .when(p.borders_enabled, |el| el.border_1().border_color(p.border))
}

/// Floating pill capsule container (used in TopBar and segmented control strips).
pub fn capsule() -> Div {
    let p = theme::current();
    h_flex()
        .items_center()
        .rounded_full()
        .bg(p.capsule_bg)
        .when(p.borders_enabled, |el| el.border_1().border_color(p.border))
        .px(px(4.))
        .py(px(2.))
        .gap(px(2.))
}

/// Micro 1 px vertical hairline divider for toolbar capsules and status strips.
pub fn v_divider(height: f32) -> Div {
    let p = theme::current();
    div().w(px(1.)).h(px(height)).mx(px(2.)).bg(p.divider).flex_none()
}

/// Micro uppercase tracked section caption (`10.5 px`, SemiBold, muted).
pub fn section_caption(title: impl Into<String>) -> Div {
    let p = theme::current();
    div()
        .text_size(px(10.5))
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(p.text_muted)
        .child(title.into().to_uppercase())
}

/// Bento card header strip with micro uppercase title on the left and optional trailing slot.
pub fn card_header(title: impl Into<String>, trailing: impl IntoElement) -> Div {
    let p = theme::current();
    h_flex()
        .flex_none()
        .w_full()
        .h(px(34.))
        .justify_between()
        .items_center()
        .pl_3()
        .pr_1p5()
        .border_b_1()
        .border_color(p.divider)
        .child(section_caption(title))
        .child(trailing)
}

/// Dual-coded semantic telemetry pill (colored status dot + crisp label + opaque tinted border).
pub fn telemetry_pill(label: impl Into<SharedString>, fg: Hsla, bg: Hsla) -> Div {
    let border = theme::blend_over(bg, fg, 0.32);
    h_flex()
        .max_w_full()
        .min_w_0()
        .items_center()
        .gap_1p5()
        .px_2p5()
        .h(px(22.))
        .rounded_full()
        .bg(bg)
        .border_1()
        .border_color(border)
        .text_size(px(11.))
        .font_weight(FontWeight::SEMIBOLD)
        .font_features(super::tabular_figures())
        .text_color(fg)
        .child(div().size(px(6.)).rounded_full().bg(fg).flex_none())
        .child(div().min_w_0().truncate().child(label.into()))
}

/// Compact industrial tag badge (e.g. `[1920×1080]`, `[Vertical]`, `[GFX Ready]`).
pub fn micro_tag(label: impl Into<SharedString>, fg: Hsla, bg: Hsla) -> Div {
    let p = theme::current();
    let border = theme::blend_over(bg, fg, 0.26);
    h_flex()
        .flex_none()
        .items_center()
        .px_1p5()
        .h(px(18.))
        .rounded(p.radius_sm)
        .bg(bg)
        .border_1()
        .border_color(border)
        .text_size(px(10.))
        .font_weight(FontWeight::SEMIBOLD)
        .font_features(super::tabular_figures())
        .text_color(fg)
        .child(label.into())
}

/// Compact keyboard shortcut keycap (`⌘1`, `⌘K`, etc.).
pub fn keycap(label: impl Into<SharedString>) -> Div {
    let p = theme::current();
    h_flex()
        .flex_none()
        .items_center()
        .justify_center()
        .px_1p5()
        .h(px(18.))
        .rounded(p.radius_sm)
        .bg(p.bg_void)
        .border_1()
        .border_color(p.border)
        .text_size(px(10.))
        .font_weight(FontWeight::SEMIBOLD)
        .font_features(super::tabular_figures())
        .text_color(p.text_muted)
        .child(label.into())
}

/// Semantic visual tone for Obsidian Studio pill & icon buttons.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum PillTone {
    Primary,
    Secondary,
    Ghost,
    Danger,
    SubtleAccent,
}

/// Modern Obsidian Studio pill button with optional icon, real weight typography,
/// and tonal hover response. Returns a `Stateful<Div>` ready for `.on_click(...)`.
pub fn pill_action(
    id: impl Into<ElementId>,
    icon: Option<Icon>,
    label: impl Into<SharedString>,
    tone: PillTone,
    height: f32,
) -> Stateful<Div> {
    let p = theme::current();
    let (bg, bg_hover, fg, fg_hover, border, border_hover, weight) = match tone {
        PillTone::Primary => (
            p.accent,
            p.accent_hover,
            p.on_accent,
            p.on_accent,
            transparent_black(),
            transparent_black(),
            FontWeight::SEMIBOLD,
        ),
        PillTone::Secondary => (
            p.surface_raised,
            p.surface_hover,
            p.text_primary,
            p.text_primary,
            p.border,
            p.border_hover,
            FontWeight::MEDIUM,
        ),
        PillTone::Ghost => (
            transparent_black(),
            p.surface_hover,
            p.text_secondary,
            p.text_primary,
            transparent_black(),
            transparent_black(),
            FontWeight::MEDIUM,
        ),
        PillTone::Danger => (
            p.live_danger,
            p.live_danger_hover,
            p.on_danger,
            p.on_danger,
            transparent_black(),
            transparent_black(),
            FontWeight::SEMIBOLD,
        ),
        PillTone::SubtleAccent => (
            p.accent_soft,
            p.accent_soft_hover,
            p.accent_ink,
            p.text_primary,
            p.accent_border,
            p.accent_border_hover,
            FontWeight::SEMIBOLD,
        ),
    };

    let has_border = border.a > 0.0 && p.borders_enabled;
    h_flex()
        .id(id)
        .h(px(height))
        .px_3()
        .gap_1p5()
        .items_center()
        .justify_center()
        .rounded_full()
        .bg(bg)
        .when(has_border, |el| el.border_1().border_color(border))
        .text_size(px(12.5))
        .font_weight(weight)
        .text_color(fg)
        .cursor_pointer()
        .hover(move |s| {
            let s = s.bg(bg_hover).text_color(fg_hover);
            if has_border { s.border_color(border_hover) } else { s }
        })
        .when_some(icon, |el, ic| el.child(ic.small()))
        .child(div().min_w_0().text_ellipsis().whitespace_nowrap().child(label.into()))
}

/// Circular or pill icon-only action button for toolbars and card headers.
#[allow(dead_code)]
pub fn icon_pill(
    id: impl Into<ElementId>,
    icon: Icon,
    tone: PillTone,
    size_px: f32,
) -> Stateful<Div> {
    let p = theme::current();
    let (bg, bg_hover, fg, fg_hover, border, border_hover) = match tone {
        PillTone::Primary => (p.accent, p.accent_hover, p.on_accent, p.on_accent, transparent_black(), transparent_black()),
        PillTone::Secondary => (p.surface_raised, p.surface_hover, p.text_secondary, p.text_primary, p.border, p.border_hover),
        PillTone::Ghost => (transparent_black(), p.surface_hover, p.text_secondary, p.text_primary, transparent_black(), transparent_black()),
        PillTone::Danger => (p.live_danger_soft, p.live_danger, p.live_danger, p.on_danger, p.live_danger_border, p.live_danger),
        PillTone::SubtleAccent => (p.accent_soft, p.accent_soft_hover, p.accent_ink, p.text_primary, p.accent_border, p.accent_border_hover),
    };
    let has_border = border.a > 0.0 && p.borders_enabled;
    h_flex()
        .id(id)
        .size(px(size_px))
        .flex_none()
        .items_center()
        .justify_center()
        .rounded_full()
        .bg(bg)
        .when(has_border, |el| el.border_1().border_color(border))
        .text_color(fg)
        .cursor_pointer()
        .hover(move |s| {
            let s = s.bg(bg_hover).text_color(fg_hover);
            if has_border { s.border_color(border_hover) } else { s }
        })
        .child(icon.small())
}

/// Navigation / selection row with the signature 3 px × 16 px left vertical accent pill.
pub fn nav_row(
    id: impl Into<ElementId>,
    icon: Icon,
    label: impl Into<SharedString>,
    active: bool,
    trailing: Option<AnyElement>,
) -> Stateful<Div> {
    let p = theme::current();
    h_flex()
        .id(id)
        .relative()
        .h(px(34.))
        .pl_3()
        .pr_2p5()
        .gap_2p5()
        .items_center()
        .rounded(p.radius_md)
        .text_sm()
        .cursor_pointer()
        .when(active, |el| {
            el.bg(p.accent_soft)
                .text_color(p.text_primary)
                .font_weight(FontWeight::SEMIBOLD)
                .child(
                    div()
                        .absolute()
                        .left(px(3.))
                        .top(px(9.))
                        .w(px(3.))
                        .h(px(16.))
                        .rounded_full()
                        .bg(p.accent),
                )
        })
        .when(!active, |el| {
            el.text_color(p.text_secondary)
                .font_weight(FontWeight::MEDIUM)
                .hover(move |s| s.bg(p.surface_hover).text_color(p.text_primary))
        })
        .child(icon.size(px(15.)).text_color(if active { p.accent_ink } else { p.text_secondary }))
        .child(div().flex_1().min_w_0().truncate().child(label.into()))
        .when_some(trailing, |el, right| el.child(right))
}

/// Grouped settings card with 1 px top specular rim and subtle `divider` hairlines between rows.
pub fn settings_card(rows: impl IntoIterator<Item = AnyElement>) -> Div {
    let p = theme::current();
    bento_card().children(rows.into_iter().enumerate().map(|(i, row)| {
        div()
            .when(i > 0, |el| el.border_t_1().border_color(p.divider))
            .child(row)
    }))
}
