//! Coding agents, and their logos for the list of panes.

use pico_term_vt::Rgb;

use crate::config::ServerKind;
use crate::font::{FontSize, Glyph};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Agent {
    Claude,
    Codex,
    OpenCode,
    Gemini,
    Antigravity,
    Kimi,
    Qwen,
    Cursor,
    Grok,
    Pi,
    Omp,
    Hermes,
    Qoder,
    Droid,
    Copilot,
    Amp,
    Devin,
    Omo,
    Jcode,
    Goose,
    ZCode,
    MiniMax,
}

impl Agent {
    pub const ALL: [Self; 22] = [
        Self::Claude,
        Self::Codex,
        Self::OpenCode,
        Self::Gemini,
        Self::Antigravity,
        Self::Kimi,
        Self::Qwen,
        Self::Cursor,
        Self::Grok,
        Self::Pi,
        Self::Omp,
        Self::Hermes,
        Self::Qoder,
        Self::Droid,
        Self::Copilot,
        Self::Amp,
        Self::Devin,
        Self::Omo,
        Self::Jcode,
        Self::Goose,
        Self::ZCode,
        Self::MiniMax,
    ];

    /// The agent that a program is, by its name as [`program_name`] returns it.
    #[must_use]
    pub fn of(program: &str) -> Option<Self> {
        let name = [".js", ".mjs", ".cjs", ".exe"].iter().find_map(|end| program.strip_suffix(end));
        Some(match name.unwrap_or(program) {
            "claude" => Self::Claude,
            "codex" => Self::Codex,
            "opencode" => Self::OpenCode,
            "gemini" => Self::Gemini,
            "agy" => Self::Antigravity,
            "kimi" => Self::Kimi,
            "qwen" => Self::Qwen,
            "cursor-agent" => Self::Cursor,
            "grok" => Self::Grok,
            "pi" => Self::Pi,
            "omp" => Self::Omp,
            "hermes" => Self::Hermes,
            "qodercli" | "qoder" => Self::Qoder,
            "droid" => Self::Droid,
            "copilot" => Self::Copilot,
            "amp" => Self::Amp,
            "devin" => Self::Devin,
            "omo" => Self::Omo,
            "jcode" => Self::Jcode,
            "goose" => Self::Goose,
            "zcode" => Self::ZCode,
            "mcode" => Self::MiniMax,
            _ => return None,
        })
    }

    /// The color of the logo.
    #[must_use]
    pub const fn color(self) -> Rgb {
        let (r, g, b) = match self {
            Self::Claude => (217, 119, 87),
            Self::Codex => (43, 160, 127),
            Self::OpenCode => (168, 85, 247),
            Self::Gemini => (66, 133, 244),
            Self::Antigravity => (49, 134, 255),
            Self::Kimi => (93, 141, 237),
            Self::Qwen => (97, 92, 237),
            Self::Cursor => (245, 78, 0),
            Self::Grok => (56, 189, 248),
            Self::Pi => (106, 159, 205),
            Self::Omp => (146, 8, 99),
            Self::Hermes => (255, 215, 0),
            Self::Qoder => (42, 219, 92),
            Self::Droid => (209, 80, 16),
            Self::Copilot => (130, 80, 223),
            Self::Amp => (243, 78, 63),
            Self::Devin => (33, 193, 154),
            Self::Omo => (0, 212, 255),
            Self::Jcode => (76, 175, 80),
            Self::Goose => (142, 142, 147),
            Self::ZCode => (148, 163, 184),
            Self::MiniMax => (235, 88, 123),
        };
        Rgb { r, g, b }
    }

    /// The logo, two cells wide. The last line is free, so that logos below each other do not touch.
    #[must_use]
    pub fn logo(self, font: FontSize) -> Glyph {
        two_cells(font, self.logo_8(), self.logo_10())
    }

