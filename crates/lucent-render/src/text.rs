//! Dock text through cosmic-text (HarfBuzz-compatible shaping, bidi) and glyphon (glyph atlas on the GPU).
//!
//! Whole strings are shaped as one run with no letter spacing, so Arabic / Persian letters join; the paragraph
//! direction comes from the text itself (bidi), and the caller mirrors the layout. Only a curated set of Windows
//! fonts is loaded (memory-mapped): Segoe UI for Latin, Cyrillic, Greek, Arabic and Persian, Yu Gothic, Microsoft
//! YaHei and Malgun Gothic for CJK (cosmic-text's Windows fallback names), and Segoe Fluent Icons / MDL2 Assets
//! for menu glyphs. Sizes are physical px: the caller multiplies by the DPI scale.

use std::borrow::Borrow;
use std::collections::HashMap;
use std::hash::{Hash, Hasher};
use std::path::PathBuf;

use glyphon::{Attrs, Buffer, Cache, Color, ColorMode, Family, FontSystem, Metrics, Resolution, Shaping, SwashCache, TextArea, TextAtlas, TextBounds, TextRenderer, Viewport, Weight, fontdb};

/// Font files read from `%WINDIR%\Fonts` when present.
const FONT_FILES: [&str; 15] = [
    "segoeui.ttf",
    // Display face for the lyrics line (variable weight), close to Liner's SF Pro / Inter.
    "SegUIVar.ttf",
    "seguisb.ttf",
    "segoeuib.ttf",
    "seguisym.ttf",
    "tahoma.ttf",
    "YuGothR.ttc",
    "YuGothM.ttc",
    "msyh.ttc",
    "msyhbd.ttc",
    "malgun.ttf",
    "malgunbd.ttf",
    // Menu glyphs: Windows 11, then Windows 10.
    "SegoeIcons.ttf",
    "segmdl2.ttf",
    "meiryo.ttc",
];

/// The interface fonts Settings offers, by family name (Inter is built in, the others come with Windows).
pub const FONTS: [&str; 9] = ["Inter", "Segoe UI", "Bahnschrift", "Calibri", "Verdana", "Trebuchet MS", "Georgia", "Consolas", "Comic Sans MS"];

/// Files of a font of `FONTS` not already in `FONT_FILES`.
fn font_files(family: &str) -> &'static [&'static str] {
    match family {
        "Bahnschrift" => &["bahnschrift.ttf"],
        "Calibri" => &["calibri.ttf", "calibrib.ttf"],
        "Verdana" => &["verdana.ttf", "verdanab.ttf"],
        "Trebuchet MS" => &["trebuc.ttf", "trebucbd.ttf"],
        "Georgia" => &["georgia.ttf", "georgiab.ttf"],
        "Consolas" => &["consola.ttf", "consolab.ttf"],
        "Comic Sans MS" => &["comic.ttf", "comicbd.ttf"],
        _ => &[],
    }
}

static FONT: std::sync::Mutex<&str> = std::sync::Mutex::new(INTER);

/// The interface font of every `Text` made from now on (`set_locale` remakes one); an unknown name is Inter.
pub fn set_font(family: &str) {
    let f = FONTS.into_iter().skip(1).find(|f| *f == family).unwrap_or(INTER);
    *FONT.lock().unwrap_or_else(|e| e.into_inner()) = f;
}

/// Which face a string is set in.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct TextStyle {
    /// Font size, physical px.
    pub size: f32,
    pub weight: u16,
    /// The icon font (Segoe Fluent Icons / MDL2 Assets) instead of Segoe UI.
    pub icons: bool,
}

/// Leading marker for the display face (both are Inter now; kept so callers need not change).
/// shortcut: a marker char instead of a `TextStyle` field (11 call sites), move to a field if more faces come.
pub const DISPLAY: char = '';

