//! Memory for what is only there for a moment. Nothing that uses it calls anything else that does.

use crate::room::Room;
use crate::scrollback::MAX_LINE;

/// For a line of the history, or a page of the dictionary.
pub(crate) static WORK: Room<MAX_LINE, 1> = Room::new();
