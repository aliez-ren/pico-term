//! Names of any length, one after another in a piece of memory of a fixed size. There are never any
//! gaps, as those behind one that is removed move up.

pub(crate) struct Names<const N: usize> {
    bytes: [u8; N],
    len: usize,
}

/// Where one of them is, until another one is removed: see [`Names::remove`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct Name {
    start: u16,
    len: u16,
}

impl Name {
    /// Tells which of several comes first in the memory.
    pub(crate) const fn start(self) -> u16 {
        self.start
    }
}

impl<const N: usize> Names<N> {
    pub(crate) const fn new() -> Self {
        const { assert!(N <= u16::MAX as usize) };
        Self { bytes: [0; N], len: 0 }
    }

    pub(crate) fn get(&self, name: Name) -> &str {
        let start = usize::from(name.start);
        let bytes = self.bytes.get(start..start + usize::from(name.len)).unwrap_or_default();
        core::str::from_utf8(bytes).unwrap_or_default()
    }

    /// `None` if there is no room for it.
    pub(crate) fn add(&mut self, text: &str) -> Option<Name> {
        if text.is_empty() {
            return Some(Name::default());
        }
        self.bytes.get_mut(self.len..)?.get_mut(..text.len())?.copy_from_slice(text.as_bytes());
        let name =
            Name { start: u16::try_from(self.len).ok()?, len: u16::try_from(text.len()).ok()? };
        self.len += text.len();
        Some(name)
    }

    /// The same, but only the start of it if there is no room for more.
    pub(crate) fn add_cut(&mut self, text: &str) -> Name {
        let len = text.floor_char_boundary(N - self.len);
        self.add(&text[..len]).unwrap_or_default()
    }

    /// Removes a name. `others` are all those that stay.
    pub(crate) fn remove<'n>(&mut self, gone: Name, others: impl Iterator<Item = &'n mut Name>) {
        let start = usize::from(gone.start);
        self.bytes.copy_within(start + usize::from(gone.len)..self.len, start);
        self.len -= usize::from(gone.len);
        for other in others.filter(|other| other.start > gone.start) {
            other.start -= gone.len;
        }
    }

    /// How many bytes there are.
    #[cfg(feature = "selftest")]
    pub(crate) const fn used(&self) -> usize {
        self.len
    }
}
