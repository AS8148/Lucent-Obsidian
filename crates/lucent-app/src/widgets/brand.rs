//! Provider glyphs (`BrandGlyph` in components/ui.tsx: Lucent's own simple marks on a coloured tile) and the strokes
//! they and the charts are drawn with. Quads have no rotation, so a stroke is a row of overlapping round dots.

use lucent_render::{Quad, Rgba};

use super::ui::{Ui, glyph};
use crate::ui::paint::Align;
use crate::ui::theme::rgba;

/// A round-capped line from `a` to `b`, `w` px wide.
pub fn stroke(ui: &mut Ui, a: (f32, f32), b: (f32, f32), w: f32, color: Rgba) {
    let (dx, dy) = (b.0 - a.0, b.1 - a.1);
    let len = (dx * dx + dy * dy).sqrt();
    let step = (w * 0.45).max(0.6);
    let n = (len / step).ceil().max(1.0) as usize;
    for i in 0..=n {
        let t = i as f32 / n as f32;
        let (x, y) = (a.0 + dx * t, a.1 + dy * t);
        ui.quad(Quad::new(x - w / 2.0, y - w / 2.0, w, w, color).radius(w / 2.0));
    }
}

/// A polyline through `pts` (one stroke per segment).
pub fn polyline(ui: &mut Ui, pts: &[(f32, f32)], w: f32, color: Rgba) {
    for s in pts.windows(2) {
        stroke(ui, s[0], s[1], w, color);
    }
}

/// An arc of the circle `c`, `r` from `a0` to `a1` (degrees, clockwise from 12 o'clock).
pub fn arc(ui: &mut Ui, c: (f32, f32), r: f32, a0: f32, a1: f32, w: f32, color: Rgba) {
    let n = (((a1 - a0).abs().to_radians() * r) / (w * 0.45).max(0.6)).ceil().max(1.0) as usize;
    for i in 0..=n {
        let a = (a0 + (a1 - a0) * i as f32 / n as f32).to_radians();
        let (x, y) = (c.0 + r * a.sin(), c.1 - r * a.cos());
        ui.quad(Quad::new(x - w / 2.0, y - w / 2.0, w, w, color).radius(w / 2.0));
    }
}

/// `Ring`: a track circle and the share `pct` (0..100) of it from 12 o'clock, clockwise.
pub fn ring(ui: &mut Ui, c: (f32, f32), size: f32, stroke_w: f32, pct: f32, color: Rgba) {
    let r = (size - stroke_w) / 2.0;
    let track = ui.t().track;
    ui.quad(Quad::new(c.0 - r - stroke_w / 2.0, c.1 - r - stroke_w / 2.0, 2.0 * r + stroke_w, 2.0 * r + stroke_w, [0.0; 4]).radius(r + stroke_w / 2.0).border(stroke_w, track));
    let v = pct.clamp(0.0, 100.0) / 100.0;
    if v > 0.0 {
        arc(ui, c, r, 0.0, 360.0 * v, stroke_w, color);
    }
}

fn tile(ui: &mut Ui, x: f32, y: f32, s: f32, bg: Rgba) {
    ui.quad(Quad::new(x, y, s, s, bg).radius(7.0 * s / 22.0));
}

fn letter(ui: &mut Ui, x: f32, y: f32, s: f32, bg: Rgba, l: &str, ink: Rgba) {
    tile(ui, x, y, s, bg);
    ui.label_ltr(l, s * 0.56, 800, x, s, y + s / 2.0, Align::Center, ink);
}

/// Provider tiles drawn from their SVG artwork (`svg`); the rest are letter / glyph tiles.
const SVG_IDS: [&str; 15] = ["claude", "gemini", "chatgpt", "grok", "deepseek", "glm", "stripe", "dodo", "x", "gmail", "youtube", "instagram", "tiktok", "github", "leetcode"];

