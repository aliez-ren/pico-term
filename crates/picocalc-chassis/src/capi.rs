//! C interface, declared in `include/picocalc_chassis.h`.

use std::ptr;

use crate::{KeyEvent, PicoCalcChassis, buffer_size};

/// `PICOCALC_CHASSIS_MAX_EVENTS`: one key and the four modifiers fit easily.
const MAX_EVENTS: usize = 8;

/// # Safety
/// `out` must have room for [`MAX_EVENTS`] events.
unsafe fn emit(events: &[KeyEvent], out: *mut KeyEvent) -> usize {
    let n = events.len().min(MAX_EVENTS);
    unsafe { ptr::copy_nonoverlapping(events.as_ptr(), out, n) };
    n
}

#[unsafe(no_mangle)]
unsafe extern "C" fn picocalc_chassis_size(lcd_scale: u32, w: *mut u32, h: *mut u32) {
    let (bw, bh) = buffer_size(lcd_scale.max(1) as usize);
    unsafe {
        *w = bw as u32;
        *h = bh as u32;
    }
}

#[unsafe(no_mangle)]
extern "C" fn picocalc_chassis_new(lcd_scale: u32) -> *mut PicoCalcChassis {
    Box::into_raw(Box::new(PicoCalcChassis::new(lcd_scale as usize)))
}

#[unsafe(no_mangle)]
unsafe extern "C" fn picocalc_chassis_free(c: *mut PicoCalcChassis) {
    if !c.is_null() {
        drop(unsafe { Box::from_raw(c) });
    }
}

#[unsafe(no_mangle)]
extern "C" fn picocalc_chassis_set_scale(c: &mut PicoCalcChassis, lcd_scale: u32) {
    c.set_scale(lcd_scale as usize);
}

#[unsafe(no_mangle)]
unsafe extern "C" fn picocalc_chassis_lcd_origin(c: &PicoCalcChassis, x: *mut u32, y: *mut u32) {
    let (lx, ly) = c.lcd_origin();
    unsafe {
        *x = lx as u32;
        *y = ly as u32;
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn picocalc_chassis_mouse(
    c: &mut PicoCalcChassis,
    x: f32,
    y: f32,
    down: bool,
    out: *mut KeyEvent,
) -> usize {
    unsafe { emit(&c.mouse(x, y, down), out) }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn picocalc_chassis_release_latched(
    c: &mut PicoCalcChassis,
    out: *mut KeyEvent,
) -> usize {
    unsafe { emit(&c.release_latched(), out) }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn picocalc_chassis_release_all(
    c: &mut PicoCalcChassis,
    out: *mut KeyEvent,
) -> usize {
    unsafe { emit(&c.release_all(), out) }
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
