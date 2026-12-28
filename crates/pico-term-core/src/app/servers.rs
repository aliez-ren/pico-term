//! The servers in the list: how they are doing, what they have, and connecting to them.

use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;

use crate::ime::DictSource;
use crate::pages::HostKeyPage;
use crate::tree::{PickerRowKind, ServerConnState, ServerNode};
use crate::ui::Tone;
use crate::{backend, text};

use super::pages::Page;
use super::{PicoTermApp, PlatformHal};

pub(super) const REFRESH_PAUSE_US: u64 = 1_500_000;

impl<D: DictSource> PicoTermApp<D> {
    /// Takes over the servers and their connection states from the HAL. Returns whether anything
    /// changed.
    pub(super) fn sync_servers<H: PlatformHal>(&mut self, hal: &mut H) -> bool {
        let infos = hal.servers();
        let is_same = infos.len() == self.tree.servers.len()
            && infos.iter().zip(&self.tree.servers).all(|(new, old)| {
                new.server_id == old.server_id
                    && new.label == old.label
                    && new.config_idx == old.config_idx
                    && new.state == old.state
            });
        if is_same {
            return false;
        }
        let is_connected = |id: &String| {
            infos.iter().any(|i| i.server_id == *id && i.state == ServerConnState::Connected)
        };
        // Those that connect again are read again.
        self.bootstrapped_servers.retain(is_connected);
        self.stale_servers.retain(is_connected);
        let mut failed = None;
        for new in &infos {
            let old = self.tree.servers.iter().find(|old| old.server_id == new.server_id);
            if old.is_none_or(|old| old.state == new.state) {
                continue;
            }
            match &new.state {
                ServerConnState::Error(error) if failed.is_none() => {
                    let name = new.label.split(" · ").next().unwrap_or_default();
                    failed = Some(format!("{name}: {error}"));
                }
                ServerConnState::NewKey(_) => self.new_key = Some(new.server_id.clone()),
                _ => {}
            }
        }
        let specs = infos.into_iter().map(|i| (i.server_id, i.label, i.config_idx, i.state));
        self.tree.sync_servers(specs.collect(), None);
        self.read_hidden();
        if let Some(failed) = failed {
            self.say(hal, failed, Tone::Warn);
        }
        true
    }

    pub(super) fn is_connected(&self, server_id: &str) -> bool {
        self.tree
            .servers
            .iter()
            .any(|s| s.server_id == server_id && s.state == ServerConnState::Connected)
    }

    pub(super) fn mark_stale(&mut self, server_id: &str) {
        if !self.stale_servers.iter().any(|id| id == server_id) {
            self.stale_servers.push(String::from(server_id));
        }
    }

    /// Reads the sessions of one server that just connected or changed, unless the user is busy.
    /// Keys wait meanwhile.
    pub(super) async fn refresh_one_server<H: PlatformHal>(&mut self, hal: &mut H) {
        let new: Vec<&str> = self
            .tree
            .servers
            .iter()
            .filter(|s| s.state == ServerConnState::Connected)
            .map(|s| s.server_id.as_str())
            .filter(|id| !self.bootstrapped_servers.iter().any(|known| known == id))
            .collect();
        let (server_id, is_new) = if new.is_empty() {
            if self.stale_servers.is_empty() {
                return;
            }
            (self.stale_servers.remove(0), false)
        } else {
            // One that does not answer does not keep the others waiting.
            self.bootstraps = self.bootstraps.wrapping_add(1);
            (String::from(new[self.bootstraps % new.len()]), true)
        };
        if is_new && backend::bootstrap(hal, &server_id).await.is_err() {
            self.next_refresh_us = hal.now_us() + REFRESH_PAUSE_US;
            return;
        }
        let read = self.read_server(hal, &server_id).await;
        if is_new && read {
            self.bootstrapped_servers.push(server_id);
        }
        // The next one that connected does not have to wait.
        if !(is_new && read) {
            self.next_refresh_us = hal.now_us() + REFRESH_PAUSE_US;
        }
    }

    /// Has the sessions of all servers read again.
    pub(super) fn read_all_again(&mut self) {
        let connected = |s: &&ServerNode| s.state == ServerConnState::Connected;
        let servers = self.tree.servers.iter().filter(connected);
        self.stale_servers = servers.map(|s| s.server_id.clone()).collect();
        self.next_refresh_us = 0;
    }

    /// Has servers read again whose panes were too many, once there is room for more.
    fn read_hidden(&mut self) {
        if self.tree.room_for("") == 0 {
            return;
        }
        let hiding = self.tree.servers.iter().filter(|srv| srv.hidden > 0);
        for server_id in hiding.map(|srv| srv.server_id.clone()).collect::<Vec<_>>() {
            self.mark_stale(&server_id);
        }
    }

    async fn read_server<H: PlatformHal>(&mut self, hal: &mut H, server_id: &str) -> bool {
        self.stale_servers.retain(|id| id != server_id);
        // What came before the server connected again may be out of date.
        let is_known = self.bootstrapped_servers.iter().any(|id| id == server_id);
        let server = self.tree.servers.iter().find(|s| is_known && s.server_id == server_id);
        let known = server.map_or(&[][..], |s| &s.sessions);
        let max = self.tree.room_for(server_id);
        let Ok((sessions, machines, hidden)) =
            backend::fetch_sessions(hal, server_id, known, max).await
        else {
            return false;
        };
        self.tree.set_server_machines(server_id, machines, hidden);
        self.tree.set_server_sessions(server_id, sessions, None);
        self.read_hidden();
        self.need_full_redraw = true;
        true
    }

    pub(super) async fn connect<H: PlatformHal>(&mut self, hal: &mut H, config_idx: usize) {
        if let Err(problem) = hal.connect_server(config_idx).await {
            self.say(hal, problem, Tone::Warn);
        }
        self.need_full_redraw |= self.sync_servers(hal);
    }

    /// Asks whether the server has the right key, if it is the selected one. Returns whether it does.
    /// The row of any other one says that there is something to do.
    pub(super) fn ask_about_key(&mut self, server_id: &str) -> bool {
        let is_busy = self.shows_agents || self.closing.is_some() || self.tree.filter.is_some();
        let page = match self.tree.selected_row() {
            Some(row) if !is_busy && row.server_id == server_id => match &row.kind {
                PickerRowKind::Server {
                    state: ServerConnState::NewKey(fingerprint),
                    config_idx: Some(_),
                } => HostKeyPage::new(
                    String::from(server_id),
                    row.label.clone(),
                    fingerprint.clone(),
                ),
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
        server_id: &str,
        fingerprint: String,
    ) {
        let mut cfg = hal.load_config();
        let Some(idx) = cfg.trust_key(server_id, fingerprint) else {
            return;
        };
        let saved = hal.save_config(&cfg);
        self.connect(hal, idx).await;
        if !saved {
            self.say(hal, text::LOST_WITHOUT_CARD, Tone::Warn);
        }
    }
}
