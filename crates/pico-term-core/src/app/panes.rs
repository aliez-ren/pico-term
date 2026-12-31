//! Opening, leaving, making and closing panes.

use crate::config::RexServerProfile;
use crate::fixed::cut;
use crate::ime::DictSource;
use crate::key::Key;
use crate::open_pane::OpenPane;
use crate::pages::ServerForm;
use crate::panes::{Id, MAX_ID, Title};
use crate::tree::{New, PaneEntry, PaneRef, PickerRow, PickerRowKind, RowId};
use crate::ui::Tone;
use crate::{apart, backend, text, words};

use super::pages::Page;
use super::picker::Closing;
use super::{AppMode, GiveUp, LEAVE_US, PicoTermApp, PlatformHal, is_way_out};

impl<D: DictSource> PicoTermApp<D> {
    /// Opens the pane instead of what is there now, or says why that failed. The user can go back to the
    /// list meanwhile. Other keys are for the pane, once it is open.
    pub(super) async fn enter_pane<H: PlatformHal>(&mut self, hal: &mut H, pane: PaneEntry) {
        hal.give_up(Some(GiveUp::OnKey(is_way_out)));
        self.close_terminal(hal).await;
        self.mode = AppMode::Picker;
        self.closing = None;
        self.resume = None;
        self.tree.set_filter(None);
        self.tree.select_pane(&pane);
        let is_open = self.open_pane(hal, pane.clone()).await.is_ok();
        let way_out = hal.give_up(None);
        if is_open {
            return;
        }
        self.mode = AppMode::Picker;
        if let Some(key) = way_out {
            self.shows_agents = key == Key::F(2);
            self.need_full_redraw = true;
            // It may be ours by now.
            backend::release_pane(hal, &pane).await;
        } else {
            self.say(hal, text::could_not_open(&pane.title), Tone::Warn);
        }
        self.mark_stale(pane.server_id);
        self.next_refresh_us = 0;
    }

    pub(super) async fn open_pane<H: PlatformHal>(
        &mut self,
        hal: &mut H,
        pane: PaneEntry,
    ) -> Result<(), ()> {
        self.notice = self.notice.take().filter(|(notice, _)| !notice.is_about(&pane));
        self.toast = None;
        self.draw_opening_bar(hal, &pane, true);
        self.stop_reading(hal);
        backend::claim_pane(hal, &pane, self.theme, self.renderer.font()).await;
        let id = Some(pane.id());
        self.release_terminal_resources();
        self.mode = AppMode::Terminal(OpenPane::new(pane, self.theme, self.renderer.font()));
        self.restart(hal).await?;
        if self.last_pane != id {
            self.previous_pane = core::mem::replace(&mut self.last_pane, id);
        }
        self.ime.clear();
        self.ime_bar_dirty = false;
        Ok(())
    }

    /// Takes the size back that another client gave the open pane.
    pub(super) async fn take_size<H: PlatformHal>(&mut self, hal: &mut H, pane: PaneEntry) {
        if self.open_pane(hal, pane.clone()).await.is_err() {
            self.leave_pane(hal, pane, Some(text::CLOSED.get())).await;
        }
    }

    /// Opens the output of the pane that is open, which starts with what is on its screen.
    pub(super) async fn restart<H: PlatformHal>(&mut self, hal: &mut H) -> Result<(), ()> {
        let AppMode::Terminal(open) = &mut self.mode else {
            return Ok(());
        };
        if open.start(hal).await.is_err() {
            self.release_terminal_resources();
            return Err(());
        }
        self.prediction.reset();
        self.need_full_redraw = true;
        Ok(())
    }

    /// Returns to the list, which is there at once and up to date a bit later. `problem` is why, if
    /// it was not the user.
    pub(super) async fn leave_pane<H: PlatformHal>(
        &mut self,
        hal: &mut H,
        pane: PaneEntry,
        problem: Option<&str>,
    ) {
        self.release_terminal_resources();
        self.ime.clear();
        self.ime_bar_dirty = false;
        self.toast = None;
        if self.tree.find_pane(pane.server_id, &pane.block_id).is_some() {
            self.tree.select_pane(&pane);
        }
        if self.tree.pane_by_id(pane.id()).is_some_and(|pane| pane.agent().is_some()) {
            self.agents.select(pane.id());
        }
        if let Some(problem) = problem {
            self.say(hal, words!("{}: {problem}", pane.title), Tone::Warn);
        }
        if let Some(key) = hal.give_up(Some(GiveUp::AfterUs(LEAVE_US))) {
            self.shows_agents = key == Key::F(2);
        }
        self.sync_servers(hal);
        self.draw_list(hal).await;
        hal.close_data_stream().await;
        backend::release_pane(hal, &pane).await;
        hal.give_up(None);
        self.mark_stale(pane.server_id);
        self.next_refresh_us = 0;
    }

    /// Closes the terminal, if there is one, and gives its pane back.
    pub(super) async fn close_terminal<H: PlatformHal>(&mut self, hal: &mut H) {
        let AppMode::Terminal(open) = &self.mode else {
            return;
        };
        let pane = open.pane().clone();
        // Free its memory before the RPC.
        self.release_terminal_resources();
        self.ime.clear();
        self.ime_bar_dirty = false;
        hal.close_data_stream().await;
        backend::release_pane(hal, &pane).await;
    }

    pub(super) fn pane_by_id(&self, id: RowId) -> Option<PaneEntry> {
        self.tree.pane_by_id(id).map(PaneRef::entry)
    }

