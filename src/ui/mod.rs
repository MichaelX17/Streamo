//! Interfaz GPUI: arranque de la app, tema, recursos y utilidades compartidas.

mod about;
mod audio_filters;
pub(crate) mod breakpoints;
mod clipboard;
pub(crate) mod command_palette;
pub(crate) mod components;
mod dialogs;
mod gpu;
mod history;
mod main_view;
mod measured;
mod meters;
mod obs_properties;
mod plugins;
mod settings;
pub(crate) mod theme;
mod chat;
mod live_panel;
mod twitch;
mod update;
mod video_filters;
mod youtube;
#[cfg(test)]
mod mouse_tests;
#[cfg(test)]
mod ui_tests;

use crate::config::{Config, Platform};
use crate::i18n::tr;
use gpui_kit::component::{Icon, Sizable as _, TitleBar};
use gpui_kit::*;
use std::borrow::Cow;

actions!(
    streamo,
    [
        Quit, ShowAbout, OpenSettings, ToggleStream, ToggleRecord, DeleteSelected, NudgeLeft, NudgeRight, NudgeUp, NudgeDown,
        Scene1, Scene2, Scene3, Scene4, Scene5, Scene6, Scene7, Scene8, Scene9, Undo, Redo, CopyItem, PasteItem,
        ToggleChatPanel, ChatZoomIn, ChatZoomOut, CheckForUpdates, OpenCommandPalette,
        FitToScreen, StretchToScreen, CenterToScreen, ResetTransform
    ]
);

/// Iconos propios (SVG estilo Lucide) que complementan el set incluido en gpui-kit.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AppIcon {
    Monitor,
    Window,
    Camera,
    Image,
    Type,
    Lock,
    Unlock,
    Volume,
    VolumeOff,
    MicOff,
    Radio,
    Record,
    Pencil,
    Layers,
    Timer,
    Play,
    Pause,
    RotateCcw,
    Film,
    MessageSquare,
    MessagesSquare,
    Send,
    LogIn,
    Wrench,
    BadgeCheck,
    MonitorUp,
    Blend,
    Smartphone,
    Megaphone,
    Gift,
    Users,
    Flame,
    Sparkles,
    Star,
}

impl AppIcon {
    fn path(self) -> &'static str {
        match self {
            AppIcon::Monitor => "streamo/monitor.svg",
            AppIcon::Window => "streamo/window.svg",
            AppIcon::Camera => "streamo/camera.svg",
            AppIcon::Image => "streamo/image.svg",
            AppIcon::Type => "streamo/type.svg",
            AppIcon::Lock => "streamo/lock.svg",
            AppIcon::Unlock => "streamo/unlock.svg",
            AppIcon::Volume => "streamo/volume.svg",
            AppIcon::VolumeOff => "streamo/volume-off.svg",
            AppIcon::MicOff => "streamo/mic-off.svg",
            AppIcon::Radio => "streamo/radio.svg",
            AppIcon::Record => "streamo/record.svg",
            AppIcon::Pencil => "streamo/pencil.svg",
            AppIcon::Layers => "streamo/layers.svg",
            AppIcon::Timer => "streamo/timer.svg",
            AppIcon::Play => "streamo/play.svg",
            AppIcon::Pause => "streamo/pause.svg",
            AppIcon::RotateCcw => "streamo/rotate-ccw.svg",
            AppIcon::Film => "streamo/film.svg",
            AppIcon::MessageSquare => "streamo/message-square.svg",
            AppIcon::MessagesSquare => "streamo/messages-square.svg",
            AppIcon::Send => "streamo/send.svg",
            AppIcon::LogIn => "streamo/log-in.svg",
            AppIcon::Wrench => "streamo/wrench.svg",
            AppIcon::BadgeCheck => "streamo/badge-check.svg",
            AppIcon::MonitorUp => "streamo/monitor-up.svg",
            AppIcon::Blend => "streamo/blend.svg",
            AppIcon::Smartphone => "streamo/smartphone.svg",
            AppIcon::Megaphone => "streamo/megaphone.svg",
            AppIcon::Gift => "streamo/gift.svg",
            AppIcon::Users => "streamo/users.svg",
            AppIcon::Flame => "streamo/flame.svg",
            AppIcon::Sparkles => "streamo/sparkles.svg",
            AppIcon::Star => "streamo/star.svg",
        }
    }

    pub fn icon(self) -> Icon {
        Icon::default().path(self.path())
    }
}

