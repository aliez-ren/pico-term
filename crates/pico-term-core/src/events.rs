//! What servers report by themselves, whichever kind they are.

use core::fmt::{self, Display, Write};

use crate::config::ServerId;
use crate::fixed::cut;
use crate::json::{Json, str_at};
use crate::panes::{Id, MAX_PANES};
use crate::text;
use crate::tree::{PaneEntry, RowId};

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
    pub fn of(state: impl Display) -> Self {
        // Longer than those that are known.
        match cut::<16>(state).as_str() {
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
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StatusChange {
    pub pane: RowId,
    pub status: ProgramStatus,
}

/// A terminal that got another size, from us or from another client.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SizeChange {
    pub pane: RowId,
    pub cols: u16,
    pub rows: u16,
}

/// Notification emitted by a Rex terminal block (`desktop_notification` via OSC 9/777/99,
/// or `program_status_changed` via OSC 7501 reaching `done` / `blocked` / `error`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RexNotification {
    pub server_id: ServerId,
    pub session_id: Id,
    pub block_id: Id,
    pub summary: Summary,
}

impl RexNotification {
    #[must_use]
    pub fn is_about(&self, pane: &PaneEntry) -> bool {
        pane.is(self.server_id, &self.block_id)
    }
}

/// Characters of a summary, before what says that there is more.
const SUMMARY: usize = 40;
pub type Summary = heapless::String<{ (SUMMARY + 1) * 4 }>;

/// The start of `text` on one line.
pub(crate) fn summarize(text: impl Display) -> Summary {
    struct Line {
        text: Summary,
        chars: usize,
    }

    impl Write for Line {
        fn write_str(&mut self, text: &str) -> fmt::Result {
            for c in text.chars() {
                let c = if matches!(c, '\r' | '\n' | '\t') { ' ' } else { c };
                if c.is_control() || (self.chars == 0 && c.is_whitespace()) {
                    continue;
                }
                let is_full = self.chars == SUMMARY;
                self.text.push(if is_full { '…' } else { c }).map_err(|_| fmt::Error)?;
                if is_full {
                    // The rest may be long.
                    return Err(fmt::Error);
                }
                self.chars += 1;
            }
            Ok(())
        }
    }

    let mut line = Line { text: Summary::new(), chars: 0 };
    let _ = write!(line, "{text}");
    line.text.truncate(line.text.trim_end().len());
    line.text
}

/// What to tell the user about a program that reported its status with OSC 7501, which `record` is.
/// Nothing unless it is done or needs them.
#[must_use]
pub fn status_summary(record: Json<'_>) -> Option<Summary> {
    let status = ProgramStatus::of(str_at(record, "state")?);
    if !matches!(status, ProgramStatus::Done | ProgramStatus::Blocked | ProgramStatus::Error) {
        return None;
    }
    let given = |key| str_at(record, key).map(summarize).filter(|text| !text.is_empty());
    let kind = str_at(record, "kind").map_or_default(cut::<16>);
    Some(given("msg").or_else(|| given("title")).unwrap_or_else(|| {
        let text = match (status, kind.trim()) {
            (ProgramStatus::Blocked, "permission") => text::NOTICE_PERMISSION,
            (ProgramStatus::Blocked, "question") => text::NOTICE_QUESTION,
            (ProgramStatus::Blocked, "auth") => text::NOTICE_AUTH,
            (ProgramStatus::Blocked, _) => text::NOTICE_WAITING,
            (ProgramStatus::Error, _) => text::NOTICE_ERROR,
            _ => text::NOTICE_DONE,
        };
        cut(text.get())
    }))
}

/// How many notifications wait for the app. It only shows the last one.
const MAX_NOTIFICATIONS: usize = 8;

