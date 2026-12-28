//! Memory for what is only there for a moment. Nothing that uses it calls anything else that does.

use crate::room::Room;

/// For the words of a sentence, a line of the history, or a page of the dictionary.
pub(crate) const SIZE: usize = 9 * 1024;
pub(crate) static WORK: Room<SIZE, 1> = Room::new();
