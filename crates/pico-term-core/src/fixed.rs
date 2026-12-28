//! Text of a limited length, which needs no heap.

use core::fmt::{self, Debug, Display, Write};
use core::ops::Deref;

use heapless::String;

use crate::i18n::Text;

/// Bytes of a line on the screen. It has up to 80 cells.
pub const LINE: usize = 160;
pub type Line = String<LINE>;
/// A number with a unit, an address or a version.
pub type Short = String<48>;

/// All of `text`, or `None` if it is too long. For what something is found by.
pub fn whole<const N: usize>(text: impl Display) -> Option<String<N>> {
    let mut out = String::new();
    write!(out, "{text}").ok()?;
    Some(out)
}

/// As much of `text` as fits. For what is only shown.
pub fn cut<const N: usize>(text: impl Display) -> String<N> {
    struct Cut<'a, const N: usize>(&'a mut String<N>);

    impl<const N: usize> Write for Cut<'_, N> {
        fn write_str(&mut self, text: &str) -> fmt::Result {
            text.chars().try_for_each(|c| self.0.push(c).map_err(|_| fmt::Error))
        }
    }

    let mut out = String::new();
    // It ends where there is no more room.
    let _ = write!(Cut(&mut out), "{text}");
    out
}

/// Like `format!`, but makes a [`Line`].
#[macro_export]
macro_rules! words {
    ($($part:tt)*) => {
        $crate::fixed::cut::<{ $crate::fixed::LINE }>(format_args!($($part)*))
    };
}

/// Text for the screen, which is somewhere else or was just made.
#[derive(Clone)]
pub enum Words<'a> {
    Given(&'a str),
    Made(Line),
}

impl Words<'_> {
    #[must_use]
    pub fn into_line(self) -> Line {
        match self {
            Self::Given(text) => cut(text),
            Self::Made(line) => line,
        }
    }
}

impl Deref for Words<'_> {
    type Target = str;

    fn deref(&self) -> &str {
        match self {
            Self::Given(text) => text,
            Self::Made(line) => line,
        }
    }
}

impl Default for Words<'_> {
    fn default() -> Self {
        Self::Given("")
    }
}

impl Debug for Words<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        Debug::fmt(&**self, f)
    }
}

impl Display for Words<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self)
    }
}

impl PartialEq for Words<'_> {
    fn eq(&self, other: &Self) -> bool {
        **self == **other
    }
}

impl Eq for Words<'_> {}

impl PartialEq<str> for Words<'_> {
    fn eq(&self, other: &str) -> bool {
        **self == *other
    }
}

impl PartialEq<&str> for Words<'_> {
    fn eq(&self, other: &&str) -> bool {
        **self == **other
    }
}

impl<'a> From<&'a str> for Words<'a> {
    fn from(text: &'a str) -> Self {
        Self::Given(text)
    }
}

impl<'a, const N: usize> From<&'a String<N>> for Words<'a> {
    fn from(text: &'a String<N>) -> Self {
        Self::Given(text)
    }
}

impl From<Line> for Words<'_> {
    fn from(line: Line) -> Self {
        Self::Made(line)
    }
}

impl From<Text> for Words<'_> {
    fn from(text: Text) -> Self {
        Self::Given(text.get())
    }
}

impl<const N: usize> From<Text> for String<N> {
    fn from(text: Text) -> Self {
        cut(text.get())
    }
}