/// One string to draw this frame. `x` / `y`: top-left of its line box, px in the target.
#[derive(Clone, Debug)]
pub struct TextDraw {
    pub text: String,
    pub style: TextStyle,
    pub x: f32,
    pub y: f32,
    /// Straight sRGB colour with alpha, 0..1.
    pub color: [f32; 4],
    /// Clip rect `[left, top, right, bottom]` px.
    pub clip: [f32; 4],
}

#[derive(Clone)]
struct Key {
    text: String,
    size: u32,
    weight: u16,
    icons: bool,
}

/// Borrowed lookup key so `measure()` and `prepare()` never allocate a `String` on cache hits.
trait KeyLookup {
    fn key_parts(&self) -> (&str, u32, u16, bool);
}

impl KeyLookup for Key {
    fn key_parts(&self) -> (&str, u32, u16, bool) {
        (&self.text, self.size, self.weight, self.icons)
    }
}

struct KeyRef<'a>(&'a str, u32, u16, bool);

impl KeyLookup for KeyRef<'_> {
    fn key_parts(&self) -> (&str, u32, u16, bool) {
        (self.0, self.1, self.2, self.3)
    }
}

impl<'a> Borrow<dyn KeyLookup + 'a> for Key {
    fn borrow(&self) -> &(dyn KeyLookup + 'a) {
        self
    }
}

impl PartialEq for dyn KeyLookup + '_ {
    fn eq(&self, other: &Self) -> bool {
        self.key_parts() == other.key_parts()
    }
}

impl Eq for dyn KeyLookup + '_ {}

impl Hash for dyn KeyLookup + '_ {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.key_parts().hash(state);
    }
}

impl PartialEq for Key {
    fn eq(&self, other: &Self) -> bool {
        self.key_parts() == other.key_parts()
    }
}

impl Eq for Key {}

impl Hash for Key {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.key_parts().hash(state);
    }
}

impl Key {
    fn of(text: &str, style: TextStyle) -> Key {
        Key { text: text.to_string(), size: style.size.to_bits(), weight: style.weight, icons: style.icons }
    }
}

fn key_ref(text: &str, style: TextStyle) -> KeyRef<'_> {
    KeyRef(text, style.size.to_bits(), style.weight, style.icons)
}

const MAX_BUFFERS: usize = 256;

pub struct Text {
    fonts: FontSystem,
    swash: SwashCache,
    atlas: TextAtlas,
    /// One per layer (`GlassRenderer::render`): the strings under the menu, then its own.
    renderers: [TextRenderer; 2],
    viewport: Viewport,
    /// Shaped buffers by string + style, with their measured `[width, line height]` and LRU tick.
    buffers: HashMap<Key, (Buffer, [f32; 2], u64)>,
    tick: u64,
    /// A frame's strings are being shaped: the cache must not be evicted under them.
    preparing: bool,
    icon_family: Option<String>,
    /// The interface font (`set_font`).
    family: &'static str,
    /// `han_family` of the UI language.
    han: &'static str,
    prepared: [bool; 2],
}

/// The curated font database (missing files are skipped: Windows N editions, older builds).
/// Read once per process: every dock's `Text` clones it, and a clone shares the font data (`Arc` sources), so a
/// second monitor's dock does not load the CJK fonts (tens of MB) again.
fn font_db() -> (fontdb::Database, Option<String>) {
    static DB: std::sync::OnceLock<(fontdb::Database, Option<String>)> = std::sync::OnceLock::new();
    DB.get_or_init(load_font_db).clone()
}

/// Family name of the embedded Inter variable font.
pub const INTER: &str = "Inter Variable";

fn fonts_dir() -> PathBuf {
    std::env::var_os("WINDIR").map(PathBuf::from).unwrap_or_else(|| PathBuf::from(r"C:\Windows")).join("Fonts")
}

