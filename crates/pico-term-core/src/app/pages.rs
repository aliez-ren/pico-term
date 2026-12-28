//! The pages that open over the list: settings, forms and questions, which are in [`crate::pages`].

use alloc::borrow::Cow;
use alloc::boxed::Box;

use crate::config::{PicoConfig, RexServerProfile, ServerId};
use crate::ime::DictSource;
use crate::key::Key;
use crate::pages::{
    FormAction, HelpPage, HostKeyAction, HostKeyPage, LanguageAction, LanguagePage, ServerForm,
    ServersAction, ServersPage, SettingsAction, SettingsPage, WifiAction, WifiPage,
};
use crate::tailscale::{TailscaleAction, TailscalePage};
use crate::text;
use crate::tree::{New, RowId, ServerNode};
use crate::ui::{Hint, Tone, View, view_rows};

use super::{AppMode, PicoTermApp, PlatformHal};

pub(super) enum Page {
    Language(LanguagePage),
    Settings(SettingsPage),
    Wifi(WifiPage),
    Servers(ServersPage),
    Server(ServerForm),
    Tailscale(TailscalePage),
    HostKey(HostKeyPage),
    Help(HelpPage),
}

impl Page {
    /// The first visible row.
    fn top(&mut self) -> &mut usize {
        match self {
            Self::Language(page) => &mut page.selection.top,
            Self::Settings(page) => &mut page.selection.top,
            Self::Wifi(page) => &mut page.selection.top,
            Self::Servers(page) => &mut page.selection.top,
            Self::Server(page) => &mut page.selection.top,
            Self::Tailscale(page) => &mut page.selection.top,
            Self::HostKey(page) => &mut page.top,
            Self::Help(page) => &mut page.top,
        }
    }

    /// `joined` is the Wi-Fi network that we are in.
    fn view<'a>(&'a self, joined: Option<&'a str>, servers: &[ServerNode]) -> View<'a> {
        match self {
            Self::Language(page) => page.view(),
            Self::Settings(page) => page.view(),
            Self::Wifi(page) => page.view(joined),
            Self::Servers(page) => page.view(|idx| {
                servers.iter().find(|s| s.config_idx == Some(idx)).map(|s| s.state.clone())
            }),
            Self::Server(page) => page.view(),
            Self::Tailscale(page) => page.view(),
            Self::HostKey(page) => page.view(),
            Self::Help(page) => page.view(),
        }
    }
}

impl<D: DictSource> PicoTermApp<D> {
    /// The one that is visible, if any.
    pub(super) fn page(&mut self) -> Option<&mut Page> {
        match &mut self.mode {
            AppMode::Pages(pages) => pages.last_mut(),
            _ => None,
        }
    }