/// The provider's tile at `(x, y)`, `s` px square: the rasterized SVG once its icon layer is loaded, the quad
/// drawing below until then (first frame) and for the letter tiles.
pub fn brand(ui: &mut Ui, id: &str, x: f32, y: f32, s: f32) {
    if SVG_IDS.contains(&id) && ui.loaded_icon(&icon_key(id), [x, y, s, s]) {
        return;
    }
    let white = [1.0; 4];
    let k = s / 24.0 * 0.64;
    // Inner 24-unit artboard centred on the tile, like the SVG viewBox.
    let o = (x + s / 2.0 - 12.0 * k, y + s / 2.0 - 12.0 * k);
    let p = |u: f32, v: f32| (o.0 + u * k, o.1 + v * k);
    let c = (x + s / 2.0, y + s / 2.0);
    match id {
        "claude" => {
            tile(ui, x, y, s, rgba(0xD9, 0x77, 0x57, 1.0));
            for i in 0..8 {
                let a = i as f32 * std::f32::consts::FRAC_PI_4;
                stroke(ui, p(12.0 + a.cos() * 3.0, 12.0 + a.sin() * 3.0), p(12.0 + a.cos() * 10.0, 12.0 + a.sin() * 10.0), 2.2 * k, white);
            }
        }
        "gemini" => {
            let (a, b, d) = (rgba(0x4F, 0x8D, 0xF7, 1.0), rgba(0x9B, 0x72, 0xF2, 1.0), rgba(0xD9, 0x65, 0x70, 1.0));
            ui.quad(Quad::new(x, y, s, s, a).radius(7.0 * s / 22.0).ramp(2.0, [0.0, 0.6, 1.0], [a, b, d]));
            // Four-point star: tapering rays.
            for (dx, dy) in [(0.0, -1.0), (1.0, 0.0), (0.0, 1.0), (-1.0, 0.0)] {
                for (t, w) in [(0.0, 4.2), (3.5, 2.6), (7.0, 1.4), (9.5, 0.8)] {
                    let q = p(12.0 + dx * t, 12.0 + dy * t);
                    let w = w * k;
                    ui.quad(Quad::new(q.0 - w / 2.0, q.1 - w / 2.0, w, w, white).radius(w / 2.0));
                }
                stroke(ui, p(12.0, 12.0), p(12.0 + dx * 10.0, 12.0 + dy * 10.0), 1.0 * k, white);
            }
        }
        "chatgpt" => {
            tile(ui, x, y, s, rgba(0x10, 0xA3, 0x7F, 1.0));
            let hex = [p(12.0, 3.0), p(19.8, 7.5), p(19.8, 16.5), p(12.0, 21.0), p(4.2, 16.5), p(4.2, 7.5), p(12.0, 3.0)];
            polyline(ui, &hex, 2.0 * k, white);
            let r = 2.6 * k;
            ui.quad(Quad::new(c.0 - r, c.1 - r, 2.0 * r, 2.0 * r, [0.0; 4]).radius(r).border(2.0 * k, white));
        }
        "antigravity" => {
            // No official mark in brandLogos.json: an arch lifting off its base, in Google blue.
            tile(ui, x, y, s, rgba(0x12, 0x16, 0x22, 1.0));
            let arch: Vec<(f32, f32)> = (0..=12).map(|i| {
                let u = i as f32 / 12.0;
                p(5.0 + 14.0 * u, 19.0 - 14.0 * (1.0 - (2.0 * u - 1.0).powi(2)))
            }).collect();
            polyline(ui, &arch, 2.4 * k, rgba(0x42, 0x85, 0xF4, 1.0));
        }
        "grok" => {
            tile(ui, x, y, s, rgba(0x11, 0x11, 0x11, 1.0));
            let r = 8.0 * k;
            ui.quad(Quad::new(c.0 - r, c.1 - r, 2.0 * r, 2.0 * r, [0.0; 4]).radius(r).border(2.2 * k, white));
            stroke(ui, p(6.0, 18.0), p(18.0, 6.0), 2.2 * k, white);
        }
        "deepseek" => {
            tile(ui, x, y, s, rgba(0x4D, 0x6B, 0xFE, 1.0));
            let wave: Vec<(f32, f32)> = (0..=12).map(|i| {
                let u = 3.0 + i as f32 * 1.5;
                p(u, 14.0 - 3.2 * ((u - 3.0) / 18.0 * std::f32::consts::TAU).sin())
            }).collect();
            polyline(ui, &wave, 2.2 * k, white);
            let (q, r) = (p(17.0, 8.0), 1.2 * k);
            ui.quad(Quad::new(q.0 - r, q.1 - r, 2.0 * r, 2.0 * r, white).radius(r));
        }
        "glm" => {
            tile(ui, x, y, s, rgba(0x1F, 0x2A, 0x44, 1.0));
            polyline(ui, &[p(6.0, 6.0), p(18.0, 6.0), p(6.0, 18.0), p(18.0, 18.0)], 2.4 * k, rgba(0x8A, 0xB4, 0xFF, 1.0));
        }
        "stripe" => letter(ui, x, y, s, rgba(0x63, 0x5B, 0xFF, 1.0), "S", white),
        "polar" => {
            tile(ui, x, y, s, rgba(0x0B, 0x0B, 0x0F, 1.0));
            let r = 8.0 * k;
            ui.quad(Quad::new(c.0 - r, c.1 - r, 2.0 * r, 2.0 * r, [0.0; 4]).radius(r).border(2.0 * k, white));
            ui.quad(Quad::new(c.0 - 3.5 * k, c.1 - r, 7.0 * k, 2.0 * r, [0.0; 4]).radius(3.5 * k).border(2.0 * k, white));
        }
        "dodo" => letter(ui, x, y, s, rgba(0xF5, 0xB1, 0x00, 1.0), "D", rgba(0x11, 0x11, 0x11, 1.0)),
        "datafast" => {
            tile(ui, x, y, s, rgba(0xE5, 0x48, 0x4D, 1.0));
            ui.glyph(glyph::BOLT, s * 0.6, c.0, c.1, white);
        }
        "gmail" => {
            tile(ui, x, y, s, white);
            let red = rgba(0xEA, 0x43, 0x35, 1.0);
            polyline(ui, &[p(5.0, 18.0), p(5.0, 7.0), p(12.0, 12.5), p(19.0, 7.0), p(19.0, 18.0)], 2.4 * k, red);
        }
        "x" => letter(ui, x, y, s, [0.0, 0.0, 0.0, 1.0], "X", white),
        "youtube" => {
            tile(ui, x, y, s, rgba(0xFF, 0x00, 0x33, 1.0));
            ui.glyph(glyph::PLAY, s * 0.5, c.0 + s * 0.03, c.1, white);
        }
        "instagram" => {
            let (a, b, d) = (rgba(0xFE, 0xDA, 0x75, 1.0), rgba(0xD6, 0x29, 0x76, 1.0), rgba(0x4F, 0x5B, 0xD5, 1.0));
            ui.quad(Quad::new(x, y, s, s, b).radius(7.0 * s / 22.0).ramp(2.0, [0.0, 0.55, 1.0], [a, b, d]));
            let w = 16.0 * k;
            ui.quad(Quad::new(c.0 - w / 2.0, c.1 - w / 2.0, w, w, [0.0; 4]).radius(5.0 * k).border(2.2 * k, white));
            let r = 3.6 * k;
            ui.quad(Quad::new(c.0 - r, c.1 - r, 2.0 * r, 2.0 * r, [0.0; 4]).radius(r).border(2.2 * k, white));
            let (q, r) = (p(17.0, 7.0), 1.0 * k);
            ui.quad(Quad::new(q.0 - r, q.1 - r, 2.0 * r, 2.0 * r, white).radius(r));
        }
        "tiktok" => {
            tile(ui, x, y, s, [0.0, 0.0, 0.0, 1.0]);
            ui.glyph(glyph::MUSIC, s * 0.55, c.0, c.1, white);
        }
        "github" => {
            tile(ui, x, y, s, rgba(0x24, 0x29, 0x2F, 1.0));
            let (q, r) = (p(12.0, 10.0), 6.0 * k);
            ui.quad(Quad::new(q.0 - r, q.1 - r, 2.0 * r, 2.0 * r, [0.0; 4]).radius(r).border(2.0 * k, white));
            stroke(ui, p(9.0, 21.0), p(9.0, 17.5), 2.0 * k, white);
            stroke(ui, p(15.0, 21.0), p(15.0, 17.5), 2.0 * k, white);
            polyline(ui, &[p(9.0, 17.5), p(6.5, 17.3), p(4.5, 15.5)], 2.0 * k, white);
        }
        "leetcode" => {
            tile(ui, x, y, s, rgba(0x1A, 0x1A, 0x1A, 1.0));
            polyline(ui, &[p(14.0, 4.0), p(7.0, 11.5), p(14.0, 19.0)], 2.4 * k, rgba(0xFF, 0xA1, 0x16, 1.0));
            stroke(ui, p(10.0, 12.0), p(19.0, 12.0), 2.4 * k, rgba(0xB3, 0xB3, 0xB3, 1.0));
        }
        "api_counter" => {
            let accent = ui.t().accent;
            tile(ui, x, y, s, accent);
            ui.glyph(glyph::PULSE, s * 0.58, c.0, c.1, white);
        }
        other => {
            let hover = ui.t().card_hover;
            let l = other.chars().next().map(|c| c.to_uppercase().to_string()).unwrap_or_default();
            let ink = ui.t().text;
            letter(ui, x, y, s, hover, &l, ink);
        }
    }
}

