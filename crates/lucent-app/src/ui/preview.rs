//! Window preview card (WindowPreviewCard.tsx): one item per window of the hovered app, in a row above its icon.
//! Each item is a title row (app icon, title, × close on hover) over a 200 x 120 thumbnail box: a live DWM thumbnail
//! for a shown window, the app icon and « Minimized » for a minimized one. Geometry only, CSS px in the dock window.

use lucent_core::win32::apps_enum::AppEntry;
use crate::preview_actions::{Action, Target};

pub const THUMB_W: f32 = 200.0;
pub const THUMB_H: f32 = 120.0;
pub const GAP: f32 = 6.0;
pub const CARD_PAD: f32 = 8.0;
pub const CARD_RADIUS: f32 = 22.0;
pub const ITEM_RADIUS: f32 = 14.0;
pub const ITEM_PAD: f32 = 6.0;
pub const THUMB_RADIUS: f32 = 8.0;
pub const TITLE_H: f32 = 20.0;
pub const TITLE_ICON: f32 = 14.0;
pub const TITLE_FONT: f32 = 11.5;
pub const CLOSE: f32 = 18.0;
/// Card bottom above the capsule top: the magnified icons' headroom + 6 px.
pub const LIFT: f32 = 28.0;
/// Kept this far from the window's (= the work area's) sides.
pub const MARGIN: f32 = 8.0;
/// Hover time on an icon before its card opens (s).
pub const DELAY: f32 = 0.3;
/// Live thumbnails sit this far inside their box, clear of its rounded corners.
pub const LIVE_INSET: f32 = 3.0;
const CONTROLS_H: f32 = 32.0;

pub const ITEM_W: f32 = THUMB_W + 2.0 * ITEM_PAD;
pub const ITEM_H: f32 = ITEM_PAD + TITLE_H + GAP + THUMB_H + ITEM_PAD;
pub const CARD_H: f32 = ITEM_H + 2.0 * CARD_PAD;

#[derive(Clone, Debug, PartialEq)]
pub struct Item {
    pub hwnd: i64,
    /// Title, already shortened to fit its row.
    pub title: String,
    pub minimized: bool,
    pub rect: [f32; 4],
    pub thumb: [f32; 4],
    pub close: [f32; 4],
}

#[derive(Clone, Debug, PartialEq)]
pub struct Preview {
    /// Dock id of the app.
    pub app: String,
    pub icon_key: String,
    pub rect: [f32; 4],
    /// From the card down to the icon: the pointer crosses it without closing the card.
    pub bridge: [f32; 4],
    /// The last pointer position on its icon: from there, the triangle up to the card's near edge counts as
    /// heading for the card (a diagonal path over the capsule or a neighbour icon keeps it open).
    pub aim: Option<(f32, f32)>,
    pub items: Vec<Item>,
    pub hover: Option<usize>,
    pub target: Option<Target>,
    pub controls: Vec<Action>,
}

pub fn inside(r: [f32; 4], p: (f32, f32)) -> bool {
    p.0 >= r[0] && p.0 < r[0] + r[2] && p.1 >= r[1] && p.1 < r[1] + r[3]
}

/// How many items fit across `window_w`.
pub fn max_items(window_w: f32) -> usize {
    (((window_w - 2.0 * MARGIN - 2.0 * CARD_PAD + GAP) / (ITEM_W + GAP)).floor() as usize).max(1)
}

impl Preview {
    pub(crate) fn translate_y(&mut self, dy: f32) {
        self.rect[1] += dy;
        self.bridge[1] += dy;
        if let Some((_, y)) = &mut self.aim {
            *y += dy;
        }
        for item in &mut self.items {
            item.rect[1] += dy;
            item.thumb[1] += dy;
            item.close[1] += dy;
        }
    }

