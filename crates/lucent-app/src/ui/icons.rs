//! App icons and the Start button picture, decoded to premultiplied RGBA8 for `lucent_render`.
//!
//! Icons: lucent-core's PNG (HICON / shell image, its own disk + LRU caches) -> fitted into a 64 px square ->
//! premultiplied -> a 2x2 box-filtered mip chain, one layer of the renderer's icon array. Layers are handed out
//! least-recently-used once all 64 are taken.

use std::collections::{HashMap, HashSet};
use std::io::Cursor;
use std::time::Duration;

use image::imageops::FilterType;
use image::{AnimationDecoder, RgbaImage};
use lucent_render::{ICON_LAYERS, ICON_MIPS, ICON_SIZE, PICTURE_LAYERS, PICTURE_MIPS, PICTURE_SIZE};

/// Straight -> premultiplied alpha, in place.
pub fn premultiply(img: &mut RgbaImage) {
    for p in img.pixels_mut() {
        let a = p[3] as u32;
        for c in 0..3 {
            p[c] = ((p[c] as u32 * a + 127) / 255) as u8;
        }
    }
}

/// Lanczos rings: a premultiplied channel can overshoot its alpha, which blends as a bright fringe.
fn clamp_premultiplied(img: &mut RgbaImage) {
    for p in img.pixels_mut() {
        for c in 0..3 {
            p[c] = p[c].min(p[3]);
        }
    }
}

/// Fit `img` (premultiplied) inside a `w` x `h` box, aspect kept.
fn fit(img: &RgbaImage, w: u32, h: u32, filter: FilterType) -> RgbaImage {
    let (iw, ih) = img.dimensions();
    let k = (w as f32 / iw as f32).min(h as f32 / ih as f32);
    // A box of 0 px would give `clamp` its bounds the wrong way round, and that panics.
    let (fw, fh) = (((iw as f32 * k).round() as u32).clamp(1, w.max(1)), ((ih as f32 * k).round() as u32).clamp(1, h.max(1)));
    let mut out = if (fw, fh) == (iw, ih) { img.clone() } else { image::imageops::resize(img, fw, fh, filter) };
    clamp_premultiplied(&mut out);
    out
}

/// Half size, 2x2 box filter (premultiplied in, premultiplied out).
fn half(img: &RgbaImage) -> RgbaImage {
    let (w, h) = ((img.width() / 2).max(1), (img.height() / 2).max(1));
    RgbaImage::from_fn(w, h, |x, y| {
        let mut sum = [0u32; 4];
        for (dx, dy) in [(0, 0), (1, 0), (0, 1), (1, 1)] {
            let p = img.get_pixel((2 * x + dx).min(img.width() - 1), (2 * y + dy).min(img.height() - 1));
            for c in 0..4 {
                sum[c] += p[c] as u32;
            }
        }
        image::Rgba(sum.map(|v| ((v + 2) / 4) as u8))
    })
}

/// Encoded image bytes -> the mip chain of one icon layer (`ICON_SIZE >> k` px, premultiplied RGBA8).
/// `lucide:<name>` key of a Lucide icon (`ui::lucide::ICONS`), drawn tinted with `Quad::mask`.
pub fn lucide_key(name: &str) -> String {
    format!("lucide:{name}")
}

/// A Lucide icon as one icon layer, every mip level rasterized on its own (white strokes, 2 units wide like the
/// webview's lucide-react default) so it stays crisp at 13 px as at 200 %. The colour comes from the quad (`mask`).
pub fn lucide_mips(name: &str) -> Option<Vec<Vec<u8>>> {
    use resvg::{tiny_skia, usvg};
    let body = super::lucide::ICONS.iter().find(|(n, _)| *n == name)?.1;
    let doc = format!(
        r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none" stroke="white" stroke-width="2" stroke-linecap="round" stroke-linejoin="round">{body}</svg>"#
    );
    let tree = usvg::Tree::from_str(&doc, &usvg::Options::default()).ok()?;
    (0..lucent_render::ICON_MIPS)
        .map(|k| {
            let n = (lucent_render::ICON_SIZE >> k).max(1);
            let mut pm = tiny_skia::Pixmap::new(n, n)?;
            resvg::render(&tree, tiny_skia::Transform::from_scale(n as f32 / 24.0, n as f32 / 24.0), &mut pm.as_mut());
            Some(pm.take())
        })
        .collect()
}