    #[expect(clippy::too_many_lines, reason = "a table of pictures")]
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
            // A knot of six loops.
            Self::Codex => [
                0b0011_1100,
                0b0100_1010,
                0b1011_0101,
                0b1010_0101,
                0b1010_1101,
                0b0101_0010,
                0b0011_1100,
            ],
            // A frame.
            Self::OpenCode => [
                0b0111_1110,
                0b0111_1110,
                0b0110_0110,
                0b0110_0110,
                0b0110_0110,
                0b0111_1110,
                0b0111_1110,
            ],
            // A star of four points.
            Self::Gemini => [
                0b0001_0000,
                0b0001_0000,
                0b0011_1000,
                0b1111_1110,
                0b0011_1000,
                0b0001_0000,
                0b0001_0000,
            ],
            // An arch.
            Self::Antigravity => [
                0b0001_1000,
                0b0011_1100,
                0b0011_1100,
                0b0111_1110,
                0b0110_0110,
                0b0100_0010,
                0b1100_0011,
            ],
            // A K with a dot.
            Self::Kimi => [
                0b0000_0011,
                0b1001_0011,
                0b1010_0000,
                0b1100_0000,
                0b1100_0000,
                0b1010_0000,
                0b1001_1000,
            ],
            // A star with a triangle in it.
            Self::Qwen => [
                0b0011_0000,
                0b0111_1110,
                0b1000_0010,
                0b1101_1011,
                0b0101_1001,
                0b0111_1110,
                0b0000_1100,
            ],
            // A cube with an arrow in it.
            Self::Cursor => [
                0b0001_1000,
                0b0111_1110,
                0b0100_0010,
                0b0111_0010,
                0b0111_0110,
                0b0111_1110,
                0b0001_1000,
            ],
            // A ring with a stroke through it.
            Self::Grok => [
                0b0000_0001,
                0b0011_1010,
                0b0100_0100,
                0b0100_1010,
                0b0101_0010,
                0b0001_1100,
                0b0100_0000,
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
            // A pi with a short leg.
            Self::Omp => [
                0b1111_1111,
                0b1111_1111,
                0b0110_1100,
                0b0110_1100,
                0b0110_1100,
                0b0000_1100,
                0b0000_1100,
            ],
            // A face in long hair.
            Self::Hermes => [
                0b0011_1100,
                0b0111_1110,
                0b0101_1111,
                0b0100_1111,
                0b0100_1111,
                0b1101_1111,
                0b0110_1110,
            ],
            // A band around a hole, which looks like an a.
            Self::Qoder => [
                0b0111_1000,
                0b1111_1010,
                0b1110_0111,
                0b1110_1111,
                0b1110_1111,
                0b0110_1111,
                0b0010_1101,
            ],
            // A pinwheel.
            Self::Droid => [
                0b0000_1000,
                0b0111_0100,
                0b1001_0100,
                0b0111_1100,
                0b0101_0010,
                0b0101_1100,
                0b0010_0000,
            ],
            // Goggles over a face.
            Self::Copilot => [
                0b0011_1100,
                0b0101_1010,
                0b0101_1010,
                0b1111_1111,
                0b1000_0001,
                0b1010_0101,
                0b0111_1110,
            ],
            // Arrows to the top right.
            Self::Amp => [
                0b0011_1111,
                0b0000_0001,
                0b1111_1001,
                0b0000_1001,
                0b1110_1001,
                0b0110_1000,
                0b1010_0000,
            ],
            // Six hexagons around one.
            Self::Devin => [
                0b0001_1000,
                0b1101_1011,
                0b1100_0011,
                0b0001_1000,
                0b1100_0011,
                0b1101_1011,
                0b0001_1000,
            ],
            // The face of a cat.
            Self::Omo => [
                0b1000_0001,
                0b1111_1111,
                0b1100_0011,
                0b1000_0001,
                0b1010_0101,
                0b1000_0001,
                0b0111_1110,
            ],
            // A ring with its hole near the top.
            Self::Jcode => [
                0b0011_1100,
                0b0110_0110,
                0b1100_0011,
                0b1100_0011,
                0b1110_0111,
                0b0111_1110,
                0b0011_1100,
            ],
            // A bird in flight.
            Self::Goose => [
                0b1000_0011,
                0b1100_0100,
                0b1110_1100,
                0b0111_1100,
                0b0011_1000,
                0b0111_1110,
                0b1100_1111,
            ],
            // A Z in three parts.
            Self::ZCode => [
                0b1110_1111,
                0b0001_1110,
                0b0001_1100,
                0b0011_1000,
                0b0111_0000,
                0b1111_0000,
                0b1111_0111,
            ],
            // A wave.
            Self::MiniMax => [
                0b0011_1000,
                0b0010_1110,
                0b1010_1010,
                0b1010_1011,
                0b1110_1000,
                0b0010_1000,
                0b0000_1000,
            ],
        }
    }

    #[expect(clippy::too_many_lines, reason = "a table of pictures")]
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
                0b01_1100_0110,
                0b10_0101_1001,
                0b10_1100_0101,
                0b10_1011_0101,
                0b10_1000_1101,
                0b10_0110_1001,
                0b01_1000_1110,
                0b00_0111_1000,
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
            Self::Antigravity => [
                0b00_0011_0000,
                0b00_0111_1000,
                0b00_0111_1000,
                0b00_1111_1100,
                0b00_1111_1100,
                0b00_1100_1100,
                0b01_1000_0110,
                0b01_1000_0110,
                0b11_0000_0011,
            ],
            Self::Kimi => [
                0b00_0000_0011,
                0b11_0001_0011,
                0b11_0011_0000,
                0b11_0110_0000,
                0b11_1100_0000,
                0b11_1100_0000,
                0b11_0110_0000,
                0b11_0011_0000,
                0b11_0001_1100,
            ],
            Self::Qwen => [
                0b00_0110_0000,
                0b01_1111_1110,
                0b01_0000_0010,
                0b11_0111_1011,
                0b10_0011_0001,
                0b11_0011_0011,
                0b01_0000_0010,
                0b01_1111_1110,
                0b00_0001_1000,
            ],
            Self::Cursor => [
                0b00_0011_0000,
                0b00_1111_1100,
                0b01_1111_1110,
                0b01_0000_0010,
                0b01_1100_0110,
                0b01_1110_0110,
                0b01_1110_1110,
                0b00_1111_1100,
                0b00_0011_0000,
            ],
            Self::Grok => [
                0b00_0000_0001,
                0b00_0111_1010,
                0b00_1000_0100,
                0b01_0000_1010,
                0b01_0001_0010,
                0b01_0010_0010,
                0b00_0100_0100,
                0b00_1011_1000,
                0b01_0000_0000,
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
            Self::Omp => [
                0b11_1111_1111,
                0b11_1111_1111,
                0b01_1001_1000,
                0b01_1001_1000,
                0b01_1001_1000,
                0b01_1001_1000,
                0b01_1001_1000,
                0b00_0001_1000,
                0b00_0001_1000,
            ],
            Self::Hermes => [
                0b00_0111_1000,
                0b00_1111_1100,
                0b01_1111_1110,
                0b01_1011_1110,
                0b01_0001_1110,
                0b01_0001_1110,
                0b01_1001_1111,
                0b11_1011_1111,
                0b00_1101_1110,
            ],
            Self::Qoder => [
                0b00_1111_0000,
                0b01_1111_1010,
                0b11_1110_0111,
                0b11_1100_1111,
                0b11_1101_1111,
                0b11_1101_1111,
                0b01_1101_1111,
                0b00_1101_1111,
                0b00_0101_1101,
            ],
            Self::Droid => [
                0b00_1001_1000,
                0b00_1001_0000,
                0b10_1010_1110,
                0b11_0111_0000,
                0b00_1111_1000,
                0b00_0111_0110,
                0b11_1010_1010,
                0b00_0100_1000,
                0b00_1100_1000,
            ],
            Self::Copilot => [
                0b00_1111_1100,
                0b01_0011_0010,
                0b01_0011_0010,
                0b01_1111_1110,
                0b11_0000_0011,
                0b11_0100_1011,
                0b11_0100_1011,
                0b01_0000_0010,
                0b00_1111_1100,
            ],
            Self::Amp => [
                0b00_0111_1111,
                0b00_0000_0001,
                0b01_1111_1001,
                0b00_0000_1001,
                0b11_1100_1001,
                0b00_1100_1001,
                0b01_0100_1000,
                0b10_0100_0000,
                0b00_0100_0000,
            ],
            Self::Devin => [
                0b00_0011_0000,
                0b11_0011_0011,
                0b11_1000_0111,
                0b11_0011_0011,
                0b00_0111_1000,
                0b11_0011_0011,
                0b11_1000_0111,
                0b11_0011_0011,
                0b00_0011_0000,
            ],
            Self::Omo => [
                0b11_0000_0011,
                0b11_1111_1111,
                0b11_1000_0111,
                0b11_0000_0011,
                0b10_0100_1001,
                0b10_0100_1001,
                0b10_0011_0001,
                0b11_0000_0011,
                0b01_1111_1110,
            ],
            Self::Jcode => [
                0b00_0111_1000,
                0b01_1100_1110,
                0b01_1000_0110,
                0b11_0000_0011,
                0b11_0000_0011,
                0b11_1000_0111,
                0b01_1111_1110,
                0b01_1111_1110,
                0b00_0111_1000,
            ],
            Self::Goose => [
                0b10_0000_0011,
                0b11_0000_0110,
                0b11_1000_1100,
                0b11_1101_1000,
                0b01_1111_1000,
                0b00_1111_0000,
                0b01_1111_1100,
                0b11_1011_1111,
                0b10_0000_1111,
            ],
            Self::ZCode => [
                0b01_1101_1111,
                0b11_1011_1110,
                0b00_0011_1100,
                0b00_0111_1000,
                0b00_0111_0000,
                0b00_1111_0000,
                0b01_1110_0000,
                0b11_1110_1110,
                0b11_1101_1100,
            ],
            Self::MiniMax => [
                0b00_0000_1110,
                0b00_1110_1010,
                0b00_1010_1010,
                0b10_1010_1010,
                0b10_1010_1011,
                0b11_1010_1000,
                0b00_0010_1000,
                0b00_0010_1000,
                0b00_0011_1000,
            ],
        }
    }
}