// ------------------------------------------------------------------ SVG artwork (ui.tsx `BrandGlyph`)

/// The tile of `id` as an SVG document on a 24-unit square: ui.tsx's `Tile` (radius 7 at 22 px) with its inner
/// 24-unit artwork scaled to 64 % and centred, exactly as the React component draws it. None for ids without an
/// official mark (Polar, DataFast, unknown ids): those stay drawn with quads.
pub fn svg(id: &str) -> Option<String> {
    // Official marks (Simple Icons / LobeHub), the same file BrandGlyph in components/ui.tsx renders.
    let logos: serde_json::Value = serde_json::from_str(include_str!("../../assets/brandLogos.json")).ok()?;
    let logo = logos.get(id)?;
    let (bg, inner) = (logo["svgBg"].as_str()?, logo["art"].as_str()?);
    // CSS `linear-gradient(135deg, …)` runs top-left -> bottom-right, `45deg` bottom-left -> top-right.
    let defs = match id {
        "gemini" => r##"<linearGradient id="bg" x1="0" y1="0" x2="1" y2="1"><stop offset="0" stop-color="#4F8DF7"/><stop offset="0.6" stop-color="#9B72F2"/><stop offset="1" stop-color="#D96570"/></linearGradient>"##,
        "instagram" => r##"<linearGradient id="bg" x1="0" y1="1" x2="1" y2="0"><stop offset="0" stop-color="#FEDA75"/><stop offset="0.3" stop-color="#FA7E1E"/><stop offset="0.6" stop-color="#D62976"/><stop offset="0.85" stop-color="#962FBF"/><stop offset="1" stop-color="#4F5BD5"/></linearGradient>"##,
        _ => "",
    };
    let r = 24.0 * 7.0 / 22.0;
    let o = 12.0 - 12.0 * 0.64;
    Some(format!(
        r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24"><defs>{defs}</defs><rect width="24" height="24" rx="{r:.3}" fill="{bg}"/><g transform="translate({o:.2} {o:.2}) scale(0.64)">{inner}</g></svg>"#
    ))
}