/// Load `family` into `db`; the family to use: Inter when Windows does not have it.
fn load_family(db: &mut fontdb::Database, family: &'static str) -> &'static str {
    for file in font_files(family) {
        let _ = db.load_font_file(fonts_dir().join(file));
    }
    if db.faces().any(|f| f.families.iter().any(|(n, _)| n == family)) { family } else { INTER }
}

/// Most Windows fonts come in regular and bold only, and cosmic-text leaves a family for another font rather than
/// take its nearest weight: ask for one the family has.
fn family_weight(family: &str, weight: u16) -> Weight {
    Weight(if font_files(family).len() == 2 { if weight >= 600 { 700 } else { 400 } } else { weight })
}

fn load_font_db() -> (fontdb::Database, Option<String>) {
    let mut db = fontdb::Database::new();
    let dir = fonts_dir();
    for file in FONT_FILES {
        let _ = db.load_font_file(dir.join(file));
    }
    // Inter (SIL OFL 1.1, fonts/Inter-LICENSE.txt), built into the exe: the UI face everywhere, the closest free
    // match to Apple's SF Pro. Scripts it lacks (Arabic, Thai, CJK…) fall back to the Windows fonts above.
    db.load_font_data(include_bytes!("../fonts/InterVariable.ttf").to_vec());
    db.set_sans_serif_family(INTER);
    let has = |name: &str| db.faces().any(|f| f.families.iter().any(|(n, _)| n == name));
    let icons = ["Segoe Fluent Icons", "Segoe MDL2 Assets"].into_iter().find(|n| has(n)).map(str::to_string);
    (db, icons)
}

impl Text {
    /// `locale`: BCP 47 tag of the UI language ("ja", "ko", "zh-CN", ...): picks the CJK fallback for Han text.
    pub fn new(device: &wgpu::Device, queue: &wgpu::Queue, format: wgpu::TextureFormat, locale: &str) -> Text {
        let (mut db, icon_family) = font_db();
        let family = load_family(&mut db, *FONT.lock().unwrap_or_else(|e| e.into_inner()));
        let fonts = FontSystem::new_with_locale_and_db(locale.to_string(), db);
        let cache = Cache::new(device);
        // Web: blend in gamma space like the WebView did (the swapchain is a non-sRGB UNORM format).
        let mut atlas = TextAtlas::with_color_mode(device, queue, &cache, format, ColorMode::Web);
        let renderers = std::array::from_fn(|_| TextRenderer::new(&mut atlas, device, wgpu::MultisampleState::default(), None));
        let viewport = Viewport::new(device, &cache);
        Text { fonts, swash: SwashCache::new(), atlas, renderers, viewport, buffers: HashMap::new(), tick: 0, preparing: false, icon_family, family, han: han_family(locale), prepared: [false; 2] }
    }

    /// Whether menu glyphs can be drawn (an icon font is installed).
    pub fn has_icons(&self) -> bool {
        self.icon_family.is_some()
    }

    /// Evict the oldest half of cached buffers instead of clearing the whole cache (avoids reshaping every
    /// visible dock string whenever a ticking clock or scrolling list crosses `MAX_BUFFERS`).
    fn evict_lru(&mut self, keep: usize) {
        if self.buffers.len() <= keep {
            return;
        }
        let mut ticks: Vec<u64> = self.buffers.values().map(|(_, _, t)| *t).collect();
        let drop_n = ticks.len() - keep;
        let (_, cutoff, _) = ticks.select_nth_unstable(drop_n);
        let cutoff = *cutoff;
        self.buffers.retain(|_, (_, _, t)| *t >= cutoff);
    }

    fn shaped(&mut self, text: &str, style: TextStyle) -> &(Buffer, [f32; 2], u64) {
        self.tick = self.tick.wrapping_add(1);
        let now = self.tick;
        let lookup = key_ref(text, style);
        if let Some(entry) = self.buffers.get_mut(&lookup as &dyn KeyLookup) {
            entry.2 = now;
            return self.buffers.get(&lookup as &dyn KeyLookup).expect("just touched");
        }
        // Bounded: evict cold entries only when not in the middle of preparing a frame.
        if self.buffers.len() >= MAX_BUFFERS && !self.preparing {
            self.evict_lru(MAX_BUFFERS / 2);
        }
        let line = (style.size * 1.3).ceil();
        let mut buffer = Buffer::new(&mut self.fonts, Metrics::new(style.size, line));
        let (text_body, display) = match text.strip_prefix(DISPLAY) {
            Some(t) => (t, true),
            None => (text, false),
        };
        let family = match (&self.icon_family, style.icons) {
            (Some(name), true) => Family::Name(name),
            _ if display => Family::Name(self.family),
            _ if has_han(text_body) => Family::Name(self.han),
            _ => Family::Name(self.family),
        };
        // No hinting: outlines keep their shape instead of snapping to the pixel grid (the jagged, « pixelated »
        // look); with the subpixel positions glyphon already uses this is the smooth macOS-style rendering.
        let weight = if family == Family::Name(self.family) { family_weight(self.family, style.weight) } else { Weight(style.weight) };
        let attrs = Attrs::new().family(family).weight(weight).cache_key_flags(glyphon::cosmic_text::CacheKeyFlags::DISABLE_HINTING);
        buffer.set_size(None, None);
        buffer.set_text(text_body, &attrs, Shaping::Advanced, None);
        buffer.shape_until_scroll(&mut self.fonts, false);
        let (width, has_rtl) = buffer.layout_runs().fold((0.0f32, false), |(w, rtl), r| (w.max(r.line_w), rtl || r.rtl));
        let width = width.ceil();
        // Only RTL lines need a second shape pass to align to the buffer's right edge; LTR lines already sit at x = 0.
        if has_rtl {
            buffer.set_size(Some(width + 1.0), Some(line));
            buffer.shape_until_scroll(&mut self.fonts, false);
        }
        let key = Key::of(text, style);
        self.buffers.entry(key).or_insert((buffer, [width, line], now))
    }

    /// `[width, line height]` of `text`, px.
    pub fn measure(&mut self, text: &str, style: TextStyle) -> [f32; 2] {
        self.shaped(text, style).1
    }

    /// Shape and upload this frame's strings; those from `over` on are the top layer.
    pub(crate) fn prepare(&mut self, device: &wgpu::Device, queue: &wgpu::Queue, size: [u32; 2], draws: &[TextDraw], over: usize) {
        // Room for this frame first, so nothing it shapes is dropped before it is drawn.
        if self.buffers.len() + draws.len() > MAX_BUFFERS {
            self.evict_lru(MAX_BUFFERS.saturating_sub(draws.len()).min(MAX_BUFFERS / 2));
        }
        self.preparing = true;
        for d in draws {
            self.shaped(&d.text, d.style);
        }
        self.preparing = false;
        self.viewport.update(queue, Resolution { width: size[0], height: size[1] });
        let (under, top) = draws.split_at(over);
        for (n, layer) in [under, top].into_iter().enumerate() {
            let areas = layer.iter().filter_map(|d| {
                let lookup = key_ref(&d.text, d.style);
                let (buffer, _, _) = self.buffers.get(&lookup as &dyn KeyLookup)?;
                let c = d.color.map(|v| (v.clamp(0.0, 1.0) * 255.0).round() as u8);
                Some(TextArea {
                    buffer,
                    left: d.x,
                    top: d.y,
                    scale: 1.0,
                    bounds: TextBounds { left: d.clip[0].floor() as i32, top: d.clip[1].floor() as i32, right: d.clip[2].ceil() as i32, bottom: d.clip[3].ceil() as i32 },
                    default_color: Color::rgba(c[0], c[1], c[2], c[3]),
                    custom_glyphs: &[],
                })
            });
            self.prepared[n] = self.renderers[n].prepare(device, queue, &mut self.fonts, &mut self.atlas, &self.viewport, areas, &mut self.swash).is_ok() && !layer.is_empty();
        }
    }

    pub(crate) fn draw(&self, pass: &mut wgpu::RenderPass<'_>, layer: usize) {
        if self.prepared[layer] {
            let _ = self.renderers[layer].render(&self.atlas, &self.viewport, pass);
        }
    }

    /// After the frame: glyphs no longer used can leave the atlas.
    pub(crate) fn trim(&mut self) {
        self.atlas.trim();
    }
}

/// The face Han text is set in, one font for the whole string. cosmic-text's own fallback took Yu Gothic Medium
/// over YaHei Bold for a semibold « 简体中文 » and set 简 (not in Yu Gothic) in YaHei: two fonts in one word.
fn han_family(locale: &str) -> &'static str {
    if locale == "ja" { "Yu Gothic" } else { "Microsoft YaHei" }
}

