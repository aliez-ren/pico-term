//! Opening, leaving, making and closing panes.

use alloc::format;
use alloc::string::String;

use crate::config::RexServerProfile;
use crate::ime::DictSource;
use crate::open_pane::OpenPane;
use crate::pages::ServerForm;
use crate::protocol::{New, PaneEntry, PickerRow, PickerRowKind};
use crate::ui::Tone;
use crate::{backend, text};

use super::pages::Page;
use super::picker::Closing;
use super::{AppMode, PicoTermApp, PlatformHal};

impl<D: DictSource> PicoTermApp<D> {
    /// Opens the pane instead of what is there now, or says why that failed.
    pub(super) async fn enter_pane<H: PlatformHal>(&mut self, hal: &mut H, pane: PaneEntry) {
        self.close_terminal(hal).await;
        self.mode = AppMode::Picker;
        self.closing = None;
        self.resume = None;
        self.tree.set_filter(None);
        self.tree.select_pane(&pane);
        let (server_id, title) = (pane.server_id.clone(), pane.title.clone());
        if self.open_pane(hal, pane).await.is_err() {
            self.mode = AppMode::Picker;
            self.say(hal, text::could_not_open(&title), Tone::Warn);
            self.mark_stale(&server_id);
            self.next_refresh_us = 0;
        }
    }

    pub(super) async fn open_pane<H: PlatformHal>(
        &mut self,
        hal: &mut H,
        pane: PaneEntry,
    ) -> Result<(), ()> {
        self.notice = self.notice.take().filter(|(notice, _)| !notice.is_about(&pane));
        self.toast = None;
        self.draw_opening_bar(hal, &pane);
        backend::claim_pane(hal, &pane, self.theme, self.renderer.font()).await;
        let id = Some((pane.server_id.clone(), pane.block_id.clone()));
        self.release_terminal_resources();
        self.mode =
            AppMode::Terminal(OpenPane::new(pane, self.theme, self.renderer.font(), self.cfg));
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
        if self.tree.find_pane(&pane.server_id, &pane.block_id).is_some() {
            self.tree.select_pane(&pane);
        }
        if self
            .tree
            .find_pane(&pane.server_id, &pane.block_id)
            .is_some_and(|pane| pane.agent.is_some())
        {
            self.agents.select(&pane);
        }
        if let Some(problem) = problem {
            self.say(hal, format!("{}: {problem}", pane.title), Tone::Warn);
        }
        self.sync_servers(hal);
        self.draw_list(hal);
        hal.close_data_stream().await;
        backend::release_pane(hal, &pane).await;
        self.mark_stale(&pane.server_id);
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

    pub(super) fn pane_by_id(&self, (server_id, block_id): &(String, String)) -> Option<PaneEntry> {
        self.tree.find_pane(server_id, block_id).cloned()
    }

    /// Goes back to the pane that was opened last.
    pub(super) async fn open_last<H: PlatformHal>(&mut self, hal: &mut H) {
        match self.last_pane.as_ref().and_then(|id| self.pane_by_id(id)) {
            Some(pane) => self.enter_pane(hal, pane).await,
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
        match self.tree.pane_beside(&pane.server_id, &pane.block_id, after).cloned() {
            Some(pane) => self.enter_pane(hal, pane).await,
            None => self.say(hal, text::NO_OTHER_PANE, Tone::Dim),
        }
    }

    /// Opens the pane that has the key `F6` to `F10`.
    pub(super) async fn open_hotkey<H: PlatformHal>(&mut self, hal: &mut H, key: u8) {
        let Some(pane) = self.tree.pane_for_hotkey(key).cloned() else {
            self.say(hal, text::no_pane_for(key), Tone::Dim);
            return;
        };
        if let AppMode::Terminal(open) = &mut self.mode
            && (&open.pane().server_id, &open.pane().block_id) == (&pane.server_id, &pane.block_id)
        {
            // Already there: back to the live screen.
            self.need_full_redraw |= open.leave_history();
            return;
        }
        self.enter_pane(hal, pane).await;
    }

    /// Opens the pane that a notice is about or else the next one that waits for the user, or goes
    /// back and forth between the last two.
    pub(super) async fn open_next<H: PlatformHal>(&mut self, hal: &mut H) {
        let open = match &self.mode {
            AppMode::Terminal(open) => Some(open.pane()),
            _ => None,
        };
        let pane = if let Some((notice, _)) = &self.notice {
            let known = self.tree.find_pane(&notice.server_id, &notice.block_id).cloned();
            // The list may not have it yet.
            Some(known.unwrap_or_else(|| PaneEntry {
                server_id: notice.server_id.clone(),
                session_id: notice.session_id.clone(),
                session_label: String::new(),
                window_id: String::new(),
                window_label: String::new(),
                block_id: notice.block_id.clone(),
                creator_name: String::new(),
                title: notice.summary.clone(),
                folder_len: 0,
                agent: None,
                status: None,
                focused: true,
            }))
        } else if let Some(waiting) = self.tree.next_waiting(open) {
            Some(waiting.clone())
        } else {
            let id = if open.is_some() { &self.previous_pane } else { &self.last_pane };
            id.as_ref().and_then(|id| self.pane_by_id(id))
        };
        match pane {
            Some(pane) => self.enter_pane(hal, pane).await,
            None => self.say(hal, text::NO_OTHER_PANE, Tone::Dim),
        }
    }

    /// Makes it, and opens its pane, or the form for a server.
    pub(super) async fn make<H: PlatformHal>(&mut self, hal: &mut H, new: New) {
        let (New::Session { server_id, .. }
        | New::Tab { server_id, .. }
        | New::Pane { server_id, .. }) = &new
        else {
            self.open_page(Page::Server(ServerForm::new(None, RexServerProfile::default())));
            return;
        };
        // A session has a folder of its own.
        let is_new_session = matches!(new, New::Session { .. });
        let has_folder = |row: &&PickerRow| match row.kind {
            PickerRowKind::Server { .. } => false,
            PickerRowKind::Session => !is_new_session,
            _ => true,
        };
        let near =
            self.tree.selected_row().filter(has_folder).and_then(|_| self.tree.selected_pane());
        let near = near.map(|pane| pane.block_id.clone());
        let what = new.name();
        self.say_now(hal, text::starting(what));
        let font = self.renderer.font();
        let made = backend::create_shell_pane(hal, &new, near.as_deref(), self.theme, font).await;
        self.mark_stale(server_id);
        let Ok(pane) = made else {
            self.say(hal, text::could_not_start(what), Tone::Warn);
            return;
        };
        self.tree.insert_pane(&pane);
        self.enter_pane(hal, pane).await;
    }

    pub(super) async fn close<H: PlatformHal>(&mut self, hal: &mut H, closing: &Closing) {
        let (server_id, name) = match closing {
            Closing::Pane(pane) => (&pane.server_id, &pane.title),
            Closing::Session { server_id, label, .. } => (server_id, label),
        };
        self.say_now(hal, text::closing(name));
        let closed = match closing {
            Closing::Pane(pane) => backend::close_pane(hal, pane).await,
            Closing::Session { session_id, .. } => {
                backend::close_session(hal, server_id, session_id).await
            }
        };
        if closed.is_ok() {
            match closing {
                Closing::Pane(pane) => self.tree.remove_pane(server_id, &pane.block_id),
                Closing::Session { session_id, .. } => {
                    self.tree.remove_session(server_id, session_id);
                }
            }
            self.say(hal, text::closed(name), Tone::Dim);
        } else {
            self.say(hal, text::could_not_close(name), Tone::Warn);
        }
        self.mark_stale(server_id);
    }
}