    /// Goes back to the pane that was opened last.
    pub(super) async fn open_last<H: PlatformHal>(&mut self, hal: &mut H) {
        match self.last_pane.and_then(|id| self.pane_by_id(id)) {
            Some(pane) => apart!(self.enter_pane(hal, pane)),
            None => self.say(hal, text::NO_PANE_YET, Tone::Dim),
        }
    }

    /// Opens the pane before or after this one in the list, as that was when it was last on the
    /// screen.
    pub(super) async fn open_beside<H: PlatformHal>(
        &mut self,
        hal: &mut H,
        pane: &PaneEntry,
        after: bool,
    ) {
        match self.tree.pane_beside(pane.id(), after).map(PaneRef::entry) {
            Some(pane) => apart!(self.enter_pane(hal, pane)),
            None => self.say(hal, text::NO_OTHER_PANE, Tone::Dim),
        }
    }

    /// Opens the pane that has the key `F6` to `F10`.
    pub(super) async fn open_hotkey<H: PlatformHal>(&mut self, hal: &mut H, key: u8) {
        let Some(pane) = self.tree.pane_for_hotkey(key).map(PaneRef::entry) else {
            self.say(hal, text::no_pane_for(key), Tone::Dim);
            return;
        };
        if let AppMode::Terminal(open) = &mut self.mode
            && open.pane().is(pane.server_id, &pane.block_id)
        {
            // Already there: back to the live screen.
            self.need_full_redraw |= open.leave_history();
            return;
        }
        apart!(self.enter_pane(hal, pane));
    }

    /// Opens the pane that a notice is about or else the next one that waits for the user, or goes
    /// back and forth between the last two.
    pub(super) async fn open_next<H: PlatformHal>(&mut self, hal: &mut H) {
        let open = match &self.mode {
            AppMode::Terminal(open) => Some(open.pane().id()),
            _ => None,
        };
        let pane = if let Some((notice, _)) = &self.notice {
            let known = self.tree.find_pane(notice.server_id, &notice.block_id);
            // The list may not have it yet.
            let known = known.map(PaneRef::entry);
            Some(known.unwrap_or_else(|| PaneEntry {
                server_id: notice.server_id,
                session_id: cut(&notice.session_id),
                session_label: Title::new(),
                window_id: Id::new(),
                window_label: Title::new(),
                block_id: cut(&notice.block_id),
                title: cut(&notice.summary),
                folder_len: 0,
                agent: None,
                status: None,
                focused: true,
            }))
        } else if let Some(waiting) = self.tree.next_waiting(open) {
            Some(waiting.entry())
        } else {
            let id = if open.is_some() { self.previous_pane } else { self.last_pane };
            id.and_then(|id| self.pane_by_id(id))
        };
        match pane {
            Some(pane) => apart!(self.enter_pane(hal, pane)),
            None => self.say(hal, text::NO_OTHER_PANE, Tone::Dim),
        }
    }

    /// Makes it, and opens its pane, or the form for a server.
    pub(super) async fn make<H: PlatformHal>(&mut self, hal: &mut H, new: New) {
        let (New::Session { server_id, .. }
        | New::Tab { server_id, .. }
        | New::Pane { server_id, .. }) = new
        else {
            self.open_page(Page::Server(ServerForm::new(None, RexServerProfile::default())));
            return;
        };
        // A session has a folder of its own.
        let is_new_session = matches!(new, New::Session { .. });
        let has_folder = |row: &PickerRow<'_>| match row.kind {
            PickerRowKind::Server { .. } => false,
            PickerRowKind::Session => !is_new_session,
            _ => true,
        };
        let near =
            self.tree.selected_row().filter(has_folder).and_then(|_| self.tree.selected_pane());
        let near = near.map(|pane| cut::<{ MAX_ID }>(pane.block_id()));
        let what = new.name();
        self.say_now(hal, text::starting(what)).await;
        self.stop_reading(hal);
        let font = self.renderer.font();
        hal.give_up(Some(GiveUp::OnKey(is_way_out)));
        let made = apart!(backend::create_shell_pane(hal, &new, near.as_deref(), self.theme, font));
        hal.give_up(None);
        self.mark_stale(server_id);
        let Ok(pane) = made else {
            self.say(hal, text::could_not_start(what), Tone::Warn);
            return;
        };
        self.tree.insert_pane(&pane);
        apart!(self.enter_pane(hal, pane));
    }

    pub(super) async fn close<H: PlatformHal>(&mut self, hal: &mut H, closing: &Closing) {
        let (server_id, name) = match closing {
            Closing::Pane(pane) => (pane.server_id, &pane.title),
            Closing::Session { server_id, label, .. } => (*server_id, label),
        };
        self.say_now(hal, text::closing(name)).await;
        self.stop_reading(hal);
        hal.give_up(Some(GiveUp::OnKey(is_way_out)));
        let closed = match closing {
            Closing::Pane(pane) => backend::close_pane(hal, pane).await,
            Closing::Session { session_id, .. } => {
                backend::close_session(hal, server_id, session_id).await
            }
        };
        hal.give_up(None);
        if closed.is_ok() {
            match closing {
                Closing::Pane(pane) => self.tree.remove_pane(server_id, &pane.block_id),
                Closing::Session { session_id, .. } => {
                    self.tree.remove_session(server_id, session_id);
                }
            }
            self.say(hal, text::closed(name), Tone::Dim);
        } else {
            self.tree.rebuild_rows(None);
            self.say(hal, text::could_not_close(name), Tone::Warn);
        }
        self.mark_stale(server_id);
    }
}
