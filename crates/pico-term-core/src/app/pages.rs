//! The pages that open over the list: settings, forms and questions, which are in [`crate::pages`].

use crate::apart;
use crate::config::{PicoConfig, RexServerProfile, ServerId};
use crate::fixed::cut;
use crate::ime::DictSource;
use crate::key::Key;
use crate::pages::{
    FormAction, HelpPage, HostKeyAction, HostKeyPage, InputsAction, InputsPage, LanguageAction,
    LanguagePage, ServerForm, ServersAction, ServersPage, SettingsAction, SettingsPage,
    ThemesAction, ThemesPage, WifiAction, WifiPage,
};
use crate::tailscale::{TailscaleAction, TailscalePage, TailscaleView};
use crate::text;
use crate::theme::{self, Theme};
use crate::tree::{New, RowId, ServerNode};
use crate::ui::{Hint, Rows, Tone, View, view_rows, with_rows};

use super::{AppMode, PicoTermApp, PlatformHal};

/// The settings, their servers and the form for one, and the question about its key.
pub(super) type PageStack = heapless::Vec<Page, 4>;

/// What pages show that is not in them.
struct Shown<'a> {
    cfg: &'a PicoConfig,
    tailscale: &'a TailscaleView,
    /// The Wi-Fi network that we are in.
    joined: Option<&'a str>,
    servers: &'a [ServerNode],
}