macro_rules! embedded_icons {
    ($($name:literal),* $(,)?) => {
        &[$((concat!("streamo/", $name, ".svg"),
            include_bytes!(concat!("../../resources/icons/", $name, ".svg")) as &[u8])),*]
    };
}

const ICONS: &[(&str, &[u8])] = embedded_icons![
    "monitor", "window", "camera", "image", "type", "lock", "unlock", "volume", "volume-off", "mic-off",
    "radio", "record", "pencil", "layers", "timer", "play", "pause", "rotate-ccw",
    "film", "message-square", "messages-square", "send", "log-in", "wrench", "badge-check", "monitor-up", "blend", "smartphone",
    "megaphone", "gift", "users", "flame", "sparkles", "star", "twitch",
];

/// Logos oficiales a color (Simple Icons, CC0). Se pintan con `img()`, que
/// respeta los colores del SVG; `svg()` sólo admite un color.
const PLATFORM_LOGOS: &[(&str, &[u8])] = &[
    ("streamo/platforms/youtube.svg", include_bytes!("../../resources/platforms/youtube.svg")),
    ("streamo/platforms/twitch.svg", include_bytes!("../../resources/platforms/twitch.svg")),
    ("streamo/platforms/kick.svg", include_bytes!("../../resources/platforms/kick.svg")),
    ("streamo/platforms/instagram.svg", include_bytes!("../../resources/platforms/instagram.svg")),
    ("streamo/platforms/tiktok.svg", include_bytes!("../../resources/platforms/tiktok.svg")),
    ("streamo/platforms/x.svg", include_bytes!("../../resources/platforms/x.svg")),
    ("streamo/platforms/facebook.svg", include_bytes!("../../resources/platforms/facebook.svg")),
];

/// Morado de Twitch.
pub const TWITCH_PURPLE: u32 = 0x9146FF;

/// Logo de Twitch de un solo color (el del texto), como los demás iconos: el
/// contorno con los ojos (el logo a color, como máscara, sale macizo).
pub fn twitch_glyph() -> Icon {
    Icon::default().path("streamo/twitch.svg")
}

/// Logo de la plataforma a 18 px. RTMP personalizado usa un icono genérico.
pub fn platform_logo(platform: Platform, muted: Hsla) -> AnyElement {
    platform_logo_sized(platform, 18., muted)
}

pub fn platform_logo_sized(platform: Platform, size: f32, muted: Hsla) -> AnyElement {
    let path = match platform {
        Platform::YouTube => "streamo/platforms/youtube.svg",
        Platform::Twitch => "streamo/platforms/twitch.svg",
        Platform::Kick => "streamo/platforms/kick.svg",
        Platform::Instagram => "streamo/platforms/instagram.svg",
        Platform::TikTok => "streamo/platforms/tiktok.svg",
        Platform::X => "streamo/platforms/x.svg",
        Platform::Facebook => "streamo/platforms/facebook.svg",
        Platform::Custom => {
            return div()
                .flex()
                .flex_none()
                .size(px(size))
                .items_center()
                .justify_center()
                .child(AppIcon::Radio.icon().small().text_color(muted))
                .into_any_element();
        }
    };
    img(path).flex_none().size(px(size)).into_any_element()
}

const APP_LOGO: &[(&str, &[u8])] = &[
    ("streamo/logo.png", include_bytes!("../../resources/logo.png")),
];

/// Recursos de gpui-kit más los iconos propios incrustados en el binario.
struct AppAssets;

impl AssetSource for AppAssets {
    fn load(&self, path: &str) -> Result<Option<Cow<'static, [u8]>>> {
        if let Some((_, bytes)) = ICONS.iter().chain(PLATFORM_LOGOS).chain(APP_LOGO).find(|(name, _)| *name == path) {
            return Ok(Some(Cow::Borrowed(*bytes)));
        }
        gpui_kit::assets::Assets.load(path)
    }

    fn list(&self, path: &str) -> Result<Vec<SharedString>> {
        gpui_kit::assets::Assets.list(path)
    }
}

