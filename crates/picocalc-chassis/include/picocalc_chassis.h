#pragma once

// C interface of crates/picocalc-chassis: the PicoCalc's shell, its 67 keys and the on/off key,
// drawn around the LCD. Keys are the unshifted codes the STM32 keyboard controller uses (picocalc-sim/keys.h).

#include <stdbool.h>
#include <stddef.h>
#include <stdint.h>

#ifdef __cplusplus
extern "C" {
#endif

typedef struct picocalc_chassis picocalc_chassis_t;

typedef struct {
    uint8_t key;
    bool pressed;
} picocalc_chassis_event_t;

// More events than any one call below can produce.
#define PICOCALC_CHASSIS_MAX_EVENTS 8

// The picture's size in pixels when each LCD pixel covers lcd_scale by lcd_scale of them.
void picocalc_chassis_size(unsigned lcd_scale, unsigned *w, unsigned *h);
picocalc_chassis_t *picocalc_chassis_new(unsigned lcd_scale);
void picocalc_chassis_free(picocalc_chassis_t *c);
// Redraws everything at another scale; keys held or latched stay so.
void picocalc_chassis_set_scale(picocalc_chassis_t *c, unsigned lcd_scale);
// Where the LCD's top left pixel goes in the picture.
void picocalc_chassis_lcd_origin(const picocalc_chassis_t *c, unsigned *x, unsigned *y);

// The mouse is at (x, y) in the picture, with its button up or down. Writes the keys that go down
// or up because of it and returns how many. A click on Shift, Ctrl or Alt keeps that key down until
// another key has been typed, or it is clicked again.
size_t picocalc_chassis_mouse(picocalc_chassis_t *c, float x, float y, bool down,
                              picocalc_chassis_event_t out[PICOCALC_CHASSIS_MAX_EVENTS]);
// Lets go of the modifiers clicked earlier, once a key typed on the host's keyboard has used them.
size_t picocalc_chassis_release_latched(picocalc_chassis_t *c,
                                        picocalc_chassis_event_t out[PICOCALC_CHASSIS_MAX_EVENTS]);
// Lets go of everything the mouse holds.
size_t picocalc_chassis_release_all(picocalc_chassis_t *c,
                                    picocalc_chassis_event_t out[PICOCALC_CHASSIS_MAX_EVENTS]);

// Shows a key as pressed, and Caps Lock as on.
void picocalc_chassis_show_key(picocalc_chassis_t *c, uint8_t key, bool lit);
void picocalc_chassis_show_caps_lock(picocalc_chassis_t *c, bool on);
// Brings the picture up to date and returns it, as 0xAARRGGBB words, or NULL if nothing in it has
// changed since the last call. It stays valid until the next call with the same chassis.
const uint32_t *picocalc_chassis_draw(picocalc_chassis_t *c);

#ifdef __cplusplus
}
#endif
