//! Left / right bars. The dock still lays itself out and paints as the horizontal strip it always is, in a "virtual"
//! window (the real one transposed: its width is the screen's height). The fold then moves that picture into a
//! column: every slot goes whole and upright into its own cell, every popup (menu, flyout, preview card) goes beside
//! the column, and the rest (the capsule's own shapes) is stretched onto the column. Widgets never know.
//! Input goes back the same way (`to_virtual`). All rects are CSS px `[x, y, w, h]`.

use lucent_render::{Quad, TextDraw, NO_CLIP};

#[derive(Clone, Debug, PartialEq)]
struct Cell {
    /// The virtual along-axis range this cell claims (half the gap to each neighbour).
    claim: [f32; 2],
    /// Its content in the virtual strip and on screen.
    v: [f32; 4],
    s: [f32; 4],
    /// Nothing of it is drawn (the separator between the apps and the widgets).
    hidden: bool,
}

#[derive(Clone, Debug, PartialEq)]
struct Popup {
    v: [f32; 4],
    s: [f32; 4],
}

#[derive(Clone, Debug, PartialEq)]
pub struct Fold {
    /// The column hugs the left edge (the virtual strip is a top bar); else the right one (a bottom bar).
    left: bool,
    /// The capsule in the virtual window.
    vpill: [f32; 4],
    /// The column on screen.
    pub col: [f32; 4],
    cells: Vec<Cell>,
    popups: Vec<Popup>,
    /// The real window, CSS px.
    screen: (f32, f32),
}

/// A slot handed to the fold: its content rect in the virtual strip, and whether it is drawn at all.
pub struct Slot {
    pub v: [f32; 4],
    pub hidden: bool,
}

fn inside(r: [f32; 4], p: (f32, f32)) -> bool {
    p.0 >= r[0] && p.0 < r[0] + r[2] && p.1 >= r[1] && p.1 < r[1] + r[3]
}

impl Fold {
    /// `vpill`: the capsule now (slide included); `vh`: the virtual window's height (a right column keeps the
    /// capsule's distance from its far edge); `pad`: room between the column's edge and its cells; `gap`: between
    /// cells. Slots in any order; popups are virtual rects (menu, flyout, preview card).
    #[allow(clippy::too_many_arguments)]
    pub fn new(left: bool, vpill: [f32; 4], slots: &[Slot], popups: &[[f32; 4]], screen: (f32, f32), vh: f32, pad: f32, gap: f32) -> Fold {
        let mut order: Vec<&Slot> = slots.iter().collect();
        order.sort_by(|a, b| a.v[0].total_cmp(&b.v[0]));
        let shown: Vec<&Slot> = order.iter().copied().filter(|s| !s.hidden).collect();
        let cell_h = shown.iter().map(|s| s.v[3]).fold(0.0, f32::max);
        let col_w = shown.iter().map(|s| s.v[2] + 2.0 * pad).fold(vpill[3], f32::max);
        let n = shown.len() as f32;
        let len = (n * cell_h + (n - 1.0).max(0.0) * gap + 2.0 * pad).max(vpill[3]);
        let col_x = if left { vpill[1] } else { screen.0 - (vh - (vpill[1] + vpill[3])) - col_w };
        let col_y = ((screen.1 - len) / 2.0).max(0.0);
        let col = [col_x, col_y, col_w, len];
        let mut cells = Vec::with_capacity(order.len());
        let mut k = 0.0;
        for (i, s) in order.iter().enumerate() {
            let lo = if i == 0 { f32::MIN } else { (order[i - 1].v[0] + order[i - 1].v[2] + s.v[0]) / 2.0 };
            let hi = order.get(i + 1).map_or(f32::MAX, |n| (s.v[0] + s.v[2] + n.v[0]) / 2.0);
            let top = col_y + pad + k * (cell_h + gap) + (cell_h - s.v[3]) / 2.0;
            let sr = [col_x + (col_w - s.v[2]) / 2.0, top, s.v[2], s.v[3]];
            if !s.hidden {
                k += 1.0;
            }
            cells.push(Cell { claim: [lo, hi], v: s.v, s: sr, hidden: s.hidden });
        }
        let mut f = Fold { left, vpill, col, cells, popups: Vec::new(), screen };
        f.popups = popups.iter().map(|&v| Popup { v, s: f.beside(v) }).collect();
        f
    }

