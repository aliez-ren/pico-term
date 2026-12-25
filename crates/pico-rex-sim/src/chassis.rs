//! ClockworkPi PicoCalc hardware chassis & interactive 67-key keyboard renderer
//! for `pico-rex-sim`.
//!
//! Layout (`716 x 892`, `Scale::X1`):
//! - Matte gunmetal ClockworkPi shell with `clockwork` pill badge, `ON/OFF` top legend,
//!   and recessed glossy black display glass
//! - Crisp 2x integer-scaled `320x320` LCD (`640x640` at `(26, 32)`) + green power LED
//!   and vertical `PicoCalc` branding on the right glass strip
//! - All 67 physical PicoCalc keys (4-way diamond D-Pad, F1–F5, Esc/Tab/CapsLK/Del/Back,
//!   symbol row, and 10-column QWERTY + tall Enter + Shift/Ctrl/Alt/Space)
//! - Mouse hover, click-to-type with hold repeat, sticky modifiers (`Shift`/`Ctrl`/`Alt`/`CapsLK`),
//!   and real-time physical keyboard mirroring (keys depress & illuminate as you type)

use std::time::{Duration, Instant};

use minifb::{Key as FbKey, MouseButton, MouseMode, Window};
use pico_rex_core::font::{FONT_LINE_H, lookup_glyph, measure_str_px};
use pico_rex_core::key::Key;
use pico_rex_core::renderer::{SCREEN_H, SCREEN_W};

pub const WIN_W: usize = 716;
pub const WIN_H: usize = 892;

pub const LCD_X: usize = 26;
pub const LCD_Y: usize = 32;
pub const LCD_SCALE: usize = 2;

const FLASH_MIN_MS: u64 = 95;
const MOUSE_REPEAT_DELAY_MS: u64 = 380;
const MOUSE_REPEAT_RATE_MS: u64 = 55;

#[derive(Clone, Copy, PartialEq, Eq)]
enum KeyShape {
    Rect { x: i32, y: i32, w: i32, h: i32 },
    DpadUp { cx: i32, cy: i32, r: i32 },
    DpadDown { cx: i32, cy: i32, r: i32 },
    DpadLeft { cx: i32, cy: i32, r: i32 },
    DpadRight { cx: i32, cy: i32, r: i32 },
}

