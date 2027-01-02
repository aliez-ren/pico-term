//! Color themes in the format of Ghostty. Some are built in, and others can be on the SD card. The
//! terminal has their colors as they are, and the rest of the app has colors that are made of them, see
//! [`renderer`](crate::renderer).

use core::fmt;

use heapless::{String, Vec};
use pico_term_vt::Rgb;
use pico_term_vt::num::to_u8;

use crate::fixed::{cut, whole};

/// Longer than that of any theme of Ghostty.
pub type ThemeName = String<40>;

/// The colors of a theme, as Ghostty has them.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Colors {
    pub background: Rgb,
    pub foreground: Rgb,
    pub cursor: Rgb,
    pub selection_background: Rgb,
    pub selection_foreground: Rgb,
    pub palette: [Rgb; 16],
}

/// Writes a color as in the file of a theme.
#[derive(Clone, Copy)]
pub struct Hex(pub Rgb);

impl fmt::Display for Hex {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Rgb { r, g, b } = self.0;
        write!(f, "#{r:02x}{g:02x}{b:02x}")
    }
}

const fn hex(rgb: u32) -> Rgb {
    let [_, r, g, b] = rgb.to_be_bytes();
    Rgb { r, g, b }
}

/// The part of `text` before the first `=`, and the one after it, without blanks around them.
const fn halves(text: &[u8]) -> Option<(&[u8], &[u8])> {
    let mut at = 0;
    while at < text.len() {
        if text[at] == b'=' {
            let (before, after) = text.split_at(at);
            let (_, after) = after.split_at(1);
            return Some((before.trim_ascii(), after.trim_ascii()));
        }
        at += 1;
    }
    None
}

/// A color such as `#1e1e2e`, `1e1e2e` or `#fff`. Names of colors are not known.
const fn color(text: &[u8]) -> Option<Rgb> {
    let digits = if let [b'#', digits @ ..] = text { digits } else { text };
    let (len, mut rgb, mut at) = (digits.len(), 0, 0);
    if len != 3 && len != 6 {
        return None;
    }
    while at < len {
        let Some(digit) = (digits[at] as char).to_digit(16) else {
            return None;
        };
        rgb = if len == 3 { rgb << 8 | digit << 4 | digit } else { rgb << 4 | digit };
        at += 1;
    }
    Some(hex(rgb))
}

/// What the lines of a file said so far.
#[derive(Clone, Copy)]
struct Parser {
    colors: Colors,
    /// Whether there was any color.
    is_theme: bool,
    cursor: Option<Rgb>,
    selection_background: Option<Rgb>,
    selection_foreground: Option<Rgb>,
}

impl Parser {
    /// With the colors that Ghostty has without a theme.
    const fn new() -> Self {
        let colors = Colors {
            background: hex(0x0028_2C34),
            foreground: hex(0x00FF_FFFF),
            cursor: Rgb::BLACK,
            selection_background: Rgb::BLACK,
            selection_foreground: Rgb::BLACK,
            palette: [
                hex(0x001D_1F21),
                hex(0x00CC_6666),
                hex(0x00B5_BD68),
                hex(0x00F0_C674),
                hex(0x0081_A2BE),
                hex(0x00B2_94BB),
                hex(0x008A_BEB7),
                hex(0x00C5_C8C6),
                hex(0x0066_6666),
                hex(0x00D5_4E53),
                hex(0x00B9_CA4A),
                hex(0x00E7_C547),
                hex(0x007A_A6DA),
                hex(0x00C3_97D8),
                hex(0x0070_C0B1),
                hex(0x00EA_EAEA),
            ],
        };
        Self {
            colors,
            is_theme: false,
            cursor: None,
            selection_background: None,
            selection_foreground: None,
        }
    }

    /// What it does not know is left out, as Ghostty has many other settings.
    const fn line(&mut self, line: &[u8]) {
        // Some editors on Windows put that in front.
        let line = if let [0xEF, 0xBB, 0xBF, line @ ..] = line { line } else { line };
        let Some((key, value)) = halves(line) else {
            return;
        };
        let value = if let [b'"', value @ .., b'"'] = value { value } else { value };
        if let b"palette" = key {
            self.palette(value);
            return;
        }
        let Some(color) = color(value) else {
            return;
        };
        match key {
            b"background" => self.colors.background = color,
            b"foreground" => self.colors.foreground = color,
            b"cursor-color" => self.cursor = Some(color),
            b"selection-background" => self.selection_background = Some(color),
            b"selection-foreground" => self.selection_foreground = Some(color),
            _ => return,
        }
        self.is_theme = true;
    }

