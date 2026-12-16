//! LiveIsland: the media widget pulled off the dock, a mini player of its own in Liner's layout: album art, the title
//! (scrolling when it does not fit) and artist, then previous / play-pause / next in plain white on a card tinted by
//! the cover. Always on top, anywhere on any monitor: dragged by its art and text with Windows' own move loop; where it
//! lands is kept in `kv.island_pos`. A right-click puts it back on the dock (main.rs).
//!
//! « Afficher les paroles » on: the card grows a line under the player with the current line of the track's synced
//! lyrics (`Act::Lyrics`, LRCLIB), following the play position.
//!
//! Driven by `media:state` (media_smtc). Shown while a session has a track, over every app but a game or fullscreen app in front (it goes behind those: `overlay::start_float_keeper`). Drawn
//! on change, at each new lyrics line, and at 240 fps only while a long line slides.

use std::hash::{Hash, Hasher};
use std::time::Instant;

use lucent_render::Quad;
use serde_json::Value;
use windows::Win32::Foundation::{POINT, RECT};
use winit::event::{ElementState, MouseButton, WindowEvent};
use winit::event_loop::ActiveEventLoop;

use crate::panel::{Frame, Panel, Style};
use crate::ui::paint::Align;
use crate::widgets::Act;
use crate::widgets::act::lyrics_key;
use crate::widgets::data::{Data, flag, num, text};
use crate::widgets::ui::{Ui, glyph};
use crate::ui::theme::with_alpha;
use lucent_core::i18n::Lang;
use lucent_core::win32::media_smtc::MediaCommand;
use lucent_render::Gpu;

const W: f32 = 280.0;
/// The large player, CSS px.
const BIG: (f32, f32) = (340.0, 150.0);
const H: f32 = 48.0;
const RADIUS: f32 = 18.0;
/// Art inset 10 px, so its corners stay concentric with the card (18 - 10 = 8).
const INSET: f32 = 6.0;
const ART: f32 = H - 2.0 * INSET;
/// One transport button, CSS px.
const BTN: f32 = 24.0;
/// Controls block width from the end edge: three buttons, two gaps, the end margin.
const CONTROLS: f32 = 3.0 * BTN + 2.0 * 2.0 + 8.0;
/// Redraw rate while a long lyrics line slides.
const FPS: f32 = 240.0;
/// Redraw rate while the karaoke fill runs: ~100 px/s of type, so 1.6 px a frame.
const FILL_FPS: f32 = 60.0;
/// Extra card height for the lyrics line.
const LYRIC_H: f32 = 28.0;
/// The large player's lyrics band: the sung line and the next one.
const LYRIC_BIG: f32 = 58.0;
/// The skip slide (s), and how long a new track may lack its artist or cover before it shows anyway (s).
const SWAP_S: f32 = 0.45;
const SWAP_WAIT: f32 = 2.5;
pub const KV_POS: &str = "island_pos";
/// Its live-glass capture slot (`glass:frame` target).
pub const LABEL: &str = "island";
const LYRIC_FADE: f32 = 0.32;
const PAUSE_DELAY_MS: i64 = 500;

/// A separate opacity for playback. Pausing leaves the current line in place before fading it.
#[derive(Clone, Copy, Default)]
enum PauseFade {
    #[default]
    Playing,
    Paused { since: i64, from: f32 },
    Resuming { since: i64, from: f32 },
}

impl PauseFade {
    /// Opacity and seconds until the next sample. A brief pause can end before any fade starts.
    fn sample(&mut self, paused: bool, now: i64, reduced_motion: bool) -> (f32, Option<f32>) {
        if paused != matches!(self, Self::Paused { .. }) {
            let (from, _) = self.value(now, reduced_motion);
            *self = if paused { Self::Paused { since: now, from } } else { Self::Resuming { since: now, from } };
        }
        self.value(now, reduced_motion)
    }