pub(super) enum Page {
    Language(LanguagePage),
    Settings(SettingsPage),
    Themes(ThemesPage),
    Inputs(InputsPage),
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
            Self::Themes(page) => &mut page.selection.top,
            Self::Inputs(page) => &mut page.selection.top,
            Self::Wifi(page) => &mut page.selection.top,
            Self::Servers(page) => &mut page.selection.top,
            Self::Server(page) => &mut page.selection.top,
            Self::Tailscale(page) => &mut page.selection.top,
            Self::HostKey(page) => &mut page.top,
            Self::Help(page) => &mut page.top,
        }
    }

    fn view<'a>(&'a self, shown: &Shown<'a>, rows: Rows<'_, 'a>) -> View<'a> {
        match self {
            Self::Language(page) => page.view(rows),
            Self::Settings(page) => page.view(shown.cfg, rows),
            Self::Themes(page) => page.view(shown.cfg, rows),
            Self::Inputs(page) => page.view(shown.cfg, rows),
            Self::Wifi(page) => page.view(shown.joined, &shown.cfg.known_wifi, rows),
            Self::Servers(page) => {
                let servers = shown.servers;
                let state = move |idx| {
                    let server = servers.iter().find(|s| s.config_idx == Some(idx));
                    server.map(|server| &server.state)
                };
                page.view(shown.cfg, state, rows)
            }
            Self::Server(page) => page.view(rows),
            Self::Tailscale(page) => page.view(shown.tailscale, rows),
            Self::HostKey(page) => page.view(rows),
            Self::Help(page) => page.view(rows),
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

    pub(super) async fn draw_page<H: PlatformHal>(&mut self, hal: &mut H) {
        let joined = hal.joined_wifi();
        let AppMode::Pages(pages) = &mut self.mode else {
            return;
        };
        let Some(page) = pages.last_mut() else {
            return;
        };
        let (renderer, servers, toast) = (&mut self.renderer, &self.tree.servers, &self.toast);
        hal.show(|display, cfg, tailscale| {
            if let Page::Tailscale(page) = page
                && let Some((qr, url)) = page.login(tailscale)
            {
                let header = (text::TAILSCALE.get(), text::TS_SCAN_THIS.get());
                let hints: &[Hint<'_>] =
                    &[("X", text::TURN_OFF), ("Esc", text::BACK_WHILE_IT_GOES_ON)];
                renderer.draw_qr(display, header, (qr, url), hints);
                return;
            }
            let mut top = *page.top();
            let shown = Shown { cfg, tailscale, joined: joined.as_deref(), servers };
            let page_now = &*page;
            let view = with_rows(|rows| {
                let mut view = page_now.view(&shown, rows);
                // Questions and mistakes are more important.
                if let Some((text, tone, _)) = toast
                    && view.info_tone != Tone::Warn
                {
                    (view.info, view.info_tone) = (text.into(), *tone);
                }
                view
            });
            renderer.draw_view(display, &view, &mut top);
            *page.top() = top;
        })
        .await;
    }

    /// Shows the page on top of the current one.
    pub(super) fn open_page(&mut self, page: Page) {
        if let AppMode::Pages(pages) = &mut self.mode {
            // No way leads to more of them.
            let is_open = pages.push(page).is_ok();
            debug_assert!(is_open);
        } else {
            self.mode = AppMode::pages(page);
        }
        self.toast = None;
        self.need_full_redraw = true;
    }

    fn close_page(&mut self) {
        if let AppMode::Pages(pages) = &mut self.mode {
            pages.pop();
            if pages.is_empty() {
                self.mode = AppMode::Picker;
            }
        }
        self.need_full_redraw = true;
    }

    /// `F1` and `F2` leave all pages for the list of panes and that of agents, as they do in a pane. Other
    /// keys go back to where the page was opened.
    fn leave_page(&mut self, key: Key) {
        if let Key::F(list) = key {
            self.mode = AppMode::Picker;
            self.shows_agents = list == 2;
            self.need_full_redraw = true;
        } else {
            self.close_page();
        }
    }

    /// Leaves all pages for the list, with this server selected.
    fn show_server<H: PlatformHal>(&mut self, hal: &mut H, server_id: ServerId) {
        self.mode = AppMode::Picker;
        self.shows_agents = false;
        self.sync_servers(hal);
        self.tree.rebuild_rows(Some(RowId::of_server(server_id, "")));
        self.need_full_redraw = true;
    }

    pub(super) async fn step_pages<H: PlatformHal>(&mut self, hal: &mut H) -> bool {
        // The servers page shows how they are doing.
        self.need_full_redraw |= self.sync_changed_servers(hal);
        while let Some(key) = hal.poll_key().await {
            self.last_key_us = hal.now_us();
            self.need_full_redraw |= self.toast.take().is_some();
            if !apart!(self.page_key(hal, key)) {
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
                    hal.with_tailscale(|view| page.update(view, revision));
                    self.need_full_redraw = true;
                }
            }
            Some(Page::Wifi(page)) if page.scanning => {
                self.draw_list(hal).await;
                let mut networks = hal.scan_wifi().await;
                if let Some(Page::Wifi(page)) = self.page() {
                    page.set_networks(&mut networks);
                }
                self.need_full_redraw = true;
            }
            _ => {}
        }
        if self.need_full_redraw && !self.standby {
            self.draw_list(hal).await;
        }
        hal.idle().await;
        true
    }

    /// Returns whether to go on, or else to join another network or to download something.
    async fn page_key<H: PlatformHal>(&mut self, hal: &mut H, key: Key) -> bool {
        let visible = view_rows(self.renderer.font());
        let AppMode::Pages(pages) = &mut self.mode else {
            return true;
        };
        // On the first start there are no lists yet.
        if matches!((key, pages.first()), (Key::F(_), Some(Page::Language(_)))) {
            return true;
        }
        match pages.last_mut() {
            None => self.mode = AppMode::Picker,
            Some(Page::Help(page)) => match page.handle_key(key, visible) {
                Some(true) => self.leave_page(key),
                Some(false) => self.need_full_redraw = true,
                None => {}
            },
            Some(Page::Language(page)) => match page.handle_key(key) {
                LanguageAction::None => {}
                LanguageAction::Redraw => self.need_full_redraw = true,
                LanguageAction::Choose(language) => {
                    hal.config_mut().language = Some(language);
                    hal.save_config();
                    // `Esc` returns here.
                    let message = text::CHOOSE_THE_NETWORK.get();
                    let page = WifiPage::new(hal.config(), message, false);
                    self.open_page(Page::Wifi(page));
                }
            },
            Some(Page::Settings(page)) => {
                let action = page.handle_key(key, hal.config_mut());
                if !matches!(
                    action,
                    SettingsAction::None | SettingsAction::Redraw | SettingsAction::Changed
                ) && core::mem::take(&mut page.unsaved)
                {
                    // Not for each step of the brightness.
                    hal.save_config();
                }
                if action == SettingsAction::Update {
                    hal.update_firmware();
                    return false;
                }
                self.settings_action(hal, action, key);
            }
            Some(Page::Themes(page)) => {
                let action = page.handle_key(key);
                self.themes_action(hal, action, key);
            }
            Some(Page::Inputs(page)) => {
                let action = page.handle_key(key, hal.config_mut());
                return self.inputs_action(hal, action, key);
            }
            Some(Page::Wifi(page)) => match page.handle_key(key, &hal.config().known_wifi) {
                WifiAction::None => {}
                // `step_pages` scans.
                WifiAction::Redraw | WifiAction::Scan => self.need_full_redraw = true,
                WifiAction::Back => self.leave_page(key),
                WifiAction::Join => {
                    page.apply(hal.config_mut());
                    hal.join_wifi();
                    return false;
                }
            },
            Some(Page::Servers(page)) => {
                let action = page.handle_key(key, hal.config());
                self.servers_action(hal, action, key).await;
            }
            Some(Page::Server(page)) => match page.handle_key(key) {
                FormAction::None => {}
                FormAction::Redraw => self.need_full_redraw = true,
                FormAction::Back(key) => self.leave_page(key),
                FormAction::Save(profile) => {
                    let index = page.index;
                    let Some(idx) = hal.config_mut().upsert_server(index, profile) else {
                        page.refuse();
                        self.need_full_redraw = true;
                        return true;
                    };
                    let saved = hal.save_config();
                    self.tree.set_tags(hal.config().tags.clone());
                    self.connect_and_show(hal, idx).await;
                    if !saved {
                        self.say(hal, text::LOST_WITHOUT_CARD, Tone::Warn);
                    }
                }
            },
            Some(Page::HostKey(page)) => match page.handle_key(key) {
                HostKeyAction::None => {}
                HostKeyAction::Back => self.leave_page(key),
                HostKeyAction::Trust => {
                    let server_id = page.server_id;
                    let fingerprint = core::mem::take(&mut page.fingerprint);
                    self.close_page();
                    self.trust_key(hal, server_id, fingerprint).await;
                }
            },
            Some(Page::Tailscale(page)) => {
                let action = hal.with_tailscale(|view| page.handle_key(key, view));
                let on = page.on;
                self.tailscale_action(hal, action, on, key);
            }
        }
        true
    }

    fn settings_action<H: PlatformHal>(&mut self, hal: &mut H, action: SettingsAction, key: Key) {
        match action {
            // The app stops for an update, see `page_key`.
            SettingsAction::None | SettingsAction::Update => {}
            SettingsAction::Changed => {
                let cfg = hal.config();
                self.sound = cfg.sound;
                let (screen, keys) = (cfg.screen_light, cfg.key_light);
                let standby_after = cfg.standby_after;
                hal.set_lights(screen, keys);
                hal.set_standby_after(standby_after);
                self.need_full_redraw = true;
            }
            SettingsAction::Redraw => self.need_full_redraw = true,
            SettingsAction::Back => self.leave_page(key),
            SettingsAction::Theme => self.open_themes(hal),
            SettingsAction::Font => self.toggle_font(hal),
            SettingsAction::Language => {
                let cfg = hal.config();
                self.change_language(cfg.language.unwrap_or_default());
                self.ime.set_methods(cfg.input_methods());
                if let Some(Page::Settings(page)) = self.page() {
                    page.about = hal.about();
                }
            }
            SettingsAction::Inputs => self.open_inputs(hal, 0),
            SettingsAction::Wifi => {
                self.open_page(Page::Wifi(WifiPage::new(hal.config(), "", false)));
            }
            SettingsAction::Servers => {
                self.open_page(Page::Servers(ServersPage::default()));
            }
            SettingsAction::Tailscale => {
                self.open_page(Page::Tailscale(TailscalePage::new(hal.config().tailscale)));
            }
            SettingsAction::Help => self.open_page(Page::Help(HelpPage { top: 0 })),
        }
    }

    pub(super) fn open_themes<H: PlatformHal>(&mut self, hal: &mut H) {
        let on_card = hal.card_themes();
        self.open_page(Page::Themes(ThemesPage::new(&hal.config().theme.name, on_card)));
    }

    /// The colors are only in the lists and pages until the theme is chosen. A pane gets them when it opens,
    /// see [`crate::backend::claim_pane`].
    fn themes_action<H: PlatformHal>(&mut self, hal: &mut H, action: ThemesAction, key: Key) {
        let AppMode::Pages(pages) = &mut self.mode else {
            return;
        };
        let Some(Page::Themes(page)) = pages.last_mut() else {
            return;
        };
        match action {
            ThemesAction::None => {}
            ThemesAction::Show => {
                let name = page.name();
                let colors = hal.card_theme(name).or_else(|| theme::built_in(name));
                page.is_unreadable = colors.is_none();
                if let Some(colors) = colors {
                    self.renderer.set_theme(&colors);
                }
                self.need_full_redraw = true;
            }
            ThemesAction::Back => {
                self.renderer.set_theme(&hal.config().theme.colors);
                self.leave_page(key);
            }
            ThemesAction::Choose => {
                let name = cut(page.name());
                let text = text::theme(&name);
                hal.config_mut().theme = Theme { name, colors: *self.renderer.theme() };
                hal.save_config();
                self.close_page();
                self.say(hal, text, Tone::Dim);
            }
        }
    }

    /// Returns whether to go on, or else to download something.
    fn inputs_action<H: PlatformHal>(
        &mut self,
        hal: &mut H,
        action: InputsAction,
        key: Key,
    ) -> bool {
        match action {
            InputsAction::None => {}
            InputsAction::Redraw => self.need_full_redraw = true,
            InputsAction::Back => self.leave_page(key),
            InputsAction::Changed => {
                hal.save_config();
                self.ime.set_methods(hal.config().input_methods());
                self.need_full_redraw = true;
            }
            InputsAction::Download(file, at) => {
                hal.save_config();
                hal.download_dictionary(file);
                self.returns_to_inputs = Some(at);
                return false;
            }
        }
        true
    }

    pub(super) fn open_inputs<H: PlatformHal>(&mut self, hal: &H, at: usize) {
        self.ime.clear();
        let states = self.ime.look_for_dictionaries();
        let mut page = InputsPage::new(states, hal.has_card(), self.inputs_news.take());
        page.selection.at = at;
        self.open_page(Page::Inputs(page));
    }

    async fn servers_action<H: PlatformHal>(
        &mut self,
        hal: &mut H,
        action: ServersAction,
        key: Key,
    ) {
        match action {
            ServersAction::None => {}
            ServersAction::Redraw => self.need_full_redraw = true,
            ServersAction::Back => self.leave_page(key),
            ServersAction::New => apart!(self.make(hal, New::Server)),
            ServersAction::Edit(idx) => self.edit_server(hal, idx),
            ServersAction::Open(idx) => {
                hal.config_mut().active_server = idx;
                hal.save_config();
                self.connect_and_show(hal, idx).await;
            }
            ServersAction::Delete(idx) => {
                let cfg = hal.config_mut();
                let Some(server) = cfg.servers.get(idx) else {
                    return;
                };
                let text = text::deleted(server.display_name());
                cfg.remove_server(idx);
                hal.save_config();
                self.tree.set_tags(hal.config().tags.clone());
                self.sync_servers(hal);
                self.say(hal, text, Tone::Dim);
            }
        }
    }

    fn edit_server<H: PlatformHal>(&mut self, hal: &mut H, idx: usize) {
        if let Some(server) = hal.config().servers.get(idx) {
            self.open_page(Page::Server(ServerForm::new(Some(idx), server.clone())));
        }
    }

    /// Connects to the server, if it is not, and shows it in the list.
    async fn connect_and_show<H: PlatformHal>(&mut self, hal: &mut H, idx: usize) {
        let Some(server_id) = hal.config().servers.get(idx).map(RexServerProfile::server_id) else {
            return;
        };
        self.sync_servers(hal);
        if !self.is_connected(server_id) {
            self.connect(hal, idx).await;
        }
        self.show_server(hal, server_id);
    }

    fn tailscale_action<H: PlatformHal>(
        &mut self,
        hal: &mut H,
        action: TailscaleAction,
        on: bool,
        key: Key,
    ) {
        match action {
            TailscaleAction::None => {}
            TailscaleAction::Redraw => self.need_full_redraw = true,
            TailscaleAction::Back => self.leave_page(key),
            TailscaleAction::Toggle => {
                hal.config_mut().tailscale = on;
                hal.save_config();
                self.need_full_redraw = true;
            }
            TailscaleAction::Request(request) => {
                hal.tailscale_request(request);
                self.need_full_redraw = true;
            }
            TailscaleAction::UseDevice(device) => {
                let is_it =
                    |server: &RexServerProfile| server.tailscale_address() == Some(device.address);
                if let Some(idx) = hal.config().servers.iter().position(is_it) {
                    self.edit_server(hal, idx);
                } else {
                    let form = ServerForm::for_device(&device.name, device.address);
                    self.open_page(Page::Server(form));
                }
            }
        }
    }
}