    /// The card for `app` over its icon slot `anchor` (`[x, y, w, h]`), the capsule's top at `pill_top` (or under it,
    /// from `below`, the capsule's bottom on a top dock). `title_of` shortens a title to the row's text width. Windows
    /// read in list order, right to left when `rtl`.
    pub fn new(app: &AppEntry, anchor: [f32; 4], pill_top: f32, below: Option<f32>, window_w: f32, rtl: bool, mut title_of: impl FnMut(&str, f32) -> String) -> Option<Preview> {
        let n = app.windows.len().min(max_items(window_w));
        if n == 0 {
            return None;
        }
        let w = 2.0 * CARD_PAD + n as f32 * ITEM_W + (n - 1) as f32 * GAP;
        let x = (anchor[0] + anchor[2] / 2.0 - w / 2.0).clamp(MARGIN, (window_w - w - MARGIN).max(MARGIN));
        let y = below.map_or(pill_top - LIFT - CARD_H, |b| b + LIFT);
        let text_w = THUMB_W - TITLE_ICON - GAP - CLOSE - GAP;
        let items = app.windows[..n]
            .iter()
            .enumerate()
            .map(|(k, win)| {
                let slot = if rtl { n - 1 - k } else { k };
                let ix = x + CARD_PAD + slot as f32 * (ITEM_W + GAP);
                let iy = y + CARD_PAD;
                let cx = if rtl { ix + ITEM_PAD } else { ix + ITEM_W - ITEM_PAD - CLOSE };
                Item {
                    hwnd: win.hwnd,
                    title: title_of(&win.title, text_w),
                    minimized: win.is_minimized,
                    rect: [ix, iy, ITEM_W, ITEM_H],
                    thumb: [ix + ITEM_PAD, iy + ITEM_PAD + TITLE_H + GAP, THUMB_W, THUMB_H],
                    close: [cx, iy + ITEM_PAD + (TITLE_H - CLOSE) / 2.0, CLOSE, CLOSE],
                }
            })
            .collect();
        let bottom = y + CARD_H;
        Some(Preview {
            app: app.id.clone(),
            icon_key: app.icon_key.clone(),
            rect: [x, y, w, CARD_H],
            bridge: match below {
                Some(_) => [anchor[0], anchor[1] + anchor[3] - 1.0, anchor[2], (y - anchor[1] - anchor[3] + 2.0).max(1.0)],
                None => [anchor[0], bottom - 1.0, anchor[2], (anchor[1] - bottom + 2.0).max(1.0)],
            },
            items,
            hover: None,
            aim: None,
            target: Target::for_app(app),
            controls: Vec::new(),
        })
    }

    pub fn contains(&self, p: (f32, f32)) -> bool {
        inside(self.rect, p) || inside(self.bridge, p) || self.in_funnel(p) || self.in_aim(p)
    }

    /// Inside the triangle from `aim` to the card's near edge (a few px of slack).
    pub fn in_aim(&self, p: (f32, f32)) -> bool {
        let Some(a) = self.aim else { return false };
        let c = self.rect;
        let edge_y = if c[1] < a.1 { c[1] + c[3] } else { c[1] };
        let (b, d) = ((c[0] - 4.0, edge_y), (c[0] + c[2] + 4.0, edge_y));
        // Between the aim point and the edge, and between the two sides.
        let t = (p.1 - a.1) / (edge_y - a.1);
        if !(-0.02..=1.0).contains(&t) {
            return false;
        }
        let (x0, x1) = (a.0 + (b.0 - a.0) * t.max(0.0), a.0 + (d.0 - a.0) * t.max(0.0));
        p.0 >= x0 - 4.0 && p.0 <= x1 + 4.0
    }

    /// The gap between icon and card widens from the icon's width to the card's: a diagonal path up to the card
    /// stays inside (a strictly vertical one was the only way before).
    fn in_funnel(&self, p: (f32, f32)) -> bool {
        let (b, c) = (self.bridge, self.rect);
        if p.1 < b[1] || p.1 > b[1] + b[3] {
            return false;
        }
        // 0 at the icon, 1 at the card.
        let card_above = c[1] < b[1];
        let t = ((p.1 - b[1]) / b[3].max(1.0)).clamp(0.0, 1.0);
        let t = if card_above { 1.0 - t } else { t };
        let x0 = b[0] + (c[0] - b[0]) * t;
        let x1 = b[0] + b[2] + (c[0] + c[2] - b[0] - b[2]) * t;
        p.0 >= x0 - 2.0 && p.0 <= x1 + 2.0
    }