    fn value(self, now: i64, reduced_motion: bool) -> (f32, Option<f32>) {
        let (from, to, elapsed) = match self {
            Self::Playing => return (1.0, None),
            Self::Paused { since, from } => {
                let elapsed = now.saturating_sub(since).max(0);
                if elapsed < PAUSE_DELAY_MS {
                    return (from, (from > 0.0).then_some((PAUSE_DELAY_MS - elapsed) as f32 / 1000.0));
                }
                (from, 0.0, elapsed - PAUSE_DELAY_MS)
            }
            Self::Resuming { since, from } => (from, 1.0, now.saturating_sub(since).max(0)),
        };
        let progress = if reduced_motion { 1.0 } else { crate::smoothstep(0.0, LYRIC_FADE, elapsed as f32 / 1000.0) };
        let opacity = from + (to - from) * progress;
        (opacity, (progress < 1.0 && from != to).then_some(1.0 / 60.0))
    }
}

pub struct Island {
    pub panel: Panel,
    pub data: Data,
    /// Art and text, CSS px in the window: a press there drags the island.
    grip: [f32; 4],
    /// A hand drag: the cursor and the card's position at the press (screen px).
    hold: Option<((i32, i32), (i32, i32))>,
    /// The held press moved the card (a drag, not a click).
    moved: bool,
    /// The large player (a click on the art or title switches).
    big: bool,
    /// The track on screen: kept until the next one has its title, artist and cover (no « Liner » placeholder
    /// between two tracks), then slid out while the new one slides in from the side of the skip.
    shown: Value,
    leaving: Option<Value>,
    swap_at: Option<Instant>,
    /// +1: the new track comes in from the right (next), -1: from the left (previous).
    dir: f32,
    waiting: Option<Instant>,
    /// The wheel over the card: the playing app's volume (the bar's media tile does the same).
    vol: crate::widgets::media::Media,
    /// The user dragged it: its moves are saved (placing it does not write the default).
    dragged: bool,
    /// When the dragged position should be written.
    pub save_at: Option<Instant>,
    /// The track lyrics were last asked for (`lyrics_key`), and the answer for it: (ms, line).
    asked: String,
    /// The line on screen, the one before it and when it changed: a new line slides down in from the top.
    line_on: Option<usize>,
    line_prev: String,
    line_at: Option<Instant>,
    lyrics_pause: PauseFade,
    lyrics: Vec<(i64, String)>,
}

/// The saved position (`{"x":…,"y":…}`, the card's top-left in screen px) if it still lands on a monitor.
pub fn saved_pos(json: Option<&str>) -> Option<(i32, i32)> {
    use windows::Win32::Graphics::Gdi::{MONITOR_DEFAULTTONULL, MonitorFromPoint};
    let v: Value = serde_json::from_str(json?).ok()?;
    let (x, y) = (v.get("x")?.as_i64()? as i32, v.get("y")?.as_i64()? as i32);
    let on_screen = unsafe { !MonitorFromPoint(POINT { x: x + 20, y: y + 20 }, MONITOR_DEFAULTTONULL).is_invalid() };
    on_screen.then_some((x, y))
}

/// Default place: centred at the top of the primary work area.
pub fn default_pos(work: RECT, scale: f64) -> (i32, i32) {
    let w = (W as f64 * scale).round() as i32;
    ((work.left + work.right - w) / 2, work.top + (16.0 * scale).round() as i32)
}

pub fn cover_key(src: &str) -> String {
    let mut h = std::collections::hash_map::DefaultHasher::new();
    src.hash(&mut h);
    format!("island-cover-{:x}", h.finish())
}

impl Island {
    pub fn new(event_loop: &ActiveEventLoop, gpus: &mut Vec<Gpu>, lang: Lang, pos: (i32, i32), exclude: bool) -> Result<Island, String> {
        let mut panel = Panel::new(event_loop, gpus, pos, (W, H), RADIUS, lang, "LucentObsidianIsland", exclude)?;
        panel.live = Some(LABEL.into());
        panel.sync_capture();
        // The music player stays over every other app.
        crate::overlay::keep_on_top(panel.hwnd, true);
        Ok(Island { panel, data: Data::default(), grip: [0.0; 4], dragged: false, save_at: None, asked: String::new(), lyrics: Vec::new(), line_on: None, line_prev: String::new(), line_at: None, lyrics_pause: Default::default(), vol: Default::default(), hold: None, moved: false, big: false, shown: Value::Null, leaving: None, swap_at: None, dir: 1.0, waiting: None })
    }

    fn media(&self) -> &Value {
        self.data.get("media:state")
    }

