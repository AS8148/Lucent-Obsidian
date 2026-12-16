//! Theme colours and size presets, ported from src/engine/ThemeEngine.ts (`THEMES`, `matte`, `SIZES`,
//! `GLASS_TINTS`). Colours are straight sRGB (gamma) with alpha, like the CSS values they come from.

use lucent_render::Rgba;

pub const fn rgba(r: u8, g: u8, b: u8, a: f32) -> Rgba {
    [r as f32 / 255.0, g as f32 / 255.0, b as f32 / 255.0, a]
}

/// `#rgb` / `#rrggbb`; None for anything else.
pub fn hex(s: &str) -> Option<Rgba> {
    let h = s.strip_prefix('#')?;
    let v = |i: usize, n: usize| u8::from_str_radix(h.get(i..i + n)?, 16).ok();
    match h.len() {
        3 => Some(rgba(v(0, 1)? * 17, v(1, 1)? * 17, v(2, 1)? * 17, 1.0)),
        6 => Some(rgba(v(0, 2)?, v(2, 2)?, v(4, 2)?, 1.0)),
        _ => None,
    }
}

fn to_linear(c: f32) -> f32 {
    if c <= 0.04045 { c / 12.92 } else { ((c + 0.055) / 1.055).powf(2.4) }
}

fn to_gamma(c: f32) -> f32 {
    let c = c.clamp(0.0, 1.0);
    if c <= 0.0031308 { 12.92 * c } else { 1.055 * c.powf(1.0 / 2.4) - 0.055 }
}

/// sRGB -> OKLab (Björn Ottosson's matrices, as CSS Color 4).
pub fn oklab(c: Rgba) -> [f32; 3] {
    let [r, g, b] = [to_linear(c[0]), to_linear(c[1]), to_linear(c[2])];
    let l = (0.412_221_46 * r + 0.536_332_55 * g + 0.051_445_995 * b).cbrt();
    let m = (0.211_903_5 * r + 0.680_699_5 * g + 0.107_396_96 * b).cbrt();
    let s = (0.088_302_46 * r + 0.281_718_85 * g + 0.629_978_7 * b).cbrt();
    [
        0.210_454_26 * l + 0.793_617_8 * m - 0.004_072_047 * s,
        1.977_998_5 * l - 2.428_592_2 * m + 0.450_593_7 * s,
        0.025_904_037 * l + 0.782_771_77 * m - 0.808_675_77 * s,
    ]
}

pub fn from_oklab([l, a, b]: [f32; 3], alpha: f32) -> Rgba {
    let l_ = (l + 0.396_337_78 * a + 0.215_803_76 * b).powi(3);
    let m_ = (l - 0.105_561_346 * a - 0.063_854_17 * b).powi(3);
    let s_ = (l - 0.089_484_18 * a - 1.291_485_5 * b).powi(3);
    [
        to_gamma(4.076_741_7 * l_ - 3.307_711_6 * m_ + 0.230_969_94 * s_),
        to_gamma(-1.268_438 * l_ + 2.609_757_4 * m_ - 0.341_319_38 * s_),
        to_gamma(-0.004_196_086 * l_ - 0.703_418_6 * m_ + 1.707_614_7 * s_),
        alpha,
    ]
}

/// CSS `oklch(L C H / a)` with L in 0..1.
pub fn oklch(l: f32, c: f32, h: f32, a: f32) -> Rgba {
    let h = h.to_radians();
    from_oklab([l, c * h.cos(), c * h.sin()], a)
}