    /// The funnel's bounding box (the window must take the mouse there while the card shows).
    pub fn funnel_box(&self) -> [f32; 4] {
        let (b, c) = (self.bridge, self.rect);
        let x0 = b[0].min(c[0]);
        let x1 = (b[0] + b[2]).max(c[0] + c[2]);
        [x0, b[1], x1 - x0, b[3]]
    }

    /// The item under `p`, and whether `p` is on its close button (shown while the item is hovered).
    pub fn item_at(&self, p: (f32, f32)) -> Option<(usize, bool)> {
        let i = self.items.iter().position(|it| inside(it.rect, p))?;
        Some((i, inside(self.items[i].close, p)))
    }

    pub fn set_controls(&mut self, controls: Vec<Action>) {
        let height = if controls.is_empty() { 0.0 } else { CONTROLS_H };
        for item in &mut self.items {
            item.thumb[3] = THUMB_H - height;
            item.rect[3] = ITEM_H - height;
        }
        self.controls = controls;
    }

    pub fn control_buttons(&self, rtl: bool) -> impl Iterator<Item = (Action, [f32; 4])> + '_ {
        let [x, y, w, h] = self.rect;
        let count = self.controls.len();
        let slot = (ITEM_W / count.max(1) as f32).min(86.0);
        let left = x + (w - count as f32 * slot) / 2.0;
        self.controls.iter().enumerate().map(move |(i, &action)| {
            let i = if rtl { count - 1 - i } else { i };
            (action, [left + i as f32 * slot + 2.0, y + h - CARD_PAD - CONTROLS_H + 3.0, slot - 4.0, CONTROLS_H - 3.0])
        })
    }

    pub fn control_at(&self, p: (f32, f32), rtl: bool) -> Option<Action> {
        self.control_buttons(rtl).find_map(|(action, r)| inside(r, p).then_some(action))
    }

    /// Live DWM thumbnail boxes (shown windows only).
    pub fn live(&self) -> Vec<(i64, [f32; 4])> {
        self.items
            .iter()
            .filter(|it| !it.minimized)
            .map(|it| {
                let t = it.thumb;
                (it.hwnd, [t[0] + LIVE_INSET, t[1] + LIVE_INSET, t[2] - 2.0 * LIVE_INSET, t[3] - 2.0 * LIVE_INSET])
            })
            .collect()
    }
}

/// `text` cut to `max_w` (as `width` measures it) with an ellipsis. Binary search over the char count: a handful of
/// measurements whatever the title's length.
pub fn ellipsize(text: &str, max_w: f32, mut width: impl FnMut(&str) -> f32) -> String {
    if width(text) <= max_w {
        return text.to_string();
    }
    let chars: Vec<char> = text.chars().collect();
    let cut = |n: usize| format!("{}…", chars[..n].iter().collect::<String>().trim_end());
    let (mut lo, mut hi) = (0usize, chars.len());
    while lo < hi {
        let mid = (lo + hi).div_ceil(2);
        if width(&cut(mid)) <= max_w { lo = mid } else { hi = mid - 1 }
    }
    cut(lo)
}

#[cfg(test)]
mod tests {
    use super::*;
    use lucent_core::win32::apps_enum::AppWindow;

    fn app(n: usize) -> AppEntry {
        AppEntry {
            id: "code".into(),
            name: "Code".into(),
            exe_path: None,
            icon_key: "code.exe".into(),
            pinned_path: None,
            launch_path: None,
            windows: (0..n).map(|i| AppWindow { hwnd: 100 + i as i64, title: format!("Window {i}"), is_minimized: i == 1, is_active: false }).collect(),
            is_active: false,
        }
    }

