//! Platform-independent key events and VT escape sequence encoder.

use alloc::string::String;
use alloc::vec::Vec;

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
    CapsLock,
    ShiftSpace,
    F(u8),
}

impl Key {
    /// Encodes a key press into UTF-8 VT escape sequence bytes suitable for
    /// `com.superlogical.terminal.write`.
    #[must_use]
    pub fn to_vt_string(self) -> Option<String> {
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
                    b'_' | b'7' => 0x1F,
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
            Key::Up => s.push_str("\x1b[A"),
            Key::Down => s.push_str("\x1b[B"),
            Key::Right => s.push_str("\x1b[C"),
            Key::Left => s.push_str("\x1b[D"),
            Key::Home => s.push_str("\x1b[H"),
            Key::End => s.push_str("\x1b[F"),
            Key::PageUp => s.push_str("\x1b[5~"),
            Key::PageDown => s.push_str("\x1b[6~"),
            Key::Delete => s.push_str("\x1b[3~"),
            Key::CapsLock => return None,
            Key::ShiftSpace => s.push(' '),
            Key::F(n) => {
                let seq = match n {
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
                };
                s.push_str(seq);
            }
        }
        Some(s)
    }

    pub fn to_vt_bytes(self) -> Option<Vec<u8>> {
        self.to_vt_string().map(String::into_bytes)
    }
}