/// Colores propios que no forman parte del tema de componentes.
pub mod palette {
    use super::theme;
    use gpui_kit::Hsla;

    pub fn live() -> Hsla {
        theme::current().live_danger
    }
    pub fn ok() -> Hsla {
        theme::current().ok_success
    }
    pub fn warn() -> Hsla {
        theme::current().warn_caution
    }
    pub fn panel() -> Hsla {
        theme::current().surface
    }
    #[allow(dead_code)]
    pub fn panel_header() -> Hsla {
        theme::current().surface_raised
    }
    pub fn row_hover() -> Hsla {
        theme::current().surface_hover
    }
    pub fn row_selected() -> Hsla {
        theme::current().accent_soft
    }
    pub fn stage() -> Hsla {
        theme::current().bg_void
    }
    pub fn accent() -> Hsla {
        theme::current().accent
    }
}

/// OS-aware primary shortcut label (`⌘K` on macOS, `Ctrl+K` on Linux/Windows).
pub fn shortcut_label(key: &str) -> String {
    if cfg!(target_os = "macos") {
        format!("⌘{key}")
    } else {
        format!("Ctrl+{key}")
    }
}

/// OS-aware shifted primary shortcut label (`⇧⌘R` on macOS, `Ctrl+Shift+R` on Linux/Windows).
pub fn shift_shortcut_label(key: &str) -> String {
    if cfg!(target_os = "macos") {
        format!("⇧⌘{key}")
    } else {
        format!("Ctrl+Shift+{key}")
    }
}

fn bind_keys(cx: &mut App) {
    cx.bind_keys([
        KeyBinding::new("cmd-q", Quit, None),
        KeyBinding::new("cmd-,", OpenSettings, None),
        KeyBinding::new("cmd-shift-s", ToggleStream, None),
        KeyBinding::new("cmd-shift-r", ToggleRecord, None),
        KeyBinding::new("cmd-1", Scene1, None),
        KeyBinding::new("cmd-2", Scene2, None),
        KeyBinding::new("cmd-3", Scene3, None),
        KeyBinding::new("cmd-4", Scene4, None),
        KeyBinding::new("cmd-5", Scene5, None),
        KeyBinding::new("cmd-6", Scene6, None),
        KeyBinding::new("cmd-7", Scene7, None),
        KeyBinding::new("cmd-8", Scene8, None),
        KeyBinding::new("cmd-9", Scene9, None),
        // En teclados donde «+» va con mayúsculas, ⌘= también agranda.
        KeyBinding::new("cmd-+", ChatZoomIn, None),
        KeyBinding::new("cmd-=", ChatZoomIn, None),
        KeyBinding::new("cmd--", ChatZoomOut, None),
        KeyBinding::new("backspace", DeleteSelected, Some("Streamo")),
        KeyBinding::new("delete", DeleteSelected, Some("Streamo")),
        KeyBinding::new("left", NudgeLeft, Some("Streamo")),
        KeyBinding::new("right", NudgeRight, Some("Streamo")),
        KeyBinding::new("up", NudgeUp, Some("Streamo")),
        KeyBinding::new("down", NudgeDown, Some("Streamo")),
        // En el contexto de la ventana principal: dentro de un campo de texto
        // ganan los atajos propios del campo (deshacer texto, copiar texto).
        KeyBinding::new("cmd-z", Undo, Some("Streamo")),
        KeyBinding::new("cmd-shift-z", Redo, Some("Streamo")),
        KeyBinding::new("cmd-y", Redo, Some("Streamo")),
        KeyBinding::new("cmd-c", CopyItem, Some("Streamo")),
        KeyBinding::new("cmd-v", PasteItem, Some("Streamo")),
        // Transformaciones rápidas de la fuente seleccionada (Ctrl en Linux/Windows, ⌘ en macOS).
        KeyBinding::new("ctrl-f", FitToScreen, Some("Streamo")),
        KeyBinding::new("cmd-f", FitToScreen, Some("Streamo")),
        KeyBinding::new("ctrl-s", StretchToScreen, Some("Streamo")),
        KeyBinding::new("cmd-s", StretchToScreen, Some("Streamo")),
        KeyBinding::new("ctrl-d", CenterToScreen, Some("Streamo")),
        KeyBinding::new("cmd-d", CenterToScreen, Some("Streamo")),
        KeyBinding::new("ctrl-r", ResetTransform, Some("Streamo")),
        KeyBinding::new("cmd-r", ResetTransform, Some("Streamo")),
        KeyBinding::new("cmd-k", OpenCommandPalette, Some("Streamo")),
        KeyBinding::new("ctrl-k", OpenCommandPalette, Some("Streamo")),
    ]);
    #[cfg(not(target_os = "macos"))]
    cx.bind_keys([
        KeyBinding::new("ctrl-q", Quit, None),
        KeyBinding::new("ctrl-,", OpenSettings, None),
        KeyBinding::new("ctrl-shift-s", ToggleStream, None),
        KeyBinding::new("ctrl-shift-r", ToggleRecord, None),
        KeyBinding::new("ctrl-1", Scene1, None),
        KeyBinding::new("ctrl-2", Scene2, None),
        KeyBinding::new("ctrl-3", Scene3, None),
        KeyBinding::new("ctrl-4", Scene4, None),
        KeyBinding::new("ctrl-5", Scene5, None),
        KeyBinding::new("ctrl-6", Scene6, None),
        KeyBinding::new("ctrl-7", Scene7, None),
        KeyBinding::new("ctrl-8", Scene8, None),
        KeyBinding::new("ctrl-9", Scene9, None),
        KeyBinding::new("ctrl-+", ChatZoomIn, None),
        KeyBinding::new("ctrl-=", ChatZoomIn, None),
        KeyBinding::new("ctrl--", ChatZoomOut, None),
        KeyBinding::new("ctrl-z", Undo, Some("Streamo")),
        KeyBinding::new("ctrl-shift-z", Redo, Some("Streamo")),
        KeyBinding::new("ctrl-y", Redo, Some("Streamo")),
        KeyBinding::new("ctrl-c", CopyItem, Some("Streamo")),
        KeyBinding::new("ctrl-v", PasteItem, Some("Streamo")),
    ]);
}