/// CSS `color-mix(in oklch, a, b t)`: `t` of `b`. An achromatic side takes the other's hue (CSS « missing » hue).
pub fn mix_oklch(a: Rgba, b: Rgba, t: f32) -> Rgba {
    let lch = |c: Rgba| {
        let [l, x, y] = oklab(c);
        (l, x.hypot(y), y.atan2(x))
    };
    let ((la, ca, ha), (lb, cb, hb)) = (lch(a), lch(b));
    let (ha, hb) = match (ca < 1e-4, cb < 1e-4) {
        (true, false) => (hb, hb),
        (false, true) => (ha, ha),
        _ => (ha, hb),
    };
    let mut dh = hb - ha;
    if dh > std::f32::consts::PI {
        dh -= std::f32::consts::TAU;
    } else if dh < -std::f32::consts::PI {
        dh += std::f32::consts::TAU;
    }
    let (l, c, h) = (la + (lb - la) * t, ca + (cb - ca) * t, ha + dh * t);
    from_oklab([l, c * h.cos(), c * h.sin()], a[3] + (b[3] - a[3]) * t)
}

/// The same colour, OKLab lightness moved by `dl` (`ICON_TILE_BACKGROUND`: the tile's diagonal light).
pub fn lighten(c: Rgba, dl: f32) -> Rgba {
    let [l, a, b] = oklab(c);
    from_oklab([l + dl, a, b], c[3])
}

/// Text on a fill of the user's accent: white, or dark once the fill is too light for it (a white accent).
pub fn ink_on(fill: Rgba) -> Rgba {
    if 0.2126 * fill[0] + 0.7152 * fill[1] + 0.0722 * fill[2] > 0.72 { [0.07, 0.07, 0.075, 1.0] } else { [1.0; 4] }
}

pub fn with_alpha(c: Rgba, a: f32) -> Rgba {
    [c[0], c[1], c[2], c[3] * a]
}

/// Blend a live-glass theme's bar foreground toward dark ink (`#111113`) over bright backdrops (`ink` 0..1),
/// ported from Lucent 2.x's `--glass-contrast-boost`. Leaves `menu`, `surface`, `accent`, `sheen` and `shadow`
/// untouched so dark flyouts and context menus stay readable.
pub fn adapt_glass_ink(base: &Theme, ink: f32) -> Theme {
    let t = ink.clamp(0.0, 1.0);
    if base.body != Body::Live || t <= 0.001 {
        return base.clone();
    }
    let mut out = base.clone();
    out.text = mix_oklch(base.text, rgba(0x11, 0x11, 0x13, base.text[3]), t);
    out.muted = mix_oklch(base.muted, rgba(45, 45, 52, 0.80), t);
    out.faint = mix_oklch(base.faint, rgba(45, 45, 52, 0.62), t);
    // Keep inner widget capsules airy and luminous instead of muddy dark-grey lozenges on bright glass.
    out.card = mix_oklch(base.card, rgba(255, 255, 255, 0.22), t);
    out.card_hover = mix_oklch(base.card_hover, rgba(255, 255, 255, 0.42), t);
    out.track = mix_oklch(base.track, rgba(0, 0, 0, 0.14), t);
    out.border = mix_oklch(base.border, rgba(0, 0, 0, 0.10), t);
    out
}

/// How the capsule itself is painted.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Body {
    /// Live DXGI capture refracted by the liquid glass.
    Live,
    /// The glass shader over a flat frame of the surface colour (a live theme without capture): rim and droplet, no capture.
    Solid,
    /// Painted flat in the surface colour (app-icon themes, Pure OLED Black), droplet only.
    Pure,
}

#[derive(Clone, Debug)]
pub struct Theme {
    pub id: String,
    pub body: Body,
    /// The Start button is the theme's app icon (tile + capsule) instead of the monochrome brand glyph.
    pub icon_theme: bool,
    pub surface: Rgba,
    pub border: Rgba,
    pub card: Rgba,
    pub card_hover: Rgba,
    pub text: Rgba,
    pub muted: Rgba,
    pub faint: Rgba,
    pub track: Rgba,
    pub menu: Rgba,
    /// Glossy top sheen of glass menus: alpha at the top, alpha at `sheen_at`, then 0 at the bottom.
    pub sheen: [f32; 3],
    /// Drop shadow alpha under menus and labels.
    pub shadow: f32,
    pub accent: Rgba,
}

