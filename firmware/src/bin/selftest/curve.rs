//! The arithmetic in patches/curve25519-dalek, by itself and in what uses it.

use ed25519_dalek::{Signer, SigningKey};

#[expect(unsafe_code, reason = "it is in assembly")]
#[path = "../../../../patches/curve25519-dalek/field/umaal.rs"]
mod umaal;

use umaal::Words;

pub const TESTS: [(&str, &dyn Fn()); 3] = [
    ("words_are_right_modulo_p", &words_are_right_modulo_p),
    ("x25519_is_that_of_rfc_7748", &x25519_is_that_of_rfc_7748),
    ("ed25519_is_that_of_rfc_8032", &ed25519_is_that_of_rfc_8032),
];

const P: Words =
    [0xFFFF_FFED, u32::MAX, u32::MAX, u32::MAX, u32::MAX, u32::MAX, u32::MAX, 0x7FFF_FFFF];

fn minus(a: &Words, b: &Words) -> (Words, bool) {
    let mut less = false;
    let words = core::array::from_fn(|i| {
        let (word, first) = a[i].overflowing_sub(b[i]);
        let (word, second) = word.overflowing_sub(less.into());
        less = first || second;
        word
    });
    (words, less)
}

/// The smallest number for it.
fn smallest(mut a: Words) -> Words {
    while let (less, false) = minus(&a, &P) {
        a = less;
    }
    a
}

/// The sum of two that are below p, so nothing is lost.
fn slow_add(a: &Words, b: &Words) -> Words {
    let mut carry = 0;
    smallest(core::array::from_fn(|i| {
        let sum = u64::from(a[i]) + u64::from(b[i]) + carry;
        carry = sum >> 32;
        (sum & 0xFFFF_FFFF) as u32
    }))
}

/// Bit by bit.
fn slow_mul(a: &Words, b: &Words) -> Words {
    (0..256).rev().fold([0; 8], |sum, bit| {
        let sum = slow_add(&sum, &sum);
        if b[bit / 32] >> (bit % 32) & 1 == 1 { slow_add(&sum, a) } else { sum }
    })
}

fn words_are_right_modulo_p() {
    let mut random = 1_u32;
    let mut next = || {
        random = random.wrapping_mul(0x0019_660D).wrapping_add(0x3C6E_F35F);
        // The lower bits repeat soon.
        random >> 16
    };
    let near = |words: Words, more: u32| {
        let mut words = words;
        words[0] = words[0].wrapping_add(more);
        words
    };
    let mut numbers = [[0; 8]; 24];
    for (i, number) in numbers.iter_mut().enumerate() {
        *number = match i {
            0 => [0; 8],
            1 => near([0; 8], 1),
            2 => near([0; 8], 19),
            3 => near([0; 8], 38),
            4 => near(P, u32::MAX),
            5 => P,
            6 => near(P, 1),
            7 => near(P, 18),
            8 => [0, 0, 0, 0, 0, 0, 0, 1 << 31],
            // Two times p, and one less.
            9 => {
                [0xFFFF_FFDA, u32::MAX, u32::MAX, u32::MAX, u32::MAX, u32::MAX, u32::MAX, u32::MAX]
            }
            10 => {
                [0xFFFF_FFD9, u32::MAX, u32::MAX, u32::MAX, u32::MAX, u32::MAX, u32::MAX, u32::MAX]
            }
            11 => [u32::MAX; 8],
            // Words that are all ones or all zeros.
            12..=15 => core::array::from_fn(|_| if next() & 1 == 1 { u32::MAX } else { 0 }),
            _ => core::array::from_fn(|_| next() << 16 | next()),
        };
    }
    for a in &numbers {
        for b in &numbers {
            let (least_a, least_b) = (smallest(*a), smallest(*b));
            assert_eq!(smallest(umaal::mul(a, b)), slow_mul(&least_a, &least_b), "{a:x?} * {b:x?}");
            assert_eq!(smallest(umaal::add(a, b)), slow_add(&least_a, &least_b), "{a:x?} + {b:x?}");
            let difference = smallest(umaal::sub(a, b));
            assert_eq!(slow_add(&difference, &least_b), least_a, "{a:x?} - {b:x?}");
        }
    }
}

fn from_hex<const N: usize>(hex: &str) -> [u8; N] {
    assert_eq!(hex.len(), 2 * N);
    core::array::from_fn(|i| u8::from_str_radix(&hex[2 * i..2 * i + 2], 16).unwrap())
}

/// Says how long it takes, too: a thousand times as many microseconds as the test has milliseconds.
fn x25519_is_that_of_rfc_7748() {
    let scalar = from_hex("a546e36bf0527c9d3b16154b82465edd62144c0ac1fc5a18506a2244ba449ac4");
    let point = from_hex("e6db6867583030db3594c1a424b15f7c726624ec26b3353b10a903a6d0ab1c4c");
    let shared = from_hex("c3da55379de9c6908e94ea4df28d084f32eccf03491c71f754b4075577a28552");
    assert_eq!(x25519_dalek_2::x25519(scalar, point), shared);
    assert_eq!(x25519_dalek_3::x25519(scalar, point), shared);

    let (mut scalar, mut point) =
        (x25519_dalek_3::X25519_BASEPOINT_BYTES, x25519_dalek_3::X25519_BASEPOINT_BYTES);
    for _ in 0..1000 {
        (scalar, point) = (x25519_dalek_3::x25519(scalar, point), scalar);
    }
    assert_eq!(
        scalar,
        from_hex("684cf59ba83309552800ef566f2f4d3c1c3887c49360e3875f2eb94d99532c51")
    );
}

fn ed25519_is_that_of_rfc_8032() {
    let key = SigningKey::from_bytes(&from_hex(
        "9d61b19deffd5a60ba844af492ec2cc44449c5697b326919703bac031cae7f60",
    ));
    let public = from_hex("d75a980182b10ab7d54bfed3c964073a0ee172f3daa62325af021a68f707511a");
    assert_eq!(key.verifying_key().to_bytes(), public);
    let mut signature = key.sign(b"").to_bytes();
    let expected = "e5564300c360ac729086e2cc806e828a84877f1eb8e5d974d873e06522490155\
        5fb8821590a33bacc61e39701cf9b46bd25bf5f0595bbe24655141438e7a100b";
    assert_eq!(signature, from_hex(expected));
    let verify = |signature: &[u8; 64]| {
        key.verifying_key().verify_strict(b"", &ed25519_dalek::Signature::from_bytes(signature))
    };
    assert!(verify(&signature).is_ok());
    signature[3] ^= 1;
    assert!(verify(&signature).is_err());
}