    /// Where a virtual popup goes: centred on its anchor along the column, as far from the column as it was from
    /// the strip, inside the window.
    fn beside(&self, v: [f32; 4]) -> [f32; 4] {
        let along = self.along(v[0] + v[2] / 2.0);
        let y = (along - v[3] / 2.0).min(self.screen.1 - v[3] - 8.0).max(8.0);
        let [cx, _, cw, _] = self.col;
        let x = if self.left {
            cx + cw + (v[1] - (self.vpill[1] + self.vpill[3])).max(8.0)
        } else {
            cx - (self.vpill[1] - (v[1] + v[3])).max(8.0) - v[2]
        };
        [x.min(self.screen.0 - v[2]).max(0.0), y, v[2], v[3]]
    }

    /// Virtual along-axis x -> screen y, through the cell centres (slope 1 past the ends).
    fn along(&self, x: f32) -> f32 {
        let pts: Vec<(f32, f32)> = self.cells.iter().filter(|c| !c.hidden).map(|c| (c.v[0] + c.v[2] / 2.0, c.s[1] + c.s[3] / 2.0)).collect();
        match pts.as_slice() {
            [] => self.col[1] + self.col[3] / 2.0 + (x - (self.vpill[0] + self.vpill[2] / 2.0)),
            [only] => only.1 + (x - only.0),
            _ => {
                let i = pts.windows(2).position(|w| x < w[1].0).unwrap_or(pts.len() - 2);
                let (a, b) = (pts[i], pts[i + 1]);
                if x <= a.0 && i == 0 {
                    return a.1 + (x - a.0);
                }
                if x >= b.0 {
                    return b.1 + (x - b.0);
                }
                a.1 + (x - a.0) * (b.1 - a.1) / (b.0 - a.0).max(0.001)
            }
        }
    }

    /// The inverse of `along`.
    fn along_inv(&self, y: f32) -> f32 {
        let pts: Vec<(f32, f32)> = self.cells.iter().filter(|c| !c.hidden).map(|c| (c.s[1] + c.s[3] / 2.0, c.v[0] + c.v[2] / 2.0)).collect();
        match pts.as_slice() {
            [] => self.vpill[0] + self.vpill[2] / 2.0 + (y - (self.col[1] + self.col[3] / 2.0)),
            [only] => only.1 + (y - only.0),
            _ => {
                let i = pts.windows(2).position(|w| y < w[1].0).unwrap_or(pts.len() - 2);
                let (a, b) = (pts[i], pts[i + 1]);
                if y <= a.0 && i == 0 {
                    return a.1 + (y - a.0);
                }
                if y >= b.0 {
                    return b.1 + (y - b.0);
                }
                a.1 + (y - a.0) * (b.1 - a.1) / (b.0 - a.0).max(0.001)
            }
        }
    }

    /// Capsule-wide shapes: across -> x on the column's width, along -> y.
    fn stretch(&self, p: (f32, f32)) -> (f32, f32) {
        let k = self.col[2] / self.vpill[3].max(1.0);
        (self.col[0] + (p.1 - self.vpill[1]) * k, self.along(p.0))
    }

    /// The band of the virtual window the slots live in (the capsule's height and a margin for shadows / badges).
    fn in_band(&self, y: f32) -> bool {
        y >= self.vpill[1] - 12.0 && y < self.vpill[1] + self.vpill[3] + 12.0
    }

    /// The move for something at virtual `p`, `w` wide: Some(shift) to translate it whole, None to stretch it.
    /// Some((NAN, NAN)) = drop it (a hidden slot).
    fn shift_at(&self, p: (f32, f32), w: f32) -> Option<(f32, f32)> {
        if let Some(pp) = self.popups.iter().rev().find(|pp| inside(pp.v, p)) {
            return Some((pp.s[0] - pp.v[0], pp.s[1] - pp.v[1]));
        }
        if !self.in_band(p.1) {
            return None;
        }
        let c = self.cells.iter().find(|c| p.0 >= c.claim[0] && p.0 < c.claim[1])?;
        if c.hidden {
            return Some((f32::NAN, f32::NAN));
        }
        // Wider than its slot: a capsule-wide shape (the bar's own body, a group's clear capsule).
        if w > c.v[2] * 1.5 + 8.0 {
            return None;
        }
        Some((c.s[0] - c.v[0], c.s[1] - c.v[1]))
    }