/// The Lucent capsule of an app-icon theme (`assets/capsules/<id>-capsule.png`, scripts/gen_obsidian.py): the Start button draws it centred over the theme's own tile, like SystemMenu.tsx.
pub fn capsule_png(theme: &str) -> Option<&'static [u8]> {
    macro_rules! png {
        ($id:literal) => {
            include_bytes!(concat!("../../assets/capsules/", $id, "-capsule.png")).as_slice()
        };
    }
    Some(match theme {
        "beige" => png!("beige"),
        "obsidian" => png!("obsidian"),
        "cobalt" => png!("cobalt"),
        "purple" => png!("purple"),
        "teal" => png!("teal"),
        "frost" => png!("frost"),
        "rose" => png!("rose"),
        "orange" => png!("orange"),
        "cerulean" => png!("cerulean"),
        "old-beige" => png!("old-beige"),
        "old-obsidian" => png!("old-obsidian"),
        "old-cobalt" => png!("old-cobalt"),
        "old-purple" => png!("old-purple"),
        "old-teal" => png!("old-teal"),
        "old-frost" => png!("old-frost"),
        "old-rose" => png!("old-rose"),
        "old-orange" => png!("old-orange"),
        "old-cerulean" => png!("old-cerulean"),
        // The glass button: the neutral capsule over the see-through tile, whose rim is a picture of its own.
        "black" | "liquid-glass" => png!("obsidian"),
        "glass-rim-0" => include_bytes!("../../assets/capsules/glass-rim-0.png"),
        "glass-rim-1" => include_bytes!("../../assets/capsules/glass-rim-1.png"),
        "glass-rim-2" => include_bytes!("../../assets/capsules/glass-rim-2.png"),
        "glass-rim-3" => include_bytes!("../../assets/capsules/glass-rim-3.png"),
        "glass-rim-4" => include_bytes!("../../assets/capsules/glass-rim-4.png"),
        _ => return None,
    })
}