    /// A track is there to show.
    pub fn has_track(&self) -> bool {
        let m = self.media();
        // A new track still loading keeps the card up with the last one.
        flag(m, "available") && (!text(m, "title").is_empty() || !text(&self.shown, "title").is_empty())
    }

    fn playing(&self) -> bool {
        text(self.media(), "status") == "Playing"
    }

    /// Show or hide for the current track and fullscreen state.
    pub fn sync_visible(&mut self) {
        if self.has_track() {
            self.panel.show();
        } else {
            self.panel.hide();
        }
    }

    pub fn apply(&mut self, topic: &str, v: Value) {
        if topic == "ambient:palette" {
            // The card takes the cover's first colour, kept dark so the white type still reads (Liner's look).
            // Glassy: a see-through card washed with the cover's colours, its rim glowing with them.
            let pal = serde_json::from_value::<Vec<[f32; 3]>>(v).ok().filter(|p| !p.is_empty());
            let pal = pal.map(|p| [p[0], p[p.len().min(2) - 1], p[p.len().min(3) - 1]]);
            self.panel.ambient = pal;
            self.panel.body = pal.map(|p| p[0].map(|x| 0.04 + x * 0.22));
            // The opaque cover fill draws the whole card: no glass under it, whose rim showed as a jagged line at the edge.
            self.panel.opacity = if pal.is_some() && !self.panel.is_live() { 0.0 } else { 1.0 };
            self.panel.redraw();
            return;
        }
        if topic == "lyrics" {
            if v.get("key").and_then(Value::as_str) == Some(self.asked.as_str()) {
                self.lyrics = v.get("lines").and_then(|l| serde_json::from_value(l.clone()).ok()).unwrap_or_default();
                self.panel.redraw();
            }
            return;
        }
        if self.data.apply(topic, v) {
            self.sync_visible();
            self.panel.redraw();
        }
    }

    /// Input for the island's window; true = right-clicked, put it back on the dock. A left press on the art or text
    /// starts Windows' move loop.
    pub fn window_event(&mut self, event: &WindowEvent) -> bool {
        if let WindowEvent::Moved(p) = event {
            self.panel.moved((p.x, p.y));
            // Only a move by hand is saved (and checked against the dock): a resize on a new track or the large player
            // also moves the window, and once sent the island back to the dock under it.
            if self.dragged && self.hold.is_some() {
                self.save_at = Some(Instant::now() + std::time::Duration::from_millis(80));
            }
            return false;
        }
        if let WindowEvent::MouseInput { state: ElementState::Pressed, button, .. } = event {
            if *button == MouseButton::Right {
                return true;
            }
            if *button == MouseButton::Left && crate::widgets::ui::inside(self.grip, self.panel.input.cursor) {
                // Moved by hand, not by Windows' move loop: that loop activated the card and freed the cursor of the
                // game in front (League of Legends lost its lock on the screen).
                if let Some(c) = crate::overlay::cursor() {
                    self.hold = Some((c, self.panel.pos));
                    self.moved = false;
                }
                return false;
            }
        }
        if let Some((start, from)) = self.hold {
            match event {
                WindowEvent::CursorMoved { .. } => {
                    if let Some(c) = crate::overlay::cursor() {
                        let to = (from.0 + c.0 - start.0, from.1 + c.1 - start.1);
                        if to != self.panel.pos {
                            self.dragged = true;
                            self.moved = true;
                            self.panel.place(to);
                            self.save_at = Some(Instant::now() + std::time::Duration::from_millis(80));
                        }
                    }
                }
                WindowEvent::MouseInput { state: ElementState::Released, button: MouseButton::Left, .. } => {
                    self.hold = None;
                    // A click that did not move the card: small player <-> large one.
                    if !self.moved {
                        self.big = !self.big;
                        self.panel.redraw();
                    }
                }
                _ => {}
            }
        }
        if self.panel.window_event(event, None) {
            self.panel.redraw();
        }
        false
    }

    /// Where the card sits now, for `kv.island_pos`.
    pub fn pos_json(&self) -> String {
        serde_json::json!({ "x": self.panel.pos.0, "y": self.panel.pos.1 }).to_string()
    }