fn fit_square(img: &RgbaImage, n: u32, filter: FilterType) -> RgbaImage {
    let fitted = fit(img, n, n, filter);
    let mut level = RgbaImage::new(n, n);
    image::imageops::overlay(&mut level, &fitted, ((n - fitted.width()) / 2) as i64, ((n - fitted.height()) / 2) as i64);
    level
}

pub fn icon_mips(bytes: &[u8]) -> Option<Vec<Vec<u8>>> {
    let mut img = image::load_from_memory(bytes).ok()?.to_rgba8();
    if img.width() == 0 || img.height() == 0 {
        return None;
    }
    // Premultiplied before filtering: transparent pixels never bleed their colour into the edge.
    premultiply(&mut img);
    let src_edge = img.width().max(img.height());
    let mut mips = Vec::with_capacity(ICON_MIPS as usize);
    let mut down: Option<RgbaImage> = None;
    for k in 0..ICON_MIPS {
        let n = (ICON_SIZE >> k).max(1);
        let level = if n > src_edge {
            // Upscaling a small source (e.g. a 16x16 or 24x24 tray icon): avoid Lanczos3 ringing.
            fit_square(&img, n, FilterType::Triangle)
        } else if let Some(prev) = down.take() {
            // Once at or below source resolution, keep the standard 2x2 box mip chain.
            half(&prev)
        } else {
            // First mip at or below source resolution: exact 1:1 copy when matching (e.g. 16x16 -> mip 16,
            // 32x32 -> mip 32), or a single Lanczos3 downscale from a larger source.
            fit_square(&img, n, FilterType::Lanczos3)
        };
        mips.push(level.as_raw().clone());
        if n <= src_edge {
            down = Some(level);
        }
    }
    Some(mips)
}

/// Read a tray PNG's longest edge from its IHDR without decoding the image on the UI thread.
pub fn png_max_edge(key: &str) -> Option<u32> {
    use base64::Engine;
    let prefix = key.strip_prefix("data:image/png;base64,")?.get(..32)?;
    let mut header = [0; 24];
    base64::engine::general_purpose::STANDARD.decode_slice(prefix, &mut header).ok()?;
    if header[..16] != *b"\x89PNG\r\n\x1a\n\x00\x00\x00\x0dIHDR" {
        return None;
    }
    let width = u32::from_be_bytes(header[16..20].try_into().ok()?);
    let height = u32::from_be_bytes(header[20..24].try_into().ok()?);
    (width > 0 && height > 0).then_some(width.max(height))
}

/// Center the square icon layer within its slot using physical pixels. The layer already
/// contains any padding needed to preserve the bitmap's aspect ratio.
pub fn native_icon_rect(r: [f32; 4], native_edge: u32, scale: f32) -> [f32; 4] {
    let side = (r[2].min(r[3]) * scale).floor().min(native_edge.min(ICON_SIZE) as f32);
    let x = ((r[0] + r[2] / 2.0) * scale - side / 2.0).round();
    let y = ((r[1] + r[3] / 2.0) * scale - side / 2.0).round();
    [x / scale, y / scale, side / scale, side / scale]
}

/// Which icon key sits in which layer of the renderer's icon array.
pub struct Layers {
    slots: HashMap<String, (u32, u64)>,
    tick: u64,
    /// Asked of the loader and not answered yet, or failed (never asked again this session).
    asked: HashSet<String>,
    cap: u32,
}

impl Default for Layers {
    fn default() -> Layers {
        Layers::with_cap(ICON_LAYERS)
    }
}

impl Layers {
    pub fn with_cap(cap: u32) -> Layers {
        Layers { slots: HashMap::new(), tick: 0, asked: HashSet::new(), cap }
    }

    /// The layer of `key`, marked as just used.
    pub fn get(&mut self, key: &str) -> Option<u32> {
        self.tick += 1;
        let tick = self.tick;
        self.slots.get_mut(key).map(|s| {
            s.1 = tick;
            s.0
        })
    }