fn has_han(text: &str) -> bool {
    text.chars().any(|c| matches!(c as u32, 0x3400..=0x4DBF | 0x4E00..=0x9FFF | 0xF900..=0xFAFF | 0x20000..=0x2FA1F))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn han_text_is_set_in_one_face() {
        let (db, _) = load_font_db();
        if !db.faces().any(|f| f.families.iter().any(|(n, _)| n == "Microsoft YaHei")) {
            return; // No CJK fonts on this machine.
        }
        let mut fonts = FontSystem::new_with_locale_and_db("en".to_string(), db);
        for text in ["简体中文", "日本語", "2026年12月6日"] {
            assert!(has_han(text));
            let mut b = Buffer::new(&mut fonts, Metrics::new(14.0, 18.0));
            b.set_text(text, &Attrs::new().family(Family::Name(han_family("en"))).weight(Weight(600)), Shaping::Advanced, None);
            b.shape_until_scroll(&mut fonts, false);
            // Every Han character in one weight of one font (digits may come from Segoe UI, as in a browser).
            let ids: Vec<_> = b.layout_runs().flat_map(|r| r.glyphs.iter().filter(|g| has_han(&text[g.start..g.end])).map(|g| g.font_id)).collect();
            let looks: std::collections::HashSet<_> = ids.iter().map(|&id| fonts.db().face(id).map(|f| (f.families[0].0.clone(), f.weight))).collect();
            assert_eq!(looks.len(), 1, "{text}: {looks:?}");
        }
        assert!(!has_han("Welcome to Lucent") && !has_han("العربية") && !has_han("한국어"));
    }

    #[test]
    fn borrowed_key_lookup_matches_owned_key() {
        let style = TextStyle { size: 13.0, weight: 500, icons: false };
        let mut map = HashMap::new();
        map.insert(Key::of("12:34", style), 42u32);
        let lookup = key_ref("12:34", style);
        assert_eq!(map.get(&lookup as &dyn KeyLookup), Some(&42));
        let miss = key_ref("12:35", style);
        assert_eq!(map.get(&miss as &dyn KeyLookup), None);
    }
}


#[cfg(test)]
mod inter_face {
    #[test]
    fn every_font_offered_is_the_one_drawn() {
        use super::*;
        for family in FONTS.into_iter().skip(1) {
            let (mut db, _) = load_font_db();
            if load_family(&mut db, family) != family {
                continue; // Not on this machine.
            }
            let mut fonts = FontSystem::new_with_locale_and_db("en".to_string(), db);
            for weight in [400, 500, 600, 700] {
                let mut b = Buffer::new(&mut fonts, Metrics::new(14.0, 18.0));
                b.set_text("Music 12:30", &Attrs::new().family(Family::Name(family)).weight(family_weight(family, weight)), Shaping::Advanced, None);
                b.shape_until_scroll(&mut fonts, false);
                for g in b.layout_runs().flat_map(|r| r.glyphs.iter()) {
                    assert_eq!(fonts.db().face(g.font_id).expect("face").families[0].0, family, "{family} {weight}");
                }
            }
        }
    }

    #[test]
    fn the_embedded_inter_is_found_by_its_family_name() {
        let (db, _) = super::load_font_db();
        assert!(db.faces().any(|f| f.families.iter().any(|(n, _)| n == super::INTER)));
    }
}