    /// Takes a number and its color, such as `4=#89b4fa`.
    const fn palette(&mut self, entry: &[u8]) {
        let Some((number, value)) = halves(entry) else {
            return;
        };
        let at = match number {
            [ones @ b'0'..=b'9'] => *ones - b'0',
            [b'1', ones @ b'0'..=b'5'] => 10 + *ones - b'0',
            _ => return,
        };
        if let Some(color) = color(value) {
            self.colors.palette[at as usize] = color;
            self.is_theme = true;
        }
    }

    /// `None` if there was no color. What is missing is as Ghostty has it then.
    const fn finish(self) -> Option<Colors> {
        // `unwrap_or` is not for constants.
        const fn or(color: Option<Rgb>, otherwise: Rgb) -> Rgb {
            if let Some(color) = color { color } else { otherwise }
        }
        let Self { mut colors, .. } = self;
        colors.cursor = or(self.cursor, colors.foreground);
        colors.selection_background = or(self.selection_background, colors.foreground);
        colors.selection_foreground = or(self.selection_foreground, colors.background);
        if self.is_theme { Some(colors) } else { None }
    }
}

/// A longer line says nothing about colors.
const MAX_LINE: usize = 128;

impl Colors {
    const fn parse(mut file: &[u8]) -> Option<Self> {
        let mut parser = Parser::new();
        let mut at = 0;
        while at < file.len() {
            if file[at] == b'\n' {
                let (line, rest) = file.split_at(at);
                parser.line(line);
                (_, file) = rest.split_at(1);
                at = 0;
            } else {
                at += 1;
            }
        }
        parser.line(file);
        parser.finish()
    }

    /// Reads the file of a theme. `read` gives its next bytes and returns how many, which is 0 at the end.
    /// `None` if there is no color in it.
    pub fn read(mut read: impl FnMut(&mut [u8]) -> usize) -> Option<Self> {
        let mut parser = Parser::new();
        let mut line: Vec<u8, MAX_LINE> = Vec::new();
        let mut is_too_long = false;
        let mut part = [0; 128];
        loop {
            let len = read(&mut part);
            for &byte in &part[..len] {
                if byte != b'\n' {
                    is_too_long |= line.push(byte).is_err();
                    continue;
                }
                if !core::mem::take(&mut is_too_long) {
                    parser.line(&line);
                }
                line.clear();
            }
            if len == 0 {
                break;
            }
        }
        if !is_too_long {
            parser.line(&line);
        }
        parser.finish()
    }

    /// Whether programs should take it for a dark one.
    #[must_use]
    pub const fn is_dark(&self) -> bool {
        lightness(self.background) < lightness(self.foreground)
    }
}

/// The name and the colors of each.
macro_rules! built_in {
    ($($name:literal,)*) => {
        &[$(($name, {
            const COLORS: Colors =
                Colors::parse(include_bytes!(concat!("../assets/themes/", $name))).unwrap();
            COLORS
        }),)*]
    };
}

/// Ours, and popular ones of <https://github.com/mbadolato/iTerm2-Color-Schemes>, which Ghostty has under
/// the same names.
pub static BUILT_IN: &[(&str, Colors)] = built_in![
    "Pico Dark",
    "Pico Light",
    "Atom One Dark",
    "Atom One Light",
    "Ayu",
    "Ayu Light",
    "Ayu Mirage",
    "Catppuccin Frappe",
    "Catppuccin Latte",
    "Catppuccin Macchiato",
    "Catppuccin Mocha",
    "Dracula",
    "Everforest Dark Hard",
    "Everforest Light Med",
    "Flexoki Dark",
    "Flexoki Light",
    "GitHub Dark Default",
    "GitHub Light Default",
    "Gruvbox Dark",
    "Gruvbox Light",
    "iTerm2 Solarized Dark",
    "iTerm2 Solarized Light",
    "Kanagawa Lotus",
    "Kanagawa Wave",
    "Monokai Pro",
    "Night Owl",
    "Nightfox",
    "Nord",
    "Rose Pine",
    "Rose Pine Dawn",
    "Rose Pine Moon",
    "TokyoNight",
    "TokyoNight Day",
    "TokyoNight Storm",
];

#[must_use]
pub fn built_in(name: &str) -> Option<Colors> {
    BUILT_IN.iter().find(|(other, _)| *other == name).map(|(_, colors)| *colors)
}

/// The theme that the user chose.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Theme {
    pub name: ThemeName,
    pub colors: Colors,
}

