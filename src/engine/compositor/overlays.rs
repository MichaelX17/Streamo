//! Compositor de escena y rasterizador 2D multiplataforma (Linux y Windows).
//!
//! Usa `platform::text` (`cosmic-text` + `tiny-skia`) para rasterizar texto,
//! cuentas atrás, tarjetas de chat destacado, columnas de chat (`chat_feed.rs`),
//! alertas de Twitch (`twitch_alerts.rs`) e imágenes de disco hacia `FrameBuffer`
//! BGRA8 premultiplicados, que luego compone `WgpuBackend`.

#[path = "chat_feed.rs"]
mod chat_feed;
#[path = "twitch_alerts.rs"]
mod twitch_alerts;

use super::*;
use crate::config::{
    ChatHighlight, ChatMessage, ChatOverlayStyle, Countdown, CountdownFont, CountdownStyle, CountdownWeight, Mask,
    Scene, Source, SourceKind, TwitchAlert, contain,
};
use crate::engine::sys::{ColorMatrix, FrameBufferPool, PixelFormat};
use platform::text::{
    Bitmap, CardSpec, FillSpec, FontDesign, FontSpec, FontWeight, ImageDraw, Point, RasterImage, Rect, TextDraw,
    TextLayout, decode_image, image_file_size, load_image_file, rasterize_card,
};
use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, TryRecvError, sync_channel};
use std::time::{Duration, Instant};

#[allow(unused_imports)]
pub use twitch_alerts::TwitchLayers;

type BgraPool = FrameBufferPool;

fn ensure_bgra_pool(pool: &mut Option<BgraPool>, width: u32, height: u32) {
    if pool.as_ref().is_none_or(|p| p.width() != width || p.height() != height) {
        *pool = FrameBufferPool::new(width, height, PixelFormat::Bgra8, ColorMatrix::Bt709Video);
    }
}

fn font_design(font: CountdownFont) -> FontDesign {
    match font {
        CountdownFont::System => FontDesign::System,
        CountdownFont::Mono => FontDesign::Mono,
        CountdownFont::Rounded => FontDesign::Rounded,
        CountdownFont::Serif => FontDesign::Serif,
    }
}

fn appkit_text<T>(work: impl FnOnce() -> T) -> T {
    work()
}

struct TextBlock {
    layout: TextLayout,
}

fn block_size(block: &TextBlock) -> (f64, f64) {
    (block.layout.width().ceil(), block.layout.height().ceil())
}

#[derive(Clone, Copy)]
struct LineFont {
    size: f64,
    weight: FontWeight,
    design: FontDesign,
}

fn line_font(size: f64, bold: bool, design: FontDesign) -> Option<LineFont> {
    Some(LineFont { size, weight: if bold { FontWeight::Bold } else { FontWeight::Regular }, design })
}

fn line_block(text: &str, font: &LineFont, rgb: u32) -> Option<TextBlock> {
    let spec = FontSpec::new(font.size, font.weight, font.design);
    TextLayout::measure(text, spec, rgb).map(|layout| TextBlock { layout })
}

fn alert_text_block(
    text: &str,
    font: CountdownFont,
    size: f64,
    weight: FontWeight,
    rgb: u32,
) -> Option<TextBlock> {
    let spec = FontSpec::new(size, weight, font_design(font));
    TextLayout::measure(text, spec, rgb).map(|layout| TextBlock { layout })
}

fn bold_text_block(text: &str, size: f64, rgb: u32) -> Option<TextBlock> {
    let spec = FontSpec::new(size, FontWeight::Bold, FontDesign::System);
    TextLayout::measure(text, spec, rgb).map(|layout| TextBlock { layout })
}

struct Fill {
    rect: Rect,
    rgb: u32,
    alpha: f64,
    radius: f64,
}

impl Fill {
    fn whole(size: (f64, f64), rgb: u32, alpha: f64, radius: f64) -> Self {
        Self { rect: Rect::new(0.0, 0.0, size.0, size.1), rgb, alpha, radius }
    }
}

struct CardImage {
    image: RasterImage,
    rect: Rect,
    radius: f64,
}

impl CardImage {
    fn contained(image: RasterImage, area: Rect) -> Self {
        let (iw, ih) = (image.width().max(1) as f64, image.height().max(1) as f64);
        let scale = (area.w / iw).min(area.h / ih);
        let (w, h) = (iw * scale, ih * scale);
        let x = area.x + (area.w - w) / 2.0;
        let y = area.y + (area.h - h) / 2.0;
        Self { image, rect: Rect::new(x, y, w, h), radius: 0.0 }
    }
}

struct Card {
    size: (f64, f64),
    fills: Vec<Fill>,
    images: Vec<CardImage>,
    texts: Vec<(TextBlock, Point)>,
    shadow: f64,
}

impl Card {
    fn new(size: (f64, f64), fills: Vec<Fill>, shadow: f64) -> Self {
        Self { size, fills, images: Vec::new(), texts: Vec::new(), shadow }
    }

    fn text(block: TextBlock) -> Self {
        let size = block_size(&block);
        Self { size, fills: Vec::new(), images: Vec::new(), texts: vec![(block, Point::new(0.0, 0.0))], shadow: 0.0 }
    }

    fn push_fill(&mut self, rect: Rect, rgb: u32, alpha: f64, radius: f64) {
        self.fills.push(Fill { rect, rgb, alpha, radius });
    }

    fn push_image(&mut self, image: RasterImage, rect: Rect, radius: f64) {
        self.images.push(CardImage { image, rect, radius });
    }

    fn push_contained_image(&mut self, image: RasterImage, area: Rect) {
        self.images.push(CardImage::contained(image, area));
    }

    fn push_text(&mut self, block: TextBlock, origin: Point) {
        self.texts.push((block, origin));
    }

    fn pixel_size(&self) -> (f32, f32) {
        (self.size.0.ceil() as f32, self.size.1.ceil() as f32)
    }

    fn to_spec(&self) -> CardSpec {
        CardSpec {
            size: self.size,
            fills: self
                .fills
                .iter()
                .map(|f| FillSpec { rect: f.rect, rgb: f.rgb, alpha: f.alpha, radius: f.radius })
                .collect(),
            images: self
                .images
                .iter()
                .map(|i| ImageDraw { image: i.image.clone(), rect: i.rect, radius: i.radius })
                .collect(),
            texts: self
                .texts
                .iter()
                .map(|(b, origin)| TextDraw { layout: b.layout.clone(), origin: *origin })
                .collect(),
            shadow: self.shadow,
        }
    }

