//! Reads what a server has, one question after another. Nobody waits for the answers, so the user goes
//! on meanwhile, with the list as it was until all of it is read.

use core::ops::Range;

use pico_term_vt::memory::OnPage;

use crate::app::PlatformHal;
use crate::config::{ServerId, ServerKind};
use crate::events::StatusChange;
use crate::panes::{PaneRef, Panes};
use crate::psram::PsramStore;
use crate::{herdr, rex};

pub(crate) struct Reading {
    server_id: ServerId,
    /// What was read so far.
    panes: Panes,
    /// Panes that there was no room for.
    hidden: usize,
    next: Next,
}

/// What to ask for next.
enum Next {
    Rex(rex::Next),
    HerdrCore(herdr::Next),
}

impl Reading {
    /// Starts with a server, which `is_new` if it just connected and does not report events yet. This is
    /// in memory that is only there while no pane is open.
    pub(crate) fn new(server_id: ServerId, is_new: bool) -> Option<OnPage<Self>> {
        let next = match server_id.kind() {
            ServerKind::Rex => Next::Rex(rex::Next::first(is_new)),
            // The connection asks for the events by itself.
            ServerKind::HerdrCore => Next::HerdrCore(herdr::Next::List),
        };
        OnPage::new(|| Self { server_id, panes: Panes::new(), hidden: 0, next })
    }

    pub(crate) fn server_id(&self) -> ServerId {
        self.server_id
    }

    /// What it has, once all is read, and how many panes there was no room for.
    pub(crate) fn found(&self) -> (&Panes, usize) {
        (&self.panes, self.hidden)
    }

    /// Asks the next question. [`Self::take`] gets the answer.
    pub(crate) async fn ask<H: PlatformHal>(&self, hal: &mut H) -> Result<(), ()> {
        match &self.next {
            Next::Rex(next) => next.ask(hal, self.server_id, &self.panes).await,
            Next::HerdrCore(next) => next.ask(hal, self.server_id).await,
        }
    }

    /// Takes the answer, which is there in the `psram`. `known` has what the panes are doing, if events
    /// kept that up to date. Returns whether that was all, or fails if the rest cannot be read.
    pub(crate) fn take(
        &mut self,
        psram: &mut impl PsramStore,
        answer: Result<Range<usize>, ()>,
        known: Option<&Panes>,
    ) -> Result<bool, ()> {
        let (panes, hidden) = (&mut self.panes, &mut self.hidden);
        match &mut self.next {
            Next::Rex(next) => next.take(psram, answer, self.server_id, panes, hidden, known),
            Next::HerdrCore(next) => next.take(psram, answer, self.server_id, panes, hidden),
        }
    }

    /// The same for all that is left, while the user waits.
    pub(crate) async fn finish<H: PlatformHal>(&mut self, hal: &mut H) -> Result<(), ()> {
        loop {
            self.ask(hal).await?;
            let answer = hal.answered().await;
            if self.take(hal.psram_mut(), answer, None)? {
                return Ok(());
            }
        }
    }

    /// A pane that may have been read already does something else now.
    pub(crate) fn note_status(&mut self, change: &StatusChange) {
        let pane = self.panes.in_order(self.server_id).find(|pane| pane.id() == change.pane);
        if let Some(at) = pane.map(PaneRef::at) {
            self.panes.set_status(at, Some(change.status));
        }
    }
}
