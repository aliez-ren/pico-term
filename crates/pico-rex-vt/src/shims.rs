//! Minimal C runtime shims required when linking freestanding `libghostty-vt.a`
//! (`-Dvt-features=-all,+snapshot,+render-state,+input-encode`) on bare-metal ARM Cortex-M33.

#[cfg(target_os = "none")]
mod bare_metal {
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
        } else if b.is_nan() {
            a
        } else if a > b {
            a
        } else {
            b
        }
    }

    #[unsafe(no_mangle)]
    pub extern "C" fn ceil(x: f64) -> f64 {
        if x.is_nan() || x.is_infinite() || x.abs() >= 4503599627370496.0 {
            return x;
        }
        let t = (x as i64) as f64;
        if t < x { t + 1.0 } else { t }
    }

    #[unsafe(no_mangle)]
    pub extern "C" fn round(x: f64) -> f64 {
        if x.is_nan() || x.is_infinite() || x.abs() >= 4503599627370496.0 {
            return x;
        }
        if x >= 0.0 {
            ((x + 0.5) as i64) as f64
        } else {
            ((x - 0.5) as i64) as f64
        }
    }
}
