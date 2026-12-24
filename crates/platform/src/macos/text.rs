//! Texto de AppKit (cadenas con atributos y fuentes) y de Core Text.

pub use crate::cg::{Bitmap, decode_image};
pub use crate::raster::{FontDesign, FontSpec, FontWeight, Point, Rect, RichTextSpec, TextAlign};

/// Lista las familias tipográficas del sistema (respaldo básico en macOS).
pub fn list_system_fonts() -> Vec<String> {
    vec!["SF Pro".into(), "Helvetica Neue".into(), "Menlo".into(), "Georgia".into()]
}

use crate::cf::{as_cfdict, dict, nsdict};
use crate::consts::{
    NSFontDescriptorSystemDesignMonospaced, NSFontDescriptorSystemDesignRounded, NSFontDescriptorSystemDesignSerif,
    NSFontWeightBlack, NSFontWeightBold, NSFontWeightMedium, NSFontWeightRegular, NSFontWeightSemibold,
};
use objc2::AnyThread;
use objc2::rc::Retained;
use objc2_app_kit::{
    NSColor, NSFont, NSFontAttributeName, NSFontDescriptor, NSFontDescriptorSystemDesign,
    NSFontFeatureSelectorIdentifierKey, NSFontFeatureSettingsAttribute, NSFontFeatureTypeIdentifierKey,
    NSForegroundColorAttributeName,
};
use objc2_core_foundation::{CFAttributedString, CFRetained, CFString, CGPoint};
use objc2_core_graphics::{CGColor, CGContext, CGImage};
use objc2_core_text::{
    CTFont, CTFontDescriptor, CTFontUIFontType, CTLine, kCTFontAttributeName, kCTForegroundColorAttributeName,
};
use objc2_foundation::{NSArray, NSAttributedString, NSNumber, NSString};

/// Imagen decodificada en memoria lista para pintar en una tarjeta.
pub type RasterImage = CFRetained<CGImage>;

/// Convierte `FontDesign` a la constante de diseño de AppKit.
pub fn design_const(design: FontDesign) -> Option<&'static NSFontDescriptorSystemDesign> {
    match design {
        FontDesign::System => None,
        FontDesign::Mono => Some(NSFontDescriptorSystemDesignMonospaced()),
        FontDesign::Rounded => Some(NSFontDescriptorSystemDesignRounded()),
        FontDesign::Serif => Some(NSFontDescriptorSystemDesignSerif()),
    }
}

/// Crea una `NSFont` del sistema con tamaño, grosor y diseño dados.
pub fn system_font(size: f64, weight: FontWeight, design: FontDesign) -> Retained<NSFont> {
    let w = match weight {
        FontWeight::Regular => NSFontWeightRegular(),
        FontWeight::Medium => NSFontWeightMedium(),
        FontWeight::Semibold => NSFontWeightSemibold(),
        FontWeight::Bold => NSFontWeightBold(),
        FontWeight::Black => NSFontWeightBlack(),
    };
    let base = NSFont::systemFontOfSize_weight(size, w);
    let Some(design) = design_const(design) else { return base };
    let Some(descriptor) = base.fontDescriptor().fontDescriptorWithDesign(design) else { return base };
    NSFont::fontWithDescriptor_size(&descriptor, size).unwrap_or(base)
}

/// `text` con la fuente `font` y el color sRGB `rgb` (0xRRGGBB).
pub fn attributed(text: &str, font: &NSFont, rgb: u32) -> Retained<NSAttributedString> {
    let channel = |shift: u32| ((rgb >> shift) & 0xFF) as f64 / 255.0;
    objc2::rc::autoreleasepool(|_| {
        // SAFETY: claves constantes del framework con los tipos de valor que
        // documentan (NSFont y NSColor).
        unsafe {
            let color = NSColor::colorWithSRGBRed_green_blue_alpha(channel(16), channel(8), channel(0), 1.0);
            let attrs = nsdict(&[(NSFontAttributeName, font), (NSForegroundColorAttributeName, &color)]);
            NSAttributedString::initWithString_attributes(NSAttributedString::alloc(), &NSString::from_str(text), Some(&attrs))
        }
    })
}