/// A bar in the body colour of its obsidian (printed by scripts/gen_obsidian.py).
fn matte(id: &str, tile: &str, light: bool) -> Theme {
    let tile = hex(tile).expect("tile colour");
    let ink = if light { hex("#111113") } else { hex("#F5F5F7") }.expect("ink");
    let step = |pct: f32| mix_oklch(tile, if light { [0.0, 0.0, 0.0, 1.0] } else { [1.0; 4] }, pct / 100.0);
    Theme {
        id: id.into(),
        body: Body::Pure,
        icon_theme: true,
        surface: tile,
        border: [0.0; 4],
        card: step(if light { 5.0 } else { 8.0 }),
        card_hover: step(if light { 9.0 } else { 14.0 }),
        text: ink,
        muted: with_alpha(ink, 0.72),
        faint: with_alpha(ink, 0.42),
        track: if light { rgba(0, 0, 0, 0.09) } else { rgba(255, 255, 255, 0.12) },
        menu: tile,
        sheen: [0.0; 3],
        shadow: if light { 0.14 } else { 0.4 },
        accent: [0.0; 4],
    }
}

/// `THEMES[id]` (unknown ids are liquid glass, like ThemeEngine) with the user's accent.
pub fn theme(id: &str, accent: &str) -> Theme {
    let white = |a| rgba(255, 255, 255, a);
    let glass = Theme {
        id: "liquid-glass".into(),
        body: Body::Live,
        icon_theme: false,
        surface: rgba(16, 18, 24, 0.30),
        border: white(0.2),
        card: white(0.045),
        card_hover: white(0.09),
        text: rgba(0xF5, 0xF5, 0xF7, 1.0),
        muted: rgba(235, 235, 245, 0.7),
        faint: rgba(235, 235, 245, 0.4),
        track: white(0.16),
        menu: rgba(28, 30, 36, 0.8),
        sheen: [0.1, 0.02, 0.42],
        shadow: 0.3,
        accent: [0.0; 4],
    };
    let mut t = match id {
        "matte-glass" => Theme {
            id: id.into(),
            surface: rgba(14, 15, 20, 0.42),
            border: white(0.14),
            card: white(0.06),
            card_hover: white(0.12),
            text: rgba(0xF2, 0xF2, 0xF5, 1.0),
            muted: rgba(232, 232, 240, 0.66),
            faint: rgba(232, 232, 240, 0.38),
            track: white(0.13),
            menu: rgba(26, 27, 32, 0.88),
            sheen: [0.06, 0.0, 0.45],
            shadow: 0.36,
            ..glass.clone()
        },
        "beige" => matte(id, "#6C6151", false),
        "obsidian" => matte(id, "#18191D", false),
        "cobalt" => matte(id, "#192339", false),
        "purple" => matte(id, "#302438", false),
        "teal" => matte(id, "#152B2A", false),
        "frost" => matte(id, "#C6C8CB", true),
        "rose" => matte(id, "#532B32", false),
        "orange" => matte(id, "#8E4115", false),
        "cerulean" => matte(id, "#1D445B", false),
        // The themes from before the stones (Lucent 2.x), in the tones of their own Start capsules.
        "old-beige" => Theme {
            border: rgba(60, 40, 20, 0.09),
            card: oklch(0.886, 0.017, 70.0, 1.0),
            card_hover: oklch(0.855, 0.02, 70.0, 1.0),
            text: rgba(0x1d, 0x18, 0x13, 1.0),
            muted: rgba(70, 55, 40, 0.72),
            faint: rgba(70, 55, 40, 0.42),
            track: rgba(60, 40, 20, 0.09),
            ..matte(id, "#F0EBE4", true)
        },
        "old-obsidian" => matte(id, "#101010", false),
        "old-cobalt" => matte(id, "#18368C", false),
        "old-purple" => matte(id, "#421569", false),
        "old-teal" => matte(id, "#0B635B", false),
        "old-frost" => matte(id, "#E7E7E7", true),
        "old-rose" => matte(id, "#B93F61", true),
        "old-orange" => matte(id, "#D05819", true),
        "old-cerulean" => matte(id, "#00769B", false),
        "black" => Theme {
            id: id.into(),
            body: Body::Pure,
            icon_theme: true,
            surface: [0.0, 0.0, 0.0, 1.0],
            border: [0.0; 4],
            card: [0.0, 0.0, 0.0, 1.0],
            card_hover: white(0.12),
            text: rgba(0xF4, 0xF4, 0xF5, 1.0),
            muted: rgba(228, 228, 231, 0.6),
            faint: rgba(228, 228, 231, 0.32),
            track: white(0.12),
            menu: [0.0, 0.0, 0.0, 1.0],
            sheen: [0.0; 3],
            shadow: 0.0,
            ..glass.clone()
        },
        // « Transparent »: no fill, the shader's hollow branch draws a 1 px white hairline (`Look.hollow`).
        // shortcut: widget cards keep the flyout's faint 6 % fill on the bar too; index.css drops it there.
        "transparent" => Theme {
            id: id.into(),
            body: Body::Pure,
            surface: [0.0; 4],
            border: white(0.18),
            card: white(0.06),
            card_hover: white(0.1),
            text: [1.0; 4],
            muted: white(0.82),
            faint: white(0.55),
            track: white(0.28),
            menu: rgba(24, 26, 32, 0.86),
            shadow: 0.0,
            ..glass.clone()
        },
        _ => glass,
    };
    t.accent = hex(accent).unwrap_or(rgba(0x0A, 0x84, 0xFF, 1.0));
    t
}

