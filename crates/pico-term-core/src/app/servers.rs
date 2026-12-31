//! The servers in the list: how they are doing, what they have, and connecting to them.

use crate::config::{MAX_SERVERS, ServerId, Typed};
use crate::fixed::Line;
use crate::ime::DictSource;
use crate::pages::HostKeyPage;
use crate::reading::Reading;
use crate::tree::{PickerRowKind, ServerConnState, ServerNode};
use crate::ui::Tone;
use crate::{text, words};

use super::pages::Page;
use super::{PicoTermApp, PlatformHal};

/// The list is not read more often than that, and not while the user presses keys, as it may change then.
pub(super) const REFRESH_PAUSE_US: u64 = 1_500_000;
const REFRESH_IDLE_US: u64 = 400_000;

impl<D: DictSource> PicoTermApp<D> {
    /// The same as [`Self::sync_servers`], but does nothing most of the time.
    pub(super) fn sync_changed_servers<H: PlatformHal>(&mut self, hal: &mut H) -> bool {
        hal.servers_changed() && self.sync_servers(hal)
    }

    /// Takes over the servers and their connection states from the HAL. Returns whether anything
    /// changed.
    pub(super) fn sync_servers<H: PlatformHal>(&mut self, hal: &mut H) -> bool {
        let is_same = hal.servers().count() == self.tree.servers.len()
            && hal.servers().zip(&self.tree.servers).all(|(new, old)| {
                new.server_id == old.server_id
                    && new.label == old.label
                    && new.config_idx == old.config_idx
                    && new.state == old.state
            });
        if is_same {
            return false;
        }
        let is_connected = |id: &ServerId| {
            hal.servers().any(|i| i.server_id == *id && i.state == ServerConnState::Connected)
        };
        // Those that connect again are read again.
        self.bootstrapped_servers.retain(is_connected);
        self.stale_servers.retain(is_connected);
        let is_gone = |reading: &Reading| !is_connected(&reading.server_id());
        let reads_gone = self.reading.as_deref().is_some_and(is_gone);
        let mut failed: Option<Line> = None;
        for new in hal.servers() {
            let old = self.tree.servers.iter().find(|old| old.server_id == new.server_id);
            if old.is_none_or(|old| old.state == new.state) {
                continue;
            }
            match &new.state {
                ServerConnState::Error(error) if failed.is_none() => {
                    let name = new.label.split(" · ").next().unwrap_or_default();
                    failed = Some(words!("{name}: {error}"));
                }
                ServerConnState::NewKey(_) => self.new_key = Some(new.server_id),
                _ => {}
            }
        }
        let specs = hal.servers().map(|i| (i.server_id, i.label, i.config_idx, i.state));
        self.tree.sync_servers(specs, None);
        if reads_gone {
            self.reading = None;
            hal.drop_post();
        }
        self.read_hidden();
        if let Some(failed) = failed {
            self.say(hal, failed, Tone::Warn);
        }
        true
    }

    pub(super) fn is_connected(&self, server_id: ServerId) -> bool {
        self.tree
            .servers
            .iter()
            .any(|s| s.server_id == server_id && s.state == ServerConnState::Connected)
    }

    pub(super) fn mark_stale(&mut self, server_id: ServerId) {
        if !self.stale_servers.contains(&server_id) {
            // There is room for all of them, once those that are gone are.
            let _ = self.stale_servers.push(server_id);
        }
    }

    /// Goes on with reading the sessions of a server that just connected or changed, or starts with the
    /// next one. This only asks one question or takes one answer, and the user goes on meanwhile.
    pub(super) async fn read_servers<H: PlatformHal>(&mut self, hal: &mut H) {
        let Some(reading) = &mut self.reading else {
            // The server may still have to do what it was told last.
            if hal.now_us() >= self.next_refresh_us.max(self.last_key_us + REFRESH_IDLE_US)
                && hal.posted().is_some()
            {
                self.start_reading(hal).await;
            }
            return;
        };
        let Some(answer) = hal.posted() else {
            return;
        };
        let server_id = reading.server_id();
        // What came before the server connected again may be out of date.
        let is_known = self.bootstrapped_servers.contains(&server_id);
        let known = is_known.then(|| self.tree.all());
        let is_done = match reading.take(hal.psram_mut(), answer, known) {
            Ok(true) => true,
            Ok(false) if reading.ask(hal).await.is_ok() => return,
            _ => false,
        };
        if is_done {
            self.show_reading();
        }
        self.reading = None;
        // The next one that connected does not have to wait.
        if is_known || !is_done {
            self.next_refresh_us = hal.now_us() + REFRESH_PAUSE_US;
        }
    }