    /// The play position now (ms): the last report, moved on by the time since while playing.
    fn position(m: &Value) -> i64 {
        let at = num(m, "positionAt").unwrap_or(0.0) as i64;
        let elapsed = if text(m, "status") == "Playing" && at > 0 { (chrono::Utc::now().timestamp_millis() - at).max(0) } else { 0 };
        num(m, "positionMs").unwrap_or(0.0) as i64 + elapsed
    }

    /// Takes the reported track on screen when it is the same one, or a new one that is ready (or late).
    /// Some(s): look again in that long (a new track still loading).
    fn commit(&mut self) -> Option<f32> {
        let l = self.media().clone();
        let (nt, st) = (text(&l, "title").to_string(), text(&self.shown, "title").to_string());
        if st.is_empty() || (nt == st && text(&l, "artist") == text(&self.shown, "artist")) {
            if !nt.is_empty() || st.is_empty() {
                self.shown = l;
            }
            self.waiting = None;
            return None;
        }
        if nt.is_empty() {
            return None;
        }
        let ready = !text(&l, "thumbnail").is_empty() && !text(&l, "artist").is_empty();
        let since = *self.waiting.get_or_insert_with(Instant::now);
        if ready || since.elapsed().as_secs_f32() > SWAP_WAIT {
            self.leaving = Some(std::mem::replace(&mut self.shown, l));
            self.swap_at = Some(Instant::now());
            self.waiting = None;
            None
        } else {
            Some(0.15)
        }
    }