impl KeyShape {
    fn contains(&self, px: i32, py: i32) -> bool {
        match *self {
            Self::Rect { x, y, w, h } => px >= x && px < x + w && py >= y && py < y + h,
            Self::DpadUp { cx, cy, r } => {
                let dx = px - cx;
                let dy = py - cy;
                dx.abs() + dy.abs() <= r && dy < -4 && dy.abs() >= dx.abs()
            }
            Self::DpadDown { cx, cy, r } => {
                let dx = px - cx;
                let dy = py - cy;
                dx.abs() + dy.abs() <= r && dy > 4 && dy.abs() >= dx.abs()
            }
            Self::DpadLeft { cx, cy, r } => {
                let dx = px - cx;
                let dy = py - cy;
                dx.abs() + dy.abs() <= r && dx < -4 && dx.abs() > dy.abs()
            }
            Self::DpadRight { cx, cy, r } => {
                let dx = px - cx;
                let dy = py - cy;
                dx.abs() + dy.abs() <= r && dx > 4 && dx.abs() > dy.abs()
            }
        }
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

#[derive(Clone, Copy)]
struct KeyDef {
    shape: KeyShape,
    primary: &'static str,
    secondary: &'static str,
    primary_color: u32,
    fb_keys: &'static [FbKey],
    behavior: KeyBehavior,
    is_space: bool,
}

pub struct PicoCalcChassis {
    base_buf: Vec<u32>,
    frame_buf: Vec<u32>,
    keys: Vec<KeyDef>,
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

const COL_BG_OUTSIDE: u32 = 0xFF1A1D21;
const COL_SHELL_TOP: u32 = 0xFF474C52;
const COL_SHELL_BOT: u32 = 0xFF393D42;
const COL_SHELL_RIM: u32 = 0xFF5D636A;
const COL_SHELL_SHADOW: u32 = 0xFF23262A;
const COL_GLASS: u32 = 0xFF0C0E11;
const COL_GLASS_RIM: u32 = 0xFF2B2F35;
const COL_DECK: u32 = 0xFF222529;
const COL_DECK_GROOVE: u32 = 0xFF17191C;

const COL_KEY_TOP: u32 = 0xFF3A3F46;
const COL_KEY_BOT: u32 = 0xFF2F343A;
const COL_KEY_HOVER_TOP: u32 = 0xFF495059;
const COL_KEY_HOVER_BOT: u32 = 0xFF3B4149;
const COL_KEY_PRESSED_TOP: u32 = 0xFF1F4E73;
const COL_KEY_PRESSED_BOT: u32 = 0xFF2B6FA3;
const COL_KEY_LATCHED_TOP: u32 = 0xFF205442;
const COL_KEY_LATCHED_BOT: u32 = 0xFF2B6F57;

const COL_KEY_BORDER: u32 = 0xFF141619;
const COL_KEY_BEVEL_HI: u32 = 0xFF585E66;
const COL_KEY_PRESSED_GLOW: u32 = 0xFF5CE1FF;
const COL_KEY_LATCHED_GLOW: u32 = 0xFF4BE38D;

const COL_LEGEND_WHITE: u32 = 0xFFE6EBF0;
const COL_LEGEND_GREEN: u32 = 0xFF43D182;
const COL_LEGEND_AMBER: u32 = 0xFFE8B04A;

impl PicoCalcChassis {
    pub fn new() -> Self {
        let keys = build_picocalc_keys();
        let n = keys.len();
        let mut base_buf = vec![COL_BG_OUTSIDE; WIN_W * WIN_H];
        render_static_shell(&mut base_buf);
        let frame_buf = base_buf.clone();

        Self {
            base_buf,
            frame_buf,
            keys,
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

    #[cfg(test)]
    pub fn key_count(&self) -> usize {
        self.keys.len()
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
        let hovered = pos.and_then(|(mx, my)| {
            let px = mx as i32;
            let py = my as i32;
            self.keys.iter().position(|k| k.shape.contains(px, py))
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

    /// Composes the full `716 x 892` frame: static shell + 2x LCD + live interactive keys.
    pub fn compose(&mut self, lcd_320: &[u32], now: Instant) -> &[u32] {
        self.frame_buf.copy_from_slice(&self.base_buf);

        // 1. Blit 320x320 LCD at exact integer 2x scale (640x640) into (LCD_X, LCD_Y)
        for sy in 0..SCREEN_H {
            let src_row = &lcd_320[sy * SCREEN_W..(sy + 1) * SCREEN_W];
            let dy0 = (LCD_Y + sy * LCD_SCALE) * WIN_W + LCD_X;
            let dy1 = (LCD_Y + sy * LCD_SCALE + 1) * WIN_W + LCD_X;
            for sx in 0..SCREEN_W {
                let px = src_row[sx];
                let dx = sx * 2;
                self.frame_buf[dy0 + dx] = px;
                self.frame_buf[dy0 + dx + 1] = px;
                self.frame_buf[dy1 + dx] = px;
                self.frame_buf[dy1 + dx + 1] = px;
            }
        }

        // 2. Render all 67 keys with live pressed / latched / hovered state
        for i in 0..self.keys.len() {
            let kdef = self.keys[i];
            let flash_active = self.flash_until[i].is_some_and(|t| now < t);
            if !flash_active {
                self.flash_until[i] = None;
            }
            let pressed = self.phys_down[i] || self.mouse_down_idx == Some(i) || flash_active;
            let hovered = self.hovered_idx == Some(i);
            let latched = match kdef.behavior {
                KeyBehavior::Modifier(ModKind::Shift) => self.latched_shift,
                KeyBehavior::Modifier(ModKind::Ctrl) => self.latched_ctrl,
                KeyBehavior::Modifier(ModKind::Alt) => self.latched_alt,
                KeyBehavior::Special { normal: Key::CapsLock, .. } => self.ime_active,
                _ => false,
            };
            draw_key(&mut self.frame_buf, &kdef, pressed, latched, hovered);
        }

        &self.frame_buf
    }

    pub fn save_ppm(&self, path: &str) -> std::io::Result<()> {
        let mut out = Vec::with_capacity(WIN_W * WIN_H * 3 + 32);
        let header = format!("P6\n{} {}\n255\n", WIN_W, WIN_H);
        out.extend_from_slice(header.as_bytes());
        for &argb in &self.frame_buf {
            out.push(((argb >> 16) & 0xFF) as u8);
            out.push(((argb >> 8) & 0xFF) as u8);
            out.push((argb & 0xFF) as u8);
        }
        std::fs::write(path, out)
    }
}

fn build_picocalc_keys() -> Vec<KeyDef> {
    let mut keys = Vec::with_capacity(67);

    // --- 1. Left Diamond D-Pad (4 keys, spanning upper 3 rows y=686..755) ---
    let dpad_cx = 75;
    let dpad_cy = 720;
    let dpad_r = 35;
    keys.push(KeyDef {
        shape: KeyShape::DpadUp { cx: dpad_cx, cy: dpad_cy, r: dpad_r },
        primary: "↑",
        secondary: "",
        primary_color: COL_LEGEND_WHITE,
        fb_keys: &[FbKey::Up],
        behavior: KeyBehavior::Special { normal: Key::Up, shifted: Some(Key::PageUp) },
        is_space: false,
    });
    keys.push(KeyDef {
        shape: KeyShape::DpadDown { cx: dpad_cx, cy: dpad_cy, r: dpad_r },
        primary: "↓",
        secondary: "",
        primary_color: COL_LEGEND_WHITE,
        fb_keys: &[FbKey::Down],
        behavior: KeyBehavior::Special { normal: Key::Down, shifted: Some(Key::PageDown) },
        is_space: false,
    });
    keys.push(KeyDef {
        shape: KeyShape::DpadLeft { cx: dpad_cx, cy: dpad_cy, r: dpad_r },
        primary: "←",
        secondary: "",
        primary_color: COL_LEGEND_WHITE,
        fb_keys: &[FbKey::Left],
        behavior: KeyBehavior::Special { normal: Key::Left, shifted: None },
        is_space: false,
    });
    keys.push(KeyDef {
        shape: KeyShape::DpadRight { cx: dpad_cx, cy: dpad_cy, r: dpad_r },
        primary: "→",
        secondary: "",
        primary_color: COL_LEGEND_WHITE,
        fb_keys: &[FbKey::Right],
        behavior: KeyBehavior::Special { normal: Key::Right, shifted: None },
        is_space: false,
    });

    // --- 2. Upper Right Block (x = 136..692, 556px wide) ---
    let ux0 = 136;
    let ugap = 5;
    // Row 0: F1..F5 (5 keys)
    let r0_w = (556 - 4 * ugap) / 5; // 107px
    let r0_y = 686;
    let fn_specs: [(&str, &str, FbKey, Key, Key); 5] = [
        ("F1", "F6", FbKey::F1, Key::F(1), Key::F(6)),
        ("F2", "F7", FbKey::F2, Key::F(2), Key::F(7)),
        ("F3", "F8", FbKey::F3, Key::F(3), Key::F(8)),
        ("F4", "F9", FbKey::F4, Key::F(4), Key::F(9)),
        ("F5", "F10", FbKey::F5, Key::F(5), Key::F(10)),
    ];
    for (i, &(p, s, fk, kn, ks)) in fn_specs.iter().enumerate() {
        let fb: &'static [FbKey] = match fk {
            FbKey::F1 => &[FbKey::F1, FbKey::F6],
            FbKey::F2 => &[FbKey::F2, FbKey::F7],
            FbKey::F3 => &[FbKey::F3, FbKey::F8],
            FbKey::F4 => &[FbKey::F4, FbKey::F9],
            _ => &[FbKey::F5, FbKey::F10],
        };
        keys.push(KeyDef {
            shape: KeyShape::Rect { x: ux0 + (i as i32) * (r0_w + ugap), y: r0_y, w: r0_w, h: 21 },
            primary: p,
            secondary: s,
            primary_color: COL_LEGEND_WHITE,
            fb_keys: fb,
            behavior: KeyBehavior::Special { normal: kn, shifted: Some(ks) },
            is_space: false,
        });
    }

    // Row 1: Esc, Tab, CapsLK, Del, Back (5 keys)
    let r1_y = 710;
    let r1_specs: [(&str, &str, &'static [FbKey], KeyBehavior); 5] = [
        ("Esc", "Brk", &[FbKey::Escape], KeyBehavior::Special { normal: Key::Esc, shifted: None }),
        ("Tab", "Home", &[FbKey::Tab, FbKey::Home], KeyBehavior::Special { normal: Key::Tab, shifted: Some(Key::Home) }),
        ("CapsLK", "", &[FbKey::CapsLock], KeyBehavior::Special { normal: Key::CapsLock, shifted: None }),
        ("Del", "End", &[FbKey::Delete, FbKey::End], KeyBehavior::Special { normal: Key::Delete, shifted: Some(Key::End) }),
        ("←Back", "", &[FbKey::Backspace], KeyBehavior::Special { normal: Key::Backspace, shifted: None }),
    ];
    for (i, &(p, s, fb, beh)) in r1_specs.iter().enumerate() {
        keys.push(KeyDef {
            shape: KeyShape::Rect { x: ux0 + (i as i32) * (r0_w + ugap), y: r1_y, w: r0_w, h: 21 },
            primary: p,
            secondary: s,
            primary_color: COL_LEGEND_WHITE,
            fb_keys: fb,
            behavior: beh,
            is_space: false,
        });
    }

    // Row 2: Symbol row (` / \ - = [ ]) (7 keys)
    let r2_y = 734;
    let r2_w = (556 - 6 * ugap) / 7; // 75px
    let sym_specs: [(&str, &str, char, char, &'static [FbKey]); 7] = [
        ("`", "~", '`', '~', &[FbKey::Backquote]),
        ("/", "?", '/', '?', &[FbKey::Slash]),
        ("\\", "|", '\\', '|', &[FbKey::Backslash]),
        ("-", "_", '-', '_', &[FbKey::Minus]),
        ("=", "+", '=', '+', &[FbKey::Equal]),
        ("[", "{", '[', '{', &[FbKey::LeftBracket]),
        ("]", "}", ']', '}', &[FbKey::RightBracket]),
    ];
    for (i, &(p, s, cn, cs, fb)) in sym_specs.iter().enumerate() {
        keys.push(KeyDef {
            shape: KeyShape::Rect { x: ux0 + (i as i32) * (r2_w + ugap), y: r2_y, w: r2_w, h: 21 },
            primary: p,
            secondary: s,
            primary_color: COL_LEGEND_WHITE,
            fb_keys: fb,
            behavior: KeyBehavior::Char { normal: cn, shifted: cs },
            is_space: false,
        });
    }

    // --- 3. Lower 10-Column QWERTY Block (x = 26..692, 666px wide) ---
    let qx0 = 26;
    let qgap = 4;
    let unit_w = (666 - 9 * qgap) / 10; // 63px per 1u
    let pitch = unit_w + qgap; // 67px
    let row_h = 21;
    let row_gap = 3;

    // Row 3: 1..0
    let r3_y = 762;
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
    for (i, &(p, s, cn, cs, fb)) in num_specs.iter().enumerate() {
        keys.push(KeyDef {
            shape: KeyShape::Rect { x: qx0 + (i as i32) * pitch, y: r3_y, w: unit_w, h: row_h },
            primary: p,
            secondary: s,
            primary_color: COL_LEGEND_WHITE,
            fb_keys: fb,
            behavior: KeyBehavior::Char { normal: cn, shifted: cs },
            is_space: false,
        });
    }

    // Row 4: Q..P
    let r4_y = r3_y + row_h + row_gap;
    let r4_specs: [(&str, char, char, &'static [FbKey]); 10] = [
        ("Q", 'q', 'Q', &[FbKey::Q]),
        ("W", 'w', 'W', &[FbKey::W]),
        ("E", 'e', 'E', &[FbKey::E]),
        ("R", 'r', 'R', &[FbKey::R]),
        ("T", 't', 'T', &[FbKey::T]),
        ("Y", 'y', 'Y', &[FbKey::Y]),
        ("U", 'u', 'U', &[FbKey::U]),
        ("I", 'i', 'I', &[FbKey::I]),
        ("O", 'o', 'O', &[FbKey::O]),
        ("P", 'p', 'P', &[FbKey::P]),
    ];
    for (i, &(p, cn, cs, fb)) in r4_specs.iter().enumerate() {
        keys.push(KeyDef {
            shape: KeyShape::Rect { x: qx0 + (i as i32) * pitch, y: r4_y, w: unit_w, h: row_h },
            primary: p,
            secondary: "",
            primary_color: COL_LEGEND_WHITE,
            fb_keys: fb,
            behavior: KeyBehavior::Char { normal: cn, shifted: cs },
            is_space: false,
        });
    }

    // Row 5: A..L + tall Enter (col 9 spanning Row 5 & Row 6!)
    let r5_y = r4_y + row_h + row_gap;
    let r5_specs: [(&str, char, char, &'static [FbKey]); 9] = [
        ("A", 'a', 'A', &[FbKey::A]),
        ("S", 's', 'S', &[FbKey::S]),
        ("D", 'd', 'D', &[FbKey::D]),
        ("F", 'f', 'F', &[FbKey::F]),
        ("G", 'g', 'G', &[FbKey::G]),
        ("H", 'h', 'H', &[FbKey::H]),
        ("J", 'j', 'J', &[FbKey::J]),
        ("K", 'k', 'K', &[FbKey::K]),
        ("L", 'l', 'L', &[FbKey::L]),
    ];
    for (i, &(p, cn, cs, fb)) in r5_specs.iter().enumerate() {
        keys.push(KeyDef {
            shape: KeyShape::Rect { x: qx0 + (i as i32) * pitch, y: r5_y, w: unit_w, h: row_h },
            primary: p,
            secondary: "",
            primary_color: COL_LEGEND_WHITE,
            fb_keys: fb,
            behavior: KeyBehavior::Char { normal: cn, shifted: cs },
            is_space: false,
        });
    }
    keys.push(KeyDef {
        shape: KeyShape::Rect {
            x: qx0 + 9 * pitch,
            y: r5_y,
            w: unit_w,
            h: row_h * 2 + row_gap,
        },
        primary: "↵",
        secondary: "Ins",
        primary_color: COL_LEGEND_WHITE,
        fb_keys: &[FbKey::Enter, FbKey::NumPadEnter],
        behavior: KeyBehavior::Special { normal: Key::Enter, shifted: None },
        is_space: false,
    });

    // Row 6: Z..M, ,<, .> (cols 0..8; col 9 is bottom of tall Enter)
    let r6_y = r5_y + row_h + row_gap;
    let r6_specs: [(&str, &str, char, char, &'static [FbKey]); 9] = [
        ("Z", "", 'z', 'Z', &[FbKey::Z]),
        ("X", "", 'x', 'X', &[FbKey::X]),
        ("C", "", 'c', 'C', &[FbKey::C]),
        ("V", "", 'v', 'V', &[FbKey::V]),
        ("B", "", 'b', 'B', &[FbKey::B]),
        ("N", "", 'n', 'N', &[FbKey::N]),
        ("M", "", 'm', 'M', &[FbKey::M]),
        (",", "<", ',', '<', &[FbKey::Comma]),
        (".", ">", '.', '>', &[FbKey::Period]),
    ];
    for (i, &(p, s, cn, cs, fb)) in r6_specs.iter().enumerate() {
        keys.push(KeyDef {
            shape: KeyShape::Rect { x: qx0 + (i as i32) * pitch, y: r6_y, w: unit_w, h: row_h },
            primary: p,
            secondary: s,
            primary_color: COL_LEGEND_WHITE,
            fb_keys: fb,
            behavior: KeyBehavior::Char { normal: cn, shifted: cs },
            is_space: false,
        });
    }

    // Row 7: Shift (1.5u), Ctrl (1u), Alt (1u), Space (2.5u), ;: (1u), '" (1u), Shift (2u)
    let r7_y = r6_y + row_h + row_gap;
    let total_w = 10 * unit_w + 9 * qgap; // 666px
    let w_lshift = 96;
    let w_ctrl = 63;
    let w_alt = 63;
    let w_space = 166;
    let w_semi = 63;
    let w_apos = 63;
    let w_rshift = total_w - (w_lshift + w_ctrl + w_alt + w_space + w_semi + w_apos + 6 * qgap);

    let mut x = qx0;
    let r7_items: [(i32, &str, &str, u32, &'static [FbKey], KeyBehavior, bool); 7] = [
        (w_lshift, "Shift", "", COL_LEGEND_GREEN, &[FbKey::LeftShift], KeyBehavior::Modifier(ModKind::Shift), false),
        (w_ctrl, "Ctrl", "", COL_LEGEND_WHITE, &[FbKey::LeftCtrl, FbKey::RightCtrl], KeyBehavior::Modifier(ModKind::Ctrl), false),
        (w_alt, "Alt", "", COL_LEGEND_AMBER, &[FbKey::LeftAlt, FbKey::RightAlt], KeyBehavior::Modifier(ModKind::Alt), false),
        (w_space, "", "", COL_LEGEND_WHITE, &[FbKey::Space], KeyBehavior::Char { normal: ' ', shifted: ' ' }, true),
        (w_semi, ";", ":", COL_LEGEND_WHITE, &[FbKey::Semicolon], KeyBehavior::Char { normal: ';', shifted: ':' }, false),
        (w_apos, "'", "\"", COL_LEGEND_WHITE, &[FbKey::Apostrophe], KeyBehavior::Char { normal: '\'', shifted: '"' }, false),
        (w_rshift, "Shift", "", COL_LEGEND_GREEN, &[FbKey::RightShift], KeyBehavior::Modifier(ModKind::Shift), false),
    ];
    for &(w, p, s, col, fb, beh, is_sp) in &r7_items {
        keys.push(KeyDef {
            shape: KeyShape::Rect { x, y: r7_y, w, h: row_h },
            primary: p,
            secondary: s,
            primary_color: col,
            fb_keys: fb,
            behavior: beh,
            is_space: is_sp,
        });
        x += w + qgap;
    }

    keys
}

// ---------------------------------------------------------------------------
// Software 2D drawing primitives for the ClockworkPi PicoCalc shell & keycaps
// ---------------------------------------------------------------------------

#[inline]
fn blend_rgb(a: u32, b: u32, t_num: u32, t_den: u32) -> u32 {
    let ar = (a >> 16) & 0xFF;
    let ag = (a >> 8) & 0xFF;
    let ab = a & 0xFF;
    let br = (b >> 16) & 0xFF;
    let bg = (b >> 8) & 0xFF;
    let bb = b & 0xFF;
    let r = (ar * (t_den - t_num) + br * t_num) / t_den;
    let g = (ag * (t_den - t_num) + bg * t_num) / t_den;
    let bl = (ab * (t_den - t_num) + bb * t_num) / t_den;
    0xFF00_0000 | (r << 16) | (g << 8) | bl
}

#[inline]
fn set_px(buf: &mut [u32], x: i32, y: i32, col: u32) {
    if x >= 0 && x < WIN_W as i32 && y >= 0 && y < WIN_H as i32 {
        buf[(y as usize) * WIN_W + (x as usize)] = col;
    }
}

fn fill_round_rect(buf: &mut [u32], x: i32, y: i32, w: i32, h: i32, r: i32, top_col: u32, bot_col: u32) {
    let r = r.min(w / 2).min(h / 2).max(0);
    let r2 = r * r;
    for dy in 0..h {
        let col = if h > 1 && top_col != bot_col {
            blend_rgb(top_col, bot_col, dy as u32, (h - 1) as u32)
        } else {
            top_col
        };
        let mut x0 = 0;
        let mut x1 = w;
        if dy < r {
            let cy = r - 1 - dy;
            let mut inset = 0;
            while inset < r && (r - 1 - inset) * (r - 1 - inset) + cy * cy > r2 {
                inset += 1;
            }
            x0 = inset;
            x1 = w - inset;
        } else if dy >= h - r {
            let cy = dy - (h - r);
            let mut inset = 0;
            while inset < r && (r - 1 - inset) * (r - 1 - inset) + cy * cy > r2 {
                inset += 1;
            }
            x0 = inset;
            x1 = w - inset;
        }
        let py = y + dy;
        if py < 0 || py >= WIN_H as i32 {
            continue;
        }
        let row_off = (py as usize) * WIN_W;
        let sx = (x + x0).max(0) as usize;
        let ex = (x + x1).min(WIN_W as i32).max(0) as usize;
        if sx < ex {
            buf[row_off + sx..row_off + ex].fill(col);
        }
    }
}

fn stroke_round_rect(buf: &mut [u32], x: i32, y: i32, w: i32, h: i32, r: i32, col: u32) {
    let r = r.min(w / 2).min(h / 2).max(0);
    // Horizontal edges
    for dx in r..(w - r) {
        set_px(buf, x + dx, y, col);
        set_px(buf, x + dx, y + h - 1, col);
    }
    // Vertical edges
    for dy in r..(h - r) {
        set_px(buf, x, y + dy, col);
        set_px(buf, x + w - 1, y + dy, col);
    }
    // Corner arcs
    let r2 = r * r;
    for dy in 0..r {
        let cy = r - 1 - dy;
        let mut inset = 0;
        while inset < r && (r - 1 - inset) * (r - 1 - inset) + cy * cy > r2 {
            inset += 1;
        }
        set_px(buf, x + inset, y + dy, col);
        set_px(buf, x + w - 1 - inset, y + dy, col);
        set_px(buf, x + inset, y + h - 1 - dy, col);
        set_px(buf, x + w - 1 - inset, y + h - 1 - dy, col);
    }
}

fn fill_circle(buf: &mut [u32], cx: i32, cy: i32, r: i32, col: u32) {
    let r2 = r * r;
    for dy in -r..=r {
        for dx in -r..=r {
            if dx * dx + dy * dy <= r2 {
                set_px(buf, cx + dx, cy + dy, col);
            }
        }
    }
}

fn draw_text_scaled(buf: &mut [u32], text: &str, mut x: i32, y: i32, scale: i32, col: u32) {
    for ch in text.chars() {
        let g = lookup_glyph(ch);
        let adv = g.advance as i32;
        for row in 0..FONT_LINE_H {
            let bits = g.rows[row];
            for c in 0..16 {
                if (bits & (0x8000 >> c)) != 0 {
                    for sy in 0..scale {
                        for sx in 0..scale {
                            set_px(buf, x + (c as i32) * scale + sx, y + (row as i32) * scale + sy, col);
                        }
                    }
                }
            }
        }
        x += adv * scale;
    }
}

/// Draws vertical text rotated 90° clockwise (like the iconic `PicoCalc` right-bezel logo!).
fn draw_text_vertical_cw(buf: &mut [u32], text: &str, x: i32, mut y: i32, scale: i32, col: u32) {
    let max_row = (FONT_LINE_H as i32) - 1;
    for ch in text.chars() {
        let g = lookup_glyph(ch);
        let adv = g.advance as i32;
        for row in 0..FONT_LINE_H {
            let bits = g.rows[row];
            for c in 0..16 {
                if (bits & (0x8000 >> c)) != 0 {
                    let rx = (max_row - row as i32) * scale;
                    let ry = (c as i32) * scale;
                    for sy in 0..scale {
                        for sx in 0..scale {
                            set_px(buf, x + rx + sx, y + ry + sy, col);
                        }
                    }
                }
            }
        }
        y += adv * scale;
    }
}

fn render_static_shell(buf: &mut [u32]) {
    // 1. Power button bump on top-right edge
    fill_round_rect(buf, 585, 0, 44, 6, 2, 0xFF5A6068, 0xFF33373C);

    // 2. Main gunmetal ClockworkPi PicoCalc body
    fill_round_rect(buf, 4, 3, (WIN_W - 8) as i32, (WIN_H - 7) as i32, 16, COL_SHELL_TOP, COL_SHELL_BOT);
    stroke_round_rect(buf, 4, 3, (WIN_W - 8) as i32, (WIN_H - 7) as i32, 16, COL_SHELL_RIM);
    stroke_round_rect(buf, 5, 4, (WIN_W - 10) as i32, (WIN_H - 9) as i32, 15, COL_SHELL_SHADOW);

    // 3. Top bezel branding: `clockwork` pill badge on left, `ON/OFF` on right
    fill_round_rect(buf, 26, 7, 118, 17, 8, 0xFFB5BCC2, 0xFF9EA5AC);
    let cw_w = measure_str_px("clockwork") as i32 * 2;
    let bezel_y_adj = if FONT_LINE_H >= 10 { -2 } else { 0 };
    draw_text_scaled(buf, "clockwork", 26 + (118 - cw_w) / 2, 9 + bezel_y_adj, 2, 0xFF23272B);
    draw_text_scaled(buf, "ON/OFF", 574, 11 + bezel_y_adj, 2, 0xFFC5CCD2);

    // 4. Recessed black glass display window (around 640x640 LCD + right branding strip)
    let gx = 18;
    let gy = 27;
    let gw = WIN_W as i32 - 36;
    let gh = 650;
    fill_round_rect(buf, gx - 1, gy - 1, gw + 2, gh + 2, 10, COL_SHELL_SHADOW, COL_SHELL_RIM);
    fill_round_rect(buf, gx, gy, gw, gh, 9, COL_GLASS, COL_GLASS);
    stroke_round_rect(buf, gx, gy, gw, gh, 9, COL_GLASS_RIM);

    // Right glass strip: glowing green power LED + vertical `PicoCalc` legend
    let strip_cx = (LCD_X + SCREEN_W * LCD_SCALE) as i32 + 16;
    fill_circle(buf, strip_cx, 60, 6, 0xFF174A2B); // subtle LED halo
    fill_circle(buf, strip_cx, 60, 4, 0xFF39E078); // bright green LED
    fill_circle(buf, strip_cx - 1, 59, 1, 0xFFA8FFD0); // specular highlight
    let logo_x = strip_cx - (FONT_LINE_H as i32 - 1);
    draw_text_vertical_cw(buf, "PicoCalc", logo_x, 76, 2, 0xFFD4DBE0);

    // 5. Recessed keyboard deck (upper nav/fn + lower QWERTY separated by horizontal groove)
    let dx = 18;
    let dy = 681;
    let dw = WIN_W as i32 - 36;
    let dh = 203;
    fill_round_rect(buf, dx, dy, dw, dh, 8, COL_DECK, COL_DECK);
    stroke_round_rect(buf, dx, dy, dw, dh, 8, COL_DECK_GROOVE);

    // Recessed D-pad housing square
    fill_round_rect(buf, 26, 686, 98, 69, 10, 0xFF1B1E22, 0xFF25292E);
    stroke_round_rect(buf, 26, 686, 98, 69, 10, 0xFF121417);
    // Horizontal separator groove between upper block and 10-col QWERTY block
    fill_round_rect(buf, 24, 758, WIN_W as i32 - 48, 2, 0, COL_DECK_GROOVE, 0xFF343940);
}

fn draw_key(buf: &mut [u32], k: &KeyDef, pressed: bool, latched: bool, hovered: bool) {
    let (top, bot, border, hi) = if pressed {
        (COL_KEY_PRESSED_TOP, COL_KEY_PRESSED_BOT, COL_KEY_PRESSED_GLOW, COL_KEY_PRESSED_GLOW)
    } else if latched {
        (COL_KEY_LATCHED_TOP, COL_KEY_LATCHED_BOT, COL_KEY_LATCHED_GLOW, COL_KEY_LATCHED_GLOW)
    } else if hovered {
        (COL_KEY_HOVER_TOP, COL_KEY_HOVER_BOT, COL_KEY_BORDER, 0xFF707882)
    } else {
        (COL_KEY_TOP, COL_KEY_BOT, COL_KEY_BORDER, COL_KEY_BEVEL_HI)
    };

    let y_off = if pressed { 1 } else { 0 };

    match k.shape {
        KeyShape::Rect { x, y, w, h } => {
            // Subtle drop shadow when unpressed
            if !pressed {
                fill_round_rect(buf, x, y + 2, w, h, 4, 0xFF121417, 0xFF121417);
            }
            let ky = y + y_off;
            fill_round_rect(buf, x, ky, w, h, 4, top, bot);
            stroke_round_rect(buf, x, ky, w, h, 4, border);
            // Crisp top inner bevel
            for bx in (x + 3)..(x + w - 3) {
                set_px(buf, bx, ky + 1, hi);
            }

            // Latched indicator LED dot in top-right corner for Shift/Ctrl/Alt/CapsLK
            if latched {
                fill_circle(buf, x + w - 6, ky + 5, 2, COL_KEY_LATCHED_GLOW);
            }

            if k.is_space {
                // Iconic PicoCalc spacebar `[___]` bracket + tiny amber backlight icon
                let sx = x + w / 2 - 18;
                let sy = ky + h / 2 + 3;
                for bx in sx..(sx + 36) {
                    set_px(buf, bx, sy, COL_LEGEND_WHITE);
                    set_px(buf, bx, sy - 1, COL_LEGEND_WHITE);
                }
                for by in (sy - 5)..=sy {
                    set_px(buf, sx, by, COL_LEGEND_WHITE);
                    set_px(buf, sx + 1, by, COL_LEGEND_WHITE);
                    set_px(buf, sx + 34, by, COL_LEGEND_WHITE);
                    set_px(buf, sx + 35, by, COL_LEGEND_WHITE);
                }
                // Tiny amber backlight icon in top-right of spacebar
                fill_circle(buf, x + w - 10, ky + 6, 2, COL_LEGEND_AMBER);
            } else if k.secondary.is_empty() {
                // Bold 2x centered legend (falls back to 1x only if text is wider than key)
                let th1 = FONT_LINE_H as i32 - 1;
                let th2 = th1 * 2;
                let tw2 = measure_str_px(k.primary) as i32 * 2;
                let (sc, tw, th) = if tw2 + 8 <= w {
                    (2, tw2, th2)
                } else {
                    (1, measure_str_px(k.primary) as i32, th1)
                };
                let tx = x + (w - tw) / 2;
                let ty = ky + (h - th) / 2;
                let col = if pressed { 0xFFFFFFFF } else { k.primary_color };
                draw_text_scaled(buf, k.primary, tx, ty, sc, col);
            } else if h >= 36 {
                // Tall Enter key: `↵` center + green `Ins` top-right
                let sw = measure_str_px(k.secondary) as i32;
                draw_text_scaled(buf, k.secondary, x + w - sw - 6, ky + 4, 1, COL_LEGEND_GREEN);
                let pw = measure_str_px(k.primary) as i32 * 2;
                let col = if pressed { 0xFFFFFFFF } else { k.primary_color };
                draw_text_scaled(buf, k.primary, x + (w - pw) / 2, ky + 18, 2, col);
            } else {
                // Dual legend side-by-side: bold 2x when it fits cleanly, else 2x primary + 1x secondary
                let th1 = FONT_LINE_H as i32 - 1;
                let th2 = th1 * 2;
                let pw2 = measure_str_px(k.primary) as i32 * 2;
                let sw2 = measure_str_px(k.secondary) as i32 * 2;
                let sw1 = measure_str_px(k.secondary) as i32;
                let pcol = if pressed { 0xFFFFFFFF } else { k.primary_color };
                if pw2 + 6 + sw2 + 8 <= w {
                    let total = pw2 + 6 + sw2;
                    let tx = x + (w - total) / 2;
                    let ty = ky + (h - th2) / 2;
                    draw_text_scaled(buf, k.primary, tx, ty, 2, pcol);
                    draw_text_scaled(buf, k.secondary, tx + pw2 + 6, ty, 2, COL_LEGEND_GREEN);
                } else {
                    let total = pw2 + 5 + sw1;
                    let tx = x + (w - total) / 2;
                    draw_text_scaled(buf, k.primary, tx, ky + (h - th2) / 2, 2, pcol);
                    draw_text_scaled(buf, k.secondary, tx + pw2 + 5, ky + (h - th1) / 2 + 1, 1, COL_LEGEND_GREEN);
                }
            }
        }
        KeyShape::DpadUp { cx, cy, r }
        | KeyShape::DpadDown { cx, cy, r }
        | KeyShape::DpadLeft { cx, cy, r }
        | KeyShape::DpadRight { cx, cy, r } => {
            // Fill the diamond wedge matching this D-pad direction
            for dy in -r..=r {
                for dx in -r..=r {
                    let px = cx + dx;
                    let py = cy + dy;
                    if k.shape.contains(px, py) {
                        // Subtle highlight edge on outer perimeter
                        let on_edge = (dx.abs() + dy.abs()) >= r - 1
                            || match k.shape {
                                KeyShape::DpadUp { .. } => dy == -5 || (dy.abs() - dx.abs()).abs() <= 1,
                                KeyShape::DpadDown { .. } => dy == 5 || (dy.abs() - dx.abs()).abs() <= 1,
                                KeyShape::DpadLeft { .. } => dx == -5 || (dx.abs() - dy.abs()).abs() <= 1,
                                KeyShape::DpadRight { .. } => dx == 5 || (dx.abs() - dy.abs()).abs() <= 1,
                                _ => false,
                            };
                        let c = if on_edge {
                            border
                        } else if dy < 0 {
                            top
                        } else {
                            bot
                        };
                        set_px(buf, px, py + y_off, c);
                    }
                }
            }
            // Bold 2x arrow glyph centered in the wedge
            let (ax, ay) = match k.shape {
                KeyShape::DpadUp { cx, cy, r } => (cx - 4, cy - r * 2 / 3 - 5),
                KeyShape::DpadDown { cx, cy, r } => (cx - 4, cy + r * 2 / 3 - 8),
                KeyShape::DpadLeft { cx, cy, r } => (cx - r * 2 / 3 - 4, cy - 7),
                KeyShape::DpadRight { cx, cy, r } => (cx + r * 2 / 3 - 6, cy - 7),
                _ => (0, 0),
            };
            let col = if pressed { 0xFFFFFFFF } else { COL_LEGEND_WHITE };
            draw_text_scaled(buf, k.primary, ax, ay + y_off, 2, col);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn picocalc_has_exact_67_physical_keys_and_hit_testing() {
        let chassis = PicoCalcChassis::new();
        assert_eq!(chassis.key_count(), 67);
        // Verify D-pad center-top hits DpadUp (index 0)
        assert!(chassis.keys[0].shape.contains(75, 698));
        // Verify Spacebar hits space key
        assert!(chassis.keys.iter().any(|k| k.is_space && k.shape.contains(320, 868)));
    }
}
