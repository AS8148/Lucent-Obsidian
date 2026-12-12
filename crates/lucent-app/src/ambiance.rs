//! Cover colors and the small backdrop used by solid docks.

use crate::{COVER_SIDE, COVER_STEP};
use std::sync::Arc;
use std::time::{Duration, Instant};

const TRANSITION: Duration = Duration::from_secs(3);

#[derive(Clone, Debug)]
pub struct Cover {
    pub palette: [[f32; 3]; 3],
    pub backdrop: Arc<image::RgbaImage>,
}

impl Cover {
    pub fn decode(source: &str) -> Option<Self> {
        let bytes = crate::ui::icons::picture_bytes(source)?;
        let image = image::load_from_memory(&bytes).ok()?;
        let palette = crate::ui::icons::cover_palette(&image)?;
        let backdrop = image.resize_to_fill(COVER_SIDE, COVER_SIDE, image::imageops::FilterType::Triangle).into_rgba8();
        Some(Self { palette, backdrop: Arc::new(backdrop) })
    }

    fn blend(&self, target: &Self, progress: f32) -> Self {
        let mix = |from: f32, to: f32| from + (to - from) * progress;
        let palette = std::array::from_fn(|i| std::array::from_fn(|c| mix(self.palette[i][c], target.palette[i][c])));
        let mut backdrop = (*self.backdrop).clone();
        for (from, &to) in backdrop.iter_mut().zip(target.backdrop.iter()) {
            *from = mix(*from as f32, to as f32).round() as u8;
        }
        Self { palette, backdrop: Arc::new(backdrop) }
    }
}

struct Fade {
    from: Cover,
    to: Cover,
    start: Instant,
    due: Instant,
}

#[derive(Default)]
pub struct Ambiance {
    pub current: Option<Cover>,
    fade: Option<Fade>,
}

impl Ambiance {
    /// Retarget from the last displayed colors, including during another transition.
    /// Returns true if the displayed state changed immediately.
    pub fn retarget(&mut self, target: Option<Cover>, now: Instant, reduced_motion: bool) -> bool {
        self.fade = None;
        if let (Some(from), Some(to), false) = (&self.current, &target, reduced_motion) {
            self.fade = Some(Fade { from: from.clone(), to: to.clone(), start: now, due: now + COVER_STEP });
            false
        } else {
            self.current = target;
            true
        }
    }

    pub fn due(&self) -> Option<Instant> {
        self.fade.as_ref().map(|fade| fade.due)
    }

    pub fn tick(&mut self, now: Instant) -> bool {
        let Some(fade) = self.fade.as_mut().filter(|fade| fade.due <= now) else { return false };
        let end = fade.start + TRANSITION;
        if now >= end {
            self.current = Some(fade.to.clone());
            self.fade = None;
        } else {
            let progress = now.duration_since(fade.start).as_secs_f32() / TRANSITION.as_secs_f32();
            self.current = Some(fade.from.blend(&fade.to, crate::smoothstep(0.0, 1.0, progress)));
            fade.due = (now + COVER_STEP).min(end);
        }
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cover(color: f32) -> Cover {
        Cover { palette: [[color; 3]; 3], backdrop: Arc::new(image::RgbaImage::from_pixel(1, 1, image::Rgba([(color * 255.0) as u8; 4]))) }
    }

    #[test]
    fn decoded_covers_still_feed_the_drifting_brightness_limited_band() {
        use base64::Engine;
        let img = image::RgbaImage::from_pixel(120, 80, image::Rgba([255; 4]));
        let mut bytes = std::io::Cursor::new(Vec::new());
        img.write_to(&mut bytes, image::ImageFormat::Png).unwrap();
        let data = base64::engine::general_purpose::STANDARD.encode(bytes.into_inner());
        let cover = Cover::decode(&format!("data:image/png;base64,{data}")).unwrap();
        let mixed = cover.blend(&cover, 0.5);
        assert_eq!(mixed.backdrop.dimensions(), (COVER_SIDE, COVER_SIDE));
        for t in [0.0, 7.5, 23.0] {
            let (w, h, frame) = crate::cover_frame(&mixed.backdrop, t);
            assert_eq!((w, h), (128, 32));
            assert!(frame.chunks_exact(4).all(|p| (86..=87).contains(&p[0]) && p[3] == 255));
        }
    }

    #[test]
    fn palette_and_backdrop_ease_together_over_three_seconds() {
        let mut ambiance = Ambiance::default();
        let now = Instant::now();
        assert!(ambiance.retarget(Some(cover(0.0)), now, false));
        assert!(!ambiance.retarget(Some(cover(1.0)), now, false));
        assert!(!ambiance.tick(now));
        assert!(ambiance.tick(now + Duration::from_millis(1500)));
        let midway = ambiance.current.as_ref().unwrap();
        assert_eq!(midway.palette, [[0.5; 3]; 3]);
        assert_eq!(midway.backdrop.as_raw(), &[128; 4]);
        assert!(ambiance.tick(now + Duration::from_secs(3)));
        assert_eq!(ambiance.current.as_ref().unwrap().palette, [[1.0; 3]; 3]);
        assert!(ambiance.due().is_none());
    }

    #[test]
    fn skipping_again_continues_from_the_displayed_palette() {
        let mut ambiance = Ambiance::default();
        let start = Instant::now();
        ambiance.retarget(Some(cover(0.0)), start, false);
        ambiance.retarget(Some(cover(1.0)), start, false);
        let skip = start + Duration::from_millis(1500);
        ambiance.tick(skip);
        ambiance.retarget(Some(cover(0.0)), skip, false);
        assert_eq!(ambiance.current.as_ref().unwrap().palette, [[0.5; 3]; 3]);
        ambiance.tick(skip + Duration::from_millis(1500));
        assert_eq!(ambiance.current.as_ref().unwrap().palette, [[0.25; 3]; 3]);
        assert!(ambiance.retarget(Some(cover(1.0)), skip, true));
        assert_eq!(ambiance.current.as_ref().unwrap().palette, [[1.0; 3]; 3]);
        assert!(ambiance.due().is_none());
    }
}