    #[test]
    fn the_card_sits_over_its_icon_inside_the_window() {
        let anchor = [900.0, 200.0, 60.0, 40.0];
        let p = Preview::new(&app(2), anchor, 199.0, None, 1920.0, false, |t, _| t.to_string()).unwrap();
        assert_eq!(p.rect[2], 2.0 * CARD_PAD + 2.0 * ITEM_W + GAP);
        assert!((p.rect[0] + p.rect[2] / 2.0 - 930.0).abs() < 0.01, "centred on the icon");
        assert_eq!(p.rect[1] + p.rect[3], 199.0 - LIFT);
        // Icon -> card: the bridge keeps the pointer inside on its way up.
        for y in [anchor[1] + 0.5, 180.0, p.rect[1] + p.rect[3] - 0.5, p.rect[1] + 10.0] {
            assert!(p.contains((930.0, y)), "y={y}");
        }
        // Off to the side, far from any path to the card.
        assert!(!p.contains((600.0, 230.0)));
        // From a spot on the icon, a diagonal toward the card's corner stays inside.
        let mut p = p;
        p.aim = Some((930.0, 225.0));
        assert!(p.contains((945.0, 212.0)));
        assert!(!p.contains((1200.0, 230.0)));
        // Near the left edge it is clamped into the window (the work area), in both directions.
        for rtl in [false, true] {
            let p = Preview::new(&app(3), [0.0, 200.0, 60.0, 40.0], 199.0, None, 1920.0, rtl, |t, _| t.to_string()).unwrap();
            assert_eq!(p.rect[0], MARGIN);
            let p = Preview::new(&app(3), [1900.0, 200.0, 60.0, 40.0], 199.0, None, 1920.0, rtl, |t, _| t.to_string()).unwrap();
            assert_eq!(p.rect[0] + p.rect[2], 1920.0 - MARGIN);
        }
    }

    #[test]
    fn items_read_in_order_and_mirror_in_rtl() {
        let ltr = Preview::new(&app(3), [900.0, 200.0, 60.0, 40.0], 199.0, None, 1920.0, false, |t, _| t.to_string()).unwrap();
        let rtl = Preview::new(&app(3), [900.0, 200.0, 60.0, 40.0], 199.0, None, 1920.0, true, |t, _| t.to_string()).unwrap();
        assert!(ltr.items[0].rect[0] < ltr.items[2].rect[0] && rtl.items[0].rect[0] > rtl.items[2].rect[0]);
        // Close button at the reading end of the title row.
        assert!(ltr.items[0].close[0] > ltr.items[0].rect[0] + ITEM_W / 2.0 && rtl.items[0].close[0] < rtl.items[0].rect[0] + ITEM_W / 2.0);
        let c = ltr.items[2].close;
        assert_eq!(ltr.item_at((c[0] + 5.0, c[1] + 5.0)), Some((2, true)));
        let t = ltr.items[1].thumb;
        assert_eq!(ltr.item_at((t[0] + 5.0, t[1] + 5.0)), Some((1, false)));
        // Minimized windows get no live thumbnail.
        assert_eq!(ltr.live().iter().map(|l| l.0).collect::<Vec<_>>(), [100, 102]);
        // A narrow screen keeps what fits.
        assert_eq!(Preview::new(&app(20), [100.0, 200.0, 60.0, 40.0], 199.0, None, 800.0, false, |t, _| t.to_string()).unwrap().items.len(), max_items(800.0));
    }

    #[test]
    fn long_titles_get_an_ellipsis() {
        let w = |s: &str| s.chars().count() as f32 * 6.0;
        assert_eq!(ellipsize("short", 100.0, w), "short");
        let cut = ellipsize("a very long window title that cannot fit", 60.0, w);
        assert!(cut.ends_with('…') && w(&cut) <= 60.0 && cut.chars().count() == 10, "{cut}");
    }
}