    fn add_lines(&mut self, lines: Vec<ChatCardLine>, emotes: Vec<Option<RasterImage>>, left: f64, mut top: f64) {
        let mut emotes = emotes.into_iter();
        for line in lines {
            for (x, part) in line.parts {
                let height = part.as_ref().map_or(line.emote, |b| block_size(b).1);
                let top = top + ((line.height - height) / 2.0).round();
                let origin = Point::new(left + x, self.size.1 - top - height);
                match part {
                    Some(block) => self.texts.push((block, origin)),
                    None => self.images.extend(emotes.next().flatten().map(|image| {
                        CardImage::contained(image, Rect::new(origin.x, origin.y, line.emote, line.emote))
                    })),
                }
            }
            top += line.height;
        }
    }
}

fn draw_card_bitmap(card: &Card) -> Option<Bitmap> {
    rasterize_card(&card.to_spec())
}

fn rasterize_card_with_pool(card: &Card, pool: &mut Option<BgraPool>) -> Option<PixelBuffer> {
    let bitmap = draw_card_bitmap(card)?;
    bitmap.to_frame_buffer(pool)
}

// ---------- Envoltorio de líneas, chat y cuentas atrás ----------

fn wrap_lines(text: &str, max: f64, mut measure: impl FnMut(&str) -> f64) -> Vec<String> {
    let mut longest = |len: usize, text: &dyn Fn(usize) -> String| {
        let (mut lo, mut hi, mut mid) = (0, len, len);
        while lo < hi {
            if measure(&text(mid)) <= max {
                lo = mid;
            } else {
                hi = mid - 1;
            }
            mid = (lo + hi).div_ceil(2);
        }
        lo
    };
    let mut lines = Vec::new();
    for paragraph in text.lines() {
        let mut words: std::collections::VecDeque<String> = paragraph.split_whitespace().map(String::from).collect();
        while !words.is_empty() {
            let line = |n: usize| words.range(..n).map(String::as_str).collect::<Vec<_>>().join(" ");
            let fit = longest(words.len(), &line);
            if fit > 0 {
                lines.push(line(fit));
                words.drain(..fit);
                continue;
            }
            let chars: Vec<char> = words.pop_front().unwrap_or_default().chars().collect();
            let fit = longest(chars.len(), &|n| chars[..n].iter().collect()).max(1);
            lines.push(chars.iter().take(fit).collect());
            if fit < chars.len() {
                words.push_front(chars[fit..].iter().collect());
            }
        }
    }
    lines
}

fn glide(t: f32) -> f32 {
    let t = t.clamp(0., 1.);
    let x = t.min(1. - t);
    let value = x * x * x * (10. + x * (6. * x - 15.));
    if t < 0.5 { value } else { 1. - value }
}

const CHAT_ENTRANCE: Duration = Duration::from_millis(520);
const CHAT_EXIT: Duration = Duration::from_millis(280);
const CHAT_RELAY: Duration = Duration::from_millis(140);
const CHAT_BACKGROUND: u32 = 0x101116;
const CHAT_RADIUS: f64 = 0.55;
const EMOTE: char = '\u{FFFC}';
const LEAD: char = '\u{FFFB}';

struct DepartingChat {
    chat: Arc<ChatHighlight>,
    since: Instant,
    age: Duration,
    replaced: bool,
}

