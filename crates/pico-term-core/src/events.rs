//! What servers report by themselves, whichever kind they are.

use alloc::string::{String, ToString};

use crate::config::ServerId;
use crate::text;
use crate::tree::PaneEntry;

/// What a program says that it is doing, with OSC 7501.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProgramStatus {
    /// It said nothing, or took it back.
    Silent,
    Idle,
    Working,
    /// It waits for the user.
    Blocked,
    Done,
    Error,
}

impl ProgramStatus {
    #[must_use]
    pub fn of(state: &str) -> Self {
        match state {
            "" => Self::Silent,
            "working" => Self::Working,
            "blocked" => Self::Blocked,
            "done" => Self::Done,
            "error" => Self::Error,
            // Also those that are not known yet, as Rex asks for.
            _ => Self::Idle,
        }
    }
}

/// A pane whose program says that it is doing something else now.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StatusChange {
    pub server_id: ServerId,
    pub block_id: String,
    pub status: ProgramStatus,
}

/// A terminal that got another size, from us or from another client.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SizeChange {
    pub server_id: ServerId,
    pub block_id: String,
    pub cols: u16,
    pub rows: u16,
}

/// Notification emitted by a Rex terminal block (`desktop_notification` via OSC 9/777/99,
/// or `program_status_changed` via OSC 7501 reaching `done` / `blocked` / `error`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RexNotification {
    pub server_id: ServerId,
    pub session_id: String,
    pub block_id: String,
    pub summary: String,
}

impl RexNotification {
    #[must_use]
    pub fn is_about(&self, pane: &PaneEntry) -> bool {
        pane.is(self.server_id, &self.block_id)
    }
}

pub(crate) fn truncate_summary(s: &str, max_chars: usize) -> String {
    let mut out = String::new();
    for (i, ch) in s.chars().enumerate() {
        if i >= max_chars {
            out.push('…');
            break;
        }
        if ch == '\r' || ch == '\n' || ch == '\t' {
            out.push(' ');
        } else if !ch.is_control() {
            out.push(ch);
        }
    }
    out.trim().to_string()
}

/// What to tell the user about a program that reported its status with OSC 7501. Nothing unless
/// it is done or needs them.
#[must_use]
pub fn status_summary(state: &str, kind: &str, title: &str, msg: &str) -> Option<String> {
    if !matches!(state, "done" | "blocked" | "error") {
        return None;
    }
    let (kind, title, msg) = (kind.trim(), title.trim(), msg.trim());
    Some(if !msg.is_empty() {
        truncate_summary(msg, 40)
    } else if !title.is_empty() {
        truncate_summary(title, 40)
    } else {
        String::from(match (state, kind) {
            ("blocked", "permission") => text::NOTICE_PERMISSION,
            ("blocked", "question") => text::NOTICE_QUESTION,
            ("blocked", "auth") => text::NOTICE_AUTH,
            ("blocked", _) => text::NOTICE_WAITING,
            ("error", _) => text::NOTICE_ERROR,
            _ => text::NOTICE_DONE,
        })
    })
}