/// What all servers reported since the app last asked. If there is more than fits, the oldest is lost.
pub struct News {
    notifications: heapless::Deque<RexNotification, MAX_NOTIFICATIONS>,
    /// The last one of each pane.
    statuses: heapless::Vec<StatusChange, MAX_PANES>,
    /// The last one of each terminal.
    sizes: heapless::Vec<SizeChange, MAX_PANES>,
}

impl News {
    #[must_use]
    pub const fn new() -> Self {
        Self {
            notifications: heapless::Deque::new(),
            statuses: heapless::Vec::new(),
            sizes: heapless::Vec::new(),
        }
    }

    pub fn add_notification(&mut self, new: RexNotification) {
        if self.notifications.is_full() {
            self.notifications.pop_front();
        }
        let _ = self.notifications.push_back(new);
    }

    pub fn add_status(&mut self, new: StatusChange) {
        self.statuses.retain(|old| old.pane != new.pane);
        add(&mut self.statuses, new);
    }

    pub fn add_size(&mut self, new: SizeChange) {
        self.sizes.retain(|old| old.pane != new.pane);
        add(&mut self.sizes, new);
    }

    pub fn next_notification(&mut self) -> Option<RexNotification> {
        self.notifications.pop_front()
    }

    pub fn next_status(&mut self) -> Option<StatusChange> {
        first(&mut self.statuses)
    }

    pub fn next_size(&mut self) -> Option<SizeChange> {
        first(&mut self.sizes)
    }
}

impl Default for News {
    fn default() -> Self {
        Self::new()
    }
}

fn first<T, const N: usize>(list: &mut heapless::Vec<T, N>) -> Option<T> {
    (!list.is_empty()).then(|| list.remove(0))
}

fn add<T, const N: usize>(list: &mut heapless::Vec<T, N>, new: T) {
    if list.is_full() {
        first(list);
    }
    let _ = list.push(new);
}

/// Runs on the board. See `selftest.rs`.
#[cfg(feature = "selftest")]
pub mod tests {
    use alloc::format;

    use super::*;
    use crate::config::ServerKind;
    use pico_term_vt::{Test, test_list};

    pub const TESTS: &[Test] =
        &test_list![the_newest_events_are_kept, summaries_are_one_short_line,];

    const SRV: ServerId = ServerId::new(ServerKind::Rex, "10.0.0.5||");

    fn the_newest_events_are_kept() {
        let pane = |i: usize| RowId::new(SRV, &format!("block:{i}"));
        let mut news = News::new();
        assert!(news.next_status().is_none() && news.next_size().is_none());
        for i in 0..=MAX_PANES {
            let status = ProgramStatus::Idle;
            news.add_status(StatusChange { pane: pane(i), status });
            news.add_size(SizeChange { pane: pane(i), cols: 80, rows: 39 });
        }
        // The last one of a pane replaces the one before, so nothing else is lost for it.
        let last = StatusChange { pane: pane(1), status: ProgramStatus::Done };
        news.add_status(last);
        for i in 2..=MAX_PANES {
            assert_eq!(news.next_status().map(|change| change.pane), Some(pane(i)));
        }
        assert_eq!((news.next_status(), news.next_status()), (Some(last), None));
        assert_eq!(news.next_size().map(|change| change.pane), Some(pane(1)));

        for i in 0..MAX_NOTIFICATIONS + 2 {
            news.add_notification(RexNotification {
                server_id: SRV,
                session_id: cut("s"),
                block_id: cut(i),
                summary: cut("Done"),
            });
        }
        assert_eq!(news.next_notification().unwrap().block_id, "2");
    }

    fn summaries_are_one_short_line() {
        assert_eq!(summarize(" \n Build\r\n\x07done \t "), "Build  done");
        assert_eq!(summarize("\t\n"), "");
        // The longest characters fit as well.
        let long = "𠮷".repeat(SUMMARY);
        assert_eq!(summarize(&long), long.as_str());
        assert_eq!(summarize(format!("{long}x")), format!("{long}…").as_str());
    }
}