/// Size preset tokens (`SIZES`), CSS px.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Size {
    pub height: f32,
    pub padding: f32,
    pub pad_x: f32,
    pub gap: f32,
    pub icon: f32,
    pub font: f32,
    pub small: f32,
    /// Room added around the content by the bar's top rim (`size` « H/E »): taller bar, same tiles.
    pub extra: f32,
}

pub fn size(id: &str) -> Size {
    if let Some((scale, extra)) = id.split_once('/') {
        let e = extra.parse::<f32>().unwrap_or(0.0).clamp(0.0, lucent_core::storage::settings::MAX_BAR_EXTRA as f32);
        let b = size(scale);
        return Size { height: b.height + e, padding: b.padding + e / 2.0, extra: e, ..b };
    }
    // A height dragged by hand: the medium preset scaled, so icons, text and gaps all grow with it.
    if let Ok(h) = id.parse::<f32>() {
        use lucent_core::storage::settings::{MAX_BAR_HEIGHT, MIN_BAR_HEIGHT};
        let h = h.clamp(MIN_BAR_HEIGHT as f32, MAX_BAR_HEIGHT as f32);
        let m = size("medium");
        let k = h / m.height;
        return Size { height: h, padding: m.padding * k, pad_x: m.pad_x * k, gap: m.gap * k, icon: m.icon * k, font: m.font * k, small: m.small * k, extra: 0.0 };
    }
    let (height, padding, pad_x, gap, icon, font, small) = match id {
        "xs" => (34.0, 3.0, 6.0, 4.0, 20.0, 11.0, 9.0),
        "compact" => (40.0, 4.0, 8.0, 5.0, 24.0, 12.0, 10.0),
        "large" => (58.0, 6.0, 12.0, 7.0, 36.0, 14.0, 12.0),
        _ => (48.0, 5.0, 10.0, 6.0, 30.0, 13.0, 11.0),
    };
    Size { height, padding, pad_x, gap, icon, font, small, extra: 0.0 }
}

