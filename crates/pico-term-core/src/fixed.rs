//! Text of a limited length, which needs no heap.

use core::fmt::{self, Display, Write};

use heapless::String;

/// All of `text`, or `None` if it is too long. For what something is found by.
pub(crate) fn whole<const N: usize>(text: impl Display) -> Option<String<N>> {
    let mut out = String::new();
    write!(out, "{text}").ok()?;
    Some(out)
}

/// As much of `text` as fits. For what is only shown.
pub(crate) fn cut<const N: usize>(text: impl Display) -> String<N> {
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