impl Default for Theme {
    fn default() -> Self {
        let (name, colors) = BUILT_IN[0];
        Self { name: cut(name), colors }
    }
}

impl Theme {
    /// The one that the configuration names. If that is not built in, it has other colors until
    /// [`Self::find`].
    #[must_use]
    pub fn named(name: ThemeName) -> Self {
        // From when there were only these two.
        let name = match &*name {
            "dark" => cut("Pico Dark"),
            "light" => cut("Pico Light"),
            _ => name,
        };
        let colors = built_in(&name).unwrap_or(BUILT_IN[0].1);
        Self { name, colors }
    }

    /// Takes the colors from the card, where `on_card` looks for a name. The theme is the default one if it
    /// is neither there nor built in.
    pub fn find(&mut self, on_card: impl FnOnce(&str) -> Option<Colors>) {
        match on_card(&self.name).or_else(|| built_in(&self.name)) {
            Some(colors) => self.colors = colors,
            None => *self = Self::default(),
        }
    }
}

/// The names of themes on the card that are not built in, in the order of the alphabet. If there are more,
/// these are the first ones.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct CardThemes(Vec<ThemeName, 24>);

impl CardThemes {
    /// Adds the name of a file, unless that cannot be a theme.
    pub fn add(&mut self, file: &str) {
        // macOS makes such files next to others.
        if file.starts_with('.') || built_in(file).is_some() {
            return;
        }
        let Some(name) = whole::<40>(file) else {
            return;
        };
        let at = self.0.partition_point(|other| *other < name);
        if self.0.is_full() && at < self.0.len() {
            self.0.pop();
        }
        let _ = self.0.insert(at, name);
    }

    #[must_use]
    pub fn names(&self) -> &[ThemeName] {
        &self.0
    }
}

/// How light a color is for the eye, up to [`WHITE`]. This is the relative luminance of WCAG, but with
/// squares instead of powers of 2.4.
const fn lightness(color: Rgb) -> u32 {
    const fn square(part: u8) -> u32 {
        part as u32 * part as u32
    }
    (213 * square(color.r) + 715 * square(color.g) + 72 * square(color.b)) / 1000
}

const WHITE: u32 = 255 * 255;
/// Light that is there even with black.
const GLARE: u32 = WHITE / 20;

/// The contrast of two colors in tenths, from 10 to 210.
#[must_use]
pub const fn contrast(a: Rgb, b: Rgb) -> u32 {
    let (a, b) = (lightness(a) + GLARE, lightness(b) + GLARE);
    if a > b { a * 10 / b } else { b * 10 / a }
}

/// Goes `percent` of the way from one color to another.
#[must_use]
pub const fn mix(from: Rgb, to: Rgb, percent: u8) -> Rgb {
    const fn part(from: u8, to: u8, percent: u8) -> u8 {
        let percent = percent as usize;
        to_u8((from as usize * (100 - percent) + to as usize * percent) / 100)
    }
    Rgb {
        r: part(from.r, to.r, percent),
        g: part(from.g, to.g, percent),
        b: part(from.b, to.b, percent),
    }
}

/// The color, or one between it and black or white that has at least this [`contrast`] to what it is `on`.
/// Up to 45 there always is one.
#[must_use]
pub const fn readable(color: Rgb, on: Rgb, least: u32) -> Rgb {
    const LIGHTEST: Rgb = Rgb { r: 255, g: 255, b: 255 };
    let end = if contrast(LIGHTEST, on) > contrast(Rgb::BLACK, on) { LIGHTEST } else { Rgb::BLACK };
    let mut percent = 0;
    while percent < 100 {
        let color = mix(color, end, percent);
        if contrast(color, on) >= least {
            return color;
        }
        percent += 5;
    }
    end
}

/// Runs on the board. See `scripts/test.sh`.
#[cfg(feature = "selftest")]
pub mod tests {
    use alloc::format;

    use super::*;
    use pico_term_vt::{Test, test_list};

    pub const TESTS: &[Test] = &test_list![
        files_are_read_as_ghostty_does,
        what_is_missing_is_as_in_ghostty,
        files_can_be_long_and_have_other_things,
        themes_are_found_on_the_card_first,
        the_card_has_the_first_names,
        readable_colors_have_the_contrast,
    ];

    /// Reads so many bytes at a time.
    fn read(mut file: &[u8], size: usize) -> Option<Colors> {
        Colors::read(|out| {
            let (now, later) = file.split_at(file.len().min(out.len()).min(size));
            out[..now.len()].copy_from_slice(now);
            file = later;
            now.len()
        })
    }