/// `GLASS_TINTS[tint]` as three sRGB colours; None for « clear ».
pub fn tint_palette(tint: &str) -> Option<[[f32; 3]; 3]> {
    let p: [(f32, f32, f32); 3] = match tint {
        "azure" => [(0.62, 0.19, 250.0), (0.54, 0.21, 262.0), (0.70, 0.15, 228.0)],
        "violet" => [(0.56, 0.25, 295.0), (0.48, 0.26, 288.0), (0.64, 0.22, 315.0)],
        "mint" => [(0.70, 0.17, 162.0), (0.60, 0.16, 168.0), (0.76, 0.14, 150.0)],
        "smoke" => [(0.40, 0.02, 260.0), (0.24, 0.015, 260.0), (0.32, 0.02, 255.0)],
        "rose" => [(0.66, 0.17, 2.0), (0.58, 0.19, 355.0), (0.72, 0.13, 15.0)],
        "amber" => [(0.74, 0.15, 75.0), (0.64, 0.16, 60.0), (0.80, 0.12, 90.0)],
        "ocean" => [(0.52, 0.12, 215.0), (0.42, 0.11, 230.0), (0.62, 0.10, 200.0)],
        _ => return None,
    };
    Some(p.map(|(l, c, h)| {
        let [r, g, b, _] = oklch(l, c, h, 1.0);
        [r, g, b]
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn close(a: Rgba, b: Rgba) -> bool {
        a.iter().zip(b).all(|(x, y)| (x - y).abs() < 2.5 / 255.0)
    }

    #[test]
    fn oklab_round_trips_and_matches_css() {
        for c in [hex("#F0EBE4").unwrap(), hex("#233C96").unwrap(), [0.0, 0.0, 0.0, 1.0], [1.0; 4]] {
            assert!(close(from_oklab(oklab(c), c[3]), c), "{c:?}");
        }
        // CSS Color 4 reference: sRGB red is oklab(62.796% 0.22486 0.12585); white is L 1, no chroma.
        let [l, a, b] = oklab([1.0, 0.0, 0.0, 1.0]);
        assert!((l - 0.627_96).abs() < 1e-3 && (a - 0.224_86).abs() < 1e-3 && (b - 0.125_85).abs() < 1e-3);
        let [l, a, b] = oklab([1.0; 4]);
        assert!((l - 1.0).abs() < 1e-3 && a.abs() < 1e-3 && b.abs() < 1e-3);
        // Mixing toward black keeps the hue and drops lightness and chroma.
        let darker = mix_oklch(hex("#E46731").unwrap(), [0.0, 0.0, 0.0, 1.0], 0.5);
        let ([l0, a0, b0], [l1, a1, b1]) = (oklab(hex("#E46731").unwrap()), oklab(darker));
        assert!((l1 - l0 / 2.0).abs() < 0.01 && (b1.atan2(a1) - b0.atan2(a0)).abs() < 0.01);
    }

    #[test]
    fn themes_and_sizes_follow_the_typescript_tables() {
        let t = theme("cobalt", "#FF0000");
        assert_eq!((t.body, t.icon_theme), (Body::Pure, true));
        assert_eq!(t.accent, [1.0, 0.0, 0.0, 1.0]);
        assert_eq!(theme("nope", "bad").id, "liquid-glass");
        assert_eq!(size("medium").height, 48.0);
        assert_eq!(size("large").icon, 36.0);
        // A dragged height scales every token; out-of-range ones are clamped.
        assert_eq!(size("96").icon, 60.0);
        assert_eq!(size("5").height, 30.0);
        // Room from the top rim: taller bar, same tile.
        let (a, b) = (size("medium"), size("medium/20"));
        assert_eq!((b.height, b.height - 2.0 * b.padding), (68.0, a.height - 2.0 * a.padding));
        assert!(tint_palette("clear").is_none() && tint_palette("ocean").is_some());

        // Adaptive glass ink flips live glass foreground to dark ink while preserving dark menu surfaces.
        let glass = theme("liquid-glass", "#0A84FF");
        let dark_ink = adapt_glass_ink(&glass, 1.0);
        assert!(dark_ink.text[0] < 0.1 && dark_ink.text[1] < 0.1 && dark_ink.text[2] < 0.1);
        assert_eq!(dark_ink.menu, glass.menu);
        assert_eq!(adapt_glass_ink(&theme("cobalt", "#0A84FF"), 1.0).text, theme("cobalt", "#0A84FF").text);
    }
}
