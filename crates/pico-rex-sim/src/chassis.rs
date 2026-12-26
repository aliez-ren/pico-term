//! ClockworkPi PicoCalc hardware chassis & interactive 67-key keyboard renderer
//! for `pico-rex-sim`.
//!
//! All geometry is measured from ClockworkPi's official front-view product render
//! (<https://www.clockworkpi.com/picocalc>) and kept in that picture's own pixel
//! coordinates ("units"), so any number below can be checked against the photo.
//! [`Painter`] maps units to buffer pixels such that the 320x320 LCD lands on an exact
//! integer scale; everything else is drawn as anti-aliased signed-distance shapes.
//!
//! - True device proportions: gunmetal shell with chamfered rim, `clockwork` badge,
//!   `ON/OFF` legend, recessed glass with power LED + vertical `PicoCalc` logo
//! - All 67 keys with the real legends (white / green Shift layer / yellow Alt layer)
//! - Mouse hover, click-to-type with hold repeat, sticky modifiers (`Shift`/`Ctrl`/`Alt`/`CapsLK`),
//!   and real-time physical keyboard mirroring (keys depress & illuminate as you type)

use std::time::{Duration, Instant};

use fontdue::{Font, FontSettings};
use minifb::{Key as FbKey, MouseButton, MouseMode, Window};
use pico_rex_core::font::{FONT_LINE_H, lookup_glyph};
use pico_rex_core::key::Key;
use pico_rex_core::renderer::{SCREEN_H, SCREEN_W};

const FLASH_MIN_MS: u64 = 95;
const MOUSE_REPEAT_DELAY_MS: u64 = 380;
const MOUSE_REPEAT_RATE_MS: u64 = 55;

// ---------------------------------------------------------------------------
// Geometry, in reference-picture units
// ---------------------------------------------------------------------------

/// Axis-aligned box `(x0, y0, x1, y1)`.
type Bounds = (f32, f32, f32, f32);

const BODY: Bounds = (5.2, 8.1, 360.2, 602.4);
const BODY_R: f32 = 19.0;
/// Everything drawn, including the desk margin around the body.
const CANVAS: Bounds = (-2.0, 1.0, 367.4, 610.0);
const GLASS: Bounds = (30.6, 42.6, 334.4, 315.6);
const LCD_ORIGIN: (f32, f32) = (60.0, 58.8);
const LCD_SIDE: f32 = 242.2;
const DPAD_CENTER: (f32, f32) = (71.6, 363.9);
const DPAD_WELL: Bounds = (33.6, 325.8, 110.0, 401.4);
const DECK: Bounds = (26.6, 329.0, 339.0, 573.4);
/// Embossed outline around the keyboard (bevelled corners); it steps around the D-pad.
const DECK_OUTLINE: [(f32, f32); 12] = [
    (120.6, 329.0),
    (336.4, 329.0),
    (339.0, 331.6),
    (339.0, 570.8),
    (336.4, 573.4),
    (29.2, 573.4),
    (26.6, 570.8),
    (26.6, 412.2),
    (29.2, 409.6),
    (114.4, 409.6),
    (118.0, 406.0),
    (118.0, 331.6),
];

/// Black gap between a keycap and the shell cut-out around it.
const KEY_GAP: f32 = 1.35;
const KEY_R: f32 = 3.2;
const COL_X0: f32 = 32.4;
const COL_PITCH: f32 = 30.5;
const KEY_W: f32 = 26.6;
const KEY_H: f32 = 26.6;

// ---------------------------------------------------------------------------
// Colours (sampled from the same picture)
// ---------------------------------------------------------------------------

const COL_DESK: u32 = 0x1B1E20;
const COL_SHELL_TOP: u32 = 0x43484A;
const COL_SHELL_BOT: u32 = 0x3D4243;
const COL_CHAMFER_TOP: u32 = 0x909397;
const COL_CHAMFER_SIDE: u32 = 0x7E8386;
const COL_CHAMFER_BOT: u32 = 0x6C7174;
const COL_BACK_SHELL: u32 = 0x56707F;
const COL_GLASS: u32 = 0x07090C;
const COL_GAP: u32 = 0x030407;
const COL_EDGE_LIGHT: u32 = 0x7D8386;
const COL_EDGE_DARK: u32 = 0x24272A;

const COL_KEY_TOP: u32 = 0x4A5052;
const COL_KEY_BOT: u32 = 0x42474A;
const COL_KEY_HOVER: u32 = 0x5C6467;
const COL_KEY_PRESSED: u32 = 0x23678D;
const COL_KEY_LATCHED: u32 = 0x1F5E4A;
const COL_GLOW_PRESSED: u32 = 0x5CE1FF;
const COL_GLOW_LATCHED: u32 = 0x35DB9A;

const COL_WHITE: u32 = 0xE6E4E7;
const COL_GREEN: u32 = 0x0CD391;
const COL_YELLOW: u32 = 0xE9C84A;
const COL_BADGE: u32 = 0xC3C2C6;
const COL_LED: u32 = 0x50E65A;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Dir {
    Up,
    Down,
    Left,
    Right,
}

impl Dir {
    /// Rotates a D-pad-centred offset into the `Up` wedge's frame.
    fn to_up(self, dx: f32, dy: f32) -> (f32, f32) {
        match self {
            Self::Up => (dx, dy),
            Self::Down => (-dx, -dy),
            Self::Left => (-dy, dx),
            Self::Right => (dy, -dx),
        }
    }

    /// Inverse of [`Dir::to_up`].
    fn from_up(self, dx: f32, dy: f32) -> (f32, f32) {
        match self {
            Self::Up => (dx, dy),
            Self::Down => (-dx, -dy),
            Self::Left => (dy, -dx),
            Self::Right => (-dy, dx),
        }
    }
}

#[derive(Clone, Copy, PartialEq)]
enum KeyShape {
    Rect(Bounds),
    Dpad(Dir),
}

impl KeyShape {
    /// Signed distance to the cut-out edge (negative inside).
    fn sdf(&self, x: f32, y: f32) -> f32 {
        match *self {
            Self::Rect(b) => sd_round_rect(b, KEY_R, x, y),
            Self::Dpad(dir) => {
                const R: f32 = 3.5;
                // Right-angled wedge, inset by the corner radius.
                const WEDGE: [(f32, f32); 3] = [(-22.4, -30.9), (22.4, -30.9), (0.0, -8.5)];
                let (dx, dy) = dir.to_up(x - DPAD_CENTER.0, y - DPAD_CENTER.1);
                sd_polygon(&WEDGE, dx, dy) - R
            }
        }
    }

    fn bounds(&self) -> Bounds {
        match *self {
            Self::Rect(b) => b,
            Self::Dpad(dir) => {
                let (ax, ay) = dir.from_up(-26.0, -34.5);
                let (bx, by) = dir.from_up(26.0, -4.9);
                let (cx, cy) = DPAD_CENTER;
                (cx + ax.min(bx), cy + ay.min(by), cx + ax.max(bx), cy + ay.max(by))
            }
        }
    }