    pub fn draw(&mut self, style: &Style) -> Frame {
        let recheck = self.commit();
        // The live state (status, position, abilities) with the track on screen.
        let mut m = self.media().clone();
        if let (Some(o), Some(s)) = (m.as_object_mut(), self.shown.as_object()) {
            for k in ["title", "artist", "album", "thumbnail", "durationMs"] {
                if let Some(v) = s.get(k) {
                    o.insert(k.into(), v.clone());
                }
            }
        }
        let swap = self.swap_at.map_or(1.0, |t| (t.elapsed().as_secs_f32() / SWAP_S).min(1.0));
        if swap >= 1.0 {
            self.leaving = None;
            self.swap_at = None;
        }
        let swap_e = 1.0 - (1.0 - swap).powi(3);
        let leaving = self.leaving.clone();
        let dir = self.dir;
        let mut skipped: Option<f32> = None;
        // Lyrics: asked once per track while the setting is on; the card grows a line while there are some.
        let mut ask = None;
        let show = style.settings.show_lyrics;
        let key = lyrics_key(text(&m, "artist"), text(&m, "title"));
        if show && !text(&m, "title").is_empty() && key != self.asked {
            self.asked = key.clone();
            self.lyrics.clear();
            let dur_ms = num(&m, "durationMs").unwrap_or(0.0).round() as i64;
            ask = Some(Act::Lyrics(text(&m, "artist").into(), text(&m, "title").into(), text(&m, "album").into(), dur_ms, text(&m, "sourceApp").into()));
        }
        let lyrics = if show && key == self.asked { self.lyrics.as_slice() } else { &[] };
        let (lyric_alpha, lyric_wake) = if lyrics.is_empty() {
            self.lyrics_pause = Default::default();
            (0.0, None)
        } else {
            self.lyrics_pause.sample(text(&m, "status") == "Paused", chrono::Utc::now().timestamp_millis(), crate::motion::reduced())
        };
        let has_lyrics = lyric_alpha > 0.0;
        let recheck = recheck.into_iter().chain(lyric_wake.filter(|_| self.panel.shown)).reduce(f32::min);
        self.panel.resize(if self.big { (BIG.0, if has_lyrics { BIG.1 + LYRIC_BIG } else { BIG.1 }) } else { (W, if has_lyrics { H + LYRIC_H } else { H }) });
        let pos = Self::position(&m);
        let line = lucent_core::providers::lyrics::current(lyrics, pos);
        let next_at = lyrics.get(line.map_or(0, |i| i + 1)).map(|l| l.0);
        // The current line lit whole once it starts (`sung`); a line wider than the card scrolls over its time.
        let line_t = line.map_or(0.0, |i| lucent_core::providers::lyrics::sung(lyrics, i, pos));
        let line_p = line.map_or(0.0, |i| lucent_core::providers::lyrics::progress(lyrics, i, pos));
        let line_text = line.map(|i| lyrics[i].1.clone()).unwrap_or_default();
        // The ♪ of an instrumental gap is not sung: drawn whole.
        let fill = if line_text.is_empty() { 1.0 } else { line_t };
        let filling = !line_text.is_empty() && line_t < 1.0;
        let next_text = lyrics.get(line.map_or(0, |i| i + 1)).map(|l| l.1.clone()).unwrap_or_default();
        if line != self.line_on {
            self.line_prev = self.line_on.and_then(|i| lyrics.get(i)).map(|l| l.1.clone()).unwrap_or_default();
            self.line_on = line;
            self.line_at = Some(Instant::now());
        }
        // 0 -> 1 over 320 ms, eased out (cubic).
        let slide = self.line_at.map_or(1.0, |t| (t.elapsed().as_secs_f32() / 0.32).min(1.0));
        let slide_e = 1.0 - (1.0 - slide).powi(3);
        let prev = self.line_prev.clone();
        let playing = self.playing();
        let mut grip = [0.0; 4];
        let mut scrolling = false;
        let pal = self.panel.ambient;
        // Live glass: the desktop behind, tinted by the cover (iOS). The cover backdrop is only the fallback.
        let live = self.panel.is_live();
        let data = std::mem::take(&mut self.data);
        let vol = &mut self.vol;
        if self.big {
            let cover = text(&m, "thumbnail").to_string();
            // The track on screen, cover included (the poller leaves an unchanged cover out of its reports).
            let mut big_data = data.clone();
            big_data.apply("media:state", m.clone());
            let mut theme = style.theme.clone();
            if !live && (pal.is_some() || !cover.is_empty()) {
                theme.text = [1.0; 4];
                theme.muted = [1.0, 1.0, 1.0, 0.62];
            }
            let style = Style { theme: &theme, ..*style };
            let mut out = self.panel.draw(&style, &big_data, |ui, r| {
                // The small player's background: the cover's colours, then the blurred, darkened cover with a sheen.
                if let Some(p) = pal.filter(|_| !live) {
                    let c = |c: [f32; 3]| [c[0] * 0.55 + 0.06, c[1] * 0.55 + 0.06, c[2] * 0.55 + 0.06, 1.0];
                    ui.quad(Quad::new(r[0], r[1], r[2], r[3], [0.0; 4]).radius(RADIUS).ramp(1.0, [0.0, 0.5, 1.0], [c(p[0]), c(p[1]), c(p[2])]));
                }
                if !live && !cover.is_empty() && ui.picture_blurred(&cover_key(&cover), &cover, r, RADIUS, 4.0) {
                    ui.quad(Quad::new(r[0], r[1], r[2], r[3], [0.0, 0.0, 0.0, 0.42]).radius(RADIUS));
                    ui.quad(Quad::new(r[0], r[1], r[2], r[3], [0.0; 4]).radius(RADIUS).ramp(0.0, [0.0, 0.45, 1.0], [[1.0, 1.0, 1.0, 0.16], [1.0, 1.0, 1.0, 0.03], [1.0, 1.0, 1.0, 0.0]]));
                }
                vol.backdrop(ui, r, RADIUS);
                let player = [r[0], r[1], r[2], BIG.1];
                crate::widgets::DockWidget::expanded(vol, ui, player);
                ui.toggle_flyout = false;
                if has_lyrics {
                    // Under the transport: the sung line (bold, slides in from the top) and the next one, muted.
                    let lw = r[2] - 28.0;
                    let lx = ui.at(r, 14.0, lw);
                    let band = [lx, r[1] + BIG.1, lw, LYRIC_BIG - 8.0];
                    let shown = if line_text.is_empty() { "\u{266A}".to_string() } else { format!("{}{line_text}", lucent_render::DISPLAY) };
                    let full = ui.measure(&shown, 15.0, 700);
                    let off = if full > lw { (full - lw) * ((line_p - 0.15) / 0.7).clamp(0.0, 1.0) } else { 0.0 };
                    let rtl = ui.rtl();
                    let x = if rtl { lx + lw - full + off } else { lx - off };
                    let ly = band[1] + 14.0; // cy: the line's centre
                    scrolling = playing && full > lw;
                    ui.clipped(band, |ui| {
                        if slide < 1.0 && !prev.is_empty() {
                            let p = format!("{}{prev}", lucent_render::DISPLAY);
                            let px = if rtl { lx + lw - ui.measure(&p, 15.0, 700) } else { lx };
                            ui.text(&p, 15.0, 700, px.max(lx - 400.0), ly + slide_e * 22.0, [1.0, 1.0, 1.0, (1.0 - slide_e) * lyric_alpha]);
                        }
                        let ink = if line_text.is_empty() { 0.62 } else { 1.0 };
                        ui.karaoke(&shown, 15.0, 700, x, ly - (1.0 - slide_e) * 22.0, [1.0, 1.0, 1.0, ink * slide_e * lyric_alpha], fill);
                        if !next_text.is_empty() {
                            ui.label(&next_text, 12.5, 500, lx, lw, ly + 23.0, Align::Start, [1.0, 1.0, 1.0, 0.5 * slide_e * lyric_alpha]);
                        }
                    });
                }
                // The art and title row moves the card; a click there makes it small again.
                grip = [r[0], r[1], r[2], 84.0];
            });
            self.data = data;
            self.grip = grip;
            if let Some(w) = recheck {
                out.wake = Some(out.wake.map_or(w, |o| o.min(w)));
            }
            if let Some(a) = ask {
                out.acts.push(a);
            }
            if let (Some(t), true) = (next_at, playing && self.panel.shown) {
                let wait = ((t - pos).max(30) as f32) / 1000.0;
                out.wake = Some(out.wake.map_or(wait, |w| w.min(wait)));
            }
            if has_lyrics && (scrolling || slide < 1.0) && self.panel.shown {
                out.wake = Some(out.wake.map_or(1.0 / FPS, |w| w.min(1.0 / FPS)));
            }
            if filling && has_lyrics && playing && self.panel.shown {
                out.wake = Some(out.wake.map_or(1.0 / FILL_FPS, |w| w.min(1.0 / FILL_FPS)));
            }
            return out;
        }
        let mut out = self.panel.draw(style, &data, |ui, r| {
            vol.wheel(ui, r, &m);
            let cx = ui.cx;
            let white = [1.0; 4];
            let muted = [1.0, 1.0, 1.0, 0.62];
            let rtl = ui.rtl();
            if has_lyrics {
                // Liner's black band: it runs under the opaque player, whose rounded bottom corners sit on it.
                // One rounded rectangle for the whole card: black from the top, so the player's rounded bottom corners never notch the sides.
                // Under live glass the band starts below the player (black behind the glass would darken it).
                let top = if live { H } else { 0.0 };
                ui.quad(Quad::new(r[0], r[1] + top, r[2], r[3] - top, [0.0, 0.0, 0.0, 0.92 * lyric_alpha]).radius(RADIUS));
            }
            if let Some(p) = pal.filter(|_| !live) {
                // A matte, faded fill in the cover's colours, left to right (opaque: no glass shows through).
                let c = |c: [f32; 3], _: f32| [c[0] * 0.55 + 0.06, c[1] * 0.55 + 0.06, c[2] * 0.55 + 0.06, 1.0];
                let ends = if rtl { [c(p[2], 0.5), c(p[1], 0.42), c(p[0], 0.5)] } else { [c(p[0], 0.5), c(p[1], 0.42), c(p[2], 0.5)] };
                ui.quad(Quad::new(r[0], r[1], r[2], if has_lyrics { H } else { r[3] }, [0.0; 4]).radius(RADIUS).ramp(1.0, [0.0, 0.5, 1.0], ends));
            }
            // Liner's backdrop: the cover itself, cropped to the player, heavily blurred and darkened (the matte fill above stays while it loads).
            let cover = text(&m, "thumbnail");
            let top = [r[0], r[1], r[2], if has_lyrics { H } else { r[3] }];
            if !live && !cover.is_empty() && ui.picture_blurred(&cover_key(cover), cover, top, RADIUS, 4.0) {
                ui.quad(Quad::new(top[0], top[1], top[2], top[3], [0.0, 0.0, 0.0, 0.42]).radius(RADIUS));
                // Glass sheen: light from the top, fading out by the middle.
                ui.quad(Quad::new(top[0], top[1], top[2], top[3], [0.0; 4]).radius(RADIUS).ramp(0.0, [0.0, 0.45, 1.0], [[1.0, 1.0, 1.0, 0.16], [1.0, 1.0, 1.0, 0.03], [1.0, 1.0, 1.0, 0.0]]));
            }
            // Live glass under a dark cover: black edges.
            let edge = if live { pal.as_ref().map_or(0.0, crate::dock::music_edge) } else { 0.0 };
            if edge > 0.01 {
                ui.quad(Quad::new(r[0], r[1], r[2], r[3], [0.0; 4]).radius(RADIUS).border(1.5, [0.0, 0.0, 0.0, edge]));
            }
            // Right after a wheel notch: the volume on the background, under the content.
            vol.backdrop(ui, [r[0], r[1], r[2], if has_lyrics { H } else { r[3] }], RADIUS);
            let cy = r[1] + H / 2.0;
            let tx = INSET + ART + 12.0;
            let tw = r[2] - tx - CONTROLS - 8.0;
            // Art, title and artist of one track, `dx` px aside (the skip slide), faded by `a`.
            let track = |ui: &mut Ui, t: &Value, dx: f32, a: f32| {
                let rr = [r[0] + dx, r[1], r[2], r[3]];
                let art = [ui.at(rr, INSET, ART), r[1] + INSET, ART, ART];
                let thumb = text(t, "thumbnail");
                ui.quad(Quad::new(art[0], art[1], art[2], art[3], with_alpha(cx.theme.card_hover, a)).radius(RADIUS - INSET));
                if thumb.is_empty() || !ui.picture(&cover_key(thumb), thumb, art, true, RADIUS - INSET) {
                    ui.music_note(art, with_alpha(cx.theme.text, a));
                }
                // Title and artist first: the controls' panel then covers the end of a long title (Liner).
                let (title, artist) = (text(t, "title"), text(t, "artist"));
                // No artist (browsers often send none): the title sits in the middle.
                let ty = if artist.is_empty() { cy } else { cy - 7.0 };
                let x0 = ui.at(rr, tx, tw);
                ui.label(title, 13.0, 700, x0, tw, ty, Align::Start, with_alpha(white, a));
                ui.label(artist, 11.0, 400, x0, tw, cy + 9.0, Align::Start, with_alpha(muted, a));
            };
            // Clipped short of the controls: the leaving track slides out under them, the new one in.
            let band = [r[0], r[1], r[2] - CONTROLS - 4.0, H];
            let flip = if rtl { -1.0 } else { 1.0 };
            ui.clipped(band, |ui| {
                if let Some(old) = &leaving {
                    track(ui, old, -dir * flip * swap_e * band[2], 1.0 - swap_e);
                    track(ui, &m, dir * flip * (1.0 - swap_e) * band[2], swap_e);
                } else {
                    track(ui, &m, 0.0, 1.0);
                }
            });
            if swap < 1.0 {
                ui.moving = true;
            }
            // Transport, plain white.
            let mut x = r[2] - CONTROLS;
            for (cmd, g, can) in [
                (MediaCommand::Previous, glyph::PREV, flag(&m, "canPrevious")),
                (MediaCommand::TogglePlayPause, if playing { glyph::PAUSE } else { glyph::PLAY }, true),
                (MediaCommand::Next, glyph::NEXT, flag(&m, "canNext")),
            ] {
                let b = [ui.at(r, x, BTN), cy - BTN / 2.0, BTN, BTN];
                let size = if cmd == MediaCommand::TogglePlayPause { 16.0 } else { 13.0 };
                if ui.icon_button(b, g, size, if can { ui.media_ink(white) } else { muted }, None) && can {
                    match cmd {
                        MediaCommand::Next => skipped = Some(1.0),
                        MediaCommand::Previous => skipped = Some(-1.0),
                        _ => {}
                    }
                    ui.act(Act::Media(cmd));
                }
                x += BTN + 2.0;
            }
            // Corner: open the app that plays, ending where the Next button starts (#159).
            crate::widgets::media::open_source(ui, [ui.at(r, r[2] - 17.0, 15.0), r[1] + 1.0, 15.0, 11.0], &m, muted);
            // The grip: art and text.
            let gw = r[2] - CONTROLS;
            grip = [ui.at(r, 0.0, gw), r[1], gw, r[3]];
            if has_lyrics {
                // The current line under the player, Liner's way: white, bold, one line (the instrumental gaps: ♪).
                let lw = r[2] - 2.0 * (INSET + 2.0);
                // Display face (Segoe UI Variable), Liner's look; the marker is stripped by the renderer.
                let shown = if line_text.is_empty() { "\u{266A}".to_string() } else { format!("{}{line_text}", lucent_render::DISPLAY) };
                let ly = r[1] + H + LYRIC_H / 2.0 - 6.0;
                let full = ui.measure(&shown, 14.0, 700);
                let lx = ui.at(r, INSET + 2.0, lw);
                // A line wider than the card slides from right to left as it is sung, held still at both ends.
                let off = if full > lw { (full - lw) * ((line_p - 0.15) / 0.7).clamp(0.0, 1.0) } else { 0.0 };
                let x = if rtl { lx + lw - full + off } else { lx - off };
                // The lyrics band: the old line slides down and fades out, the new one comes down from the top.
                let band = [lx, r[1] + H, lw, LYRIC_H];
                let ink = if line_text.is_empty() { muted } else { white };
                scrolling = playing && full > lw;
                ui.clipped(band, |ui| {
                    if slide < 1.0 && !prev.is_empty() {
                        let a = (1.0 - slide_e) * lyric_alpha;
                        let px = if rtl { lx + lw - ui.measure(&format!("{}{prev}", lucent_render::DISPLAY), 14.0, 700) } else { lx };
                        ui.text(&format!("{}{prev}", lucent_render::DISPLAY), 14.0, 700, px.max(lx - 400.0), ly + slide_e * LYRIC_H * 0.8, [1.0, 1.0, 1.0, a]);
                    }
                    let y = ly - (1.0 - slide_e) * LYRIC_H * 0.8;
                    ui.karaoke(&shown, 14.0, 700, x, y, with_alpha(ink, slide_e * lyric_alpha), fill);
                });
            }
        });
        self.data = data;
        self.grip = grip;
        if let Some(d) = skipped {
            self.dir = d;
        }
        // A new track still loading: look again soon (the old one stays meanwhile).
        if let Some(w) = recheck {
            out.wake = Some(out.wake.map_or(w, |o| o.min(w)));
        }
        if let Some(a) = ask {
            out.acts.push(a);
        }
        // Wake for the next lyrics line while playing.
        if let (Some(t), true) = (next_at, playing && self.panel.shown) {
            let wait = ((t - pos).max(30) as f32) / 1000.0;
            out.wake = Some(out.wake.map_or(wait, |w| w.min(wait)));
        }
        if has_lyrics && (scrolling || slide < 1.0) && self.panel.shown {
            out.wake = Some(out.wake.map_or(1.0 / FPS, |w| w.min(1.0 / FPS)));
        }
        if filling && has_lyrics && playing && self.panel.shown {
            out.wake = Some(out.wake.map_or(1.0 / FILL_FPS, |w| w.min(1.0 / FILL_FPS)));
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lyrics_hold_for_half_a_second_before_fading_on_pause() {
        let mut fade = PauseFade::default();
        assert_eq!(fade.sample(true, 1_000, false), (1.0, Some(0.5)));
        assert_eq!(fade.sample(true, 1_499, false).0, 1.0);
        assert_eq!(fade.sample(true, 1_660, false).0, 0.5);
        assert_eq!(fade.sample(true, 1_820, false), (0.0, None));
        assert_eq!(fade.sample(false, 1_820, false).0, 0.0);
        assert_eq!(fade.sample(false, 2_140, false), (1.0, None));
        assert_eq!(fade.sample(true, 3_000, true).0, 1.0);
        assert_eq!(fade.sample(true, 3_500, true), (0.0, None));
    }
    #[test]
    fn a_saved_position_needs_both_coordinates() {
        assert_eq!(saved_pos(None), None);
        assert_eq!(saved_pos(Some("{\"x\":10}")), None);
        assert_eq!(saved_pos(Some("not json")), None);
    }
}