/// El descriptor con cifras tabulares (kNumberSpacingType → kMonospacedNumbersSelector).
pub fn tabular_digits(descriptor: &NSFontDescriptor) -> Retained<NSFontDescriptor> {
    let (kind, selector) = (NSNumber::new_i64(6), NSNumber::new_i64(0));
    objc2::rc::autoreleasepool(|_| {
        // SAFETY: claves constantes del framework con los tipos de valor que
        // documentan (NSNumber y NSArray de diccionarios).
        unsafe {
            let feature = nsdict(&[(NSFontFeatureTypeIdentifierKey, &kind), (NSFontFeatureSelectorIdentifierKey, &selector)]);
            let features = NSArray::from_retained_slice(&[feature]);
            let attrs = nsdict(&[(NSFontFeatureSettingsAttribute, &features)]);
            descriptor.fontDescriptorByAddingAttributes(&attrs)
        }
    })
}

/// Fuente del sistema de Core Text. `NSFont` no sirve en segundo plano: al soltar
/// una, AppKit toca una tabla global y el proceso puede caer si otro hilo usa texto.
pub struct LineFont(CFRetained<CTFont>);

impl LineFont {
    pub fn with_design(size: f64, bold: bool, design: FontDesign) -> Option<Self> {
        Self::system(size, bold, design_const(design))
    }

    pub fn system(size: f64, bold: bool, design: Option<&NSFontDescriptorSystemDesign>) -> Option<Self> {
        let kind = if bold { CTFontUIFontType::EmphasizedSystem } else { CTFontUIFontType::System };
        // SAFETY: sin idioma ni matriz (opcionales); CTFontDescriptor y
        // NSFontDescriptor son toll-free bridged: el mismo objeto.
        unsafe {
            let font = CTFont::new_ui_font_for_language(kind, size, None)?;
            let Some(design) = design else { return Some(Self(font)) };
            let base = font.font_descriptor();
            let base = &*(&*base as *const CTFontDescriptor as *const NSFontDescriptor);
            let Some(designed) = base.fontDescriptorWithDesign(design) else { return Some(Self(font)) };
            let designed = &*(&*designed as *const NSFontDescriptor as *const CTFontDescriptor);
            Some(Self(CTFont::with_font_descriptor(designed, size, std::ptr::null())))
        }
    }
}

/// Una línea de texto de Core Text, lista para dibujar desde cualquier hilo.
pub struct Line {
    line: CFRetained<CTLine>,
    pub width: f64,
    pub height: f64,
    /// De la base de la caja a la línea base.
    descent: f64,
}

impl Line {
    /// `text` en el color sRGB `rgb` (0xRRGGBB).
    pub fn new(text: &str, font: &LineFont, rgb: u32) -> Option<Self> {
        let channel = |shift: u32| ((rgb >> shift) & 0xFF) as f64 / 255.0;
        let color = CGColor::new_srgb(channel(16), channel(8), channel(0), 1.0);
        let attributes = dict();
        // SAFETY: claves constantes con los tipos de valor que documentan (CTFont y
        // CGColor); los punteros de salida apuntan a variables locales.
        unsafe {
            attributes.set(kCTFontAttributeName, &font.0);
            attributes.set(kCTForegroundColorAttributeName, &color);
            let string = CFAttributedString::new(None, Some(&CFString::from_str(text)), Some(as_cfdict(&attributes)))?;
            let line = CTLine::with_attributed_string(&string);
            let (mut ascent, mut descent, mut leading) = (0.0, 0.0, 0.0);
            let width = line.typographic_bounds(&mut ascent, &mut descent, &mut leading);
            let descent = descent.ceil();
            Some(Self { line, width, height: ascent.ceil() + descent + leading.ceil(), descent })
        }
    }

    /// Dibuja la línea con su caja empezando en `origin` (abajo a la izquierda).
    pub fn draw(&self, ctx: &CGContext, origin: CGPoint) {
        CGContext::set_text_position(Some(ctx), origin.x, origin.y + self.descent);
        // SAFETY: línea y contexto válidos.
        unsafe { self.line.draw(ctx) };
    }
}