    pub(super) fn draw_page<H: PlatformHal>(&mut self, hal: &mut H) {
        let joined = hal.joined_wifi();
        let AppMode::Pages(pages) = &mut self.mode else {
            return;
        };
        let Some(page) = pages.last_mut() else {
            return;
        };
        if let Page::Tailscale(page) = page
            && let Some((qr, url)) = page.login()
        {
            let header = (text::TAILSCALE.get(), text::TS_SCAN_THIS.get());
            let hints: &[Hint<'_>] = &[("X", text::TURN_OFF), ("Esc", text::BACK_WHILE_IT_GOES_ON)];
            self.renderer.draw_qr(hal.display_mut(), header, (qr, url), hints);
            return;
        }
        let mut top = *page.top();
        let mut view = page.view(joined.as_deref(), &self.tree.servers);
        // Questions and mistakes are more important.
        if let Some((text, tone, _)) = &self.toast
            && view.info_tone != Tone::Warn
        {
            (view.info, view.info_tone) = (Cow::Borrowed(text.as_str()), *tone);
        }
        self.renderer.draw_view(hal.display_mut(), &view, &mut top);
        drop(view);
        *page.top() = top;
    }

    /// Shows the page on top of the current one.
    pub(super) fn open_page(&mut self, page: Page) {
        match &mut self.mode {
            AppMode::Pages(pages) => pages.push(page),
            _ => self.mode = AppMode::Pages(alloc::vec![page]),
        }
        self.toast = None;
        self.need_full_redraw = true;
    }

    fn close_page<H: PlatformHal>(&mut self, hal: &mut H) {
        if let AppMode::Pages(pages) = &mut self.mode {
            pages.pop();
            // What is below may show what was changed.
            match pages.last_mut() {
                Some(Page::Settings(page)) => page.cfg = hal.load_config(),
                Some(Page::Servers(page)) => page.cfg = hal.load_config(),
                Some(_) => {}
                None => self.mode = AppMode::Picker,
            }
        }
        self.need_full_redraw = true;
    }

    /// Leaves all pages for the list, with this server selected.
    fn show_server<H: PlatformHal>(&mut self, hal: &mut H, server_id: ServerId) {
        self.mode = AppMode::Picker;
        self.shows_agents = false;
        self.sync_servers(hal);
        self.tree.rebuild_rows(Some(&RowId::of_server(server_id, "")));
        self.need_full_redraw = true;
    }

    pub(super) async fn step_pages<H: PlatformHal>(&mut self, hal: &mut H) -> bool {
        // The servers page shows how they are doing.
        self.need_full_redraw |= self.sync_servers(hal);
        while let Some(key) = hal.poll_key().await {
            self.last_key_us = hal.now_us();
            self.need_full_redraw |= self.toast.take().is_some();
            if !Box::pin(self.page_key(hal, key)).await {
                return false;
            }
            if !matches!(self.mode, AppMode::Pages(_)) {
                return true;
            }
        }
        match self.page() {
            Some(Page::Tailscale(page)) => {
                let revision = hal.tailscale_revision();
                if page.revision != Some(revision) {
                    page.update(hal.tailscale_view(), revision);
                    self.need_full_redraw = true;
                }
            }
            Some(Page::Wifi(page)) if page.scanning => {
                self.draw_list(hal);
                let networks = hal.scan_wifi().await;
                if let Some(Page::Wifi(page)) = self.page() {
                    page.set_networks(networks);
                }
                self.need_full_redraw = true;
            }
            _ => {}
        }
        if self.need_full_redraw && !self.standby {
            self.draw_list(hal);
        }
        hal.idle().await;
        true
    }

    /// Returns whether to go on, or else to join another network or to update.
    async fn page_key<H: PlatformHal>(&mut self, hal: &mut H, key: Key) -> bool {
        let visible = view_rows(self.renderer.font());
        let AppMode::Pages(pages) = &mut self.mode else {
            return true;
        };
        match pages.last_mut() {
            None => self.mode = AppMode::Picker,
            Some(Page::Help(page)) => match page.handle_key(key, visible) {
                Some(true) => self.close_page(hal),
                Some(false) => self.need_full_redraw = true,
                None => {}
            },
            Some(Page::Language(page)) => match page.handle_key(key) {
                LanguageAction::None => {}
                LanguageAction::Redraw => self.need_full_redraw = true,
                LanguageAction::Choose(language) => {
                    let mut cfg = hal.load_config();
                    cfg.language = Some(language);
                    hal.save_config(&cfg);
                    // `Esc` returns here.
                    let page = WifiPage::new(cfg, text::CHOOSE_THE_NETWORK, false);
                    self.open_page(Page::Wifi(page));
                }
            },
            Some(Page::Settings(page)) => {
                let action = page.handle_key(key);
                if action == SettingsAction::Changed {
                    self.sound = page.cfg.sound;
                    self.ime.set_methods(page.cfg.input_methods());
                    hal.set_lights(page.cfg.screen_light, page.cfg.key_light);
                    self.need_full_redraw = true;
                } else if !matches!(action, SettingsAction::None | SettingsAction::Redraw)
                    && core::mem::take(&mut page.unsaved)
                {
                    // Not for each step of the brightness.
                    hal.save_config(&page.cfg);
                }
                if action == SettingsAction::Update {
                    hal.update_firmware();
                    return false;
                }
                self.settings_action(hal, action).await;
            }
            Some(Page::Wifi(page)) => match page.handle_key(key) {
                WifiAction::None => {}
                // `step_pages` scans.
                WifiAction::Redraw | WifiAction::Scan => self.need_full_redraw = true,
                WifiAction::Back => self.close_page(hal),
                WifiAction::Join => {
                    let mut cfg = hal.load_config();
                    page.apply(&mut cfg);
                    hal.join_wifi(&cfg);
                    return false;
                }
            },
            Some(Page::Servers(page)) => {
                let action = page.handle_key(key);
                self.servers_action(hal, action).await;
            }
            Some(Page::Server(page)) => match page.handle_key(key) {
                FormAction::None => {}
                FormAction::Redraw => self.need_full_redraw = true,
                FormAction::Back => self.close_page(hal),
                FormAction::Save(profile) => {
                    let index = page.index;
                    let mut cfg = hal.load_config();
                    let Some(idx) = cfg.upsert_server(index, profile) else {
                        page.refuse();
                        self.need_full_redraw = true;
                        return true;
                    };
                    let saved = hal.save_config(&cfg);
                    self.tree.set_tags(cfg.tags.clone());
                    self.connect_and_show(hal, &cfg, idx).await;
                    if !saved {
                        self.say(hal, text::LOST_WITHOUT_CARD, Tone::Warn);
                    }
                }
            },
            Some(Page::HostKey(page)) => match page.handle_key(key) {
                HostKeyAction::None => {}
                HostKeyAction::Back => self.close_page(hal),
                HostKeyAction::Trust => {
                    let server_id = page.server_id;
                    let fingerprint = core::mem::take(&mut page.fingerprint);
                    self.close_page(hal);
                    self.trust_key(hal, server_id, fingerprint).await;
                }
            },
            Some(Page::Tailscale(page)) => {
                let action = page.handle_key(key);
                let on = page.on;
                self.tailscale_action(hal, action, on);
            }
        }
        true
    }

    async fn settings_action<H: PlatformHal>(&mut self, hal: &mut H, action: SettingsAction) {
        match action {
            // The app stops for an update, see `page_key`.
            SettingsAction::None | SettingsAction::Changed | SettingsAction::Update => {}
            SettingsAction::Redraw => self.need_full_redraw = true,
            SettingsAction::Back => self.close_page(hal),
            SettingsAction::Theme | SettingsAction::Font => {
                if action == SettingsAction::Theme {
                    self.toggle_theme_and_sync(hal).await;
                } else {
                    self.toggle_font(hal);
                }
                if let Some(Page::Settings(page)) = self.page() {
                    page.cfg = hal.load_config();
                }
            }
            SettingsAction::Language => {
                let cfg = hal.load_config();
                self.change_language(cfg.language.unwrap_or_default());
                self.ime.set_methods(cfg.input_methods());
                if let Some(Page::Settings(page)) = self.page() {
                    page.about = hal.about();
                }
            }
            SettingsAction::Wifi => {
                self.open_page(Page::Wifi(WifiPage::new(hal.load_config(), "", false)));
            }
            SettingsAction::Servers => {
                self.open_page(Page::Servers(ServersPage::new(hal.load_config())));
            }
            SettingsAction::Tailscale => {
                self.open_page(Page::Tailscale(TailscalePage::new(hal.load_config().tailscale)));
            }
            SettingsAction::Help => self.open_page(Page::Help(HelpPage { top: 0 })),
        }
    }

    async fn servers_action<H: PlatformHal>(&mut self, hal: &mut H, action: ServersAction) {
        match action {
            ServersAction::None => {}
            ServersAction::Redraw => self.need_full_redraw = true,
            ServersAction::Back => self.close_page(hal),
            ServersAction::New => self.make(hal, New::Server).await,
            ServersAction::Edit(idx) => self.edit_server(hal, idx),
            ServersAction::Open(idx) => {
                let mut cfg = hal.load_config();
                cfg.active_server = idx;
                hal.save_config(&cfg);
                self.connect_and_show(hal, &cfg, idx).await;
            }
            ServersAction::Delete(idx) => {
                let mut cfg = hal.load_config();
                let Some(server) = cfg.servers.get(idx) else {
                    return;
                };
                let text = text::deleted(server.display_name());
                cfg.remove_server(idx);
                hal.save_config(&cfg);
                self.tree.set_tags(cfg.tags.clone());
                self.sync_servers(hal);
                if let Some(Page::Servers(page)) = self.page() {
                    page.cfg = cfg;
                }
                self.say(hal, text, Tone::Dim);
            }
        }
    }

    fn edit_server<H: PlatformHal>(&mut self, hal: &mut H, idx: usize) {
        if let Some(server) = hal.load_config().servers.get(idx) {
            self.open_page(Page::Server(ServerForm::new(Some(idx), server.clone())));
        }
    }

    /// Connects to the server, if it is not, and shows it in the list.
    async fn connect_and_show<H: PlatformHal>(
        &mut self,
        hal: &mut H,
        cfg: &PicoConfig,
        idx: usize,
    ) {
        let Some(server_id) = cfg.servers.get(idx).map(RexServerProfile::server_id) else {
            return;
        };
        self.sync_servers(hal);
        if !self.is_connected(server_id) {
            self.connect(hal, idx).await;
        }
        self.show_server(hal, server_id);
    }

    fn tailscale_action<H: PlatformHal>(&mut self, hal: &mut H, action: TailscaleAction, on: bool) {
        match action {
            TailscaleAction::None => {}
            TailscaleAction::Redraw => self.need_full_redraw = true,
            TailscaleAction::Back => self.close_page(hal),
            TailscaleAction::Toggle => {
                let mut cfg = hal.load_config();
                cfg.tailscale = on;
                hal.save_config(&cfg);
                self.need_full_redraw = true;
            }
            TailscaleAction::Request(request) => {
                hal.tailscale_request(request);
                self.need_full_redraw = true;
            }
            TailscaleAction::UseDevice(device) => {
                let cfg = hal.load_config();
                let is_it =
                    |server: &RexServerProfile| server.tailscale_address() == Some(device.address);
                if let Some(idx) = cfg.servers.iter().position(is_it) {
                    self.edit_server(hal, idx);
                } else {
                    let form = ServerForm::for_device(&device.name, device.address);
                    self.open_page(Page::Server(form));
                }
            }
        }
    }
}