    fn contains(&self, x: f32, y: f32) -> bool {
        self.sdf(x, y) <= 0.0
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ModKind {
    Shift,
    Ctrl,
    Alt,
}

#[derive(Clone, Copy)]
enum KeyBehavior {
    Char { normal: char, shifted: char },
    Special { normal: Key, shifted: Option<Key> },
    Modifier(ModKind),
}

/// What is silk-screened on a keycap.
#[derive(Clone, Copy)]
enum Legend {
    Arrow(Dir),
    /// Single large glyph, e.g. `Q`.
    Letter(&'static str),
    /// Large white glyph + green Shift glyph, e.g. `1 !`.
    Pair(&'static str, &'static str),
    /// Small white word + green Shift word, e.g. `Esc Brk`.
    Words(&'static str, &'static str),
    /// Single word in the given colour and size.
    Word(&'static str, u32, f32),
    /// `-` / `_`, which sit at different heights on the real cap.
    Dashes,
    /// `,` / `<` and `.` / `>`, squeezed below the yellow brightness icon.
    Punct(&'static str, &'static str),
    Back,
    Enter,
    Space,
}

#[derive(Clone, Copy)]
struct KeyDef {
    shape: KeyShape,
    legend: Legend,
    fb_keys: &'static [FbKey],
    behavior: KeyBehavior,
}

#[derive(Clone, Copy, Default, PartialEq, Eq)]
struct KeyVisual {
    pressed: bool,
    latched: bool,
    hovered: bool,
}

pub struct PicoCalcChassis {
    painter: Painter,
    /// Shell with every key idle; dirty keys are restored from here.
    base_buf: Vec<u32>,
    fonts: Fonts,
    lcd_scale: usize,
    lcd_px: (usize, usize),
    keys: Vec<KeyDef>,
    drawn: Vec<KeyVisual>,
    phys_down: Vec<bool>,
    flash_until: Vec<Option<Instant>>,
    hovered_idx: Option<usize>,
    mouse_down_idx: Option<usize>,
    mouse_was_down: bool,
    mouse_next_repeat: Option<Instant>,
    pub latched_shift: bool,
    pub latched_ctrl: bool,
    pub latched_alt: bool,
    pub ime_active: bool,
}

/// Buffer size in pixels when each LCD pixel covers `lcd_scale` buffer pixels.
/// Kept even so a 2x (Retina) window maps 1:1 onto physical pixels.
pub fn buffer_size(lcd_scale: usize) -> (usize, usize) {
    let u = units_to_px(lcd_scale);
    let even = |v: f32| (v.ceil() as usize).next_multiple_of(2);
    (even((CANVAS.2 - CANVAS.0) * u), even((CANVAS.3 - CANVAS.1) * u))
}

/// Largest integer LCD scale whose whole chassis fits in `avail_h_px` physical pixels.
pub fn fit_lcd_scale(avail_h_px: usize) -> usize {
    (1..=4).rev().find(|&s| buffer_size(s).1 <= avail_h_px).unwrap_or(1)
}

fn units_to_px(lcd_scale: usize) -> f32 {
    (SCREEN_W * lcd_scale) as f32 / LCD_SIDE
}

impl PicoCalcChassis {
    pub fn new(lcd_scale: usize) -> Self {
        let lcd_scale = lcd_scale.max(1);
        let fonts = Fonts::load();
        let keys = build_picocalc_keys();
        let n = keys.len();

        let mut painter = Painter::new(lcd_scale);
        render_static_shell(&mut painter, &fonts);
        for k in &keys {
            draw_key(&mut painter, &fonts, k, KeyVisual::default());
        }
        let (lx, ly) = painter.to_px(LCD_ORIGIN.0, LCD_ORIGIN.1);

        Self {
            base_buf: painter.buf.clone(),
            painter,
            fonts,
            lcd_scale,
            lcd_px: (lx.round() as usize, ly.round() as usize),
            keys,
            drawn: vec![KeyVisual::default(); n],
            phys_down: vec![false; n],
            flash_until: vec![None; n],
            hovered_idx: None,
            mouse_down_idx: None,
            mouse_was_down: false,
            mouse_next_repeat: None,
            latched_shift: false,
            latched_ctrl: false,
            latched_alt: false,
            ime_active: false,
        }
    }

    /// Frame buffer size in pixels.
    pub fn size(&self) -> (usize, usize) {
        (self.painter.w, self.painter.h)
    }

    pub fn flash_key(&mut self, fb: FbKey, now: Instant) {
        let until = now + Duration::from_millis(FLASH_MIN_MS);
        for (i, k) in self.keys.iter().enumerate() {
            if k.fb_keys.contains(&fb) {
                self.flash_until[i] = Some(until);
            }
        }
    }

    /// Mirrors physical Mac keyboard state onto the PicoCalc keys (with a short minimum
    /// flash duration so quick key taps stay clearly visible on screen).
    pub fn sync_physical_keys(&mut self, window: &Window, pressed_this_frame: &[FbKey], now: Instant) {
        let flash_end = now + Duration::from_millis(FLASH_MIN_MS);
        for (i, kdef) in self.keys.iter().enumerate() {
            let down = kdef.fb_keys.iter().any(|&fk| window.is_key_down(fk));
            let tapped = kdef
                .fb_keys
                .iter()
                .any(|fk| pressed_this_frame.contains(fk));
            self.phys_down[i] = down;
            if down || tapped {
                self.flash_until[i] = Some(flash_end);
            }
        }
    }

    /// Combines physical and mouse-latched modifiers, and returns emitted `Key` events
    /// from mouse clicking/holding on the 67 virtual PicoCalc keys.
    pub fn handle_mouse(
        &mut self,
        window: &Window,
        phys_ctrl: bool,
        phys_shift: bool,
        phys_alt: bool,
        now: Instant,
    ) -> Vec<Key> {
        let mut emitted = Vec::new();
        let pos = window.get_mouse_pos(MouseMode::Clamp);
        // Mouse is in window points; the frame buffer is in physical pixels.
        let (win_w, win_h) = window.get_size();
        let hovered = pos.and_then(|(mx, my)| {
            let px = mx * self.painter.w as f32 / win_w.max(1) as f32;
            let py = my * self.painter.h as f32 / win_h.max(1) as f32;
            let (x, y) = self.painter.to_units(px, py);
            self.keys.iter().position(|k| k.shape.contains(x, y))
        });
        self.hovered_idx = hovered;

        let left_down = window.get_mouse_down(MouseButton::Left);
        if left_down && !self.mouse_was_down {
            // Fresh mouse press
            self.mouse_down_idx = hovered;
            if let Some(idx) = hovered {
                self.flash_until[idx] = Some(now + Duration::from_millis(FLASH_MIN_MS));
                if let Some(k) = self.activate_virtual_key(idx, phys_ctrl, phys_shift, phys_alt) {
                    emitted.push(k);
                    self.mouse_next_repeat =
                        Some(now + Duration::from_millis(MOUSE_REPEAT_DELAY_MS));
                } else {
                    self.mouse_next_repeat = None;
                }
            }
        } else if left_down && self.mouse_was_down {
            // Held mouse button: auto-repeat non-modifier key if still over same key
            if let (Some(idx), Some(next_at)) = (self.mouse_down_idx, self.mouse_next_repeat) {
                if hovered == Some(idx) && now >= next_at {
                    self.flash_until[idx] = Some(now + Duration::from_millis(FLASH_MIN_MS));
                    if let Some(k) = self.activate_virtual_key(idx, phys_ctrl, phys_shift, phys_alt) {
                        emitted.push(k);
                    }
                    self.mouse_next_repeat =
                        Some(now + Duration::from_millis(MOUSE_REPEAT_RATE_MS));
                }
            }
        } else {
            self.mouse_down_idx = None;
            self.mouse_next_repeat = None;
        }
        self.mouse_was_down = left_down;
        emitted
    }

    /// Consumes mouse-latched modifiers when a physical key is typed as well.
    pub fn effective_modifiers(
        &self,
        phys_ctrl: bool,
        phys_shift: bool,
        phys_alt: bool,
    ) -> (bool, bool, bool) {
        (
            phys_ctrl || self.latched_ctrl,
            phys_shift || self.latched_shift,
            phys_alt || self.latched_alt,
        )
    }

    pub fn clear_oneshot_modifiers(&mut self) {
        self.latched_shift = false;
        self.latched_ctrl = false;
        self.latched_alt = false;
    }

    fn activate_virtual_key(
        &mut self,
        idx: usize,
        phys_ctrl: bool,
        phys_shift: bool,
        phys_alt: bool,
    ) -> Option<Key> {
        let behavior = self.keys[idx].behavior;
        match behavior {
            KeyBehavior::Modifier(ModKind::Shift) => {
                self.latched_shift = !self.latched_shift;
                None
            }
            KeyBehavior::Modifier(ModKind::Ctrl) => {
                self.latched_ctrl = !self.latched_ctrl;
                None
            }
            KeyBehavior::Modifier(ModKind::Alt) => {
                self.latched_alt = !self.latched_alt;
                None
            }
            KeyBehavior::Char { normal, shifted } => {
                let ctrl = phys_ctrl || self.latched_ctrl;
                let shift = phys_shift || self.latched_shift;
                let alt = phys_alt || self.latched_alt;
                self.clear_oneshot_modifiers();

                if ctrl {
                    Some(Key::Ctrl(normal))
                } else if alt {
                    Some(Key::Alt(normal))
                } else if normal == ' ' && shift {
                    Some(Key::ShiftSpace)
                } else {
                    Some(Key::Char(if shift { shifted } else { normal }))
                }
            }
            KeyBehavior::Special { normal, shifted } => {
                let shift = phys_shift || self.latched_shift;
                self.clear_oneshot_modifiers();
                if shift {
                    Some(shifted.unwrap_or(normal))
                } else {
                    Some(normal)
                }
            }
        }
    }

    /// Composes the full frame: static shell + integer-scaled LCD + live interactive keys.
    pub fn compose(&mut self, lcd_320: &[u32], now: Instant) -> &[u32] {
        self.blit_lcd(lcd_320);

        let mut next = Vec::with_capacity(self.keys.len());
        for (i, kdef) in self.keys.iter().enumerate() {
            let flash_active = self.flash_until[i].is_some_and(|t| now < t);
            if !flash_active {
                self.flash_until[i] = None;
            }
            next.push(KeyVisual {
                pressed: self.phys_down[i] || self.mouse_down_idx == Some(i) || flash_active,
                hovered: self.hovered_idx == Some(i),
                latched: match kdef.behavior {
                    KeyBehavior::Modifier(ModKind::Shift) => self.latched_shift,
                    KeyBehavior::Modifier(ModKind::Ctrl) => self.latched_ctrl,
                    KeyBehavior::Modifier(ModKind::Alt) => self.latched_alt,
                    KeyBehavior::Special { normal: Key::CapsLock, .. } => self.ime_active,
                    _ => false,
                },
            });
        }

        if next != self.drawn {
            let idle = KeyVisual::default();
            // Restore first, draw second: D-pad wedges have overlapping bounding boxes.
            for (i, k) in self.keys.iter().enumerate() {
                if self.drawn[i] != idle || next[i] != idle {
                    self.painter.restore(&self.base_buf, k.shape.bounds());
                }
            }
            for (k, &v) in self.keys.iter().zip(&next) {
                if v != idle {
                    draw_key(&mut self.painter, &self.fonts, k, v);
                }
            }
            self.drawn = next;
        }

        &self.painter.buf
    }

    fn blit_lcd(&mut self, lcd_320: &[u32]) {
        let (s, stride) = (self.lcd_scale, self.painter.w);
        let (lx, ly) = self.lcd_px;
        for (sy, src_row) in lcd_320.chunks_exact(SCREEN_W).take(SCREEN_H).enumerate() {
            let start = (ly + sy * s) * stride + lx;
            let row = start..start + SCREEN_W * s;
            for (dst, &px) in self.painter.buf[row.clone()].chunks_exact_mut(s).zip(src_row) {
                dst.fill(px);
            }
            for i in 1..s {
                self.painter.buf.copy_within(row.clone(), start + i * stride);
            }
        }
    }

    pub fn save_ppm(&self, path: &str) -> std::io::Result<()> {
        let (w, h) = self.size();
        let mut out = Vec::with_capacity(w * h * 3 + 32);
        out.extend_from_slice(format!("P6\n{w} {h}\n255\n").as_bytes());
        for &argb in &self.painter.buf {
            out.extend_from_slice(&argb.to_be_bytes()[1..]);
        }
        std::fs::write(path, out)
    }
}

// ---------------------------------------------------------------------------
// Key table
// ---------------------------------------------------------------------------

fn build_picocalc_keys() -> Vec<KeyDef> {
    let mut keys = Vec::with_capacity(67);

    // --- 1. D-Pad ---
    let dpad: [(Dir, &'static [FbKey], Key, Option<Key>); 4] = [
        (Dir::Up, &[FbKey::Up], Key::Up, Some(Key::PageUp)),
        (Dir::Down, &[FbKey::Down], Key::Down, Some(Key::PageDown)),
        (Dir::Left, &[FbKey::Left], Key::Left, None),
        (Dir::Right, &[FbKey::Right], Key::Right, None),
    ];
    for (dir, fb_keys, normal, shifted) in dpad {
        keys.push(KeyDef {
            shape: KeyShape::Dpad(dir),
            legend: Legend::Arrow(dir),
            fb_keys,
            behavior: KeyBehavior::Special { normal, shifted },
        });
    }

    // --- 2. Wide function rows ---
    let special = |normal, shifted| KeyBehavior::Special { normal, shifted };
    let wide_rows: [(f32, [(Legend, &'static [FbKey], KeyBehavior); 5]); 2] = [
        (
            335.0,
            [
                (Legend::Words("F1", "F6"), &[FbKey::F1, FbKey::F6], special(Key::F(1), Some(Key::F(6)))),
                (Legend::Words("F2", "F7"), &[FbKey::F2, FbKey::F7], special(Key::F(2), Some(Key::F(7)))),
                (Legend::Words("F3", "F8"), &[FbKey::F3, FbKey::F8], special(Key::F(3), Some(Key::F(8)))),
                (Legend::Words("F4", "F9"), &[FbKey::F4, FbKey::F9], special(Key::F(4), Some(Key::F(9)))),
                (Legend::Words("F5", "F10"), &[FbKey::F5, FbKey::F10], special(Key::F(5), Some(Key::F(10)))),
            ],
        ),
        (
            359.4,
            [
                (Legend::Words("Esc", "Brk"), &[FbKey::Escape], special(Key::Esc, None)),
                (Legend::Words("Tab", "Home"), &[FbKey::Tab, FbKey::Home], special(Key::Tab, Some(Key::Home))),
                (Legend::Word("CapsLK", COL_WHITE, 8.6), &[FbKey::CapsLock], special(Key::CapsLock, None)),
                (Legend::Words("Del", "End"), &[FbKey::Delete, FbKey::End], special(Key::Delete, Some(Key::End))),
                (Legend::Back, &[FbKey::Backspace], special(Key::Backspace, None)),
            ],
        ),
    ];
    for (y, row) in wide_rows {
        for (i, (legend, fb_keys, behavior)) in row.into_iter().enumerate() {
            let x = 123.8 + i as f32 * 42.8;
            keys.push(KeyDef {
                shape: KeyShape::Rect((x, y, x + 38.8, y + 19.8)),
                legend,
                fb_keys,
                behavior,
            });
        }
    }

    // --- 3. 10-column grid ---
    let mut grid = |col: usize, y: f32, legend, normal, shifted, fb_keys| {
        let x = COL_X0 + col as f32 * COL_PITCH;
        keys.push(KeyDef {
            shape: KeyShape::Rect((x, y, x + KEY_W, y + KEY_H)),
            legend,
            fb_keys,
            behavior: KeyBehavior::Char { normal, shifted },
        });
    };

    let sym_specs: [(Legend, char, char, &'static [FbKey]); 7] = [
        (Legend::Pair("`", "~"), '`', '~', &[FbKey::Backquote]),
        (Legend::Pair("/", "?"), '/', '?', &[FbKey::Slash]),
        (Legend::Pair("\\", "|"), '\\', '|', &[FbKey::Backslash]),
        (Legend::Dashes, '-', '_', &[FbKey::Minus]),
        (Legend::Pair("=", "+"), '=', '+', &[FbKey::Equal]),
        (Legend::Pair("[", "{"), '[', '{', &[FbKey::LeftBracket]),
        (Legend::Pair("]", "}"), ']', '}', &[FbKey::RightBracket]),
    ];
    for (i, (legend, n, s, fb)) in sym_specs.into_iter().enumerate() {
        grid(i + 3, 383.9, legend, n, s, fb);
    }

    let num_specs: [(&str, &str, char, char, &'static [FbKey]); 10] = [
        ("1", "!", '1', '!', &[FbKey::Key1]),
        ("2", "@", '2', '@', &[FbKey::Key2]),
        ("3", "#", '3', '#', &[FbKey::Key3]),
        ("4", "$", '4', '$', &[FbKey::Key4]),
        ("5", "%", '5', '%', &[FbKey::Key5]),
        ("6", "^", '6', '^', &[FbKey::Key6]),
        ("7", "&", '7', '&', &[FbKey::Key7]),
        ("8", "*", '8', '*', &[FbKey::Key8]),
        ("9", "(", '9', '(', &[FbKey::Key9]),
        ("0", ")", '0', ')', &[FbKey::Key0]),
    ];
    for (i, (p, s, cn, cs, fb)) in num_specs.into_iter().enumerate() {
        grid(i, 415.5, Legend::Pair(p, s), cn, cs, fb);
    }

    let letter_rows: [(f32, &[(&'static str, char, &'static [FbKey])]); 3] = [
        (
            446.9,
            &[
                ("Q", 'q', &[FbKey::Q]),
                ("W", 'w', &[FbKey::W]),
                ("E", 'e', &[FbKey::E]),
                ("R", 'r', &[FbKey::R]),
                ("T", 't', &[FbKey::T]),
                ("Y", 'y', &[FbKey::Y]),
                ("U", 'u', &[FbKey::U]),
                ("I", 'i', &[FbKey::I]),
                ("O", 'o', &[FbKey::O]),
                ("P", 'p', &[FbKey::P]),
            ],
        ),
        (
            478.3,
            &[
                ("A", 'a', &[FbKey::A]),
                ("S", 's', &[FbKey::S]),
                ("D", 'd', &[FbKey::D]),
                ("F", 'f', &[FbKey::F]),
                ("G", 'g', &[FbKey::G]),
                ("H", 'h', &[FbKey::H]),
                ("J", 'j', &[FbKey::J]),
                ("K", 'k', &[FbKey::K]),
                ("L", 'l', &[FbKey::L]),
            ],
        ),
        (
            509.7,
            &[
                ("Z", 'z', &[FbKey::Z]),
                ("X", 'x', &[FbKey::X]),
                ("C", 'c', &[FbKey::C]),
                ("V", 'v', &[FbKey::V]),
                ("B", 'b', &[FbKey::B]),
                ("N", 'n', &[FbKey::N]),
                ("M", 'm', &[FbKey::M]),
            ],
        ),
    ];
    for (y, row) in letter_rows {
        for (i, &(label, c, fb)) in row.iter().enumerate() {
            grid(i, y, Legend::Letter(label), c, c.to_ascii_uppercase(), fb);
        }
    }
    grid(7, 509.7, Legend::Punct(",", "<"), ',', '<', &[FbKey::Comma]);
    grid(8, 509.7, Legend::Punct(".", ">"), '.', '>', &[FbKey::Period]);

    // Tall Enter spans the A and Z rows in the last column.
    let enter_x = COL_X0 + 9.0 * COL_PITCH;
    keys.push(KeyDef {
        shape: KeyShape::Rect((enter_x, 478.3, enter_x + KEY_W, 509.7 + KEY_H)),
        legend: Legend::Enter,
        fb_keys: &[FbKey::Enter, FbKey::NumPadEnter],
        behavior: KeyBehavior::Special { normal: Key::Enter, shifted: None },
    });

    // --- 4. Bottom row, inset from the grid ---
    let bottom: [(f32, f32, Legend, &'static [FbKey], KeyBehavior); 7] = [
        (39.4, 82.2, Legend::Word("Shift", COL_GREEN, 11.4), &[FbKey::LeftShift], KeyBehavior::Modifier(ModKind::Shift)),
        (85.9, 112.5, Legend::Word("Ctrl", COL_WHITE, 11.4), &[FbKey::LeftCtrl, FbKey::RightCtrl], KeyBehavior::Modifier(ModKind::Ctrl)),
        (116.3, 142.9, Legend::Word("Alt", COL_YELLOW, 11.4), &[FbKey::LeftAlt, FbKey::RightAlt], KeyBehavior::Modifier(ModKind::Alt)),
        (146.7, 218.8, Legend::Space, &[FbKey::Space], KeyBehavior::Char { normal: ' ', shifted: ' ' }),
        (222.6, 249.2, Legend::Pair(";", ":"), &[FbKey::Semicolon], KeyBehavior::Char { normal: ';', shifted: ':' }),
        (253.0, 279.6, Legend::Pair("‘", "“"), &[FbKey::Apostrophe], KeyBehavior::Char { normal: '\'', shifted: '"' }),
        (283.4, 326.2, Legend::Word("Shift", COL_GREEN, 11.4), &[FbKey::RightShift], KeyBehavior::Modifier(ModKind::Shift)),
    ];
    for (x0, x1, legend, fb_keys, behavior) in bottom {
        keys.push(KeyDef {
            shape: KeyShape::Rect((x0, 541.3, x1, 568.0)),
            legend,
            fb_keys,
            behavior,
        });
    }

    keys
}

// ---------------------------------------------------------------------------
// Signed distance functions
// ---------------------------------------------------------------------------

fn sd_round_rect((x0, y0, x1, y1): Bounds, r: f32, x: f32, y: f32) -> f32 {
    let qx = (x - (x0 + x1) / 2.0).abs() - (x1 - x0) / 2.0 + r;
    let qy = (y - (y0 + y1) / 2.0).abs() - (y1 - y0) / 2.0 + r;
    qx.max(0.0).hypot(qy.max(0.0)) + qx.max(qy).min(0.0) - r
}

fn sd_segment(a: (f32, f32), b: (f32, f32), x: f32, y: f32) -> f32 {
    let (px, py) = (x - a.0, y - a.1);
    let (bx, by) = (b.0 - a.0, b.1 - a.1);
    let t = ((px * bx + py * by) / (bx * bx + by * by)).clamp(0.0, 1.0);
    (px - bx * t).hypot(py - by * t)
}

fn sd_polygon(pts: &[(f32, f32)], x: f32, y: f32) -> f32 {
    let mut dist = f32::MAX;
    let mut inside = false;
    let mut prev = pts[pts.len() - 1];
    for &cur in pts {
        dist = dist.min(sd_segment(prev, cur, x, y));
        if (cur.1 > y) != (prev.1 > y)
            && x < (prev.0 - cur.0) * (y - cur.1) / (prev.1 - cur.1) + cur.0
        {
            inside = !inside;
        }
        prev = cur;
    }
    if inside { -dist } else { dist }
}

// ---------------------------------------------------------------------------
// Fonts
// ---------------------------------------------------------------------------

/// Outline face, or the built-in bitmap font when no system font is available.
struct Face {
    font: Option<Font>,
    /// Extra ink on each side of a stroke, in units (silk-screen print spreads).
    spread: f32,
}

struct GlyphBitmap {
    left: f32,
    /// Distance from the baseline up to the bitmap's bottom row.
    bottom: f32,
    w: usize,
    h: usize,
    coverage: Vec<u8>,
}

struct Fonts {
    label: Face,
    brand: Face,
}

impl Fonts {
    fn load() -> Self {
        // The caps are printed in Helvetica; the wordmarks in a Gotham-like geometric sans.
        const LABEL: &[(&str, u32)] = &[
            ("/System/Library/Fonts/Helvetica.ttc", 0),
            ("/System/Library/Fonts/Supplemental/Arial.ttf", 0),
            ("/usr/share/fonts/truetype/liberation/LiberationSans-Regular.ttf", 0),
            ("/usr/share/fonts/truetype/dejavu/DejaVuSans.ttf", 0),
        ];
        const BRAND: &[(&str, u32)] = &[("/System/Library/Fonts/Avenir Next.ttc", 2)];
        Self {
            label: Face::load(LABEL, 0.2),
            brand: Face::load(&[BRAND, LABEL].concat(), 0.0),
        }
    }
}

impl Face {
    fn load(candidates: &[(&str, u32)], spread: f32) -> Self {
        let font = candidates.iter().find_map(|&(path, collection_index)| {
            let bytes = std::fs::read(path).ok()?;
            let settings = FontSettings { collection_index, ..FontSettings::default() };
            Font::from_bytes(bytes, settings).ok()
        });
        Self { font, spread }
    }

    /// Text width for a 1-unit font size.
    fn measure(&self, text: &str) -> f32 {
        text.chars().map(|c| self.advance(c)).sum()
    }

    fn advance(&self, c: char) -> f32 {
        match &self.font {
            Some(f) => f.metrics(c, 100.0).advance_width / 100.0,
            None => lookup_glyph(c).advance as f32 / FONT_LINE_H as f32,
        }
    }

    fn rasterize(&self, c: char, px: f32) -> GlyphBitmap {
        if let Some(f) = &self.font {
            let (m, coverage) = f.rasterize(c, px);
            return GlyphBitmap {
                left: m.xmin as f32,
                bottom: m.ymin as f32,
                w: m.width,
                h: m.height,
                coverage,
            };
        }
        let g = lookup_glyph(c);
        let cell = px / FONT_LINE_H as f32;
        let (w, h) = ((g.advance as f32 * cell) as usize, px as usize);
        let mut coverage = vec![0; w * h];
        for y in 0..h {
            let bits = g.rows[((y as f32 / cell) as usize).min(FONT_LINE_H - 1)];
            for x in 0..w {
                if bits & (0x8000u16 >> ((x as f32 / cell) as u32).min(15)) != 0 {
                    coverage[y * w + x] = 255;
                }
            }
        }
        GlyphBitmap { left: 0.0, bottom: -px * 0.12, w, h, coverage }
    }
}

impl GlyphBitmap {
    /// Thickens strokes by up to one pixel per side.
    fn embolden(self, px: f32) -> Self {
        let e = px.clamp(0.0, 1.0);
        if e == 0.0 || self.w == 0 || self.h == 0 {
            return self;
        }
        let (w, h) = (self.w + 2, self.h + 2);
        let src = |x: usize, y: usize| {
            // `x`/`y` are in the padded bitmap; wrapping makes the border fail the test.
            let (x, y) = (x.wrapping_sub(1), y.wrapping_sub(1));
            if x < self.w && y < self.h { self.coverage[y * self.w + x] as f32 } else { 0.0 }
        };
        let coverage = (0..w * h)
            .map(|i| {
                let (x, y) = (i % w, i / w);
                let around = src(x.wrapping_sub(1), y)
                    .max(src(x + 1, y))
                    .max(src(x, y.wrapping_sub(1)))
                    .max(src(x, y + 1));
                src(x, y).max(around * e) as u8
            })
            .collect();
        Self { left: self.left - 1.0, bottom: self.bottom - 1.0, w, h, coverage }
    }
}

// ---------------------------------------------------------------------------
// Painter
// ---------------------------------------------------------------------------

fn mix(a: u32, b: u32, t: f32) -> u32 {
    let t = (t.clamp(0.0, 1.0) * 256.0) as u32;
    let ch = |s: u32| (((a >> s) & 0xFF) * (256 - t) + ((b >> s) & 0xFF) * t) >> 8;
    0xFF00_0000 | (ch(16) << 16) | (ch(8) << 8) | ch(0)
}

/// Pixel buffer addressed in reference-picture units.
struct Painter {
    buf: Vec<u32>,
    w: usize,
    h: usize,
    /// Pixels per unit.
    u: f32,
    ox: f32,
    oy: f32,
}

impl Painter {
    fn new(lcd_scale: usize) -> Self {
        let u = units_to_px(lcd_scale);
        let (w, h) = buffer_size(lcd_scale);
        // Shift by a sub-pixel amount so that the LCD origin is pixel aligned.
        let snap = |canvas0: f32, lcd0: f32| ((lcd0 - canvas0) * u).round() - lcd0 * u;
        Self {
            buf: vec![0xFF00_0000 | COL_DESK; w * h],
            w,
            h,
            u,
            ox: snap(CANVAS.0, LCD_ORIGIN.0),
            oy: snap(CANVAS.1, LCD_ORIGIN.1),
        }
    }

    fn to_px(&self, x: f32, y: f32) -> (f32, f32) {
        (x * self.u + self.ox, y * self.u + self.oy)
    }

    fn to_units(&self, px: f32, py: f32) -> (f32, f32) {
        ((px - self.ox) / self.u, (py - self.oy) / self.u)
    }

    /// Pixel rows/columns covering `b`, clipped to the buffer.
    fn clip(&self, b: Bounds) -> (std::ops::Range<usize>, std::ops::Range<usize>) {
        let (x0, y0) = self.to_px(b.0, b.1);
        let (x1, y1) = self.to_px(b.2, b.3);
        let range = |a: f32, b: f32, max: usize| {
            let lo = (a.floor() - 1.0).max(0.0) as usize;
            let hi = (b.ceil() + 1.0).max(0.0) as usize;
            lo.min(max)..hi.min(max)
        };
        (range(x0, x1, self.w), range(y0, y1, self.h))
    }

    fn restore(&mut self, base: &[u32], b: Bounds) {
        let (xs, ys) = self.clip(b);
        for y in ys {
            let row = y * self.w + xs.start..y * self.w + xs.end;
            self.buf[row.clone()].copy_from_slice(&base[row]);
        }
    }

    /// Blends `(colour, alpha)` returned by `f` for every pixel centre in `b`.
    fn shade(&mut self, b: Bounds, f: impl Fn(f32, f32) -> (u32, f32)) {
        let (xs, ys) = self.clip(b);
        for py in ys {
            for px in xs.clone() {
                let (x, y) = self.to_units(px as f32 + 0.5, py as f32 + 0.5);
                let (col, a) = f(x, y);
                if a > 0.0 {
                    let dst = &mut self.buf[py * self.w + px];
                    *dst = mix(*dst, col, a);
                }
            }
        }
    }

    /// Fills the inside of a signed distance function with anti-aliased edges.
    fn fill(&mut self, b: Bounds, col: u32, sdf: impl Fn(f32, f32) -> f32) {
        let u = self.u;
        self.shade(b, |x, y| (col, (0.5 - sdf(x, y) * u).clamp(0.0, 1.0)));
    }

    fn round_rect(&mut self, b: Bounds, r: f32, col: u32) {
        self.fill(b, col, |x, y| sd_round_rect(b, r, x, y));
    }

    fn circle(&mut self, (cx, cy): (f32, f32), r: f32, col: u32) {
        self.fill((cx - r, cy - r, cx + r, cy + r), col, |x, y| (x - cx).hypot(y - cy) - r);
    }

    fn polygon(&mut self, pts: &[(f32, f32)], col: u32) {
        let b = pts.iter().fold((f32::MAX, f32::MAX, f32::MIN, f32::MIN), |b, p| {
            (b.0.min(p.0), b.1.min(p.1), b.2.max(p.0), b.3.max(p.1))
        });
        self.fill(b, col, |x, y| sd_polygon(pts, x, y));
    }

    fn stroke(&mut self, a: (f32, f32), b: (f32, f32), half_w: f32, col: u32) {
        let bounds = (
            a.0.min(b.0) - half_w,
            a.1.min(b.1) - half_w,
            a.0.max(b.0) + half_w,
            a.1.max(b.1) + half_w,
        );
        self.fill(bounds, col, |x, y| sd_segment(a, b, x, y) - half_w);
    }

    /// Solid arrow from `tail` to `tip`.
    fn arrow(&mut self, tail: (f32, f32), tip: (f32, f32), shaft: f32, head: (f32, f32), col: u32) {
        let len = (tip.0 - tail.0).hypot(tip.1 - tail.1);
        let (dx, dy) = ((tip.0 - tail.0) / len, (tip.1 - tail.1) / len);
        let at = |along: f32, side: f32| {
            (tail.0 + dx * along - dy * side, tail.1 + dy * along + dx * side)
        };
        let (s, neck) = (shaft / 2.0, len - head.1);
        let hw = head.0 / 2.0;
        self.polygon(
            &[at(0.0, -s), at(neck, -s), at(neck, -hw), tip, at(neck, hw), at(neck, s), at(0.0, s)],
            col,
        );
    }

    /// Draws `text` with its left edge at `x` on `baseline`; `size` is the em size in units.
    fn text(&mut self, face: &Face, text: &str, x: f32, baseline: f32, size: f32, col: u32) {
        let (mut pen, base) = self.to_px(x, baseline);
        for c in text.chars() {
            let g = face.rasterize(c, size * self.u).embolden(face.spread * self.u);
            let left = (pen + g.left).round() as i32;
            let top = (base - g.bottom).round() as i32 - g.h as i32;
            for (i, &cov) in g.coverage.iter().enumerate() {
                let (gx, gy) = ((i % g.w) as i32, (i / g.w) as i32);
                self.blend_px(left + gx, top + gy, col, cov);
            }
            pen += face.advance(c) * size * self.u;
        }
    }

    /// Same as [`Painter::text`], rotated 90° clockwise: reads downwards from `y`.
    fn text_down(&mut self, face: &Face, text: &str, baseline_x: f32, y: f32, size: f32, col: u32) {
        let (base, mut pen) = self.to_px(baseline_x, y);
        for c in text.chars() {
            let g = face.rasterize(c, size * self.u).embolden(face.spread * self.u);
            let top = (pen + g.left).round() as i32;
            let right = (base + g.bottom).round() as i32 + g.h as i32 - 1;
            for (i, &cov) in g.coverage.iter().enumerate() {
                let (gx, gy) = ((i % g.w) as i32, (i / g.w) as i32);
                self.blend_px(right - gy, top + gx, col, cov);
            }
            pen += face.advance(c) * size * self.u;
        }
    }

    fn blend_px(&mut self, x: i32, y: i32, col: u32, cov: u8) {
        if cov > 0 && x >= 0 && y >= 0 && (x as usize) < self.w && (y as usize) < self.h {
            let dst = &mut self.buf[y as usize * self.w + x as usize];
            *dst = mix(*dst, col, cov as f32 / 255.0);
        }
    }

    /// Thin moulded ridge along `sdf == 0`: catches light on upward-facing edges.
    fn emboss(&mut self, b: Bounds, sdf: impl Fn(f32, f32) -> f32) {
        const E: f32 = 0.25;
        let u = self.u;
        let grown = (b.0 - 1.0, b.1 - 1.0, b.2 + 1.0, b.3 + 1.0);
        self.shade(grown, |x, y| {
            let d = sdf(x, y);
            let line = (0.5 - (d.abs() - 0.55) * u).clamp(0.0, 1.0);
            if line == 0.0 {
                return (0, 0.0);
            }
            let ny = (sdf(x, y + E) - sdf(x, y - E)) / (2.0 * E);
            if ny < 0.0 {
                (mix(COL_EDGE_DARK, COL_EDGE_LIGHT, -ny), line * (0.45 + 0.55 * -ny))
            } else {
                (COL_EDGE_DARK, line * 0.45)
            }
        });
    }
}

// ---------------------------------------------------------------------------
// Static shell
// ---------------------------------------------------------------------------

fn render_static_shell(p: &mut Painter, fonts: &Fonts) {
    let u = p.u;

    // Soft contact shadow on the desk.
    p.shade(CANVAS, |x, y| {
        let d = sd_round_rect(BODY, BODY_R, x, y - 1.5);
        (0x000000, 0.55 * (1.0 - d / 7.0).clamp(0.0, 1.0).powi(2))
    });

    // Bits of the translucent blue back shell that peek out: power button and side ports.
    p.round_rect((271.2, 6.2, 302.0, 12.0), 1.2, COL_BACK_SHELL);
    p.round_rect((3.4, 86.0, 9.0, 107.0), 1.6, 0x3A4850);
    p.round_rect((356.0, 129.0, 361.0, 330.0), 0.8, 0x3A4850);

    // Front shell: dark outer lip, bright chamfer, then the flat gunmetal face.
    p.shade(BODY, |x, y| {
        let depth = -sd_round_rect(BODY, BODY_R, x, y);
        let t = (y - BODY.1) / (BODY.3 - BODY.1);
        let mut col = mix(COL_SHELL_TOP, COL_SHELL_BOT, t);

        // Straight edges reflect the light, corners fall off.
        let nx = (x - x.clamp(BODY.0 + BODY_R, BODY.2 - BODY_R)) / BODY_R;
        let ny = (y - y.clamp(BODY.1 + BODY_R, BODY.3 - BODY_R)) / BODY_R;
        let len = nx.hypot(ny).max(1e-3);
        let (nx, ny) = (nx / len, ny / len);
        let corner = (nx * ny).abs() * 2.0;
        let lit = if ny < -0.7 {
            COL_CHAMFER_TOP
        } else if ny > 0.7 {
            COL_CHAMFER_BOT
        } else {
            COL_CHAMFER_SIDE
        };
        let band = ((depth - 1.9) * 1.4).clamp(0.0, 1.0) * ((6.0 - depth) * 1.4).clamp(0.0, 1.0);
        col = mix(col, lit, band * (1.0 - 0.85 * corner.sqrt()));

        // Fine paint grain.
        let h = ((x * u) as u32).wrapping_mul(0x9E37_79B1) ^ ((y * u) as u32).wrapping_mul(0x85EB_CA77);
        let grain = (h ^ (h >> 15)).wrapping_mul(0x2C1B_3C6D) >> 24;
        col = mix(col, if grain & 1 == 0 { 0x000000 } else { 0xFFFFFF }, grain as f32 / 255.0 * 0.016);
        (col, (depth * u + 0.5).clamp(0.0, 1.0))
    });

    render_badge(p);
    let on_off = "ON/OFF";
    let size = 35.0 / fonts.brand.measure(on_off);
    p.text(&fonts.brand, on_off, 269.8, 26.4, size, 0xBDBCC0);

    // Glass recess: lit lower lip, dark seam, then the glass itself.
    let grow = |b: Bounds, d: f32| (b.0 - d, b.1 - d, b.2 + d, b.3 + d);
    let lip = grow(GLASS, 3.6);
    p.shade(lip, |x, y| {
        let cov = (0.5 - sd_round_rect(lip, 3.6, x, y) * u).clamp(0.0, 1.0);
        // -1 on the top edge, +1 on the bottom edge, 0 along the sides.
        let ny = (y - y.clamp(lip.1 + 3.6, lip.3 - 3.6)) / 3.6;
        let lit = if ny > 0.0 { COL_EDGE_LIGHT } else { 0x5C6163 };
        (mix(0x3A3F41, lit, ny * ny), cov)
    });
    p.round_rect(grow(GLASS, 2.6), 3.0, 0x16191C);
    p.round_rect(grow(GLASS, 1.6), 2.6, 0x30363A);
    p.round_rect(grow(GLASS, 0.5), 2.0, 0x030407);
    p.round_rect(GLASS, 1.8, COL_GLASS);

    // Power LED and vertical wordmark on the strip right of the LCD.
    let led = (321.5, 78.9);
    p.shade((led.0 - 9.0, led.1 - 9.0, led.0 + 9.0, led.1 + 9.0), |x, y| {
        let d = (x - led.0).hypot(y - led.1);
        (COL_LED, 0.22 * (1.0 - d / 9.0).max(0.0).powi(2))
    });
    p.circle(led, 3.7, COL_LED);
    p.circle((led.0 - 0.9, led.1 - 1.0), 1.4, 0x86F58C);
    let logo = "PicoCalc";
    let size = 40.0 / fonts.brand.measure(logo);
    p.text_down(&fonts.brand, logo, 317.9, 87.8, size, COL_WHITE);

    // Moulded outlines around the D-pad and the keyboard.
    p.emboss(DECK, |x, y| sd_polygon(&DECK_OUTLINE, x, y));
    p.emboss(DPAD_WELL, |x, y| sd_round_rect(DPAD_WELL, 6.0, x, y));
}

/// The `clockwork` pill logo, traced as rounded strokes from the official picture.
fn render_badge(p: &mut Painter) {
    const INK: u32 = 0x3F4548;
    const HALF: f32 = 0.74;
    const TOP: f32 = 23.9;
    const BASE: f32 = 29.4;
    const ASCENDER: f32 = 21.8;
    const RING_Y: f32 = 26.7;
    const RING_R: f32 = 2.95;

    p.round_rect((47.6, 18.7, 118.0, 33.1), 7.2, COL_BADGE);
    // `c`, `o`, `c`, `o`
    for (cx, open) in [(55.6, true), (65.75, false), (73.9, true), (97.6, false)] {
        let r = RING_R + HALF;
        p.fill((cx - r, RING_Y - r, cx + r, RING_Y + r), INK, |x, y| {
            let (dx, dy) = (x - cx, y - RING_Y);
            // A `c` ends in round caps ±45° around its right-hand opening.
            let end = RING_R * std::f32::consts::FRAC_1_SQRT_2;
            if open && dx > dy.abs() {
                (dx - end).hypot(dy.abs() - end) - HALF
            } else {
                (dx.hypot(dy) - RING_R).abs() - HALF
            }
        });
    }
    let mut line = |pts: &[(f32, f32)]| {
        for s in pts.windows(2) {
            p.stroke(s[0], s[1], HALF, INK);
        }
    };
    line(&[(60.5, ASCENDER), (60.5, BASE)]);
    for x in [78.3, 108.3] {
        line(&[(x, ASCENDER), (x, BASE)]);
        line(&[(x + 4.0, TOP), (x + 0.4, 27.4)]);
        line(&[(x + 1.7, 26.4), (x + 4.3, BASE)]);
    }
    line(&[(85.0, TOP), (87.2, BASE), (89.1, 24.4), (91.1, BASE), (93.2, TOP)]);
    line(&[(103.2, TOP), (103.2, BASE)]);
    line(&[(103.2, 26.4), (104.0, 24.6), (105.7, 23.8)]);
}

// ---------------------------------------------------------------------------
// Keycaps
// ---------------------------------------------------------------------------

fn draw_key(p: &mut Painter, fonts: &Fonts, k: &KeyDef, v: KeyVisual) {
    let u = p.u;
    let b = k.shape.bounds();
    let (mut top, mut bot, glow) = if v.pressed {
        (mix(COL_KEY_PRESSED, 0, 0.25), COL_KEY_PRESSED, Some(COL_GLOW_PRESSED))
    } else if v.latched {
        (COL_KEY_LATCHED, mix(COL_KEY_LATCHED, 0, 0.12), Some(COL_GLOW_LATCHED))
    } else {
        (COL_KEY_TOP, COL_KEY_BOT, None)
    };
    if v.hovered && !v.pressed {
        top = mix(top, COL_KEY_HOVER, 0.7);
        bot = mix(bot, COL_KEY_HOVER, 0.5);
    }

    // Shell cut-out, then the cap inset by the visible gap.
    p.shade(b, |x, y| {
        let d = k.shape.sdf(x, y);
        let cut = (0.5 - d * u).clamp(0.0, 1.0);
        let cap = (0.5 - (d + KEY_GAP) * u).clamp(0.0, 1.0);
        let t = (y - b.1) / (b.3 - b.1);
        let mut face = mix(top, bot, t);
        // Rounded shoulder: dark rim, with a faint highlight along the top edge.
        let rim = (1.0 - (-(d + KEY_GAP)) / 1.1).clamp(0.0, 1.0);
        face = mix(face, 0x000000, rim * 0.22);
        if k.shape.sdf(x, y - 1.8) > -KEY_GAP {
            face = mix(face, 0xFFFFFF, 0.07);
        }
        if let Some(g) = glow {
            face = mix(face, g, rim);
        }
        (mix(COL_GAP, face, cap), cut)
    });

    let dy = if v.pressed { 0.5 } else { 0.0 };
    draw_legend(p, fonts, k, b, dy, v.pressed);
}

fn draw_legend(p: &mut Painter, fonts: &Fonts, k: &KeyDef, b: Bounds, dy: f32, pressed: bool) {
    /// Helvetica cap height relative to the em size.
    const CAP: f32 = 0.72;
    let f = &fonts.label;
    let (cx, cy) = ((b.0 + b.2) / 2.0, (b.1 + b.3) / 2.0 + dy);
    let (x0, y0) = (b.0, b.1 + dy);
    let white = if pressed { 0xFFFFFF } else { COL_WHITE };
    let centered = |size: f32| cy + size * CAP / 2.0;

    match k.legend {
        Legend::Arrow(dir) => {
            let at = |d: f32| {
                let (ox, oy) = dir.from_up(0.0, d);
                (DPAD_CENTER.0 + ox, DPAD_CENTER.1 + oy + dy)
            };
            p.arrow(at(-13.0), at(-29.0), 2.8, (6.2, 5.2), white);
        }
        Legend::Letter(s) => {
            const SIZE: f32 = 16.2;
            // `I` makes room for its yellow `Ins`.
            let shift = if s == "I" { -4.6 } else { 0.0 };
            let x = cx + shift - f.measure(s) * SIZE / 2.0;
            p.text(f, s, x, centered(SIZE) + 0.6, SIZE, white);
            match s {
                "I" => p.text(f, "Ins", x0 + 11.4, y0 + 11.6, 8.2, COL_YELLOW),
                "B" => {
                    p.round_rect((x0 + 19.4, y0 + 3.6, x0 + 23.6, y0 + 9.6), 0.5, COL_YELLOW);
                    p.round_rect((x0 + 20.4, y0 + 2.7, x0 + 22.6, y0 + 4.6), 0.4, COL_YELLOW);
                }
                // Homing bumps.
                "F" | "J" => {
                    p.stroke((cx - 3.8, y0 + 22.4), (cx + 3.8, y0 + 22.4), 0.45, 0x34393B);
                    p.stroke((cx - 3.8, y0 + 21.7), (cx + 3.8, y0 + 21.7), 0.25, 0x596063);
                }
                _ => {}
            }
        }
        Legend::Pair(a, s) => {
            const SIZE: f32 = 15.2;
            let (ssize, raise) = match s {
                "@" => (10.4, 1.0),
                "%" => (12.0, 0.6),
                "*" => (17.0, -1.6),
                "~" => (13.6, 3.6),
                _ => (13.6, 0.4),
            };
            let (wa, ws) = (f.measure(a) * SIZE, f.measure(s) * ssize);
            let gap = (KEY_W - 5.0 - wa - ws).clamp(0.0, if wa < 6.0 { 1.6 } else { 0.8 });
            let x = cx - (wa + gap + ws) / 2.0;
            p.text(f, a, x, centered(SIZE) + 0.2, SIZE, white);
            p.text(f, s, x + wa + gap, centered(SIZE) + 0.2 - raise, ssize, COL_GREEN);
        }
        Legend::Words(a, s) => {
            const SIZE: f32 = 8.4;
            let (wa, ws) = (f.measure(a) * SIZE, f.measure(s) * SIZE);
            let avail = (b.2 - b.0) - 2.0 * KEY_GAP - 1.6;
            let gap = (avail - wa - ws).clamp(0.3, 2.4);
            // `TabHome` barely fits: the green half is printed smaller.
            let ssize = SIZE * ((avail - wa - gap) / ws).min(1.0);
            let ws = ws * ssize / SIZE;
            let x = cx - (wa + gap + ws) / 2.0;
            p.text(f, a, x, centered(SIZE), SIZE, white);
            p.text(f, s, x + wa + gap, centered(SIZE), ssize, COL_GREEN);
        }
        Legend::Word(s, col, size) => {
            let col = if pressed { 0xFFFFFF } else { col };
            p.text(f, s, cx - f.measure(s) * size / 2.0, centered(size), size, col);
        }
        Legend::Dashes => {
            p.round_rect((cx - 8.6, cy - 4.0, cx - 1.6, cy - 2.3), 0.1, white);
            p.round_rect((cx + 0.6, cy + 2.0, cx + 9.2, cy + 3.7), 0.1, COL_GREEN);
        }
        Legend::Punct(a, s) => {
            p.text(f, a, x0 + 4.6, y0 + 20.6, 17.0, white);
            p.text(f, s, x0 + 12.2, y0 + 20.4, 14.0, COL_GREEN);
            let sun = (x0 + 20.0, y0 + 6.6);
            p.circle(sun, 2.0, COL_YELLOW);
            for i in 0..8 {
                let (sin, cos) = (i as f32 * std::f32::consts::FRAC_PI_4).sin_cos();
                let at = |r: f32| (sun.0 + cos * r, sun.1 + sin * r);
                p.stroke(at(2.9), at(4.0), 0.3, COL_YELLOW);
            }
        }
        Legend::Back => {
            const SIZE: f32 = 8.4;
            let w = f.measure("Back") * SIZE;
            let x = cx - (w + 10.4) / 2.0;
            p.arrow((x + 9.4, cy), (x, cy), 2.2, (5.6, 4.6), white);
            p.text(f, "Back", x + 10.4, centered(SIZE), SIZE, white);
        }
        Legend::Enter => {
            let y = y0 + 27.0;
            p.round_rect((x0 + 19.6, y - 8.6, x0 + 21.8, y + 1.1), 0.1, white);
            p.arrow((x0 + 21.8, y), (x0 + 4.8, y), 2.2, (7.0, 5.2), white);
            const SIZE: f32 = 8.4;
            p.text(f, "Enter", cx - f.measure("Enter") * SIZE / 2.0, y0 + 43.2, SIZE, white);
        }
        Legend::Space => {
            let y = y0 + 20.0;
            p.round_rect((cx - 7.6, y - 0.8, cx + 7.6, y + 0.8), 0.1, white);
            p.round_rect((cx - 7.6, y - 2.6, cx - 6.0, y + 0.8), 0.1, white);
            p.round_rect((cx + 6.0, y - 2.6, cx + 7.6, y + 0.8), 0.1, white);
            // Keyboard backlight bulb.
            let bulb = (b.2 - 7.0, y0 + 7.4);
            p.circle(bulb, 2.1, COL_YELLOW);
            p.round_rect((bulb.0 - 1.0, bulb.1 + 1.2, bulb.0 + 1.0, bulb.1 + 4.3), 0.4, COL_YELLOW);
            for deg in [-180.0f32, -135.0, -90.0, -45.0, 0.0] {
                let (sin, cos) = deg.to_radians().sin_cos();
                let at = |r: f32| (bulb.0 + cos * r, bulb.1 + sin * r);
                p.stroke(at(3.0), at(4.0), 0.28, COL_YELLOW);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key_at(keys: &[KeyDef], x: f32, y: f32) -> Option<&'static [FbKey]> {
        keys.iter().find(|k| k.shape.contains(x, y)).map(|k| k.fb_keys)
    }

    #[test]
    fn picocalc_has_exact_67_physical_keys_and_hit_testing() {
        let keys = build_picocalc_keys();
        assert_eq!(keys.len(), 67);
        let (cx, cy) = DPAD_CENTER;
        assert_eq!(key_at(&keys, cx, cy - 20.0), Some(&[FbKey::Up][..]));
        assert_eq!(key_at(&keys, cx, cy + 20.0), Some(&[FbKey::Down][..]));
        assert_eq!(key_at(&keys, cx - 20.0, cy), Some(&[FbKey::Left][..]));
        assert_eq!(key_at(&keys, cx + 20.0, cy), Some(&[FbKey::Right][..]));
        assert_eq!(key_at(&keys, cx, cy), None);
        assert_eq!(key_at(&keys, 182.0, 555.0), Some(&[FbKey::Space][..]));
    }

    #[test]
    fn keys_do_not_overlap() {
        let keys = build_picocalc_keys();
        for y in 320..580 {
            for x in 20..345 {
                let hits = keys.iter().filter(|k| k.shape.contains(x as f32, y as f32)).count();
                assert!(hits <= 1, "{hits} keys at ({x}, {y})");
            }
        }
    }

    #[test]
    fn lcd_scale_fits_the_display() {
        for avail in [900, 1700, 2600, 4000] {
            let s = fit_lcd_scale(avail);
            assert!(buffer_size(s).1 <= avail);
            assert!(s == 4 || buffer_size(s + 1).1 > avail);
        }
        assert_eq!(fit_lcd_scale(100), 1);
    }

    #[test]
    fn compose_blits_lcd_exactly_and_restores_idle_keys() {
        let mut ch = PicoCalcChassis::new(2);
        let lcd: Vec<u32> = (0..(SCREEN_W * SCREEN_H) as u32).map(|i| 0xFF00_0000 | i).collect();
        let now = Instant::now();
        let idle = ch.compose(&lcd, now).to_vec();

        let (w, _) = ch.size();
        let (lx, ly) = ch.lcd_px;
        for (x, y) in [(0, 0), (639, 0), (0, 639), (639, 639), (301, 77)] {
            assert_eq!(idle[(ly + y) * w + lx + x], lcd[y / 2 * SCREEN_W + x / 2]);
        }

        ch.flash_key(FbKey::Up, now);
        ch.flash_key(FbKey::Left, now);
        assert!(ch.compose(&lcd, now) != idle);
        assert!(ch.compose(&lcd, now + Duration::from_secs(1)) == idle);
    }
}