    /// The layer of `key`, without touching its age.
    pub fn peek(&self, key: &str) -> Option<u32> {
        self.slots.get(key).map(|s| s.0)
    }

    /// True the first time a key is seen: the caller asks the loader for it.
    pub fn should_load(&mut self, key: &str) -> bool {
        !self.slots.contains_key(key) && self.asked.insert(key.to_string())
    }

    /// Do not populate unrelated windows when a shared decode completes.
    pub fn wants(&self, key: &str) -> bool {
        self.asked.contains(key) || self.slots.contains_key(key)
    }

    /// A layer for a freshly loaded `key`: a free one, else the least recently used one.
    pub fn assign(&mut self, key: &str) -> u32 {
        if let Some(layer) = self.get(key) {
            return layer;
        }
        let layer = if (self.slots.len() as u32) < self.cap {
            self.slots.len() as u32
        } else {
            let (old, (layer, _)) = self.slots.iter().min_by_key(|(_, s)| s.1).map(|(k, s)| (k.clone(), *s)).expect("full");
            self.slots.remove(&old);
            // Evicted: allowed to load again if it shows up later.
            self.asked.remove(&old);
            layer
        };
        self.slots.insert(key.to_string(), (layer, self.tick));
        layer
    }
}

/// Widget pictures (album art, image frame) in the renderer's picture array: the layer of each key and the part of
/// the layer its image covers (`u0 v0 u1 v1`, aspect kept).
pub struct Pictures {
    pub layers: Layers,
    pub boxes: HashMap<String, [f32; 4]>,
}

impl Default for Pictures {
    fn default() -> Pictures {
        Pictures { layers: Layers::with_cap(PICTURE_LAYERS), boxes: HashMap::new() }
    }
}

impl Pictures {
    pub fn peek(&self, key: &str) -> Option<(u32, [f32; 4])> {
        Some((self.layers.peek(key)?, *self.boxes.get(key)?))
    }

    pub fn assign(&mut self, key: &str, uv: [f32; 4]) -> u32 {
        let layer = self.layers.assign(key);
        // The evicted key's box goes with its layer.
        self.boxes.retain(|k, _| self.layers.slots.contains_key(k));
        self.boxes.insert(key.to_string(), uv);
        layer
    }
}

/// A picture source: `data:image/...;base64,...` (album art) or an image-frame file name (`frame-<digits>.<ext>`,
/// read from `widget_media` only).
pub fn picture_bytes(src: &str) -> Option<Vec<u8>> {
    use base64::Engine;
    match src.strip_prefix("data:") {
        Some(rest) => base64::engine::general_purpose::STANDARD.decode(rest.split_once(',')?.1.trim()).ok(),
        None => lucent_core::storage::media::read(src).map(|(b, _)| b),
    }
}

/// Encoded image (first frame) -> one picture layer: fitted inside `PICTURE_SIZE` square, aspect kept, centred;
/// returns the mips and the box it covers.
// Animated GIFs also decode every frame (`picture_frames`); animated WebP shows its first frame only.
pub fn picture_mips(bytes: &[u8]) -> Option<(Vec<Vec<u8>>, [f32; 4])> {
    picture_mips_img(image::load_from_memory(bytes).ok()?.to_rgba8())
}

/// Frames of a widget picture GIF (each as picture mips) with its display time; None for a still or a 1-frame GIF.
// shortcut: at most PICTURE_FRAMES frames (about 350 KB each, so ~34 MB); a longer GIF loops at that frame.
pub fn picture_frames(bytes: &[u8]) -> Option<Vec<(Vec<Vec<u8>>, Duration)>> {
    if !bytes.starts_with(b"GIF8") {
        return None;
    }
    let decoder = image::codecs::gif::GifDecoder::new(Cursor::new(bytes)).ok()?;
    let frames: Vec<_> = decoder
        .into_frames()
        .take(PICTURE_FRAMES)
        .filter_map(Result::ok)
        .filter_map(|f| {
            let (n, d) = f.delay().numer_denom_ms();
            let ms = if d == 0 { 100 } else { n / d };
            Some((picture_mips_img(f.into_buffer())?.0, Duration::from_millis(if ms <= 10 { 100 } else { ms as u64 })))
        })
        .collect();
    (frames.len() > 1).then_some(frames)
}