    /// A virtual rect on screen (None = not drawn).
    pub fn rect(&self, r: [f32; 4]) -> Option<[f32; 4]> {
        match self.shift_at((r[0] + r[2] / 2.0, r[1] + r[3] / 2.0), r[2]) {
            Some((dx, _)) if dx.is_nan() => None,
            Some((dx, dy)) => Some([r[0] + dx, r[1] + dy, r[2], r[3]]),
            None => {
                let a = self.stretch((r[0], r[1]));
                let b = self.stretch((r[0] + r[2], r[1] + r[3]));
                Some([a.0.min(b.0), a.1.min(b.1), (b.0 - a.0).abs(), (b.1 - a.1).abs()])
            }
        }
    }

    /// The popups on screen.
    #[cfg(test)]
    pub fn popup_rects(&self) -> Vec<[f32; 4]> {
        self.popups.iter().map(|p| p.s).collect()
    }

    /// A screen point -> the virtual window.
    pub fn to_virtual(&self, p: (f32, f32)) -> (f32, f32) {
        if let Some(pp) = self.popups.iter().rev().find(|pp| inside(pp.s, p)) {
            return (p.0 - pp.s[0] + pp.v[0], p.1 - pp.s[1] + pp.v[1]);
        }
        let [cx, _, cw, _] = self.col;
        if p.0 >= cx && p.0 < cx + cw {
            // The whole width of the column and half the gap on each side belong to a cell.
            let near = self.cells.iter().filter(|c| !c.hidden).min_by(|a, b| {
                let d = |c: &Cell| (p.1 - (c.s[1] + c.s[3] / 2.0)).abs();
                d(a).total_cmp(&d(b))
            });
            if let Some(c) = near.filter(|c| (p.1 - (c.s[1] + c.s[3] / 2.0)).abs() <= c.s[3] / 2.0 + 4.0) {
                // A viewport narrower than 0.01 px would give `clamp` its bounds the wrong way round, and that panics.
                let x = (p.0 - c.s[0] + c.v[0]).clamp(c.v[0], (c.v[0] + c.v[2] - 0.01).max(c.v[0]));
                return (x, p.1 - c.s[1] + c.v[1]);
            }
        }
        let k = self.vpill[3] / self.col[2].max(1.0);
        (self.along_inv(p.1), self.vpill[1] + (p.0 - cx) * k)
    }

