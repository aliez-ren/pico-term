//! C interface, declared in `include/picocalc_chassis.h`. What C only has to have room for is
//! `MaybeUninit`, and none of the pointers may be null, but that of [`picocalc_chassis_free`].

#![expect(unsafe_code, reason = "names for C, which nothing else has")]

use std::mem::MaybeUninit;
use std::ptr;

use crate::{KeyEvent, PicoCalcChassis, buffer_size};

/// `PICOCALC_CHASSIS_MAX_EVENTS`: one key and the four modifiers fit easily.
const MAX_EVENTS: usize = 8;

type Events = [MaybeUninit<KeyEvent>; MAX_EVENTS];

fn emit(events: &[KeyEvent], out: &mut Events) -> usize {
    for (to, event) in out.iter_mut().zip(events) {
        to.write(*event);
    }
    events.len().min(MAX_EVENTS)
}

fn emit_pixels(n: usize, out: &mut MaybeUninit<u32>) {
    out.write(u32::try_from(n).unwrap_or(u32::MAX));
}

#[unsafe(no_mangle)]
extern "C" fn picocalc_chassis_size(
    lcd_scale: u32,
    w: &mut MaybeUninit<u32>,
    h: &mut MaybeUninit<u32>,
) {
    let (width, height) = buffer_size(lcd_scale.max(1) as usize);
    emit_pixels(width, w);
    emit_pixels(height, h);
}

#[unsafe(no_mangle)]
extern "C" fn picocalc_chassis_new(lcd_scale: u32) -> Box<PicoCalcChassis> {
    Box::new(PicoCalcChassis::new(lcd_scale as usize))
}

#[unsafe(no_mangle)]
extern "C" fn picocalc_chassis_free(c: Option<Box<PicoCalcChassis>>) {
    drop(c);
}

#[unsafe(no_mangle)]
extern "C" fn picocalc_chassis_set_scale(c: &mut PicoCalcChassis, lcd_scale: u32) {
    c.set_scale(lcd_scale as usize);
}

#[unsafe(no_mangle)]
extern "C" fn picocalc_chassis_lcd_origin(
    c: &PicoCalcChassis,
    x: &mut MaybeUninit<u32>,
    y: &mut MaybeUninit<u32>,
) {
    let (left, top) = c.lcd_origin();
    emit_pixels(left, x);
    emit_pixels(top, y);
}

#[unsafe(no_mangle)]
extern "C" fn picocalc_chassis_mouse(
    c: &mut PicoCalcChassis,
    x: f32,
    y: f32,
    down: bool,
    out: &mut Events,
) -> usize {
    emit(&c.mouse(x, y, down), out)
}

#[unsafe(no_mangle)]
extern "C" fn picocalc_chassis_release_latched(c: &mut PicoCalcChassis, out: &mut Events) -> usize {
    emit(&c.release_latched(), out)
}

#[unsafe(no_mangle)]
extern "C" fn picocalc_chassis_release_all(c: &mut PicoCalcChassis, out: &mut Events) -> usize {
    emit(&c.release_all(), out)
}

#[unsafe(no_mangle)]
extern "C" fn picocalc_chassis_show_key(c: &mut PicoCalcChassis, key: u8, lit: bool) {
    c.show_key(key, lit);
}

#[unsafe(no_mangle)]
extern "C" fn picocalc_chassis_show_caps_lock(c: &mut PicoCalcChassis, on: bool) {
    c.show_caps_lock(on);
}

#[unsafe(no_mangle)]
extern "C" fn picocalc_chassis_draw(c: &mut PicoCalcChassis) -> *const u32 {
    c.draw().map_or(ptr::null(), <[u32]>::as_ptr)
}
