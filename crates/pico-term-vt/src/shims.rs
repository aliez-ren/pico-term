//! Minimal C runtime shims required when linking freestanding `libghostty-vt.a` on bare-metal ARM
//! Cortex-M33.

#[unsafe(no_mangle)]
pub unsafe extern "C" fn strlen(mut s: *const u8) -> usize {
    let mut n = 0usize;
    unsafe {
        while *s != 0 {
            s = s.add(1);
            n += 1;
        }
    }
    n
}

#[unsafe(no_mangle)]
pub extern "C" fn fmax(a: f64, b: f64) -> f64 {
    if a.is_nan() {
        b
    } else if b.is_nan() || a > b {
        a
    } else {
        b
    }
}

#[expect(clippy::cast_precision_loss, reason = "below 2^52, where every integer has an f64")]
#[unsafe(no_mangle)]
pub extern "C" fn ceil(x: f64) -> f64 {
    if x.is_nan() || x.is_infinite() || x.abs() >= 4_503_599_627_370_496.0 {
        return x;
    }
    let t = (x as i64) as f64;
    if t < x { t + 1.0 } else { t }
}

#[expect(clippy::cast_precision_loss, reason = "below 2^52, where every integer has an f64")]
#[unsafe(no_mangle)]
pub extern "C" fn round(x: f64) -> f64 {
    if x.is_nan() || x.is_infinite() || x.abs() >= 4_503_599_627_370_496.0 {
        return x;
    }
    if x >= 0.0 {
        ((x + 0.5) as i64) as f64
    } else {
        ((x - 0.5) as i64) as f64
    }
}