const PICTURE_FRAMES: usize = 96;

fn picture_mips_img(mut img: RgbaImage) -> Option<(Vec<Vec<u8>>, [f32; 4])> {
    if img.width() == 0 || img.height() == 0 {
        return None;
    }
    premultiply(&mut img);
    let fitted = fit(&img, PICTURE_SIZE, PICTURE_SIZE, FilterType::Triangle);
    let (ox, oy) = ((PICTURE_SIZE - fitted.width()) / 2, (PICTURE_SIZE - fitted.height()) / 2);
    let mut level = RgbaImage::new(PICTURE_SIZE, PICTURE_SIZE);
    image::imageops::overlay(&mut level, &fitted, ox as i64, oy as i64);
    let s = PICTURE_SIZE as f32;
    let uv = [ox as f32 / s, oy as f32 / s, (ox + fitted.width()) as f32 / s, (oy + fitted.height()) as f32 / s];
    let mut mips = Vec::with_capacity(PICTURE_MIPS as usize);
    for _ in 0..PICTURE_MIPS {
        let next = half(&level);
        mips.push(level.into_raw());
        level = next;
    }
    Some((mips, uv))
}

/// The Start button picture: premultiplied RGBA8 frames, with each frame's display time (one frame = still).
#[derive(Clone)]
pub struct Media {
    pub w: u32,
    pub h: u32,
    pub frames: Vec<(Vec<u8>, Duration)>,
}

/// More frames than this are dropped (a long GIF at the button's size is still a few MB).
const MAX_FRAMES: usize = 400;

/// PNG / JPG / WebP (first frame) or an animated GIF, scaled to at most `max_h` px tall.
pub fn load_media(bytes: &[u8], max_h: u32) -> Option<Media> {
    let scale = |mut img: RgbaImage| {
        premultiply(&mut img);
        let h = img.height().min(max_h).max(1);
        let w = ((img.width() as f32 * h as f32 / img.height().max(1) as f32).round() as u32).max(1);
        fit(&img, w, h, FilterType::Triangle)
    };
    let frames: Vec<(RgbaImage, Duration)> = if bytes.starts_with(b"GIF8") {
        let decoder = image::codecs::gif::GifDecoder::new(Cursor::new(bytes)).ok()?;
        decoder
            .into_frames()
            .take(MAX_FRAMES)
            .filter_map(Result::ok)
            .map(|f| {
                let (n, d) = f.delay().numer_denom_ms();
                // Browsers show a 0 / 10 ms GIF delay as 100 ms.
                let ms = if d == 0 { 100 } else { n / d };
                (scale(f.into_buffer()), Duration::from_millis(if ms <= 10 { 100 } else { ms as u64 }))
            })
            .collect()
    } else {
        vec![(scale(image::load_from_memory(bytes).ok()?.to_rgba8()), Duration::ZERO)]
    };
    let (w, h) = frames.first()?.0.dimensions();
    Some(Media { w, h, frames: frames.into_iter().filter(|(f, _)| f.dimensions() == (w, h)).map(|(f, d)| (f.into_raw(), d)).collect() })
}

