//! Coding agents, and their logos for the list of panes.

use pico_term_vt::Rgb;

use crate::font::{FontSize, Glyph};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Agent {
    Claude,
    Codex,
    Gemini,
    Copilot,
    OpenCode,
    Cursor,
    Pi,
    Antigravity,
}

impl Agent {
    pub const ALL: [Self; 8] = [
        Self::Claude,
        Self::Codex,
        Self::Gemini,
        Self::Copilot,
        Self::OpenCode,
        Self::Cursor,
        Self::Pi,
        Self::Antigravity,
    ];

    /// The agent that a program is, by its name as [`program_name`] returns it.
    #[must_use]
    pub fn of(program: &str) -> Option<Self> {
        let name = [".js", ".mjs", ".cjs", ".exe"].iter().find_map(|end| program.strip_suffix(end));
        Some(match name.unwrap_or(program) {
            "claude" => Self::Claude,
            "codex" => Self::Codex,
            "gemini" => Self::Gemini,
            "copilot" => Self::Copilot,
            "opencode" => Self::OpenCode,
            "cursor-agent" => Self::Cursor,
            "pi" => Self::Pi,
            "agy" => Self::Antigravity,
            _ => return None,
        })
    }

    /// The color of the logo, unless it is that of the text.
    #[must_use]
    pub const fn color(self) -> Option<Rgb> {
        let (r, g, b) = match self {
            Self::Claude => (217, 119, 87),
            Self::Codex => (110, 140, 250),
            Self::Gemini => (66, 133, 244),
            Self::Copilot => (163, 113, 247),
            // One of its three. The coral is too close to Claude, the yellow too light on white.
            Self::Pi => (77, 154, 191),
            // Also one of several. Gemini has the blue.
            Self::Antigravity => (52, 168, 83),
            Self::OpenCode | Self::Cursor => return None,
        };
        Some(Rgb { r, g, b })
    }

    /// The logo, two cells wide. The last line is free, so that logos below each other do not touch.
    #[must_use]
    pub fn logo(self, font: FontSize) -> Glyph {
        two_cells(font, self.logo_8(), self.logo_10())
    }

    const fn logo_8(self) -> [u8; 7] {
        match self {
            // The creature that Claude Code starts with.
            Self::Claude => [
                0b0000_0000,
                0b0111_1110,
                0b0101_1010,
                0b1111_1111,
                0b0111_1110,
                0b0111_1110,
                0b0010_0100,
            ],
            // A prompt in a cloud.
            Self::Codex => [
                0b0011_1100,
                0b0111_1110,
                0b1011_1111,
                0b1101_1111,
                0b1011_0001,
                0b0111_1110,
                0b0011_1100,
            ],
            Self::Gemini => [
                0b0001_0000,
                0b0001_0000,
                0b0011_1000,
                0b1111_1110,
                0b0011_1000,
                0b0001_0000,
                0b0001_0000,
            ],
            // Goggles over a face.
            Self::Copilot => [
                0b0011_1100,
                0b0101_1010,
                0b0111_1110,
                0b1100_0011,
                0b1010_0101,
                0b1100_0011,
                0b0111_1110,
            ],
            Self::OpenCode => [
                0b0111_1110,
                0b0111_1110,
                0b0110_0110,
                0b0110_0110,
                0b0110_0110,
                0b0111_1110,
                0b0111_1110,
            ],
            // A cube with an arrow in it.
            Self::Cursor => [
                0b0001_1000,
                0b0111_1110,
                0b1111_1111,
                0b1000_0011,
                0b1100_0111,
                0b0110_1110,
                0b0001_1000,
            ],
            // A P and an i, of square blocks.
            Self::Pi => [
                0b1111_1100,
                0b1111_1100,
                0b1100_1100,
                0b1111_0011,
                0b1111_0011,
                0b1100_0011,
                0b1100_0011,
            ],
            // An arch.
            Self::Antigravity => [
                0b0001_1000,
                0b0011_1100,
                0b0011_1100,
                0b0111_1110,
                0b0110_0110,
                0b1100_0011,
                0b1100_0011,
            ],
        }
    }

