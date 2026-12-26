//! Platform-independent key events and VT escape sequence encoder.

use alloc::string::String;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Key {
    Char(char),
    Ctrl(char),
    Alt(char),
    Enter,
    Backspace,
    Tab,
    Esc,
    Up,
    Down,
    Left,
    Right,
    Home,
    End,
    PageUp,
    PageDown,
    Delete,
    ShiftEnter,
    /// `Shift+Esc` on the PicoCalc.
    Break,
    ShiftSpace,
    ShiftLeft,
    ShiftRight,
    F(u8),
    /// Keys held together that only programs know, as what they send.
    Sequence(&'static str),
}

impl Key {
    /// The key while Ctrl or Alt is held, for all but characters.
    ///
    /// `Alt+F1` to `Alt+F10` are the function keys for programs, as we take the others. `Ctrl+Tab`
    /// is `Shift+Tab` for them, which the PicoCalc has as `Home`.
    #[must_use]
    pub fn held_with(self, ctrl: bool, alt: bool) -> Self {
        let sequence = match self {
            Self::Tab if ctrl || alt => "\x1b[Z",
            Self::Enter if alt => "\x1b\r",
            Self::Enter if ctrl => "\n",
            Self::Backspace if alt => "\x1b\x7f",
            Self::Backspace if ctrl => "\x17",
            Self::Delete if alt => "\x1bd",
            Self::Delete if ctrl => "\x1b[3;5~",
            // What shells move by words with.
            Self::Left if alt => "\x1bb",
            Self::Right if alt => "\x1bf",
            Self::Up if alt => "\x1b[1;3A",
            Self::Down if alt => "\x1b[1;3B",
            Self::Up if ctrl => "\x1b[1;5A",
            Self::Down if ctrl => "\x1b[1;5B",
            Self::Right if ctrl => "\x1b[1;5C",
            Self::Left if ctrl => "\x1b[1;5D",
            Self::Home if ctrl => "\x1b[1;5H",
            Self::End if ctrl => "\x1b[1;5F",
            Self::F(n) if alt => match function_key(n) {
                Some(sequence) => sequence,
                None => return self,
            },
            _ => return self,
        };
        Self::Sequence(sequence)
    }

    /// The key where Shift makes no difference to the arrows, which is outside of terminals.
    #[must_use]
    pub const fn without_shift(self) -> Self {
        match self {
            Self::ShiftLeft => Self::Left,
            Self::ShiftRight => Self::Right,
            _ => self,
        }
    }

    /// Whether holding the key down presses it again and again.
    #[must_use]
    pub const fn repeats(self) -> bool {
        !matches!(
            self,
            Self::Enter
                | Self::Esc
                | Self::Break
                | Self::ShiftSpace
                | Self::ShiftEnter
                | Self::ShiftLeft
                | Self::ShiftRight
                | Self::F(_)
        )
    }

    /// Encodes a key press into UTF-8 VT escape sequence bytes suitable for
    /// `com.superlogical.terminal.write`. `app_cursor` is `Terminal::app_cursor_keys`.
    #[must_use]
    pub fn to_vt_string(self, app_cursor: bool) -> Option<String> {
        let mut s = String::new();
        match self {
            Key::Char(c) => s.push(c),
            Key::Ctrl(c) => {
                let b = c.to_ascii_lowercase() as u8;
                let ctrl = match b {
                    b'a'..=b'z' => b - b'a' + 1,
                    b'[' | b'3' => 0x1B,
                    b'\\' | b'4' => 0x1C,
                    b']' | b'5' => 0x1D,
                    b'^' | b'6' => 0x1E,
                    b'_' | b'7' | b'/' => 0x1F,
                    b' ' | b'2' => 0x00,
                    _ => return None,
                };
                s.push(ctrl as char);
            }
            Key::Alt(c) => {
                s.push('\x1b');
                s.push(c);
            }
            Key::Enter => s.push('\r'),
            Key::Backspace => s.push('\x7f'),
            Key::Tab => s.push('\t'),
            Key::Esc => s.push('\x1b'),
            Key::Up | Key::Down | Key::Right | Key::Left | Key::Home | Key::End => {
                s.push_str(if app_cursor { "\x1bO" } else { "\x1b[" });
                s.push(match self {
                    Key::Up => 'A',
                    Key::Down => 'B',
                    Key::Right => 'C',
                    Key::Left => 'D',
                    Key::Home => 'H',
                    _ => 'F',
                });
            }
            Key::PageUp => s.push_str("\x1b[5~"),
            Key::PageDown => s.push_str("\x1b[6~"),
            Key::Delete => s.push_str("\x1b[3~"),
            // What programs take for it that cannot tell it from `Enter`.
            Key::ShiftEnter => s.push_str("\x1b\r"),
            Key::Break | Key::ShiftLeft | Key::ShiftRight => return None,
            Key::Sequence(sequence) => s.push_str(sequence),
            Key::ShiftSpace => s.push(' '),
            Key::F(n) => s.push_str(function_key(n)?),
        }
        Some(s)
    }
}

const fn function_key(n: u8) -> Option<&'static str> {
    Some(match n {
        1 => "\x1bOP",
        2 => "\x1bOQ",
        3 => "\x1bOR",
        4 => "\x1bOS",
        5 => "\x1b[15~",
        6 => "\x1b[17~",
        7 => "\x1b[18~",
        8 => "\x1b[19~",
        9 => "\x1b[20~",
        10 => "\x1b[21~",
        11 => "\x1b[23~",
        12 => "\x1b[24~",
        _ => return None,
    })
}

/// Runs on the board. See `scripts/test.sh`.
#[cfg(feature = "selftest")]
pub mod tests {
    use super::*;
    use pico_term_vt::{Test, test_list};

    pub const TESTS: &[Test] = &test_list![keys_send_what_programs_expect];

    fn keys_send_what_programs_expect() {
        let sent = |key: Key| key.to_vt_string(false).unwrap_or_default();
        assert_eq!(sent(Key::Up), "\x1b[A");
        assert_eq!(Key::Up.to_vt_string(true).unwrap(), "\x1bOA");
        assert_eq!(sent(Key::Ctrl('C')), "\x03");
        for (key, ctrl, alt, expected) in [
            (Key::Up, false, false, "\x1b[A"),
            (Key::Left, true, false, "\x1b[1;5D"),
            (Key::Left, false, true, "\x1bb"),
            (Key::Tab, true, false, "\x1b[Z"),
            (Key::Enter, false, true, "\x1b\r"),
            (Key::F(5), false, true, "\x1b[15~"),
        ] {
            assert_eq!(sent(key.held_with(ctrl, alt)), expected);
        }
        // This one stays ours.
        assert_eq!(Key::F(5).held_with(true, false), Key::F(5));
        assert_eq!(Key::Break.to_vt_string(false), None);
    }
}