/// « Ambiance Musique »: three colours of a cover, most present first (linear 0..1 sRGB). Pixels are binned by hue
/// (12 bins) weighted by saturation x value, so a vivid accent beats a large grey area; a grey cover gives its mean.
pub fn cover_palette(image: &image::DynamicImage) -> Option<[[f32; 3]; 3]> {
    let img = image.thumbnail(32, 32).to_rgb8();
    let mut bins = [([0.0f32; 3], 0.0f32); 12];
    let (mut mean, mut n) = ([0.0f32; 3], 0.0f32);
    for px in img.pixels() {
        let [r, g, b] = px.0.map(|c| c as f32 / 255.0);
        let (max, min) = (r.max(g).max(b), r.min(g).min(b));
        mean = [mean[0] + r, mean[1] + g, mean[2] + b];
        n += 1.0;
        let sat = if max > 0.0 { (max - min) / max } else { 0.0 };
        let w = sat * max;
        if w < 0.08 {
            continue;
        }
        let d = max - min;
        let hue = if max == r { ((g - b) / d).rem_euclid(6.0) } else if max == g { (b - r) / d + 2.0 } else { (r - g) / d + 4.0 };
        let bin = &mut bins[((hue * 2.0) as usize).min(11)];
        bin.0 = [bin.0[0] + r * w, bin.0[1] + g * w, bin.0[2] + b * w];
        bin.1 += w;
    }
    if n == 0.0 {
        return None;
    }
    let mean = mean.map(|c| c / n);
    let mut ranked: Vec<[f32; 3]> = {
        let mut b: Vec<_> = bins.iter().filter(|b| b.1 > 0.0).collect();
        b.sort_by(|a, c| c.1.total_cmp(&a.1));
        b.iter().map(|(sum, w)| sum.map(|c| c / w)).collect()
    };
    while ranked.len() < 3 {
        ranked.push(ranked.first().copied().unwrap_or(mean));
    }
    Some([ranked[0], ranked[1], ranked[2]])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tray_icon_cap_uses_the_source_bitmap_at_the_monitors_dpi() {
        use base64::Engine;
        let url = format!("data:image/png;base64,{}", base64::engine::general_purpose::STANDARD.encode(png(16, 12, [12, 34, 56, 255])));
        let native = png_max_edge(&url).unwrap();
        assert_eq!(native, 16);
        assert_eq!(png_max_edge("data:image/png;base64,a"), None);
        assert_eq!(native_icon_rect([0.0, 0.0, 22.0, 22.0], native, 1.0), [3.0, 3.0, 16.0, 16.0]);
        let hi_dpi = native_icon_rect([0.0, 0.0, 22.0, 22.0], native, 1.5);
        assert_eq!(hi_dpi.map(|v| v * 1.5), [9.0, 9.0, 16.0, 16.0]);
        assert_eq!(native_icon_rect([0.0, 0.0, 22.0, 22.0], 32, 1.0), [0.0, 0.0, 22.0, 22.0]);
        assert_eq!(native_icon_rect([0.0, 0.0, 40.0, 40.0], 256, 2.0), [4.0, 4.0, 32.0, 32.0]);
    }

    #[test]
    fn a_cover_palette_puts_its_vivid_colour_first() {
        // Mostly grey with a red band: red leads, grey never wins over a colour.
        let mut img = RgbaImage::from_pixel(40, 40, image::Rgba([128, 128, 128, 255]));
        for y in 0..10 {
            for x in 0..40 {
                img.put_pixel(x, y, image::Rgba([220, 30, 30, 255]));
            }
        }
        let mut bytes = Vec::new();
        img.write_to(&mut Cursor::new(&mut bytes), image::ImageFormat::Png).unwrap();
        let p = cover_palette(&image::load_from_memory(&bytes).unwrap()).expect("palette");
        assert!(p[0][0] > 0.7 && p[0][1] < 0.3, "{p:?}");
        // All grey: the mean colour three times.
        let grey = cover_palette(&image::load_from_memory(&png(8, 8, [100, 100, 100, 255])).unwrap()).expect("palette");
        assert!((grey[0][0] - 100.0 / 255.0).abs() < 0.02 && grey[0] == grey[2]);
    }

    fn png(w: u32, h: u32, px: [u8; 4]) -> Vec<u8> {
        let mut out = Vec::new();
        RgbaImage::from_pixel(w, h, image::Rgba(px)).write_to(&mut Cursor::new(&mut out), image::ImageFormat::Png).unwrap();
        out
    }

    #[test]
    fn icons_become_a_premultiplied_mip_chain() {
        // Half-transparent red, 32x16: fitted to 64x32 in the middle of the square.
        let mips = icon_mips(&png(32, 16, [255, 0, 0, 128])).expect("decoded");
        assert_eq!(mips.len(), ICON_MIPS as usize);
        for (k, m) in mips.iter().enumerate() {
            let edge = (ICON_SIZE >> k).max(1) as usize;
            assert_eq!(m.len(), edge * edge * 4);
        }
        let at = |x: usize, y: usize| &mips[0][(y * 64 + x) * 4..(y * 64 + x) * 4 + 4];
        assert_eq!(at(32, 32), [128, 0, 0, 128], "premultiplied");
        assert_eq!(at(32, 4), [0, 0, 0, 0], "letterboxed");
        // The 1 px level averages the whole square: half of it is covered.
        assert_eq!(mips[6], [64, 0, 0, 64]);
        assert!(icon_mips(b"not an image").is_none());
    }

    #[test]
    fn small_16px_icons_keep_exact_pixels_in_their_native_mip_without_ringing() {
        // 16x16 checkerboard of sharp opaque pixels (like a 16x16 tray icon with digits): mip 2 (16x16) must hold the
        // exact 1:1 pixels rather than an upscaled-then-box-filtered blur.
        let mut img = RgbaImage::new(16, 16);
        for y in 0..16 {
            for x in 0..16 {
                let c = if (x + y) % 2 == 0 { [0, 220, 80, 255] } else { [20, 20, 20, 255] };
                img.put_pixel(x, y, image::Rgba(c));
            }
        }
        let mut bytes = Vec::new();
        img.write_to(&mut Cursor::new(&mut bytes), image::ImageFormat::Png).unwrap();
        let mips = icon_mips(&bytes).expect("decoded");
        assert_eq!(mips[2], img.into_raw(), "mip 16 keeps exact 1:1 pixels of a 16x16 tray icon");
    }

    #[test]
    fn repeated_uploads_keep_the_same_layer_and_do_not_evict_a_neighbour() {
        let mut layers = Layers::with_cap(2);
        assert!(layers.should_load("requested"));
        assert!(layers.wants("requested"));
        assert!(!layers.wants("unrelated"));
        let a = layers.assign("requested");
        assert_eq!(layers.assign("requested"), a);
        let b = layers.assign("neighbour");
        assert_ne!(a, b);
        assert_eq!(layers.assign("requested"), a);
        assert_eq!(layers.peek("neighbour"), Some(b));
        assert_eq!(layers.assign("new"), b);
        assert!(!layers.wants("neighbour"));
    }

    #[test]
    fn layers_are_reused_least_recently_used_first() {
        let mut l = Layers::default();
        assert!(l.should_load("a") && !l.should_load("a"));
        for i in 0..ICON_LAYERS {
            assert_eq!(l.assign(&format!("k{i}")), i);
        }
        l.get("k0");
        // k1 is now the oldest: its layer goes to the newcomer, and k1 may be loaded again.
        assert_eq!(l.assign("new"), 1);
        assert!(l.get("k1").is_none() && l.should_load("k1"));
        assert_eq!(l.get("k0"), Some(0));
    }

    #[test]
    fn pictures_keep_their_aspect_and_sources_are_checked() {
        let (mips, uv) = picture_mips(&png(40, 20, [0, 0, 255, 255])).expect("decoded");
        assert_eq!(mips.len(), PICTURE_MIPS as usize);
        assert_eq!(uv, [0.0, 0.25, 1.0, 0.75]);
        use base64::Engine;
        let url = format!("data:image/png;base64,{}", base64::engine::general_purpose::STANDARD.encode(png(2, 2, [1, 2, 3, 255])));
        assert!(picture_bytes(&url).is_some_and(|b| picture_mips(&b).is_some()));
        assert!(picture_bytes("../lucent.db").is_none());
        let mut p = Pictures::default();
        for i in 0..PICTURE_LAYERS + 1 {
            p.assign(&format!("p{i}"), [0.0, 0.0, 1.0, 1.0]);
        }
        assert_eq!(p.boxes.len(), PICTURE_LAYERS as usize, "an evicted picture drops its box");
    }

    #[test]
    fn a_still_picture_is_one_frame_at_most_max_h_tall() {
        let m = load_media(&png(400, 200, [10, 20, 30, 255]), 64).expect("decoded");
        assert_eq!((m.w, m.h, m.frames.len()), (128, 64, 1));
        assert_eq!(&m.frames[0].0[..4], [10, 20, 30, 255]);
    }
}