/// Menús de la app, en el idioma actual (se rehacen al cambiarlo).
pub fn set_menus(cx: &mut App) {
    cx.set_menus([
        Menu::new("Streamo").items([
            MenuItem::action(tr("Acerca de Streamo", "About Streamo"), ShowAbout),
            MenuItem::action(tr("Buscar actualizaciones…", "Check for Updates…"), CheckForUpdates),
            MenuItem::separator(),
            MenuItem::action(tr("Ajustes…", "Settings…"), OpenSettings),
            MenuItem::separator(),
            MenuItem::action(tr("Salir de Streamo", "Quit Streamo"), Quit),
        ]),
        Menu::new(tr("Edición", "Edit")).items([
            MenuItem::action(tr("Deshacer", "Undo"), Undo),
            MenuItem::action(tr("Rehacer", "Redo"), Redo),
            MenuItem::separator(),
            MenuItem::action(tr("Copiar escena o fuente", "Copy Scene or Source"), CopyItem),
            MenuItem::action(tr("Pegar", "Paste"), PasteItem),
        ]),
        Menu::new(tr("Emisión", "Stream")).items([
            MenuItem::action(tr("Iniciar / detener transmisión", "Start / Stop Streaming"), ToggleStream),
            MenuItem::action(tr("Iniciar / detener grabación", "Start / Stop Recording"), ToggleRecord),
            MenuItem::separator(),
            MenuItem::action(tr("Mostrar / ocultar panel de chat", "Show / Hide Chat Panel"), ToggleChatPanel),
        ]),
    ]);
}

