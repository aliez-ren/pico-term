//! Field arithmetic modulo 2^255 - 19 for the RP2350, in place of curve25519-dalek's for any processor with
//! 32 bits. Its numbers have ten words with 25 or 26 bits each, these have eight full ones. `flake.nix` puts
//! this into both versions of the crate, so it has the functions of both.

use core::fmt::Debug;
use core::ops::{Add, AddAssign, Mul, MulAssign, Neg, Sub, SubAssign};

use subtle::{Choice, ConditionallySelectable};
#[cfg(feature = "zeroize")]
use zeroize::Zeroize;

mod umaal;

/// Any number below 2^256, which stands for what is left of it modulo 2^255 - 19. The crate knows it by this
/// name.
#[derive(Copy, Clone)]
pub struct FieldElement2625(umaal::Words);

impl Debug for FieldElement2625 {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        write!(f, "FieldElement2625({:?})", &self.0[..])
    }
}

#[cfg(feature = "zeroize")]
impl Zeroize for FieldElement2625 {
    fn zeroize(&mut self) {
        self.0.zeroize();
    }
}

impl<'a> AddAssign<&'a FieldElement2625> for FieldElement2625 {
    fn add_assign(&mut self, other: &'a FieldElement2625) {
        *self = &*self + other;
    }
}

impl<'a> Add<&'a FieldElement2625> for &FieldElement2625 {
    type Output = FieldElement2625;

    fn add(self, other: &'a FieldElement2625) -> FieldElement2625 {
        FieldElement2625(umaal::add(&self.0, &other.0))
    }
}

impl<'a> SubAssign<&'a FieldElement2625> for FieldElement2625 {
    fn sub_assign(&mut self, other: &'a FieldElement2625) {
        *self = &*self - other;
    }
}

impl<'a> Sub<&'a FieldElement2625> for &FieldElement2625 {
    type Output = FieldElement2625;

    fn sub(self, other: &'a FieldElement2625) -> FieldElement2625 {
        FieldElement2625(umaal::sub(&self.0, &other.0))
    }
}

impl<'a> MulAssign<&'a FieldElement2625> for FieldElement2625 {
    fn mul_assign(&mut self, other: &'a FieldElement2625) {
        *self = &*self * other;
    }
}

impl<'a> Mul<&'a FieldElement2625> for &FieldElement2625 {
    type Output = FieldElement2625;

    fn mul(self, other: &'a FieldElement2625) -> FieldElement2625 {
        FieldElement2625(umaal::mul(&self.0, &other.0))
    }
}

impl Neg for &FieldElement2625 {
    type Output = FieldElement2625;

    fn neg(self) -> FieldElement2625 {
        &FieldElement2625::ZERO - self
    }
}

/// `b` if it is the `choice`, and `a` otherwise.
fn select(a: &umaal::Words, b: &umaal::Words, choice: Choice) -> umaal::Words {
    core::array::from_fn(|i| u32::conditional_select(&a[i], &b[i], choice))
}

impl ConditionallySelectable for FieldElement2625 {
    fn conditional_select(a: &Self, b: &Self, choice: Choice) -> Self {
        Self(select(&a.0, &b.0, choice))
    }

    fn conditional_assign(&mut self, other: &Self, choice: Choice) {
        for (word, other) in self.0.iter_mut().zip(&other.0) {
            word.conditional_assign(other, choice);
        }
    }

    fn conditional_swap(a: &mut Self, b: &mut Self, choice: Choice) {
        for (a, b) in a.0.iter_mut().zip(&mut b.0) {
            u32::conditional_swap(a, b, choice);
        }
    }
}

#[allow(dead_code)]
impl FieldElement2625 {
    /// From words with 26 and 25 bits in turns, as the crate has its constants.
    pub(crate) const fn from_limbs(limbs: [u32; 10]) -> FieldElement2625 {
        let mut words = [0; 8];
        // What is there from the word `at` on, and how many bits before the next one of `limbs`.
        let (mut rest, mut bits, mut at, mut i) = (0_u64, 0, 0, 0);
        while i < 10 {
            rest += (limbs[i] as u64) << bits;
            bits += 26 - i % 2;
            if bits >= 32 {
                words[at] = rest as u32;
                rest >>= 32;
                bits -= 32;
                at += 1;
            }
            i += 1;
        }
        words[at] = rest as u32;
        assert!(at == 7 && rest >> 32 == 0);
        FieldElement2625(words)
    }

    /// The scalar 0.
    pub const ZERO: FieldElement2625 = FieldElement2625([0; 8]);
    /// The scalar 1.
    pub const ONE: FieldElement2625 = FieldElement2625([1, 0, 0, 0, 0, 0, 0, 0]);
    /// The scalar -1.
    pub const MINUS_ONE: FieldElement2625 = FieldElement2625([
        0xFFFF_FFEC,
        u32::MAX,
        u32::MAX,
        u32::MAX,
        u32::MAX,
        u32::MAX,
        u32::MAX,
        0x7FFF_FFFF,
    ]);

    /// Invert the sign of this field element.
    pub fn negate(&mut self) {
        *self = -&*self;
    }

    /// Given `k > 0`, return `self^(2^k)`.
    pub fn pow2k(&self, k: u32) -> FieldElement2625 {
        debug_assert!(k > 0);
        let mut power = self.square();
        for _ in 1..k {
            power = power.square();
        }
        power
    }

    /// Load the low 255 bits of a 256-bit input, which need not be the smallest number for it.
    pub const fn from_bytes(data: &[u8; 32]) -> FieldElement2625 {
        let mut words = [0; 8];
        let mut i = 0;
        while i < 8 {
            let at = 4 * i;
            words[i] = u32::from_le_bytes([data[at], data[at + 1], data[at + 2], data[at + 3]]);
            i += 1;
        }
        words[7] &= 0x7FFF_FFFF;
        FieldElement2625(words)
    }

    /// Version 4 has this name for [`Self::to_bytes`].
    pub fn as_bytes(&self) -> [u8; 32] {
        self.to_bytes()
    }

    /// Serialize this to a 32-byte array. The encoding is canonical.
    pub fn to_bytes(self) -> [u8; 32] {
        /// Takes the highest bit away, and adds so much. Nothing is left above 2^256.
        fn add_below_the_top(words: &mut umaal::Words, number: u32) {
            words[7] &= 0x7FFF_FFFF;
            let mut carry = u64::from(number);
            for word in words {
                carry += u64::from(*word);
                *word = carry as u32;
                carry >>= 32;
            }
        }

        let mut words = self.0;
        // Below 2^255 + 19 then.
        let top = words[7] >> 31;
        add_below_the_top(&mut words, 19 * top);
        // If this gets to 2^255, it was p or more, and without that bit it is right. If not, 19 is too much.
        let mut more = words;
        let top = more[7] >> 31;
        more[7] &= 0x7FFF_FFFF;
        let mut carry = 19;
        for word in &mut more {
            carry += u64::from(*word);
            *word = carry as u32;
            carry >>= 32;
        }
        let is_more = top | more[7] >> 31;
        more[7] &= 0x7FFF_FFFF;
        let words = select(&words, &more, Choice::from(is_more as u8));

        let mut bytes = [0; 32];
        for (bytes, word) in bytes.chunks_exact_mut(4).zip(words) {
            bytes.copy_from_slice(&word.to_le_bytes());
        }
        bytes
    }

    /// Compute `self^2`.
    pub fn square(&self) -> FieldElement2625 {
        self * self
    }

    /// Compute `2*self^2`.
    pub fn square2(&self) -> FieldElement2625 {
        let square = self.square();
        &square + &square
    }
}
