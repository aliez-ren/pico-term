//! Random bytes for all keys: those of SSH, TLS and Tailscale.

use core::cell::Cell;

use critical_section::Mutex;
use embassy_rp::Peri;
use embassy_rp::clocks::RoscRng;
use embassy_rp::peripherals::TRNG;
use embassy_rp::trng::Trng;
use embassy_time::{Duration, Instant, with_timeout};
use tailfeather::tunnel::crypto::hash;

/// BLAKE2s in counter mode, seeded from the TRNG and the ring oscillator. Either is enough alone.
///
/// What the oscillator gives may not be used as it is: bits that are read right after each other
/// depend on each other.
pub struct Rng;

/// `None` until [`seed`] is done.
static SEED: Mutex<Cell<Option<[u8; 32]>>> = Mutex::new(Cell::new(None));

/// To be awaited before anything connects.
pub async fn seed(trng: Peri<'static, TRNG>) {
    let mut entropy = [0; 64];
    // picocalc-sim has no TRNG.
    let _ = with_timeout(
        Duration::from_millis(500),
        Trng::new(trng, crate::Irqs, embassy_rp::trng::Config::default()).fill_bytes(&mut entropy),
    )
    .await;
    let mut noise = [0; 1024];
    RoscRng.fill_bytes(&mut noise);
    // Different on every chip, in case both sources fail.
    let chip = embassy_rp::otp::get_private_random_number().unwrap_or_default().to_le_bytes();
    let time = Instant::now().as_ticks().to_le_bytes();
    let seed = hash(&[&entropy, &noise, &chip, &time]);
    critical_section::with(|cs| SEED.borrow(cs).set(Some(seed)));
}

/// There is no seed yet.
struct NotSeeded;

fn fill(out: &mut [u8]) -> Result<(), NotSeeded> {
    for chunk in out.chunks_mut(32) {
        let mut noise = [0; 8];
        RoscRng.fill_bytes(&mut noise);
        let block = critical_section::with(|cs| {
            let seed = SEED.borrow(cs).get().ok_or(NotSeeded)?;
            SEED.borrow(cs).set(Some(hash(&[b"next", &seed, &noise])));
            Ok(hash(&[b"output", &seed, &noise]))
        })?;
        chunk.copy_from_slice(&block[..chunk.len()]);
    }
    Ok(())
}

impl rand_core::RngCore for Rng {
    fn next_u32(&mut self) -> u32 {
        let mut bytes = [0; 4];
        self.fill_bytes(&mut bytes);
        u32::from_le_bytes(bytes)
    }

    fn next_u64(&mut self) -> u64 {
        let mut bytes = [0; 8];
        self.fill_bytes(&mut bytes);
        u64::from_le_bytes(bytes)
    }

    fn fill_bytes(&mut self, out: &mut [u8]) {
        // Better no key than one that can be guessed.
        assert!(fill(out).is_ok(), "random bytes before there is a seed");
    }

    fn try_fill_bytes(&mut self, out: &mut [u8]) -> Result<(), rand_core::Error> {
        self.fill_bytes(out);
        Ok(())
    }
}

impl rand_core::CryptoRng for Rng {}

/// Where `getrandom` gets its bytes, which the keys of SSH are made of.
///
/// # Safety
/// `dest` has to have room for `len` bytes, or be null.
#[expect(unsafe_code, reason = "`getrandom` finds it by its name")]
#[unsafe(no_mangle)]
unsafe extern "Rust" fn __getrandom_v03_custom(
    dest: *mut u8,
    len: usize,
) -> Result<(), getrandom::Error> {
    if dest.is_null() {
        return Err(getrandom::Error::new_custom(1));
    }
    // SAFETY: `getrandom` has this much room there. It may not have set it to anything yet.
    let out = unsafe {
        dest.write_bytes(0, len);
        core::slice::from_raw_parts_mut(dest, len)
    };
    fill(out).map_err(|NotSeeded| getrandom::Error::new_custom(2))
}
