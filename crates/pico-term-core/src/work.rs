//! Memory for what is only there for a moment. Nothing that uses it calls anything else that does.

use crate::room::Room;
use crate::scrollback::MAX_LINE;

/// For a line of the history, a page of the dictionary, or a part of the file with the words that were
/// chosen.
pub(crate) static WORK: Room<MAX_LINE, 1> = Room::new();