/// The obsidian of an app-icon theme (`assets/stones/<id>.jpg`, one long slab): the Start button's tile. None for the old themes: a plain tile.
pub fn stone_image(theme: &str) -> Option<&'static [u8]> {
    macro_rules! jpg {
        ($id:literal) => {
            include_bytes!(concat!("../../assets/stones/", $id, ".jpg")).as_slice()
        };
    }
    Some(match theme {
        "beige" => jpg!("beige"),
        "obsidian" | "black" => jpg!("obsidian"),
        "cobalt" => jpg!("cobalt"),
        "purple" => jpg!("purple"),
        "teal" => jpg!("teal"),
        "frost" => jpg!("frost"),
        "rose" => jpg!("rose"),
        "orange" => jpg!("orange"),
        "cerulean" => jpg!("cerulean"),
        // Veins of light on nothing.
        "liquid-glass" => include_bytes!("../../assets/stones/liquid-glass.png"),
        _ => return None,
    })
}

/// `capsule_png` ids of the glass tile's rim (square, clear in the middle), corner radius 0.3 to 0.5 of its side in
/// equal steps (`RIM_RADII` in scripts/gen_obsidian.py).
pub const GLASS_RIMS: [&str; 5] = ["glass-rim-0", "glass-rim-1", "glass-rim-2", "glass-rim-3", "glass-rim-4"];

/// The icon-array key of a theme's Lucent capsule (`capsule_png`).
pub fn capsule_key(theme: &str) -> String {
    format!("lucent:{theme}")
}

/// The icon-array key of a provider tile drawn from its SVG.
pub fn icon_key(id: &str) -> String {
    format!("brand:{id}")
}

/// `brand:<id>` -> one icon layer: every mip level rasterized on its own (premultiplied RGBA8, `ICON_SIZE >> k` px),
/// so the tile stays crisp at any DPI instead of a box-filtered 64 px copy.
pub fn icon_mips(key: &str) -> Option<Vec<Vec<u8>>> {
    use resvg::{tiny_skia, usvg};
    let doc = svg(key.strip_prefix("brand:")?)?;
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_svg_tile_rasterizes_its_full_mip_chain() {
        for id in SVG_IDS {
            let mips = icon_mips(&icon_key(id)).unwrap_or_else(|| panic!("{id} did not rasterize"));
            assert_eq!(mips.len(), lucent_render::ICON_MIPS as usize, "{id}");
            let top = &mips[0];
            let n = lucent_render::ICON_SIZE as usize;
            assert_eq!(top.len(), n * n * 4, "{id}");
            // The tile centre is opaque; the very corner lies outside the rounded rect.
            let centre = (n / 2 * n + n / 2) * 4;
            assert_eq!(top[centre + 3], 255, "{id} centre");
            assert_eq!(top[3], 0, "{id} corner");
            // The artwork itself was drawn: the tile is not one flat colour.
            let first = &top[centre - 4 * n * 8..centre - 4 * n * 8 + 4];
            assert!(top.chunks(4).any(|p| p[3] == 255 && p != first), "{id} has no artwork");
        }
        for id in ["polar", "datafast", "api_counter"] {
            assert!(svg(id).is_none(), "{id} is a letter / glyph tile");
        }
    }
}