pub fn run() {
    gpui_kit::application().with_assets(AppAssets).with_quit_mode(QuitMode::LastWindowClosed).run(
        |cx: &mut App| {
            gpui_kit::init(cx);
            bind_keys(cx);
            // El idioma del sistema antes de cargar: una configuración nueva crea
            // su escena por defecto con el nombre en ese idioma.
            crate::i18n::apply(crate::i18n::Language::System);
            let config = Config::load();
            crate::i18n::apply(config.ui.language);
            theme::apply_appearance(cx, &config.ui.appearance);
            set_menus(cx);
            let bounds = Bounds::centered(None, size(px(1320.), px(860.)), cx);
            let opened = gpui_kit::open_window(
                WindowOptions {
                    window_bounds: Some(WindowBounds::Windowed(bounds)),
                    window_min_size: Some(size(px(1040.), px(640.))),
                    titlebar: Some(TitlebarOptions {
                        // gpui-component coloca los semáforos para una barra de 34 px (y = 9);
                        // la nuestra es más alta, así que los bajamos para centrarlos.
                        traffic_light_position: Some(point(px(9.), px(9. + (main_view::TOP_HEIGHT - 34.) / 2.))),
                        ..TitleBar::title_bar_options()
                    }),
                    ..TitleBar::window_options()
                },
                cx,
                |window, cx| cx.new(|cx| main_view::Shell::new(config, window, cx)),
            );
            if let Err(error) = opened {
                eprintln!("{}", trf!("No se pudo abrir la ventana: {error:#}", "Could not open the window: {error:#}"));
                cx.quit();
                return;
            }
            cx.activate(true);
        },
    );
}

/// Cifras de ancho fijo (OpenType `tnum`): un contador que cambia no mueve lo
/// que tiene al lado.
pub fn tabular_figures() -> FontFeatures {
    FontFeatures(std::sync::Arc::new(vec![("tnum".into(), 1)]))
}

/// Texto que ocupa al menos el ancho de `template` (más si no cabe), para que
/// la barra de estado no baile cuando cambian las cifras. Con
/// [`tabular_figures`], basta con que la plantilla tenga tantos dígitos como el
/// valor más largo esperado.
pub fn steady(text: impl Into<SharedString>, template: &'static str) -> Div {
    div()
        .flex()
        .flex_col()
        .whitespace_nowrap()
        // Sin alto ni pintura: sólo aporta su ancho.
        .child(div().h_0().overflow_hidden().child(template))
        .child(text.into())
}

/// "01:02:03"
pub fn format_clock(secs: u64) -> String {
    format!("{:02}:{:02}:{:02}", secs / 3600, (secs / 60) % 60, secs % 60)
}

pub fn format_bytes(bytes: u64) -> String {
    const MB: f64 = 1024.0 * 1024.0;
    let b = bytes as f64;
    if b >= 1024.0 * MB { format!("{:.2} GB", b / (1024.0 * MB)) } else { format!("{:.1} MB", b / MB) }
}

/// Acepta "#RRGGBB", "RRGGBB" o "#RGB".
pub fn parse_hex_color(text: &str) -> Option<u32> {
    let hex = text.trim().trim_start_matches('#');
    match hex.len() {
        6 => u32::from_str_radix(hex, 16).ok(),
        3 => {
            let v = u32::from_str_radix(hex, 16).ok()?;
            let (r, g, b) = ((v >> 8) & 0xF, (v >> 4) & 0xF, v & 0xF);
            Some((r * 17) << 16 | (g * 17) << 8 | (b * 17))
        }
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[core::prelude::v1::test]
    fn formats() {
        assert_eq!(format_clock(3723), "01:02:03");
        assert_eq!(format_bytes(5 * 1024 * 1024), "5.0 MB");
        assert_eq!(format_bytes(3 * 1024 * 1024 * 1024), "3.00 GB");
    }

    #[core::prelude::v1::test]
    fn hex_colors() {
        assert_eq!(parse_hex_color("#FF8800"), Some(0xFF8800));
        assert_eq!(parse_hex_color("abc"), Some(0xAABBCC));
        assert_eq!(parse_hex_color(" #0f0 "), Some(0x00FF00));
        assert_eq!(parse_hex_color("#12345"), None);
        assert_eq!(parse_hex_color("zzzzzz"), None);
    }
}