impl DepartingChat {
    fn pose(&self, clock: Instant) -> ChatPose {
        let elapsed = clock.saturating_duration_since(self.since);
        let t = elapsed.as_secs_f32() / CHAT_EXIT.as_secs_f32();
        let rising = ChatPose::entering(self.age + elapsed);
        let from = ChatPose::entering(self.age);
        let target = if self.replaced { -0.62 } else { 0.72 };
        let fade = if self.replaced { t * 1.18 } else { t };
        ChatPose {
            drop: rising.drop + (target - rising.drop) * glide(t),
            opacity: from.opacity * (1. - glide(fade)),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct ChatPose {
    drop: f32,
    opacity: f32,
}

impl ChatPose {
    const RESTED: Self = Self { drop: 0.0, opacity: 1.0 };

    fn entering(elapsed: Duration) -> Self {
        let t = elapsed.as_secs_f32() / CHAT_ENTRANCE.as_secs_f32();
        if t >= 1. {
            return Self::RESTED;
        }
        Self { drop: (1. - t).powi(4) * (1. + 4. * t + 10. * t * t), opacity: glide(t * 2.6) }
    }
}

fn chat_initial(name: &str) -> Option<String> {
    let name = name.trim();
    let first = name.chars().find(|c| c.is_alphanumeric()).or_else(|| name.chars().next())?;
    Some(first.to_uppercase().collect())
}

fn chat_text(chat: &ChatHighlight) -> (String, Vec<Option<RasterImage>>) {
    rich_text(&chat.text, &chat.emotes)
}

fn rich_text(message: &str, emotes: &[(std::ops::Range<usize>, Arc<Vec<u8>>)]) -> (String, Vec<Option<RasterImage>>) {
    let (mut text, mut images, mut at) = (String::new(), Vec::new(), 0);
    let plain = |part: &str| part.replace([EMOTE, LEAD], "");
    for (range, bytes) in emotes {
        let (Some(before), true) = (message.get(at..range.start), message.is_char_boundary(range.end)) else {
            continue;
        };
        let image = decode_image(bytes);
        if image.is_none() && !bytes.is_empty() {
            continue;
        }
        text.push_str(&plain(before));
        text.push(EMOTE);
        images.push(image);
        at = range.end;
    }
    text.push_str(&plain(message.get(at..).unwrap_or_default()));
    (text, images)
}

fn emote_size(size: f64) -> f64 {
    (size * 1.35).round()
}

struct ChatCardLine {
    parts: Vec<(f64, Option<TextBlock>)>,
    width: f64,
    height: f64,
    emote: f64,
}

fn chat_lines(
    text: &str,
    size: f64,
    max: f64,
    lead: f64,
    block: impl Fn(&str) -> Option<TextBlock>,
) -> Vec<ChatCardLine> {
    let (emote, space) = (emote_size(size), (size * 0.28).round());
    let place = |line: &str| {
        let (line, mut x) = line.strip_prefix(LEAD).map_or((line, 0.0), |rest| (rest, lead));
        let mut parts = Vec::new();
        for (i, part) in line.split(EMOTE).enumerate() {
            if i > 0 {
                parts.push((x, None));
                x += emote;
            }
            let word = part.trim();
            if part.starts_with(' ') {
                x += space;
            }
            if let Some(block) = block(word) {
                let width = block.layout.width();
                parts.push((x, Some(block)));
                x += width;
                if part.ends_with(' ') {
                    x += space;
                }
            }
        }
        (parts, x)
    };
    wrap_lines(text, max, |line| place(line).1)
        .iter()
        .map(|line| {
            let (parts, width) = place(line);
            let height = parts.iter().map(|(_, part)| part.as_ref().map_or(emote, |b| block_size(b).1));
            ChatCardLine { width: width.ceil(), height: height.fold(0.0, f64::max), parts, emote }
        })
        .filter(|line| line.width > 0.0)
        .collect()
}

fn text_card(text: &str, size: f32, rgb: u32) -> Option<Card> {
    let spec = FontSpec::new(size.clamp(4.0, 2000.0) as f64, FontWeight::Bold, FontDesign::System);
    TextLayout::measure(text, spec, rgb).map(|layout| Card::text(TextBlock { layout }))
}

fn countdown_card(text: &str, style: &CountdownStyle) -> Option<Card> {
    let weight = match style.weight {
        CountdownWeight::Regular => FontWeight::Regular,
        CountdownWeight::Semibold => FontWeight::Semibold,
        CountdownWeight::Bold => FontWeight::Bold,
        CountdownWeight::Black => FontWeight::Black,
    };
    let spec = FontSpec::new(style.size.clamp(4.0, 2000.0) as f64, weight, font_design(style.font))
        .with_tabular_digits();
    let block = TextLayout::measure(text, spec, style.rgb).map(|layout| TextBlock { layout })?;
    if !style.background {
        return Some(Card::text(block));
    }
    let pad = style.bg_padding.clamp(0.0, 1000.0).round() as f64;
    let (bw, bh) = block_size(&block);
    let (w, h) = (bw + pad * 2.0, bh + pad * 2.0);
    let radius = (style.bg_radius.max(0.0) as f64).min(w.min(h) / 2.0);
    let background = Fill::whole((w, h), style.bg_rgb, style.bg_opacity.clamp(0.0, 1.0) as f64, radius);
    Some(Card {
        size: (w, h),
        fills: vec![background],
        images: Vec::new(),
        texts: vec![(block, Point::new(pad, pad))],
        shadow: 0.0,
    })
}

fn chat_card(chat: &ChatHighlight, style: &ChatOverlayStyle, max_width: f32) -> Option<Card> {
    let size = style.size.clamp(8.0, 400.0) as f64;
    let (pad_x, pad_y) = ((size * 0.7).round(), (size * 0.6).round());
    let avatar = (size * 1.2).round();
    let (beside, below) = ((size * 0.35).round(), (size * 0.35).round());
    let inner = (max_width as f64 - pad_x * 2.0).max(size * 4.0);
    let (background, text_color) = chat.background.map_or((CHAT_BACKGROUND, 0xFFFFFF), |rgb| (rgb, chat.color));
    let name = bold_text_block(chat.name.trim(), size * 0.8, chat.color);
    let (text, emotes) = chat_text(chat);
    let lines = chat_lines(&text, size, inner, 0.0, |t| {
        let spec = FontSpec::new(size, FontWeight::Medium, FontDesign::System);
        TextLayout::measure(t, spec, text_color).map(|layout| TextBlock { layout })
    });
    if name.is_none() && lines.is_empty() {
        return None;
    }
    let (header_w, header_h) = name.as_ref().map_or((0.0, 0.0), |name| {
        let (w, h) = block_size(name);
        (avatar + beside + w, avatar.max(h))
    });
    let lines_w = lines.iter().map(|line| line.width).fold(0.0, f64::max);
    let lines_h: f64 = lines.iter().map(|line| line.height).sum();
    let spacing = if name.is_some() && !lines.is_empty() { below } else { 0.0 };
    let (w, h) = ((header_w.max(lines_w) + pad_x * 2.0).ceil(), (header_h + spacing + lines_h + pad_y * 2.0).ceil());
    let at = |x: f64, top: f64, height: f64| Point::new(x, h - top - height);
    let bg_alpha = if chat.background.is_some() { 1.0 } else { 0.92 };
    let mut card = Card::new((w, h), vec![Fill::whole((w, h), background, bg_alpha, size * CHAT_RADIUS)], 0.0);
    if let Some(name) = name {
        let circle_top = pad_y + ((header_h - avatar) / 2.0).round();
        let circle_origin = at(pad_x, circle_top, avatar);
        let circle = Rect::new(circle_origin.x, circle_origin.y, avatar, avatar);
        card.push_fill(circle, chat.color, 1.0, avatar / 2.0);
        if let Some(image) = chat.avatar.as_deref().and_then(decode_image) {
            card.push_image(image, circle, avatar / 2.0);
        } else if let Some(letter) = chat_initial(&chat.name).and_then(|c| bold_text_block(&c, size * 0.62, background))
        {
            let (lw, lh) = block_size(&letter);
            let origin = at(pad_x + ((avatar - lw) / 2.0).round(), circle_top + ((avatar - lh) / 2.0).round(), lh);
            card.push_text(letter, origin);
        }
        let nh = block_size(&name).1;
        card.push_text(name, at(pad_x + avatar + beside, pad_y + ((header_h - nh) / 2.0).round(), nh));
    }
    card.add_lines(lines, emotes, pad_x, pad_y + header_h + spacing);
    Some(card)
}

/// Tamaño en píxeles de una imagen en disco.
pub fn image_size(path: &str) -> Option<(f32, f32)> {
    let (w, h) = image_file_size(path)?;
    Some((w as f32, h as f32))
}

/// Tamaño de la tarjeta de un mensaje destacado.
#[allow(dead_code)]
pub fn chat_size(chat: &ChatHighlight, style: &ChatOverlayStyle, max_width: f32) -> Option<(f32, f32)> {
    chat_card(chat, style, max_width).map(|card| card.pixel_size())
}

/// Tamaño de la caja de una cuenta atrás (el texto más ancho: duración o texto final).
pub fn countdown_size(countdown: &Countdown) -> Option<(f32, f32)> {
    countdown
        .layout_texts()
        .iter()
        .filter_map(|text| countdown_card(text, &countdown.style))
        .map(|card| card.pixel_size())
        .reduce(|a, b| (a.0.max(b.0), a.1.max(b.1)))
}

// ---------- Caché de imágenes rasterizadas y Compositor ----------

const HIDDEN_IMAGES_BYTES: u64 = 256 * 1024 * 1024;

#[derive(PartialEq)]
enum ImageDetail {
    Static,
    RichText(u64),
    Countdown { seconds: u64, finished: bool },
    Chat(Arc<ChatHighlight>, f32),
    TwitchAlert(Arc<TwitchAlert>, f32),
}

struct CachedImage {
    kind: SourceKind,
    detail: ImageDetail,
    raster: Option<Rc<Raster>>,
    hidden_since: Option<Instant>,
    loading: Option<Receiver<Option<PixelBuffer>>>,
}

#[derive(Default)]
struct SharedImages {
    entries: HashMap<u64, Vec<CachedImage>>,
    loaded_seq: u64,
    ready: Arc<AtomicBool>,
    last_trim: Option<Instant>,
}

impl std::ops::Deref for SharedImages {
    type Target = HashMap<u64, Vec<CachedImage>>;
    fn deref(&self) -> &Self::Target {
        &self.entries
    }
}

impl std::ops::DerefMut for SharedImages {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.entries
    }
}

type ImageCache = Rc<RefCell<SharedImages>>;

fn evict_hidden(cache: &mut HashMap<u64, Vec<CachedImage>>, budget: u64) {
    let mut hidden: Vec<(Instant, u64, u64)> = cache
        .iter()
        .flat_map(|(id, entries)| {
            entries.iter().filter_map(move |e| {
                let raster = e.raster.as_ref()?;
                Some((e.hidden_since?, *id, raster.buffer.width() as u64 * raster.buffer.height() as u64 * 4))
            })
        })
        .collect();
    let mut bytes: u64 = hidden.iter().map(|(.., size)| size).sum();
    hidden.sort_by_key(|(since, ..)| *since);
    for (_, id, size) in hidden {
        if bytes <= budget {
            break;
        }
        if let Some(entries) = cache.get_mut(&id) {
            entries.retain(|e| e.hidden_since.is_none());
            if entries.is_empty() {
                cache.remove(&id);
            }
        }
        bytes = bytes.saturating_sub(size);
    }
}

/// Compositor multiplataforma respaldado por `wgpu` (`WgpuBackend`) + `cosmic-text`/`tiny-skia`.
pub struct Compositor {
    backend: ActiveBackend,
    canvas: (u32, u32),
    card_pool: Option<BgraPool>,
    cache: ImageCache,
    seen_loaded_seq: u64,
    spare_layers: Vec<Layer>,
    pub native_sizes: HashMap<u64, (f32, f32)>,
    sizes_changed: bool,
    chat: Option<Arc<ChatHighlight>>,
    chat_since: Option<Instant>,
    chat_leaving: Vec<DepartingChat>,
    clock: Instant,
    chat_settling: bool,
    pub chat_rect: Option<(f32, f32, f32, f32)>,
    feeds: HashMap<u64, chat_feed::Feed>,
    feed_messages: Arc<Vec<ChatMessage>>,
    feed_live: bool,
    alert: twitch_alerts::Shown,
    twitch_layers: Vec<Layer>,
    twitch_preview_only: bool,
}

impl Compositor {
    pub fn new(resources: MetalResources) -> Self {
        Self {
            backend: ActiveBackend::new(resources),
            canvas: (0, 0),
            card_pool: None,
            cache: ImageCache::default(),
            seen_loaded_seq: 0,
            spare_layers: Vec::new(),
            native_sizes: HashMap::new(),
            sizes_changed: false,
            chat: None,
            chat_since: None,
            chat_leaving: Vec::new(),
            clock: Instant::now(),
            chat_settling: false,
            chat_rect: None,
            feeds: HashMap::new(),
            feed_messages: Arc::new(Vec::new()),
            feed_live: false,
            alert: twitch_alerts::Shown::default(),
            twitch_layers: Vec::new(),
            twitch_preview_only: false,
        }
    }

    pub fn renderer(&self) -> super::super::gpu::Renderer {
        self.backend.renderer()
    }

    pub fn set_canvas(&mut self, width: u32, height: u32) {
        self.canvas = (width, height);
        self.backend.set_canvas(width, height);
    }

    pub fn release_unused_pools(&mut self, program: bool, preview: bool) {
        self.backend.release_unused_pools(program, preview);
    }

    pub fn finish_transition(&self) {
        self.backend.finish_transition();
    }

    pub fn share_images(&mut self, other: &Compositor) {
        self.cache = other.cache.clone();
        self.backend.share_with(&other.backend);
    }

    pub fn trim_hidden(&self, now: Instant) {
        let mut cache = self.cache.borrow_mut();
        if cache.is_empty() || cache.last_trim.is_some_and(|t| now.saturating_duration_since(t).as_secs() < 1) {
            return;
        }
        cache.last_trim = Some(now);
        cache.retain(|_, entries| {
            entries.retain(|e| e.hidden_since.is_none_or(|t| now.saturating_duration_since(t).as_secs() < 180));
            !entries.is_empty()
        });
        evict_hidden(&mut cache, HIDDEN_IMAGES_BYTES);
    }

    pub fn clear_images(&self) {
        self.cache.borrow_mut().clear();
    }

    pub fn retain_sources(&mut self, keep: &HashMap<u64, bool>, chat: Option<Arc<ChatHighlight>>) {
        self.feeds.retain(|id, _| keep.get(id) == Some(&true));
        let chat_changed = self.chat != chat;
        let now = Instant::now();
        let same_message = matches!((&self.chat, &chat), (Some(old), Some(new)) if old.key == new.key);
        if chat_changed && !same_message {
            let age = self.chat_since.map_or(CHAT_ENTRANCE, |since| self.clock.saturating_duration_since(since));
            if let Some(old) = self.chat.take().filter(|_| age > Duration::ZERO) {
                self.chat_leaving.push(DepartingChat { chat: old, since: self.clock, age, replaced: chat.is_some() });
            }
            let start = self.chat_leaving.last().map_or(self.clock, |old| self.clock.max(old.since + CHAT_RELAY));
            self.chat_since = chat.is_some().then_some(start);
            self.chat_settling = true;
        }
        self.chat = chat;
        let mut cache = self.cache.borrow_mut();
        cache.retain(|id, entries| {
            if keep.get(id) == Some(&true) {
                entries.iter_mut().for_each(|e| e.hidden_since = None);
                return true;
            }
            entries.retain(|e| e.detail == ImageDetail::Static && e.raster.is_some());
            entries.iter_mut().for_each(|e| _ = e.hidden_since.get_or_insert(now));
            !entries.is_empty()
        });
        evict_hidden(&mut cache, HIDDEN_IMAGES_BYTES);
        drop(cache);
        let previous = self.native_sizes.len();
        self.native_sizes.retain(|id, _| keep.contains_key(id));
        self.sizes_changed |= self.native_sizes.len() != previous;
    }

    fn note_size(&mut self, id: u64, size: (f32, f32)) {
        self.sizes_changed |= self.native_sizes.insert(id, size) != Some(size);
    }

    pub fn take_sizes_changed(&mut self) -> bool {
        std::mem::take(&mut self.sizes_changed)
    }

    #[cfg(test)]
    pub fn compose(
        &mut self,
        scene: &Scene,
        frame_for: impl FnMut(usize) -> Option<SourceFrame>,
    ) -> Vec<Layer> {
        self.poll_images();
        self.compose_at(scene, crate::config::now_ms(), frame_for)
    }

    pub fn recycle_layers(&mut self, mut layers: Vec<Layer>) {
        layers.clear();
        self.spare_layers = layers;
    }

    fn cached(
        &mut self,
        source: &Source,
        detail: ImageDetail,
        make: impl FnOnce(&mut Self) -> Option<PixelBuffer>,
    ) -> Option<Rc<Raster>> {
        if let Some(entries) = self.cache.borrow_mut().get_mut(&source.id) {
            if let Some(hit) = entries.iter().find(|e| e.kind == source.kind && e.detail == detail) {
                return hit.raster.clone();
            }
            entries.retain(|e| match (&e.detail, &detail) {
                (ImageDetail::Chat(old, _), ImageDetail::Chat(_, _)) => {
                    e.kind == source.kind
                        && (self.chat.as_ref() == Some(old) || self.chat_leaving.iter().any(|exit| exit.chat == *old))
                }
                (ImageDetail::TwitchAlert(old, _), ImageDetail::TwitchAlert(new, _)) => {
                    old == new && e.kind == source.kind
                }
                _ => false,
            });
            let variant = |e: &CachedImage| match (&e.detail, &detail) {
                (ImageDetail::Chat(old, _), ImageDetail::Chat(new, _)) => old == new,
                _ => true,
            };
            if entries.iter().filter(|e| variant(e)).count() >= 2
                && let Some(i) = entries.iter().position(variant)
            {
                entries.remove(i);
            }
        }
        let raster = make(self).map(|buffer| Rc::new(Raster { buffer, texture: Default::default() }));
        self.cache.borrow_mut().entry(source.id).or_default().push(CachedImage {
            kind: source.kind.clone(),
            detail,
            raster: raster.clone(),
            hidden_since: None,
            loading: None,
        });
        raster
    }

    fn file_image(&mut self, source: &Source, path: &str) -> Option<Rc<Raster>> {
        let mut cache = self.cache.borrow_mut();
        if let Some(entry) = cache
            .get(&source.id)
            .and_then(|entries| entries.iter().find(|e| e.kind == source.kind && e.detail == ImageDetail::Static))
        {
            return entry.raster.clone();
        }
        let ready = cache.ready.clone();
        let entries = cache.entry(source.id).or_default();
        entries.clear();
        let (tx, rx) = sync_channel(1);
        let path = path.to_string();
        platform::process::spawn_utility(move || {
            let buffer = load_image_file(&path).and_then(|bmp| {
                let mut pool = None;
                bmp.to_frame_buffer(&mut pool)
            });
            if tx.send(buffer).is_ok() {
                ready.store(true, Ordering::Release);
            }
        });
        entries.push(CachedImage {
            kind: source.kind.clone(),
            detail: ImageDetail::Static,
            raster: None,
            hidden_since: None,
            loading: Some(rx),
        });
        None
    }

    pub fn poll_images(&self) {
        let mut cache = self.cache.borrow_mut();
        if !cache.ready.swap(false, Ordering::Acquire) {
            return;
        }
        let mut changed = false;
        for entry in cache.values_mut().flatten() {
            let Some(rx) = &entry.loading else { continue };
            let buffer = match rx.try_recv() {
                Ok(buffer) => buffer,
                Err(TryRecvError::Empty) => continue,
                Err(TryRecvError::Disconnected) => None,
            };
            entry.loading = None;
            entry.raster = buffer.map(|buffer| Rc::new(Raster { buffer, texture: Default::default() }));
            changed |= entry.raster.is_some();
        }
        if changed {
            cache.loaded_seq = cache.loaded_seq.wrapping_add(1);
        }
    }

    #[allow(dead_code)]
    pub fn waiting_for_images(&self) -> bool {
        self.cache.borrow().values().flatten().any(|e| e.loading.is_some())
    }

    pub fn has_fresh_images(&self) -> bool {
        self.cache.borrow().loaded_seq != self.seen_loaded_seq
    }

    pub fn set_clock(&mut self, tick: Instant) {
        self.clock = tick;
        if self.chat_leaving.first().is_some_and(|old| self.clock >= old.since + CHAT_EXIT) {
            self.chat_leaving.retain(|old| self.clock < old.since + CHAT_EXIT);
            self.cache.borrow_mut().retain(|_, entries| {
                entries.retain(|e| match &e.detail {
                    ImageDetail::Chat(msg, _) => {
                        self.chat.as_ref() == Some(msg) || self.chat_leaving.iter().any(|old| old.chat == *msg)
                    }
                    _ => true,
                });
                !entries.is_empty()
            });
        }
    }

    fn compose_chat(&mut self, source: &Source, style: &ChatOverlayStyle, layers: &mut Vec<Layer>) {
        if self.chat.is_none() && self.chat_leaving.is_empty() {
            self.cache.borrow_mut().remove(&source.id);
            return;
        }
        for index in 0..=self.chat_leaving.len() {
            let current = index == self.chat_leaving.len();
            let (chat, pose) = if let Some(old) = self.chat_leaving.get(index) {
                (old.chat.clone(), old.pose(self.clock))
            } else {
                let Some(chat) = &self.chat else { break };
                let age = self.chat_since.map_or(CHAT_ENTRANCE, |since| self.clock.saturating_duration_since(since));
                (chat.clone(), ChatPose::entering(age))
            };
            let wrap = source.w.max(120.0);
            let image = self.cached(source, ImageDetail::Chat(chat.clone(), wrap), |this| {
                this.rasterize_card_pooled(&chat_card(&chat, style, wrap)?)
            });
            let Some(frame) = image else { continue };
            let (iw, ih) = (frame.buffer.width() as f32, frame.buffer.height() as f32);
            if iw < 1.0 || ih < 1.0 {
                continue;
            }
            if current {
                self.note_size(source.id, (iw, ih));
            }
            let fit = (source.w / iw).min(source.h / ih).min(1.0);
            let opacity = source.opacity * pose.opacity;
            if opacity == 0. && !self.chat_leaving.is_empty() {
                continue;
            }
            let vertical = self.canvas.1 > self.canvas.0;
            let place = |w: f32, h: f32| {
                if vertical {
                    (source.x + (source.w - w) / 2.0, source.y + (source.h - h) / 2.0)
                } else {
                    (source.x, source.y + source.h - h)
                }
            };
            let (w, h) = (iw * fit, ih * fit);
            let (x, y) = place(w, h);
            if current {
                self.chat_rect = Some((x, y, w, h));
            }
            let y = y + pose.drop * (h * 0.24).clamp(14.0, 36.0);
            let size = style.size.clamp(8.0, 400.0) * fit;
            let radius = (size as f64 * CHAT_RADIUS) as f32;
            let blur = (size * 0.6).clamp(6.0, 48.0);
            layers.push(Layer {
                content: LayerContent::Color(0),
                x: x - blur * 1.5,
                y: y - blur * 1.5 + blur * 0.45,
                w: w + blur * 3.0,
                h: h + blur * 3.0,
                opacity,
                region: FULL_REGION,
                fx: LayerFx {
                    shape: Some(Shape { w, h, radius, border: 0.0, border_rgb: 0 }),
                    shadow: Some((blur, 0.45)),
                    ..LayerFx::default()
                },
            });
            layers.push(Layer {
                content: LayerContent::Frame(LayerFrame::Raster(frame)),
                x,
                y,
                w,
                h,
                opacity,
                region: FULL_REGION,
                fx: LayerFx::default(),
            });
        }
    }

    pub fn animating(&self) -> bool {
        self.chat_animating() || self.alert.animating(self.clock)
    }

    fn chat_animating(&self) -> bool {
        match &self.chat {
            Some(_) => self.chat_since.is_some_and(|since| self.clock < since + CHAT_ENTRANCE),
            None => self.chat_leaving.last().is_some_and(|old| self.clock < old.since + CHAT_EXIT),
        }
    }

    pub fn update_feeds(&mut self, messages: &Arc<Vec<ChatMessage>>, live: bool) -> bool {
        let changed = live != self.feed_live || !Arc::ptr_eq(messages, &self.feed_messages);
        if changed {
            self.feed_messages = messages.clone();
            self.feed_live = live;
        }
        let mut render = false;
        for feed in self.feeds.values_mut() {
            render |= feed.update(messages, live, changed, self.clock);
        }
        render
    }

    pub fn needs_chat_settle(&self) -> bool {
        self.chat_settling || self.alert.settling
    }

    fn rasterize_card_pooled(&mut self, card: &Card) -> Option<PixelBuffer> {
        rasterize_card_with_pool(card, &mut self.card_pool)
    }

    fn bitmap_to_pixel_buffer(&mut self, bmp: &Bitmap) -> Option<PixelBuffer> {
        bmp.to_frame_buffer(&mut self.card_pool)
    }

    pub fn compose_at(
        &mut self,
        scene: &Scene,
        now_ms: u64,
        mut frame_for: impl FnMut(usize) -> Option<SourceFrame>,
    ) -> Vec<Layer> {
        self.seen_loaded_seq = self.cache.borrow().loaded_seq;
        self.chat_rect = None;
        let mut layers = std::mem::take(&mut self.spare_layers);
        if !scene.visible {
            return layers;
        }
        layers.reserve(scene.sources.len());
        for (index, source) in scene.sources.iter().enumerate() {
            if !source.visible || source.w < 1.0 || source.h < 1.0 || source.opacity <= 0.001 {
                self.feeds.remove(&source.id);
                continue;
            }
            let frame = match &source.kind {
                SourceKind::TwitchAlerts(style) => {
                    self.compose_twitch_alerts(source, style);
                    continue;
                }
                SourceKind::ChatFeed(style) => {
                    self.note_size(source.id, (source.w, source.h));
                    let feed = self.feeds.entry(source.id).or_insert_with(|| chat_feed::Feed::new(style));
                    feed.draw(source, style, self.feed_live, &mut layers);
                    continue;
                }
                SourceKind::Color { rgb } => {
                    self.note_size(source.id, (source.w, source.h));
                    layers.push(Layer {
                        content: LayerContent::Color(*rgb),
                        x: source.x,
                        y: source.y,
                        w: source.w,
                        h: source.h,
                        opacity: source.opacity,
                        region: FULL_REGION,
                        fx: LayerFx::default(),
                    });
                    continue;
                }
                SourceKind::Image { path } => {
                    self.file_image(source, path).map(|image| (LayerFrame::Raster(image), None))
                }
                SourceKind::Text { text, size, rgb } => {
                    let style = &source.text_style;
                    if style.is_default() {
                        self.cached(source, ImageDetail::Static, |this| {
                            this.rasterize_card_pooled(&text_card(text, *size, *rgb)?)
                        })
                        .map(|image| (LayerFrame::Raster(image), None))
                    } else {
                        use std::hash::{Hash, Hasher};
                        let mut hasher = std::collections::hash_map::DefaultHasher::new();
                        style.font_family.hash(&mut hasher);
                        style.bold.hash(&mut hasher);
                        style.italic.hash(&mut hasher);
                        style.align.hash(&mut hasher);
                        style.word_wrap.hash(&mut hasher);
                        style.wrap_width.hash(&mut hasher);
                        style.outline.hash(&mut hasher);
                        style.outline_size.to_bits().hash(&mut hasher);
                        style.outline_rgb.hash(&mut hasher);
                        style.drop_shadow.hash(&mut hasher);
                        style.shadow_offset_x.to_bits().hash(&mut hasher);
                        style.shadow_offset_y.to_bits().hash(&mut hasher);
                        style.shadow_rgb.hash(&mut hasher);
                        style.read_from_file.hash(&mut hasher);
                        style.file_path.hash(&mut hasher);
                        let file_mtime = if style.read_from_file {
                            style
                                .file_path
                                .as_deref()
                                .and_then(|p| std::fs::metadata(p).ok())
                                .and_then(|m| m.modified().ok())
                                .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                                .map(|d| d.as_nanos())
                                .unwrap_or(0)
                        } else {
                            0
                        };
                        file_mtime.hash(&mut hasher);
                        let key = hasher.finish();
                        self.cached(source, ImageDetail::RichText(key), |this| {
                            let resolved_text = if style.read_from_file {
                                style
                                    .file_path
                                    .as_deref()
                                    .and_then(|p| std::fs::read_to_string(p).ok())
                                    .unwrap_or_else(|| text.clone())
                            } else {
                                text.clone()
                            };
                            let spec = platform::text::RichTextSpec {
                                text: resolved_text,
                                font_family: style.font_family.clone(),
                                size: *size,
                                rgb: *rgb,
                                bold: style.bold,
                                italic: style.italic,
                                align: match style.align {
                                    crate::config::TextAlignConfig::Left => platform::text::TextAlign::Left,
                                    crate::config::TextAlignConfig::Center => platform::text::TextAlign::Center,
                                    crate::config::TextAlignConfig::Right => platform::text::TextAlign::Right,
                                },
                                word_wrap: style.word_wrap,
                                wrap_width: style.wrap_width,
                                outline: style.outline,
                                outline_size: style.outline_size,
                                outline_rgb: style.outline_rgb,
                                drop_shadow: style.drop_shadow,
                                shadow_offset_x: style.shadow_offset_x,
                                shadow_offset_y: style.shadow_offset_y,
                                shadow_rgb: style.shadow_rgb,
                            };
                            let bmp = platform::text::rasterize_rich_text(&spec)?;
                            this.bitmap_to_pixel_buffer(&bmp)
                        })
                        .map(|image| (LayerFrame::Raster(image), None))
                    }
                }
                SourceKind::Countdown(countdown) => {
                    let detail = ImageDetail::Countdown {
                        seconds: countdown.remaining_secs(now_ms),
                        finished: countdown.is_finished(now_ms),
                    };
                    self.cached(source, detail, |this| {
                        this.rasterize_card_pooled(&countdown_card(&countdown.display_text(now_ms), &countdown.style)?)
                    })
                    .map(|image| (LayerFrame::Raster(image), None))
                }
                SourceKind::Chat(style) => {
                    self.compose_chat(source, style, &mut layers);
                    continue;
                }
                SourceKind::AudioSource(_) | SourceKind::Scene { .. } => continue,
                SourceKind::Display { .. }
                | SourceKind::Window { .. }
                | SourceKind::Camera { .. }
                | SourceKind::Video { .. }
                | SourceKind::Browser(_)
                | SourceKind::ImageSlideShow(_)
                | SourceKind::ObsPlugin(_) => {
                    frame_for(index).map(|s| (LayerFrame::Live(s.frame, Some(s.stamp)), s.person))
                }
            };
            let Some((frame, person)) = frame else { continue };
            let (iw, ih) = (frame.buffer().width() as f32, frame.buffer().height() as f32);
            if iw < 1.0 || ih < 1.0 {
                continue;
            }
            self.note_size(source.id, (iw, ih));
            let ((x, y, w, h), _) = contain(source.rect(), source.crop.visible((iw, ih)));
            let region = source.crop.uv((iw, ih));
            let effects = &source.effects;
            let person = person.filter(|_| effects.remove_background);
            let radius = match effects.mask {
                Mask::None => 0.0,
                Mask::Rounded => effects.radius.max(0.0),
                Mask::Circle => 1.0e6,
            };
            let border = effects.border_width.clamp(0.0, w.min(h) / 2.0);
            let (shape_w, shape_h) = if effects.mask == Mask::Circle { (w.min(h), w.min(h)) } else { (w, h) };
            let shape = Shape { w: shape_w, h: shape_h, radius, border, border_rgb: effects.border_rgb };
            if effects.shadow {
                let blur = (w.min(h) * 0.05).clamp(6.0, 48.0);
                let dy = blur * 0.45;
                let (sx, sy, sw, sh) = if person.is_some() {
                    (x, y + dy, w, h)
                } else {
                    (x - blur * 1.5, y - blur * 1.5 + dy, w + blur * 3.0, h + blur * 3.0)
                };
                layers.push(Layer {
                    content: LayerContent::Color(0),
                    x: sx,
                    y: sy,
                    w: sw,
                    h: sh,
                    opacity: source.opacity,
                    region,
                    fx: LayerFx {
                        person: person.clone(),
                        shape: Some(shape),
                        shadow: Some((blur, 0.5)),
                        fade: None,
                        luma_wipe: None,
                    },
                });
            }
            let shaped = effects.mask != Mask::None || border > 0.0;
            layers.push(Layer {
                content: LayerContent::Frame(frame),
                x,
                y,
                w,
                h,
                opacity: source.opacity,
                region,
                fx: LayerFx { person, shape: shaped.then_some(shape), shadow: None, fade: None, luma_wipe: None },
            });
        }
        if !self.chat_animating() {
            self.chat_settling = false;
        }
        if !self.alert.animating(self.clock) {
            self.alert.settling = false;
        }
        layers
    }

    pub fn render(&mut self, layers: &[Layer], target: Target) -> Option<PixelBuffer> {
        self.render_frame(layers, target, None).map(|(frame, _)| frame)
    }

    pub fn render_frame(
        &mut self,
        layers: &[Layer],
        target: Target,
        preview_size: Option<(u32, u32)>,
    ) -> Option<(PixelBuffer, Option<PixelBuffer>)> {
        let frame = self.submit_frame(layers, target, preview_size).and_then(|p| self.complete_render(p));
        frame.or_else(|| preview_size.and_then(|_| self.render(layers, target).map(|f| (f, None))))
    }

    pub fn submit_frame(
        &mut self,
        layers: &[Layer],
        target: Target,
        preview_size: Option<(u32, u32)>,
    ) -> Option<PendingRender> {
        self.backend.submit_frame(layers, target, preview_size)
    }

    #[cfg(test)]
    pub fn render_transition(
        &mut self,
        first: &[Layer],
        second: Option<&[Layer]>,
        effect: &super::TransitionEffect,
        target: Target,
        preview_size: Option<(u32, u32)>,
    ) -> Option<(PixelBuffer, Option<PixelBuffer>)> {
        let pending = self.submit_transition(first, second, effect, target, preview_size)?;
        self.complete_render(pending)
    }

    pub fn submit_transition(
        &mut self,
        first: &[Layer],
        second: Option<&[Layer]>,
        effect: &super::TransitionEffect,
        target: Target,
        preview_size: Option<(u32, u32)>,
    ) -> Option<PendingRender> {
        self.backend.submit_transition(first, second, effect, target, preview_size)
    }

    pub fn complete_render(&mut self, pending: PendingRender) -> Option<(PixelBuffer, Option<PixelBuffer>)> {
        self.backend.complete_render(pending)
    }

    pub fn full_layer(&self, frame: PixelBuffer, opacity: f32) -> Layer {
        Layer {
            content: LayerContent::Frame(LayerFrame::Live(frame, None)),
            x: 0.0,
            y: 0.0,
            w: self.canvas.0 as f32,
            h: self.canvas.1 as f32,
            opacity,
            region: FULL_REGION,
            fx: LayerFx::default(),
        }
    }

    pub fn render_preview_from_output(&mut self, output: &PixelBuffer, pw: u32, ph: u32) -> Option<PixelBuffer> {
        if direct_preview(output, pw, ph) {
            self.backend.release_unused_pools(true, false);
            return Some(output.clone());
        }
        let layer = self.full_layer(output.clone(), 1.0);
        self.render(&[layer], Target::Preview(pw, ph))
    }
}

#[cfg(test)]
mod overlay_tests {
    use super::*;

    fn has_non_empty_bgra(frame: &PixelBuffer) -> bool {
        let Some(lock) = frame.lock_read() else { return false };
        let Some(plane) = lock.plane(0) else { return false };
        let row_bytes = frame.width() * 4;
        (0..frame.height()).any(|y| plane.row(y, row_bytes).as_chunks::<4>().0.iter().any(|px| px[3] > 0 && (px[0] > 0 || px[1] > 0 || px[2] > 0)))
    }

    #[test]
    fn chat_bubble_renders_non_empty_bgra() {
        let style = ChatOverlayStyle::default();
        let short = ChatHighlight { key: 1, name: "midu".into(), color: 0xFFD600, text: "Hola 👋".into(), ..Default::default() };
        let long = ChatHighlight {
            key: 2,
            name: "midu".into(),
            color: 0xFFD600,
            text: "Un mensaje mucho más largo que se parte en varias líneas dentro de la tarjeta".into(),
            ..Default::default()
        };
        let (sw, sh) = chat_size(&short, &style, 600.0).expect("short chat size");
        let (lw, lh) = chat_size(&long, &style, 600.0).expect("long chat size");
        assert!(sw > 50.0 && sh > 30.0);
        assert!(lw <= 600.0 && lh > sh, "long={lw}x{lh}, short={sw}x{sh}");

        let card = chat_card(&short, &style, 600.0).expect("chat card");
        let mut pool = None;
        let frame = rasterize_card_with_pool(&card, &mut pool).expect("chat frame");
        assert_eq!(frame.pixel_format(), Some(PixelFormat::Bgra8));
        assert!(has_non_empty_bgra(&frame));
    }

    #[test]
    fn countdown_tabular_digits_and_bgra_render() {
        let mut countdown = Countdown { duration_secs: 65, ..Countdown::default() };
        let (w, h) = countdown_size(&countdown).expect("countdown size");
        assert!(w > 20.0 && h > 10.0);

        for font in [CountdownFont::System, CountdownFont::Mono, CountdownFont::Rounded, CountdownFont::Serif] {
            countdown.style.font = font;
            let ones = countdown_card("11:11", &countdown.style).expect("11:11").pixel_size();
            let eights = countdown_card("88:88", &countdown.style).expect("88:88").pixel_size();
            assert!((ones.0 - eights.0).abs() <= 1.0, "{font:?}: {ones:?} vs {eights:?}");
        }

        countdown.style.background = true;
        let card = countdown_card("05:00", &countdown.style).expect("countdown card");
        let mut pool = None;
        let frame = rasterize_card_with_pool(&card, &mut pool).expect("countdown frame");
        assert_eq!(frame.pixel_format(), Some(PixelFormat::Bgra8));
        assert!(has_non_empty_bgra(&frame));
    }

    #[test]
    fn text_and_countdown_compose_and_render_via_wgpu() {
        let res = MetalResources::prepare().expect("wgpu adapter");
        let mut comp = Compositor::new(res);
        comp.set_canvas(320, 180);

        let mut scene = Scene::new("Overlays");
        scene.sources.push(Source::new("BG", SourceKind::Color { rgb: 0x000000 }, (320, 180)));
        let mut text = Source::new("Text", SourceKind::Text { text: "EN DIRECTO".into(), size: 48.0, rgb: 0xFFFFFF }, (320, 180));
        text.set_rect((10.0, 10.0, 300.0, 80.0));
        scene.sources.push(text);
        let mut cd = Source::new("Timer", SourceKind::Countdown(Countdown::default()), (320, 180));
        cd.set_rect((10.0, 90.0, 300.0, 80.0));
        scene.sources.push(cd);

        let layers = comp.compose(&scene, |_| None);
        assert_eq!(layers.len(), 3, "color + text + countdown");
        let out = comp.render(&layers, Target::Preview(320, 180)).expect("rendered preview");
        assert_eq!(out.pixel_format(), Some(PixelFormat::Bgra8));
        assert!(has_non_empty_bgra(&out));
    }
}