    /// Fold a painted frame (physical px): `s` CSS -> px, `vwin` / `swin` the virtual / real window in px (a text
    /// clipped to the whole virtual window gets the whole real one).
    pub fn apply(&self, quads: &mut Vec<Quad>, texts: &mut Vec<TextDraw>, s: f32, vwin: [f32; 4], swin: [f32; 4]) {
        let px = |r: [f32; 4]| r.map(|v| v / s);
        quads.retain_mut(|q| {
            let r = px(q.rect);
            match self.shift_at((r[0] + r[2] / 2.0, r[1] + r[3] / 2.0), r[2]) {
                Some((dx, _)) if dx.is_nan() => false,
                Some((dx, dy)) => {
                    let (dx, dy) = (dx * s, dy * s);
                    q.rect[0] += dx;
                    q.rect[1] += dy;
                    if q.clip != NO_CLIP {
                        q.clip = [q.clip[0] + dx, q.clip[1] + dy, q.clip[2] + dx, q.clip[3] + dy];
                    }
                    true
                }
                None => {
                    let Some(n) = self.rect(r) else { return false };
                    q.rect = n.map(|v| v * s);
                    // The ramp's direction turns with the shape (down <-> right).
                    q.stops[0] = match q.stops[0] as i32 {
                        0 => 1.0,
                        1 => 0.0,
                        _ => q.stops[0],
                    };
                    q.clip = NO_CLIP;
                    true
                }
            }
        });
        texts.retain_mut(|t| {
            let p = (t.x / s + 1.0, t.y / s + 1.0);
            let whole = t.clip == vwin;
            match self.shift_at(p, 0.0) {
                Some((dx, _)) if dx.is_nan() => false,
                Some((dx, dy)) => {
                    let (dx, dy) = ((dx * s).round(), (dy * s).round());
                    t.x += dx;
                    t.y += dy;
                    t.clip = if whole { swin } else { [t.clip[0] + dx, t.clip[1] + dy, t.clip[2] + dx, t.clip[3] + dy] };
                    true
                }
                None => {
                    let n = self.stretch(p);
                    t.x = ((n.0 - 1.0) * s).round();
                    t.y = ((n.1 - 1.0) * s).round();
                    t.clip = swin;
                    true
                }
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A top strip at y 8 (48 high) in a 1440 x 400 virtual window: start, two apps, a separator, a 100 px widget.
    fn fold(left: bool) -> Fold {
        let slots = [
            Slot { v: [600.0, 13.0, 40.0, 38.0], hidden: false },
            Slot { v: [644.0, 13.0, 40.0, 38.0], hidden: false },
            Slot { v: [690.0, 13.0, 2.0, 38.0], hidden: true },
            Slot { v: [700.0, 13.0, 100.0, 38.0], hidden: false },
            Slot { v: [556.0, 13.0, 40.0, 38.0], hidden: false },
        ];
        let vpill = if left { [550.0, 8.0, 260.0, 48.0] } else { [550.0, 344.0, 260.0, 48.0] };
        let slots: Vec<Slot> = slots.into_iter().map(|s| Slot { v: [s.v[0], vpill[1] + 5.0, s.v[2], s.v[3]], hidden: s.hidden }).collect();
        Fold::new(left, vpill, &slots, &[[620.0, 70.0, 300.0, 200.0]], (760.0, 1440.0), 760.0, 6.0, 4.0)
    }

    #[test]
    fn slots_stack_upright_in_one_centred_column() {
        let f = fold(true);
        // Widest slot (100) + padding sets the column's width; 4 cells of 38 + 3 gaps + padding its length.
        assert_eq!(f.col, [8.0, (1440.0 - (4.0 * 38.0 + 12.0 + 12.0)) / 2.0, 112.0, 176.0]);
        let s: Vec<[f32; 4]> = f.cells.iter().filter(|c| !c.hidden).map(|c| c.s).collect();
        assert_eq!(s.len(), 4);
        // In strip order, top to bottom, each centred across the column, same size as in the strip.
        assert!(s.windows(2).all(|w| w[1][1] == w[0][1] + 42.0));
        assert_eq!(s[0], [8.0 + 36.0, f.col[1] + 6.0, 40.0, 38.0]);
        assert_eq!(s[3][2], 100.0);
        // A point inside the first app (strip x 600) moves with its cell, and comes back.
        let p = (605.0, 20.0);
        let r = f.rect([p.0, p.1, 4.0, 4.0]).unwrap();
        assert_eq!((r[0], r[1]), (s[1][0] + 5.0, s[1][1] + 7.0));
        assert_eq!(f.to_virtual((r[0], r[1])), p);
    }

    #[test]
    fn the_separator_is_not_drawn_and_wide_shapes_cover_the_column() {
        let f = fold(true);
        assert_eq!(f.rect([690.0, 20.0, 2.0, 30.0]), None);
        // The capsule itself becomes the column (its ends reach past the first / last cell centres).
        let body = f.rect([550.0, 8.0, 260.0, 48.0]).unwrap();
        assert_eq!((body[0], body[2]), (8.0, 112.0));
        assert!(body[1] < f.col[1] + 30.0 && body[1] + body[3] > f.col[1] + f.col[3] - 30.0);
    }

    #[test]
    fn popups_open_beside_the_column_on_either_side() {
        let l = fold(true);
        let p = l.popup_rects()[0];
        // 14 px below the strip -> 14 px right of the column, upright (300 x 200).
        assert_eq!((p[0], p[2], p[3]), (8.0 + 112.0 + 14.0, 300.0, 200.0));
        assert_eq!(l.to_virtual((p[0] + 10.0, p[1] + 10.0)), (630.0, 80.0));
        let r = fold(false);
        assert_eq!(r.col[0] + r.col[2], 344.0 + 48.0, "a right column hugs its edge");
        // A 100 px popup 74 px above a bottom strip (column 344..392): 74 px left of the column.
        let q = Fold::new(false, r.vpill, &[], &[[620.0, 170.0, 100.0, 100.0]], (760.0, 1440.0), 760.0, 6.0, 4.0).popup_rects()[0];
        assert_eq!(q[0], 344.0 - 74.0 - 100.0);
    }

    #[test]
    fn a_right_column_keeps_its_distance_from_the_edge_in_a_taller_strip_window() {
        // The strip's window is 2400 high, the real one 760 wide: the capsule 23 px from the strip's bottom puts the
        // column 23 px from the screen's right edge, and a 700 px flyout far above the strip still lands beside it.
        let vpill = [550.0, 2400.0 - 23.0 - 48.0, 260.0, 48.0];
        let f = Fold::new(false, vpill, &[], &[[600.0, vpill[1] - 8.0 - 700.0, 300.0, 700.0]], (760.0, 1440.0), 2400.0, 6.0, 4.0);
        assert_eq!(f.col[0] + f.col[2], 760.0 - 23.0);
        assert_eq!(f.popup_rects()[0][0], f.col[0] - 8.0 - 300.0);
    }
}