    fn files_are_read_as_ghostty_does() {
        let file = b"\xEF\xBB\xBF# A comment = #ffffff\r
palette = 0=#45475a\r
  palette=15 = a6adc8\r
palette = 16=#010101\r
background = \"#1e1e2e\"\r
foreground = cdd6f4\r
cursor-color = #F0a\r
selection-background = #585b70\r
selection-foreground = #cdd6f4";
        let colors = Colors::parse(file).unwrap();
        let Colors { palette, .. } = colors;
        assert_eq!((palette[0], palette[15]), (hex(0x0045_475A), hex(0x00A6_ADC8)));
        assert_eq!(palette[1], Parser::new().colors.palette[1]);
        assert_eq!(colors.background, hex(0x001E_1E2E));
        assert_eq!(colors.foreground, hex(0x00CD_D6F4));
        assert_eq!(colors.cursor, hex(0x00FF_00AA));
        assert_eq!(colors.selection_background, hex(0x0058_5B70));
        assert_eq!(format!("{}", Hex(colors.background)), "#1e1e2e");
        for size in [1, 7, 128, 1000] {
            assert_eq!(read(file, size), Some(colors));
        }
    }

    fn what_is_missing_is_as_in_ghostty() {
        let (black, white) = (hex(0), hex(0x00FF_FFFF));
        let colors = Colors::parse(b"background = #000").unwrap();
        assert_eq!((colors.background, colors.foreground, colors.cursor), (black, white, white));
        assert_eq!((colors.selection_background, colors.selection_foreground), (white, black));
        for none in
            ["", "\n\n", "background", "background = red", "font-size = 12", "palette = 300=#fff"]
        {
            assert_eq!(Colors::parse(none.as_bytes()), None, "{none}");
        }
    }

    fn files_can_be_long_and_have_other_things() {
        let long = "x".repeat(3 * MAX_LINE);
        let blank = " ".repeat(MAX_LINE);
        let mut file = format!("# A comment {long}\nfont-family = {long}\n").repeat(20);
        // The end of a line that is too long is no line.
        file = [&file, &*long, "\nbackground = #123456\n", &blank, "background = #ffffff"].concat();
        assert_eq!(read(file.as_bytes(), 512).unwrap().background, hex(0x0012_3456));
    }

    fn themes_are_found_on_the_card_first() {
        let other = Colors::parse(b"background = #123456");
        let mut theme = Theme::named(cut("Nord"));
        assert_eq!(Some(theme.colors), built_in("Nord"));
        theme.find(|_| other);
        assert_eq!((&*theme.name, Some(theme.colors)), ("Nord", other));
        theme.find(|_| None);
        assert_eq!(Some(theme.colors), built_in("Nord"));

        let mut theme = Theme::named(cut("Mine"));
        theme.find(|name| other.filter(|_| name == "Mine"));
        assert_eq!((&*theme.name, Some(theme.colors)), ("Mine", other));
        // The card is another one now.
        theme.find(|_| None);
        assert_eq!(theme, Theme::default());
    }

    fn the_card_has_the_first_names() {
        let mut themes = CardThemes::default();
        for name in [".DS_Store", "._Mine", "Nord", &"x".repeat(41)] {
            themes.add(name);
        }
        assert_eq!(themes.names(), [""; 0]);
        for n in (0..40).rev() {
            themes.add(&format!("{n:02}"));
        }
        themes.add("99");
        assert_eq!(themes.names().len(), 24);
        for (n, name) in themes.names().iter().enumerate() {
            assert_eq!(name.as_str(), format!("{n:02}"));
        }
    }

    fn readable_colors_have_the_contrast() {
        let (black, white) = (hex(0), hex(0x00FF_FFFF));
        assert_eq!((contrast(black, white), contrast(white, white)), (210, 10));
        for on in (0..=255).step_by(15).map(|part| Rgb { r: part, g: part, b: part }) {
            for color in [black, white, on, hex(0x0012_6BC9)] {
                let found = readable(color, on, 45);
                assert!(contrast(found, on) >= 45);
                assert!(found == color || contrast(color, on) < 45);
            }
        }
        for (name, colors) in BUILT_IN {
            assert!(contrast(colors.foreground, colors.background) >= 30, "{name}");
            assert_eq!(
                colors.is_dark(),
                !name.ends_with("Light")
                    && ![
                        "Catppuccin Latte",
                        "Everforest Light Med",
                        "GitHub Light Default",
                        "Kanagawa Lotus",
                        "Rose Pine Dawn",
                        "TokyoNight Day"
                    ]
                    .contains(name),
                "{name}"
            );
        }
    }
}
