//! Tipos geométricos y de tipografía independientes del sistema operativo
//! para la rasterización 2D de textos, tarjetas, chat y alertas.

/// Estilo de familia tipográfica del sistema.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum FontDesign {
    #[default]
    System,
    Mono,
    Rounded,
    Serif,
}

/// Grosor tipográfico normalizado.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum FontWeight {
    #[default]
    Regular,
    Medium,
    Semibold,
    Bold,
    Black,
}

impl FontWeight {
    pub const fn css_weight(self) -> u16 {
        match self {
            Self::Regular => 400,
            Self::Medium => 500,
            Self::Semibold => 600,
            Self::Bold => 700,
            Self::Black => 900,
        }
    }
}

/// Especificación completa de una fuente para medir o rasterizar texto.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct FontSpec {
    pub size: f64,
    pub weight: FontWeight,
    pub design: FontDesign,
    /// Cifras tabulares de ancho uniforme (cuentas atrás).
    pub tabular_digits: bool,
}

impl FontSpec {
    pub const fn new(size: f64, weight: FontWeight, design: FontDesign) -> Self {
        Self { size, weight, design, tabular_digits: false }
    }

    pub const fn with_tabular_digits(mut self) -> Self {
        self.tabular_digits = true;
        self
    }
}

/// Punto 2D en píxeles (origen abajo-izquierda dentro de una tarjeta).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Point {
    pub x: f64,
    pub y: f64,
}

impl Point {
    pub const fn new(x: f64, y: f64) -> Self {
        Self { x, y }
    }
}

/// Rectángulo 2D en píxeles (origen abajo-izquierda dentro de una tarjeta).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Rect {
    pub x: f64,
    pub y: f64,
    pub w: f64,
    pub h: f64,
}

impl Rect {
    pub const fn new(x: f64, y: f64, w: f64, h: f64) -> Self {
        Self { x, y, w, h }
    }
}

/// Alineación horizontal de un bloque de texto enriquecido (Text FreeType 2).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum TextAlign {
    #[default]
    Left,
    Center,
    Right,
}

/// Especificación completa de un texto enriquecido (fuente, estilo, alineación, ajuste de línea, contorno y sombra).
#[derive(Clone, Debug, PartialEq)]
pub struct RichTextSpec {
    pub text: String,
    pub font_family: Option<String>,
    pub size: f32,
    pub rgb: u32,
    pub bold: bool,
    pub italic: bool,
    pub align: TextAlign,
    pub word_wrap: bool,
    pub wrap_width: u32,
    pub outline: bool,
    pub outline_size: f32,
    pub outline_rgb: u32,
    pub drop_shadow: bool,
    pub shadow_offset_x: f32,
    pub shadow_offset_y: f32,
    pub shadow_rgb: u32,
}