    async fn start_reading<H: PlatformHal>(&mut self, hal: &mut H) {
        let new: heapless::Vec<ServerId, MAX_SERVERS> = self
            .tree
            .servers
            .iter()
            .filter(|s| s.state == ServerConnState::Connected)
            .map(|s| s.server_id)
            .filter(|id| !self.bootstrapped_servers.contains(id))
            .collect();
        let server_id = if let Some(next) = self.bootstraps.checked_rem(new.len()) {
            // One that does not answer does not keep the others waiting.
            self.bootstraps = self.bootstraps.wrapping_add(1);
            new[next]
        } else if self.stale_servers.is_empty() {
            return;
        } else {
            self.stale_servers[0]
        };
        self.stale_servers.retain(|id| *id != server_id);
        self.reading = Reading::new(server_id, !new.is_empty());
        let is_asked = match &self.reading {
            Some(reading) => reading.ask(hal).await.is_ok(),
            None => false,
        };
        if !is_asked {
            self.reading = None;
            self.next_refresh_us = hal.now_us() + REFRESH_PAUSE_US;
        }
    }

    /// Lists what was read in place of what the server had.
    fn show_reading(&mut self) {
        let Some(reading) = &self.reading else {
            return;
        };
        let server_id = reading.server_id();
        let (found, hidden) = reading.found();
        let panes = self.tree.all_mut();
        panes.clear(server_id);
        let hidden = hidden + panes.append(found);
        self.tree.set_loaded(server_id, hidden);
        self.read_hidden();
        if !self.bootstrapped_servers.contains(&server_id) {
            let _ = self.bootstrapped_servers.push(server_id);
        }
        self.need_full_redraw = true;
    }

    /// Reads that server later, from the start: the app needs the memory, or has something else to ask.
    pub(super) fn stop_reading<H: PlatformHal>(&mut self, hal: &mut H) {
        if let Some(reading) = self.reading.take() {
            hal.drop_post();
            let server_id = reading.server_id();
            // Those that are new are read anyway.
            if self.bootstrapped_servers.contains(&server_id) {
                self.mark_stale(server_id);
            }
        }
    }

    /// Has the sessions of all servers read again.
    pub(super) fn read_all_again(&mut self) {
        let connected = |s: &&ServerNode| s.state == ServerConnState::Connected;
        let servers = self.tree.servers.iter().filter(connected);
        self.stale_servers = servers.map(|s| s.server_id).collect();
        self.next_refresh_us = 0;
    }

    /// Has servers read again whose panes were too many, once there is room for more.
    fn read_hidden(&mut self) {
        if self.tree.all().room() == 0 {
            return;
        }
        for at in 0..self.tree.servers.len() {
            let server = &self.tree.servers[at];
            if server.hidden > 0 {
                self.mark_stale(server.server_id);
            }
        }
    }

    pub(super) async fn connect<H: PlatformHal>(&mut self, hal: &mut H, config_idx: usize) {
        if let Err(problem) = hal.connect_server(config_idx).await {
            self.say(hal, problem, Tone::Warn);
        }
        self.need_full_redraw |= self.sync_servers(hal);
    }

    /// Asks whether the server has the right key, if it is the selected one. Returns whether it does.
    /// The row of any other one says that there is something to do.
    pub(super) fn ask_about_key(&mut self, server_id: ServerId) -> bool {
        let is_busy = self.shows_agents || self.closing.is_some() || self.tree.filter.is_some();
        let page = match self.tree.selected_row() {
            Some(row) if !is_busy && row.server_id == Some(server_id) => match row.kind {
                PickerRowKind::Server {
                    state: ServerConnState::NewKey(fingerprint),
                    config_idx: Some(_),
                } => HostKeyPage::new(server_id, row.label.into_line(), fingerprint),
                _ => return false,
            },
            _ => return false,
        };
        self.open_page(Page::HostKey(page));
        true
    }

    /// Connects to the server again, which has to have this key from now on.
    pub(super) async fn trust_key<H: PlatformHal>(
        &mut self,
        hal: &mut H,
        server_id: ServerId,
        fingerprint: Typed,
    ) {
        let Some(idx) = hal.config_mut().trust_key(server_id, fingerprint) else {
            return;
        };
        let saved = hal.save_config();
        self.connect(hal, idx).await;
        if !saved {
            self.say(hal, text::LOST_WITHOUT_CARD, Tone::Warn);
        }
    }
}
