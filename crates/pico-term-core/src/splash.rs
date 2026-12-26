//! The picture of the start screen: a dinosaur for Rex, `PicoCalc`'s penguin with its goggles, and a
//! ram for herdr, with the eyes of its logo.

use pico_term_vt::Rgb;

pub const WIDTH: usize = 75;
pub const HEIGHT: usize = 23;

/// A letter for each pixel, or `.` for the background. The dark outline keeps the light parts apart
/// from a light background.
pub static PIXELS: [&[u8; WIDTH]; HEIGHT] = [
    b"..........kkkkkkkk...............kkkkkkkk..................kkkkkkkk........",
    b"........kkppppppppkk...........kknnnnnnnnkk.............kkkwwwwwwwwkkk.....",
    b"......kkkpppppppppppk.........knnnnnnnnnnnnk...........kwwwwwwwwwwwwwwk....",
    b".....kvvkppppppppppppk.......knnnnnnnnnnnnnnk........kkkwwwwwwwwwwwwwwkkk..",
    b"......kvkpppwepppppppk.......knnnnnnnnnnnnnnk.......ktttkkwwwwwwwwwwkktttk.",
    b"....kkkvkpppeepppppppk.......knoooonnnnoooonk......ktttttkksssssssskktttttk",
    b"...kvvvvkpppeeppppppek.......kollllonnollllok......ktkkttkswsssssssskttkktk",
    b"....kvvvkpppppppppppppk.....kkowllloooollllokk.....ktktttksswsssswwsktttktk",
    b".....kkvkpccppppppppppk.....koolllloooollllook.....kttkkksswssssssssskkkttk",
    b"...kkkkvkppppkkkkkkkkk.......kolllloyyollllok.......ktttkssssssssssssktttk.",
    b"..kvvvvvkpppppbbbbbbk........knooooyyyyoooonk........kkkksssssccssssskkkk..",
    b"...kkvvvkppppppbbbbk.........knwwwyyyyyywwwnk.........kwwksssssssssskwwk...",
    b"k....kkvkpppppppkkk.........kknwwwwyyyywwwwnkk.......kwwwwksssssssskwwwwk..",
    b"kk..kkkvkppppkbbbk.........knnwwwwwwwwwwwwwwnnk......kwwwwwkkkkkkkkwwwwwk..",
    b"kpk.kvvkpppppppkpk........knnnwwwwwwwwwwwwwwnnnk....kwwwwwwwwwwwwwwwwwwwwk.",
    b"kppkkkkppppppbbkk.........knnnwwwwwwwwwwwwwwnnnk....kwwwwwwwwwwwwwwwwwwwwk.",
    b"kpppppppppppbbbbk.........knknwwwwwwwwwwwwwwnknk....kwwwwwwwwwwwwwwwwwwwwk.",
    b".kppppppppppbbbbk..........kknwwwwwwwwwwwwwwnkk......kwwwwwwwwwwwwwwwwwwk..",
    b"..kkppppppppbbbk............knnwwwwwwwwwwwwnnk.......kkwwwwwwwwwwwwwwwwkk..",
    b"....kppppkkpppk..............knnwwwwwwwwwwnnk.........kkkkwwwwwwwwwwkkkk...",
    b"....kpppk.kppk...............kkynnnnnnnnnnykk.........kssskkkkkkkkkksssk...",
    b"....kppppkkpppk.............kyyyyykkkkkkyyyyyk........ksssk........ksssk...",
    b"....kkkkkkkkkkk.............kkkkkkk....kkkkkkk........kkkkk........kkkkk...",
];

/// The color of a letter in [`PIXELS`].
#[must_use]
pub const fn color(letter: u8) -> Option<Rgb> {
    let (r, g, b) = match letter {
        b'b' => (255, 226, 214),
        b'c' => (255, 120, 160),
        b'e' => (58, 28, 96),
        b'k' => (38, 34, 58),
        b'l' => (120, 216, 240),
        b'n' => (58, 70, 110),
        b'o' => (250, 150, 50),
        b'p' => (248, 160, 196),
        b's' => (84, 90, 116),
        b't' => (214, 168, 110),
        b'v' => (168, 108, 246),
        b'w' => (250, 246, 236),
        b'y' => (252, 196, 64),
        _ => return None,
    };
    Some(Rgb { r, g, b })
}