/// In place of a logo, where no agent is known to run: a prompt in a frame. The font has none.
#[must_use]
pub fn shell_logo(font: FontSize) -> Glyph {
    let px8 =
        [0b1111_1111, 0b1000_0001, 0b1010_0001, 0b1001_0001, 0b1010_1101, 0b1000_0001, 0b1111_1111];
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

/// The logo of what a server runs, two cells wide like those of agents.
#[must_use]
pub fn server_logo(kind: ServerKind, font: FontSize) -> Glyph {
    match kind {
        // Its dinosaur.
        ServerKind::Rex => two_cells(
            font,
            [
                0b0010_1110,
                0b1111_1111,
                0b0111_1111,
                0b1110_1111,
                0b0111_1111,
                0b1111_0000,
                0b0111_1100,
            ],
            [
                0b00_0101_1100,
                0b01_0111_1110,
                0b01_1111_1111,
                0b11_1111_1111,
                0b01_1101_1111,
                0b11_1101_1111,
                0b01_1111_1110,
                0b11_1100_0000,
                0b00_1111_1000,
            ],
        ),
        // The ram of Herdr, with a curled horn.
        ServerKind::HerdrCore => two_cells(
            font,
            [
                0b0011_1110,
                0b0110_0011,
                0b1011_1011,
                0b1111_1011,
                0b1111_0111,
                0b0001_1111,
                0b0001_1111,
            ],
            [
                0b00_0111_1110,
                0b01_1100_0111,
                0b11_0111_1011,
                0b11_1101_1011,
                0b11_1110_0111,
                0b01_1111_1111,
                0b00_0111_1111,
                0b00_0111_1111,
                0b00_0011_1111,
            ],
        ),
    }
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
        assert_eq!(Agent::of("qodercli"), Some(Agent::Qoder));
        assert_eq!(Agent::of("mcode"), Some(Agent::MiniMax));
        for other in ["zsh", "node", "claude-monitor", "pip", ""] {
            assert_eq!(Agent::of(other), None);
        }
    }

    fn logos_leave_a_line_free() {
        for font in FontSize::ALL {
            let servers =
                [ServerKind::Rex, ServerKind::HerdrCore].map(|kind| server_logo(kind, font));
            let others = servers.into_iter().chain([shell_logo(font)]);
            for logo in Agent::ALL.map(|agent| agent.logo(font)).into_iter().chain(others) {
                assert!(logo.iter().any(|&row| row != 0));
                assert!(logo[font.line_h() - 1..].iter().all(|&row| row == 0));
                assert!(logo.iter().all(|row| row << (2 * font.cell_w()) == 0));
            }
        }
    }
}