    const fn logo_10(self) -> [u16; 9] {
        match self {
            Self::Claude => [
                0b00_0000_0000,
                0b01_1111_1110,
                0b01_0111_1010,
                0b01_0111_1010,
                0b11_1111_1111,
                0b01_1111_1110,
                0b01_1111_1110,
                0b01_0100_1010,
                0b01_0100_1010,
            ],
            Self::Codex => [
                0b00_0111_1000,
                0b01_1111_1110,
                0b11_0111_1111,
                0b11_1011_1111,
                0b11_1101_1111,
                0b11_1011_1111,
                0b11_0110_0011,
                0b01_1111_1110,
                0b00_0111_1000,
            ],
            Self::Gemini => [
                0b00_0010_0000,
                0b00_0010_0000,
                0b00_0111_0000,
                0b00_1111_1000,
                0b11_1111_1110,
                0b00_1111_1000,
                0b00_0111_0000,
                0b00_0010_0000,
                0b00_0010_0000,
            ],
            Self::Copilot => [
                0b00_1111_1100,
                0b01_1011_0110,
                0b01_0011_0010,
                0b01_1111_1110,
                0b11_0000_0011,
                0b10_0100_1001,
                0b10_0100_1001,
                0b11_0000_0011,
                0b01_1111_1110,
            ],
            Self::OpenCode => [
                0b01_1111_1110,
                0b01_1111_1110,
                0b01_1000_0110,
                0b01_1000_0110,
                0b01_1000_0110,
                0b01_1000_0110,
                0b01_1000_0110,
                0b01_1111_1110,
                0b01_1111_1110,
            ],
            Self::Cursor => [
                0b00_0011_0000,
                0b00_1111_1100,
                0b11_1111_1111,
                0b10_0000_0011,
                0b11_0000_0111,
                0b11_1000_1111,
                0b11_1101_1111,
                0b00_1101_1100,
                0b00_0011_0000,
            ],
            Self::Pi => [
                0b00_0000_0000,
                0b01_1111_1000,
                0b01_1111_1000,
                0b01_1001_1000,
                0b01_1001_1000,
                0b01_1110_0110,
                0b01_1110_0110,
                0b01_1000_0110,
                0b01_1000_0110,
            ],
            Self::Antigravity => [
                0b00_0011_0000,
                0b00_0111_1000,
                0b00_0111_1000,
                0b00_1111_1100,
                0b00_1111_1100,
                0b01_1100_1110,
                0b01_1000_0110,
                0b11_0000_0011,
                0b11_0000_0011,
            ],
        }
    }
}

/// In place of a logo, where no agent is known to run: a prompt in a frame. The font has none.
#[must_use]
pub fn shell_logo(font: FontSize) -> Glyph {
    let px8 = [
        0b1111_1111,
        0b1000_0001,
        0b1010_0001,
        0b1001_0001,
        0b1010_1101,
        0b1000_0001,
        0b1111_1111,
    ];
    let px10 = [
        0b11_1111_1111,
        0b10_0000_0001,
        0b10_1000_0001,
        0b10_0100_0001,
        0b10_0010_0001,
        0b10_0100_0001,
        0b10_1001_1101,
        0b10_0000_0001,
        0b11_1111_1111,
    ];
    two_cells(font, px8, px10)
}

fn two_cells(font: FontSize, px8: [u8; 7], px10: [u16; 9]) -> Glyph {
    let mut rows = Glyph::default();
    match font {
        FontSize::Px8 => {
            for (row, bits) in rows.iter_mut().zip(px8) {
                *row = u16::from(bits) << 8;
            }
        }
        FontSize::Px10 => {
            for (row, bits) in rows.iter_mut().zip(px10) {
                *row = bits << 6;
            }
        }
    }
    rows
}

/// The name of a program from its path or first argument: login shells have a `-` in front, and what
/// Nix wraps is called like `.claude-wrapped`.
#[must_use]
pub fn program_name(path: &str) -> &str {
    let file = path.trim().rsplit(['/', '\\']).next().unwrap_or_default();
    let name = file.split_whitespace().next().unwrap_or_default();
    let name = name.strip_prefix('-').unwrap_or(name);
    let wrapped = name.strip_prefix('.').and_then(|name| name.strip_suffix("-wrapped"));
    wrapped.unwrap_or(name)
}

/// Runs on the board. See `scripts/test.sh`.
#[cfg(feature = "selftest")]
pub mod tests {
    use super::*;
    use pico_term_vt::{Test, test_list};

    pub const TESTS: &[Test] =
        &test_list![programs_have_their_names, agents_are_known_by_name, logos_leave_a_line_free];

    fn programs_have_their_names() {
        for (path, name) in [
            ("-zsh", "zsh"),
            (".claude-wrapped", "claude"),
            (".agy-wrapped", "agy"),
            ("/opt/homebrew/bin/codex", "codex"),
            ("/home/me/my app/run --fast", "run"),
            (".hidden", ".hidden"),
            ("", ""),
        ] {
            assert_eq!(program_name(path), name);
        }
    }

    fn agents_are_known_by_name() {
        assert_eq!(Agent::of("claude"), Some(Agent::Claude));
        assert_eq!(Agent::of("codex.js"), Some(Agent::Codex));
        assert_eq!(Agent::of("pi"), Some(Agent::Pi));
        assert_eq!(Agent::of("agy"), Some(Agent::Antigravity));
        for other in ["zsh", "node", "claude-monitor", "pip", ""] {
            assert_eq!(Agent::of(other), None);
        }
    }

    fn logos_leave_a_line_free() {
        for font in FontSize::ALL {
            for logo in Agent::ALL.map(|agent| agent.logo(font)).into_iter().chain([shell_logo(font)]) {
                assert!(logo.iter().any(|&row| row != 0));
                assert!(logo[font.line_h() - 1..].iter().all(|&row| row == 0));
                assert!(logo.iter().all(|row| row << (2 * font.cell_w()) == 0));
            }
        }
    }
}
